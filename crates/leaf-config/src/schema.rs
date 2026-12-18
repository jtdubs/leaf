//! Declarative configuration schema types and conversions to `leaf-core`.

use std::collections::BTreeMap;
use std::fmt;

use leaf_core::{AutomaticScheme, CoreConfig, MonocleCycleAxis, Point, Size, WindowRule};
use leaf_ipc::ShellAction;
use regex::Regex;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// RGBA color parsed from `#RRGGBB` or `#RRGGBBAA` hex strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("invalid hex color '{input}': expected #RRGGBB or #RRGGBBAA")]
pub struct ColorParseError {
    pub input: String,
}

impl Color {
    #[must_use]
    pub const fn from_rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Parse `#RRGGBB` (opaque) or `#RRGGBBAA` hex color string.
    pub fn parse_hex(input: &str) -> Result<Self, ColorParseError> {
        let err = || ColorParseError {
            input: input.to_string(),
        };
        let hex = input.strip_prefix('#').ok_or_else(err)?;
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(err());
        }
        match hex.len() {
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).map_err(|_| err())?;
                let g = u8::from_str_radix(&hex[2..4], 16).map_err(|_| err())?;
                let b = u8::from_str_radix(&hex[4..6], 16).map_err(|_| err())?;
                Ok(Self { r, g, b, a: 0xFF })
            }
            8 => {
                let r = u8::from_str_radix(&hex[0..2], 16).map_err(|_| err())?;
                let g = u8::from_str_radix(&hex[2..4], 16).map_err(|_| err())?;
                let b = u8::from_str_radix(&hex[4..6], 16).map_err(|_| err())?;
                let a = u8::from_str_radix(&hex[6..8], 16).map_err(|_| err())?;
                Ok(Self { r, g, b, a })
            }
            _ => Err(err()),
        }
    }

    /// Convert to normalized `[r, g, b, a]` floats in `0.0..=1.0`.
    #[must_use]
    pub fn to_f32_rgba(self) -> [f32; 4] {
        [
            f32::from(self.r) / 255.0,
            f32::from(self.g) / 255.0,
            f32::from(self.b) / 255.0,
            f32::from(self.a) / 255.0,
        ]
    }
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.a == 0xFF {
            write!(f, "#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
        } else {
            write!(
                f,
                "#{:02X}{:02X}{:02X}{:02X}",
                self.r, self.g, self.b, self.a
            )
        }
    }
}

/// Logical keyboard modifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Modifier {
    Shift,
    Ctrl,
    Alt,
    Super,
}

impl Modifier {
    /// Parse modifier aliases (`Mod4`/`Super`/`Logo`, `Mod1`/`Alt`, `Ctrl`/`Control`, `Shift`).
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        match token.to_ascii_lowercase().as_str() {
            "shift" => Some(Self::Shift),
            "ctrl" | "control" => Some(Self::Ctrl),
            "alt" | "mod1" => Some(Self::Alt),
            "super" | "mod4" | "logo" => Some(Self::Super),
            _ => None,
        }
    }
}

/// Parsed keybinding chord (e.g. `Mod4+Shift+t` or `XF86AudioRaiseVolume`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct KeyChord {
    pub modifiers: Vec<Modifier>,
    pub key: String,
    pub raw: String,
}

/// Returns `true` if `key` is a syntactically valid XKB keysym identifier
/// (non-empty ASCII `[A-Za-z0-9_]`, no whitespace).
#[must_use]
pub fn is_valid_keysym_syntax(key: &str) -> bool {
    !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum KeyChordParseError {
    #[error("empty keybinding chord")]
    Empty,
    #[error("unknown modifier '{modifier}' in keybinding '{raw}'")]
    UnknownModifier { modifier: String, raw: String },
    #[error("missing key name in keybinding '{raw}'")]
    MissingKey { raw: String },
    #[error(
        "invalid key name '{key}' in keybinding '{raw}': expected non-empty ASCII identifier ([A-Za-z0-9_])"
    )]
    InvalidKey { key: String, raw: String },
}

impl KeyChord {
    /// Parse a `+`-delimited key chord string like `"Mod4+Shift+1"` or `"Escape"`.
    pub fn parse(raw: &str) -> Result<Self, KeyChordParseError> {
        if raw.is_empty() {
            return Err(KeyChordParseError::Empty);
        }
        let parts: Vec<&str> = raw.split('+').collect();
        let (mod_parts, key_part) = parts.split_at(parts.len() - 1);
        let raw_key = key_part[0];
        if raw_key.trim().is_empty() {
            return Err(KeyChordParseError::MissingKey {
                raw: raw.to_string(),
            });
        }
        if !is_valid_keysym_syntax(raw_key) {
            return Err(KeyChordParseError::InvalidKey {
                key: raw_key.to_string(),
                raw: raw.to_string(),
            });
        }

        let mut modifiers = Vec::with_capacity(mod_parts.len());
        for part in mod_parts {
            let trimmed = part.trim();
            let Some(m) = Modifier::parse(trimmed) else {
                return Err(KeyChordParseError::UnknownModifier {
                    modifier: trimmed.to_string(),
                    raw: raw.to_string(),
                });
            };
            if !modifiers.contains(&m) {
                modifiers.push(m);
            }
        }
        modifiers.sort();

        Ok(Self {
            modifiers,
            key: raw_key.to_string(),
            raw: raw.to_string(),
        })
    }
}

/// A single keybinding mapping a [`KeyChord`] to a [`ShellAction`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Keybind {
    pub chord: KeyChord,
    pub action: ShellAction,
    pub allow_when_locked: bool,
    pub allow_when_inhibited: bool,
    pub repeat: bool,
}

/// Named keybinding mode (supporting chords in `"default"`, persistent modes, and one-shot leaders).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModeConfig {
    pub name: String,
    pub one_shot: bool,
    pub binds: Vec<Keybind>,
}

/// Automatic cursor warping behavior on keyboard/IPC focus switches.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WarpCursorMode {
    /// Never warp the cursor automatically (default).
    #[default]
    None,
    /// Warp the cursor when keyboard/IPC focus switches to a different monitor.
    Monitor,
    /// Warp the cursor when keyboard/IPC focus switches to a different window or monitor.
    Window,
}

impl WarpCursorMode {
    /// Parse a KDL `warp-cursor` mode string (`"none"`, `"monitor"`, `"window"`).
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "none" => Some(Self::None),
            "monitor" => Some(Self::Monitor),
            "window" => Some(Self::Window),
            _ => None,
        }
    }
}

/// General compositor behavior settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneralConfig {
    pub focus_follows_mouse: bool,
    /// Automatic cursor warping behavior on keyboard/IPC focus switches.
    pub warp_cursor: WarpCursorMode,
    pub floating_modifier: Modifier,
    /// Optional modifier that activates [`quasi_mode`](Self::quasi_mode) while held (`None` disables quasi-mode).
    pub quasi_modifier: Option<Modifier>,
    /// Named mode entered while [`quasi_modifier`](Self::quasi_modifier) is held (defaults to `"layout"`).
    pub quasi_mode: String,
    pub automatic_scheme: AutomaticScheme,
    /// Which cardinal navigation axes cycle tiled windows in `Monocle` mode.
    pub monocle_cycle_axis: MonocleCycleAxis,
    pub smart_borders: bool,
    pub smart_gaps: bool,
    pub inner_gap: i32,
    pub outer_gap: i32,
    pub background: Color,
    pub default_floating_size: Size,
    /// Whether adding a window to a hidden Ring automatically shows the Ring.
    pub ring_show_on_add: bool,
    /// Whether pinning a window to a hidden HUD automatically shows the HUD.
    pub hud_show_on_add: bool,
    /// Skip DRM commits when only the cursor moved and VRR is active (reduces VRR flicker).
    pub skip_cursor_only_updates_during_vrr: bool,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            focus_follows_mouse: false,
            warp_cursor: WarpCursorMode::None,
            floating_modifier: Modifier::Super,
            quasi_modifier: None,
            quasi_mode: "layout".to_string(),
            automatic_scheme: AutomaticScheme::LongestSide,
            monocle_cycle_axis: MonocleCycleAxis::Both,
            smart_borders: true,
            smart_gaps: true,
            inner_gap: 0,
            outer_gap: 0,
            background: Color::from_rgba(0x16, 0x19, 0x20, 0xFF),
            default_floating_size: Size::new(800, 600),
            ring_show_on_add: false,
            hud_show_on_add: true,
            skip_cursor_only_updates_during_vrr: false,
        }
    }
}

/// Minimalist border, drop-preview, and interaction-model overlay styling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeConfig {
    pub border_width: i32,
    pub focused_border: Color,
    pub focused_inactive_border: Color,
    pub unfocused_border: Color,
    /// Translucent overlay color for tiled drag-and-drop reposition previews.
    pub drop_preview_color: Color,
    /// High-contrast border color for the persistent `Mark` (visible even in Passthrough).
    pub mark_border: Color,
    /// Bright highlight color for the grabbed edge in Resize mode.
    pub resize_edge_color: Color,
    /// Accent border color when Layout / Quasi-Layout mode is active.
    pub mode_layout_border: Color,
    /// Accent border color when Visual slice mode is active.
    pub mode_visual_border: Color,
    /// Accent border color when Resize edge mode is active.
    pub mode_resize_border: Color,
    /// Visible border color for unfocused windows and receptacles while in any interaction mode
    /// (`layout`, `visual`, `resize`).
    pub mode_unfocused_border: Color,
    /// Border color for unfocused windows with an active urgency hint.
    pub urgent_border: Color,
    /// Border color for unfocused windows pinned to the HUD.
    pub hud_border: Color,
    /// Border color for the focused window pinned to the HUD.
    pub hud_focused_border: Color,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            border_width: 2,
            focused_border: Color::from_rgba(0x28, 0x30, 0x3D, 0xFF),
            focused_inactive_border: Color::from_rgba(0x16, 0x19, 0x20, 0xFF),
            unfocused_border: Color::from_rgba(0x16, 0x19, 0x20, 0xFF),
            drop_preview_color: Color::from_rgba(0x4C, 0x56, 0x6A, 0x80),
            mark_border: Color::from_rgba(0xEB, 0xCB, 0x8B, 0xFF),
            resize_edge_color: Color::from_rgba(0x88, 0xC0, 0xD0, 0xFF),
            mode_layout_border: Color::from_rgba(0x81, 0xA1, 0xC1, 0xFF),
            mode_visual_border: Color::from_rgba(0xB4, 0x8E, 0xAD, 0xFF),
            mode_resize_border: Color::from_rgba(0xD0, 0x87, 0x70, 0xFF),
            mode_unfocused_border: Color::from_rgba(0x4C, 0x56, 0x6A, 0xFF),
            urgent_border: Color::from_rgba(0xBF, 0x61, 0x6A, 0xFF),
            hud_border: Color::from_rgba(0x5E, 0x81, 0xAC, 0xFF),
            hud_focused_border: Color::from_rgba(0xA3, 0xBE, 0x8C, 0xFF),
        }
    }
}

/// Keyboard input settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardConfig {
    pub xkb_layout: Option<String>,
    pub xkb_variant: Option<String>,
    pub xkb_model: Option<String>,
    pub xkb_options: Option<String>,
    pub numlock: bool,
    pub repeat_delay: i32,
    pub repeat_rate: i32,
}

impl Default for KeyboardConfig {
    fn default() -> Self {
        Self {
            xkb_layout: None,
            xkb_variant: None,
            xkb_model: None,
            xkb_options: None,
            numlock: false,
            repeat_delay: 250,
            repeat_rate: 35,
        }
    }
}

/// Pointer acceleration profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AccelProfile {
    Flat,
    Adaptive,
}

impl AccelProfile {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "flat" => Some(Self::Flat),
            "adaptive" => Some(Self::Adaptive),
            _ => None,
        }
    }
}

/// Touchpad clickpad software button method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClickMethod {
    ButtonAreas,
    ClickFinger,
}

impl ClickMethod {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "button-areas" => Some(Self::ButtonAreas),
            "clickfinger" => Some(Self::ClickFinger),
            _ => None,
        }
    }
}

/// Touchpad tap-to-click finger-to-button mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TapButtonMap {
    /// 1/2/3 finger tap -> left/right/middle.
    Lrm,
    /// 1/2/3 finger tap -> left/middle/right.
    Lmr,
}

impl TapButtonMap {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "lrm" => Some(Self::Lrm),
            "lmr" => Some(Self::Lmr),
            _ => None,
        }
    }
}

/// Pointer / touchpad scroll method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScrollMethod {
    TwoFinger,
    Edge,
    OnButtonDown,
    NoScroll,
}

impl ScrollMethod {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "two-finger" => Some(Self::TwoFinger),
            "edge" => Some(Self::Edge),
            "on-button-down" => Some(Self::OnButtonDown),
            "no-scroll" => Some(Self::NoScroll),
            _ => None,
        }
    }
}

/// Classification of a `libinput` input device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InputDeviceType {
    Touchpad,
    Pointer,
    Trackpoint,
    Touch,
    Tablet,
}

impl InputDeviceType {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "touchpad" => Some(Self::Touchpad),
            "pointer" => Some(Self::Pointer),
            "trackpoint" => Some(Self::Trackpoint),
            "touch" => Some(Self::Touch),
            "tablet" => Some(Self::Tablet),
            _ => None,
        }
    }
}

/// Touchpad input settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TouchpadConfig {
    pub off: bool,
    pub disabled_on_external_mouse: bool,
    pub calibration_matrix: Option<[f32; 6]>,
    pub tap: bool,
    pub dwt: Option<bool>,
    pub disable_while_trackpointing: Option<bool>,
    pub tap_button_map: Option<TapButtonMap>,
    pub drag: Option<bool>,
    pub drag_lock: Option<bool>,
    pub click_method: Option<ClickMethod>,
    pub accel_profile: Option<AccelProfile>,
    pub accel_speed: Option<f64>,
    pub natural_scroll: bool,
    pub left_handed: bool,
    pub middle_emulation: bool,
    pub scroll_method: Option<ScrollMethod>,
    pub scroll_button: Option<u32>,
    pub scroll_button_lock: Option<bool>,
    pub scroll_factor: Option<f64>,
}

impl Default for TouchpadConfig {
    fn default() -> Self {
        Self {
            off: false,
            disabled_on_external_mouse: false,
            calibration_matrix: None,
            tap: true,
            dwt: None,
            disable_while_trackpointing: None,
            tap_button_map: None,
            drag: None,
            drag_lock: None,
            click_method: None,
            accel_profile: None,
            accel_speed: None,
            natural_scroll: false,
            left_handed: false,
            middle_emulation: false,
            scroll_method: None,
            scroll_button: None,
            scroll_button_lock: None,
            scroll_factor: None,
        }
    }
}

/// Mouse / pointer / trackpoint input settings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PointerConfig {
    pub off: bool,
    pub calibration_matrix: Option<[f32; 6]>,
    pub accel_profile: Option<AccelProfile>,
    pub accel_speed: Option<f64>,
    pub natural_scroll: bool,
    pub left_handed: bool,
    pub middle_emulation: bool,
    pub scroll_method: Option<ScrollMethod>,
    pub scroll_button: Option<u32>,
    pub scroll_button_lock: Option<bool>,
    pub scroll_factor: Option<f64>,
}

/// Matching criteria for a per-device `libinput` override rule.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInputMatcher {
    /// Regular expression matched against the `libinput` device name.
    pub name: Option<String>,
    /// Optional device classification filter (`touchpad`, `pointer`, `trackpoint`, `touch`, or `tablet`).
    pub device_type: Option<InputDeviceType>,
}

/// Optional per-device property overrides layered above type-level defaults.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DeviceInputOverrides {
    pub off: Option<bool>,
    pub disabled_on_external_mouse: Option<bool>,
    pub calibration_matrix: Option<[f32; 6]>,
    pub tap: Option<bool>,
    pub dwt: Option<bool>,
    pub disable_while_trackpointing: Option<bool>,
    pub tap_button_map: Option<TapButtonMap>,
    pub drag: Option<bool>,
    pub drag_lock: Option<bool>,
    pub click_method: Option<ClickMethod>,
    pub accel_profile: Option<AccelProfile>,
    pub accel_speed: Option<f64>,
    pub natural_scroll: Option<bool>,
    pub left_handed: Option<bool>,
    pub middle_emulation: Option<bool>,
    pub scroll_method: Option<ScrollMethod>,
    pub scroll_button: Option<u32>,
    pub scroll_button_lock: Option<bool>,
    pub scroll_factor: Option<f64>,
    pub map_to_output: Option<String>,
}

/// Per-device `libinput` override rule (`input { device { match ...; ... } }`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DeviceInputRule {
    pub matcher: DeviceInputMatcher,
    pub overrides: DeviceInputOverrides,
}

impl DeviceInputRule {
    /// Returns `true` when this rule matches a device with `name` and `device_type`.
    #[must_use]
    pub fn matches(&self, name: &str, device_type: InputDeviceType) -> bool {
        if let Some(expected_type) = self.matcher.device_type
            && expected_type != device_type
        {
            return false;
        }
        if let Some(pattern) = &self.matcher.name {
            match Regex::new(pattern) {
                Ok(re) => {
                    if !re.is_match(name) {
                        return false;
                    }
                }
                Err(_) => return false,
            }
        }
        true
    }
}

/// Fully resolved effective `libinput` configuration for a single device after applying
/// precedence: `device` rule overrides > type-level (`touchpad`/`trackpoint`/`pointer`/`touch`/`tablet`) > defaults.
#[derive(Debug, Clone, PartialEq)]
pub struct EffectiveDeviceConfig {
    pub off: bool,
    pub disabled_on_external_mouse: bool,
    pub calibration_matrix: Option<[f32; 6]>,
    pub tap: Option<bool>,
    pub dwt: Option<bool>,
    pub disable_while_trackpointing: Option<bool>,
    pub tap_button_map: Option<TapButtonMap>,
    pub drag: Option<bool>,
    pub drag_lock: Option<bool>,
    pub click_method: Option<ClickMethod>,
    pub accel_profile: Option<AccelProfile>,
    pub accel_speed: Option<f64>,
    pub natural_scroll: Option<bool>,
    pub left_handed: Option<bool>,
    pub middle_emulation: Option<bool>,
    pub scroll_method: Option<ScrollMethod>,
    pub scroll_button: Option<u32>,
    pub scroll_button_lock: Option<bool>,
    pub scroll_factor: f64,
    pub map_to_output: Option<String>,
}

impl Default for EffectiveDeviceConfig {
    fn default() -> Self {
        Self {
            off: false,
            disabled_on_external_mouse: false,
            calibration_matrix: None,
            tap: None,
            dwt: None,
            disable_while_trackpointing: None,
            tap_button_map: None,
            drag: None,
            drag_lock: None,
            click_method: None,
            accel_profile: None,
            accel_speed: None,
            natural_scroll: None,
            left_handed: None,
            middle_emulation: None,
            scroll_method: None,
            scroll_button: None,
            scroll_button_lock: None,
            scroll_factor: 1.0,
            map_to_output: None,
        }
    }
}

/// Graphics tablet input settings (`input { tablet { ... } }`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TabletConfig {
    pub off: bool,
    pub calibration_matrix: Option<[f32; 6]>,
    /// Optional output connector name (e.g. `"DP-1"`) to map absolute tablet coordinates onto.
    /// When `None` (or if the named output is not currently connected), falls back to the
    /// focused or primary monitor.
    pub output: Option<String>,
}

/// Touchscreen input settings (`input { touch { ... } }`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TouchConfig {
    pub off: bool,
    pub calibration_matrix: Option<[f32; 6]>,
    /// Optional output connector name (e.g. `"eDP-1"`) to map absolute touch coordinates onto.
    /// When `None` (or if the named output is not currently connected), falls back to the
    /// backend-supplied output, focused monitor, or first connected monitor.
    pub output: Option<String>,
}

/// Input device configuration.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InputConfig {
    pub keyboard: KeyboardConfig,
    pub touchpad: TouchpadConfig,
    pub pointer: PointerConfig,
    pub trackpoint: PointerConfig,
    pub tablet: TabletConfig,
    pub touch: TouchConfig,
    pub devices: Vec<DeviceInputRule>,
}

impl InputConfig {
    /// Resolve the effective `libinput` settings for a device identified by `name` and
    /// `device_type`, applying matching `device` rules in declaration order on top of the
    /// type-level (`touchpad` / `trackpoint` / `pointer` / `touch` / `tablet`) configuration.
    #[must_use]
    pub fn resolve_device(
        &self,
        name: &str,
        device_type: InputDeviceType,
    ) -> EffectiveDeviceConfig {
        let mut effective = match device_type {
            InputDeviceType::Touchpad => EffectiveDeviceConfig {
                off: self.touchpad.off,
                disabled_on_external_mouse: self.touchpad.disabled_on_external_mouse,
                calibration_matrix: self.touchpad.calibration_matrix,
                tap: Some(self.touchpad.tap),
                dwt: self.touchpad.dwt,
                disable_while_trackpointing: self.touchpad.disable_while_trackpointing,
                tap_button_map: self.touchpad.tap_button_map,
                drag: self.touchpad.drag,
                drag_lock: self.touchpad.drag_lock,
                click_method: self.touchpad.click_method,
                accel_profile: self.touchpad.accel_profile,
                accel_speed: self.touchpad.accel_speed,
                natural_scroll: Some(self.touchpad.natural_scroll),
                left_handed: Some(self.touchpad.left_handed),
                middle_emulation: Some(self.touchpad.middle_emulation),
                scroll_method: self.touchpad.scroll_method,
                scroll_button: self.touchpad.scroll_button,
                scroll_button_lock: self.touchpad.scroll_button_lock,
                scroll_factor: self.touchpad.scroll_factor.unwrap_or(1.0),
                map_to_output: None,
            },
            InputDeviceType::Pointer => effective_from_pointer(&self.pointer),
            InputDeviceType::Trackpoint => effective_from_pointer(&self.trackpoint),
            InputDeviceType::Touch => EffectiveDeviceConfig {
                off: self.touch.off,
                calibration_matrix: self.touch.calibration_matrix,
                map_to_output: self.touch.output.clone(),
                ..EffectiveDeviceConfig::default()
            },
            InputDeviceType::Tablet => EffectiveDeviceConfig {
                off: self.tablet.off,
                calibration_matrix: self.tablet.calibration_matrix,
                map_to_output: self.tablet.output.clone(),
                ..EffectiveDeviceConfig::default()
            },
        };

        for rule in &self.devices {
            if !rule.matches(name, device_type) {
                continue;
            }
            let o = &rule.overrides;
            if let Some(v) = o.off {
                effective.off = v;
            }
            if let Some(v) = o.disabled_on_external_mouse {
                effective.disabled_on_external_mouse = v;
            }
            if let Some(v) = o.calibration_matrix {
                effective.calibration_matrix = Some(v);
            }
            if let Some(v) = o.tap {
                effective.tap = Some(v);
            }
            if let Some(v) = o.dwt {
                effective.dwt = Some(v);
            }
            if let Some(v) = o.disable_while_trackpointing {
                effective.disable_while_trackpointing = Some(v);
            }
            if let Some(v) = o.tap_button_map {
                effective.tap_button_map = Some(v);
            }
            if let Some(v) = o.drag {
                effective.drag = Some(v);
            }
            if let Some(v) = o.drag_lock {
                effective.drag_lock = Some(v);
            }
            if let Some(v) = o.click_method {
                effective.click_method = Some(v);
            }
            if let Some(v) = o.accel_profile {
                effective.accel_profile = Some(v);
            }
            if let Some(v) = o.accel_speed {
                effective.accel_speed = Some(v);
            }
            if let Some(v) = o.natural_scroll {
                effective.natural_scroll = Some(v);
            }
            if let Some(v) = o.left_handed {
                effective.left_handed = Some(v);
            }
            if let Some(v) = o.middle_emulation {
                effective.middle_emulation = Some(v);
            }
            if let Some(v) = o.scroll_method {
                effective.scroll_method = Some(v);
            }
            if let Some(v) = o.scroll_button {
                effective.scroll_button = Some(v);
            }
            if let Some(v) = o.scroll_button_lock {
                effective.scroll_button_lock = Some(v);
            }
            if let Some(v) = o.scroll_factor {
                effective.scroll_factor = v;
            }
            if let Some(ref v) = o.map_to_output {
                effective.map_to_output = Some(v.clone());
            }
        }

        effective
    }
}

fn effective_from_pointer(ptr: &PointerConfig) -> EffectiveDeviceConfig {
    EffectiveDeviceConfig {
        off: ptr.off,
        calibration_matrix: ptr.calibration_matrix,
        accel_profile: ptr.accel_profile,
        accel_speed: ptr.accel_speed,
        natural_scroll: Some(ptr.natural_scroll),
        left_handed: Some(ptr.left_handed),
        middle_emulation: Some(ptr.middle_emulation),
        scroll_method: ptr.scroll_method,
        scroll_button: ptr.scroll_button,
        scroll_button_lock: ptr.scroll_button_lock,
        scroll_factor: ptr.scroll_factor.unwrap_or(1.0),
        ..EffectiveDeviceConfig::default()
    }
}

/// Output display mode (`WxH` or `WxH@Hz`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct OutputMode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("invalid output mode '{input}': expected <width>x<height>[@<refresh_hz>]")]
pub struct OutputModeParseError {
    pub input: String,
}

impl OutputMode {
    pub fn parse(input: &str) -> Result<Self, OutputModeParseError> {
        let err = || OutputModeParseError {
            input: input.to_string(),
        };
        let (dims, refresh_hz) = match input.split_once('@') {
            Some((d, hz_str)) => {
                let hz: f64 = hz_str.parse().map_err(|_| err())?;
                if !hz.is_finite() || hz <= 0.0 {
                    return Err(err());
                }
                (d, Some(hz))
            }
            None => (input, None),
        };
        let (w_str, h_str) = dims.split_once('x').ok_or_else(err)?;
        let width: u32 = w_str.parse().map_err(|_| err())?;
        let height: u32 = h_str.parse().map_err(|_| err())?;
        if width == 0 || height == 0 {
            return Err(err());
        }
        Ok(Self {
            width,
            height,
            refresh_hz,
        })
    }
}

/// Output rotation/reflection transform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutputTransform {
    #[default]
    Normal,
    Rot90,
    Rot180,
    Rot270,
    Flipped,
    Flipped90,
    Flipped180,
    Flipped270,
}

impl OutputTransform {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "normal" => Some(Self::Normal),
            "90" => Some(Self::Rot90),
            "180" => Some(Self::Rot180),
            "270" => Some(Self::Rot270),
            "flipped" => Some(Self::Flipped),
            "flipped-90" => Some(Self::Flipped90),
            "flipped-180" => Some(Self::Flipped180),
            "flipped-270" => Some(Self::Flipped270),
            _ => None,
        }
    }
}

/// Variable Refresh Rate (Adaptive Sync) policy for an output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VrrMode {
    #[default]
    Off,
    On,
    OnDemand,
}

impl VrrMode {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "off" => Some(Self::Off),
            "on" => Some(Self::On),
            "on-demand" => Some(Self::OnDemand),
            _ => None,
        }
    }
}

/// Fixed-refresh late-latching render deadline policy for an output.
///
/// Controls how far before the next VBlank `leaf` begins rendering a coalesced frame on
/// fixed-refresh outputs (always bypassed when VRR is actively enabled on the CRTC):
/// - [`MaxRenderTime::Auto`]: adaptively tracks recent compositor render+queue times with headroom.
/// - [`MaxRenderTime::Off`]: disables late-latching and renders eagerly as soon as damage arrives.
/// - [`MaxRenderTime::FixedMs`]: uses an explicit pre-VBlank render deadline in milliseconds (`1..=50`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MaxRenderTime {
    #[default]
    Auto,
    Off,
    FixedMs(u32),
}

/// Declarative cursor theme, size, and auto-hide configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorConfig {
    pub theme: Option<String>,
    pub size: Option<u32>,
    /// Hide the cursor when a non-modifier key is pressed (unhides on pointer activity).
    pub hide_when_typing: bool,
    /// Hide the cursor after this many milliseconds of pointer inactivity (`None` disables).
    pub hide_after_inactive_ms: Option<u64>,
}

/// EDID + optional connector matcher for an `output-device` block.
///
/// All specified fields must match exactly.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OutputDeviceMatch {
    pub make: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub port: Option<String>,
}

impl OutputDeviceMatch {
    /// Returns `true` if no match criteria are specified.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.make.is_none() && self.model.is_none() && self.serial.is_none() && self.port.is_none()
    }

    /// Returns `true` if all specified criteria match the discovered output metadata.
    #[must_use]
    pub fn matches(
        &self,
        port: &str,
        make: Option<&str>,
        model: Option<&str>,
        serial: Option<&str>,
    ) -> bool {
        if self.is_empty() {
            return false;
        }
        if let Some(ref expected) = self.port
            && expected != port
        {
            return false;
        }
        if let Some(ref expected) = self.make
            && make != Some(expected.as_str())
        {
            return false;
        }
        if let Some(ref expected) = self.model
            && model != Some(expected.as_str())
        {
            return false;
        }
        if let Some(ref expected) = self.serial
            && serial != Some(expected.as_str())
        {
            return false;
        }
        true
    }

    /// Specificity rank for single best-match selection (higher wins):
    /// `serial` > number of matched EDID fields (`make`/`model`/`serial`) > optional `port`.
    #[must_use]
    pub const fn specificity(&self) -> (u8, u8, u8) {
        let has_serial = self.serial.is_some() as u8;
        let edid_fields = self.make.is_some() as u8 + self.model.is_some() as u8 + has_serial;
        let has_port = self.port.is_some() as u8;
        (has_serial, edid_fields, has_port)
    }
}

/// How an [`OutputConfig`] matches a discovered physical/virtual output.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OutputTarget {
    /// `output-port "<connector>"` — matches by connector name (e.g. `"eDP-1"`, `"DP-1"`).
    Port,
    /// `output-device "<friendly-name>" { match ... }` — matches by EDID (and optional `port`).
    Device(OutputDeviceMatch),
    /// `output-virtual "<name>"` — matches a runtime virtual output by name (e.g. `"VIRTUAL-1"`).
    Virtual,
}

/// Declarative per-output configuration (`output-port`, `output-device`, or `output-virtual`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutputConfig {
    /// Connector name (for [`OutputTarget::Port`]), user-chosen friendly name (for
    /// [`OutputTarget::Device`]), or virtual output name (for [`OutputTarget::Virtual`]).
    pub name: String,
    pub target: OutputTarget,
    pub mode: Option<OutputMode>,
    pub position: Option<Point>,
    pub scale: Option<f64>,
    pub enabled: bool,
    pub transform: OutputTransform,
    pub vrr: VrrMode,
    /// Opt-in flag permitting tearing (asynchronous page flips) for unoccluded fullscreen
    /// windows that request `wp_tearing_control_v1::PresentationHint::Async`. Defaults to `false`.
    pub allow_tearing: bool,
    /// Opt-in flag permitting DRM hardware overlay plane scanout (`FrameFlags::ALLOW_OVERLAY_PLANE_SCANOUT`)
    /// for eligible surfaces on this output. `None` defaults to `false`.
    pub allow_overlay_scanout: Option<bool>,
    /// Optional fixed-refresh late-latching render deadline (`max-render-time "auto" | "off" | <ms>`).
    /// `None` defaults to [`MaxRenderTime::Auto`].
    pub max_render_time: Option<MaxRenderTime>,
    /// Optional source output reference (friendly `output-device` name or connector name) to
    /// mirror/clone instead of acting as an independent monitor viewport.
    pub mirror: Option<String>,
}

impl OutputConfig {
    /// Construct a connector-based `output-port` configuration with default settings.
    #[must_use]
    pub fn new_port(name: String) -> Self {
        Self {
            name,
            target: OutputTarget::Port,
            mode: None,
            position: None,
            scale: None,
            enabled: true,
            transform: OutputTransform::Normal,
            vrr: VrrMode::Off,
            allow_tearing: false,
            allow_overlay_scanout: None,
            max_render_time: None,
            mirror: None,
        }
    }

    /// Construct an EDID-based `output-device` configuration with default settings.
    #[must_use]
    pub fn new_device(name: String, matcher: OutputDeviceMatch) -> Self {
        Self {
            name,
            target: OutputTarget::Device(matcher),
            mode: None,
            position: None,
            scale: None,
            enabled: true,
            transform: OutputTransform::Normal,
            vrr: VrrMode::Off,
            allow_tearing: false,
            allow_overlay_scanout: None,
            max_render_time: None,
            mirror: None,
        }
    }

    /// Construct a virtual-output `output-virtual` configuration with default settings.
    #[must_use]
    pub fn new_virtual(name: String) -> Self {
        Self {
            name,
            target: OutputTarget::Virtual,
            mode: None,
            position: None,
            scale: None,
            enabled: true,
            transform: OutputTransform::Normal,
            vrr: VrrMode::Off,
            allow_tearing: false,
            allow_overlay_scanout: None,
            max_render_time: None,
            mirror: None,
        }
    }

    /// Returns `true` if this is an `output-device` block.
    #[must_use]
    pub const fn is_device(&self) -> bool {
        matches!(self.target, OutputTarget::Device(_))
    }

    /// Returns `true` if this is an `output-virtual` block.
    #[must_use]
    pub const fn is_virtual(&self) -> bool {
        matches!(self.target, OutputTarget::Virtual)
    }

    /// Returns the KDL block kind name (`"output-port"`, `"output-device"`, or `"output-virtual"`).
    #[must_use]
    pub const fn target_kind_label(&self) -> &'static str {
        match self.target {
            OutputTarget::Port => "output-port",
            OutputTarget::Device(_) => "output-device",
            OutputTarget::Virtual => "output-virtual",
        }
    }

    /// Returns the friendly device name if this is an `output-device` block, or `None` for
    /// `output-port` / `output-virtual`.
    #[must_use]
    pub fn device_name(&self) -> Option<&str> {
        self.is_device().then_some(self.name.as_str())
    }
}

/// Resolve the single best-matching [`OutputConfig`] for a discovered physical or virtual output.
///
/// Virtual outputs (`is_virtual == true`) match **only** [`OutputTarget::Virtual`] blocks by
/// exact `name`.
///
/// Physical outputs (`is_virtual == false`) match **only** [`OutputTarget::Device`] and
/// [`OutputTarget::Port`] blocks with precedence (highest first):
/// 1. Matching `output-device` blocks, ranked by [`OutputDeviceMatch::specificity`]
///    (`serial` > number of EDID fields > optional `port`), with later declaration order
///    breaking exact ties.
/// 2. Matching `output-port` block whose `name == port`.
#[must_use]
pub fn resolve_output_config<'a>(
    outputs: &'a [OutputConfig],
    port: &str,
    make: Option<&str>,
    model: Option<&str>,
    serial: Option<&str>,
    is_virtual: bool,
) -> Option<&'a OutputConfig> {
    if is_virtual {
        return resolve_virtual_output_config(outputs, port);
    }

    let best_device = outputs
        .iter()
        .enumerate()
        .filter_map(|(idx, cfg)| match &cfg.target {
            OutputTarget::Device(m) if m.matches(port, make, model, serial) => {
                Some(((m.specificity(), idx), cfg))
            }
            _ => None,
        })
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, cfg)| cfg);

    best_device.or_else(|| {
        outputs
            .iter()
            .find(|cfg| matches!(cfg.target, OutputTarget::Port) && cfg.name == port)
    })
}

/// Resolve the matching `output-virtual` [`OutputConfig`] for a runtime virtual output by name.
#[must_use]
pub fn resolve_virtual_output_config<'a>(
    outputs: &'a [OutputConfig],
    name: &str,
) -> Option<&'a OutputConfig> {
    outputs
        .iter()
        .find(|cfg| matches!(cfg.target, OutputTarget::Virtual) && cfg.name == name)
}

/// Declarative workspace monitor affinity hint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceConfig {
    pub name: String,
    pub output: Option<String>,
}

/// Hardware switch bindings (e.g. laptop lid open/close).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SwitchConfig {
    pub lid_close: Option<ShellAction>,
    pub lid_open: Option<ShellAction>,
}

/// Cardinal touchpad swipe gesture direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SwipeDirection {
    Left,
    Right,
    Up,
    Down,
}

impl SwipeDirection {
    /// Parse a swipe direction string (`left`, `right`, `up`, `down`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.to_ascii_lowercase().as_str() {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            _ => None,
        }
    }
}

/// A single touchpad multi-finger swipe gesture binding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwipeBinding {
    pub fingers: u32,
    pub direction: SwipeDirection,
    pub action: ShellAction,
}

/// Default touchpad swipe trigger threshold in logical pixels.
pub const DEFAULT_SWIPE_THRESHOLD: f64 = 120.0;

/// Declarative touchpad gesture bindings (`gestures { ... }`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GesturesConfig {
    /// Accumulated dominant-axis delta (in logical pixels) required to trigger a swipe binding.
    pub swipe_threshold: f64,
    /// Configured compositor-level multi-finger swipe bindings.
    pub swipes: Vec<SwipeBinding>,
}

impl Default for GesturesConfig {
    fn default() -> Self {
        Self {
            swipe_threshold: DEFAULT_SWIPE_THRESHOLD,
            swipes: Vec::new(),
        }
    }
}

impl GesturesConfig {
    /// Returns `true` if any configured swipe binding matches `fingers`.
    #[must_use]
    pub fn has_binding_for_fingers(&self, fingers: u32) -> bool {
        self.swipes.iter().any(|b| b.fingers == fingers)
    }

    /// Look up the bound [`ShellAction`] for `(fingers, direction)`, if any.
    #[must_use]
    pub fn action_for_swipe(
        &self,
        fingers: u32,
        direction: SwipeDirection,
    ) -> Option<&ShellAction> {
        self.swipes
            .iter()
            .find(|b| b.fingers == fingers && b.direction == direction)
            .map(|b| &b.action)
    }
}

/// XWayland client scaling policy (`xwayland { scale ... }`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum XWaylandScale {
    /// Resolve to the maximum active output scale, clamped to `>= 1.0`.
    #[default]
    Auto,
    /// Resolve to `ceil(max_active_output_scale)`, clamped to `>= 1.0`.
    Integer,
    /// Explicit positive finite scale factor (e.g. `1.0`, `1.5`, `2.0`).
    Fixed(f64),
}

/// XWayland server configuration (`xwayland { ... }`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct XWaylandConfig {
    pub enabled: bool,
    pub scale: XWaylandScale,
}

impl Default for XWaylandConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            scale: XWaylandScale::default(),
        }
    }
}

/// Top-level validated `leaf` configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    pub general: GeneralConfig,
    pub theme: ThemeConfig,
    pub cursor: CursorConfig,
    pub input: InputConfig,
    pub gestures: GesturesConfig,
    pub outputs: Vec<OutputConfig>,
    pub workspaces: Vec<WorkspaceConfig>,
    pub xwayland: XWaylandConfig,
    pub environment: BTreeMap<String, Option<String>>,
    pub spawn_at_startup: Vec<Vec<String>>,
    pub spawn_on_reload: Vec<Vec<String>>,
    pub switches: SwitchConfig,
    pub window_rules: Vec<WindowRule>,
    pub modes: BTreeMap<String, ModeConfig>,
}

impl Default for Config {
    fn default() -> Self {
        let mut modes = BTreeMap::new();
        modes.insert(
            "default".to_string(),
            ModeConfig {
                name: "default".to_string(),
                one_shot: false,
                binds: Vec::new(),
            },
        );
        Self {
            general: GeneralConfig::default(),
            theme: ThemeConfig::default(),
            cursor: CursorConfig::default(),
            input: InputConfig::default(),
            gestures: GesturesConfig::default(),
            outputs: Vec::new(),
            workspaces: Vec::new(),
            xwayland: XWaylandConfig::default(),
            environment: BTreeMap::new(),
            spawn_at_startup: Vec::new(),
            spawn_on_reload: Vec::new(),
            switches: SwitchConfig::default(),
            window_rules: Vec::new(),
            modes,
        }
    }
}

impl Config {
    /// Built-in safe day-1 fallback configuration used when neither a user config
    /// (`~/.config/leaf/config.kdl`) nor a system config (`/etc/leaf/config.kdl`) exists.
    ///
    /// Provides `Mod4` quasi-mode (`layout`), `visual`, and `resize` modes, a terminal launcher
    /// probing `$TERMINAL` and common Wayland/X11 terminals, directional focus (`h/j/k/l` and
    /// arrow keys), close window (`x`), workspaces `1`..`10`, `reload-config`, and `exit`.
    #[must_use]
    pub fn fallback_default() -> Self {
        crate::parser::parse_and_validate("<built-in-fallback>", FALLBACK_CONFIG_KDL)
            .expect("built-in fallback configuration must be valid")
    }

    /// Convert general & theme layout fields into `leaf_core::CoreConfig`.
    #[must_use]
    pub fn to_core_config(&self) -> CoreConfig {
        CoreConfig {
            automatic_scheme: self.general.automatic_scheme,
            monocle_cycle_axis: self.general.monocle_cycle_axis,
            inner_gap: self.general.inner_gap,
            outer_gap: self.general.outer_gap,
            border_width: self.theme.border_width,
            smart_gaps: self.general.smart_gaps,
            smart_borders: self.general.smart_borders,
            default_floating_size: self.general.default_floating_size,
            ring_show_on_add: self.general.ring_show_on_add,
            hud_show_on_add: self.general.hud_show_on_add,
        }
    }

    /// Clone static window rules for `leaf_core::CoreEvent::ConfigUpdated`.
    #[must_use]
    pub fn static_window_rules(&self) -> Vec<WindowRule> {
        self.window_rules.clone()
    }

    /// Look up the `"default"` keybinding mode.
    #[must_use]
    pub fn default_mode(&self) -> Option<&ModeConfig> {
        self.modes.get("default")
    }
}

const FALLBACK_CONFIG_KDL: &str = r##"
general {
    focus-follows-mouse #false
    floating-modifier "Mod4"
    quasi-modifier "Mod4"
    quasi-mode "layout"
    automatic-scheme "longest-side"
    monocle-cycle-axis "both"
    smart-borders #true
    smart-gaps #true
    inner-gap 0
    outer-gap 0
    background "#161920"
}

theme {
    border-width 2
    focused-border "#28303D"
    focused-inactive-border "#161920"
    unfocused-border "#161920"
    drop-preview-color "#4C566A80"
    mark-border "#EBCB8B"
    resize-edge-color "#88C0D0"
    mode-layout-border "#81A1C1"
    mode-visual-border "#B48EAD"
    mode-resize-border "#D08770"
    mode-unfocused-border "#4C566A"
    hud-border "#5E81AC"
    hud-focused-border "#A3BE8C"
}

input {
    keyboard {
        numlock #true
    }
    touchpad {
        tap #true
    }
}

window-rule {
    match window-type="dialog"
    floating #true
}

binds {
    XF86MonBrightnessDown allow-when-locked=#true { spawn "brightnessctl" "set" "5%-" }
    XF86MonBrightnessUp   allow-when-locked=#true { spawn "brightnessctl" "set" "5%+" }
    XF86AudioMute         allow-when-locked=#true { spawn "wpctl" "set-mute" "@DEFAULT_AUDIO_SINK@" "toggle" }
    XF86AudioRaiseVolume  allow-when-locked=#true { spawn "wpctl" "set-volume" "@DEFAULT_AUDIO_SINK@" "5%+" }
    XF86AudioLowerVolume  allow-when-locked=#true { spawn "wpctl" "set-volume" "@DEFAULT_AUDIO_SINK@" "5%-" }
}

mode "layout" {
    h { focus-direction "west" }
    j { focus-direction "south" }
    k { focus-direction "north" }
    l { focus-direction "east" }
    Left  { focus-direction "west" }
    Down  { focus-direction "south" }
    Up    { focus-direction "north" }
    Right { focus-direction "east" }
    u { focus-parent }
    d { focus-child }
    Tab { focus-mru }

    Shift+h { swap "west" }
    Shift+j { swap "south" }
    Shift+k { swap "north" }
    Shift+l { swap "east" }
    Shift+Left  { swap "west" }
    Shift+Down  { swap "south" }
    Shift+Up    { swap "north" }
    Shift+Right { swap "east" }

    v       { enter-mode "visual" }
    Shift+v { enter-mode "visual" }
    Space   { toggle-mark }

    i { open-receptacle "west" }
    a { open-receptacle "east" }
    Shift+o { open-receptacle "north" }
    o { open-receptacle "south" }

    s { swap-mark }
    m { move-mark }
    slash { rotate 90 }
    equal { equalize }

    z       { enter-mode "resize" }
    Shift+z { enter-mode "resize" }

    x { close-window }
    F11 { toggle-fullscreen }
    f { toggle-monocle }
    t { focus-layer-toggle }
    Shift+t { toggle-floating }

    minus        { ring-toggle }
    Shift+minus  { ring-toggle-window }
    bracketleft  { ring-prev }
    bracketright { ring-next }

    p         { hud-toggle-window }
    backslash { hud-toggle }

    "1" { workspace "1" }
    Shift+1 { move-to-workspace "1" }
    "2" { workspace "2" }
    Shift+2 { move-to-workspace "2" }
    "3" { workspace "3" }
    Shift+3 { move-to-workspace "3" }
    "4" { workspace "4" }
    Shift+4 { move-to-workspace "4" }
    "5" { workspace "5" }
    Shift+5 { move-to-workspace "5" }
    "6" { workspace "6" }
    Shift+6 { move-to-workspace "6" }
    "7" { workspace "7" }
    Shift+7 { move-to-workspace "7" }
    "8" { workspace "8" }
    Shift+8 { move-to-workspace "8" }
    "9" { workspace "9" }
    Shift+9 { move-to-workspace "9" }
    "0" { workspace "10" }
    Shift+0 { move-to-workspace "10" }

    comma        { focus-monitor "prev" }
    period       { focus-monitor "next" }
    Shift+comma  { move-workspace-to-output "prev" }
    Shift+period { move-workspace-to-output "next" }

    Return { spawn "sh" "-c" "if [ -n \"${TERMINAL:-}\" ] && command -v \"$TERMINAL\" >/dev/null 2>&1; then exec \"$TERMINAL\"; fi; for t in alacritty foot kitty wezterm ghostty gnome-terminal xterm; do if command -v \"$t\" >/dev/null 2>&1; then exec \"$t\"; fi; done" }
    Shift+c { reload-config }
    Shift+q { exit }

    Escape { step-back-mode }
}

mode "visual" {
    h { visual-move "west" }
    j { visual-move "south" }
    k { visual-move "north" }
    l { visual-move "east" }
    Space { toggle-mark }
    i { open-receptacle "west" }
    a { open-receptacle "east" }
    Shift+o { open-receptacle "north" }
    o { open-receptacle "south" }
    s { swap-mark }
    slash { rotate 90 }
    equal { equalize }
    Escape { step-back-mode }
}

mode "resize" {
    h { resize-select-edge "west" }
    j { resize-select-edge "south" }
    k { resize-select-edge "north" }
    l { resize-select-edge "east" }
    Shift+h { resize-push-edge "west" 40 }
    Shift+j { resize-push-edge "south" 40 }
    Shift+k { resize-push-edge "north" 40 }
    Shift+l { resize-push-edge "east" 40 }
    Escape { step-back-mode }
}
"##;
