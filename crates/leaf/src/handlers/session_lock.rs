//! `ext_session_lock_manager_v1` handler (`swaylock`) and crash-safe lock lifecycle.

use std::collections::HashMap;

use leaf_core::MonitorId;
use smithay::backend::input::InputTime;
use smithay::output::Output;
use smithay::reexports::wayland_protocols_wlr::export_dmabuf::v1::server::zwlr_export_dmabuf_frame_v1::CancelReason;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::image_copy_capture::CaptureFailureReason;
use smithay::wayland::input_method::InputMethodSeat;
use smithay::wayland::session_lock::{
    LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker,
};
use tracing::{debug, info, warn};

use crate::handlers::{
    export_dmabuf, image_capture, pointer_constraints, shortcuts_inhibit, toplevel_drag,
};
use crate::input::{pointer, tablet};
use crate::state::{ClientState, LeafState, SessionLockState, root_surface_of};

impl SessionLockHandler for LeafState {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.session_lock_manager_state
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        self.reconcile_session_lock();

        if matches!(self.session_lock, SessionLockState::Locked { .. }) {
            warn!("rejecting concurrent ext-session-lock request; session is already locked");
            // Dropping `confirmation` automatically sends `ext_session_lock_v1.finished`.
            return;
        }

        info!("locking session via ext-session-lock-v1");

        // Cancel any active compositor pointer grab and Smithay seat pointer grab (e.g. DnD),
        // release any IME keyboard grab, deactivate pointer constraints and keyboard shortcuts
        // inhibitors, and clear all non-lock focus tiers.
        pointer::cancel_active_grab(self);
        if let Some(pointer) = self.seat.get_pointer() {
            pointer.unset_grab(
                self,
                SERIAL_COUNTER.next_serial(),
                InputTime::from_millis(0),
            );
        }
        if let Some(touch) = self.seat.get_touch() {
            touch.cancel(self);
            touch.unset_grab(self);
        }
        tablet::cancel_all_tools(self);
        self.gestures.reset();
        if self.seat.input_method().keyboard_grabbed()
            && let Some(keyboard) = self.seat.get_keyboard()
        {
            keyboard.unset_grab(self);
        }
        self.dnd_grab_active = false;
        toplevel_drag::cancel_active_drag(self);
        self.dnd_icon = None;
        pointer_constraints::deactivate_active_constraint(self, false);
        shortcuts_inhibit::deactivate_active_inhibitor(self);
        self.dismiss_popup_grabs_without_reevaluate();
        self.focus_arbiter.exclusive_layer_surface = None;
        self.focus_arbiter.on_demand_layer_surface = None;
        self.focus_arbiter.session_lock_surface = None;
        self.cancel_keybind_repeat();
        self.keybinds.clear_suppressed();
        self.reset_interaction_mode();
        self.clear_pointer_focus();

        // Suppress any in-flight GPU/SHM screen capture frames so unlocked desktop/toplevel
        // pixels can never be exported after the session locks.
        image_capture::fail_all_pending_frames(self, CaptureFailureReason::Unknown);
        export_dmabuf::cancel_all_pending(self, CancelReason::Temporary);

        let lock = confirmation.ext_session_lock().clone();
        if let Some(client) = lock.client()
            && let Some(client_state) = client.get_data::<ClientState>()
        {
            client_state.set_disconnect_ping(self.session_lock_ping.clone());
        }

        self.session_lock = SessionLockState::Locked {
            lock,
            surfaces: HashMap::new(),
        };
        confirmation.lock();

        self.set_cursor_auto_hidden(false);
        self.reevaluate_focus();
        self.reconcile_suspended_states();
        for &mid in self.outputs.keys() {
            self.redraw_requested.insert(mid);
        }
    }

    fn unlock(&mut self) {
        info!("unlocking session via ext-session-lock-v1");

        self.session_lock = SessionLockState::Unlocked;
        self.focus_arbiter.session_lock_surface = None;
        self.keybinds.clear_suppressed();
        self.keybinds.quasi_active = false;
        self.clear_pointer_focus();
        self.reevaluate_focus();
        self.reconcile_suspended_states();

        for &mid in self.outputs.keys() {
            self.redraw_requested.insert(mid);
        }
    }

    fn new_surface(&mut self, surface: LockSurface, output: WlOutput) {
        self.reconcile_session_lock();

        let is_owning_lock = match &self.session_lock {
            SessionLockState::Locked { lock, .. } => surface.ext_session_lock() == lock,
            SessionLockState::Unlocked | SessionLockState::LockedClientDied => false,
        };
        if !is_owning_lock {
            warn!("ignoring ext-session-lock surface for non-owning lock instance");
            return;
        }

        let Some(target_output) = Output::from_resource(&output) else {
            warn!("ext-session-lock surface requested for unknown wl_output");
            return;
        };
        let Some((monitor_id, output_obj)) = self
            .outputs
            .iter()
            .find(|(_, out)| **out == target_output)
            .map(|(&mid, out)| (mid, out.clone()))
        else {
            warn!(
                "ext-session-lock surface requested for disconnected output '{}'",
                target_output.name()
            );
            return;
        };

        let (logical_w, logical_h) = self.core.monitors.get(monitor_id).map_or((1, 1), |m| {
            (m.geometry.width.max(1), m.geometry.height.max(1))
        });

        debug!(
            "new ext-session-lock surface on output '{}' ({logical_w}x{logical_h})",
            output_obj.name()
        );

        // Smithay sends the initial configure immediately after `new_surface` returns.
        surface.with_pending_state(|state| {
            state.size = Some((logical_w as u32, logical_h as u32).into());
        });

        self.sync_surface_output(surface.wl_surface(), Some(monitor_id));

        if let SessionLockState::Locked { surfaces, .. } = &mut self.session_lock {
            surfaces.insert(output_obj, surface);
        }

        self.reevaluate_focus();
        self.redraw_requested.insert(monitor_id);
    }
}

/// Handle `wl_surface.commit` for an active `ext-session-lock-v1` lock surface (or its
/// subsurfaces).
///
/// Returns `Some(monitor_id)` if `surface` belongs to an active lock surface.
pub fn handle_surface_commit(state: &mut LeafState, surface: &WlSurface) -> Option<MonitorId> {
    state.reconcile_session_lock();
    let root = root_surface_of(surface);
    let monitor_id = state.monitor_for_lock_surface(&root)?;
    state.sync_surface_output(surface, Some(monitor_id));
    state.reevaluate_focus();
    state.redraw_requested.insert(monitor_id);
    Some(monitor_id)
}
