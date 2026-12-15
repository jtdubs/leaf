//! `zwp_virtual_keyboard_v1` and `zwlr_virtual_pointer_v1` handlers.
//!
//! Routes virtual keyboard and virtual pointer events through `leaf`'s standard
//! input pipeline so keybinds, focus arbitration, pointer constraints, session-lock
//! isolation, and `ext_idle_notifier_v1` activity behave identically to physical
//! devices, while implementing Smithay's IME grab loop guard and restoring the seat
//! keymap when custom-keymap virtual keyboards disconnect.

use std::collections::{HashMap, HashSet};
use std::sync::PoisonError;

use leaf_core::Rect;
use smithay::backend::input::{
    AbsolutePositionEvent, ButtonState, Event, InputEvent, InputTime, KeyState, KeyboardKeyEvent,
    PointerButtonEvent,
};
use smithay::input::keyboard::{KeyboardTarget, Keycode, KeymapFile, Layout};
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Point, SERIAL_COUNTER};
use smithay::wayland::input_method::InputMethodSeat;
use smithay::wayland::virtual_keyboard::{
    VirtualKeyboardBackend, VirtualKeyboardDevice, VirtualKeyboardHandler,
    VirtualKeyboardSpecialEvent,
};
use smithay::wayland::virtual_pointer::{
    VirtualPointerBackend, VirtualPointerDevice, VirtualPointerHandler,
};
use tracing::{debug, warn};

use crate::input::{keybinds, pointer};
use crate::state::LeafState;

/// Bookkeeping for active `zwp_virtual_keyboard_v1` custom keymaps and explicit
/// `no_keymap` modifier masks.
#[derive(Debug, Default)]
pub struct VirtualKeyboardState {
    /// Virtual keyboard whose custom [`KeymapFile`] is currently installed on the seat
    /// keyboard, if any.
    active_custom_keymap_device: Option<VirtualKeyboardDevice>,
    /// Seat keymap and active layout saved right before installing a virtual keyboard's
    /// custom keymap, restored when the virtual keyboard disconnects or when a physical
    /// / `no_keymap` keyboard event arrives.
    saved_seat_keymap: Option<(KeymapFile, Layout)>,
    /// Last explicit `(mods_depressed, mods_latched, mods_locked)` masks set via
    /// `zwp_virtual_keyboard_v1.modifiers` by `no_keymap` virtual keyboards so those
    /// bits can be reconciled cleanly on `DeviceRemoved`.
    no_keymap_modifiers: HashMap<VirtualKeyboardDevice, (u32, u32, u32)>,
    /// Keycodes currently pressed via the IME grab-bypass path (`input_forward_bypassing_grab`)
    /// per virtual keyboard device, so matching releases are forwarded via the bypass path even
    /// if the IME ungrabs mid-keypress and synthesized as released if the device disconnects.
    bypassed_grab_pressed_keys: HashMap<VirtualKeyboardDevice, HashSet<Keycode>>,
}

/// Bookkeeping for active `zwlr_virtual_pointer_v1` devices so any buttons held down
/// when a virtual pointer disconnects are synthesized as released.
#[derive(Debug, Default)]
pub struct VirtualPointerState {
    pressed_buttons: HashMap<VirtualPointerDevice, HashSet<u32>>,
}

impl VirtualKeyboardState {
    /// Clear saved/active virtual keymap tracking after `leaf` reloads the seat's
    /// configured XKB keymap so an outdated saved keymap is never restored later.
    pub fn on_seat_keymap_reloaded(&mut self) {
        self.active_custom_keymap_device = None;
        self.saved_seat_keymap = None;
    }

    /// Returns `true` if a virtual keyboard's custom keymap is currently installed on
    /// the seat keyboard.
    #[must_use]
    pub const fn has_active_custom_keymap(&self) -> bool {
        self.active_custom_keymap_device.is_some()
    }

    /// Clear tracked IME grab-bypass pressed keys (e.g. when entering session lock so a
    /// `DeviceRemoved` arriving while locked cannot synthesize releases to the lock surface).
    pub fn clear_bypassed_grab_pressed_keys(&mut self) {
        self.bypassed_grab_pressed_keys.clear();
    }
}

/// Restore the seat's configured keymap (and layout) if a virtual keyboard's custom
/// keymap is currently active on the seat keyboard.
pub fn restore_seat_keymap_if_virtual(state: &mut LeafState) {
    if state.virtual_keyboard.active_custom_keymap_device.is_none() {
        return;
    }
    state.virtual_keyboard.active_custom_keymap_device = None;
    let Some((saved_keymap, saved_layout)) = state.virtual_keyboard.saved_seat_keymap.take() else {
        return;
    };
    let Some(keyboard) = state.seat.get_keyboard() else {
        return;
    };
    if let Err(err) = keyboard.set_keymap_from_keymap_file(state, saved_keymap) {
        warn!("failed to restore saved seat keymap after virtual keyboard: {err}");
        let effective_kb = keybinds::effective_keyboard_config(
            &state.config.input.keyboard,
            state.locale1_xkb.as_ref(),
        );
        let xkb_cfg = keybinds::xkb_config_from_keyboard(&effective_kb);
        if let Err(fallback_err) = keyboard.set_xkb_config(state, xkb_cfg) {
            warn!("failed to restore fallback XKB config: {fallback_err}");
            return;
        }
    }
    if saved_layout.0 != 0 {
        keyboard.with_xkb_state(state, |mut xkb_ctx| {
            let num_layouts = {
                let xkb = xkb_ctx.xkb().lock().unwrap_or_else(PoisonError::into_inner);
                xkb.layouts().count() as u32
            };
            if saved_layout.0 < num_layouts {
                xkb_ctx.set_layout(saved_layout);
            }
        });
    }
}

/// Ensure the seat keyboard has `device`'s keymap active (custom `KeymapFile` when the
/// client supplied one, or the seat's own keymap when `no_keymap` was requested).
fn ensure_virtual_keymap_active(
    state: &mut LeafState,
    device: &VirtualKeyboardDevice,
    force_reload: bool,
) {
    if state.is_session_locked() {
        return;
    }
    let Some(keyboard) = state.seat.get_keyboard() else {
        return;
    };
    match device.keymap() {
        Some(keymap_file) => {
            let already_active = !force_reload
                && state.virtual_keyboard.active_custom_keymap_device.as_ref() == Some(device);
            if already_active {
                return;
            }
            let pending_saved = if state.virtual_keyboard.saved_seat_keymap.is_none() {
                let seat_keymap = keyboard.keymap_file();
                let active_layout = keyboard.with_xkb_state(state, |xkb_ctx| {
                    xkb_ctx
                        .xkb()
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .active_layout()
                });
                Some((seat_keymap, active_layout))
            } else {
                None
            };
            if let Err(err) = keyboard.set_keymap_from_keymap_file(state, keymap_file) {
                warn!("failed to activate virtual keyboard keymap: {err}");
                return;
            }
            if let Some(saved) = pending_saved {
                state.virtual_keyboard.saved_seat_keymap = Some(saved);
            }
            state.virtual_keyboard.active_custom_keymap_device = Some(device.clone());
        }
        None => {
            restore_seat_keymap_if_virtual(state);
        }
    }
}

/// Reconcile explicit `modifiers` bits left behind by a disconnected `no_keymap` virtual
/// keyboard without disturbing modifier bits still requested by other devices.
fn reconcile_removed_no_keymap_modifiers(state: &mut LeafState, device: &VirtualKeyboardDevice) {
    let Some((dep, lat, lock)) = state.virtual_keyboard.no_keymap_modifiers.remove(device) else {
        return;
    };
    if (dep | lat | lock) == 0 {
        return;
    }

    let (mut other_dep, mut other_lat, mut other_lock) = (0u32, 0u32, 0u32);
    for &(d, l, k) in state.virtual_keyboard.no_keymap_modifiers.values() {
        other_dep |= d;
        other_lat |= l;
        other_lock |= k;
    }
    let clear_dep = dep & !other_dep;
    let clear_lat = lat & !other_lat;
    let clear_lock = lock & !other_lock;
    if (clear_dep | clear_lat | clear_lock) == 0 {
        return;
    }

    let Some(keyboard) = state.seat.get_keyboard() else {
        return;
    };
    let serialized = keyboard.modifier_state().serialized;
    keyboard.with_xkb_state(state, |mut xkb_ctx| {
        xkb_ctx.set_modifier_mask(
            serialized.depressed & !clear_dep,
            serialized.latched & !clear_lat,
            serialized.locked & !clear_lock,
            serialized.layout_effective,
        );
    });
}

impl VirtualKeyboardHandler for LeafState {
    fn process_virtual_keyboard_event(&mut self, event: InputEvent<VirtualKeyboardBackend>) {
        match event {
            InputEvent::DeviceAdded { device } => {
                debug!("virtual keyboard added: {:?}", device.keymap().is_some());
                self.reconcile_session_lock();
                if !self.is_session_locked() && device.keymap().is_some() {
                    ensure_virtual_keymap_active(self, &device, true);
                }
            }
            InputEvent::DeviceRemoved { device } => {
                debug!("virtual keyboard removed");
                self.reconcile_session_lock();
                let bypassed_keys = self
                    .virtual_keyboard
                    .bypassed_grab_pressed_keys
                    .remove(&device);
                if let Some(keyboard) = self.seat.get_keyboard() {
                    keyboard.release_source(self, device.source());
                    if !self.is_session_locked()
                        && let Some(keys) = bypassed_keys
                    {
                        let time = InputTime::from_millis(0);
                        for keycode in keys {
                            let serial = SERIAL_COUNTER.next_serial();
                            keyboard.input_forward_bypassing_grab(
                                self,
                                keycode,
                                KeyState::Released,
                                serial,
                                time,
                                true,
                            );
                        }
                    }
                }
                if self.virtual_keyboard.active_custom_keymap_device.as_ref() == Some(&device) {
                    restore_seat_keymap_if_virtual(self);
                }
                reconcile_removed_no_keymap_modifiers(self, &device);
            }
            InputEvent::Keyboard { event } => {
                let device = event.device();
                let keycode = event.key_code();
                let key_state = event.state();
                let time = event.time();

                self.reconcile_session_lock();
                self.notify_idle_activity();
                ensure_virtual_keymap_active(self, &device, false);

                let Some(keyboard) = self.seat.get_keyboard() else {
                    return;
                };

                // Security invariant: while session-locked, lock-screen keystrokes must never be
                // forwarded to an IME keyboard grab.
                if self.is_session_locked() && self.seat.input_method().keyboard_grabbed() {
                    keyboard.unset_grab(self);
                }

                // IME grab loop guard: if the virtual keyboard belongs to the client currently
                // holding the `zwp_input_method_keyboard_grab_v2` grab (e.g. fcitx5 forwarding
                // an unhandled key), bypass the grab so we never bounce the key back into the IME.
                // Also forward `Released` via the bypass path for any key previously pressed via
                // bypass, even if the IME ungrabbed mid-keypress.
                let grab_client = self.seat.input_method().keyboard_grab_client();
                let is_ime_grab_owner = !self.is_session_locked()
                    && grab_client.is_some()
                    && grab_client == device.client();
                let was_bypassed_release = if key_state == KeyState::Released {
                    let mut removed = false;
                    if let Some(keys) = self
                        .virtual_keyboard
                        .bypassed_grab_pressed_keys
                        .get_mut(&device)
                    {
                        removed = keys.remove(&keycode);
                        if keys.is_empty() {
                            self.virtual_keyboard
                                .bypassed_grab_pressed_keys
                                .remove(&device);
                        }
                    }
                    removed
                } else {
                    false
                };

                if is_ime_grab_owner || (!self.is_session_locked() && was_bypassed_release) {
                    if key_state == KeyState::Pressed {
                        self.virtual_keyboard
                            .bypassed_grab_pressed_keys
                            .entry(device)
                            .or_default()
                            .insert(keycode);
                    }
                    let serial = SERIAL_COUNTER.next_serial();
                    keyboard
                        .input_forward_bypassing_grab(self, keycode, key_state, serial, time, true);
                    let target_client = keyboard
                        .current_focus()
                        .and_then(|f| f.wl_surface())
                        .and_then(|s| s.client());
                    self.record_input_serial(target_client, serial);
                    return;
                }

                keybinds::handle_key_event_from_source(
                    self,
                    device.source(),
                    keycode,
                    key_state,
                    time,
                );
            }
            InputEvent::Special(VirtualKeyboardSpecialEvent::KeymapChanged { device }) => {
                debug!(
                    "virtual keyboard keymap changed: custom={}",
                    device.keymap().is_some()
                );
                self.reconcile_session_lock();
                if device.keymap().is_some() {
                    self.virtual_keyboard.no_keymap_modifiers.remove(&device);
                }
                if !self.is_session_locked() {
                    ensure_virtual_keymap_active(self, &device, true);
                }
            }
            InputEvent::Special(VirtualKeyboardSpecialEvent::Modifiers {
                device,
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
            }) => {
                self.reconcile_session_lock();
                if self.is_session_locked() {
                    return;
                }
                self.notify_idle_activity();
                ensure_virtual_keymap_active(self, &device, false);

                let grab_client = self.seat.input_method().keyboard_grab_client();
                let is_ime_grab_owner = grab_client.is_some() && grab_client == device.client();

                if device.keymap().is_none() {
                    self.virtual_keyboard
                        .no_keymap_modifiers
                        .insert(device, (mods_depressed, mods_latched, mods_locked));
                }

                if let Some(keyboard) = self.seat.get_keyboard() {
                    let prev_mods = keyboard.modifier_state().serialized;
                    keyboard.with_xkb_state(self, |mut xkb_ctx| {
                        xkb_ctx.set_modifier_mask(mods_depressed, mods_latched, mods_locked, group);
                    });
                    // Smithay's `with_xkb_state` dispatches `focus.modifiers(...)` directly to
                    // `internal.focus` only when `update_mask` detects a state change. When a
                    // physical modifier (e.g. Ctrl) is already depressed in `xkb.state` (having
                    // been routed to `InputMethodKeyboardGrab` rather than `focus`), the IME's
                    // virtual keyboard sending `Modifiers(Ctrl)` sees `mods_changed == false`, so
                    // forward the modifier state explicitly to `current_focus()`.
                    if is_ime_grab_owner
                        && keyboard.modifier_state().serialized == prev_mods
                        && let Some(focus) = keyboard.current_focus()
                    {
                        let seat = self.seat.clone();
                        KeyboardTarget::modifiers(
                            &focus,
                            &seat,
                            self,
                            keyboard.modifier_state(),
                            SERIAL_COUNTER.next_serial(),
                        );
                    }
                }
            }
            _ => {}
        }
    }
}

/// Compute the combined logical bounding box covering all active monitors.
#[must_use]
fn combined_output_bounds(state: &LeafState) -> Option<Rect> {
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_right = i32::MIN;
    let mut max_bottom = i32::MIN;
    let mut any = false;

    for mon in state.core.monitors.values() {
        let g = mon.geometry;
        min_x = min_x.min(g.x);
        min_y = min_y.min(g.y);
        max_right = max_right.max(g.right());
        max_bottom = max_bottom.max(g.bottom());
        any = true;
    }

    if !any {
        return None;
    }

    Some(Rect::new(
        min_x,
        min_y,
        (max_right - min_x).max(1),
        (max_bottom - min_y).max(1),
    ))
}

impl VirtualPointerHandler for LeafState {
    fn process_virtual_pointer_event(&mut self, event: InputEvent<VirtualPointerBackend>) {
        match event {
            InputEvent::DeviceAdded { .. } => {
                debug!("virtual pointer added");
            }
            InputEvent::DeviceRemoved { device } => {
                debug!("virtual pointer removed");
                if let Some(buttons) = self.virtual_pointer.pressed_buttons.remove(&device) {
                    let time = InputTime::from_millis(0);
                    for button in buttons {
                        pointer::handle_pointer_button_raw(
                            self,
                            button,
                            ButtonState::Released,
                            time,
                        );
                    }
                }
            }
            InputEvent::PointerMotion { event } => {
                pointer::handle_pointer_motion::<VirtualPointerBackend>(self, event);
            }
            InputEvent::PointerMotionAbsolute { event } => {
                let target_rect = event
                    .device()
                    .output()
                    .and_then(|output| {
                        self.outputs
                            .iter()
                            .find(|(_, o)| **o == output)
                            .and_then(|(&mid, _)| self.core.monitors.get(mid))
                            .map(|mon| mon.geometry)
                    })
                    .or_else(|| combined_output_bounds(self));

                let Some(rect) = target_rect else {
                    return;
                };

                let pos = event.position_transformed((rect.width, rect.height).into());
                let global_pos =
                    Point::from((f64::from(rect.x) + pos.x, f64::from(rect.y) + pos.y));
                let clamped = pointer::clamp_pointer_to_outputs(self, global_pos);
                pointer::handle_pointer_motion_at(self, clamped, event.time());
            }
            InputEvent::PointerButton { event } => {
                let device = event.device();
                let button = event.button_code();
                let button_state = event.state();
                match button_state {
                    ButtonState::Pressed => {
                        self.virtual_pointer
                            .pressed_buttons
                            .entry(device)
                            .or_default()
                            .insert(button);
                    }
                    ButtonState::Released => {
                        if let Some(buttons) = self.virtual_pointer.pressed_buttons.get_mut(&device)
                        {
                            buttons.remove(&button);
                            if buttons.is_empty() {
                                self.virtual_pointer.pressed_buttons.remove(&device);
                            }
                        }
                    }
                }
                pointer::handle_pointer_button_raw(self, button, button_state, event.time());
            }
            InputEvent::PointerAxis { event } => {
                pointer::handle_pointer_axis::<VirtualPointerBackend>(self, event);
            }
            _ => {}
        }
    }
}
