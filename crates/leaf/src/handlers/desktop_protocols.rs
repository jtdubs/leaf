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
const MAX_LIVE_ACTIVATION_TOKENS: usize = 256;

fn prune_expired_activation_tokens(state: &mut LeafState) {
    let mut expired_tokens = Vec::new();
    state.xdg_activation_state.retain_tokens(|tok, data| {
        let keep = data.timestamp.elapsed() <= MAX_ACTIVATION_TOKEN_AGE;
        if !keep {
            expired_tokens.push(tok.clone());
        }
        keep
    });
    for expired in expired_tokens {
        state.verified_activation_tokens.remove(&expired);
    }
}

impl XdgActivationHandler for LeafState {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation_state
    }

    fn token_created(&mut self, token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        prune_expired_activation_tokens(self);

        if self.is_session_locked() {
            debug!("rejecting xdg_activation_v1 token creation while session is locked");
            return false;
        }

        let live_count = self.xdg_activation_state.tokens().count();
        if live_count >= MAX_LIVE_ACTIVATION_TOKENS {
            debug!(
                live_count,
                "rejecting xdg_activation_v1 token creation (live token cap reached)"
            );
            return false;
        }

        let verified = if let Some((serial, seat)) = data.serial {
            if Seat::<Self>::from_resource(&seat).as_ref() != Some(&self.seat) {
                debug!("marking xdg_activation_v1 token unverified (mismatched seat)");
                false
            } else {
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
                    debug!("marking xdg_activation_v1 token unverified (unknown input serial)");
                }
                serial_valid
            }
        } else if let Some(ref surface) = data.surface {
            let req_client = surface.client();
            let kb_matches = self
                .seat
                .get_keyboard()
                .and_then(|kb| kb.current_focus())
                .and_then(|f| f.wl_surface())
                .is_some_and(|s| {
                    s == *surface || (req_client.is_some() && s.client() == req_client)
                });
            let ptr_matches = self
                .seat
                .get_pointer()
                .and_then(|p| p.current_focus())
                .and_then(|f| f.wl_surface())
                .is_some_and(|s| {
                    s == *surface || (req_client.is_some() && s.client() == req_client)
                });
            if !kb_matches && !ptr_matches {
                debug!(
                    "marking xdg_activation_v1 token unverified (unfocused client without serial)"
                );
            }
            kb_matches || ptr_matches
        } else {
            debug!("marking xdg_activation_v1 token unverified (missing serial and surface)");
            false
        };

        if verified {
            self.verified_activation_tokens.insert(token);
        }
        true
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        // Consume token so activation tokens are single-use, and prune expired tokens.
        let was_verified = self.verified_activation_tokens.remove(&token);
        self.xdg_activation_state.remove_token(&token);
        prune_expired_activation_tokens(self);

        if token_data.timestamp.elapsed() > MAX_ACTIVATION_TOKEN_AGE {
            debug!("ignoring expired xdg_activation_v1 token");
            return;
        }

        // Never activate, focus, or mark desktop windows urgent while the session is locked.
        if self.is_session_locked() {
            debug!("ignoring xdg_activation_v1 request while session is locked");
            return;
        }

        let Some(&window_id) = self.surface_to_window.get(&surface.id()) else {
            debug!("ignoring xdg_activation_v1 request for unmapped surface");
            return;
        };

        if !was_verified {
            debug!(
                ?window_id,
                "unverified xdg_activation_v1 request; marking window urgent instead of stealing focus"
            );
            self.apply_core_event(CoreEvent::WindowUrgencyChanged {
                window_id,
                urgent: true,
            });
            return;
        }

        if let Some(ws_id) = self.core.windows.get(window_id).and_then(|w| w.workspace) {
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
        } else if let Some(idx) = self.core.scratchpad.iter().position(|&id| id == window_id) {
            self.dismiss_popup_grabs_without_reevaluate();
            self.focus_arbiter.on_demand_layer_surface = None;
            let _ = self.apply_core_action(CoreAction::ScratchpadShow { index: Some(idx) });
            self.reevaluate_focus();
        }
    }
}

impl IdleInhibitHandler for LeafState {
    fn inhibit(&mut self, surface: WlSurface) {
        let id = surface.id();
        self.idle_inhibiting_surfaces
            .entry(id)
            .and_modify(|(_, count)| *count = count.saturating_add(1))
            .or_insert((surface, 1));
        self.update_idle_inhibit_state();
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        let id = surface.id();
        if let Some((_, count)) = self.idle_inhibiting_surfaces.get_mut(&id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.idle_inhibiting_surfaces.remove(&id);
            }
        }
        self.update_idle_inhibit_state();
    }
}

impl IdleNotifierHandler for LeafState {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.idle_notifier_state
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use leaf_config::Config;

    use super::*;
    use crate::HeadlessCompositor;

    #[test]
    fn token_created_prunes_expired_tokens_and_enforces_live_cap() {
        let mut comp = HeadlessCompositor::new(Config::default());
        let state = comp.state_mut();

        // Seed an expired token in both `xdg_activation_state` and `verified_activation_tokens`.
        let expired_data = XdgActivationTokenData {
            timestamp: Instant::now() - MAX_ACTIVATION_TOKEN_AGE - Duration::from_secs(1),
            ..XdgActivationTokenData::default()
        };
        let (expired_tok, _) = state
            .xdg_activation_state
            .create_external_token(expired_data);
        let expired_tok = expired_tok.clone();
        state.verified_activation_tokens.insert(expired_tok.clone());

        // Creating a fresh token must prune the expired token from both structures.
        let fresh_tok = XdgActivationToken::from("fresh-test-token".to_string());
        assert!(state.token_created(fresh_tok, XdgActivationTokenData::default()));
        assert!(
            state
                .xdg_activation_state
                .data_for_token(&expired_tok)
                .is_none(),
            "expired token must be pruned from xdg_activation_state on token_created"
        );
        assert!(
            !state.verified_activation_tokens.contains(&expired_tok),
            "expired token must be pruned from verified_activation_tokens on token_created"
        );

        // Fill up to MAX_LIVE_ACTIVATION_TOKENS fresh tokens; the next creation must be rejected.
        for _ in 0..MAX_LIVE_ACTIVATION_TOKENS {
            let _ = state.xdg_activation_state.create_external_token(None);
        }
        assert_eq!(
            state.xdg_activation_state.tokens().count(),
            MAX_LIVE_ACTIVATION_TOKENS
        );
        let overflow_tok = XdgActivationToken::from("overflow-test-token".to_string());
        assert!(
            !state.token_created(overflow_tok, XdgActivationTokenData::default()),
            "token_created must reject new tokens once MAX_LIVE_ACTIVATION_TOKENS is reached"
        );
    }
}
