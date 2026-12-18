//! `xdg-shell` (`xdg_toplevel`, `xdg_popup`), `zxdg_decoration_manager_v1`, and
//! `org_kde_kwin_server_decoration_manager` handlers.

use std::collections::HashSet;

use leaf_core::{
    CoreAction, CoreEvent, Effect, NodeSelector, Rect, WindowId, WindowMeta, WindowType,
};
use smithay::desktop::{self, PopupKind, PopupManager};
use smithay::input::Seat;
use smithay::input::pointer::CursorIcon;
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::{self, XdgToplevel};
use smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration::{
    self, OrgKdeKwinServerDecoration,
};
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource, WEnum};
use smithay::utils::{Logical, Point, Rectangle, Serial, Size};
use smithay::wayland::compositor;
use smithay::wayland::shell::kde::decoration::{KdeDecorationHandler, KdeDecorationState};
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;
use smithay::wayland::shell::xdg::dialog::{ToplevelDialogHint, XdgDialogHandler};
use smithay::wayland::shell::xdg::{
    Configure, PopupSurface, PositionerState, SurfaceCachedState, ToplevelSurface, XdgShellHandler,
    XdgShellState, XdgToplevelSurfaceData,
};
use smithay::wayland::xdg_foreign::{XdgForeignHandler, XdgForeignState};
use smithay::wayland::xdg_toplevel_tag::{XdgToplevelTagHandler, XdgToplevelTagSurfaceData};
use tracing::warn;

use crate::handlers::{desktop_protocols, pointer_constraints, toplevel_drag};
use crate::input::pointer::{self, ActivePointerGrab, PointerGrab};
use crate::state::{GrabbedPopup, LeafState, ManagedWindow, PendingToplevel};

/// Buffer state committed on a `wl_surface.commit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferCommit {
    /// No buffer attachment change in this commit.
    None,
    /// A new non-null buffer was attached and committed.
    NewBuffer,
    /// A null buffer (`BufferAssignment::Removed`) was attached and committed.
    Removed,
}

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
                initial_fullscreen: false,
                initial_fullscreen_output: None,
            },
        );
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let id = surface.wl_surface().id();
        toplevel_drag::on_toplevel_unmapped(self, &id);
        self.pending_toplevels.remove(&id);
        self.pending_surface_activations.remove(&id);
        self.dismiss_popup_grabs_for_root(surface.wl_surface());
        if let Some(&win_id) = self.surface_to_window.get(&id) {
            self.cleanup_unmapped_window(win_id);
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        self.surface_topology_generation = self.surface_topology_generation.wrapping_add(1);
        constrain_popup_geometry(self, &surface, positioner);
        // Layer-shell popups arrive here first with `parent = None` before
        // `zwlr_layer_surface_v1.get_popup` assigns the layer parent and dispatches
        // `WlrLayerShellHandler::new_popup`.
        if surface.get_parent_surface().is_some() {
            let popup_surface = surface.wl_surface().clone();
            let popup_id = popup_surface.id();
            match self.popups.track_popup(PopupKind::Xdg(surface)) {
                Ok(()) => {
                    self.tracked_popups.insert(popup_id);
                    if let Some(mid) = self.monitor_for_surface(&popup_surface) {
                        self.sync_surface_output(&popup_surface, Some(mid));
                    }
                }
                Err(err) => {
                    warn!("failed to track xdg_popup: {err}");
                }
            }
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
            state.positioner = positioner;
        });
        surface.send_repositioned(token);
        if let Err(err) = surface.send_configure() {
            warn!("failed to send popup configure on reposition: {err}");
        }
    }

    fn grab(&mut self, surface: PopupSurface, seat: WlSeat, serial: Serial) {
        if self.is_session_locked() {
            surface.send_popup_done();
            return;
        }
        if Seat::<Self>::from_resource(&seat).as_ref() != Some(&self.seat) {
            surface.send_popup_done();
            return;
        }
        let root_surface = desktop::find_popup_root_surface(&PopupKind::Xdg(surface.clone()))
            .ok()
            .or_else(|| surface.get_parent_surface());
        let Some(root) = root_surface else {
            surface.send_popup_done();
            return;
        };
        if !self.is_surface_visible(&root) {
            surface.send_popup_done();
            return;
        }

        let root_client = root.client();
        let kb_matches = self
            .seat
            .get_keyboard()
            .and_then(|kb| kb.current_focus())
            .and_then(|f| f.wl_surface())
            .is_some_and(|s| s == root || (root_client.is_some() && s.client() == root_client));
        let ptr_matches = self
            .seat
            .get_pointer()
            .and_then(|p| p.current_focus())
            .and_then(|f| f.wl_surface())
            .is_some_and(|s| s == root || (root_client.is_some() && s.client() == root_client));
        if !kb_matches && !ptr_matches {
            surface.send_popup_done();
            return;
        }

        let parent_surface = surface.get_parent_surface();
        let root_client_id = root_client.as_ref().map(Client::id);
        let serial_from_input = root_client_id.as_ref().is_some_and(|cid| {
            self.recent_input_serials
                .iter()
                .any(|(recorded_cid, recorded_serial)| {
                    recorded_cid == cid && *recorded_serial == serial
                })
        });
        let serial_from_stack = root_client_id.as_ref().is_some_and(|cid| {
            parent_surface.as_ref().is_some_and(|parent| {
                self.focus_arbiter
                    .popup_grab_stack
                    .iter()
                    .any(|entry| entry.popup.wl_surface() == parent)
            }) && self.focus_arbiter.popup_grab_stack.iter().any(|entry| {
                entry.serial == serial
                    && entry.popup.wl_surface().client().map(|c| c.id()).as_ref() == Some(cid)
            })
        });
        if !serial_from_input && !serial_from_stack {
            surface.send_popup_done();
            return;
        }

        // Guard against duplicate push if `surface` is already on the grab stack.
        if self
            .focus_arbiter
            .popup_grab_stack
            .iter()
            .any(|entry| entry.popup.wl_surface() == surface.wl_surface())
        {
            self.reevaluate_focus();
            return;
        }

        if self.focus_arbiter.popup_grab_stack.is_empty()
            || parent_surface.as_ref()
                == self
                    .focus_arbiter
                    .popup_grab_stack
                    .last()
                    .map(|entry| entry.popup.wl_surface())
        {
            self.focus_arbiter.popup_grab_stack.push(GrabbedPopup {
                popup: surface,
                serial,
            });
        } else if let Some(idx) = parent_surface.as_ref().and_then(|parent| {
            self.focus_arbiter
                .popup_grab_stack
                .iter()
                .position(|entry| entry.popup.wl_surface() == parent)
        }) {
            for entry in self.focus_arbiter.popup_grab_stack.drain((idx + 1)..).rev() {
                if entry.popup.alive() {
                    entry.popup.send_popup_done();
                }
            }
            self.focus_arbiter.popup_grab_stack.push(GrabbedPopup {
                popup: surface,
                serial,
            });
        } else {
            self.dismiss_popup_grabs_without_reevaluate();
            self.focus_arbiter.popup_grab_stack.push(GrabbedPopup {
                popup: surface,
                serial,
            });
        }

        self.reevaluate_focus();
    }

    fn popup_destroyed(&mut self, surface: PopupSurface) {
        self.tracked_popups.remove(&surface.wl_surface().id());
        if let Some(idx) = self
            .focus_arbiter
            .popup_grab_stack
            .iter()
            .position(|entry| entry.popup.wl_surface() == surface.wl_surface())
        {
            for entry in self.focus_arbiter.popup_grab_stack.drain(idx..).rev() {
                if entry.popup.wl_surface() != surface.wl_surface() && entry.popup.alive() {
                    entry.popup.send_popup_done();
                }
            }
            self.reevaluate_focus();
        }
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, output: Option<WlOutput>) {
        let surface_id = surface.wl_surface().id();
        let Some(&win_id) = self.surface_to_window.get(&surface_id) else {
            if let Some(pending) = self.pending_toplevels.get_mut(&surface_id) {
                pending.initial_fullscreen = true;
                pending.initial_fullscreen_output = output;
            }
            return;
        };
        if self.is_session_locked() {
            surface.send_configure();
            return;
        }
        let mut effects = Vec::new();
        if let Some(target_ws_name) =
            fullscreen_target_workspace_name(self, win_id, output.as_ref())
            && let Ok(move_effects) = self.core.apply(CoreAction::MoveToWorkspace {
                name: target_ws_name,
                target: Some(NodeSelector::Window(win_id)),
            })
        {
            effects.extend(move_effects);
        }
        let already_fs = self
            .core
            .windows
            .get(win_id)
            .and_then(|w| w.workspace)
            .and_then(|ws| self.core.workspaces.get(ws))
            .is_some_and(|ws| ws.fullscreen == Some(win_id));
        if !already_fs
            && let Ok(fs_effects) = self.core.apply(CoreAction::ToggleFullscreen {
                target: Some(NodeSelector::Window(win_id)),
            })
        {
            effects.extend(fs_effects);
        }
        dedup_configure_window_effects(&mut effects);
        let sent_configure = effects
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { id, .. } if *id == win_id));
        if !effects.is_empty() {
            self.execute_effects(effects);
        }
        if !sent_configure {
            surface.send_configure();
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        let surface_id = surface.wl_surface().id();
        let Some(&win_id) = self.surface_to_window.get(&surface_id) else {
            if let Some(pending) = self.pending_toplevels.get_mut(&surface_id) {
                pending.initial_fullscreen = false;
                pending.initial_fullscreen_output = None;
            }
            return;
        };
        if self.is_session_locked() {
            surface.send_configure();
            return;
        }
        let is_fs = self
            .core
            .windows
            .get(win_id)
            .and_then(|w| w.workspace)
            .and_then(|ws| self.core.workspaces.get(ws))
            .is_some_and(|ws| ws.fullscreen == Some(win_id));
        let mut sent_configure = false;
        if is_fs
            && let Ok(effects) = self.core.apply(CoreAction::ToggleFullscreen {
                target: Some(NodeSelector::Window(win_id)),
            })
        {
            sent_configure = effects
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { id, .. } if *id == win_id));
            self.execute_effects(effects);
        }
        if !sent_configure {
            surface.send_configure();
        }
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        if surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        if surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }

    fn move_request(&mut self, surface: ToplevelSurface, seat: WlSeat, serial: Serial) {
        let Some((win_id, button, _start_rect)) =
            validate_interactive_floating_grab(self, &surface, &seat, serial)
        else {
            return;
        };

        self.dismiss_popup_grabs();
        pointer_constraints::deactivate_active_constraint(self, false);
        self.pointer.grab = Some(ActivePointerGrab {
            button,
            kind: PointerGrab::MoveFloating {
                window_id: win_id,
                start_pos: self.pointer.location,
                last_applied_dx: 0,
                last_applied_dy: 0,
            },
        });
        pointer::set_compositor_cursor(self, CursorIcon::Grabbing);
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        seat: WlSeat,
        serial: Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        let (resize_left, resize_right, resize_top, resize_bottom, cursor_icon) = match edges {
            xdg_toplevel::ResizeEdge::Top => (false, false, true, false, CursorIcon::NsResize),
            xdg_toplevel::ResizeEdge::Bottom => (false, false, false, true, CursorIcon::NsResize),
            xdg_toplevel::ResizeEdge::Left => (true, false, false, false, CursorIcon::EwResize),
            xdg_toplevel::ResizeEdge::Right => (false, true, false, false, CursorIcon::EwResize),
            xdg_toplevel::ResizeEdge::TopLeft => (true, false, true, false, CursorIcon::NwseResize),
            xdg_toplevel::ResizeEdge::BottomRight => {
                (false, true, false, true, CursorIcon::NwseResize)
            }
            xdg_toplevel::ResizeEdge::TopRight => {
                (false, true, true, false, CursorIcon::NeswResize)
            }
            xdg_toplevel::ResizeEdge::BottomLeft => {
                (true, false, false, true, CursorIcon::NeswResize)
            }
            xdg_toplevel::ResizeEdge::None | _ => return,
        };

        let Some((win_id, button, start_rect)) =
            validate_interactive_floating_grab(self, &surface, &seat, serial)
        else {
            return;
        };

        self.dismiss_popup_grabs();
        pointer_constraints::deactivate_active_constraint(self, false);
        self.interactive_resize_active = true;
        self.pointer.grab = Some(ActivePointerGrab {
            button,
            kind: PointerGrab::ResizeFloating {
                window_id: win_id,
                start_pos: self.pointer.location,
                start_rect,
                last_applied_rect: start_rect,
                resize_left,
                resize_right,
                resize_top,
                resize_bottom,
            },
        });
        pointer::set_compositor_cursor(self, cursor_icon);
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        sync_window_meta_update(self, &surface);
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        sync_window_meta_update(self, &surface);
    }

    fn parent_changed(&mut self, surface: ToplevelSurface) {
        sync_window_meta_update(self, &surface);
    }

    fn ack_configure(&mut self, surface: WlSurface, configure: Configure) {
        self.on_ack_configure(&surface, configure);
    }
}

fn validate_interactive_floating_grab(
    state: &LeafState,
    surface: &ToplevelSurface,
    seat: &WlSeat,
    serial: Serial,
) -> Option<(WindowId, u32, Rect)> {
    // Reject move/resize requests during an active DnD grab (works around GTK bug #7113
    // where spurious `xdg_toplevel.move` requests can fire while dragging).
    if state.is_session_locked() || state.pointer.grab.is_some() || state.dnd_grab_active {
        return None;
    }
    if Seat::<LeafState>::from_resource(seat).as_ref() != Some(&state.seat) {
        return None;
    }
    let client_id = surface.wl_surface().client()?.id();
    let serial_valid = state
        .recent_input_serials
        .iter()
        .any(|(recorded_cid, recorded_serial)| {
            *recorded_cid == client_id && *recorded_serial == serial
        });
    if !serial_valid {
        return None;
    }
    let button = if state.pointer.pressed_buttons.contains(&pointer::BTN_LEFT) {
        pointer::BTN_LEFT
    } else {
        *state.pointer.pressed_buttons.iter().next()?
    };
    let &win_id = state.surface_to_window.get(&surface.wl_surface().id())?;
    let win = state.core.windows.get(win_id)?;
    let is_fullscreen = win
        .workspace
        .and_then(|ws| state.core.workspaces.get(ws))
        .is_some_and(|ws| ws.fullscreen == Some(win_id));
    if !win.floating || is_fullscreen {
        return None;
    }
    Some((win_id, button, win.floating_rect))
}

/// Resolve an optional client-requested `wl_output` into the target monitor's active workspace
/// name, returning `Some(name)` only when `win_id` is not already on that monitor.
fn fullscreen_target_workspace_name(
    state: &LeafState,
    win_id: WindowId,
    output: Option<&WlOutput>,
) -> Option<String> {
    let wl_out = output?;
    let target_out = Output::from_resource(wl_out)?;
    let (&target_mid, _) = state.outputs.iter().find(|(_, o)| **o == target_out)?;
    let win_ws = state.core.windows.get(win_id)?.workspace?;
    if state.core.monitor_for_workspace(win_ws) == Some(target_mid) {
        return None;
    }
    state
        .core
        .monitors
        .get(target_mid)
        .and_then(|m| state.core.workspaces.get(m.active_workspace))
        .map(|ws| ws.name.clone())
}

/// Read the committed `(min_size, max_size)` hints from an `xdg_toplevel`'s `SurfaceCachedState`.
#[must_use]
pub fn toplevel_size_hints(toplevel: &ToplevelSurface) -> (Size<i32, Logical>, Size<i32, Logical>) {
    compositor::with_states(toplevel.wl_surface(), |states| {
        let mut cached = states.cached_state.get::<SurfaceCachedState>();
        let current = cached.current();
        (current.min_size, current.max_size)
    })
}

/// Clamp `dim` against optional Wayland/X11 `min`/`max` hints (`0` means unconstrained).
#[must_use]
pub fn clamp_dim(dim: i32, min: i32, max: i32) -> i32 {
    leaf_core::clamp_dim(dim, min, max)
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

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: zxdg_toplevel_decoration_v1::Mode) {
        // Honor the client's requested decoration mode while keeping `ServerSide` as the default
        // in `new_decoration` and `unset_mode`. Forcing a different mode during window creation
        // triggers an SDL2 bug (libsdl-org/SDL#8173) that leaves the window permanently hidden.
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(mode);
        });
        // Per xdg-decoration-v1, `set_mode` requires a configure event even if the mode did not
        // change; prior to the initial configure it will be included in the initial configure.
        if toplevel.is_initial_configure_sent() {
            toplevel.send_configure();
        }
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(zxdg_toplevel_decoration_v1::Mode::ServerSide);
        });
        // Per xdg-decoration-v1, `unset_mode` requires a configure event even when the mode is
        // already `ServerSide`.
        if toplevel.is_initial_configure_sent() {
            toplevel.send_configure();
        }
    }

    fn decoration_destroyed(&mut self, _toplevel: ToplevelSurface) {}
}

impl KdeDecorationHandler for LeafState {
    fn kde_decoration_state(&self) -> &KdeDecorationState {
        &self.kde_decoration_state
    }

    fn new_decoration(&mut self, _surface: &WlSurface, decoration: &OrgKdeKwinServerDecoration) {
        decoration.mode(org_kde_kwin_server_decoration::Mode::Server);
    }

    fn request_mode(
        &mut self,
        _surface: &WlSurface,
        decoration: &OrgKdeKwinServerDecoration,
        mode: WEnum<org_kde_kwin_server_decoration::Mode>,
    ) {
        if let WEnum::Value(mode) = mode {
            decoration.mode(mode);
        }
    }
}

impl XdgDialogHandler for LeafState {
    fn dialog_hint_changed(&mut self, toplevel: ToplevelSurface, _hint: ToplevelDialogHint) {
        sync_window_meta_update(self, &toplevel);
    }
}

impl XdgToplevelTagHandler for LeafState {
    fn set_tag(&mut self, toplevel: XdgToplevel, _tag: String) {
        if let Some(toplevel_surface) = self.xdg_shell_state.get_toplevel(&toplevel) {
            sync_window_meta_update(self, &toplevel_surface);
        }
    }

    fn set_description(&mut self, _toplevel: XdgToplevel, _description: String) {}
}

impl XdgForeignHandler for LeafState {
    fn xdg_foreign_state(&mut self) -> &mut XdgForeignState {
        &mut self.xdg_foreign_state
    }
}

/// Handle `wl_surface.commit` for pending/mapped `xdg_toplevel`s (two-stage lifecycle +
/// null-buffer unmap) and `xdg_popup`s.
pub fn handle_surface_commit(
    state: &mut LeafState,
    surface: &WlSurface,
    buffer_commit: BufferCommit,
) {
    let surface_id = surface.id();

    if let Some((toplevel, existing_win_id, want_initial_fs, initial_fs_output)) =
        state.pending_toplevels.get(&surface_id).map(|p| {
            (
                p.surface.clone(),
                p.core_window_id,
                p.initial_fullscreen,
                p.initial_fullscreen_output.clone(),
            )
        })
    {
        // Stage 1: Initial empty commit (or re-map commit) -> register Pending window and send
        // initial configure.
        let win_id = if let Some(win_id) = existing_win_id {
            win_id
        } else {
            let is_remap = toplevel.is_initial_configure_sent();
            let meta = extract_window_meta(state, &toplevel);
            let startup_workspace = state
                .pending_surface_activations
                .get_mut(&surface_id)
                .and_then(|pending| pending.startup_workspace.take());
            if state
                .pending_surface_activations
                .get(&surface_id)
                .is_some_and(|pending| !pending.focus_on_map && !pending.mark_urgent)
            {
                state.pending_surface_activations.remove(&surface_id);
            }
            let (win_id, mut effects) = state
                .core
                .on_window_pending_in_workspace(meta, startup_workspace);
            state.solid_elements.prune_stale_receptacles(&state.core);
            if let Some(pending) = state.pending_toplevels.get_mut(&surface_id) {
                pending.core_window_id = Some(win_id);
                pending.initial_fullscreen = false;
                pending.initial_fullscreen_output = None;
            }
            state
                .mapped_windows
                .insert(win_id, ManagedWindow::Wayland(toplevel.clone()));
            state.surface_to_window.insert(surface_id.clone(), win_id);
            state.sync_window_size_hints(win_id);

            if want_initial_fs {
                if let Some(target_ws_name) =
                    fullscreen_target_workspace_name(state, win_id, initial_fs_output.as_ref())
                    && let Ok(move_effects) = state.core.apply(CoreAction::MoveToWorkspace {
                        name: target_ws_name,
                        target: Some(NodeSelector::Window(win_id)),
                    })
                {
                    effects.extend(move_effects);
                    dedup_configure_window_effects(&mut effects);
                }
                let already_fs = state
                    .core
                    .windows
                    .get(win_id)
                    .and_then(|w| w.workspace)
                    .and_then(|ws| state.core.workspaces.get(ws))
                    .is_some_and(|ws| ws.fullscreen == Some(win_id));
                if !already_fs
                    && let Ok(fs_effects) = state.core.apply(CoreAction::ToggleFullscreen {
                        target: Some(NodeSelector::Window(win_id)),
                    })
                {
                    effects.extend(fs_effects);
                    dedup_configure_window_effects(&mut effects);
                }
            }

            let configured_in_effects = effects
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { id, .. } if *id == win_id));
            state.execute_effects(effects);
            if !toplevel.is_initial_configure_sent() || (is_remap && !configured_in_effects) {
                let serial = toplevel.send_configure();
                state.unacked_configure_serial.insert(win_id, serial);
            }
            win_id
        };

        // Keep size hints synchronized on subsequent pending commits (e.g. before first buffer).
        state.sync_window_size_hints(win_id);

        // Stage 2: First non-null buffer commit -> re-extract WindowMeta (catching GTK fixed-size
        // dialogs that set min_size == max_size between Stage-1 and Stage-2), promote to floating
        // if appropriate, and sync floating committed size before promoting to Active so the first
        // visible frame and `activated=true` configure already match the client's committed
        // geometry.
        if buffer_commit == BufferCommit::NewBuffer {
            state.pending_toplevels.remove(&surface_id);
            let meta = extract_window_meta(state, &toplevel);
            let is_dialog = matches!(meta.window_type, WindowType::Dialog | WindowType::Utility);
            state.apply_core_event(CoreEvent::WindowMetaUpdated {
                window_id: win_id,
                meta: meta.clone(),
            });
            let should_promote_floating =
                is_dialog
                    && state.core.windows.get(win_id).is_some_and(|win| {
                        !win.floating && win.explicit_floating_rule != Some(false)
                    })
                    && state.core.resolved_static_rule_floating(&meta) != Some(false);
            if should_promote_floating
                && let Err(err) = state.apply_core_action(CoreAction::ToggleFloating {
                    target: Some(NodeSelector::Window(win_id)),
                })
            {
                warn!("failed to promote fixed-size dialog to floating: {err}");
            }
            state.sync_floating_committed_size(win_id);
            state.apply_core_event(CoreEvent::WindowActivated { window_id: win_id });
            toplevel_drag::on_toplevel_mapped(state, win_id, &surface_id);
            if let Some(pending_act) = state.pending_surface_activations.remove(&surface_id)
                && !state.is_session_locked()
            {
                if pending_act.focus_on_map {
                    desktop_protocols::activate_mapped_window_focus(state, win_id);
                } else if pending_act.mark_urgent {
                    state.apply_core_event(CoreEvent::WindowUrgencyChanged {
                        window_id: win_id,
                        urgent: true,
                    });
                }
            }
        }
        return;
    }

    // Null-buffer unmap (`BufferAssignment::Removed`) for an already-mapped `xdg_toplevel`:
    // detach from `leaf-core` without destroying the `ToplevelSurface` and return it to
    // `pending_toplevels` so a subsequent re-map re-enters the two-stage lifecycle cleanly.
    if buffer_commit == BufferCommit::Removed
        && let Some(&win_id) = state.surface_to_window.get(&surface_id)
        && matches!(
            state.mapped_windows.get(&win_id),
            Some(ManagedWindow::Wayland(_))
        )
    {
        toplevel_drag::on_toplevel_unmapped(state, &surface_id);
        state.dismiss_popup_grabs_for_root(surface);
        if let Some(ManagedWindow::Wayland(toplevel)) = state.cleanup_unmapped_window(win_id) {
            state.pending_toplevels.insert(
                surface_id,
                PendingToplevel {
                    surface: toplevel,
                    core_window_id: None,
                    initial_fullscreen: false,
                    initial_fullscreen_output: None,
                },
            );
        }
        return;
    }

    // Forward updated `xdg_toplevel` min_size/max_size hints and committed floating content
    // geometry into `leaf-core` on commit, and update any reactive child popups.
    if let Some(&win_id) = state.surface_to_window.get(&surface_id)
        && matches!(
            state.mapped_windows.get(&win_id),
            Some(ManagedWindow::Wayland(_))
        )
    {
        state.sync_window_size_hints(win_id);
        state.sync_floating_committed_size(win_id);
        update_reactive_popups(state, surface);
    }

    // Initial configure for `xdg_popup` on its first commit.
    if let Some(PopupKind::Xdg(popup)) = state.popups.find_popup(surface)
        && !popup.is_initial_configure_sent()
        && let Err(err) = popup.send_configure()
    {
        warn!("failed to send initial xdg_popup configure: {err}");
    }
}

/// Deduplicate `Effect::ConfigureWindow` entries by `WindowId`, retaining only the latest
/// configure for each window while preserving all other effects (and sibling configures) in order.
fn dedup_configure_window_effects(effects: &mut Vec<Effect>) {
    let mut seen = HashSet::new();
    let mut keep = vec![true; effects.len()];
    for (idx, effect) in effects.iter().enumerate().rev() {
        if let Effect::ConfigureWindow { id, .. } = effect
            && !seen.insert(*id)
        {
            keep[idx] = false;
        }
    }
    let mut idx = 0;
    effects.retain(|_| {
        let k = keep[idx];
        idx += 1;
        k
    });
}

/// Extract normalized `WindowMeta` from an `xdg_toplevel`, synthesizing `WindowType::Dialog`
/// when `parent.is_some()`, `dialog_hint` is `Modal`/`Dialog`, or when `min_size == max_size`
/// with both dimensions `> 0`.
fn extract_window_meta(state: &LeafState, toplevel: &ToplevelSurface) -> WindowMeta {
    let wl_surface = toplevel.wl_surface();
    let parent = toplevel.parent();
    let transient_for = parent
        .as_ref()
        .and_then(|p| state.surface_to_window.get(&p.id()).copied());

    let (app_id, title, tag, dialog_hint, min_size, max_size) =
        compositor::with_states(wl_surface, |states| {
            let (app_id, title, dialog_hint) = states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .and_then(|d| d.lock().ok())
                .map_or((None, None, ToplevelDialogHint::Unknown), |guard| {
                    (guard.app_id.clone(), guard.title.clone(), guard.dialog_hint)
                });
            let tag = states
                .data_map
                .get::<XdgToplevelTagSurfaceData>()
                .and_then(XdgToplevelTagSurfaceData::tag)
                .filter(|t| !t.is_empty())
                .map(|t| t.to_string());
            let mut cached = states.cached_state.get::<SurfaceCachedState>();
            let current = cached.current();
            (
                app_id,
                title,
                tag,
                dialog_hint,
                current.min_size,
                current.max_size,
            )
        });

    let fixed_size = min_size.w > 0 && min_size.h > 0 && min_size == max_size;
    let is_dialog_hint = matches!(
        dialog_hint,
        ToplevelDialogHint::Modal | ToplevelDialogHint::Dialog
    );
    let window_type = if parent.is_some() || fixed_size || is_dialog_hint {
        WindowType::Dialog
    } else {
        WindowType::Normal
    };

    WindowMeta {
        app_id,
        instance: None,
        title,
        role: None,
        tag,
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

/// Re-unconstrain and reconfigure any reactive `xdg_popup`s anchored to `parent_surface`
/// when the parent toplevel moves, resizes, or commits updated geometry.
pub(crate) fn update_reactive_popups(state: &LeafState, parent_surface: &WlSurface) {
    if !state.has_active_popups() {
        return;
    }
    for (popup, _) in PopupManager::popups_for_surface(parent_surface) {
        if let PopupKind::Xdg(popup) = popup {
            let reactive_positioner = popup.with_pending_state(|pending| {
                pending.positioner.reactive.then_some(pending.positioner)
            });
            if let Some(positioner) = reactive_positioner {
                constrain_popup_geometry(state, &popup, positioner);
                if popup.is_initial_configure_sent()
                    && let Err(err) = popup.send_pending_configure()
                {
                    warn!("failed to reconfigure reactive xdg_popup: {err}");
                }
            }
        }
    }
}

/// Accumulate the toplevel-relative logical offset of `popup`'s immediate parent by walking
/// any enclosing `xdg_popup` chain up to the root toplevel or layer surface.
fn parent_popup_offset(state: &LeafState, popup: &PopupSurface) -> Point<i32, Logical> {
    let mut offset: Point<i32, Logical> = Point::from((0, 0));
    let mut current_parent = popup.get_parent_surface();
    for _ in 0..32 {
        let Some(parent_surface) = current_parent else {
            break;
        };
        let Some(PopupKind::Xdg(parent_popup)) = state.popups.find_popup(&parent_surface) else {
            break;
        };
        let parent_loc = parent_popup.with_pending_state(|s| s.geometry.loc);
        offset.x = offset.x.saturating_add(parent_loc.x);
        offset.y = offset.y.saturating_add(parent_loc.y);
        current_parent = parent_popup.get_parent_surface();
    }
    offset
}

/// Constrain an `xdg_popup` positioner against the hosting monitor's **full `geometry`**
/// (never the parent window's narrower tiled slot), in immediate-parent coordinates.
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
        let parent_offset = parent_popup_offset(state, popup);
        let target: Rectangle<i32, Logical> = Rectangle::new(
            (
                mon_geom
                    .x
                    .saturating_sub(win_rect.x)
                    .saturating_sub(parent_offset.x),
                mon_geom
                    .y
                    .saturating_sub(win_rect.y)
                    .saturating_sub(parent_offset.y),
            )
                .into(),
            (mon_geom.width, mon_geom.height).into(),
        );
        return positioner.get_unconstrained_geometry(target);
    }

    positioner.get_geometry()
}
