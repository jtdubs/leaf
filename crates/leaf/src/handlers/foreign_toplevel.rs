//! Foreign toplevel protocols for taskbars, panels, and window switchers:
//! - `ext_foreign_toplevel_list_v1` (via Smithay's [`ForeignToplevelListState`])
//! - `zwlr_foreign_toplevel_management_v1` (custom handler via `wayland-protocols-wlr`)
//!
//! Exposes only active mapped windows (never pending/unmapped toplevels), keeps `title`,
//! `app_id`, `output_enter`/`output_leave`, and `state` (`Activated`, `Fullscreen`,
//! `Maximized` mapped to monocle) synchronized, and gates all mutating client requests on
//! `!state.is_session_locked()`.

use std::collections::HashMap;
use std::mem::size_of;

use leaf_core::{CoreAction, CoreEvent, LayoutMode, MonitorId, NodeSelector, Window, WindowId};
use smithay::input::Seat;
use smithay::output::Output;
use smithay::reexports::wayland_protocols_wlr::foreign_toplevel::v1::server::zwlr_foreign_toplevel_handle_v1::{
    self, State as WlrToplevelState, ZwlrForeignToplevelHandleV1,
};
use smithay::reexports::wayland_protocols_wlr::foreign_toplevel::v1::server::zwlr_foreign_toplevel_manager_v1::{
    self, ZwlrForeignToplevelManagerV1,
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::wayland::foreign_toplevel_list::{
    ForeignToplevelHandle, ForeignToplevelListHandler, ForeignToplevelListState,
};
use tracing::debug;

use crate::state::{ClientState, LeafState};

const WLR_FOREIGN_TOPLEVEL_MANAGER_VERSION: u32 = 3;

impl ForeignToplevelListHandler for LeafState {
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.foreign_toplevel_list_state
    }
}

/// Snapshot of a single active managed window for diffing against advertised client state.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ToplevelSnapshot {
    title: String,
    app_id: String,
    activated: bool,
    fullscreen: bool,
    maximized: bool,
    minimized: bool,
    output: Option<MonitorId>,
}

/// Per-window handle state inside a connected `zwlr_foreign_toplevel_manager_v1` instance.
#[derive(Debug)]
struct WlrToplevelInstance {
    handle: ZwlrForeignToplevelHandleV1,
    last_snapshot: ToplevelSnapshot,
    entered_outputs: Vec<WlOutput>,
}

/// Per-client `zwlr_foreign_toplevel_manager_v1` instance.
#[derive(Debug)]
struct WlrManagerInstance {
    manager: ZwlrForeignToplevelManagerV1,
    /// `Some(entry)` while the handle is live; `None` once the client explicitly destroys the
    /// handle for a still-active window so subsequent syncs do not re-announce it.
    toplevels: HashMap<WindowId, Option<WlrToplevelInstance>>,
}

/// Registered `zwlr_foreign_toplevel_manager_v1` global, live client instances, and tracked
/// `ext_foreign_toplevel_list_v1` handles.
#[derive(Debug)]
pub struct WlrForeignToplevelManagerState {
    global: GlobalId,
    instances: Vec<WlrManagerInstance>,
    ext_handles: HashMap<WindowId, ForeignToplevelHandle>,
}

impl WlrForeignToplevelManagerState {
    /// Register the `zwlr_foreign_toplevel_manager_v1` global on `display`.
    #[must_use]
    pub fn new(display: &DisplayHandle) -> Self {
        let global = display.create_global::<LeafState, ZwlrForeignToplevelManagerV1, _>(
            WLR_FOREIGN_TOPLEVEL_MANAGER_VERSION,
            (),
        );
        Self {
            global,
            instances: Vec::new(),
            ext_handles: HashMap::new(),
        }
    }

    #[must_use]
    pub fn global(&self) -> GlobalId {
        self.global.clone()
    }

    /// Look up the [`WindowId`] associated with an `ext_foreign_toplevel_list_v1` handle.
    #[must_use]
    pub fn window_id_for_ext_handle(&self, handle: &ForeignToplevelHandle) -> Option<WindowId> {
        self.ext_handles
            .iter()
            .find_map(|(&win_id, h)| (h.identifier() == handle.identifier()).then_some(win_id))
    }
}

/// User data attached to each `zwlr_foreign_toplevel_handle_v1` resource.
#[derive(Debug, Clone, Copy)]
pub struct WlrForeignToplevelHandleData {
    window_id: WindowId,
}

fn encode_wlr_state(snap: &ToplevelSnapshot, version: u32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(4 * size_of::<u32>());
    if snap.maximized {
        bytes.extend_from_slice(&(WlrToplevelState::Maximized as u32).to_ne_bytes());
    }
    if snap.minimized {
        bytes.extend_from_slice(&(WlrToplevelState::Minimized as u32).to_ne_bytes());
    }
    if snap.activated {
        bytes.extend_from_slice(&(WlrToplevelState::Activated as u32).to_ne_bytes());
    }
    if snap.fullscreen && version >= 2 {
        bytes.extend_from_slice(&(WlrToplevelState::Fullscreen as u32).to_ne_bytes());
    }
    bytes
}

/// Collect snapshots for all currently active mapped windows (never pending/unmapped toplevels).
fn collect_toplevel_snapshots(state: &LeafState) -> HashMap<WindowId, ToplevelSnapshot> {
    let focused_window = if state.is_session_locked() {
        None
    } else {
        state.core.derived_focused_window()
    };

    let mut snapshots = HashMap::new();
    for (win_id, win) in &state.core.windows {
        if !win.is_active() || !state.mapped_windows.contains_key(&win_id) {
            continue;
        }
        let ws = win
            .workspace
            .and_then(|ws_id| state.core.workspaces.get(ws_id));
        let fullscreen = ws.is_some_and(|w| w.fullscreen == Some(win_id));
        let maximized =
            !fullscreen && !win.floating && ws.is_some_and(|w| w.layout == LayoutMode::Monocle);
        let output = state.core.monitor_for_window(win_id);
        let minimized = win.workspace.is_none() && output.is_none();
        snapshots.insert(
            win_id,
            ToplevelSnapshot {
                title: win.meta.title.clone().unwrap_or_default(),
                app_id: win.meta.app_id.clone().unwrap_or_default(),
                activated: focused_window == Some(win_id),
                fullscreen,
                maximized,
                minimized,
                output,
            },
        );
    }
    snapshots
}

/// Create and initialize a new `zwlr_foreign_toplevel_handle_v1` for `client`.
fn create_wlr_handle(
    dh: &DisplayHandle,
    client: &Client,
    manager: &ZwlrForeignToplevelManagerV1,
    outputs: &HashMap<MonitorId, Output>,
    win_id: WindowId,
    snap: &ToplevelSnapshot,
) -> Option<WlrToplevelInstance> {
    let handle = client
        .create_resource::<ZwlrForeignToplevelHandleV1, _, LeafState>(
            dh,
            manager.version(),
            WlrForeignToplevelHandleData { window_id: win_id },
        )
        .ok()?;

    manager.toplevel(&handle);
    handle.title(snap.title.clone());
    handle.app_id(snap.app_id.clone());

    let mut entered_outputs = Vec::new();
    if let Some(mid) = snap.output
        && let Some(output) = outputs.get(&mid)
    {
        for wl_out in output.client_outputs(client) {
            handle.output_enter(&wl_out);
            entered_outputs.push(wl_out);
        }
    }

    handle.state(encode_wlr_state(snap, handle.version()));
    handle.done();

    Some(WlrToplevelInstance {
        handle,
        last_snapshot: snap.clone(),
        entered_outputs,
    })
}

/// Synchronize both `ext_foreign_toplevel_list_v1` and `zwlr_foreign_toplevel_management_v1`
/// against the current active managed windows in [`LeafState`].
pub fn sync_foreign_toplevels(state: &mut LeafState) {
    let snapshots = collect_toplevel_snapshots(state);

    // 1. Synchronize `ext_foreign_toplevel_list_v1` handles (always kept up to date so
    //    late-binding clients immediately receive the full active window set).
    let removed_ext: Vec<WindowId> = state
        .wlr_foreign_toplevel_state
        .ext_handles
        .keys()
        .copied()
        .filter(|wid| !snapshots.contains_key(wid))
        .collect();
    for wid in removed_ext {
        if let Some(handle) = state.wlr_foreign_toplevel_state.ext_handles.remove(&wid) {
            state.foreign_toplevel_list_state.remove_toplevel(&handle);
        }
    }

    for (&win_id, snap) in &snapshots {
        if let Some(handle) = state.wlr_foreign_toplevel_state.ext_handles.get(&win_id) {
            let mut changed = false;
            if handle.title() != snap.title {
                handle.send_title(&snap.title);
                changed = true;
            }
            if handle.app_id() != snap.app_id {
                handle.send_app_id(&snap.app_id);
                changed = true;
            }
            if changed {
                handle.send_done();
            }
        } else {
            let handle = state
                .foreign_toplevel_list_state
                .new_toplevel::<LeafState>(snap.title.clone(), snap.app_id.clone());
            state
                .wlr_foreign_toplevel_state
                .ext_handles
                .insert(win_id, handle);
        }
    }

    // 2. Synchronize connected `zwlr_foreign_toplevel_manager_v1` clients.
    if state.wlr_foreign_toplevel_state.instances.is_empty() {
        return;
    }

    let dh = state.display_handle.clone();
    state
        .wlr_foreign_toplevel_state
        .instances
        .retain(|inst| inst.manager.is_alive());

    let mut instances = std::mem::take(&mut state.wlr_foreign_toplevel_state.instances);
    for inst in &mut instances {
        let Some(client) = inst.manager.client() else {
            continue;
        };

        // Close handles for windows that are no longer active/mapped, and prune dismissed entries.
        let removed_wids: Vec<WindowId> = inst
            .toplevels
            .keys()
            .copied()
            .filter(|wid| !snapshots.contains_key(wid))
            .collect();
        for wid in removed_wids {
            if let Some(Some(entry)) = inst.toplevels.remove(&wid)
                && entry.handle.is_alive()
            {
                entry.handle.closed();
            }
        }

        // Mark any client-destroyed handles as dismissed (`None`) without removing the `WindowId`
        // key so the still-active window is not re-announced.
        for entry_opt in inst.toplevels.values_mut() {
            if entry_opt
                .as_ref()
                .is_some_and(|entry| !entry.handle.is_alive())
            {
                *entry_opt = None;
            }
        }

        // Update existing live handles and announce newly active windows.
        for (&win_id, snap) in &snapshots {
            match inst.toplevels.get_mut(&win_id) {
                Some(Some(entry)) => {
                    let mut changed = false;

                    if entry.last_snapshot.title != snap.title {
                        entry.handle.title(snap.title.clone());
                        changed = true;
                    }
                    if entry.last_snapshot.app_id != snap.app_id {
                        entry.handle.app_id(snap.app_id.clone());
                        changed = true;
                    }

                    // Reconcile output membership for this client.
                    let desired_outputs: Vec<WlOutput> = snap
                        .output
                        .and_then(|mid| state.outputs.get(&mid))
                        .map(|out| out.client_outputs(&client).collect())
                        .unwrap_or_default();

                    entry.entered_outputs.retain(Resource::is_alive);
                    entry.entered_outputs.retain(|existing| {
                        let keep = desired_outputs.iter().any(|d| d == existing);
                        if !keep {
                            entry.handle.output_leave(existing);
                            changed = true;
                        }
                        keep
                    });
                    for desired in desired_outputs {
                        if !entry.entered_outputs.iter().any(|e| e == &desired) {
                            entry.handle.output_enter(&desired);
                            entry.entered_outputs.push(desired);
                            changed = true;
                        }
                    }

                    let state_changed = entry.last_snapshot.activated != snap.activated
                        || entry.last_snapshot.fullscreen != snap.fullscreen
                        || entry.last_snapshot.maximized != snap.maximized
                        || entry.last_snapshot.minimized != snap.minimized;
                    if state_changed {
                        entry
                            .handle
                            .state(encode_wlr_state(snap, entry.handle.version()));
                        changed = true;
                    }

                    if changed {
                        entry.last_snapshot = snap.clone();
                        entry.handle.done();
                    }
                }
                Some(None) => {
                    // Client explicitly destroyed its handle while the window remained active.
                }
                None => {
                    if let Some(new_entry) =
                        create_wlr_handle(&dh, &client, &inst.manager, &state.outputs, win_id, snap)
                    {
                        inst.toplevels.insert(win_id, Some(new_entry));
                    }
                }
            }
        }
    }

    state.wlr_foreign_toplevel_state.instances = instances;
}

impl GlobalDispatch<ZwlrForeignToplevelManagerV1, ()> for LeafState {
    fn can_view(client: Client, _global_data: &()) -> bool {
        !ClientState::is_client_sandboxed(&client)
    }

    fn bind(
        state: &mut Self,
        dh: &DisplayHandle,
        client: &Client,
        resource: New<ZwlrForeignToplevelManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        let snapshots = collect_toplevel_snapshots(state);

        let mut toplevels = HashMap::with_capacity(snapshots.len());
        for (win_id, snap) in &snapshots {
            if let Some(entry) =
                create_wlr_handle(dh, client, &manager, &state.outputs, *win_id, snap)
            {
                toplevels.insert(*win_id, Some(entry));
            }
        }

        state
            .wlr_foreign_toplevel_state
            .instances
            .push(WlrManagerInstance { manager, toplevels });
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for LeafState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrForeignToplevelManagerV1,
        request: zwlr_foreign_toplevel_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Request::Stop = request {
            state
                .wlr_foreign_toplevel_state
                .instances
                .retain(|inst| inst.manager != *resource);
            resource.finished();
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwlrForeignToplevelManagerV1,
        _data: &(),
    ) {
        state
            .wlr_foreign_toplevel_state
            .instances
            .retain(|inst| inst.manager != *resource);
    }
}

impl Dispatch<ZwlrForeignToplevelHandleV1, WlrForeignToplevelHandleData> for LeafState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrForeignToplevelHandleV1,
        request: zwlr_foreign_toplevel_handle_v1::Request,
        data: &WlrForeignToplevelHandleData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let win_id = data.window_id;
        match request {
            zwlr_foreign_toplevel_handle_v1::Request::Destroy => {
                remove_wlr_handle(state, resource);
            }
            zwlr_foreign_toplevel_handle_v1::Request::SetRectangle { width, height, .. } => {
                if width < 0 || height < 0 {
                    resource.post_error(
                        zwlr_foreign_toplevel_handle_v1::Error::InvalidRectangle,
                        "rectangle width and height must be non-negative",
                    );
                }
            }
            zwlr_foreign_toplevel_handle_v1::Request::SetMaximized
            | zwlr_foreign_toplevel_handle_v1::Request::UnsetMaximized
            | zwlr_foreign_toplevel_handle_v1::Request::SetMinimized
            | zwlr_foreign_toplevel_handle_v1::Request::UnsetMinimized => {}
            zwlr_foreign_toplevel_handle_v1::Request::Activate { seat } => {
                if state.is_session_locked() {
                    debug!("ignoring zwlr_foreign_toplevel activate while session is locked");
                    return;
                }
                if Seat::<Self>::from_resource(&seat).as_ref() != Some(&state.seat) {
                    debug!("ignoring zwlr_foreign_toplevel activate with mismatched seat");
                    return;
                }
                let Some(win) = state.core.windows.get(win_id).filter(|w| w.is_active()) else {
                    return;
                };
                if !state.mapped_windows.contains_key(&win_id) {
                    return;
                }
                let ws_opt = win.workspace;

                state.dismiss_popup_grabs_without_reevaluate();
                state.focus_arbiter.on_demand_layer_surface = None;
                if let Some(ws_id) = ws_opt {
                    if state.core.monitor_for_workspace(ws_id).is_none()
                        && let Some(ws_name) =
                            state.core.workspaces.get(ws_id).map(|w| w.name.clone())
                    {
                        let _ =
                            state.apply_core_action(CoreAction::FocusWorkspace { name: ws_name });
                    }
                    state.apply_core_event(CoreEvent::PointerFocusWindow { window_id: win_id });
                } else if state.core.is_in_ring(win_id) {
                    let effects = state.core.activate_ring_window(win_id);
                    state.execute_effects(effects);
                } else if state.core.is_hud_window(win_id) {
                    let effects = state.core.activate_hud_window(win_id);
                    state.execute_effects(effects);
                } else {
                    return;
                }
                state.reevaluate_focus();
            }
            zwlr_foreign_toplevel_handle_v1::Request::Close => {
                if state.is_session_locked() {
                    debug!("ignoring zwlr_foreign_toplevel close while session is locked");
                    return;
                }
                let is_active = state
                    .core
                    .windows
                    .get(win_id)
                    .is_some_and(Window::is_active);
                if is_active && let Some(window) = state.mapped_windows.get(&win_id) {
                    window.send_close();
                }
            }
            zwlr_foreign_toplevel_handle_v1::Request::SetFullscreen { output } => {
                if state.is_session_locked() {
                    debug!("ignoring zwlr_foreign_toplevel set_fullscreen while session is locked");
                    return;
                }
                let Some(win_ws) = state
                    .core
                    .windows
                    .get(win_id)
                    .filter(|w| w.is_active())
                    .and_then(|w| w.workspace)
                else {
                    return;
                };
                if !state.mapped_windows.contains_key(&win_id) {
                    return;
                }

                if let Some(wl_out) = output
                    && let Some(target_out) = Output::from_resource(&wl_out)
                    && let Some((&target_mid, _)) =
                        state.outputs.iter().find(|(_, o)| **o == target_out)
                    && state.core.monitor_for_workspace(win_ws) != Some(target_mid)
                    && let Some(target_ws_name) = state
                        .core
                        .monitors
                        .get(target_mid)
                        .and_then(|m| state.core.workspaces.get(m.active_workspace))
                        .map(|w| w.name.clone())
                {
                    let _ = state.apply_core_action(CoreAction::MoveToWorkspace {
                        name: target_ws_name,
                        target: Some(NodeSelector::Window(win_id)),
                    });
                }

                let already_fs = state
                    .core
                    .windows
                    .get(win_id)
                    .and_then(|w| w.workspace)
                    .and_then(|ws| state.core.workspaces.get(ws))
                    .is_some_and(|ws| ws.fullscreen == Some(win_id));
                if !already_fs {
                    let _ = state.apply_core_action(CoreAction::ToggleFullscreen {
                        target: Some(NodeSelector::Window(win_id)),
                    });
                }
            }
            zwlr_foreign_toplevel_handle_v1::Request::UnsetFullscreen => {
                if state.is_session_locked() {
                    debug!(
                        "ignoring zwlr_foreign_toplevel unset_fullscreen while session is locked"
                    );
                    return;
                }
                let is_fs = state
                    .core
                    .windows
                    .get(win_id)
                    .filter(|w| w.is_active())
                    .and_then(|w| w.workspace)
                    .and_then(|ws| state.core.workspaces.get(ws))
                    .is_some_and(|ws| ws.fullscreen == Some(win_id));
                if is_fs {
                    let _ = state.apply_core_action(CoreAction::ToggleFullscreen {
                        target: Some(NodeSelector::Window(win_id)),
                    });
                }
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwlrForeignToplevelHandleV1,
        _data: &WlrForeignToplevelHandleData,
    ) {
        remove_wlr_handle(state, resource);
    }
}

fn remove_wlr_handle(state: &mut LeafState, resource: &ZwlrForeignToplevelHandleV1) {
    for inst in &mut state.wlr_foreign_toplevel_state.instances {
        for entry_opt in inst.toplevels.values_mut() {
            if entry_opt
                .as_ref()
                .is_some_and(|entry| entry.handle == *resource)
            {
                *entry_opt = None;
            }
        }
    }
}
