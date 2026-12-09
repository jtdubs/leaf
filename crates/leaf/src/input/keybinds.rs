//! Mode-capable keybinding engine supporting `"default"` chords, persistent modes,
//! `one-shot=#true` leaders, `--nested-mod` remapping, and XKB configuration.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::PoisonError;
use std::time::Duration;

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use leaf_config::{KeyChord, KeyboardConfig, ModeConfig, Modifier};
use leaf_ipc::{
    InputsSnapshot, KeybindEntrySnapshot, KeybindModeSnapshot, KeybindsSnapshot,
    KeyboardInputSnapshot, ShellAction, XkbLayoutTarget, format_shell_action,
};
use smithay::backend::input::{Event, InputBackend, InputTime, KeyState, KeyboardKeyEvent};
use smithay::input::keyboard::{
    FilterResult, KeyboardHandle, KeyboardSource, Keycode, Keysym, Layout, ModifiersState,
    XkbConfig, keysyms, xkb,
};
use smithay::reexports::wayland_server::Resource;
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::input_method::InputMethodSeat;
use tracing::{debug, warn};

use crate::dbus::LocaleXkbDefaults;
use crate::handlers::{shortcuts_inhibit, virtual_input};
use crate::input;
use crate::state::LeafState;

/// Default keybinding mode name.
pub const DEFAULT_MODE: &str = "default";

const MOD_SHIFT: u8 = 1 << 0;
const MOD_CTRL: u8 = 1 << 1;
const MOD_ALT: u8 = 1 << 2;
const MOD_SUPER: u8 = 1 << 3;

#[inline]
fn modifier_bit(modifier: Modifier) -> u8 {
    match modifier {
        Modifier::Shift => MOD_SHIFT,
        Modifier::Ctrl => MOD_CTRL,
        Modifier::Alt => MOD_ALT,
        Modifier::Super => MOD_SUPER,
    }
}

#[inline]
fn modifiers_state_mask(modifiers: &ModifiersState) -> u8 {
    let mut mask = 0;
    if modifiers.shift {
        mask |= MOD_SHIFT;
    }
    if modifiers.ctrl {
        mask |= MOD_CTRL;
    }
    if modifiers.alt {
        mask |= MOD_ALT;
    }
    if modifiers.logo {
        mask |= MOD_SUPER;
    }
    mask
}

#[inline]
fn apply_nested_mod(mask: u8, nested_mod: Option<Modifier>) -> u8 {
    if let Some(nm) = nested_mod
        && (mask & MOD_SUPER) != 0
    {
        (mask & !MOD_SUPER) | modifier_bit(nm)
    } else {
        mask
    }
}

/// Pre-resolved keybinding entry ready for zero-FFI hot-path matching.
#[derive(Debug, Clone)]
struct CompiledBind {
    /// Raw modifier bitmask from config (before `--nested-mod` remapping).
    mod_mask: u8,
    /// Pre-resolved XKB keysym.
    keysym: Keysym,
    /// Lowercase ASCII character for Shift case-insensitive alphabetic matching.
    lower_ascii: Option<char>,
    allow_when_locked: bool,
    allow_when_inhibited: bool,
    repeat: bool,
    action: ShellAction,
}

#[derive(Debug, Clone)]
struct CompiledMode {
    one_shot: bool,
    binds: Vec<CompiledBind>,
}

/// Pre-compiled keybinding table mapping mode names to pre-resolved bindings.
///
/// Built once at startup and rebuilt on every config reload so keypress handling
/// never invokes `xkb::keysym_from_name` FFI on the hot path.
#[derive(Debug, Clone, Default)]
pub struct CompiledKeymap {
    modes: HashMap<String, CompiledMode>,
}

impl CompiledKeymap {
    /// Compile all modes and bindings from `modes`, returning an error if any binding
    /// references an unknown XKB keysym.
    pub fn try_compile(modes: &BTreeMap<String, ModeConfig>) -> Result<Self, String> {
        let mut compiled_modes = HashMap::with_capacity(modes.len());
        let mut unknown_keysyms = Vec::new();

        for (name, mode_cfg) in modes {
            let mut binds = Vec::with_capacity(mode_cfg.binds.len());
            for bind in &mode_cfg.binds {
                let Some(keysym) = parse_keysym(&bind.chord.key) else {
                    unknown_keysyms.push(format!(
                        "unknown keysym '{}' in keybinding '{}' (mode '{name}')",
                        bind.chord.key, bind.chord.raw
                    ));
                    continue;
                };
                let mut mod_mask = 0u8;
                for &m in &bind.chord.modifiers {
                    mod_mask |= modifier_bit(m);
                }
                let lower_ascii = char::from_u32(xkb::keysym_to_utf32(keysym))
                    .filter(|&c| c != '\0')
                    .map(|c| c.to_ascii_lowercase());
                binds.push(CompiledBind {
                    mod_mask,
                    keysym,
                    lower_ascii,
                    allow_when_locked: bind.allow_when_locked,
                    allow_when_inhibited: bind.allow_when_inhibited,
                    repeat: bind.repeat,
                    action: bind.action.clone(),
                });
            }
            compiled_modes.insert(
                name.clone(),
                CompiledMode {
                    one_shot: mode_cfg.one_shot,
                    binds,
                },
            );
        }

        if !unknown_keysyms.is_empty() {
            return Err(unknown_keysyms.join("; "));
        }

        Ok(Self {
            modes: compiled_modes,
        })
    }
}

/// Active compositor keybind repeat state tracked by hardware [`Keycode`] and required
/// modifier mask.
#[derive(Debug, Clone)]
struct ActiveKeybindRepeat {
    keycode: Keycode,
    required_mod_mask: u8,
    allow_when_inhibited: bool,
    action: ShellAction,
    interval: Duration,
    timer_token: RegistrationToken,
}

/// Repeat metadata captured when a `repeat=#true` keybinding matches on key press.
#[derive(Debug, Clone, Copy)]
struct PendingRepeat {
    keycode: Keycode,
    required_mod_mask: u8,
    allow_when_inhibited: bool,
}

/// Runtime state of the mode-capable keybinding engine.
#[derive(Debug, Clone)]
pub struct KeybindEngine {
    /// Active mode name (`"default"` at startup and after config reload).
    pub current_mode: String,
    /// `true` while the configured `quasi_modifier` (`Mod4`, respecting `--nested-mod`) is
    /// holding the compositor in Quasi-Normal (or a submode entered while holding `Mod4`).
    /// When `false` and `current_mode != "default"`, the mode is **latched** (hands-free).
    pub quasi_active: bool,
    /// Keycodes whose `Pressed` event was intercepted by the compositor so their
    /// corresponding `Released` event is also suppressed (zero key-leak to clients).
    suppressed_keycodes: HashSet<Keycode>,
    /// Active repeating keybind timer tracked by hardware `Keycode` and required modifiers.
    active_repeat: Option<ActiveKeybindRepeat>,
    /// Guard set while dispatching a `repeat=#true` keybind action so its own focus change
    /// (e.g. repeating directional focus) does not immediately self-cancel the repeat timer.
    in_repeat_dispatch: bool,
    /// Pre-compiled keymap built at startup and rebuilt on every config reload.
    keymap: CompiledKeymap,
}

impl Default for KeybindEngine {
    fn default() -> Self {
        Self {
            current_mode: DEFAULT_MODE.to_string(),
            quasi_active: false,
            suppressed_keycodes: HashSet::new(),
            active_repeat: None,
            in_repeat_dispatch: false,
            keymap: CompiledKeymap::default(),
        }
    }
}

impl KeybindEngine {
    /// Construct a [`KeybindEngine`] with pre-compiled bindings from `modes`.
    pub fn new(modes: &BTreeMap<String, ModeConfig>) -> Result<Self, String> {
        Ok(Self {
            keymap: CompiledKeymap::try_compile(modes)?,
            ..Self::default()
        })
    }

    /// Replace the pre-compiled keymap (called on atomic config reload after validation).
    pub fn set_keymap(&mut self, keymap: CompiledKeymap) {
        self.keymap = keymap;
    }

    /// Current active keybinding mode name.
    #[must_use]
    pub fn current_mode(&self) -> &str {
        &self.current_mode
    }

    /// Returns `true` when in Quasi-Normal or any latched non-default mode.
    #[must_use]
    pub fn is_modal_active(&self) -> bool {
        self.quasi_active || self.current_mode != DEFAULT_MODE
    }

    /// Clear any tracked suppressed keycodes (e.g. on focus/VT transitions).
    pub fn clear_suppressed(&mut self) {
        self.suppressed_keycodes.clear();
    }

    /// Returns `true` when a `repeat=#true` keybinding repeat timer is currently armed.
    #[must_use]
    pub fn has_active_repeat(&self) -> bool {
        self.active_repeat.is_some()
    }

    pub(crate) fn take_active_repeat_token(&mut self) -> Option<RegistrationToken> {
        self.active_repeat.take().map(|rep| rep.timer_token)
    }

    #[must_use]
    pub(crate) fn is_in_repeat_dispatch(&self) -> bool {
        self.in_repeat_dispatch
    }

    #[must_use]
    pub(crate) fn active_repeat_allows_inhibited(&self) -> bool {
        self.active_repeat
            .as_ref()
            .is_some_and(|rep| rep.allow_when_inhibited)
    }
}

/// Outcome produced by the keyboard filter closure when a key event is intercepted.
#[derive(Debug, Clone)]
enum KeybindDecision {
    /// Execute `action`; if `auto_return_default` is true, return to `"default"` afterward.
    Execute {
        action: Box<ShellAction>,
        auto_return_default: bool,
        repeat: Option<PendingRepeat>,
    },
    /// Enter Quasi-Normal mode on `quasi_modifier` press.
    EnterQuasiMode { mode: String },
    /// Exit Quasi-Normal mode on `quasi_modifier` release (collapsing elevated selection, preserving mark).
    ExitQuasiMode,
    /// Request a virtual terminal switch (`XF86Switch_VT_1..12` -> VT `1..=12`).
    SwitchVt(i32),
    /// Uninhibitable compositor escape chord (`Super+Shift+Escape`): deactivate shortcuts
    /// inhibitor and reset modal state.
    EscapeShortcutsInhibit,
    /// Unmatched non-modifier key in a `one-shot` mode: cancel back to `"default"`.
    CancelToDefault,
    /// Key was consumed (e.g. unmatched key in a persistent mode or suppressed release).
    Swallow,
}

/// Merge unset (`None`) XKB fields in `kb` against `org.freedesktop.locale1` defaults.
///
/// Explicit KDL values always win. To avoid pairing an explicit `xkb-layout` with an
/// incompatible `locale1` variant (e.g. `us(nodeadkeys)`), `locale1.variant` is only
/// inherited when `kb.xkb_layout` is unset or matches `locale1.layout`.
#[must_use]
pub fn effective_keyboard_config(
    kb: &KeyboardConfig,
    locale1: Option<&LocaleXkbDefaults>,
) -> KeyboardConfig {
    let Some(locale1) = locale1 else {
        return kb.clone();
    };
    let inherit_variant = kb.xkb_layout.is_none() || kb.xkb_layout == locale1.layout;
    KeyboardConfig {
        xkb_layout: kb.xkb_layout.clone().or_else(|| locale1.layout.clone()),
        xkb_variant: kb
            .xkb_variant
            .clone()
            .or_else(|| inherit_variant.then(|| locale1.variant.clone()).flatten()),
        xkb_model: kb.xkb_model.clone().or_else(|| locale1.model.clone()),
        xkb_options: kb.xkb_options.clone().or_else(|| locale1.options.clone()),
        numlock: kb.numlock,
        repeat_delay: kb.repeat_delay,
        repeat_rate: kb.repeat_rate,
    }
}

/// Returns `true` when two [`KeyboardConfig`] values have identical XKB layout, variant, model,
/// and options fields.
#[must_use]
pub fn xkb_fields_equal(a: &KeyboardConfig, b: &KeyboardConfig) -> bool {
    a.xkb_layout == b.xkb_layout
        && a.xkb_variant == b.xkb_variant
        && a.xkb_model == b.xkb_model
        && a.xkb_options == b.xkb_options
}

/// Build a Smithay [`XkbConfig`] from [`KeyboardConfig`].
#[must_use]
pub fn xkb_config_from_keyboard(kb: &KeyboardConfig) -> XkbConfig<'_> {
    XkbConfig {
        rules: "",
        model: kb.xkb_model.as_deref().unwrap_or(""),
        layout: kb.xkb_layout.as_deref().unwrap_or(""),
        variant: kb.xkb_variant.as_deref().unwrap_or(""),
        options: kb.xkb_options.clone(),
    }
}

/// Apply the configured initial/reloaded NumLock lock state to a seat keyboard.
pub fn apply_numlock_state(keyboard: &KeyboardHandle<LeafState>, numlock: bool) {
    let mut mods = keyboard.modifier_state();
    if mods.num_lock != numlock {
        mods.num_lock = numlock;
        keyboard.set_modifier_state(mods);
    }
}

/// Switch the active XKB keyboard layout (`next`, `prev`, or explicit 0-based layout index)
/// and broadcast the updated modifier/group state to the focused Wayland client.
pub fn switch_xkb_layout(state: &mut LeafState, target: XkbLayoutTarget) -> Result<(), String> {
    let Some(keyboard) = state.seat.get_keyboard() else {
        return Err("no seat keyboard available".to_string());
    };
    keyboard.with_xkb_state(state, |mut xkb_ctx| {
        let num_layouts = {
            let xkb = xkb_ctx.xkb().lock().unwrap_or_else(PoisonError::into_inner);
            xkb.layouts().count() as u32
        };
        if num_layouts == 0 {
            return Err("keyboard keymap has no configured layouts".to_string());
        }
        match target {
            XkbLayoutTarget::Next => {
                xkb_ctx.cycle_next_layout();
                Ok(())
            }
            XkbLayoutTarget::Prev => {
                xkb_ctx.cycle_prev_layout();
                Ok(())
            }
            XkbLayoutTarget::Index(idx) => {
                if idx >= num_layouts {
                    return Err(format!(
                        "XKB layout index {idx} out of range (configured layouts: {num_layouts})"
                    ));
                }
                xkb_ctx.set_layout(Layout(idx));
                Ok(())
            }
        }
    })
}

/// Build a shell-populated [`InputsSnapshot`] reporting the active XKB keyboard layout and
/// attached `libinput` devices.
#[must_use]
pub fn snapshot_inputs(state: &mut LeafState) -> InputsSnapshot {
    let devices = state.input_devices.clone();
    let Some(keyboard) = state.seat.get_keyboard() else {
        return InputsSnapshot {
            devices,
            ..InputsSnapshot::default()
        };
    };
    let keyboard_snap = keyboard.with_xkb_state(state, |xkb_ctx| {
        let xkb = xkb_ctx.xkb().lock().unwrap_or_else(PoisonError::into_inner);
        let active = xkb.active_layout();
        let layouts: Vec<String> = xkb
            .layouts()
            .map(|layout| xkb.layout_name(layout).to_string())
            .collect();
        let active_layout_name = layouts.get(active.0 as usize).cloned().unwrap_or_default();
        KeyboardInputSnapshot {
            active_layout_index: active.0,
            active_layout_name,
            layouts,
        }
    });
    InputsSnapshot {
        keyboard: keyboard_snap,
        devices,
    }
}

fn modifier_label(modifier: Modifier) -> &'static str {
    match modifier {
        Modifier::Super => "Mod4",
        Modifier::Ctrl => "Ctrl",
        Modifier::Alt => "Alt",
        Modifier::Shift => "Shift",
    }
}

fn effective_chord_label(chord: &KeyChord, nested_mod: Option<Modifier>) -> String {
    let Some(nm) = nested_mod else {
        return chord.raw.clone();
    };
    if nm == Modifier::Super || !chord.modifiers.contains(&Modifier::Super) {
        return chord.raw.clone();
    }
    let mut mods = Vec::with_capacity(chord.modifiers.len());
    for &m in &chord.modifiers {
        let mapped = effective_modifier(m, nested_mod);
        if !mods.contains(&mapped) {
            mods.push(mapped);
        }
    }
    let mut parts = Vec::with_capacity(mods.len() + 1);
    for m in [
        Modifier::Super,
        Modifier::Ctrl,
        Modifier::Alt,
        Modifier::Shift,
    ] {
        if mods.contains(&m) {
            parts.push(modifier_label(m));
        }
    }
    parts.push(&chord.key);
    parts.join("+")
}

/// Build a shell-populated [`KeybindsSnapshot`] reflecting the live keybinding configuration,
/// active mode, quasi-mode settings, and any `--nested-mod` override.
pub fn snapshot_keybinds(
    state: &LeafState,
    mode_filter: Option<&str>,
) -> Result<KeybindsSnapshot, String> {
    if let Some(name) = mode_filter
        && !state.config.modes.contains_key(name)
    {
        return Err(format!("unknown keybind mode '{name}'"));
    }

    let nested_mod = state.nested_mod;
    let quasi_modifier = state
        .config
        .general
        .quasi_modifier
        .map(|m| modifier_label(effective_modifier(m, nested_mod)).to_string());
    let quasi_mode = state.config.general.quasi_mode.clone();

    let mut ordered_names: Vec<&str> = Vec::with_capacity(state.config.modes.len());
    if let Some(name) = mode_filter {
        ordered_names.push(name);
    } else {
        if state.config.modes.contains_key(DEFAULT_MODE) {
            ordered_names.push(DEFAULT_MODE);
        }
        if quasi_mode != DEFAULT_MODE && state.config.modes.contains_key(&quasi_mode) {
            ordered_names.push(quasi_mode.as_str());
        }
        for name in state.config.modes.keys() {
            if !ordered_names.contains(&name.as_str()) {
                ordered_names.push(name.as_str());
            }
        }
    }

    let modes = ordered_names
        .into_iter()
        .filter_map(|name| state.config.modes.get(name))
        .map(|mode_cfg| KeybindModeSnapshot {
            name: mode_cfg.name.clone(),
            one_shot: mode_cfg.one_shot,
            active: state.keybinds.current_mode == mode_cfg.name,
            binds: mode_cfg
                .binds
                .iter()
                .map(|bind| KeybindEntrySnapshot {
                    chord: effective_chord_label(&bind.chord, nested_mod),
                    raw_chord: bind.chord.raw.clone(),
                    action_label: format_shell_action(&bind.action),
                    action: bind.action.clone(),
                    allow_when_locked: bind.allow_when_locked,
                    allow_when_inhibited: bind.allow_when_inhibited,
                    repeat: bind.repeat,
                })
                .collect(),
        })
        .collect();

    Ok(KeybindsSnapshot {
        active_mode: state.keybinds.current_mode.clone(),
        quasi_modifier,
        quasi_mode,
        nested_mod: nested_mod.map(|m| modifier_label(m).to_string()),
        modes,
    })
}

/// If `sym` is `XF86Switch_VT_1..=XF86Switch_VT_12`, return the 1-based VT number (`1..=12`).
#[must_use]
pub fn vt_number_for_keysym(sym: Keysym) -> Option<i32> {
    let raw = sym.raw();
    if (keysyms::KEY_XF86Switch_VT_1..=keysyms::KEY_XF86Switch_VT_12).contains(&raw) {
        Some((raw - keysyms::KEY_XF86Switch_VT_1) as i32 + 1)
    } else {
        None
    }
}

/// Map a configured [`Modifier`] under optional `--nested-mod` remapping.
///
/// When `--nested-mod alt` is active, `Modifier::Super` (`Mod4`) is remapped to `Modifier::Alt`
/// so nested `winit` sessions do not clash with the host compositor's `Mod4` bindings.
#[must_use]
pub fn effective_modifier(modifier: Modifier, nested_mod: Option<Modifier>) -> Modifier {
    match modifier {
        Modifier::Super => nested_mod.unwrap_or(Modifier::Super),
        other => other,
    }
}

/// Check whether a specific logical modifier is currently held in `modifiers`.
#[must_use]
pub fn modifier_is_active(modifiers: &ModifiersState, modifier: Modifier) -> bool {
    match modifier {
        Modifier::Shift => modifiers.shift,
        Modifier::Ctrl => modifiers.ctrl,
        Modifier::Alt => modifiers.alt,
        Modifier::Super => modifiers.logo,
    }
}

/// Resolve a key name from KDL config (e.g. `"Return"`, `"Space"`, `"h"`, `"1"`,
/// `"XF86AudioRaiseVolume"`) into an XKB [`Keysym`].
#[must_use]
pub fn parse_keysym(name: &str) -> Option<Keysym> {
    let exact = xkb::keysym_from_name(name, xkb::KEYSYM_NO_FLAGS);
    if exact != keysyms::KEY_NoSymbol.into() {
        return Some(exact);
    }
    let ci = xkb::keysym_from_name(name, xkb::KEYSYM_CASE_INSENSITIVE);
    if ci != keysyms::KEY_NoSymbol.into() {
        return Some(ci);
    }
    None
}

/// Returns `true` if `sym` is a pure modifier key (Shift, Ctrl, Alt, Super, CapsLock, etc.).
#[must_use]
pub fn is_modifier_keysym(sym: Keysym) -> bool {
    matches!(
        sym.raw(),
        keysyms::KEY_Shift_L
            | keysyms::KEY_Shift_R
            | keysyms::KEY_Control_L
            | keysyms::KEY_Control_R
            | keysyms::KEY_Alt_L
            | keysyms::KEY_Alt_R
            | keysyms::KEY_Super_L
            | keysyms::KEY_Super_R
            | keysyms::KEY_Meta_L
            | keysyms::KEY_Meta_R
            | keysyms::KEY_Hyper_L
            | keysyms::KEY_Hyper_R
            | keysyms::KEY_Caps_Lock
            | keysyms::KEY_Num_Lock
            | keysyms::KEY_Scroll_Lock
            | keysyms::KEY_ISO_Level3_Shift
            | keysyms::KEY_ISO_Level5_Shift
            | keysyms::KEY_Mode_switch
    )
}

/// Check whether a pre-compiled [`CompiledBind`] matches the active modifier bitmask and keysyms.
#[must_use]
fn compiled_bind_matches(
    bind: &CompiledBind,
    active_mask: u8,
    modified_sym: Keysym,
    raw_syms: &[Keysym],
    raw_latin_sym: Option<Keysym>,
    mod_lower_ascii: &mut Option<Option<char>>,
    nested_mod: Option<Modifier>,
) -> bool {
    let expected_mask = apply_nested_mod(bind.mod_mask, nested_mod);
    if active_mask != expected_mask {
        return false;
    }

    if modified_sym == bind.keysym
        || raw_syms.contains(&bind.keysym)
        || raw_latin_sym == Some(bind.keysym)
    {
        return true;
    }

    // Handle case differences when Shift is held on alphabetic keys (e.g. `Mod4+Shift+t`
    // where `modified_sym` is `T` and `bind.keysym` is `t`, or `Mod4+Shift+H` on a non-Latin
    // layout where `raw_latin_sym` is `h`).
    if (expected_mask & MOD_SHIFT) != 0
        && let Some(target_ch) = bind.lower_ascii
    {
        let mod_ch = *mod_lower_ascii.get_or_insert_with(|| {
            char::from_u32(xkb::keysym_to_utf32(modified_sym))
                .filter(|&c| c != '\0')
                .map(|c| c.to_ascii_lowercase())
        });
        if mod_ch == Some(target_ch) {
            return true;
        }
        if let Some(latin) = raw_latin_sym {
            let latin_ch = char::from_u32(xkb::keysym_to_utf32(latin))
                .filter(|&c| c != '\0')
                .map(|c| c.to_ascii_lowercase());
            if latin_ch == Some(target_ch) {
                return true;
            }
        }
    }

    false
}

/// Process a backend [`KeyboardKeyEvent`] through the seat keyboard and mode-capable keybind engine.
pub fn handle_keyboard_event<B: InputBackend>(state: &mut LeafState, event: B::KeyboardKeyEvent) {
    let keycode = event.key_code();
    let key_state = event.state();
    let time = event.time();
    handle_key_event(state, keycode, key_state, time);
}

/// Map a pure modifier keysym to its logical [`Modifier`], if any.
#[must_use]
pub fn modifier_for_keysym(sym: Keysym) -> Option<Modifier> {
    match sym.raw() {
        keysyms::KEY_Shift_L | keysyms::KEY_Shift_R => Some(Modifier::Shift),
        keysyms::KEY_Control_L | keysyms::KEY_Control_R => Some(Modifier::Ctrl),
        keysyms::KEY_Alt_L | keysyms::KEY_Alt_R | keysyms::KEY_Meta_L | keysyms::KEY_Meta_R => {
            Some(Modifier::Alt)
        }
        keysyms::KEY_Super_L | keysyms::KEY_Super_R => Some(Modifier::Super),
        _ => None,
    }
}

/// Process a key press/release by raw [`Keycode`] through the seat keyboard and keybind engine.
///
/// Used by both live backends (`winit`, `libinput`) and headless synthetic input tests.
pub fn handle_key_event(
    state: &mut LeafState,
    keycode: Keycode,
    key_state: KeyState,
    time: InputTime,
) {
    virtual_input::restore_seat_keymap_if_virtual(state);
    handle_key_event_from_source(state, KeyboardSource::MAIN, keycode, key_state, time);
}

/// Process a key press/release attributed to a specific [`KeyboardSource`] (physical seat or
/// auxiliary virtual keyboard) through the seat keyboard and keybind engine.
pub fn handle_key_event_from_source(
    state: &mut LeafState,
    source: KeyboardSource,
    keycode: Keycode,
    key_state: KeyState,
    time: InputTime,
) {
    state.reconcile_session_lock();
    state.notify_idle_activity();

    let Some(keyboard) = state.seat.get_keyboard() else {
        warn!("keyboard event received but seat has no keyboard");
        return;
    };

    // Security invariant: while session-locked, lock-screen keystrokes must never be forwarded
    // to an IME keyboard grab (even if the IME grabbed the keyboard before or during lock).
    if state.is_session_locked() && state.seat.input_method().keyboard_grabbed() {
        keyboard.unset_grab(state);
    }

    let serial = SERIAL_COUNTER.next_serial();
    let mut quasi_transition: Option<KeybindDecision> = None;

    let decision = keyboard.input_from_source::<KeybindDecision, _>(
        source,
        state,
        keycode,
        key_state,
        serial,
        time,
        |state, modifiers, handle| {
            let nested_mod = state.nested_mod;
            let quasi_mod = state
                .config
                .general
                .quasi_modifier
                .map(|m| effective_modifier(m, nested_mod));

            // Suppress key releases for any key whose press was intercepted by the compositor.
            if key_state == KeyState::Released {
                if let Some(ref active) = state.keybinds.active_repeat {
                    let current_mask = modifiers_state_mask(modifiers);
                    if keycode == active.keycode
                        || (current_mask & active.required_mod_mask) != active.required_mod_mask
                    {
                        state.cancel_keybind_repeat();
                    }
                }
                let floating_mod =
                    effective_modifier(state.config.general.floating_modifier, nested_mod);
                if !modifier_is_active(modifiers, floating_mod) && !state.keybinds.is_modal_active()
                {
                    state.pointer.reset_scroll_trackers();
                }
                if state.keybinds.quasi_active
                    && let Some(qm) = quasi_mod
                    && !modifier_is_active(modifiers, qm)
                {
                    quasi_transition = Some(KeybindDecision::ExitQuasiMode);
                }
                if state.keybinds.suppressed_keycodes.remove(&keycode) {
                    return FilterResult::Intercept(KeybindDecision::Swallow);
                }
                return FilterResult::Forward;
            }

            // Any new key press cancels an in-flight repeating keybind so stuck repeats are
            // impossible.
            state.cancel_keybind_repeat();

            let modified_sym = handle.modified_sym();

            // Intercept VT switch keysyms (`Ctrl+Alt+F1..F12` -> `XF86Switch_VT_1..12`) in any
            // mode (including when session-locked) so they never leak to focused Wayland clients.
            if let Some(vt) = vt_number_for_keysym(modified_sym) {
                state.keybinds.suppressed_keycodes.insert(keycode);
                return FilterResult::Intercept(KeybindDecision::SwitchVt(vt));
            }

            let is_locked = state.is_session_locked();

            if !is_locked
                && state.config.cursor.hide_when_typing
                && !is_modifier_keysym(modified_sym)
            {
                state.set_cursor_auto_hidden(true);
            }

            // Uninhibitable compositor escape chord (`Super+Shift+Escape`, remapped via
            // `--nested-mod` in nested mode): deactivates any active shortcuts inhibitor and
            // resets modal state so a client can never trap the user.
            if !is_locked {
                let raw_mask = modifiers_state_mask(modifiers);
                let escape_mask = apply_nested_mod(MOD_SUPER | MOD_SHIFT, nested_mod);
                let escape_sym = Keysym::from(keysyms::KEY_Escape);
                if raw_mask == escape_mask
                    && (modified_sym == escape_sym || handle.raw_syms().contains(&escape_sym))
                    && (shortcuts_inhibit::is_shortcuts_inhibited(state)
                        || state.keybinds.is_modal_active())
                {
                    state.keybinds.suppressed_keycodes.insert(keycode);
                    return FilterResult::Intercept(KeybindDecision::EscapeShortcutsInhibit);
                }
            }

            // When keyboard focus is on a surface with an active `zwp_keyboard_shortcuts_inhibit_v1`
            // inhibitor (and the session is unlocked), allow explicitly opted-in
            // `allow-when-inhibited=#true` bindings in the active/default mode, and forward
            // everything else directly to the focused client.
            if !is_locked && shortcuts_inhibit::is_shortcuts_inhibited(state) {
                let current_mode = state.keybinds.current_mode.as_str();
                let raw_mask = modifiers_state_mask(modifiers);
                let effective_mask = if current_mode != DEFAULT_MODE {
                    quasi_mod.map_or(raw_mask, |qm| raw_mask & !modifier_bit(qm))
                } else {
                    raw_mask
                };
                let raw_syms = handle.raw_syms();
                let raw_latin_sym = handle.raw_latin_sym_or_raw_current_sym();
                let mut mod_lower_ascii: Option<Option<char>> = None;

                if let Some(mode_cfg) = state.keybinds.keymap.modes.get(current_mode) {
                    let mode_one_shot = mode_cfg.one_shot;
                    let matched = mode_cfg
                        .binds
                        .iter()
                        .find(|bind| {
                            bind.allow_when_inhibited
                                && compiled_bind_matches(
                                    bind,
                                    effective_mask,
                                    modified_sym,
                                    &raw_syms,
                                    raw_latin_sym,
                                    &mut mod_lower_ascii,
                                    nested_mod,
                                )
                        })
                        .map(|bind| {
                            let auto_return_default = mode_one_shot
                                && current_mode != DEFAULT_MODE
                                && !matches!(bind.action, ShellAction::EnterMode { .. });
                            let mut required_mod_mask = apply_nested_mod(bind.mod_mask, nested_mod);
                            if state.keybinds.quasi_active
                                && current_mode != DEFAULT_MODE
                                && let Some(qm) = quasi_mod
                            {
                                required_mod_mask |= modifier_bit(qm);
                            }
                            let repeat =
                                (bind.repeat && !auto_return_default).then_some(PendingRepeat {
                                    keycode,
                                    required_mod_mask,
                                    allow_when_inhibited: true,
                                });
                            (bind.action.clone(), auto_return_default, repeat)
                        });
                    if let Some((action, auto_return_default, repeat)) = matched {
                        state.keybinds.suppressed_keycodes.insert(keycode);
                        return FilterResult::Intercept(KeybindDecision::Execute {
                            action: Box::new(action),
                            auto_return_default,
                            repeat,
                        });
                    }
                }

                if current_mode != DEFAULT_MODE
                    && let Some(default_cfg) = state.keybinds.keymap.modes.get(DEFAULT_MODE)
                {
                    let default_match = default_cfg
                        .binds
                        .iter()
                        .find(|bind| {
                            bind.allow_when_inhibited
                                && compiled_bind_matches(
                                    bind,
                                    raw_mask,
                                    modified_sym,
                                    &raw_syms,
                                    raw_latin_sym,
                                    &mut mod_lower_ascii,
                                    nested_mod,
                                )
                        })
                        .map(|bind| {
                            let required_mod_mask = apply_nested_mod(bind.mod_mask, nested_mod);
                            let repeat = bind.repeat.then_some(PendingRepeat {
                                keycode,
                                required_mod_mask,
                                allow_when_inhibited: true,
                            });
                            (bind.action.clone(), repeat)
                        });
                    if let Some((action, repeat)) = default_match {
                        state.keybinds.suppressed_keycodes.insert(keycode);
                        return FilterResult::Intercept(KeybindDecision::Execute {
                            action: Box::new(action),
                            auto_return_default: false,
                            repeat,
                        });
                    }
                }

                return FilterResult::Forward;
            }

            // Entering Quasi-Normal when the configured `quasi_modifier` is pressed in default mode.
            if !is_locked
                && state.keybinds.current_mode == DEFAULT_MODE
                && !state.keybinds.quasi_active
                && let Some(qm) = quasi_mod
                && modifier_for_keysym(modified_sym) == Some(qm)
                && state
                    .keybinds
                    .keymap
                    .modes
                    .contains_key(&state.config.general.quasi_mode)
            {
                quasi_transition = Some(KeybindDecision::EnterQuasiMode {
                    mode: state.config.general.quasi_mode.clone(),
                });
                return FilterResult::Forward;
            }

            let current_mode = state.keybinds.current_mode.as_str();
            let raw_mask = modifiers_state_mask(modifiers);
            let effective_mask = if current_mode != DEFAULT_MODE {
                quasi_mod.map_or(raw_mask, |qm| raw_mask & !modifier_bit(qm))
            } else {
                raw_mask
            };

            let raw_syms = handle.raw_syms();
            let raw_latin_sym = handle.raw_latin_sym_or_raw_current_sym();
            let mut mod_lower_ascii: Option<Option<char>> = None;

            let Some(mode_cfg) = state.keybinds.keymap.modes.get(current_mode) else {
                return FilterResult::Forward;
            };
            let mode_one_shot = mode_cfg.one_shot;

            let matched = mode_cfg
                .binds
                .iter()
                .find(|bind| {
                    (!is_locked || bind.allow_when_locked)
                        && compiled_bind_matches(
                            bind,
                            effective_mask,
                            modified_sym,
                            &raw_syms,
                            raw_latin_sym,
                            &mut mod_lower_ascii,
                            nested_mod,
                        )
                })
                .map(|bind| {
                    let auto_return_default = mode_one_shot
                        && current_mode != DEFAULT_MODE
                        && !matches!(bind.action, ShellAction::EnterMode { .. });
                    let mut required_mod_mask = apply_nested_mod(bind.mod_mask, nested_mod);
                    if state.keybinds.quasi_active
                        && current_mode != DEFAULT_MODE
                        && let Some(qm) = quasi_mod
                    {
                        required_mod_mask |= modifier_bit(qm);
                    }
                    let repeat = (bind.repeat && !auto_return_default).then_some(PendingRepeat {
                        keycode,
                        required_mod_mask,
                        allow_when_inhibited: bind.allow_when_inhibited,
                    });
                    (bind.action.clone(), auto_return_default, repeat)
                });

            if let Some((action, auto_return_default, repeat)) = matched {
                state.keybinds.suppressed_keycodes.insert(keycode);
                return FilterResult::Intercept(KeybindDecision::Execute {
                    action: Box::new(action),
                    auto_return_default,
                    repeat,
                });
            }

            // Also check `default` mode bindings that explicitly include the quasi_modifier
            // (e.g. `Mod4+Print` allow-when-locked) while in Quasi-Normal.
            if state.keybinds.quasi_active
                && current_mode != DEFAULT_MODE
                && let Some(default_cfg) = state.keybinds.keymap.modes.get(DEFAULT_MODE)
            {
                let default_match = default_cfg
                    .binds
                    .iter()
                    .find(|bind| {
                        (!is_locked || bind.allow_when_locked)
                            && compiled_bind_matches(
                                bind,
                                raw_mask,
                                modified_sym,
                                &raw_syms,
                                raw_latin_sym,
                                &mut mod_lower_ascii,
                                nested_mod,
                            )
                    })
                    .map(|bind| {
                        let required_mod_mask = apply_nested_mod(bind.mod_mask, nested_mod);
                        let repeat = bind.repeat.then_some(PendingRepeat {
                            keycode,
                            required_mod_mask,
                            allow_when_inhibited: bind.allow_when_inhibited,
                        });
                        (bind.action.clone(), repeat)
                    });
                if let Some((action, repeat)) = default_match {
                    state.keybinds.suppressed_keycodes.insert(keycode);
                    return FilterResult::Intercept(KeybindDecision::Execute {
                        action: Box::new(action),
                        auto_return_default: false,
                        repeat,
                    });
                }
            }

            // In non-default modes, never leak non-modifier key presses to focused clients.
            if current_mode != DEFAULT_MODE && !is_modifier_keysym(modified_sym) {
                state.keybinds.suppressed_keycodes.insert(keycode);
                if mode_one_shot {
                    return FilterResult::Intercept(KeybindDecision::CancelToDefault);
                }
                return FilterResult::Intercept(KeybindDecision::Swallow);
            }

            FilterResult::Forward
        },
    );

    if decision.is_none() {
        let target_client = keyboard
            .current_focus()
            .and_then(|f| f.wl_surface())
            .and_then(|s| s.client());
        state.record_input_serial(target_client, serial);
    }

    if let Some(transition) = quasi_transition {
        match transition {
            KeybindDecision::EnterQuasiMode { mode } => {
                debug!("entering quasi-mode '{mode}'");
                state.keybinds.quasi_active = true;
                state.set_keybind_mode(mode);
            }
            KeybindDecision::ExitQuasiMode => {
                debug!("exiting quasi-mode -> '{DEFAULT_MODE}'");
                state.reset_interaction_mode();
            }
            _ => {}
        }
    }

    if let Some(decision) = decision {
        match decision {
            KeybindDecision::Execute {
                action,
                auto_return_default,
                repeat,
            } => {
                let mode_before = state.keybinds.current_mode.clone();
                let repeat_action = repeat.map(|_| (*action).clone());
                debug!("executing keybind action: {action:?}");
                state.keybinds.in_repeat_dispatch = repeat.is_some();
                let dispatch_res = input::dispatch_shell_action(state, *action);
                state.keybinds.in_repeat_dispatch = false;
                if let Err(err) = dispatch_res {
                    warn!("keybind action failed: {err}");
                }
                if auto_return_default {
                    state.reset_interaction_mode();
                } else if let (Some(pending), Some(rep_action)) = (repeat, repeat_action)
                    && state.running
                    && !state.is_session_locked()
                    && state.keybinds.current_mode == mode_before
                    && (!shortcuts_inhibit::is_shortcuts_inhibited(state)
                        || pending.allow_when_inhibited)
                {
                    arm_keybind_repeat(state, pending, rep_action);
                }
            }
            KeybindDecision::SwitchVt(vt) => {
                debug!("VT switch requested: VT {vt}");
                state.reset_interaction_mode();
                state.pending_vt_switch = Some(vt);
            }
            KeybindDecision::EscapeShortcutsInhibit => {
                debug!(
                    "uninhibitable escape chord triggered; deactivating shortcuts inhibitor and resetting modal state"
                );
                shortcuts_inhibit::escape_active_inhibitor(state);
                state.reset_interaction_mode();
            }
            KeybindDecision::CancelToDefault => {
                debug!("unmatched key in one-shot mode; returning to default mode");
                state.reset_interaction_mode();
            }
            KeybindDecision::EnterQuasiMode { .. }
            | KeybindDecision::ExitQuasiMode
            | KeybindDecision::Swallow => {}
        }
    }
}

/// Arm the `calloop::timer::Timer` for a matched `repeat=#true` keybinding using
/// `input.keyboard.repeat_delay` (ms) and `repeat_rate` (Hz). Skips when `repeat_rate <= 0`.
fn arm_keybind_repeat(state: &mut LeafState, pending: PendingRepeat, action: ShellAction) {
    state.cancel_keybind_repeat();
    let rate = state.config.input.keyboard.repeat_rate;
    if rate <= 0 {
        return;
    }
    let delay_ms = state.config.input.keyboard.repeat_delay.max(0) as u64;
    let interval = Duration::from_micros((1_000_000u64 / rate as u64).max(1));
    let timer = Timer::from_duration(Duration::from_millis(delay_ms));

    match state.loop_handle.insert_source(timer, |_, _, state| {
        if !state.running || state.is_session_locked() {
            state.cancel_keybind_repeat();
            return TimeoutAction::Drop;
        }
        let Some((action, interval, allow_when_inhibited)) = state
            .keybinds
            .active_repeat
            .as_ref()
            .map(|r| (r.action.clone(), r.interval, r.allow_when_inhibited))
        else {
            return TimeoutAction::Drop;
        };
        if shortcuts_inhibit::is_shortcuts_inhibited(state) && !allow_when_inhibited {
            state.cancel_keybind_repeat();
            return TimeoutAction::Drop;
        }
        state.keybinds.in_repeat_dispatch = true;
        if let Err(err) = input::dispatch_shell_action(state, action) {
            warn!("repeating keybind action failed: {err}");
        }
        state.keybinds.in_repeat_dispatch = false;
        if state.running && !state.is_session_locked() && state.keybinds.active_repeat.is_some() {
            TimeoutAction::ToDuration(interval)
        } else {
            state.cancel_keybind_repeat();
            TimeoutAction::Drop
        }
    }) {
        Ok(timer_token) => {
            state.keybinds.active_repeat = Some(ActiveKeybindRepeat {
                keycode: pending.keycode,
                required_mod_mask: pending.required_mod_mask,
                allow_when_inhibited: pending.allow_when_inhibited,
                action,
                interval,
                timer_token,
            });
        }
        Err(err) => {
            warn!("failed to arm keybind repeat timer: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_locale1() -> LocaleXkbDefaults {
        LocaleXkbDefaults {
            layout: Some("de".to_string()),
            model: Some("pc105".to_string()),
            variant: Some("nodeadkeys".to_string()),
            options: Some("ctrl:nocaps".to_string()),
        }
    }

    #[test]
    fn effective_keyboard_config_inherits_all_unset_fields_from_locale1() {
        let kb = KeyboardConfig::default();
        let locale1 = sample_locale1();

        let effective = effective_keyboard_config(&kb, Some(&locale1));
        assert_eq!(effective.xkb_layout.as_deref(), Some("de"));
        assert_eq!(effective.xkb_model.as_deref(), Some("pc105"));
        assert_eq!(effective.xkb_variant.as_deref(), Some("nodeadkeys"));
        assert_eq!(effective.xkb_options.as_deref(), Some("ctrl:nocaps"));
        assert_eq!(effective.numlock, kb.numlock);
        assert_eq!(effective.repeat_delay, kb.repeat_delay);
        assert_eq!(effective.repeat_rate, kb.repeat_rate);
    }

    #[test]
    fn effective_keyboard_config_explicit_kdl_always_overrides_locale1() {
        let kb = KeyboardConfig {
            xkb_layout: Some("us".to_string()),
            xkb_variant: Some("intl".to_string()),
            xkb_model: Some("pc104".to_string()),
            xkb_options: Some("compose:ralt".to_string()),
            ..KeyboardConfig::default()
        };
        let locale1 = sample_locale1();

        let effective = effective_keyboard_config(&kb, Some(&locale1));
        assert_eq!(effective.xkb_layout.as_deref(), Some("us"));
        assert_eq!(effective.xkb_variant.as_deref(), Some("intl"));
        assert_eq!(effective.xkb_model.as_deref(), Some("pc104"));
        assert_eq!(effective.xkb_options.as_deref(), Some("compose:ralt"));
    }

    #[test]
    fn effective_keyboard_config_different_layout_does_not_inherit_locale1_variant() {
        let kb = KeyboardConfig {
            xkb_layout: Some("us".to_string()),
            ..KeyboardConfig::default()
        };
        let locale1 = sample_locale1();

        let effective = effective_keyboard_config(&kb, Some(&locale1));
        assert_eq!(effective.xkb_layout.as_deref(), Some("us"));
        assert_eq!(
            effective.xkb_variant, None,
            "must not pair explicit layout 'us' with locale1 variant 'nodeadkeys'"
        );
        assert_eq!(effective.xkb_model.as_deref(), Some("pc105"));
        assert_eq!(effective.xkb_options.as_deref(), Some("ctrl:nocaps"));
    }

    #[test]
    fn effective_keyboard_config_matching_layout_inherits_locale1_variant() {
        let kb = KeyboardConfig {
            xkb_layout: Some("de".to_string()),
            ..KeyboardConfig::default()
        };
        let locale1 = sample_locale1();

        let effective = effective_keyboard_config(&kb, Some(&locale1));
        assert_eq!(effective.xkb_layout.as_deref(), Some("de"));
        assert_eq!(effective.xkb_variant.as_deref(), Some("nodeadkeys"));
        assert_eq!(effective.xkb_model.as_deref(), Some("pc105"));
        assert_eq!(effective.xkb_options.as_deref(), Some("ctrl:nocaps"));
    }

    #[test]
    fn effective_keyboard_config_without_locale1_preserves_original() {
        let kb = KeyboardConfig {
            xkb_layout: Some("fr".to_string()),
            ..KeyboardConfig::default()
        };
        let effective = effective_keyboard_config(&kb, None);
        assert!(xkb_fields_equal(&kb, &effective));
    }

    #[test]
    fn effective_xkb_comparison_detects_revert_and_ignores_redundant_matching_override() {
        let locale1 = sample_locale1();
        let unset_kb = KeyboardConfig::default();
        let matching_kb = KeyboardConfig {
            xkb_layout: Some("de".to_string()),
            ..KeyboardConfig::default()
        };
        let override_kb = KeyboardConfig {
            xkb_layout: Some("us".to_string()),
            ..KeyboardConfig::default()
        };

        let eff_unset = effective_keyboard_config(&unset_kb, Some(&locale1));
        let eff_matching = effective_keyboard_config(&matching_kb, Some(&locale1));
        let eff_override = effective_keyboard_config(&override_kb, Some(&locale1));

        // Setting an explicit layout matching locale1 does not change effective XKB.
        assert!(xkb_fields_equal(&eff_unset, &eff_matching));
        // Overriding to a different layout changes effective XKB, and removing it reverts cleanly.
        assert!(!xkb_fields_equal(&eff_unset, &eff_override));
        assert!(!xkb_fields_equal(&eff_override, &eff_unset));
    }
}
