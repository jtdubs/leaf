//! Standard desktop ecosystem protocol handlers:
//! - `xdg_activation_v1` (focus/activate target window on valid token)
//! - `zwp_idle_inhibit_manager_v1` (suppress idle notifications while surface is visible)
//! - `ext_idle_notifier_v1` (track seat input activity and fire `idled`/`resumed`)

use std::time::Duration;

use leaf_core::{CoreAction, CoreEvent};
use smithay::input::Seat;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::idle_inhibit::IdleInhibitHandler;
use smithay::wayland::idle_notify::{IdleNotifierHandler, IdleNotifierState};
use smithay::wayland::xdg_activation::{
    XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
};
use tracing::debug;

use crate::state::LeafState;

const MAX_ACTIVATION_TOKEN_AGE: Duration = Duration::from_secs(10);

impl XdgActivationHandler for LeafState {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation_state
    }

    fn token_created(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        if self.is_session_locked() {
            debug!("rejecting xdg_activation_v1 token creation while session is locked");
            return false;
        }

        if let Some((serial, seat)) = data.serial {
            if Seat::<Self>::from_resource(&seat).as_ref() != Some(&self.seat) {
                debug!("rejecting xdg_activation_v1 token with mismatched seat");
                return false;
            }
            let serial_valid = if let Some(ref surface) = data.surface {
                surface.client().map(|c| c.id()).is_some_and(|cid| {
                    self.recent_input_serials
                        .iter()
                        .any(|(recorded_cid, recorded_serial)| {
                            *recorded_cid == cid && *recorded_serial == serial
                        })
                })
            } else {
                self.recent_input_serials
                    .iter()
                    .any(|(_, recorded_serial)| *recorded_serial == serial)
            };
            if !serial_valid {
                debug!("rejecting xdg_activation_v1 token with unverified input serial");
            }
            return serial_valid;
        }

        let Some(ref surface) = data.surface else {
            debug!("rejecting xdg_activation_v1 token without serial or surface");
            return false;
        };
        let req_client = surface.client();
        let kb_matches = self
            .seat
            .get_keyboard()
            .and_then(|kb| kb.current_focus())
            .and_then(|f| f.wl_surface())
            .is_some_and(|s| s == *surface || (req_client.is_some() && s.client() == req_client));
        let ptr_matches = self
            .seat
            .get_pointer()
            .and_then(|p| p.current_focus())
            .and_then(|f| f.wl_surface())
            .is_some_and(|s| s == *surface || (req_client.is_some() && s.client() == req_client));
        if !kb_matches && !ptr_matches {
            debug!("rejecting xdg_activation_v1 token from unfocused client without serial");
        }
        kb_matches || ptr_matches
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        // Consume token so activation tokens are single-use, and prune expired tokens.
        self.xdg_activation_state.remove_token(&token);
        self.xdg_activation_state
            .retain_tokens(|_, data| data.timestamp.elapsed() <= MAX_ACTIVATION_TOKEN_AGE);

        if token_data.timestamp.elapsed() > MAX_ACTIVATION_TOKEN_AGE {
            debug!("ignoring expired xdg_activation_v1 token");
            return;
        }

        // Never activate or focus desktop windows while the session is locked.
        if self.is_session_locked() {
            debug!("ignoring xdg_activation_v1 request while session is locked");
            return;
        }

        let Some(&window_id) = self.surface_to_window.get(&surface.id()) else {
            debug!("ignoring xdg_activation_v1 request for unmapped surface");
            return;
        };

        let Some(ws_id) = self.core.windows.get(window_id).and_then(|w| w.workspace) else {
            return;
        };

        self.dismiss_popup_grabs_without_reevaluate();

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
