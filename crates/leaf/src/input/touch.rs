//! Touchscreen (`wl_touch`) coordinate mapping, hit-testing, tap-to-focus,
//! session-lock isolation, and `TouchHandle` event delivery.

use leaf_core::{CoreAction, CoreEvent, MonitorId, MonitorTarget};
use smithay::backend::input::{
    AbsolutePositionEvent, Event, InputBackend, InputTime, TouchEvent, TouchSlot,
};
use smithay::input::touch::{DownEvent, MotionEvent, UpEvent};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use smithay::wayland::shell::wlr_layer::KeyboardInteractivity;

use crate::input::pointer;
use crate::state::LeafState;

/// Map an absolute normalized touch position onto global logical coordinates using
/// `output_monitor` (falling back to the focused or first connected monitor).
fn map_touch_position<B: InputBackend, E: AbsolutePositionEvent<B>>(
    state: &LeafState,
    event: &E,
    output_monitor: Option<MonitorId>,
) -> Option<Point<f64, Logical>> {
    let monitor_id = output_monitor
        .or(state.core.focused_monitor)
        .or_else(|| state.core.monitors.keys().next())?;
    let monitor = state.core.monitors.get(monitor_id)?;
    let g = monitor.geometry;
    let pos = event.position_transformed((g.width, g.height).into());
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
                if interactivity == KeyboardInteractivity::OnDemand {
                    state.focus_arbiter.on_demand_layer_surface = Some(layer_surface.clone());
                    state.reevaluate_focus();
                } else {
                    if state.focus_arbiter.on_demand_layer_surface.is_some() {
                        state.focus_arbiter.on_demand_layer_surface = None;
                        state.reevaluate_focus();
                    }
                    focus_monitor_if_changed(state, hit.monitor_id);
                }
            } else {
                if state.focus_arbiter.on_demand_layer_surface.is_some() {
                    state.focus_arbiter.on_demand_layer_surface = None;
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
