//! `ext_session_lock_manager_v1` handler (`swaylock`) and crash-safe lock lifecycle.

use std::collections::HashMap;

use leaf_core::MonitorId;
use smithay::output::Output;
use smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1;
use smithay::reexports::wayland_protocols_wlr::export_dmabuf::v1::server::zwlr_export_dmabuf_frame_v1::CancelReason;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::image_copy_capture::CaptureFailureReason;
use smithay::wayland::input_method::InputMethodSeat;
use smithay::wayland::session_lock::{
    LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker,
};
use tracing::{debug, info, warn};

use crate::handlers::{drm_lease, export_dmabuf, image_capture, shortcuts_inhibit};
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

        // Cancel any active pointer/touch/tablet/gesture/DnD/toplevel-drag/constraint grabs,
        // release any IME keyboard grab, deactivate keyboard shortcuts inhibitors, and clear
        // all non-lock focus tiers.
        self.cancel_all_input_grabs();
        self.virtual_keyboard.clear_bypassed_grab_pressed_keys();
        if self.seat.input_method().keyboard_grabbed()
            && let Some(keyboard) = self.seat.get_keyboard()
        {
            keyboard.unset_grab(self);
        }
        shortcuts_inhibit::deactivate_active_inhibitor(self);
        self.dismiss_popup_grabs_without_reevaluate();
        self.focus_arbiter.exclusive_layer_surface = None;
        self.focus_arbiter.or_keyboard_focus_stack.clear();
        self.focus_arbiter.on_demand_layer_surface = None;
        self.focus_arbiter.session_lock_surface = None;
        self.cancel_keybind_repeat();
        self.keybinds.clear_suppressed();
        self.reset_interaction_mode();
        self.clear_pointer_focus();

        // Suppress any in-flight GPU/SHM screen capture frames and evict cached screencopy
        // renderbuffers so unlocked desktop/toplevel pixels can never be exported after lock.
        image_capture::fail_all_pending_frames(self, CaptureFailureReason::Unknown);
        export_dmabuf::cancel_all_pending(self, CancelReason::Temporary);
        self.screencopy_manager_state.clear_cache();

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

        // Revoke active VR/HMD DRM leases and suspend connector advertisements while locked.
        drm_lease::suspend_all_nodes(self);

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
        self.notify_idle_activity();
        let powered_off_outputs: Vec<String> = self
            .outputs
            .values()
            .map(Output::name)
            .filter(|name| !self.is_output_powered_on(name))
            .collect();
        for name in powered_off_outputs {
            self.set_output_power(&name, true);
        }
        self.reevaluate_focus();
        self.reconcile_suspended_states();
        if !self.drm_session_paused {
            drm_lease::resume_all_nodes_from_backend(self);
        }

        for &mid in self.outputs.keys() {
            self.redraw_requested.insert(mid);
        }
    }

    fn new_surface(&mut self, surface: LockSurface, output: WlOutput) {
        self.surface_topology_generation = self.surface_topology_generation.wrapping_add(1);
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

    fn lock_destroyed(&mut self, _lock: &ExtSessionLockV1) {
        // `lock()` confirms or rejects `SessionLocker` synchronously, so there is never a
        // pending unconfirmed locker to drop here.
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
