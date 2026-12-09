//! Standard desktop ecosystem protocol handlers:
//! - `xdg_activation_v1` (focus/activate target window on valid token)
//! - `zwp_idle_inhibit_manager_v1` (suppress idle notifications while surface is visible)
//! - `ext_idle_notifier_v1` (track seat input activity and fire `idled`/`resumed`)

use std::cell::Cell;
use std::time::Duration;

use leaf_core::{CoreAction, CoreEvent, NodeSelector, WindowId, WorkspaceId};
use smithay::input::Seat;
use smithay::reexports::wayland_protocols::wp::content_type::v1::server::wp_content_type_v1;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::{self, TraversalAction};
use smithay::wayland::content_type::ContentTypeSurfaceCachedState;
use smithay::wayland::idle_inhibit::IdleInhibitHandler;
use smithay::wayland::idle_notify::{IdleNotifierHandler, IdleNotifierState};
use smithay::wayland::xdg_activation::{
    XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
};
use tracing::debug;

use crate::state::{LeafState, PendingSurfaceActivation};

const MAX_ACTIVATION_TOKEN_AGE: Duration = Duration::from_secs(10);
const STARTUP_ACTIVATION_TOKEN_AGE: Duration = Duration::from_secs(60);
const MAX_LIVE_ACTIVATION_TOKENS: usize = 256;

const fn token_max_age(is_startup: bool) -> Duration {
    if is_startup {
        STARTUP_ACTIVATION_TOKEN_AGE
    } else {
        MAX_ACTIVATION_TOKEN_AGE
    }
}

pub(crate) fn prune_expired_activation_tokens(state: &mut LeafState) {
    let mut expired_tokens = Vec::new();
    let startup_tokens = &state.startup_activation_tokens;
    state.xdg_activation_state.retain_tokens(|tok, data| {
        let max_age = token_max_age(startup_tokens.contains_key(tok));
        let keep = data.timestamp.elapsed() <= max_age;
        if !keep {
            expired_tokens.push(tok.clone());
        }
        keep
    });
    for expired in expired_tokens {
        state.verified_activation_tokens.remove(&expired);
        state.startup_activation_tokens.remove(&expired);
    }
    state
        .pending_surface_activations
        .retain(|_, pending| pending.surface.is_alive());
}

/// Mint a compositor-owned startup notification token (`XDG_ACTIVATION_TOKEN`) bound to the
/// currently active workspace, respecting session lock and the live token cap.
pub(crate) fn mint_startup_activation_token(state: &mut LeafState) -> Option<XdgActivationToken> {
    prune_expired_activation_tokens(state);

    if state.is_session_locked() {
        debug!("skipping startup xdg_activation_v1 token minting while session is locked");
        return None;
    }

    let live_count = state.xdg_activation_state.tokens().count();
    if live_count >= MAX_LIVE_ACTIVATION_TOKENS {
        debug!(
            live_count,
            "skipping startup xdg_activation_v1 token minting (live token cap reached)"
        );
        return None;
    }

    let origin_ws = state.core.active_or_fallback_workspace();
    let (token, _) = state
        .xdg_activation_state
        .create_external_token(XdgActivationTokenData::default());
    let token = token.clone();
    state
        .startup_activation_tokens
        .insert(token.clone(), origin_ws);
    Some(token)
}

/// Immediately revoke a compositor-minted startup token (e.g. if `Command::spawn` fails).
pub(crate) fn revoke_startup_activation_token(state: &mut LeafState, token: &XdgActivationToken) {
    state.xdg_activation_state.remove_token(token);
    state.startup_activation_tokens.remove(token);
}

/// Resolve and consume a compositor-minted startup notification token (e.g. from X11
/// `_NET_STARTUP_ID`) after pruning expired tokens. Removes the matched token from both
/// `startup_activation_tokens` and `xdg_activation_state` so hybrid Wayland/X11 clients
/// cannot consume the same token twice.
pub(crate) fn consume_startup_activation_token(
    state: &mut LeafState,
    raw_token: &str,
) -> Option<WorkspaceId> {
    prune_expired_activation_tokens(state);
    if raw_token.is_empty() {
        return None;
    }
    let token = XdgActivationToken::from(raw_token.to_string());
    let ws_id = state.startup_activation_tokens.remove(&token)?;
    state.verified_activation_tokens.remove(&token);
    state.xdg_activation_state.remove_token(&token);
    Some(ws_id)
}

/// Switch workspace (or reveal in the Ring) and focus an already-mapped window for a verified
/// client-to-client `xdg_activation_v1` request.
pub(crate) fn activate_mapped_window_focus(state: &mut LeafState, window_id: WindowId) {
    if let Some(ws_id) = state.core.windows.get(window_id).and_then(|w| w.workspace) {
        state.dismiss_popup_grabs_without_reevaluate();

        // If the target window lives on an unviewed workspace, switch to that workspace first.
        if state.core.monitor_for_workspace(ws_id).is_none()
            && let Some(ws_name) = state.core.workspaces.get(ws_id).map(|w| w.name.clone())
        {
            let _ = state.apply_core_action(CoreAction::FocusWorkspace { name: ws_name });
        }

        // Release any OnDemand layer-shell focus so the activated window takes keyboard focus.
        state.focus_arbiter.on_demand_layer_surface = None;
        state.apply_core_event(CoreEvent::PointerFocusWindow { window_id });
        state.reevaluate_focus();
    } else if state.core.is_in_ring(window_id) {
        state.dismiss_popup_grabs_without_reevaluate();
        state.focus_arbiter.on_demand_layer_surface = None;
        let effects = state.core.activate_ring_window(window_id);
        state.execute_effects(effects);
        state.reevaluate_focus();
    } else if state.core.is_hud_window(window_id) {
        state.dismiss_popup_grabs_without_reevaluate();
        state.focus_arbiter.on_demand_layer_surface = None;
        let effects = state.core.activate_hud_window(window_id);
        state.execute_effects(effects);
        state.reevaluate_focus();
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
        let startup_ws = self.startup_activation_tokens.remove(&token);
        let was_verified = self.verified_activation_tokens.remove(&token);
        self.xdg_activation_state.remove_token(&token);
        prune_expired_activation_tokens(self);

        let max_age = token_max_age(startup_ws.is_some());
        if token_data.timestamp.elapsed() > max_age {
            debug!("ignoring expired xdg_activation_v1 token");
            return;
        }

        // Never activate, focus, or mark desktop windows urgent while the session is locked.
        if self.is_session_locked() {
            debug!("ignoring xdg_activation_v1 request while session is locked");
            return;
        }

        let surface_id = surface.id();
        let Some(&window_id) = self.surface_to_window.get(&surface_id) else {
            debug!(
                ?surface_id,
                startup = startup_ws.is_some(),
                verified = was_verified,
                "queuing pre-commit xdg_activation_v1 request for pending surface"
            );
            let entry = self
                .pending_surface_activations
                .entry(surface_id)
                .or_insert_with(|| PendingSurfaceActivation {
                    surface: surface.clone(),
                    startup_workspace: None,
                    focus_on_map: false,
                    mark_urgent: false,
                });
            if let Some(ws_id) = startup_ws {
                entry.startup_workspace = Some(ws_id);
            } else if was_verified {
                entry.focus_on_map = true;
            } else {
                entry.mark_urgent = true;
            }
            return;
        };

        if let Some(target_ws) = startup_ws {
            let Some(win) = self.core.windows.get(window_id) else {
                return;
            };
            if !self.core.is_in_ring(window_id)
                && !self.core.is_hud_window(window_id)
                && !win.explicit_workspace_rule
                && win.workspace != Some(target_ws)
                && let Some(ws_name) = self.core.workspaces.get(target_ws).map(|w| w.name.clone())
            {
                let _ = self.apply_core_action(CoreAction::MoveToWorkspace {
                    name: ws_name,
                    target: Some(NodeSelector::Window(window_id)),
                });
            }

            // If the window is already active on the currently focused monitor's active workspace,
            // focus it normally; never yank focus away if the user switched to another workspace.
            let active_ws = self
                .core
                .focused_monitor
                .and_then(|mid| self.core.monitors.get(mid))
                .map(|m| m.active_workspace);
            let win_ws_active = self
                .core
                .windows
                .get(window_id)
                .filter(|w| w.is_active())
                .and_then(|w| w.workspace);
            if active_ws.is_some() && win_ws_active == active_ws {
                self.dismiss_popup_grabs_without_reevaluate();
                self.focus_arbiter.on_demand_layer_surface = None;
                self.apply_core_event(CoreEvent::PointerFocusWindow { window_id });
                self.reevaluate_focus();
            }
            return;
        }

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

        if self
            .core
            .windows
            .get(window_id)
            .is_some_and(|w| !w.is_active())
        {
            let entry = self
                .pending_surface_activations
                .entry(surface_id)
                .or_insert_with(|| PendingSurfaceActivation {
                    surface: surface.clone(),
                    startup_workspace: None,
                    focus_on_map: false,
                    mark_urgent: false,
                });
            entry.focus_on_map = true;
            return;
        }

        activate_mapped_window_focus(self, window_id);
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

/// Precedence rank for `wp_content_type_v1::Type` when aggregating across surfaces on an output.
///
/// Higher values win: `Game` (3) > `Video` (2) > `Photo` (1) > `None` (0).
#[must_use]
pub const fn content_type_precedence(ty: wp_content_type_v1::Type) -> u8 {
    match ty {
        wp_content_type_v1::Type::Game => 3,
        wp_content_type_v1::Type::Video => 2,
        wp_content_type_v1::Type::Photo => 1,
        wp_content_type_v1::Type::None | _ => 0,
    }
}

/// Merge two `wp_content_type_v1::Type` values according to [`content_type_precedence`]
/// (`Game` > `Video` > `Photo` > `None`).
#[must_use]
pub const fn merge_content_type(
    a: wp_content_type_v1::Type,
    b: wp_content_type_v1::Type,
) -> wp_content_type_v1::Type {
    if content_type_precedence(b) > content_type_precedence(a) {
        b
    } else {
        a
    }
}

/// Inspect committed `ContentTypeSurfaceCachedState` across `root` and all descendant subsurfaces,
/// returning the highest-precedence content type (`Game` > `Video` > `Photo` > `None`).
#[must_use]
pub fn surface_tree_content_type(root: &WlSurface) -> wp_content_type_v1::Type {
    let best = Cell::new(wp_content_type_v1::Type::None);
    compositor::with_surface_tree_downward(
        root,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |_, states, _| {
            let current = *states
                .cached_state
                .get::<ContentTypeSurfaceCachedState>()
                .current()
                .content_type();
            best.set(merge_content_type(best.get(), current));
        },
        |_, _, _| best.get() != wp_content_type_v1::Type::Game,
    );
    best.get()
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

    #[test]
    fn startup_token_uses_longer_ttl_and_prunes_in_lockstep() {
        let mut comp = HeadlessCompositor::new(Config::default());
        let state = comp.state_mut();
        let ws = state.core.active_or_fallback_workspace();

        // 15s-old client token (> 10s MAX_ACTIVATION_TOKEN_AGE) -> must be pruned.
        let (expired_client_tok, _) =
            state
                .xdg_activation_state
                .create_external_token(XdgActivationTokenData {
                    timestamp: Instant::now() - MAX_ACTIVATION_TOKEN_AGE - Duration::from_secs(5),
                    ..XdgActivationTokenData::default()
                });
        let expired_client_tok = expired_client_tok.clone();
        state
            .verified_activation_tokens
            .insert(expired_client_tok.clone());

        // 30s-old startup token (> 10s client TTL, < 60s startup TTL) -> must survive pruning.
        let (live_startup_tok, _) =
            state
                .xdg_activation_state
                .create_external_token(XdgActivationTokenData {
                    timestamp: Instant::now() - Duration::from_secs(30),
                    ..XdgActivationTokenData::default()
                });
        let live_startup_tok = live_startup_tok.clone();
        state
            .startup_activation_tokens
            .insert(live_startup_tok.clone(), ws);

        // 65s-old startup token (> 60s STARTUP_ACTIVATION_TOKEN_AGE) -> must be pruned in lockstep.
        let (expired_startup_tok, _) =
            state
                .xdg_activation_state
                .create_external_token(XdgActivationTokenData {
                    timestamp: Instant::now()
                        - STARTUP_ACTIVATION_TOKEN_AGE
                        - Duration::from_secs(5),
                    ..XdgActivationTokenData::default()
                });
        let expired_startup_tok = expired_startup_tok.clone();
        state
            .startup_activation_tokens
            .insert(expired_startup_tok.clone(), ws);

        prune_expired_activation_tokens(state);

        assert!(
            state
                .xdg_activation_state
                .data_for_token(&expired_client_tok)
                .is_none()
        );
        assert!(
            !state
                .verified_activation_tokens
                .contains(&expired_client_tok)
        );
        assert!(
            state
                .xdg_activation_state
                .data_for_token(&live_startup_tok)
                .is_some(),
            "startup token within 60s TTL must survive pruning"
        );
        assert_eq!(
            state.startup_activation_tokens.get(&live_startup_tok),
            Some(&ws)
        );
        assert!(
            state
                .xdg_activation_state
                .data_for_token(&expired_startup_tok)
                .is_none(),
            "startup token past 60s TTL must be pruned from xdg_activation_state"
        );
        assert!(
            !state
                .startup_activation_tokens
                .contains_key(&expired_startup_tok),
            "startup token past 60s TTL must be pruned from startup_activation_tokens in lockstep"
        );
    }

    #[test]
    fn content_type_precedence_prefers_game_over_video_photo_none() {
        use wp_content_type_v1::Type;

        assert!(content_type_precedence(Type::Game) > content_type_precedence(Type::Video));
        assert!(content_type_precedence(Type::Video) > content_type_precedence(Type::Photo));
        assert!(content_type_precedence(Type::Photo) > content_type_precedence(Type::None));

        assert_eq!(merge_content_type(Type::None, Type::Photo), Type::Photo);
        assert_eq!(merge_content_type(Type::Photo, Type::None), Type::Photo);
        assert_eq!(merge_content_type(Type::Photo, Type::Video), Type::Video);
        assert_eq!(merge_content_type(Type::Video, Type::Photo), Type::Video);
        assert_eq!(merge_content_type(Type::Video, Type::Game), Type::Game);
        assert_eq!(merge_content_type(Type::Game, Type::Video), Type::Game);
        assert_eq!(merge_content_type(Type::None, Type::None), Type::None);
    }
}
