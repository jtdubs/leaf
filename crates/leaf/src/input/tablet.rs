//! Graphics tablet (`zwp_tablet_v2` / `zwp_tablet_tool_v2`) coordinate mapping,
//! surface hit-testing, tap-to-focus, session-lock suppression, and `TabletToolHandle`
//! event delivery.
//!
//! Note: Pinned Smithay (`cb93115`) implements `zwp_tablet_v2` and `zwp_tablet_tool_v2`
//! (stylus/pen/eraser/brush/pencil/airbrush/mouse/lens), not `zwp_tablet_pad_v2`.

use leaf_core::{CoreAction, CoreEvent, MonitorId, MonitorTarget};
use smithay::backend::input::{
    AbsolutePositionEvent, ButtonState, Device, Event, InputBackend, InputTime, ProximityState,
    TabletToolButtonEvent, TabletToolDescriptor, TabletToolEvent, TabletToolProximityEvent,
    TabletToolTipEvent, TabletToolTipState,
};
use smithay::input::tablet::tool::{
    AxisFrame, ButtonEvent, DownEvent, MotionEvent, ProximityInEvent, ProximityOutEvent, UpEvent,
};
use smithay::input::tablet::{TabletDescriptor, TabletSeatTrait};
use smithay::output::Output;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Size, Transform};
use smithay::wayland::shell::wlr_layer::KeyboardInteractivity;

use crate::handlers::{pointer_constraints, xwayland};
use crate::input::pointer;
use crate::state::{LeafState, PointerFocusTarget};

/// Resolve the target monitor for tablet coordinate mapping:
/// 1. Configured `input.tablet.output` (when set and currently connected),
/// 2. Backend-supplied `output_monitor`,
/// 3. Currently focused monitor,
/// 4. First connected monitor.
#[must_use]
pub fn resolve_tablet_monitor(
    state: &LeafState,
    output_monitor: Option<MonitorId>,
) -> Option<MonitorId> {
    if let Some(ref output_name) = state.config.input.tablet.output
        && let Some(mid) = state.core.monitor_by_name(output_name)
    {
        return Some(mid);
    }
    output_monitor
        .or(state.core.focused_monitor)
        .or_else(|| state.core.monitors.keys().next())
}

/// Apply tablet physical aspect-ratio preservation (matching mutter/niri "keep aspect ratio")
/// in pre-transform coordinates and then apply `transform` into logical output space.
fn map_raw_tablet_point(
    mut raw_pos: Point<f64, Logical>,
    raw_size: Size<f64, Logical>,
    transform: Transform,
    tablet_size: Option<(f64, f64)>,
) -> Point<f64, Logical> {
    if let Some((tab_w, tab_h)) = tablet_size
        && tab_w > 0.0
        && tab_h > 0.0
        && raw_size.w > 0.0
        && raw_size.h > 0.0
    {
        let tablet_aspect = tab_w / tab_h;
        let output_aspect = raw_size.w / raw_size.h;
        let ratio = tablet_aspect / output_aspect;
        if ratio > 1.0 {
            raw_pos.x *= ratio;
        } else {
            raw_pos.y /= ratio;
        }
    }
    raw_pos.x = raw_pos.x.clamp(0.0, raw_size.w);
    raw_pos.y = raw_pos.y.clamp(0.0, raw_size.h);
    transform.transform_point_in(raw_pos, &raw_size)
}

/// Map normalized `[0.0, 1.0]` tablet coordinates onto global logical space using
/// [`resolve_tablet_monitor`], the target output's [`Transform`], and optional physical tablet
/// dimensions from `state.tablet_sizes` (keyed by `device_id`).
#[must_use]
pub fn map_tablet_normalized(
    state: &LeafState,
    norm_x: f64,
    norm_y: f64,
    device_id: Option<&str>,
    output_monitor: Option<MonitorId>,
) -> Option<Point<f64, Logical>> {
    if !norm_x.is_finite() || !norm_y.is_finite() {
        return None;
    }
    let mid = resolve_tablet_monitor(state, output_monitor)?;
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
    let tablet_size = device_id.and_then(|id| state.tablet_sizes.get(id).copied());
    let pos = map_raw_tablet_point(raw_pos, raw_size, transform, tablet_size);
    let x = f64::from(g.x) + pos.x;
    let y = f64::from(g.y) + pos.y;
    (x.is_finite() && y.is_finite()).then_some(Point::from((x, y)))
}

fn map_tablet_position<B: InputBackend, E: AbsolutePositionEvent<B>>(
    state: &LeafState,
    event: &E,
    output_monitor: Option<MonitorId>,
) -> Option<Point<f64, Logical>> {
    let mid = resolve_tablet_monitor(state, output_monitor)?;
    let g = state.core.monitors.get(mid)?.geometry;
    let transform = state
        .outputs
        .get(&mid)
        .map_or(Transform::Normal, Output::current_transform);
    let raw_size_i32 = transform
        .invert()
        .transform_size(Size::<i32, Logical>::from((g.width, g.height)));
    let raw_pos = event.position_transformed(raw_size_i32);
    let tablet_size = if state.tablet_sizes.is_empty() {
        None
    } else {
        let dev_id = event.device().id();
        state.tablet_sizes.get(&dev_id).copied()
    };
    let pos = map_raw_tablet_point(raw_pos, raw_size_i32.to_f64(), transform, tablet_size);
    let global = Point::<f64, Logical>::from((f64::from(g.x) + pos.x, f64::from(g.y) + pos.y));
    (global.x.is_finite() && global.y.is_finite()).then_some(global)
}

fn extract_axis_frame<B: InputBackend, E: TabletToolEvent<B>>(event: &E) -> Option<AxisFrame> {
    let mut frame = AxisFrame::new();
    let mut any = false;

    if event.pressure_has_changed() {
        frame = frame.pressure(event.pressure());
        any = true;
    }
    if event.distance_has_changed() {
        frame = frame.distance(event.distance());
        any = true;
    }
    if event.tilt_has_changed() {
        let (tx, ty) = event.tilt();
        frame = frame.tilt(tx, ty);
        any = true;
    }
    if event.rotation_has_changed() {
        frame = frame.rotation(event.rotation());
        any = true;
    }
    if event.slider_has_changed() {
        frame = frame.slider(event.slider_position());
        any = true;
    }
    if event.wheel_has_changed() {
        frame = frame.wheel(event.wheel_delta(), event.wheel_delta_discrete());
        any = true;
    }

    any.then_some(frame)
}

/// Terminate proximity for all currently active tablet tools (called on session lock and
/// VT session pause so clients receive `up`/`button release`/`proximity_out`/`frame` cleanly).
pub fn cancel_all_tools(state: &mut LeafState) {
    let tools: Vec<_> = state.seat.tablet_seat().get_tools().into_values().collect();
    let time = InputTime::from_millis(0);
    for tool in tools {
        if tool.current_tablet().is_some() {
            let serial = SERIAL_COUNTER.next_serial();
            tool.proximity_out(state, &ProximityOutEvent { serial, time });
            tool.frame(state, time);
        }
    }
}

/// Handle a backend `InputEvent::TabletToolProximity` event.
pub fn handle_tablet_tool_proximity<B: InputBackend>(
    state: &mut LeafState,
    event: B::TabletToolProximityEvent,
    output_monitor: Option<MonitorId>,
) {
    let tablet_desc = TabletDescriptor::from(&event.device());
    let tool_desc = event.tool();
    let proximity_state = event.state();
    let time = event.time();
    let axis = extract_axis_frame::<B, _>(&event);

    let location = match proximity_state {
        ProximityState::In => {
            let Some(loc) = map_tablet_position::<B, _>(state, &event, output_monitor) else {
                state.notify_idle_activity();
                return;
            };
            loc
        }
        ProximityState::Out => Point::from((0.0, 0.0)),
    };

    handle_tablet_tool_proximity_raw(
        state,
        &tablet_desc,
        &tool_desc,
        proximity_state,
        location,
        axis,
        time,
    );
}

/// Handle a backend `InputEvent::TabletToolAxis` event.
pub fn handle_tablet_tool_axis<B: InputBackend>(
    state: &mut LeafState,
    event: B::TabletToolAxisEvent,
    output_monitor: Option<MonitorId>,
) {
    let Some(location) = map_tablet_position::<B, _>(state, &event, output_monitor) else {
        state.notify_idle_activity();
        return;
    };
    let tool_desc = event.tool();
    let axis = extract_axis_frame::<B, _>(&event);
    handle_tablet_tool_axis_raw(state, &tool_desc, location, axis, event.time());
}

/// Handle a backend `InputEvent::TabletToolTip` event.
pub fn handle_tablet_tool_tip<B: InputBackend>(
    state: &mut LeafState,
    event: B::TabletToolTipEvent,
    output_monitor: Option<MonitorId>,
) {
    let Some(location) = map_tablet_position::<B, _>(state, &event, output_monitor) else {
        state.notify_idle_activity();
        return;
    };
    let tool_desc = event.tool();
    let axis = extract_axis_frame::<B, _>(&event);
    handle_tablet_tool_tip_raw(
        state,
        &tool_desc,
        event.tip_state(),
        location,
        axis,
        event.time(),
    );
}

/// Handle a backend `InputEvent::TabletToolButton` event.
pub fn handle_tablet_tool_button<B: InputBackend>(
    state: &mut LeafState,
    event: B::TabletToolButtonEvent,
) {
    let tool_desc = event.tool();
    handle_tablet_tool_button_raw(
        state,
        &tool_desc,
        event.button(),
        event.button_state(),
        event.time(),
    );
}

/// Process a tablet tool proximity event at global logical `location` (used by backends and
/// headless integration tests).
pub fn handle_tablet_tool_proximity_raw(
    state: &mut LeafState,
    tablet_desc: &TabletDescriptor,
    tool_desc: &TabletToolDescriptor,
    proximity_state: ProximityState,
    location: Point<f64, Logical>,
    axis: Option<AxisFrame>,
    time: InputTime,
) {
    state.reconcile_session_lock();
    state.notify_idle_activity();

    match proximity_state {
        ProximityState::In => {
            if state.is_session_locked() || !location.x.is_finite() || !location.y.is_finite() {
                return;
            }

            let tablet_seat = state.seat.tablet_seat();
            let dh = state.display_handle.clone();
            let tablet = tablet_seat
                .get_tablet(tablet_desc)
                .unwrap_or_else(|| tablet_seat.add_wp_tablet(&dh, tablet_desc));
            let tool = tablet_seat
                .get_tool(tool_desc)
                .unwrap_or_else(|| tablet_seat.add_wp_tool(state, &dh, tool_desc));

            pointer_constraints::deactivate_active_constraint(state, false);
            if state.pointer.grab.is_some() {
                pointer::cancel_active_grab(state);
            }
            state.pointer.location = location;
            state.request_cursor_redraw();

            let hit = pointer::hit_test(state, location);
            let under = hit_to_tablet_surface(hit.as_ref());
            let serial = SERIAL_COUNTER.next_serial();

            tool.proximity_in(
                state,
                under,
                tablet,
                &ProximityInEvent {
                    location,
                    axis,
                    serial,
                    time,
                },
            );
            tool.frame(state, time);
        }
        ProximityState::Out => {
            let Some(tool) = state.seat.tablet_seat().get_tool(tool_desc) else {
                return;
            };
            if tool.current_tablet().is_some() {
                let serial = SERIAL_COUNTER.next_serial();
                tool.proximity_out(state, &ProximityOutEvent { serial, time });
                tool.frame(state, time);
            }
        }
    }
}

/// Process a tablet tool axis/motion event at global logical `location` (used by backends and
/// headless integration tests).
pub fn handle_tablet_tool_axis_raw(
    state: &mut LeafState,
    tool_desc: &TabletToolDescriptor,
    location: Point<f64, Logical>,
    axis: Option<AxisFrame>,
    time: InputTime,
) {
    state.reconcile_session_lock();
    state.notify_idle_activity();
    if state.is_session_locked() || !location.x.is_finite() || !location.y.is_finite() {
        return;
    }

    let Some(tool) = state.seat.tablet_seat().get_tool(tool_desc) else {
        return;
    };
    if tool.current_tablet().is_none() {
        return;
    }

    state.pointer.location = location;
    state.request_cursor_redraw();

    let hit = pointer::hit_test(state, location);
    let under = hit_to_tablet_surface(hit.as_ref());
    let serial = SERIAL_COUNTER.next_serial();

    tool.motion(
        state,
        under,
        &MotionEvent {
            location,
            serial,
            time,
        },
    );
    if let Some(frame) = axis {
        tool.axis(state, frame);
    }
    tool.frame(state, time);
}

/// Process a tablet tool tip contact event at global logical `location` (used by backends and
/// headless integration tests).
pub fn handle_tablet_tool_tip_raw(
    state: &mut LeafState,
    tool_desc: &TabletToolDescriptor,
    tip_state: TabletToolTipState,
    location: Point<f64, Logical>,
    axis: Option<AxisFrame>,
    time: InputTime,
) {
    state.reconcile_session_lock();
    state.notify_idle_activity();
    if state.is_session_locked() || !location.x.is_finite() || !location.y.is_finite() {
        return;
    }

    let Some(tool) = state.seat.tablet_seat().get_tool(tool_desc) else {
        return;
    };
    if tool.current_tablet().is_none() {
        return;
    }

    pointer_constraints::deactivate_active_constraint(state, false);
    if state.pointer.grab.is_some() {
        pointer::cancel_active_grab(state);
    }
    state.pointer.location = location;
    state.request_cursor_redraw();

    let hit = pointer::hit_test(state, location);
    let under = hit_to_tablet_surface(hit.as_ref());
    let serial = SERIAL_COUNTER.next_serial();

    if tip_state == TabletToolTipState::Down {
        focus_hit_surface(state, hit.as_ref());
        let target_client = under.as_ref().and_then(|(surface, _)| surface.client());
        state.record_input_serial(target_client, serial);
    }

    tool.motion(
        state,
        under,
        &MotionEvent {
            location,
            serial,
            time,
        },
    );
    if let Some(frame) = axis {
        tool.axis(state, frame);
    }
    match tip_state {
        TabletToolTipState::Down => tool.down(state, &DownEvent { serial, time }),
        TabletToolTipState::Up => tool.up(state, &UpEvent { serial, time }),
    }
    tool.frame(state, time);
}

/// Process a tablet tool button event (used by backends and headless integration tests).
pub fn handle_tablet_tool_button_raw(
    state: &mut LeafState,
    tool_desc: &TabletToolDescriptor,
    button: u32,
    button_state: ButtonState,
    time: InputTime,
) {
    state.reconcile_session_lock();
    state.notify_idle_activity();
    if state.is_session_locked() {
        return;
    }

    let Some(tool) = state.seat.tablet_seat().get_tool(tool_desc) else {
        return;
    };
    if tool.current_tablet().is_none() {
        return;
    }

    let serial = SERIAL_COUNTER.next_serial();
    if button_state == ButtonState::Pressed {
        let target_client = tool
            .current_location()
            .and_then(|loc| pointer::hit_test(state, loc))
            .and_then(|hit| hit_to_tablet_surface(Some(&hit)))
            .and_then(|(surface, _)| surface.client());
        state.record_input_serial(target_client, serial);
    }

    tool.button(
        state,
        &ButtonEvent {
            serial,
            button,
            state: button_state,
            time,
        },
    );
    tool.frame(state, time);
}

fn hit_to_tablet_surface(
    hit: Option<&pointer::HitTestResult>,
) -> Option<(WlSurface, Point<f64, Logical>)> {
    hit.and_then(|h| h.surface.as_ref())
        .and_then(|(target, origin)| target.wl_surface().map(|s| (s, *origin)))
}

fn focus_hit_surface(state: &mut LeafState, hit: Option<&pointer::HitTestResult>) {
    if !hit.is_some_and(|h| h.is_popup) {
        state.dismiss_popup_grabs();
    }
    if let Some(hit) = hit {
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
