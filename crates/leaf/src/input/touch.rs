//! Touchscreen (`wl_touch`) coordinate mapping, hit-testing, tap-to-focus,
//! session-lock isolation, and `TouchHandle` event delivery.

use leaf_config::InputDeviceType;
use leaf_core::{CoreAction, CoreEvent, MonitorId, MonitorTarget};
use smithay::backend::input::{
    AbsolutePositionEvent, Device, Event, InputBackend, InputTime, TouchEvent, TouchSlot,
};
use smithay::input::touch::{DownEvent, MotionEvent, UpEvent};
use smithay::output::Output;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Size, Transform};
use smithay::wayland::shell::wlr_layer::KeyboardInteractivity;

use crate::handlers::xwayland;
use crate::input::pointer;
use crate::state::{LeafState, PointerFocusTarget};

/// Resolve the target monitor for touchscreen coordinate mapping:
/// 1. Matching per-device `map-to-output` from `state.touch_output_map` (keyed by `device_id` /
///    sysname) — falling back to
///    `state.config.input.resolve_device(device_name, InputDeviceType::Touch).map_to_output`
///    when uncached — when that output is currently connected,
/// 2. Global `input.touch.output` (when set and currently connected),
/// 3. Backend-supplied `output_monitor`,
/// 4. Currently focused monitor,
/// 5. First connected monitor.
#[must_use]
pub fn resolve_touch_monitor(
    state: &LeafState,
    device_id: Option<&str>,
    device_name: Option<&str>,
    output_monitor: Option<MonitorId>,
) -> Option<MonitorId> {
    let find_connected = |output_name: &str| state.core.monitor_by_name(output_name);

    // 1. Per-device `map-to-output` (cached by sysname including negative `None` entries,
    //    or resolved by device name when uncached).
    let per_device_output =
        if let Some(cached) = device_id.and_then(|id| state.touch_output_map.get(id)) {
            cached.clone()
        } else {
            device_name.and_then(|name| {
                state
                    .config
                    .input
                    .resolve_device(name, InputDeviceType::Touch)
                    .map_to_output
            })
        };
    if let Some(ref output_name) = per_device_output
        && let Some(mid) = find_connected(output_name)
    {
        return Some(mid);
    }

    // 2. Global `input.touch.output`.
    if let Some(ref output_name) = state.config.input.touch.output
        && let Some(mid) = find_connected(output_name)
    {
        return Some(mid);
    }

    // 3-5. Backend output -> focused monitor -> first connected monitor.
    output_monitor
        .or(state.core.focused_monitor)
        .or_else(|| state.core.monitors.keys().next())
}

/// Map normalized `[0.0, 1.0]` touchscreen coordinates onto global logical space using
/// [`resolve_touch_monitor`] and the target output's [`Transform`].
#[must_use]
pub fn map_touch_normalized(
    state: &LeafState,
    norm_x: f64,
    norm_y: f64,
    device_id: Option<&str>,
    device_name: Option<&str>,
    output_monitor: Option<MonitorId>,
) -> Option<Point<f64, Logical>> {
    if !norm_x.is_finite() || !norm_y.is_finite() {
        return None;
    }
    let mid = resolve_touch_monitor(state, device_id, device_name, output_monitor)?;
    let g = state.core.monitors.get(mid)?.geometry;
    let transform = state
        .outputs
        .get(&mid)
        .map_or(Transform::Normal, Output::current_transform);
    let raw_size = transform
        .invert()
        .transform_size(Size::<f64, Logical>::from((
            f64::from(g.width),
            f64::from(g.height),
        )));
    let raw_pos = Point::<f64, Logical>::from((
        norm_x.clamp(0.0, 1.0) * raw_size.w,
        norm_y.clamp(0.0, 1.0) * raw_size.h,
    ));
    let pos = transform.transform_point_in(raw_pos, &raw_size);
    let x = f64::from(g.x) + pos.x;
    let y = f64::from(g.y) + pos.y;
    (x.is_finite() && y.is_finite()).then_some(Point::from((x, y)))
}

/// Map an absolute normalized touch position onto global logical coordinates using
/// [`resolve_touch_monitor`] and the target output's [`Transform`].
fn map_touch_position<B: InputBackend, E: AbsolutePositionEvent<B>>(
    state: &LeafState,
    event: &E,
    output_monitor: Option<MonitorId>,
) -> Option<Point<f64, Logical>> {
    let monitor_id = if state.touch_output_map.is_empty() && state.config.input.devices.is_empty() {
        resolve_touch_monitor(state, None, None, output_monitor)?
    } else {
        let device = event.device();
        let dev_id = device.id();
        let dev_name = device.name();
        resolve_touch_monitor(state, Some(&dev_id), Some(&dev_name), output_monitor)?
    };
    let monitor = state.core.monitors.get(monitor_id)?;
    let g = monitor.geometry;
    let transform = state
        .outputs
        .get(&monitor_id)
        .map_or(Transform::Normal, Output::current_transform);
    let raw_size = transform
        .invert()
        .transform_size(Size::<i32, Logical>::from((g.width, g.height)));
    let pos =
        transform.transform_point_in(event.position_transformed(raw_size), &raw_size.to_f64());
    let global = Point::<f64, Logical>::from((f64::from(g.x) + pos.x, f64::from(g.y) + pos.y));
    (global.x.is_finite() && global.y.is_finite()).then_some(global)
}

/// Handle a backend `InputEvent::TouchDown` event.
pub fn handle_touch_down<B: InputBackend>(
    state: &mut LeafState,
    event: B::TouchDownEvent,
    output_monitor: Option<MonitorId>,
) {
    let Some(location) = map_touch_position::<B, _>(state, &event, output_monitor) else {
        state.notify_idle_activity();
        return;
    };
    handle_touch_down_raw(state, event.slot(), location, event.time());
}

/// Handle a backend `InputEvent::TouchMotion` event.
pub fn handle_touch_motion<B: InputBackend>(
    state: &mut LeafState,
    event: B::TouchMotionEvent,
    output_monitor: Option<MonitorId>,
) {
    let Some(location) = map_touch_position::<B, _>(state, &event, output_monitor) else {
        state.notify_idle_activity();
        return;
    };
    handle_touch_motion_raw(state, event.slot(), location, event.time());
}

/// Handle a backend `InputEvent::TouchUp` event.
pub fn handle_touch_up<B: InputBackend>(state: &mut LeafState, event: B::TouchUpEvent) {
    handle_touch_up_raw(state, event.slot(), event.time());
}

/// Handle a backend `InputEvent::TouchCancel` event.
pub fn handle_touch_cancel(state: &mut LeafState) {
    state.reconcile_session_lock();
    state.notify_idle_activity();
    if let Some(touch) = state.seat.get_touch() {
        touch.cancel(state);
    }
}

/// Handle a backend `InputEvent::TouchFrame` event.
pub fn handle_touch_frame(state: &mut LeafState) {
    state.reconcile_session_lock();
    state.notify_idle_activity();
    if let Some(touch) = state.seat.get_touch() {
        touch.frame(state);
    }
}

/// Process a touch-down at global logical `location` (used by backends and headless tests).
pub fn handle_touch_down_raw(
    state: &mut LeafState,
    slot: TouchSlot,
    location: Point<f64, Logical>,
    time: InputTime,
) {
    state.reconcile_session_lock();
    state.notify_idle_activity();
    if !location.x.is_finite() || !location.y.is_finite() {
        return;
    }

    let hit = pointer::hit_test(state, location);

    // Focus tapped window / layer / monitor when unlocked (strictly skipped while locked;
    // `hit_test` already restricts `under` to the output's lock surface when locked).
    if !state.is_session_locked() {
        if !hit.as_ref().is_some_and(|h| h.is_popup) {
            state.dismiss_popup_grabs();
        }
        if let Some(ref hit) = hit {
            if let Some((ref layer_surface, _layer, interactivity)) = hit.layer_surface {
                let had_or = !state.focus_arbiter.or_keyboard_focus_stack.is_empty();
                state.focus_arbiter.or_keyboard_focus_stack.clear();
                if interactivity == KeyboardInteractivity::OnDemand {
                    state.focus_arbiter.on_demand_layer_surface = Some(layer_surface.clone());
                    state.reevaluate_focus();
                } else {
                    if state.focus_arbiter.on_demand_layer_surface.take().is_some() || had_or {
                        state.reevaluate_focus();
                    }
                    focus_monitor_if_changed(state, hit.monitor_id);
                }
            } else if let Some((PointerFocusTarget::X11(x11), _)) = hit.surface.as_ref()
                && x11.is_override_redirect()
            {
                if xwayland::or_wants_focus(x11) {
                    state.focus_arbiter.push_or_keyboard_focus((**x11).clone());
                    state.reevaluate_focus();
                }
            } else {
                if state.focus_arbiter.clear_ephemeral_focus() {
                    state.reevaluate_focus();
                }
                if let Some(wid) = hit.window_id {
                    state.apply_core_event(CoreEvent::PointerFocusWindow { window_id: wid });
                } else {
                    focus_monitor_if_changed(state, hit.monitor_id);
                }
            }
        }
    }

    let under = hit_to_touch_surface(hit.as_ref());
    let serial = SERIAL_COUNTER.next_serial();
    let target_client = under.as_ref().and_then(|(surface, _)| surface.client());
    state.record_input_serial(target_client, serial);

    if let Some(touch) = state.seat.get_touch() {
        touch.down(
            state,
            under,
            &DownEvent {
                slot,
                location,
                serial,
                time,
            },
        );
    }
}

/// Process a touch-motion at global logical `location` (used by backends and headless tests).
pub fn handle_touch_motion_raw(
    state: &mut LeafState,
    slot: TouchSlot,
    location: Point<f64, Logical>,
    time: InputTime,
) {
    state.reconcile_session_lock();
    state.notify_idle_activity();
    if !location.x.is_finite() || !location.y.is_finite() {
        return;
    }

    let hit = pointer::hit_test(state, location);
    let under = hit_to_touch_surface(hit.as_ref());

    if let Some(touch) = state.seat.get_touch() {
        touch.motion(
            state,
            under,
            &MotionEvent {
                slot,
                location,
                time,
            },
        );
    }
}

/// Process a touch-up for `slot` (used by backends and headless tests).
pub fn handle_touch_up_raw(state: &mut LeafState, slot: TouchSlot, time: InputTime) {
    state.reconcile_session_lock();
    state.notify_idle_activity();
    let serial = SERIAL_COUNTER.next_serial();
    if let Some(touch) = state.seat.get_touch() {
        touch.up(state, &UpEvent { slot, serial, time });
    }
}

fn hit_to_touch_surface(
    hit: Option<&pointer::HitTestResult>,
) -> Option<(WlSurface, Point<f64, Logical>)> {
    hit.and_then(|h| h.surface.as_ref())
        .and_then(|(target, origin)| target.wl_surface().map(|s| (s, *origin)))
}

fn focus_monitor_if_changed(state: &mut LeafState, monitor_id: MonitorId) {
    if state.core.focused_monitor != Some(monitor_id)
        && let Some(mon_name) = state
            .core
            .monitors
            .get(monitor_id)
            .map(|m| m.output_name.clone())
    {
        let _ = state.apply_core_action(CoreAction::FocusMonitor {
            target: MonitorTarget::Name(mon_name),
        });
    }
}
