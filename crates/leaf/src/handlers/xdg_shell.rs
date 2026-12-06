//! `xdg-shell` (`xdg_toplevel`, `xdg_popup`) and `zxdg_decoration_manager_v1` handlers.

use leaf_core::{CoreAction, CoreEvent, NodeSelector, WindowMeta, WindowType};
use smithay::desktop::{self, PopupKind};
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Rectangle, Serial};
use smithay::wayland::compositor;
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;
use smithay::wayland::shell::xdg::{
    Configure, PopupSurface, PositionerState, SurfaceCachedState, ToplevelSurface, XdgShellHandler,
    XdgShellState, XdgToplevelSurfaceData,
};
use tracing::warn;

use crate::handlers::pointer_constraints;
use crate::input::pointer;
use crate::state::{LeafState, ManagedWindow, PendingToplevel};

impl XdgShellHandler for LeafState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let id = surface.wl_surface().id();
        self.pending_toplevels.insert(
            id,
            PendingToplevel {
                surface,
                core_window_id: None,
            },
        );
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let id = surface.wl_surface().id();
        self.pending_toplevels.remove(&id);
        if let Some(win_id) = self.surface_to_window.remove(&id) {
            pointer_constraints::deactivate_constraint_for_surface(self, surface.wl_surface());
            self.mapped_windows.remove(&win_id);
            self.in_flight_configures.remove(&win_id);
            self.coalesced_configures.remove(&win_id);
            self.apply_core_event(CoreEvent::WindowUnmapped { window_id: win_id });
            pointer::cancel_grab_if_invalidated(self);
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        constrain_popup_geometry(self, &surface, positioner);
        // Layer-shell popups arrive here first with `parent = None` before
        // `zwlr_layer_surface_v1.get_popup` assigns the layer parent and dispatches
        // `WlrLayerShellHandler::new_popup`.
        if surface.get_parent_surface().is_some()
            && let Err(err) = self.popups.track_popup(PopupKind::Xdg(surface))
        {
            warn!("failed to track xdg_popup: {err}");
        }
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        let constrained = compute_popup_geometry(self, &surface, positioner);
        surface.with_pending_state(|state| {
            state.geometry = constrained;
        });
        surface.send_repositioned(token);
        if let Err(err) = surface.send_configure() {
            warn!("failed to send popup configure on reposition: {err}");
        }
    }

    fn grab(&mut self, surface: PopupSurface, _seat: WlSeat, _serial: Serial) {
        self.focus_arbiter.popup_grab_surface = Some(surface.wl_surface().clone());
        self.reevaluate_focus();
    }

    fn popup_destroyed(&mut self, surface: PopupSurface) {
        if self.focus_arbiter.popup_grab_surface.as_ref() == Some(surface.wl_surface()) {
            self.focus_arbiter.popup_grab_surface = None;
            self.reevaluate_focus();
        }
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, _output: Option<WlOutput>) {
        // TODO(phase1): Record fullscreen requests that arrive before the initial commit so
        // they take effect once `on_window_pending` registers the window.
        let Some(&win_id) = self.surface_to_window.get(&surface.wl_surface().id()) else {
            return;
        };
        let already_fs = self
            .core
            .windows
            .get(win_id)
            .and_then(|w| self.core.workspaces.get(w.workspace))
            .is_some_and(|ws| ws.fullscreen == Some(win_id));
        if !already_fs {
            let _ = self.apply_core_action(CoreAction::ToggleFullscreen {
                target: Some(NodeSelector::Window(win_id)),
            });
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        let Some(&win_id) = self.surface_to_window.get(&surface.wl_surface().id()) else {
            return;
        };
        let is_fs = self
            .core
            .windows
            .get(win_id)
            .and_then(|w| self.core.workspaces.get(w.workspace))
            .is_some_and(|ws| ws.fullscreen == Some(win_id));
        if is_fs {
            let _ = self.apply_core_action(CoreAction::ToggleFullscreen {
                target: Some(NodeSelector::Window(win_id)),
            });
        }
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        sync_window_meta_update(self, &surface);
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        sync_window_meta_update(self, &surface);
    }

    fn ack_configure(&mut self, surface: WlSurface, configure: Configure) {
        self.on_ack_configure(&surface, configure);
    }
}

impl XdgDecorationHandler for LeafState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(zxdg_toplevel_decoration_v1::Mode::ServerSide);
        });
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }

    fn request_mode(
        &mut self,
        toplevel: ToplevelSurface,
        _mode: zxdg_toplevel_decoration_v1::Mode,
    ) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(zxdg_toplevel_decoration_v1::Mode::ServerSide);
        });
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(zxdg_toplevel_decoration_v1::Mode::ServerSide);
        });
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }

    fn decoration_destroyed(&mut self, _toplevel: ToplevelSurface) {}
}

/// Handle `wl_surface.commit` for pending `xdg_toplevel`s (two-stage lifecycle) and `xdg_popup`s.
pub fn handle_surface_commit(
    state: &mut LeafState,
    surface: &WlSurface,
    committed_new_buffer: bool,
) {
    let surface_id = surface.id();

    if let Some((toplevel, existing_win_id)) = state
        .pending_toplevels
        .get(&surface_id)
        .map(|p| (p.surface.clone(), p.core_window_id))
    {
        // Stage 1: Initial empty commit -> register Pending window and send initial configure.
        let win_id = if let Some(win_id) = existing_win_id {
            win_id
        } else {
            let meta = extract_window_meta(state, &toplevel);
            let (win_id, effects) = state.core.on_window_pending(meta);
            if let Some(pending) = state.pending_toplevels.get_mut(&surface_id) {
                pending.core_window_id = Some(win_id);
            }
            state
                .mapped_windows
                .insert(win_id, ManagedWindow::Wayland(toplevel.clone()));
            state.surface_to_window.insert(surface_id.clone(), win_id);
            state.execute_effects(effects);
            if !toplevel.is_initial_configure_sent() {
                toplevel.send_configure();
            }
            win_id
        };

        // Stage 2: First non-null buffer commit -> promote window to Active.
        if committed_new_buffer {
            state.pending_toplevels.remove(&surface_id);
            state.apply_core_event(CoreEvent::WindowActivated { window_id: win_id });
        }
        return;
    }

    // TODO(phase1): Handle null-buffer unmap (`BufferAssignment::Removed`) for already-mapped
    // toplevels so clients that unmap and re-map a surface without destroying it transition back
    // to the pending lifecycle cleanly.

    // Initial configure for `xdg_popup` on its first commit.
    if let Some(PopupKind::Xdg(popup)) = state.popups.find_popup(surface)
        && !popup.is_initial_configure_sent()
        && let Err(err) = popup.send_configure()
    {
        warn!("failed to send initial xdg_popup configure: {err}");
    }
}

/// Extract normalized `WindowMeta` from an `xdg_toplevel`, synthesizing `WindowType::Dialog`
/// when `parent.is_some()` or when `min_size == max_size` with both dimensions `> 0`.
fn extract_window_meta(state: &LeafState, toplevel: &ToplevelSurface) -> WindowMeta {
    let wl_surface = toplevel.wl_surface();
    let parent = toplevel.parent();
    let transient_for = parent
        .as_ref()
        .and_then(|p| state.surface_to_window.get(&p.id()).copied());

    let (app_id, title, min_size, max_size) = compositor::with_states(wl_surface, |states| {
        let (app_id, title) = states
            .data_map
            .get::<XdgToplevelSurfaceData>()
            .and_then(|d| d.lock().ok())
            .map_or((None, None), |guard| {
                (guard.app_id.clone(), guard.title.clone())
            });
        let mut cached = states.cached_state.get::<SurfaceCachedState>();
        let current = cached.current();
        (app_id, title, current.min_size, current.max_size)
    });

    let fixed_size = min_size.w > 0 && min_size.h > 0 && min_size == max_size;
    let window_type = if parent.is_some() || fixed_size {
        WindowType::Dialog
    } else {
        WindowType::Normal
    };

    WindowMeta {
        app_id,
        instance: None,
        title,
        role: None,
        window_type,
        transient_for,
        is_xwayland: false,
    }
}

fn sync_window_meta_update(state: &mut LeafState, toplevel: &ToplevelSurface) {
    let Some(&win_id) = state.surface_to_window.get(&toplevel.wl_surface().id()) else {
        return;
    };
    let meta = extract_window_meta(state, toplevel);
    state.apply_core_event(CoreEvent::WindowMetaUpdated {
        window_id: win_id,
        meta,
    });
}

/// Constrain an `xdg_popup`'s pending geometry against the hosting monitor's full `geometry`.
pub(crate) fn constrain_popup_geometry(
    state: &LeafState,
    popup: &PopupSurface,
    positioner: PositionerState,
) {
    let constrained = compute_popup_geometry(state, popup, positioner);
    popup.with_pending_state(|pending| {
        pending.geometry = constrained;
    });
}

/// Constrain an `xdg_popup` positioner against the hosting monitor's **full `geometry`**
/// (never the parent window's narrower tiled slot).
fn compute_popup_geometry(
    state: &LeafState,
    popup: &PopupSurface,
    positioner: PositionerState,
) -> Rectangle<i32, Logical> {
    let root_surface = desktop::find_popup_root_surface(&PopupKind::Xdg(popup.clone()))
        .ok()
        .or_else(|| popup.get_parent_surface());

    if let Some(root) = root_surface
        && let Some((mon_geom, win_rect)) = state.monitor_and_window_rect_for_surface(&root)
    {
        // TODO(phase1-batch2): For nested popups whose immediate parent is another popup,
        // subtract the parent popup's toplevel-relative offset so `target` is in immediate-parent
        // coordinates.
        let target: Rectangle<i32, Logical> = Rectangle::new(
            (mon_geom.x - win_rect.x, mon_geom.y - win_rect.y).into(),
            (mon_geom.width, mon_geom.height).into(),
        );
        return positioner.get_unconstrained_geometry(target);
    }

    positioner.get_geometry()
}
