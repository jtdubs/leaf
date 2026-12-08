//! Pointer hit-testing, click-to-focus, `focus_follows_mouse`, interactive move/resize,
//! tiled drag-to-reposition (`RepositionNode`) with drop-zone preview, direct split-divider
//! dragging, cursor shape updates, and configure-coalescing coordination.

mod clamp;
mod grab;
mod hit_test;

use std::collections::{HashMap, HashSet};

use leaf_config::{InputDeviceType, Modifier};
use leaf_core::{
    CoreAction, CoreEvent, FocusDirection, FocusTarget, MonitorId, MonitorTarget, Rect, SplitAxis,
    WindowId, WorkspaceLayout,
};
use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, ButtonState, Device, Event, InputBackend, InputTime,
    PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, CursorIcon, CursorImageStatus, MotionEvent, RelativeMotionEvent,
};
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use smithay::wayland::shell::wlr_layer::KeyboardInteractivity;

use crate::handlers::pointer_constraints::{self, ActiveConstraint};
use crate::handlers::shortcuts_inhibit;
use crate::handlers::toplevel_drag;
use crate::input::keybinds;
use crate::state::LeafState;

pub(crate) use self::clamp::{
    clamp_pointer_to_outputs, clamp_pointer_to_outputs_from, rect_contains_f64,
};
pub use self::grab::{
    DropPreview, PointerGrab, TiledAxisResize, cancel_active_grab,
    cancel_geometry_dependent_grab_for_monitor, cancel_grab_if_invalidated, compute_drop_placement,
};
pub(crate) use self::hit_test::window_surface_origin;
pub use self::hit_test::{HitTestResult, hit_test, hit_test_divider, monitor_at};

use self::grab::{
    compute_marquee_preview, finish_active_grab, normalized_drag_rect, try_start_divider_drag,
    try_start_mod_drag, update_active_grab,
};
use self::hit_test::{hit_test_and_layout, hit_test_and_layout_on_monitor};

/// Linux evdev button code for primary (left) mouse button.
pub const BTN_LEFT: u32 = 0x110;
/// Linux evdev button code for secondary (right) mouse button.
pub const BTN_RIGHT: u32 = 0x111;
/// Linux evdev button code for middle mouse button.
pub const BTN_MIDDLE: u32 = 0x112;

/// Active compositor-owned interactive pointer grab paired with the evdev button code
/// that initiated it.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivePointerGrab {
    /// Evdev button code that initiated this grab (e.g. `BTN_LEFT`, `BTN_RIGHT`).
    pub button: u32,
    /// Grab kind and per-grab tracking state.
    pub kind: PointerGrab,
}

/// Runtime pointer tracking state owned by [`LeafState`].
#[derive(Debug, Clone, Default)]
pub struct PointerState {
    /// Current pointer location in global logical coordinates.
    pub location: Point<f64, Logical>,
    /// Last raw absolute pointer coordinate (used by `winit`/headless to compute frame-to-frame
    /// relative deltas even when `location` is pinned by a pointer lock).
    pub last_absolute_location: Option<Point<f64, Logical>>,
    /// Active compositor interactive grab, if any.
    pub grab: Option<ActivePointerGrab>,
    /// Last hovered window (used to debounce `focus_follows_mouse`).
    pub last_hovered_window: Option<WindowId>,
    /// Last hovered monitor (used to debounce empty-monitor `focus_follows_mouse`).
    pub last_hovered_monitor: Option<MonitorId>,
    /// Whether the compositor is currently overriding the cursor shape (e.g. divider hover/grab).
    pub compositor_cursor_override: bool,
    /// Last monitor that rendered the cursor (cleared on cross-monitor transitions so no ghost
    /// cursor remains on the previous output).
    pub last_cursor_monitor: Option<MonitorId>,
    /// Pointer button codes whose `Pressed` event was intercepted by the compositor so
    /// their matching `Released` event is also suppressed (zero button-leak to clients).
    pub suppressed_buttons: HashSet<u32>,
    /// Pointer button codes currently held down on the seat (used to validate client-initiated
    /// interactive move/resize requests).
    pub pressed_buttons: HashSet<u32>,
    /// Per-device effective `scroll_factor` keyed by `Device::id()` (libinput sysname), populated
    /// by `LibinputDeviceTracker` on `DeviceAdded` and refreshed on live config reload.
    pub device_scroll_factors: HashMap<String, f64>,
}

impl PointerState {
    /// If a tiled drag-to-reposition drop preview is active on `monitor_id`, return its rect.
    #[must_use]
    pub fn drop_preview_rect_for_monitor(&self, monitor_id: MonitorId) -> Option<Rect> {
        match &self.grab {
            Some(ActivePointerGrab {
                kind:
                    PointerGrab::RepositionTiled {
                        drop_target: Some(preview),
                        ..
                    },
                ..
            }) if preview.monitor_id == monitor_id => Some(preview.preview_rect),
            _ => None,
        }
    }

    /// If a `Shift + left-drag` marquee selection preview is active on `monitor_id`, return its snapped rect.
    #[must_use]
    pub fn marquee_preview_rect_for_monitor(&self, monitor_id: MonitorId) -> Option<Rect> {
        match &self.grab {
            Some(ActivePointerGrab {
                kind:
                    PointerGrab::MarqueeSelect {
                        monitor_id: mid,
                        preview_rect,
                        ..
                    },
                ..
            }) if *mid == monitor_id => *preview_rect,
            _ => None,
        }
    }
}

/// Handle a relative pointer motion event from a backend (e.g. `libinput`).
pub fn handle_pointer_motion<B: InputBackend>(state: &mut LeafState, event: B::PointerMotionEvent) {
    handle_pointer_motion_relative(state, event.delta(), event.delta_unaccel(), event.time());
}

/// Process a relative pointer motion delta (used by `libinput` backend and tests).
pub fn handle_pointer_motion_relative(
    state: &mut LeafState,
    delta: Point<f64, Logical>,
    delta_unaccel: Point<f64, Logical>,
    time: InputTime,
) {
    if !delta.x.is_finite()
        || !delta.y.is_finite()
        || !delta_unaccel.x.is_finite()
        || !delta_unaccel.y.is_finite()
    {
        return;
    }
    state.pointer.last_absolute_location = None;
    let prev = state.pointer.location;
    let target = Point::from((prev.x + delta.x, prev.y + delta.y));
    if !target.x.is_finite() || !target.y.is_finite() {
        return;
    }
    let candidate = clamp_pointer_to_outputs_from(state, Some(prev), target);
    handle_pointer_motion_inner(state, candidate, delta, delta_unaccel, time);
}

/// Handle an absolute pointer motion event from a backend (e.g. `winit`).
pub fn handle_pointer_motion_absolute<B: InputBackend>(
    state: &mut LeafState,
    event: B::PointerMotionAbsoluteEvent,
    output_monitor: Option<MonitorId>,
) {
    let monitor_id = output_monitor.or(state.core.focused_monitor);
    let Some(monitor) = monitor_id.and_then(|mid| state.core.monitors.get(mid)) else {
        return;
    };
    let g = monitor.geometry;
    let pos = event.position_transformed((g.width, g.height).into());
    let global_pos = Point::from((f64::from(g.x) + pos.x, f64::from(g.y) + pos.y));
    handle_pointer_motion_at(state, global_pos, event.time());
}

/// Process pointer motion to global logical coordinate `location` (used by backends & tests).
pub fn handle_pointer_motion_at(
    state: &mut LeafState,
    location: Point<f64, Logical>,
    time: InputTime,
) {
    if !location.x.is_finite() || !location.y.is_finite() {
        return;
    }
    let prev = state
        .pointer
        .last_absolute_location
        .unwrap_or(state.pointer.location);
    let delta = Point::from((location.x - prev.x, location.y - prev.y));
    if !delta.x.is_finite() || !delta.y.is_finite() {
        return;
    }
    state.pointer.last_absolute_location = Some(location);
    handle_pointer_motion_inner(state, location, delta, delta, time);
}

fn handle_pointer_motion_inner(
    state: &mut LeafState,
    location: Point<f64, Logical>,
    delta: Point<f64, Logical>,
    delta_unaccel: Point<f64, Logical>,
    time: InputTime,
) {
    state.reconcile_session_lock();
    state.notify_idle_activity();
    state.on_pointer_activity();

    if state.is_session_locked() {
        state.pointer.location = location;
        state.request_cursor_redraw();
        pointer_constraints::deactivate_active_constraint(state, false);
        if state.pointer.grab.is_some() {
            cancel_active_grab(state);
        }
        if state.pointer.compositor_cursor_override {
            clear_compositor_cursor(state);
        }
        let hit = hit_test(state, location);
        if let Some(pointer) = state.seat.get_pointer() {
            let serial = SERIAL_COUNTER.next_serial();
            let under = hit.and_then(|h| h.surface);
            pointer.motion(
                state,
                under,
                &MotionEvent {
                    location,
                    serial,
                    time,
                },
            );
            pointer.frame(state);
        }
        return;
    }

    if state.pointer.grab.is_some() {
        state.pointer.location = location;
        state.request_cursor_redraw();
        pointer_constraints::deactivate_active_constraint(state, false);
        update_active_grab(state, location);
        return;
    }

    // Enforce active `zwp_pointer_constraints_v1` lock or confinement.
    if let Some(active) = pointer_constraints::active_constraint(state, location) {
        match active {
            ActiveConstraint::Locked { target } => {
                // Pointer stays pinned at `state.pointer.location`; deliver relative motion only.
                if let Some(pointer) = state.seat.get_pointer() {
                    pointer.relative_motion(
                        state,
                        Some((target, Point::from((0.0, 0.0)))),
                        &RelativeMotionEvent {
                            delta,
                            delta_unaccel,
                            time,
                        },
                    );
                    pointer.frame(state);
                }
                return;
            }
            ActiveConstraint::Confined {
                target,
                origin,
                clamped_local,
            } => {
                let clamped_global = clamp_pointer_to_outputs(
                    state,
                    Point::from((origin.x + clamped_local.x, origin.y + clamped_local.y)),
                );
                state.pointer.location = clamped_global;
                state.request_cursor_redraw();

                if let Some(pointer) = state.seat.get_pointer() {
                    let serial = SERIAL_COUNTER.next_serial();
                    pointer.motion(
                        state,
                        Some((target.clone(), origin)),
                        &MotionEvent {
                            location: clamped_global,
                            serial,
                            time,
                        },
                    );
                    pointer.relative_motion(
                        state,
                        Some((target, origin)),
                        &RelativeMotionEvent {
                            delta,
                            delta_unaccel,
                            time,
                        },
                    );
                    pointer.frame(state);
                }
                return;
            }
        }
    }

    state.pointer.location = location;
    toplevel_drag::on_pointer_motion(state, location);
    let current_monitor = monitor_at(state, location);
    state.request_cursor_redraw_on(current_monitor);

    // Single-pass layout + hit-test reused for divider hover cursor, `focus_follows_mouse`,
    // and client pointer forwarding.
    let (hit, layout) = match current_monitor
        .and_then(|mid| hit_test_and_layout_on_monitor(state, mid, location))
    {
        Some((hit, layout)) => (Some(hit), layout),
        None => (None, None),
    };

    let seat_pointer_grabbed = state
        .seat
        .get_pointer()
        .is_some_and(|pointer| pointer.is_grabbed());

    if !seat_pointer_grabbed {
        update_hover_cursor_with_hit(state, location, hit.as_ref(), layout.as_deref());

        let hovered_window = hit.as_ref().and_then(|h| h.window_id);
        let prev_hovered_window = state.pointer.last_hovered_window;
        let prev_hovered_monitor = state.pointer.last_hovered_monitor;
        state.pointer.last_hovered_window = hovered_window;
        state.pointer.last_hovered_monitor = current_monitor;

        if state.config.general.focus_follows_mouse {
            if let Some(wid) = hovered_window {
                if prev_hovered_window != Some(wid) {
                    if state.core.derived_focused_window() != Some(wid) {
                        state.apply_core_event(CoreEvent::PointerFocusWindow { window_id: wid });
                    } else if state.focus_arbiter.on_demand_layer_surface.is_some() {
                        state.focus_arbiter.on_demand_layer_surface = None;
                        state.reevaluate_focus();
                    }
                }
            } else if !hit
                .as_ref()
                .is_some_and(|h| h.is_above_workspace_layer() || h.is_popup)
                && let Some(mid) = current_monitor
                && prev_hovered_monitor != Some(mid)
                && state.core.focused_monitor != Some(mid)
                && let Some(mon_name) = state.core.monitors.get(mid).map(|m| m.output_name.clone())
            {
                if state.focus_arbiter.on_demand_layer_surface.is_some() {
                    state.focus_arbiter.on_demand_layer_surface = None;
                }
                let _ = state.apply_core_action(CoreAction::FocusMonitor {
                    target: MonitorTarget::Name(mon_name),
                });
            }
        }
    } else if state.pointer.compositor_cursor_override {
        clear_compositor_cursor(state);
    }

    if let Some(pointer) = state.seat.get_pointer() {
        let serial = SERIAL_COUNTER.next_serial();
        let under = hit.and_then(|h| h.surface);
        pointer.motion(
            state,
            under.clone(),
            &MotionEvent {
                location,
                serial,
                time,
            },
        );
        pointer.relative_motion(
            state,
            under,
            &RelativeMotionEvent {
                delta,
                delta_unaccel,
                time,
            },
        );
        pointer.frame(state);
    }

    // Activate any pending pointer constraint whose region the pointer just entered.
    pointer_constraints::sync_pointer_constraint(state);
}

/// Warp the compositor pointer to `target` (clamped to outputs) without triggering
/// `focus-follows-mouse` loopback or un-hiding a typing-hidden cursor.
///
/// Updates `last_hovered_window` and `last_hovered_monitor`, requests a cursor redraw,
/// delivers updated `wl_pointer.motion` to the surface under the warped coordinate, and
/// synchronizes pointer constraints.
pub fn warp_pointer_to(state: &mut LeafState, target: Point<f64, Logical>) {
    let location = clamp_pointer_to_outputs(state, target);
    state.pointer.location = location;
    state.pointer.last_absolute_location = Some(location);

    let current_monitor = monitor_at(state, location);
    let (hit, layout) = match current_monitor
        .and_then(|mid| hit_test_and_layout_on_monitor(state, mid, location))
    {
        Some((hit, layout)) => (Some(hit), layout),
        None => (None, None),
    };

    // Update hover debounce state so `focus-follows-mouse` never bounces focus back.
    state.pointer.last_hovered_window = hit.as_ref().and_then(|h| h.window_id);
    state.pointer.last_hovered_monitor = current_monitor;

    let seat_pointer_grabbed = state
        .seat
        .get_pointer()
        .is_some_and(|pointer| pointer.is_grabbed());
    if !seat_pointer_grabbed {
        update_hover_cursor_with_hit(state, location, hit.as_ref(), layout.as_deref());
    }
    state.request_cursor_redraw_on(current_monitor);

    if let Some(pointer) = state.seat.get_pointer() {
        let serial = SERIAL_COUNTER.next_serial();
        let under = hit.and_then(|h| h.surface);
        pointer.motion(
            state,
            under,
            &MotionEvent {
                location,
                serial,
                time: InputTime::from_millis(0),
            },
        );
        pointer.frame(state);
    }

    pointer_constraints::sync_pointer_constraint(state);
}

/// Handle a pointer button event from a backend.
pub fn handle_pointer_button<B: InputBackend>(state: &mut LeafState, event: B::PointerButtonEvent) {
    handle_pointer_button_raw(state, event.button_code(), event.state(), event.time());
}

/// Process a pointer button press/release by raw evdev button code (used by backends & tests).
pub fn handle_pointer_button_raw(
    state: &mut LeafState,
    button: u32,
    button_state: ButtonState,
    time: InputTime,
) {
    state.reconcile_session_lock();
    state.notify_idle_activity();
    state.on_pointer_activity();
    match button_state {
        ButtonState::Pressed => {
            state.pointer.pressed_buttons.insert(button);
        }
        ButtonState::Released => {
            state.pointer.pressed_buttons.remove(&button);
        }
    }
    let pos = state.pointer.location;

    if state.is_session_locked() {
        if button_state == ButtonState::Released {
            let suppressed = state.pointer.suppressed_buttons.remove(&button);
            if state.pointer.grab.is_some() {
                cancel_active_grab(state);
            }
            if suppressed {
                return;
            }
        }
        // Forward button events strictly to the currently focused lock surface (if any).
        if let Some(pointer) = state.seat.get_pointer() {
            let serial = SERIAL_COUNTER.next_serial();
            pointer.button(
                state,
                &ButtonEvent {
                    button,
                    state: button_state,
                    serial,
                    time,
                },
            );
            pointer.frame(state);
        }
        return;
    }

    if button_state == ButtonState::Released {
        let was_suppressed = state.pointer.suppressed_buttons.remove(&button);
        if let Some(active) = &state.pointer.grab
            && button == active.button
        {
            finish_active_grab(state);
            return;
        }
        if was_suppressed {
            return;
        }
    }

    if button_state == ButtonState::Pressed {
        // While a compositor grab is active, swallow all concurrent button presses so a
        // secondary button can neither overwrite the active grab (leaking
        // `interactive_resize_active`) nor leak through to clients underneath.
        if state.pointer.grab.is_some() {
            state.pointer.suppressed_buttons.insert(button);
            return;
        }

        let interaction_active = is_interaction_mode_active(state);
        let (hit, layout) = match hit_test_and_layout(state, pos) {
            Some((hit, layout)) => (Some(hit), layout),
            None => (None, None),
        };

        if !hit.as_ref().is_some_and(|h| h.is_popup) {
            state.dismiss_popup_grabs();
        }

        // 1. Unified Normal / Quasi-Normal pointer gestures (Mod4 held OR Latched Normal):
        //    - `Middle-click`: focus clicked leaf and toggle persistent `Mark` (`Space`)
        //    - `Shift + left-drag`: marquee range select (`select_marquee` LCA)
        //    - `Left-click/drag` or `Right-drag`: select/move/reposition or resize
        if interaction_active {
            if button == BTN_MIDDLE {
                state.pointer.suppressed_buttons.insert(button);
                if focus_tiled_or_window_at(state, pos, hit.as_ref(), layout.as_deref()) {
                    let _ = state.apply_core_action(CoreAction::ToggleMark);
                }
                return;
            }
            if button == BTN_LEFT && is_shift_held(state) {
                state.pointer.suppressed_buttons.insert(button);
                if !hit
                    .as_ref()
                    .is_some_and(HitTestResult::is_above_workspace_layer)
                    && let Some(ref hit) = hit
                    && layout
                        .as_ref()
                        .is_some_and(|l| l.fullscreen.is_none() && l.monocle_window.is_none())
                {
                    let monitor_id = hit.monitor_id;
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
                    let drag_rect = normalized_drag_rect(pos, pos);
                    let (target, preview_rect) =
                        compute_marquee_preview(state, monitor_id, drag_rect);
                    pointer_constraints::deactivate_active_constraint(state, false);
                    state.pointer.grab = Some(ActivePointerGrab {
                        button,
                        kind: PointerGrab::MarqueeSelect {
                            monitor_id,
                            start_pos: pos,
                            last_drag_rect: drag_rect,
                            target,
                            preview_rect,
                        },
                    });
                    state.redraw_requested.insert(monitor_id);
                    set_compositor_cursor(state, CursorIcon::Crosshair);
                }
                return;
            }
            if button == BTN_LEFT || button == BTN_RIGHT {
                state.pointer.suppressed_buttons.insert(button);
                if let Some(ref hit) = hit {
                    if let Some(wid) = hit.window_id {
                        state.apply_core_event(CoreEvent::PointerFocusWindow { window_id: wid });
                        if try_start_mod_drag(state, wid, hit.monitor_id, button, pos) {
                            pointer_constraints::deactivate_active_constraint(state, false);
                        }
                    } else if button == BTN_LEFT {
                        // Allow selecting an empty tiled receptacle in Normal / Quasi-Normal mode.
                        let _ = focus_tiled_leaf_at(state, pos, Some(hit), layout.as_deref());
                    }
                }
                return;
            }
        }

        // 2. Direct split-divider drag (left button on a divider, no modifier needed).
        // Skip only if an `Overlay`/`Top` layer surface covers `pos` (never block on `Background`/`Bottom`).
        if button == BTN_LEFT
            && !hit
                .as_ref()
                .is_some_and(HitTestResult::is_above_workspace_layer)
            && let Some(ref hit) = hit
            && let Some(ref layout) = layout
            && try_start_divider_drag(state, pos, button, hit.monitor_id, layout)
        {
            pointer_constraints::deactivate_active_constraint(state, false);
            state.pointer.suppressed_buttons.insert(button);
            return;
        }

        // 3. Normal click-to-focus.
        if let Some(hit) = hit {
            if let Some((layer_surface, _layer, interactivity)) = hit.layer_surface {
                if interactivity == KeyboardInteractivity::OnDemand {
                    state.focus_arbiter.on_demand_layer_surface = Some(layer_surface);
                    state.reevaluate_focus();
                } else {
                    if state.focus_arbiter.on_demand_layer_surface.is_some() {
                        state.focus_arbiter.on_demand_layer_surface = None;
                        state.reevaluate_focus();
                    }
                    if state.core.focused_monitor != Some(hit.monitor_id)
                        && let Some(mon_name) = state
                            .core
                            .monitors
                            .get(hit.monitor_id)
                            .map(|m| m.output_name.clone())
                    {
                        let _ = state.apply_core_action(CoreAction::FocusMonitor {
                            target: MonitorTarget::Name(mon_name),
                        });
                    }
                }
            } else {
                if state.focus_arbiter.on_demand_layer_surface.is_some() {
                    state.focus_arbiter.on_demand_layer_surface = None;
                    state.reevaluate_focus();
                }
                if let Some(wid) = hit.window_id {
                    state.apply_core_event(CoreEvent::PointerFocusWindow { window_id: wid });
                } else if state.core.focused_monitor != Some(hit.monitor_id)
                    && let Some(mon_name) = state
                        .core
                        .monitors
                        .get(hit.monitor_id)
                        .map(|m| m.output_name.clone())
                {
                    let _ = state.apply_core_action(CoreAction::FocusMonitor {
                        target: MonitorTarget::Name(mon_name),
                    });
                }
            }
        }
    }

    // Forward button event to the focused Wayland client pointer surface.
    if let Some(pointer) = state.seat.get_pointer() {
        let serial = SERIAL_COUNTER.next_serial();
        let target_client = pointer
            .current_focus()
            .and_then(|f| f.wl_surface())
            .and_then(|s| s.client());
        state.record_input_serial(target_client, serial);
        pointer.button(
            state,
            &ButtonEvent {
                button,
                state: button_state,
                serial,
                time,
            },
        );
        pointer.frame(state);
    }
}

/// Handle a vertical scroll step in Normal / Quasi-Normal mode (`scroll up` -> `FocusParent`,
/// `scroll down` -> `FocusChild`). Returns `true` if intercepted by the compositor.
pub fn handle_pointer_scroll(state: &mut LeafState, vertical_amount: f64) -> bool {
    if state.is_session_locked() || !is_interaction_mode_active(state) || vertical_amount == 0.0 {
        return false;
    }
    let direction = if vertical_amount < 0.0 {
        FocusDirection::Parent
    } else {
        FocusDirection::Child
    };
    let _ = state.apply_core_action(CoreAction::Focus { direction });
    true
}

/// Handle a pointer scroll/axis event from a backend.
pub fn handle_pointer_axis<B: InputBackend>(state: &mut LeafState, event: B::PointerAxisEvent) {
    let source = event.source();
    let input_cfg = &state.config.input;
    let tp_factor = input_cfg.touchpad.scroll_factor.unwrap_or(1.0);
    let ptr_factor = input_cfg.pointer.scroll_factor.unwrap_or(1.0);
    let trk_factor = input_cfg.trackpoint.scroll_factor.unwrap_or(1.0);

    let scroll_factor = if input_cfg.devices.is_empty()
        && tp_factor.to_bits() == ptr_factor.to_bits()
        && trk_factor.to_bits() == ptr_factor.to_bits()
    {
        // Fast path: all devices share a uniform scroll factor (default 1.0);
        // avoid per-tick `Device::id()` / `Device::name()` `String` allocations.
        ptr_factor
    } else if input_cfg.devices.is_empty() && state.pointer.device_scroll_factors.is_empty() {
        // No per-device overrides and no libinput cache (e.g. winit/virtual):
        // infer directly from `AxisSource` without allocating device ID/name `String`s.
        match source {
            AxisSource::Finger => tp_factor,
            _ => ptr_factor,
        }
    } else {
        let device = event.device();
        let dev_id = device.id();
        if let Some(&factor) = state.pointer.device_scroll_factors.get(&dev_id) {
            factor
        } else {
            let fallback_type = match source {
                AxisSource::Finger => InputDeviceType::Touchpad,
                _ => InputDeviceType::Pointer,
            };
            let factor = input_cfg
                .resolve_device(&device.name(), fallback_type)
                .scroll_factor;
            state.pointer.device_scroll_factors.insert(dev_id, factor);
            factor
        }
    };

    handle_pointer_axis_raw(
        state,
        source,
        event.amount(Axis::Horizontal),
        event.amount(Axis::Vertical),
        event.amount_v120(Axis::Horizontal),
        event.amount_v120(Axis::Vertical),
        scroll_factor,
        event.time(),
    );
}

/// Process a pointer scroll/axis event with explicit continuous/discrete amounts and `scroll_factor`
/// scaling (used by backends and headless integration tests).
#[allow(clippy::too_many_arguments)]
pub fn handle_pointer_axis_raw(
    state: &mut LeafState,
    source: AxisSource,
    horizontal_continuous: Option<f64>,
    vertical_continuous: Option<f64>,
    horizontal_discrete: Option<f64>,
    vertical_discrete: Option<f64>,
    scroll_factor: f64,
    time: InputTime,
) {
    state.reconcile_session_lock();
    state.notify_idle_activity();
    state.on_pointer_activity();

    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };

    let scale = if scroll_factor.is_finite() && scroll_factor > 0.0 {
        scroll_factor
    } else {
        1.0
    };

    let horizontal_amount = horizontal_continuous
        .unwrap_or_else(|| horizontal_discrete.map_or(0.0, |v| v * 15.0 / 120.0))
        * scale;
    let vertical_amount = vertical_continuous
        .unwrap_or_else(|| vertical_discrete.map_or(0.0, |v| v * 15.0 / 120.0))
        * scale;

    // In Normal / Quasi-Normal mode, vertical scroll steps up/down the tiling tree,
    // and all scroll events (vertical & horizontal) are suppressed from Wayland clients.
    if !state.is_session_locked() && is_interaction_mode_active(state) {
        let _ = handle_pointer_scroll(state, vertical_amount);
        return;
    }

    let can_stop = matches!(source, AxisSource::Finger | AxisSource::Continuous);
    let mut frame = AxisFrame::new(time).source(source);
    if horizontal_amount != 0.0 {
        frame = frame.value(Axis::Horizontal, horizontal_amount);
        if let Some(discrete) = horizontal_discrete {
            let scaled_v120 = (discrete * scale).round() as i32;
            if scaled_v120 != 0 {
                frame = frame.v120(Axis::Horizontal, scaled_v120);
            }
        }
    } else if can_stop && horizontal_continuous == Some(0.0) {
        frame = frame.stop(Axis::Horizontal);
    }
    if vertical_amount != 0.0 {
        frame = frame.value(Axis::Vertical, vertical_amount);
        if let Some(discrete) = vertical_discrete {
            let scaled_v120 = (discrete * scale).round() as i32;
            if scaled_v120 != 0 {
                frame = frame.v120(Axis::Vertical, scaled_v120);
            }
        }
    } else if can_stop && vertical_continuous == Some(0.0) {
        frame = frame.stop(Axis::Vertical);
    }

    pointer.axis(state, frame);
    pointer.frame(state);
}

/// Check if the configured `floating_modifier` (with `--nested-mod` remapping) is held.
fn is_floating_modifier_held(state: &LeafState) -> bool {
    let Some(keyboard) = state.seat.get_keyboard() else {
        return false;
    };
    let mods = keyboard.modifier_state();
    let target_mod =
        keybinds::effective_modifier(state.config.general.floating_modifier, state.nested_mod);
    keybinds::modifier_is_active(&mods, target_mod)
}

/// Returns `true` when unified WM pointer gestures are active (`floating_modifier` held,
/// Quasi-Normal active, or any latched non-default mode) and shortcuts are not inhibited.
fn is_interaction_mode_active(state: &LeafState) -> bool {
    !shortcuts_inhibit::is_shortcuts_inhibited(state)
        && (is_floating_modifier_held(state) || state.keybinds.is_modal_active())
}

/// Check if `Shift` is currently held on the seat keyboard.
fn is_shift_held(state: &LeafState) -> bool {
    state
        .seat
        .get_keyboard()
        .is_some_and(|kb| keybinds::modifier_is_active(&kb.modifier_state(), Modifier::Shift))
}

/// Focus the window or tiled leaf (including receptacles) under `pos`.
fn focus_tiled_or_window_at(
    state: &mut LeafState,
    pos: Point<f64, Logical>,
    hit: Option<&HitTestResult>,
    layout: Option<&WorkspaceLayout>,
) -> bool {
    if let Some(hit) = hit
        && let Some(wid) = hit.window_id
    {
        state.apply_core_event(CoreEvent::PointerFocusWindow { window_id: wid });
        return true;
    }
    focus_tiled_leaf_at(state, pos, hit, layout)
}

/// Focus any tiled leaf (window or receptacle) under `pos` on its monitor.
fn focus_tiled_leaf_at(
    state: &mut LeafState,
    pos: Point<f64, Logical>,
    hit: Option<&HitTestResult>,
    layout: Option<&WorkspaceLayout>,
) -> bool {
    if hit.is_some_and(HitTestResult::is_above_workspace_layer) {
        return false;
    }
    let Some(monitor_id) = hit.map(|h| h.monitor_id) else {
        return false;
    };
    let Some(layout) = layout else {
        return false;
    };
    if layout.fullscreen.is_some() || layout.monocle_window.is_some() {
        return false;
    }
    let Some(leaf_id) = layout
        .leaves
        .iter()
        .find(|leaf| rect_contains_f64(leaf.raw_rect, pos))
        .map(|leaf| leaf.node_id)
    else {
        return false;
    };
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
    state
        .apply_core_action(CoreAction::SetFocusTarget {
            target: FocusTarget::TiledNode(leaf_id),
        })
        .is_ok()
}

/// Update `state.cursor_status` when hovering over (or leaving) a split divider.
pub(super) fn update_hover_cursor(state: &mut LeafState, pos: Point<f64, Logical>) {
    if state.is_session_locked()
        || state
            .seat
            .get_pointer()
            .is_some_and(|pointer| pointer.is_grabbed())
    {
        if state.pointer.compositor_cursor_override {
            clear_compositor_cursor(state);
        }
        return;
    }

    let (hit, layout) = match hit_test_and_layout(state, pos) {
        Some((hit, layout)) => (Some(hit), layout),
        None => (None, None),
    };
    update_hover_cursor_with_hit(state, pos, hit.as_ref(), layout.as_deref());
}

/// Update `state.cursor_status` reusing an already-computed hit-test and layout.
fn update_hover_cursor_with_hit(
    state: &mut LeafState,
    pos: Point<f64, Logical>,
    hit: Option<&HitTestResult>,
    layout: Option<&WorkspaceLayout>,
) {
    if state.is_session_locked() {
        if state.pointer.compositor_cursor_override {
            clear_compositor_cursor(state);
        }
        return;
    }

    if !hit.is_some_and(HitTestResult::is_above_workspace_layer)
        && let Some(layout) = layout
        && let Some(divider) = hit_test_divider(layout, pos)
    {
        let icon = match divider.axis {
            SplitAxis::Horizontal => CursorIcon::EwResize,
            SplitAxis::Vertical => CursorIcon::NsResize,
        };
        set_compositor_cursor(state, icon);
        return;
    }

    if state.pointer.compositor_cursor_override {
        clear_compositor_cursor(state);
    }
}

pub(crate) fn set_compositor_cursor(state: &mut LeafState, icon: CursorIcon) {
    if state.pointer.compositor_cursor_override
        && matches!(state.cursor_status, CursorImageStatus::Named(cur) if cur == icon)
    {
        return;
    }
    state.pointer.compositor_cursor_override = true;
    state.cursor_status = CursorImageStatus::Named(icon);
    state.request_cursor_redraw();
}

pub(super) fn clear_compositor_cursor(state: &mut LeafState) {
    state.pointer.compositor_cursor_override = false;
    state.cursor_status = state.client_cursor_status.clone();
    state.request_cursor_redraw();
}
