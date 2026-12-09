//! `xdg_toplevel_drag_v1` Wayland protocol handler and pointer-tracked window drag lifecycle.

use std::collections::HashMap;

use leaf_core::{CoreAction, NodeSelector, Rect, WindowId};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::XdgToplevel;
use smithay::reexports::wayland_protocols::xdg::toplevel_drag::v1::server::xdg_toplevel_drag_manager_v1::{
    self, XdgToplevelDragManagerV1,
};
use smithay::reexports::wayland_protocols::xdg::toplevel_drag::v1::server::xdg_toplevel_drag_v1::{
    self, XdgToplevelDragV1,
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId, ObjectId};
use smithay::reexports::wayland_server::protocol::wl_data_source::WlDataSource;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
};
use smithay::utils::{IsAlive, Logical, Point};
use tracing::{debug, warn};

use crate::input::pointer;
use crate::state::LeafState;

const XDG_TOPLEVEL_DRAG_MANAGER_VERSION: u32 = 1;

/// Toplevel currently attached to an `xdg_toplevel_drag_v1`.
#[derive(Debug, Clone)]
struct AttachedToplevel {
    toplevel: Weak<XdgToplevel>,
    wl_surface_id: ObjectId,
    offset: Point<i32, Logical>,
}

/// Bookkeeping for a single `xdg_toplevel_drag_v1` associated with a `wl_data_source`.
#[derive(Debug, Clone)]
struct ToplevelDragEntry {
    drag: Weak<XdgToplevelDragV1>,
    data_source: Weak<WlDataSource>,
    attached: Option<AttachedToplevel>,
    drag_started: bool,
    drag_ended: bool,
}

/// User data stored on each `xdg_toplevel_drag_v1` resource.
#[derive(Debug, Clone)]
pub struct ToplevelDragData {
    data_source_id: ObjectId,
}

/// Registered `xdg_toplevel_drag_manager_v1` global and active drag tracking state.
#[derive(Debug)]
pub struct ToplevelDragManagerState {
    global: GlobalId,
    drags_by_source: HashMap<ObjectId, ToplevelDragEntry>,
    used_sources: HashMap<ObjectId, Weak<WlDataSource>>,
    active_source: Option<ObjectId>,
}

impl ToplevelDragManagerState {
    /// Register the `xdg_toplevel_drag_manager_v1` global on `display`.
    ///
    /// Available to all clients (including `wp_security_context_v1` sandboxed apps).
    #[must_use]
    pub fn new(display: &DisplayHandle) -> Self {
        let global = display.create_global::<LeafState, XdgToplevelDragManagerV1, _>(
            XDG_TOPLEVEL_DRAG_MANAGER_VERSION,
            (),
        );
        Self {
            global,
            drags_by_source: HashMap::new(),
            used_sources: HashMap::new(),
            active_source: None,
        }
    }

    #[must_use]
    pub fn global(&self) -> GlobalId {
        self.global.clone()
    }

    /// Prune entries whose underlying Wayland resources are dead.
    fn prune_dead(&mut self) {
        self.used_sources
            .retain(|_, weak| weak.upgrade().is_ok_and(|s| s.is_alive() && s.alive()));
        self.drags_by_source.retain(|_, entry| {
            let drag_alive = entry.drag.upgrade().is_ok_and(|r| r.is_alive());
            let source_alive = entry
                .data_source
                .upgrade()
                .is_ok_and(|s| s.is_alive() && s.alive());
            drag_alive || source_alive
        });
        if let Some(ref active_id) = self.active_source {
            let still_active = self.drags_by_source.get(active_id).is_some_and(|e| {
                e.drag_started
                    && !e.drag_ended
                    && e.data_source
                        .upgrade()
                        .is_ok_and(|s| s.is_alive() && s.alive())
            });
            if !still_active {
                self.active_source = None;
            }
        }
    }

    /// Return the `WindowId` of the toplevel currently being dragged (if any), used by
    /// pointer hit-testing to exclude the dragged window from drag-target selection.
    #[must_use]
    pub fn active_dragged_toplevel_window(&self, state: &LeafState) -> Option<WindowId> {
        if !state.dnd_grab_active {
            return None;
        }
        let active_id = self.active_source.as_ref()?;
        let entry = self.drags_by_source.get(active_id)?;
        if !entry.drag_started || entry.drag_ended {
            return None;
        }
        if !entry
            .data_source
            .upgrade()
            .is_ok_and(|s| s.is_alive() && s.alive())
        {
            return None;
        }
        let attached = entry.attached.as_ref()?;
        if !attached.toplevel.upgrade().is_ok_and(|t| t.is_alive()) {
            return None;
        }
        state
            .surface_to_window
            .get(&attached.wl_surface_id)
            .copied()
    }
}

/// Compute the workspace-local `floating_rect` placing a dragged toplevel's content origin
/// (`xdg_surface.window_geometry` top-left) at `pointer - offset` in global logical coordinates.
#[must_use]
pub fn compute_dragged_floating_rect(
    pointer: Point<f64, Logical>,
    offset: Point<i32, Logical>,
    workarea: Rect,
    float_border: i32,
    current_size: (i32, i32),
) -> Rect {
    let desired_content_x = (pointer.x.round() as i32).saturating_sub(offset.x);
    let desired_content_y = (pointer.y.round() as i32).saturating_sub(offset.y);
    let desired_frame_x = desired_content_x.saturating_sub(float_border);
    let desired_frame_y = desired_content_y.saturating_sub(float_border);
    let local_x = desired_frame_x.saturating_sub(workarea.x);
    let local_y = desired_frame_y.saturating_sub(workarea.y);
    Rect::new(
        local_x,
        local_y,
        current_size.0.max(1),
        current_size.1.max(1),
    )
}

/// Record that `source` has been used in a `wl_data_device.start_drag` or selection operation
/// so subsequent `get_xdg_toplevel_drag` calls on it are rejected with `invalid_source`.
pub fn record_used_source(state: &mut LeafState, source: &WlDataSource) {
    state.toplevel_drag_state.prune_dead();
    state
        .toplevel_drag_state
        .used_sources
        .insert(source.id(), source.downgrade());
}

/// Notify `xdg_toplevel_drag_v1` that a pointer DnD grab started for `source`.
pub fn on_dnd_started(state: &mut LeafState, source: &WlDataSource) {
    record_used_source(state, source);
    let source_id = source.id();
    let has_entry = if let Some(entry) = state
        .toplevel_drag_state
        .drags_by_source
        .get_mut(&source_id)
    {
        entry.drag_started = true;
        entry.drag_ended = false;
        true
    } else {
        false
    };
    if has_entry {
        state.toplevel_drag_state.active_source = Some(source_id);
        let loc = state.pointer.location;
        sync_dragged_toplevel(state, loc);
    }
}

/// Notify `xdg_toplevel_drag_v1` that a newly mapped `xdg_toplevel` became active (Stage-2
/// buffer commit), immediately floating and positioning it under the pointer if attached to
/// the active drag.
pub fn on_toplevel_mapped(state: &mut LeafState, _window_id: WindowId, surface_id: &ObjectId) {
    let matches_active = state
        .toplevel_drag_state
        .active_source
        .as_ref()
        .and_then(|src_id| state.toplevel_drag_state.drags_by_source.get(src_id))
        .is_some_and(|entry| {
            entry.drag_started
                && !entry.drag_ended
                && entry
                    .attached
                    .as_ref()
                    .is_some_and(|att| att.wl_surface_id == *surface_id)
        });
    if matches_active {
        let loc = state.pointer.location;
        sync_dragged_toplevel(state, loc);
    }
}

/// Automatically detach an `xdg_toplevel` from any `xdg_toplevel_drag_v1` when it is unmapped
/// or destroyed (per spec, without raising a protocol error).
pub fn on_toplevel_unmapped(state: &mut LeafState, surface_id: &ObjectId) {
    for entry in state.toplevel_drag_state.drags_by_source.values_mut() {
        if entry
            .attached
            .as_ref()
            .is_some_and(|att| att.wl_surface_id == *surface_id)
        {
            entry.attached = None;
        }
    }
}

/// Update the actively dragged toplevel's workspace and floating position as the pointer moves.
pub fn on_pointer_motion(state: &mut LeafState, location: Point<f64, Logical>) {
    if state.toplevel_drag_state.active_source.is_some() {
        sync_dragged_toplevel(state, location);
    }
}

/// Cleanly conclude an active toplevel drag when the underlying DnD grab drops or cancels.
pub fn on_drag_ended(state: &mut LeafState) {
    let Some(active_id) = state.toplevel_drag_state.active_source.take() else {
        return;
    };
    let detached_surface_id = if let Some(entry) = state
        .toplevel_drag_state
        .drags_by_source
        .get_mut(&active_id)
    {
        entry.drag_started = false;
        entry.drag_ended = true;
        entry.attached.as_ref().map(|a| a.wl_surface_id.clone())
    } else {
        None
    };

    // If the dragged toplevel is still mapped, ensure its host monitor redraws cleanly.
    if let Some(surface_id) = detached_surface_id
        && let Some(&win_id) = state.surface_to_window.get(&surface_id)
        && let Some(mid) = state.core.monitor_for_window(win_id)
    {
        state.redraw_requested.insert(mid);
    }
}

/// Immediately cancel any active toplevel drag (e.g. on session lock).
pub fn cancel_active_drag(state: &mut LeafState) {
    on_drag_ended(state);
}

/// Float (if tiled), synchronize workspace with the hovered monitor, and position the actively
/// dragged toplevel at `pointer - offset`.
fn sync_dragged_toplevel(state: &mut LeafState, location: Point<f64, Logical>) {
    if state.is_session_locked() || !state.dnd_grab_active {
        return;
    }

    let Some((win_id, offset)) = state
        .toplevel_drag_state
        .active_source
        .as_ref()
        .and_then(|src_id| state.toplevel_drag_state.drags_by_source.get(src_id))
        .filter(|entry| entry.drag_started && !entry.drag_ended)
        .and_then(|entry| entry.attached.as_ref())
        .and_then(|att| {
            let win_id = *state.surface_to_window.get(&att.wl_surface_id)?;
            Some((win_id, att.offset))
        })
    else {
        return;
    };

    let Some(win) = state.core.windows.get(win_id) else {
        return;
    };
    if !win.is_active() {
        return;
    }

    // Float the window if it is currently tiled so it moves freely with the pointer.
    if !win.floating
        && let Err(err) = state.apply_core_action(CoreAction::ToggleFloating {
            target: Some(NodeSelector::Window(win_id)),
        })
    {
        warn!(?win_id, "xdg_toplevel_drag_v1 ToggleFloating failed: {err}");
        return;
    }

    // Keep the dragged window's workspace (or HUD anchor output) synchronized with the hovered monitor.
    let Some(monitor_id) = pointer::monitor_at(state, location) else {
        return;
    };
    let Some((target_ws, monitor_name, workarea)) = state
        .core
        .monitors
        .get(monitor_id)
        .map(|m| (m.active_workspace, m.output_name.clone(), m.workarea))
    else {
        return;
    };

    let Some(current_size) = state
        .core
        .windows
        .get(win_id)
        .map(|w| (w.floating_rect.width, w.floating_rect.height))
    else {
        return;
    };
    let float_border = state.core.effective_floating_border_width(win_id);
    let target_rect =
        compute_dragged_floating_rect(location, offset, workarea, float_border, current_size);

    if state.core.is_hud_window(win_id) {
        let needs_output_change = state
            .core
            .windows
            .get(win_id)
            .is_some_and(|w| w.hud_output.as_deref() != Some(monitor_name.as_str()));
        if needs_output_change {
            if let Err(err) = state.apply_core_action(CoreAction::SetHudOutput {
                window_id: win_id,
                output_name: monitor_name,
                rect: target_rect,
            }) {
                warn!(?win_id, "xdg_toplevel_drag_v1 SetHudOutput failed: {err}");
            }
            return;
        }
    } else {
        let current_ws = state.core.windows.get(win_id).and_then(|w| w.workspace);
        if current_ws != Some(target_ws)
            && let Some(ws_name) = state.core.workspaces.get(target_ws).map(|w| w.name.clone())
            && let Err(err) = state.apply_core_action(CoreAction::MoveToWorkspace {
                name: ws_name,
                target: Some(NodeSelector::Window(win_id)),
            })
        {
            warn!(
                ?win_id,
                "xdg_toplevel_drag_v1 MoveToWorkspace failed: {err}"
            );
        }
    }

    let needs_update = state
        .core
        .windows
        .get(win_id)
        .is_some_and(|w| w.floating_rect != target_rect);
    if needs_update
        && let Err(err) = state.apply_core_action(CoreAction::SetFloatingRect {
            window_id: win_id,
            rect: target_rect,
        })
    {
        warn!(
            ?win_id,
            "xdg_toplevel_drag_v1 SetFloatingRect failed: {err}"
        );
    }
}

impl GlobalDispatch<XdgToplevelDragManagerV1, ()> for LeafState {
    fn bind(
        _state: &mut Self,
        _display: &DisplayHandle,
        _client: &Client,
        resource: New<XdgToplevelDragManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<XdgToplevelDragManagerV1, ()> for LeafState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &XdgToplevelDragManagerV1,
        request: xdg_toplevel_drag_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel_drag_manager_v1::Request::GetXdgToplevelDrag { id, data_source } => {
                state.toplevel_drag_state.prune_dead();

                let source_id = data_source.id();
                let invalid = !data_source.is_alive()
                    || !data_source.alive()
                    || state
                        .toplevel_drag_state
                        .drags_by_source
                        .contains_key(&source_id)
                    || state
                        .toplevel_drag_state
                        .used_sources
                        .contains_key(&source_id);

                if invalid {
                    resource.post_error(
                        xdg_toplevel_drag_manager_v1::Error::InvalidSource,
                        "wl_data_source is dead or already used for a drag or toplevel drag",
                    );
                    return;
                }

                let drag = data_init.init(
                    id,
                    ToplevelDragData {
                        data_source_id: source_id.clone(),
                    },
                );
                state.toplevel_drag_state.drags_by_source.insert(
                    source_id,
                    ToplevelDragEntry {
                        drag: drag.downgrade(),
                        data_source: data_source.downgrade(),
                        attached: None,
                        drag_started: false,
                        drag_ended: false,
                    },
                );
            }
            xdg_toplevel_drag_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<XdgToplevelDragV1, ToplevelDragData> for LeafState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &XdgToplevelDragV1,
        request: xdg_toplevel_drag_v1::Request,
        data: &ToplevelDragData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel_drag_v1::Request::Attach {
                toplevel,
                x_offset,
                y_offset,
            } => {
                let already_attached = state
                    .toplevel_drag_state
                    .drags_by_source
                    .get(&data.data_source_id)
                    .and_then(|entry| entry.attached.as_ref())
                    .is_some_and(|att| att.toplevel.upgrade().is_ok_and(|t| t.is_alive()));

                if already_attached {
                    resource.post_error(
                        xdg_toplevel_drag_v1::Error::ToplevelAttached,
                        "a valid toplevel is already attached to this xdg_toplevel_drag_v1",
                    );
                    return;
                }

                let Some(ts) = state.xdg_shell_state.get_toplevel(&toplevel) else {
                    debug!("ignoring xdg_toplevel_drag_v1.attach for unknown/dead xdg_toplevel");
                    return;
                };
                let wl_surface_id = ts.wl_surface().id();

                let should_sync = if let Some(entry) = state
                    .toplevel_drag_state
                    .drags_by_source
                    .get_mut(&data.data_source_id)
                {
                    entry.attached = Some(AttachedToplevel {
                        toplevel: toplevel.downgrade(),
                        wl_surface_id,
                        offset: Point::from((x_offset, y_offset)),
                    });
                    entry.drag_started && !entry.drag_ended
                } else {
                    false
                };

                if should_sync {
                    let loc = state.pointer.location;
                    sync_dragged_toplevel(state, loc);
                }
            }
            xdg_toplevel_drag_v1::Request::Destroy => {
                let ongoing = state
                    .toplevel_drag_state
                    .drags_by_source
                    .get(&data.data_source_id)
                    .is_some_and(|entry| entry.drag_started && !entry.drag_ended);

                if ongoing {
                    resource.post_error(
                        xdg_toplevel_drag_v1::Error::OngoingDrag,
                        "cannot destroy xdg_toplevel_drag_v1 while drag operation is ongoing",
                    );
                    return;
                }

                state
                    .toplevel_drag_state
                    .drags_by_source
                    .remove(&data.data_source_id);
                if state.toplevel_drag_state.active_source.as_ref() == Some(&data.data_source_id) {
                    state.toplevel_drag_state.active_source = None;
                }
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &XdgToplevelDragV1,
        data: &ToplevelDragData,
    ) {
        state
            .toplevel_drag_state
            .drags_by_source
            .remove(&data.data_source_id);
        if state.toplevel_drag_state.active_source.as_ref() == Some(&data.data_source_id) {
            state.toplevel_drag_state.active_source = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_dragged_floating_rect_accounts_for_offset_border_and_monitor_workarea() {
        // Secondary monitor workarea at x=1920, y=30 (30px top bar), float_border=2px.
        let workarea = Rect::new(1920, 30, 1920, 1050);
        let rect = compute_dragged_floating_rect(
            Point::from((2200.4, 300.6)),
            Point::from((50, 20)),
            workarea,
            2,
            (400, 300),
        );
        // desired_content = (2200 - 50, 301 - 20) = (2150, 281)
        // desired_frame   = (2148, 279)
        // workspace_local = (2148 - 1920, 279 - 30) = (228, 249)
        assert_eq!(rect, Rect::new(228, 249, 400, 300));
        // Reconstructing global content_rect: workarea.xy + rect.xy + border = (2150, 281).
        assert_eq!(workarea.x + rect.x + 2, 2150);
        assert_eq!(workarea.y + rect.y + 2, 281);
    }
}
