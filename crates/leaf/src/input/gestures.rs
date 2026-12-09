//! Touchpad gestures (`zwp_pointer_gestures_v1`) forwarding and configurable
//! compositor-level multi-finger swipe bindings.

use leaf_config::SwipeDirection;
use smithay::backend::input::{
    Event, GestureBeginEvent, GestureEndEvent, GesturePinchUpdateEvent as BackendPinchUpdateEvent,
    GestureSwipeUpdateEvent as BackendSwipeUpdateEvent, InputBackend, InputTime,
};
use smithay::input::pointer::{
    GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent,
    GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent,
};
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use tracing::{debug, warn};

use crate::handlers::shortcuts_inhibit;
use crate::input::dispatch_shell_action;
use crate::state::LeafState;

/// Active compositor-intercepted multi-finger swipe accumulator.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveSwipe {
    pub fingers: u32,
    pub dx: f64,
    pub dy: f64,
    pub triggered: bool,
}

impl ActiveSwipe {
    /// Create a fresh swipe accumulator for `fingers`.
    #[must_use]
    pub const fn new(fingers: u32) -> Self {
        Self {
            fingers,
            dx: 0.0,
            dy: 0.0,
            triggered: false,
        }
    }

    /// Accumulate `(dx, dy)` and return `Some(direction)` the first time the dominant axis
    /// reaches or exceeds `threshold`. Subsequent updates return `None`.
    pub fn update(&mut self, dx: f64, dy: f64, threshold: f64) -> Option<SwipeDirection> {
        if !dx.is_finite() || !dy.is_finite() || !threshold.is_finite() || threshold <= 0.0 {
            return None;
        }
        self.dx += dx;
        self.dy += dy;
        if self.triggered {
            return None;
        }
        let abs_x = self.dx.abs();
        let abs_y = self.dy.abs();
        if abs_x.max(abs_y) < threshold {
            return None;
        }
        self.triggered = true;
        if abs_x >= abs_y {
            if self.dx > 0.0 {
                Some(SwipeDirection::Right)
            } else {
                Some(SwipeDirection::Left)
            }
        } else if self.dy > 0.0 {
            Some(SwipeDirection::Down)
        } else {
            Some(SwipeDirection::Up)
        }
    }
}

/// Runtime gesture tracking state owned by [`LeafState`].
#[derive(Debug, Clone, Default)]
pub struct GestureState {
    /// Present when the active swipe gesture is intercepted by the compositor
    /// (suppressing `zwp_pointer_gesture_swipe_v1` delivery to the client).
    pub active_swipe: Option<ActiveSwipe>,
}

impl GestureState {
    /// Clear any active compositor-intercepted gesture state (e.g. on session lock).
    pub fn reset(&mut self) {
        self.active_swipe = None;
    }
}

/// Handle a backend `InputEvent::GestureSwipeBegin` event.
pub fn handle_gesture_swipe_begin<B: InputBackend>(
    state: &mut LeafState,
    event: B::GestureSwipeBeginEvent,
) {
    handle_gesture_swipe_begin_raw(state, event.fingers(), event.time());
}

/// Handle a backend `InputEvent::GestureSwipeUpdate` event.
pub fn handle_gesture_swipe_update<B: InputBackend>(
    state: &mut LeafState,
    event: B::GestureSwipeUpdateEvent,
) {
    let delta = event.delta();
    handle_gesture_swipe_update_raw(state, delta, delta, event.time());
}

/// Handle a backend `InputEvent::GestureSwipeEnd` event.
pub fn handle_gesture_swipe_end<B: InputBackend>(
    state: &mut LeafState,
    event: B::GestureSwipeEndEvent,
) {
    handle_gesture_swipe_end_raw(state, event.cancelled(), event.time());
}

/// Handle a backend `InputEvent::GesturePinchBegin` event.
pub fn handle_gesture_pinch_begin<B: InputBackend>(
    state: &mut LeafState,
    event: B::GesturePinchBeginEvent,
) {
    handle_gesture_pinch_begin_raw(state, event.fingers(), event.time());
}

/// Handle a backend `InputEvent::GesturePinchUpdate` event.
pub fn handle_gesture_pinch_update<B: InputBackend>(
    state: &mut LeafState,
    event: B::GesturePinchUpdateEvent,
) {
    handle_gesture_pinch_update_raw(
        state,
        event.delta(),
        event.scale(),
        event.rotation(),
        event.time(),
    );
}

/// Handle a backend `InputEvent::GesturePinchEnd` event.
pub fn handle_gesture_pinch_end<B: InputBackend>(
    state: &mut LeafState,
    event: B::GesturePinchEndEvent,
) {
    handle_gesture_pinch_end_raw(state, event.cancelled(), event.time());
}

/// Handle a backend `InputEvent::GestureHoldBegin` event.
pub fn handle_gesture_hold_begin<B: InputBackend>(
    state: &mut LeafState,
    event: B::GestureHoldBeginEvent,
) {
    handle_gesture_hold_begin_raw(state, event.fingers(), event.time());
}

/// Handle a backend `InputEvent::GestureHoldEnd` event.
pub fn handle_gesture_hold_end<B: InputBackend>(
    state: &mut LeafState,
    event: B::GestureHoldEndEvent,
) {
    handle_gesture_hold_end_raw(state, event.cancelled(), event.time());
}

/// Process a swipe-begin gesture (used by backends and headless tests).
pub fn handle_gesture_swipe_begin_raw(state: &mut LeafState, fingers: u32, time: InputTime) {
    state.reconcile_session_lock();
    state.notify_idle_activity();

    if state.is_session_locked() {
        state.gestures.reset();
        return;
    }

    if !shortcuts_inhibit::is_shortcuts_inhibited(state)
        && state.config.gestures.has_binding_for_fingers(fingers)
    {
        state.gestures.active_swipe = Some(ActiveSwipe::new(fingers));
        return;
    }

    state.gestures.reset();
    if let Some(pointer) = state.seat.get_pointer() {
        pointer.gesture_swipe_begin(
            state,
            &GestureSwipeBeginEvent {
                serial: SERIAL_COUNTER.next_serial(),
                time,
                fingers,
            },
        );
    }
}

/// Process a swipe-update gesture delta (used by backends and headless tests).
///
/// `delta` is the pointer-accelerated delta forwarded to Wayland clients via
/// `zwp_pointer_gesture_swipe_v1`; `delta_unaccelerated` is accumulated in
/// compositor-level multi-finger swipe bindings (`ActiveSwipe`).
pub fn handle_gesture_swipe_update_raw(
    state: &mut LeafState,
    delta: Point<f64, Logical>,
    delta_unaccelerated: Point<f64, Logical>,
    time: InputTime,
) {
    state.reconcile_session_lock();
    state.notify_idle_activity();
    if !delta.x.is_finite()
        || !delta.y.is_finite()
        || !delta_unaccelerated.x.is_finite()
        || !delta_unaccelerated.y.is_finite()
    {
        return;
    }

    if state.is_session_locked() {
        state.gestures.reset();
        return;
    }

    if let Some(active) = state.gestures.active_swipe.as_mut() {
        let threshold = state.config.gestures.swipe_threshold;
        if let Some(direction) =
            active.update(delta_unaccelerated.x, delta_unaccelerated.y, threshold)
        {
            let fingers = active.fingers;
            if let Some(action) = state
                .config
                .gestures
                .action_for_swipe(fingers, direction)
                .cloned()
            {
                debug!("gesture swipe {fingers}-finger {direction:?} -> {action:?}");
                if let Err(err) = dispatch_shell_action(state, action) {
                    warn!("gesture swipe action failed: {err}");
                }
            }
        }
        return;
    }

    if let Some(pointer) = state.seat.get_pointer() {
        pointer.gesture_swipe_update(state, &GestureSwipeUpdateEvent { time, delta });
    }
}

/// Process a swipe-end gesture (used by backends and headless tests).
pub fn handle_gesture_swipe_end_raw(state: &mut LeafState, cancelled: bool, time: InputTime) {
    state.reconcile_session_lock();
    state.notify_idle_activity();

    if state.gestures.active_swipe.take().is_some() {
        return;
    }

    if state.is_session_locked() {
        return;
    }

    if let Some(pointer) = state.seat.get_pointer() {
        pointer.gesture_swipe_end(
            state,
            &GestureSwipeEndEvent {
                serial: SERIAL_COUNTER.next_serial(),
                time,
                cancelled,
            },
        );
    }
}

/// Process a pinch-begin gesture (used by backends and headless tests).
pub fn handle_gesture_pinch_begin_raw(state: &mut LeafState, fingers: u32, time: InputTime) {
    state.reconcile_session_lock();
    state.notify_idle_activity();
    if state.is_session_locked() {
        return;
    }

    if let Some(pointer) = state.seat.get_pointer() {
        pointer.gesture_pinch_begin(
            state,
            &GesturePinchBeginEvent {
                serial: SERIAL_COUNTER.next_serial(),
                time,
                fingers,
            },
        );
    }
}

/// Process a pinch-update gesture (used by backends and headless tests).
pub fn handle_gesture_pinch_update_raw(
    state: &mut LeafState,
    delta: Point<f64, Logical>,
    scale: f64,
    rotation: f64,
    time: InputTime,
) {
    state.reconcile_session_lock();
    state.notify_idle_activity();
    if state.is_session_locked() {
        return;
    }
    if !delta.x.is_finite() || !delta.y.is_finite() || !scale.is_finite() || !rotation.is_finite() {
        return;
    }

    if let Some(pointer) = state.seat.get_pointer() {
        pointer.gesture_pinch_update(
            state,
            &GesturePinchUpdateEvent {
                time,
                delta,
                scale,
                rotation,
            },
        );
    }
}

/// Process a pinch-end gesture (used by backends and headless tests).
pub fn handle_gesture_pinch_end_raw(state: &mut LeafState, cancelled: bool, time: InputTime) {
    state.reconcile_session_lock();
    state.notify_idle_activity();
    if state.is_session_locked() {
        return;
    }

    if let Some(pointer) = state.seat.get_pointer() {
        pointer.gesture_pinch_end(
            state,
            &GesturePinchEndEvent {
                serial: SERIAL_COUNTER.next_serial(),
                time,
                cancelled,
            },
        );
    }
}

/// Process a hold-begin gesture (used by backends and headless tests).
pub fn handle_gesture_hold_begin_raw(state: &mut LeafState, fingers: u32, time: InputTime) {
    state.reconcile_session_lock();
    state.notify_idle_activity();
    if state.is_session_locked() {
        return;
    }

    if let Some(pointer) = state.seat.get_pointer() {
        pointer.gesture_hold_begin(
            state,
            &GestureHoldBeginEvent {
                serial: SERIAL_COUNTER.next_serial(),
                time,
                fingers,
            },
        );
    }
}

/// Process a hold-end gesture (used by backends and headless tests).
pub fn handle_gesture_hold_end_raw(state: &mut LeafState, cancelled: bool, time: InputTime) {
    state.reconcile_session_lock();
    state.notify_idle_activity();
    if state.is_session_locked() {
        return;
    }

    if let Some(pointer) = state.seat.get_pointer() {
        pointer.gesture_hold_end(
            state,
            &GestureHoldEndEvent {
                serial: SERIAL_COUNTER.next_serial(),
                time,
                cancelled,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swipe_accumulator_triggers_once_on_dominant_axis() {
        let mut swipe = ActiveSwipe::new(3);
        assert_eq!(swipe.update(-40.0, 10.0, 120.0), None);
        assert_eq!(swipe.update(-50.0, -20.0, 120.0), None);
        // Total dx = -125.0, dy = -10.0 -> Left dominates and crosses 120.0.
        assert_eq!(swipe.update(-35.0, 0.0, 120.0), Some(SwipeDirection::Left));
        // Further motion during the same gesture must not re-trigger.
        assert_eq!(swipe.update(-100.0, 0.0, 120.0), None);
        assert_eq!(swipe.update(500.0, 0.0, 120.0), None);
    }

    #[test]
    fn swipe_accumulator_handles_all_four_directions_and_multi_axis_dominance() {
        let mut right = ActiveSwipe::new(3);
        assert_eq!(
            right.update(130.0, 40.0, 120.0),
            Some(SwipeDirection::Right)
        );

        let mut up = ActiveSwipe::new(4);
        assert_eq!(up.update(30.0, -120.0, 120.0), Some(SwipeDirection::Up));

        let mut down = ActiveSwipe::new(4);
        assert_eq!(down.update(-50.0, 125.0, 120.0), Some(SwipeDirection::Down));
    }

    #[test]
    fn swipe_accumulator_ignores_non_finite_and_reversing_below_threshold() {
        let mut swipe = ActiveSwipe::new(3);
        assert_eq!(swipe.update(f64::NAN, 0.0, 120.0), None);
        assert_eq!(swipe.update(80.0, 0.0, 120.0), None);
        // Reverse back before threshold -> total dx = 0.0, should not trigger.
        assert_eq!(swipe.update(-80.0, 0.0, 120.0), None);
        assert!(!swipe.triggered);
    }
}
