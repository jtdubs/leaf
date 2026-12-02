//! `libinput` device tracking and live touchpad configuration (`tap`, `dwt`,
//! `natural_scroll`, `accel_speed`, `middle_emulation`).

use leaf_config::TouchpadConfig;
use smithay::reexports::input as libinput;
use tracing::{debug, warn};

/// Tracks attached `libinput` devices so touchpad settings can be applied on
/// `DeviceAdded` and re-applied live whenever `leafctl reload` updates `Config.input.touchpad`.
#[derive(Debug, Default)]
pub struct LibinputDeviceTracker {
    devices: Vec<libinput::Device>,
}

impl LibinputDeviceTracker {
    /// Register a newly attached `libinput` device and apply touchpad configuration if applicable.
    pub fn on_device_added(&mut self, mut device: libinput::Device, touchpad: &TouchpadConfig) {
        if is_touchpad(&device) {
            debug!("configuring touchpad device '{}'", device.name());
            apply_touchpad_settings(&mut device, touchpad);
        }
        self.devices.push(device);
    }

    /// Remove a detached `libinput` device from tracking.
    pub fn on_device_removed(&mut self, device: &libinput::Device) {
        self.devices.retain(|d| d != device);
    }

    /// Re-apply `TouchpadConfig` to all currently attached touchpad devices (on live config reload).
    pub fn apply_touchpad_config(&mut self, touchpad: &TouchpadConfig) {
        for device in &mut self.devices {
            if is_touchpad(device) {
                debug!("re-applying touchpad config to '{}'", device.name());
                apply_touchpad_settings(device, touchpad);
            }
        }
    }
}

/// Returns `true` when `device` advertises tap-to-click fingers (standard `libinput`
/// heuristic distinguishing touchpads from mice/trackpoints).
#[must_use]
pub fn is_touchpad(device: &libinput::Device) -> bool {
    device.config_tap_finger_count() > 0
}

/// Apply declarative [`TouchpadConfig`] settings to a single `libinput::Device`.
pub fn apply_touchpad_settings(device: &mut libinput::Device, cfg: &TouchpadConfig) {
    if let Err(err) = device.config_tap_set_enabled(cfg.tap) {
        warn!(
            "failed to set tap={} on '{}': {err:?}",
            cfg.tap,
            device.name()
        );
    }

    if device.config_dwt_is_available()
        && let Err(err) = device.config_dwt_set_enabled(cfg.dwt)
    {
        warn!(
            "failed to set dwt={} on '{}': {err:?}",
            cfg.dwt,
            device.name()
        );
    }

    if device.config_scroll_has_natural_scroll()
        && let Err(err) = device.config_scroll_set_natural_scroll_enabled(cfg.natural_scroll)
    {
        warn!(
            "failed to set natural_scroll={} on '{}': {err:?}",
            cfg.natural_scroll,
            device.name()
        );
    }

    if device.config_accel_is_available() {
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

    if device.config_middle_emulation_is_available()
        && let Err(err) = device.config_middle_emulation_set_enabled(cfg.middle_emulation)
    {
        warn!(
            "failed to set middle_emulation={} on '{}': {err:?}",
            cfg.middle_emulation,
            device.name()
        );
    }
}
