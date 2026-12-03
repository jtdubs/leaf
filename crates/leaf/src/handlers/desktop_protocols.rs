//! Standard desktop ecosystem protocol handlers:
//! - `xdg_activation_v1` (focus/activate target window on valid token)
//! - `zwp_idle_inhibit_manager_v1` (suppress idle notifications while surface is visible)
//! - `ext_idle_notifier_v1` (track seat input activity and fire `idled`/`resumed`)

use leaf_core::{CoreAction, CoreEvent};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::idle_inhibit::IdleInhibitHandler;
use smithay::wayland::idle_notify::{IdleNotifierHandler, IdleNotifierState};
use smithay::wayland::xdg_activation::{
    XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
};
use tracing::debug;

use crate::state::LeafState;

impl XdgActivationHandler for LeafState {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation_state
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        _token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        // Consume token so activation tokens are single-use.
        self.xdg_activation_state.remove_token(&token);

        // Never activate or focus desktop windows while the session is locked.
        if self.is_session_locked() {
            debug!("ignoring xdg_activation_v1 request while session is locked");
            return;
        }

        let Some(&window_id) = self.surface_to_window.get(&surface.id()) else {
            debug!("ignoring xdg_activation_v1 request for unmapped surface");
            return;
        };

        let Some(ws_id) = self.core.windows.get(window_id).map(|w| w.workspace) else {
            return;
        };

        // If the target window lives on an unviewed workspace, switch to that workspace first.
        if self.core.monitor_for_workspace(ws_id).is_none()
            && let Some(ws_name) = self.core.workspaces.get(ws_id).map(|w| w.name.clone())
        {
            let _ = self.apply_core_action(CoreAction::FocusWorkspace { name: ws_name });
        }

        // Release any OnDemand layer-shell focus so the activated window takes keyboard focus.
        self.focus_arbiter.on_demand_layer_surface = None;
        self.apply_core_event(CoreEvent::PointerFocusWindow { window_id });
        self.reevaluate_focus();
    }
}

impl IdleInhibitHandler for LeafState {
    fn inhibit(&mut self, surface: WlSurface) {
        self.idle_inhibiting_surfaces.push(surface);
        self.update_idle_inhibit_state();
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        if let Some(idx) = self
            .idle_inhibiting_surfaces
            .iter()
            .position(|s| s == &surface)
        {
            self.idle_inhibiting_surfaces.swap_remove(idx);
        }
        self.update_idle_inhibit_state();
    }
}

impl IdleNotifierHandler for LeafState {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.idle_notifier_state
    }
}
