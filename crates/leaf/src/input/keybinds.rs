//! Mode-capable keybinding engine supporting `"default"` chords, persistent modes,
//! `one-shot=#true` leaders, `--nested-mod` remapping, and XKB configuration.

use std::collections::HashSet;

use leaf_config::{KeyChord, KeyboardConfig, Modifier};
use leaf_ipc::ShellAction;
use smithay::backend::input::{Event, InputBackend, InputTime, KeyState, KeyboardKeyEvent};
use smithay::input::keyboard::{
    FilterResult, KeyboardHandle, Keycode, Keysym, KeysymHandle, ModifiersState, XkbConfig,
    keysyms, xkb,
};
use smithay::utils::SERIAL_COUNTER;
use tracing::{debug, warn};

use crate::input;
use crate::state::LeafState;

/// Default keybinding mode name.
pub const DEFAULT_MODE: &str = "default";

/// Runtime state of the mode-capable keybinding engine.
#[derive(Debug, Clone)]
pub struct KeybindEngine {
    /// Active mode name (`"default"` at startup and after config reload).
    pub current_mode: String,
    /// Keycodes whose `Pressed` event was intercepted by the compositor so their
    /// corresponding `Released` event is also suppressed (zero key-leak to clients).
    suppressed_keycodes: HashSet<Keycode>,
}

impl Default for KeybindEngine {
    fn default() -> Self {
        Self {
            current_mode: DEFAULT_MODE.to_string(),
            suppressed_keycodes: HashSet::new(),
        }
    }
}

impl KeybindEngine {
    /// Current active keybinding mode name.
    #[must_use]
    pub fn current_mode(&self) -> &str {
        &self.current_mode
    }

    /// Clear any tracked suppressed keycodes (e.g. on focus/VT transitions).
    pub fn clear_suppressed(&mut self) {
        self.suppressed_keycodes.clear();
    }
}

/// Outcome produced by the keyboard filter closure when a key event is intercepted.
#[derive(Debug, Clone)]
enum KeybindDecision {
    /// Execute `action`; if `auto_return_default` is true, return to `"default"` afterward.
    Execute {
        action: Box<ShellAction>,
        auto_return_default: bool,
    },
    /// Request a virtual terminal switch (`XF86Switch_VT_1..12` -> VT `1..=12`).
    SwitchVt(i32),
    /// Unmatched non-modifier key in a `one-shot` mode: cancel back to `"default"`.
    CancelToDefault,
    /// Key was consumed (e.g. unmatched key in a persistent mode or suppressed release).
    Swallow,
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

/// Check whether a configured [`KeyChord`] matches the active XKB modifiers and keysym handle.
#[must_use]
pub fn chord_matches(
    chord: &KeyChord,
    modifiers: &ModifiersState,
    handle: &KeysymHandle<'_>,
    nested_mod: Option<Modifier>,
) -> bool {
    let mut expected_shift = false;
    let mut expected_ctrl = false;
    let mut expected_alt = false;
    let mut expected_super = false;

    for &m in &chord.modifiers {
        match effective_modifier(m, nested_mod) {
            Modifier::Shift => expected_shift = true,
            Modifier::Ctrl => expected_ctrl = true,
            Modifier::Alt => expected_alt = true,
            Modifier::Super => expected_super = true,
        }
    }

    if modifiers.shift != expected_shift
        || modifiers.ctrl != expected_ctrl
        || modifiers.alt != expected_alt
        || modifiers.logo != expected_super
    {
        return false;
    }

    let Some(target_sym) = parse_keysym(&chord.key) else {
        return false;
    };

    if handle.modified_sym() == target_sym || handle.raw_syms().contains(&target_sym) {
        return true;
    }

    // Handle case differences when Shift is held on alphabetic keys (e.g. `Mod4+Shift+t`
    // where `modified_sym` is `T` and `target_sym` is `t`).
    if expected_shift {
        let mod_ch = char::from_u32(xkb::keysym_to_utf32(handle.modified_sym()))
            .filter(|&c| c != '\0')
            .map(|c| c.to_ascii_lowercase());
        let target_ch = char::from_u32(xkb::keysym_to_utf32(target_sym))
            .filter(|&c| c != '\0')
            .map(|c| c.to_ascii_lowercase());
        if mod_ch.is_some() && mod_ch == target_ch {
            return true;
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

/// Process a key press/release by raw [`Keycode`] through the seat keyboard and keybind engine.
///
/// Used by both live backends (`winit`, future `libinput`) and headless synthetic input tests.
pub fn handle_key_event(
    state: &mut LeafState,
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

    let serial = SERIAL_COUNTER.next_serial();
    let decision = keyboard.input::<KeybindDecision, _>(
        state,
        keycode,
        key_state,
        serial,
        time,
        |state, modifiers, handle| {
            // Suppress key releases for any key whose press was intercepted by the compositor.
            if key_state == KeyState::Released {
                if state.keybinds.suppressed_keycodes.remove(&keycode) {
                    return FilterResult::Intercept(KeybindDecision::Swallow);
                }
                return FilterResult::Forward;
            }

            // Intercept VT switch keysyms (`Ctrl+Alt+F1..F12` -> `XF86Switch_VT_1..12`) in any
            // mode (including when session-locked) so they never leak to focused Wayland clients.
            if let Some(vt) = vt_number_for_keysym(handle.modified_sym()) {
                state.keybinds.suppressed_keycodes.insert(keycode);
                return FilterResult::Intercept(KeybindDecision::SwitchVt(vt));
            }

            let is_locked = state.is_session_locked();
            let current_mode = state.keybinds.current_mode.as_str();
            let nested_mod = state.nested_mod;

            let Some(mode_cfg) = state.config.modes.get(current_mode) else {
                return FilterResult::Forward;
            };

            for bind in &mode_cfg.binds {
                if is_locked && !bind.allow_when_locked {
                    continue;
                }
                if chord_matches(&bind.chord, modifiers, &handle, nested_mod) {
                    state.keybinds.suppressed_keycodes.insert(keycode);
                    let auto_return_default = mode_cfg.one_shot
                        && current_mode != DEFAULT_MODE
                        && !matches!(bind.action, ShellAction::EnterMode { .. });
                    return FilterResult::Intercept(KeybindDecision::Execute {
                        action: Box::new(bind.action.clone()),
                        auto_return_default,
                    });
                }
            }

            // In non-default modes, never leak non-modifier key presses to focused clients.
            if current_mode != DEFAULT_MODE && !is_modifier_keysym(handle.modified_sym()) {
                state.keybinds.suppressed_keycodes.insert(keycode);
                if mode_cfg.one_shot {
                    return FilterResult::Intercept(KeybindDecision::CancelToDefault);
                }
                return FilterResult::Intercept(KeybindDecision::Swallow);
            }

            FilterResult::Forward
        },
    );

    if let Some(decision) = decision {
        match decision {
            KeybindDecision::Execute {
                action,
                auto_return_default,
            } => {
                debug!("executing keybind action: {action:?}");
                if let Err(err) = input::dispatch_shell_action(state, *action) {
                    warn!("keybind action failed: {err}");
                }
                if auto_return_default {
                    state.set_keybind_mode(DEFAULT_MODE.to_string());
                }
            }
            KeybindDecision::SwitchVt(vt) => {
                debug!("VT switch requested: VT {vt}");
                state.pending_vt_switch = Some(vt);
            }
            KeybindDecision::CancelToDefault => {
                debug!("unmatched key in one-shot mode; returning to default mode");
                state.set_keybind_mode(DEFAULT_MODE.to_string());
            }
            KeybindDecision::Swallow => {}
        }
    }
}
