//! `libinput` device tracking, classification (`touchpad`, `trackpoint`, `pointer`),
//! per-device effective configuration resolution, and live reload application.

use std::collections::HashMap;

use leaf_config::{
    AccelProfile, ClickMethod, EffectiveDeviceConfig, InputConfig, InputDeviceType, ScrollMethod,
    TapButtonMap,
};
use leaf_ipc::InputDeviceSnapshot;
use smithay::input::keyboard::LedState;
use smithay::reexports::input as libinput;
use tracing::{debug, warn};

/// Tracks attached `libinput` devices so per-device settings (and `scroll_factor` overrides)
/// are applied on `DeviceAdded` and re-applied live whenever `leafctl reload` updates
/// `Config.input`.
#[derive(Debug, Default)]
pub struct LibinputDeviceTracker {
    devices: Vec<libinput::Device>,
}

impl LibinputDeviceTracker {
    /// Register a newly attached `libinput` device, apply its resolved configuration, sync
    /// hardware keyboard LEDs, and record its effective `scroll_factor` (pointer),
    /// `map_to_output` (touch), and physical size in millimeters (tablet).
    pub fn on_device_added(
        &mut self,
        mut device: libinput::Device,
        input_cfg: &InputConfig,
        led_state: LedState,
        scroll_factors: &mut HashMap<String, f64>,
        touch_output_map: &mut HashMap<String, Option<String>>,
        tablet_sizes: &mut HashMap<String, (f64, f64)>,
    ) {
        if device.has_capability(libinput::DeviceCapability::Keyboard) {
            device.led_update(led_state.into());
        }
        if device.has_capability(libinput::DeviceCapability::Pointer) {
            let dev_type = classify_device(&device);
            let effective = input_cfg.resolve_device(&device.name(), dev_type);
            debug!(
                "configuring {:?} device '{}' (sysname={}, scroll_factor={})",
                dev_type,
                device.name(),
                device.sysname(),
                effective.scroll_factor
            );
            apply_device_settings(&mut device, &effective);
            scroll_factors.insert(device.sysname().to_string(), effective.scroll_factor);
        }
        if device.has_capability(libinput::DeviceCapability::Touch) {
            let effective = input_cfg.resolve_device(&device.name(), InputDeviceType::Touch);
            apply_device_settings(&mut device, &effective);
            if let Some(ref output) = effective.map_to_output {
                debug!(
                    "mapping touch device '{}' (sysname={}) to output '{}'",
                    device.name(),
                    device.sysname(),
                    output
                );
            }
            touch_output_map.insert(device.sysname().to_string(), effective.map_to_output);
        }
        if device.has_capability(libinput::DeviceCapability::TabletTool) {
            let effective = input_cfg.resolve_device(&device.name(), InputDeviceType::Tablet);
            apply_device_settings(&mut device, &effective);
            if let Some((w, h)) = device.size()
                && w > 0.0
                && h > 0.0
            {
                debug!(
                    "recording tablet '{}' (sysname={}) physical size {:.1}x{:.1} mm",
                    device.name(),
                    device.sysname(),
                    w,
                    h
                );
                tablet_sizes.insert(device.sysname().to_string(), (w, h));
            }
        }
        self.devices.push(device);
    }

    /// Remove a detached `libinput` device from tracking and clear its cached `scroll_factor`,
    /// `touch_output_map`, and `tablet_sizes` entries.
    pub fn on_device_removed(
        &mut self,
        device: &libinput::Device,
        scroll_factors: &mut HashMap<String, f64>,
        touch_output_map: &mut HashMap<String, Option<String>>,
        tablet_sizes: &mut HashMap<String, (f64, f64)>,
    ) {
        scroll_factors.remove(device.sysname());
        touch_output_map.remove(device.sysname());
        tablet_sizes.remove(device.sysname());
        self.devices.retain(|d| d != device);
    }

    /// Synchronize hardware keyboard LEDs (CapsLock / NumLock / ScrollLock) on all currently
    /// attached `libinput` keyboards.
    pub fn update_keyboard_leds(&mut self, led_state: LedState) {
        let leds = led_state.into();
        for device in &mut self.devices {
            if device.has_capability(libinput::DeviceCapability::Keyboard) {
                device.led_update(leds);
            }
        }
    }

    /// Re-apply [`InputConfig`] to all currently attached pointer/touchpad/trackpoint,
    /// touch, and tablet devices (called on live `leafctl reload`).
    pub fn apply_input_config(
        &mut self,
        input_cfg: &InputConfig,
        scroll_factors: &mut HashMap<String, f64>,
        touch_output_map: &mut HashMap<String, Option<String>>,
    ) {
        scroll_factors.clear();
        touch_output_map.clear();
        for device in &mut self.devices {
            if device.has_capability(libinput::DeviceCapability::Pointer) {
                let dev_type = classify_device(device);
                let effective = input_cfg.resolve_device(&device.name(), dev_type);
                debug!(
                    "re-applying {:?} config to '{}' (sysname={}, scroll_factor={})",
                    dev_type,
                    device.name(),
                    device.sysname(),
                    effective.scroll_factor
                );
                apply_device_settings(device, &effective);
                scroll_factors.insert(device.sysname().to_string(), effective.scroll_factor);
            }
            if device.has_capability(libinput::DeviceCapability::Touch) {
                let effective = input_cfg.resolve_device(&device.name(), InputDeviceType::Touch);
                apply_device_settings(device, &effective);
                if let Some(ref output) = effective.map_to_output {
                    debug!(
                        "re-applying touch output mapping for '{}' (sysname={}) -> '{}'",
                        device.name(),
                        device.sysname(),
                        output
                    );
                }
                touch_output_map.insert(device.sysname().to_string(), effective.map_to_output);
            }
            if device.has_capability(libinput::DeviceCapability::TabletTool) {
                let effective = input_cfg.resolve_device(&device.name(), InputDeviceType::Tablet);
                apply_device_settings(device, &effective);
            }
        }
    }
}

/// Classify a `libinput::Device` into `Touchpad`, `Trackpoint`, or `Pointer`.
///
/// - Touchpads advertise tap-to-click fingers (`config_tap_finger_count() > 0`).
/// - Trackpoints advertise the udev property `ID_INPUT_POINTINGSTICK == "1"`.
/// - All other pointing devices default to `Pointer`.
#[must_use]
pub fn classify_device(device: &libinput::Device) -> InputDeviceType {
    if device.config_tap_finger_count() > 0 {
        InputDeviceType::Touchpad
    } else if is_trackpoint(device) {
        InputDeviceType::Trackpoint
    } else {
        InputDeviceType::Pointer
    }
}

/// Build an [`InputDeviceSnapshot`] describing a `libinput::Device` for `leafctl query inputs`.
#[must_use]
pub fn snapshot_libinput_device(device: &libinput::Device) -> InputDeviceSnapshot {
    let mut capabilities = Vec::new();
    let has_keyboard = device.has_capability(libinput::DeviceCapability::Keyboard);
    let has_pointer = device.has_capability(libinput::DeviceCapability::Pointer);
    let has_touch = device.has_capability(libinput::DeviceCapability::Touch);
    let has_tablet_tool = device.has_capability(libinput::DeviceCapability::TabletTool);
    let has_tablet_pad = device.has_capability(libinput::DeviceCapability::TabletPad);
    let has_gesture = device.has_capability(libinput::DeviceCapability::Gesture);
    let has_switch = device.has_capability(libinput::DeviceCapability::Switch);

    if has_keyboard {
        capabilities.push("keyboard".to_string());
    }
    if has_pointer {
        capabilities.push("pointer".to_string());
    }
    if has_touch {
        capabilities.push("touch".to_string());
    }
    if has_tablet_tool {
        capabilities.push("tablet-tool".to_string());
    }
    if has_tablet_pad {
        capabilities.push("tablet-pad".to_string());
    }
    if has_gesture {
        capabilities.push("gesture".to_string());
    }
    if has_switch {
        capabilities.push("switch".to_string());
    }

    let kind = if has_pointer {
        match classify_device(device) {
            InputDeviceType::Touchpad => "touchpad",
            InputDeviceType::Trackpoint => "trackpoint",
            InputDeviceType::Pointer => "pointer",
            InputDeviceType::Touch => "touch",
            InputDeviceType::Tablet => "tablet",
        }
    } else if has_touch {
        "touch"
    } else if has_tablet_tool || has_tablet_pad {
        "tablet"
    } else if has_keyboard {
        "keyboard"
    } else if has_switch {
        "switch"
    } else {
        "other"
    };

    let vendor = device.id_vendor();
    let product = device.id_product();
    InputDeviceSnapshot {
        sysname: device.sysname().to_string(),
        name: device.name().to_string(),
        kind: kind.to_string(),
        capabilities,
        vendor_id: (vendor != 0).then_some(vendor),
        product_id: (product != 0).then_some(product),
    }
}

fn is_trackpoint(device: &libinput::Device) -> bool {
    // SAFETY: `device` belongs to a udev-backed `libinput::Libinput` context, and
    // `input::Device::udev_device()` increments the underlying udev context refcount.
    unsafe { device.udev_device() }.is_some_and(|udev_dev| {
        udev_dev
            .property_value("ID_INPUT_POINTINGSTICK")
            .and_then(|v| v.to_str())
            == Some("1")
    })
}

/// Apply a resolved [`EffectiveDeviceConfig`] to a single `libinput::Device`.
///
/// Every capability is checked before invoking its setter so unsupported properties on a
/// given device are skipped cleanly without aborting remaining settings.
pub fn apply_device_settings(device: &mut libinput::Device, cfg: &EffectiveDeviceConfig) {
    let send_events_mode = if cfg.off {
        libinput::SendEventsMode::DISABLED
    } else if cfg.disabled_on_external_mouse {
        libinput::SendEventsMode::DISABLED_ON_EXTERNAL_MOUSE
    } else {
        libinput::SendEventsMode::ENABLED
    };
    if device.config_send_events_modes().contains(send_events_mode)
        && let Err(err) = device.config_send_events_set_mode(send_events_mode)
    {
        warn!(
            "failed to set send_events_mode={send_events_mode:?} on '{}': {err:?}",
            device.name()
        );
    }

    if device.config_calibration_has_matrix() {
        const IDENTITY_MATRIX: [f32; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        let matrix = cfg
            .calibration_matrix
            .or_else(|| device.config_calibration_default_matrix())
            .unwrap_or(IDENTITY_MATRIX);
        if let Err(err) = device.config_calibration_set_matrix(matrix) {
            warn!(
                "failed to set calibration_matrix={matrix:?} on '{}': {err:?}",
                device.name()
            );
        }
    }

    let has_tap = device.config_tap_finger_count() > 0;
    if has_tap {
        let tap = cfg
            .tap
            .unwrap_or_else(|| device.config_tap_default_enabled());
        if let Err(err) = device.config_tap_set_enabled(tap) {
            warn!("failed to set tap={tap} on '{}': {err:?}", device.name());
        }

        let button_map = cfg
            .tap_button_map
            .map(to_li_tap_button_map)
            .or_else(|| device.config_tap_default_button_map());
        if let Some(map) = button_map
            && let Err(err) = device.config_tap_set_button_map(map)
        {
            warn!(
                "failed to set tap_button_map={map:?} on '{}': {err:?}",
                device.name()
            );
        }

        let drag = cfg
            .drag
            .unwrap_or_else(|| device.config_tap_default_drag_enabled());
        if let Err(err) = device.config_tap_set_drag_enabled(drag) {
            warn!("failed to set drag={drag} on '{}': {err:?}", device.name());
        }

        let drag_lock = match cfg.drag_lock {
            Some(true) => libinput::DragLockState::EnabledTimeout,
            Some(false) => libinput::DragLockState::Disabled,
            None => device.config_tap_default_drag_lock_enabled(),
        };
        if let Err(err) = device.config_tap_set_drag_lock_enabled(drag_lock) {
            warn!(
                "failed to set drag_lock={drag_lock:?} on '{}': {err:?}",
                device.name()
            );
        }
    }

    if device.config_dwt_is_available() {
        let dwt = cfg
            .dwt
            .unwrap_or_else(|| device.config_dwt_default_enabled());
        if let Err(err) = device.config_dwt_set_enabled(dwt) {
            warn!("failed to set dwt={dwt} on '{}': {err:?}", device.name());
        }
    }

    if device.config_dwtp_is_available() {
        let dwtp = cfg
            .disable_while_trackpointing
            .unwrap_or_else(|| device.config_dwtp_default_enabled());
        if let Err(err) = device.config_dwtp_set_enabled(dwtp) {
            warn!(
                "failed to set disable_while_trackpointing={dwtp} on '{}': {err:?}",
                device.name()
            );
        }
    }

    let click_method = cfg
        .click_method
        .map(to_li_click_method)
        .or_else(|| device.config_click_default_method());
    if let Some(method) = click_method
        && device.config_click_methods().contains(&method)
        && let Err(err) = device.config_click_set_method(method)
    {
        warn!(
            "failed to set click_method={method:?} on '{}': {err:?}",
            device.name()
        );
    }

    if device.config_accel_is_available() {
        let profile = cfg
            .accel_profile
            .map(to_li_accel_profile)
            .or_else(|| device.config_accel_default_profile());
        if let Some(profile) = profile
            && device.config_accel_profiles().contains(&profile)
            && let Err(err) = device.config_accel_set_profile(profile)
        {
            warn!(
                "failed to set accel_profile={profile:?} on '{}': {err:?}",
                device.name()
            );
        }

        let speed = cfg.accel_speed.map_or_else(
            || device.config_accel_default_speed(),
            |s| s.clamp(-1.0, 1.0),
        );
        if let Err(err) = device.config_accel_set_speed(speed) {
            warn!(
                "failed to set accel_speed={speed} on '{}': {err:?}",
                device.name()
            );
        }
    }

    if device.config_scroll_has_natural_scroll() {
        let natural = cfg
            .natural_scroll
            .unwrap_or_else(|| device.config_scroll_default_natural_scroll_enabled());
        if let Err(err) = device.config_scroll_set_natural_scroll_enabled(natural) {
            warn!(
                "failed to set natural_scroll={natural} on '{}': {err:?}",
                device.name()
            );
        }
    }

    if device.config_left_handed_is_available() {
        let left_handed = cfg
            .left_handed
            .unwrap_or_else(|| device.config_left_handed_default());
        if let Err(err) = device.config_left_handed_set(left_handed) {
            warn!(
                "failed to set left_handed={left_handed} on '{}': {err:?}",
                device.name()
            );
        }
    }

    if device.config_middle_emulation_is_available() {
        let middle = cfg
            .middle_emulation
            .unwrap_or_else(|| device.config_middle_emulation_default_enabled());
        if let Err(err) = device.config_middle_emulation_set_enabled(middle) {
            warn!(
                "failed to set middle_emulation={middle} on '{}': {err:?}",
                device.name()
            );
        }
    }

    let scroll_methods = device.config_scroll_methods();
    let scroll_method = cfg
        .scroll_method
        .map(to_li_scroll_method)
        .or_else(|| device.config_scroll_default_method());
    if let Some(method) = scroll_method
        && scroll_methods.contains(&method)
        && let Err(err) = device.config_scroll_set_method(method)
    {
        warn!(
            "failed to set scroll_method={method:?} on '{}': {err:?}",
            device.name()
        );
    }

    if scroll_methods.contains(&libinput::ScrollMethod::OnButtonDown) {
        let button = cfg
            .scroll_button
            .unwrap_or_else(|| device.config_scroll_default_button());
        if let Err(err) = device.config_scroll_set_button(button) {
            warn!(
                "failed to set scroll_button={button} on '{}': {err:?}",
                device.name()
            );
        }

        let button_lock = match cfg.scroll_button_lock {
            Some(true) => libinput::ScrollButtonLockState::Enabled,
            Some(false) => libinput::ScrollButtonLockState::Disabled,
            None => device.config_scroll_default_button_lock(),
        };
        if let Err(err) = device.config_scroll_set_button_lock(button_lock) {
            warn!(
                "failed to set scroll_button_lock={button_lock:?} on '{}': {err:?}",
                device.name()
            );
        }
    }
}

const fn to_li_accel_profile(profile: AccelProfile) -> libinput::AccelProfile {
    match profile {
        AccelProfile::Flat => libinput::AccelProfile::Flat,
        AccelProfile::Adaptive => libinput::AccelProfile::Adaptive,
    }
}

const fn to_li_click_method(method: ClickMethod) -> libinput::ClickMethod {
    match method {
        ClickMethod::ButtonAreas => libinput::ClickMethod::ButtonAreas,
        ClickMethod::ClickFinger => libinput::ClickMethod::Clickfinger,
    }
}

const fn to_li_tap_button_map(map: TapButtonMap) -> libinput::TapButtonMap {
    match map {
        TapButtonMap::Lrm => libinput::TapButtonMap::LeftRightMiddle,
        TapButtonMap::Lmr => libinput::TapButtonMap::LeftMiddleRight,
    }
}

const fn to_li_scroll_method(method: ScrollMethod) -> libinput::ScrollMethod {
    match method {
        ScrollMethod::TwoFinger => libinput::ScrollMethod::TwoFinger,
        ScrollMethod::Edge => libinput::ScrollMethod::Edge,
        ScrollMethod::OnButtonDown => libinput::ScrollMethod::OnButtonDown,
        ScrollMethod::NoScroll => libinput::ScrollMethod::NoScroll,
    }
}
