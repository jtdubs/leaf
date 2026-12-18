//! `ext_workspace_manager_v1` (`ext-workspace-v1`) protocol handler for native bar
//! integrations such as Waybar's `ext/workspaces` module.
//!
//! Exposes `leaf`'s global workspace pool as one `ext_workspace_group_handle_v1` per
//! connected monitor so multi-monitor bars (such as Waybar) can filter by output and
//! highlight only the workspace currently viewed on *that* monitor while still displaying
//! the full pool of occupied/viewed workspaces in natural numeric-then-lexicographic order.
//! Clicking a workspace handle (`activate` + `commit`) focuses that handle's monitor and
//! summons/swaps the workspace onto it.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use leaf_core::{CoreAction, MonitorId, MonitorTarget, WorkspaceId};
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

/// Global summary of a single visible or occupied workspace before per-monitor `Active`
/// specialization.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GlobalWorkspaceEntry {
    id: WorkspaceId,
    name: String,
    coordinate: u32,
    urgent: bool,
}

/// Desired snapshot of a single advertised workspace handle within a monitor's group,
/// used for diffing against client state.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkspaceSnapshot {
    id: WorkspaceId,
    name: String,
    coordinate: u32,
    state: WorkspaceState,
}

/// Per-monitor `ext_workspace_group_handle_v1` state within a single client manager instance.
#[derive(Debug)]
struct MonitorGroup {
    group: ExtWorkspaceGroupHandleV1,
    /// `WlOutput` instances currently entered into `group` for this monitor and client.
    entered_outputs: Vec<WlOutput>,
    /// `Some((handle, last_snapshot))` while the handle is live; `None` once the client
    /// explicitly destroys the handle for a still-visible workspace so subsequent syncs do not
    /// re-announce it.
    workspaces: HashMap<WorkspaceId, Option<(ExtWorkspaceHandleV1, WorkspaceSnapshot)>>,
}

/// Per-client `ext_workspace_manager_v1` instance tracking per-monitor groups, outputs,
/// workspace handles, and pending atomic `commit` requests.
#[derive(Debug)]
struct ManagerInstance {
    manager: ExtWorkspaceManagerV1,
    /// `Some(MonitorGroup)` while the group is live; `None` once the client explicitly
    /// destroys the group handle while the monitor remains connected.
    groups: HashMap<MonitorId, Option<MonitorGroup>>,
    /// Workspace activation queued by `ext_workspace_handle_v1.activate` awaiting `commit`,
    /// recording both the monitor group whose button was clicked and the target workspace.
    pending_activate: Option<(MonitorId, WorkspaceId)>,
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

/// User data attached to each `ext_workspace_group_handle_v1` resource.
#[derive(Debug, Clone, Copy)]
pub struct ExtWorkspaceGroupData {
    monitor_id: MonitorId,
    manager_id_index: usize,
}

/// User data attached to each `ext_workspace_handle_v1` resource.
#[derive(Debug, Clone, Copy)]
pub struct ExtWorkspaceHandleData {
    monitor_id: MonitorId,
    workspace_id: WorkspaceId,
    manager_id_index: usize,
}

/// Collect the ordered list of workspaces to advertise (all viewed or non-empty workspaces,
/// sorted numerically first then lexicographically).
fn collect_global_workspaces(state: &LeafState) -> Vec<GlobalWorkspaceEntry> {
    let mut entries: Vec<(WorkspaceId, String, bool)> = state
        .core
        .workspaces
        .iter()
        .filter_map(|(ws_id, ws)| {
            let is_viewed = state.core.monitor_for_workspace(ws_id).is_some();
            let visible_or_occupied = is_viewed
                || ws.root.is_some()
                || !ws.floating.is_empty()
                || ws.fullscreen.is_some();
            visible_or_occupied.then(|| {
                let urgent = state.core.workspace_has_urgent(ws_id);
                (ws_id, ws.name.clone(), urgent)
            })
        })
        .collect();

    entries.sort_by(|a, b| compare_workspace_names(&a.1, &b.1));

    entries
        .into_iter()
        .enumerate()
        .map(|(idx, (id, name, urgent))| GlobalWorkspaceEntry {
            id,
            name,
            coordinate: idx as u32,
            urgent,
        })
        .collect()
}

/// Specialize global workspace entries for a specific monitor, marking only that monitor's
/// `active_workspace` as `Active`.
fn snapshot_for_monitor(
    entry: &GlobalWorkspaceEntry,
    monitor_active_ws: Option<WorkspaceId>,
) -> WorkspaceSnapshot {
    let mut ws_state = WorkspaceState::empty();
    if monitor_active_ws == Some(entry.id) {
        ws_state |= WorkspaceState::Active;
    }
    if entry.urgent {
        ws_state |= WorkspaceState::Urgent;
    }
    WorkspaceSnapshot {
        id: entry.id,
        name: entry.name.clone(),
        coordinate: entry.coordinate,
        state: ws_state,
    }
}

/// Collect connected outputs in deterministic spatial order `(x, y, monitor_id)`.
fn sorted_outputs(state: &LeafState) -> Vec<(MonitorId, Output, Option<WorkspaceId>)> {
    let mut outputs: Vec<_> = state
        .outputs
        .iter()
        .map(|(&mid, out)| {
            let mon = state.core.monitors.get(mid);
            let active_ws = mon.map(|m| m.active_workspace);
            let sort_key = mon.map_or((i32::MAX, i32::MAX, mid.to_ffi()), |m| {
                (m.geometry.x, m.geometry.y, mid.to_ffi())
            });
            (mid, out.clone(), active_ws, sort_key)
        })
        .collect();
    outputs.sort_by_key(|(_, _, _, key)| *key);
    outputs
        .into_iter()
        .map(|(mid, out, active_ws, _)| (mid, out, active_ws))
        .collect()
}

/// Create a new `MonitorGroup` and populate its outputs and workspace handles for `client`.
fn create_monitor_group(
    dh: &DisplayHandle,
    client: &Client,
    manager: &ExtWorkspaceManagerV1,
    manager_tag: usize,
    mid: MonitorId,
    output: &Output,
    active_ws: Option<WorkspaceId>,
    entries: &[GlobalWorkspaceEntry],
) -> Option<MonitorGroup> {
    let group = client
        .create_resource::<ExtWorkspaceGroupHandleV1, _, LeafState>(
            dh,
            manager.version(),
            ExtWorkspaceGroupData {
                monitor_id: mid,
                manager_id_index: manager_tag,
            },
        )
        .ok()?;

    manager.workspace_group(&group);
    group.capabilities(GroupCapabilities::empty());

    let entered_outputs: Vec<WlOutput> = output.client_outputs(client).collect();
    for wl_out in &entered_outputs {
        group.output_enter(wl_out);
    }

    let mut workspaces = HashMap::new();
    for entry in entries {
        let snap = snapshot_for_monitor(entry, active_ws);
        if let Ok(ws_handle) = client.create_resource::<ExtWorkspaceHandleV1, _, LeafState>(
            dh,
            manager.version(),
            ExtWorkspaceHandleData {
                monitor_id: mid,
                workspace_id: snap.id,
                manager_id_index: manager_tag,
            },
        ) {
            manager.workspace(&ws_handle);
            ws_handle.id(format!("ws-{}-{}", mid.to_ffi(), snap.id.to_ffi()));
            ws_handle.name(snap.name.clone());
            ws_handle.coordinates(snap.coordinate.to_ne_bytes().to_vec());
            ws_handle.capabilities(WorkspaceCapabilities::Activate);
            ws_handle.state(snap.state);
            group.workspace_enter(&ws_handle);
            workspaces.insert(snap.id, Some((ws_handle, snap)));
        }
    }

    Some(MonitorGroup {
        group,
        entered_outputs,
        workspaces,
    })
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
    let global_entries = collect_global_workspaces(state);
    let active_ids: HashSet<WorkspaceId> = global_entries.iter().map(|e| e.id).collect();
    let current_outputs = sorted_outputs(state);
    let current_mids: HashSet<MonitorId> = current_outputs.iter().map(|(m, _, _)| *m).collect();

    // Drop dead manager instances first.
    state
        .ext_workspace_state
        .instances
        .retain(|inst| inst.manager.is_alive());

    let mut instances = std::mem::take(&mut state.ext_workspace_state.instances);
    for inst in &mut instances {
        let Some(client) = inst.manager.client() else {
            continue;
        };
        let mut changed = false;
        let manager_obj_id = inst.manager.id();
        let manager_tag = object_id_tag(&manager_obj_id);

        // 1. Remove groups for disconnected monitors.
        let removed_mids: Vec<MonitorId> = inst
            .groups
            .keys()
            .copied()
            .filter(|mid| !current_mids.contains(mid))
            .collect();
        for mid in removed_mids {
            if let Some(Some(mon_group)) = inst.groups.remove(&mid) {
                let group_alive = mon_group.group.is_alive();
                for entry_opt in mon_group.workspaces.into_values() {
                    if let Some((handle, _)) = entry_opt
                        && handle.is_alive()
                    {
                        if group_alive {
                            mon_group.group.workspace_leave(&handle);
                        }
                        handle.removed();
                        changed = true;
                    }
                }
                if group_alive {
                    for wl_out in mon_group.entered_outputs {
                        if wl_out.is_alive() {
                            mon_group.group.output_leave(&wl_out);
                        }
                    }
                    mon_group.group.removed();
                    changed = true;
                }
            }
        }

        // 2. Create or update per-monitor groups.
        for (mid, output, active_ws) in &current_outputs {
            if !inst.groups.contains_key(mid) {
                if let Some(mon_group) = create_monitor_group(
                    &dh,
                    &client,
                    &inst.manager,
                    manager_tag,
                    *mid,
                    output,
                    *active_ws,
                    &global_entries,
                ) {
                    inst.groups.insert(*mid, Some(mon_group));
                    changed = true;
                }
                continue;
            }

            let Some(group_slot) = inst.groups.get_mut(mid) else {
                continue;
            };
            let Some(mon_group) = group_slot.as_mut() else {
                // Client explicitly destroyed this monitor's group while it stayed connected.
                continue;
            };
            if !mon_group.group.is_alive() {
                *group_slot = None;
                continue;
            }

            // 2a. Reconcile `wl_output` instances for this monitor and client.
            let client_wl_outputs: Vec<WlOutput> = output.client_outputs(&client).collect();
            mon_group.entered_outputs.retain(Resource::is_alive);
            for wl_out in client_wl_outputs {
                if !mon_group
                    .entered_outputs
                    .iter()
                    .any(|existing| existing == &wl_out)
                {
                    mon_group.group.output_enter(&wl_out);
                    mon_group.entered_outputs.push(wl_out);
                    changed = true;
                }
            }

            // 2b. Remove workspaces that are no longer viewed/occupied, and tombstone dead handles.
            let removed_ws: Vec<WorkspaceId> = mon_group
                .workspaces
                .keys()
                .copied()
                .filter(|id| !active_ids.contains(id))
                .collect();
            for ws_id in removed_ws {
                if let Some(Some((handle, _))) = mon_group.workspaces.remove(&ws_id)
                    && handle.is_alive()
                {
                    mon_group.group.workspace_leave(&handle);
                    handle.removed();
                    changed = true;
                }
            }
            for entry_opt in mon_group.workspaces.values_mut() {
                if entry_opt
                    .as_ref()
                    .is_some_and(|(handle, _)| !handle.is_alive())
                {
                    *entry_opt = None;
                }
            }

            // 2c. Create or diff-update workspace handles for this monitor.
            for entry in &global_entries {
                let snap = snapshot_for_monitor(entry, *active_ws);
                match mon_group.workspaces.get_mut(&snap.id) {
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
                        *prev = snap;
                    }
                    Some(None) => {
                        // Client explicitly destroyed this handle while the workspace stayed visible.
                    }
                    None => {
                        if let Ok(handle) = client
                            .create_resource::<ExtWorkspaceHandleV1, _, LeafState>(
                                &dh,
                                inst.manager.version(),
                                ExtWorkspaceHandleData {
                                    monitor_id: *mid,
                                    workspace_id: snap.id,
                                    manager_id_index: manager_tag,
                                },
                            )
                        {
                            inst.manager.workspace(&handle);
                            handle.id(format!("ws-{}-{}", mid.to_ffi(), snap.id.to_ffi()));
                            handle.name(snap.name.clone());
                            handle.coordinates(snap.coordinate.to_ne_bytes().to_vec());
                            handle.capabilities(WorkspaceCapabilities::Activate);
                            handle.state(snap.state);
                            mon_group.group.workspace_enter(&handle);
                            mon_group.workspaces.insert(snap.id, Some((handle, snap)));
                            changed = true;
                        }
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
        let manager_tag = object_id_tag(&manager.id());
        let global_entries = collect_global_workspaces(state);
        let current_outputs = sorted_outputs(state);

        let mut groups = HashMap::new();
        for (mid, output, active_ws) in current_outputs {
            if let Some(mon_group) = create_monitor_group(
                handle,
                client,
                &manager,
                manager_tag,
                mid,
                &output,
                active_ws,
                &global_entries,
            ) {
                groups.insert(mid, Some(mon_group));
            }
        }

        manager.done();
        state.ext_workspace_state.instances.push(ManagerInstance {
            manager,
            groups,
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
                let target = state
                    .ext_workspace_state
                    .instances
                    .iter_mut()
                    .find(|inst| &inst.manager == resource)
                    .and_then(|inst| inst.pending_activate.take());

                if state.is_session_locked() {
                    debug!("ignoring ext_workspace_manager_v1.commit while session is locked");
                    return;
                }

                if let Some((target_mid, ws_id)) = target {
                    if state.core.focused_monitor != Some(target_mid)
                        && let Some(output_name) = state
                            .core
                            .monitors
                            .get(target_mid)
                            .map(|m| m.output_name.clone())
                    {
                        let _ = state.apply_core_action(CoreAction::FocusMonitor {
                            target: MonitorTarget::Name(output_name),
                        });
                    }
                    if let Some(name) = state.core.workspaces.get(ws_id).map(|w| w.name.clone()) {
                        let _ = state.apply_core_action(CoreAction::FocusWorkspace { name });
                    }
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

impl Dispatch<ExtWorkspaceGroupHandleV1, ExtWorkspaceGroupData> for LeafState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtWorkspaceGroupHandleV1,
        request: ext_workspace_group_handle_v1::Request,
        data: &ExtWorkspaceGroupData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_workspace_group_handle_v1::Request::CreateWorkspace { .. } => {}
            ext_workspace_group_handle_v1::Request::Destroy => {
                tombstone_group_handle(state, resource, data);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ExtWorkspaceGroupHandleV1,
        data: &ExtWorkspaceGroupData,
    ) {
        tombstone_group_handle(state, resource, data);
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
                    inst.pending_activate = Some((data.monitor_id, data.workspace_id));
                }
            }
            ext_workspace_handle_v1::Request::Destroy => {
                tombstone_workspace_handle(state, resource, data);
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
        data: &ExtWorkspaceHandleData,
    ) {
        tombstone_workspace_handle(state, resource, data);
    }
}

fn tombstone_group_handle(
    state: &mut LeafState,
    resource: &ExtWorkspaceGroupHandleV1,
    data: &ExtWorkspaceGroupData,
) {
    for inst in &mut state.ext_workspace_state.instances {
        if object_id_tag(&inst.manager.id()) != data.manager_id_index {
            continue;
        }
        if let Some(group_slot) = inst.groups.get_mut(&data.monitor_id)
            && group_slot
                .as_ref()
                .is_some_and(|mon_group| &mon_group.group == resource)
        {
            *group_slot = None;
        }
    }
}

fn tombstone_workspace_handle(
    state: &mut LeafState,
    resource: &ExtWorkspaceHandleV1,
    data: &ExtWorkspaceHandleData,
) {
    for inst in &mut state.ext_workspace_state.instances {
        if object_id_tag(&inst.manager.id()) != data.manager_id_index {
            continue;
        }
        if let Some(Some(mon_group)) = inst.groups.get_mut(&data.monitor_id)
            && let Some(entry_opt) = mon_group.workspaces.get_mut(&data.workspace_id)
            && entry_opt
                .as_ref()
                .is_some_and(|(handle, _)| handle == resource)
        {
            *entry_opt = None;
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
