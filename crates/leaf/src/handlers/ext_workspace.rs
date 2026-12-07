//! `ext_workspace_manager_v1` (`ext-workspace-v1`) protocol handler for native bar
//! integrations such as Waybar's `ext/workspaces` module.
//!
//! Exposes `leaf`'s global workspace pool as a single `ext_workspace_group_handle_v1`
//! spanning all connected outputs, advertising occupied and viewed workspaces in natural
//! numeric-then-lexicographic order and handling click-to-activate (`activate` + `commit`).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use leaf_core::{CoreAction, MonitorId, WorkspaceId};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::ext::workspace::v1::server::ext_workspace_group_handle_v1::{
    self, ExtWorkspaceGroupHandleV1, GroupCapabilities,
};
use smithay::reexports::wayland_protocols::ext::workspace::v1::server::ext_workspace_handle_v1::{
    self, ExtWorkspaceHandleV1, State as WorkspaceState, WorkspaceCapabilities,
};
use smithay::reexports::wayland_protocols::ext::workspace::v1::server::ext_workspace_manager_v1::{
    self, ExtWorkspaceManagerV1,
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId, ObjectId};
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use tracing::debug;

use crate::state::{ClientState, LeafState};

const EXT_WORKSPACE_MANAGER_VERSION: u32 = 1;

/// Desired snapshot of a single advertised workspace for diffing against client state.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkspaceSnapshot {
    id: WorkspaceId,
    name: String,
    coordinate: u32,
    state: WorkspaceState,
}

/// Per-client `ext_workspace_manager_v1` instance tracking advertised group, outputs,
/// workspace handles, and pending atomic `commit` requests.
#[derive(Debug)]
struct ManagerInstance {
    manager: ExtWorkspaceManagerV1,
    group: ExtWorkspaceGroupHandleV1,
    /// `MonitorId -> Vec<WlOutput>` instances currently entered into `group` for this client.
    entered_outputs: HashMap<MonitorId, Vec<WlOutput>>,
    /// `Some((handle, last_snapshot))` while the handle is live; `None` once the client
    /// explicitly destroys the handle for a still-active workspace so subsequent syncs do not
    /// re-announce it.
    workspaces: HashMap<WorkspaceId, Option<(ExtWorkspaceHandleV1, WorkspaceSnapshot)>>,
    /// Workspace activation queued by `ext_workspace_handle_v1.activate` awaiting `commit`.
    pending_activate: Option<WorkspaceId>,
}

/// Registered `ext_workspace_manager_v1` global and live client instances.
#[derive(Debug)]
pub struct ExtWorkspaceManagerState {
    global: GlobalId,
    instances: Vec<ManagerInstance>,
}

impl ExtWorkspaceManagerState {
    /// Register the `ext_workspace_manager_v1` global on `display`.
    #[must_use]
    pub fn new(display: &DisplayHandle) -> Self {
        let global = display.create_global::<LeafState, ExtWorkspaceManagerV1, _>(
            EXT_WORKSPACE_MANAGER_VERSION,
            (),
        );
        Self {
            global,
            instances: Vec::new(),
        }
    }

    #[must_use]
    pub fn global(&self) -> GlobalId {
        self.global.clone()
    }

    /// Number of currently tracked `ext_workspace_manager_v1` client instances.
    #[must_use]
    pub fn instance_count(&self) -> usize {
        self.instances.len()
    }
}

/// User data attached to each `ext_workspace_handle_v1` resource.
#[derive(Debug, Clone, Copy)]
pub struct ExtWorkspaceHandleData {
    workspace_id: WorkspaceId,
    manager_id_index: usize,
}

/// Collect the ordered list of workspaces to advertise (all viewed or non-empty workspaces,
/// sorted numerically first then lexicographically).
fn collect_workspace_snapshots(state: &LeafState) -> Vec<WorkspaceSnapshot> {
    let mut entries: Vec<(WorkspaceId, String, bool, bool)> = state
        .core
        .workspaces
        .iter()
        .filter_map(|(ws_id, ws)| {
            let is_active = state.core.monitor_for_workspace(ws_id).is_some();
            let visible_or_occupied = is_active
                || ws.root.is_some()
                || !ws.floating.is_empty()
                || ws.fullscreen.is_some();
            visible_or_occupied.then(|| {
                let is_urgent = state.core.workspace_has_urgent(ws_id);
                (ws_id, ws.name.clone(), is_active, is_urgent)
            })
        })
        .collect();

    entries.sort_by(|a, b| compare_workspace_names(&a.1, &b.1));

    entries
        .into_iter()
        .enumerate()
        .map(|(idx, (id, name, is_active, is_urgent))| {
            let mut ws_state = WorkspaceState::empty();
            if is_active {
                ws_state |= WorkspaceState::Active;
            }
            if is_urgent {
                ws_state |= WorkspaceState::Urgent;
            }
            WorkspaceSnapshot {
                id,
                name,
                coordinate: idx as u32,
                state: ws_state,
            }
        })
        .collect()
}

/// Natural ordering matching `sway/workspaces`: numeric names first (`1`, `2`, ..., `10`),
/// followed by non-numeric names in lexicographic order.
fn compare_workspace_names(a: &str, b: &str) -> Ordering {
    match (a.parse::<u32>(), b.parse::<u32>()) {
        (Ok(na), Ok(nb)) => na.cmp(&nb).then_with(|| a.cmp(b)),
        (Ok(_), Err(_)) => Ordering::Less,
        (Err(_), Ok(_)) => Ordering::Greater,
        (Err(_), Err(_)) => a.cmp(b),
    }
}

/// Synchronize all connected `ext_workspace_manager_v1` clients with the current `LeafState`.
pub fn sync_ext_workspaces(state: &mut LeafState) {
    if state.ext_workspace_state.instances.is_empty() {
        return;
    }

    let dh = state.display_handle.clone();
    let snapshots = collect_workspace_snapshots(state);
    let active_ids: HashSet<WorkspaceId> = snapshots.iter().map(|s| s.id).collect();
    let current_outputs: Vec<(MonitorId, Output)> = state
        .outputs
        .iter()
        .map(|(&mid, out)| (mid, out.clone()))
        .collect();

    // Drop dead manager instances first.
    state
        .ext_workspace_state
        .instances
        .retain(|inst| inst.manager.is_alive() && inst.group.is_alive());

    let mut instances = std::mem::take(&mut state.ext_workspace_state.instances);
    for inst in &mut instances {
        let Some(client) = inst.manager.client() else {
            continue;
        };
        let mut changed = false;

        // 1. Reconcile group outputs for this client.
        let current_mids: HashSet<MonitorId> = current_outputs.iter().map(|(m, _)| *m).collect();
        let removed_mids: Vec<MonitorId> = inst
            .entered_outputs
            .keys()
            .copied()
            .filter(|mid| !current_mids.contains(mid))
            .collect();
        for mid in removed_mids {
            if let Some(wl_outputs) = inst.entered_outputs.remove(&mid) {
                for wl_out in wl_outputs {
                    if wl_out.is_alive() {
                        inst.group.output_leave(&wl_out);
                        changed = true;
                    }
                }
            }
        }
        for (mid, output) in &current_outputs {
            let client_wl_outputs: Vec<WlOutput> = output.client_outputs(&client).collect();
            let tracked = inst.entered_outputs.entry(*mid).or_default();
            tracked.retain(Resource::is_alive);
            for wl_out in client_wl_outputs {
                if !tracked.iter().any(|existing| existing == &wl_out) {
                    inst.group.output_enter(&wl_out);
                    tracked.push(wl_out);
                    changed = true;
                }
            }
        }

        // 2. Remove workspaces that are no longer active/occupied, and tombstone dead handles.
        let removed_ws: Vec<WorkspaceId> = inst
            .workspaces
            .keys()
            .copied()
            .filter(|id| !active_ids.contains(id))
            .collect();
        for ws_id in removed_ws {
            if let Some(Some((handle, _))) = inst.workspaces.remove(&ws_id)
                && handle.is_alive()
            {
                inst.group.workspace_leave(&handle);
                handle.removed();
                changed = true;
            }
        }
        for entry_opt in inst.workspaces.values_mut() {
            if entry_opt
                .as_ref()
                .is_some_and(|(handle, _)| !handle.is_alive())
            {
                *entry_opt = None;
            }
        }

        // 3. Create or update advertised workspaces.
        let manager_obj_id = inst.manager.id();
        let manager_tag = object_id_tag(&manager_obj_id);
        for snap in &snapshots {
            match inst.workspaces.get_mut(&snap.id) {
                Some(Some((handle, prev))) => {
                    if !handle.is_alive() {
                        continue;
                    }
                    if prev.name != snap.name {
                        handle.name(snap.name.clone());
                        changed = true;
                    }
                    if prev.coordinate != snap.coordinate {
                        handle.coordinates(snap.coordinate.to_ne_bytes().to_vec());
                        changed = true;
                    }
                    if prev.state != snap.state {
                        handle.state(snap.state);
                        changed = true;
                    }
                    *prev = snap.clone();
                }
                Some(None) => {
                    // Client explicitly destroyed its handle while the workspace remained active.
                }
                None => {
                    if let Ok(handle) = client
                        .create_resource::<ExtWorkspaceHandleV1, _, LeafState>(
                            &dh,
                            inst.manager.version(),
                            ExtWorkspaceHandleData {
                                workspace_id: snap.id,
                                manager_id_index: manager_tag,
                            },
                        )
                    {
                        inst.manager.workspace(&handle);
                        handle.id(format!("ws-{}", snap.id.to_ffi()));
                        handle.name(snap.name.clone());
                        handle.coordinates(snap.coordinate.to_ne_bytes().to_vec());
                        handle.capabilities(WorkspaceCapabilities::Activate);
                        handle.state(snap.state);
                        inst.group.workspace_enter(&handle);
                        inst.workspaces
                            .insert(snap.id, Some((handle, snap.clone())));
                        changed = true;
                    }
                }
            }
        }

        if changed {
            inst.manager.done();
        }
    }
    state.ext_workspace_state.instances = instances;
}

/// Stable numeric tag derived from a Wayland `ObjectId` for matching workspace handles back
/// to their owning `ExtWorkspaceManagerV1` instance.
fn object_id_tag(id: &ObjectId) -> usize {
    id.protocol_id() as usize
}

impl GlobalDispatch<ExtWorkspaceManagerV1, ()> for LeafState {
    fn can_view(client: Client, _global_data: &()) -> bool {
        !ClientState::is_client_sandboxed(&client)
    }

    fn bind(
        state: &mut Self,
        handle: &DisplayHandle,
        client: &Client,
        resource: New<ExtWorkspaceManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        let Ok(group) = client.create_resource::<ExtWorkspaceGroupHandleV1, _, Self>(
            handle,
            manager.version(),
            (),
        ) else {
            return;
        };

        manager.workspace_group(&group);
        group.capabilities(GroupCapabilities::empty());

        let mut entered_outputs: HashMap<MonitorId, Vec<WlOutput>> = HashMap::new();
        for (&mid, output) in &state.outputs {
            let client_outputs: Vec<WlOutput> = output.client_outputs(client).collect();
            for wl_out in &client_outputs {
                group.output_enter(wl_out);
            }
            if !client_outputs.is_empty() {
                entered_outputs.insert(mid, client_outputs);
            }
        }

        let snapshots = collect_workspace_snapshots(state);
        let manager_tag = object_id_tag(&manager.id());
        let mut workspaces = HashMap::new();
        for snap in snapshots {
            if let Ok(ws_handle) = client.create_resource::<ExtWorkspaceHandleV1, _, Self>(
                handle,
                manager.version(),
                ExtWorkspaceHandleData {
                    workspace_id: snap.id,
                    manager_id_index: manager_tag,
                },
            ) {
                manager.workspace(&ws_handle);
                ws_handle.id(format!("ws-{}", snap.id.to_ffi()));
                ws_handle.name(snap.name.clone());
                ws_handle.coordinates(snap.coordinate.to_ne_bytes().to_vec());
                ws_handle.capabilities(WorkspaceCapabilities::Activate);
                ws_handle.state(snap.state);
                group.workspace_enter(&ws_handle);
                workspaces.insert(snap.id, Some((ws_handle, snap)));
            }
        }

        manager.done();
        state.ext_workspace_state.instances.push(ManagerInstance {
            manager,
            group,
            entered_outputs,
            workspaces,
            pending_activate: None,
        });
    }
}

impl Dispatch<ExtWorkspaceManagerV1, ()> for LeafState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtWorkspaceManagerV1,
        request: ext_workspace_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_workspace_manager_v1::Request::Commit => {
                let target_ws = state
                    .ext_workspace_state
                    .instances
                    .iter_mut()
                    .find(|inst| &inst.manager == resource)
                    .and_then(|inst| inst.pending_activate.take());

                if state.is_session_locked() {
                    debug!("ignoring ext_workspace_manager_v1.commit while session is locked");
                    return;
                }

                if let Some(ws_id) = target_ws
                    && let Some(name) = state.core.workspaces.get(ws_id).map(|w| w.name.clone())
                {
                    let _ = state.apply_core_action(CoreAction::FocusWorkspace { name });
                }
            }
            ext_workspace_manager_v1::Request::Stop => {
                state
                    .ext_workspace_state
                    .instances
                    .retain(|inst| &inst.manager != resource);
                resource.finished();
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ExtWorkspaceManagerV1,
        _data: &(),
    ) {
        state
            .ext_workspace_state
            .instances
            .retain(|inst| &inst.manager != resource);
    }
}

impl Dispatch<ExtWorkspaceGroupHandleV1, ()> for LeafState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ExtWorkspaceGroupHandleV1,
        request: ext_workspace_group_handle_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_workspace_group_handle_v1::Request::CreateWorkspace { .. }
            | ext_workspace_group_handle_v1::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ExtWorkspaceGroupHandleV1,
        _data: &(),
    ) {
        state
            .ext_workspace_state
            .instances
            .retain(|inst| &inst.group != resource);
    }
}

impl Dispatch<ExtWorkspaceHandleV1, ExtWorkspaceHandleData> for LeafState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ExtWorkspaceHandleV1,
        request: ext_workspace_handle_v1::Request,
        data: &ExtWorkspaceHandleData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_workspace_handle_v1::Request::Activate => {
                if let Some(inst) = state.ext_workspace_state.instances.iter_mut().find(|inst| {
                    inst.manager.client().as_ref() == Some(client)
                        && object_id_tag(&inst.manager.id()) == data.manager_id_index
                }) {
                    inst.pending_activate = Some(data.workspace_id);
                }
            }
            ext_workspace_handle_v1::Request::Destroy => {
                tombstone_workspace_handle(state, resource);
            }
            ext_workspace_handle_v1::Request::Deactivate
            | ext_workspace_handle_v1::Request::Remove
            | ext_workspace_handle_v1::Request::Assign { .. } => {}
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ExtWorkspaceHandleV1,
        _data: &ExtWorkspaceHandleData,
    ) {
        tombstone_workspace_handle(state, resource);
    }
}

fn tombstone_workspace_handle(state: &mut LeafState, resource: &ExtWorkspaceHandleV1) {
    for inst in &mut state.ext_workspace_state.instances {
        for entry_opt in inst.workspaces.values_mut() {
            if entry_opt
                .as_ref()
                .is_some_and(|(handle, _)| handle == resource)
            {
                *entry_opt = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_names_sort_numerically_then_lexicographically() {
        let mut names = vec!["10", "2", "1", "code", "browser", "3"];
        names.sort_by(|a, b| compare_workspace_names(a, b));
        assert_eq!(names, vec!["1", "2", "3", "10", "browser", "code"]);
    }
}
