//! `wp_drm_lease_v1` protocol handler and per-node DRM lease lifecycle management.
//!
//! Coordinates VR/HMD `non-desktop` connector advertisement, CRTC/plane reservation,
//! `wp_security_context_v1` sandbox filtering, `ext-session-lock-v1` / VT-pause suspension,
//! and safe device hotplug teardown without panicking on late client disconnects.

use std::collections::{HashMap, HashSet};
use std::fmt;

use smithay::backend::drm::DrmNode;
use smithay::reexports::drm::control::{connector, crtc};
use smithay::wayland::drm_lease::{
    DrmLease, DrmLeaseBuilder, DrmLeaseHandler, DrmLeaseRequest, DrmLeaseState, LeaseRejected,
};
use tracing::{debug, info, warn};

use crate::backend::udev::drm::{self, ScannedConnector};
use crate::state::{ClientState, LeafState};

/// Per-DRM-node `wp_drm_lease_v1` state tracked on [`LeafState`].
///
/// Entries are intentionally **never removed** from `LeafState::drm_lease_nodes` on
/// `remove_device` because Smithay's [`DrmLeaseHandler::drm_lease_state`] is infallible and
/// may be invoked during late client resource teardown after unplug.
#[derive(Debug)]
pub struct DrmLeaseNodeEntry {
    pub state: DrmLeaseState,
    pub advertised_connectors: HashSet<connector::Handle>,
    pub active_leases: Vec<DrmLease>,
    pub suspended: bool,
    pub disabled: bool,
}

/// Reason a [`DrmLeaseRequest`] was rejected by policy before DRM resource allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseRejectionReason {
    SessionLocked,
    SessionPaused,
    NodeDisabled,
    NodeSuspended,
    EmptyRequest,
    DuplicateConnector(connector::Handle),
    ConnectorNotAdvertised(connector::Handle),
    ConnectorAlreadyLeased(connector::Handle),
}

impl fmt::Display for LeaseRejectionReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SessionLocked => f.write_str("session is locked"),
            Self::SessionPaused => f.write_str("DRM session is paused"),
            Self::NodeDisabled => f.write_str("DRM node is disabled"),
            Self::NodeSuspended => f.write_str("DRM node lease state is suspended"),
            Self::EmptyRequest => f.write_str("lease request contains no connectors"),
            Self::DuplicateConnector(handle) => {
                write!(f, "duplicate connector handle {handle:?} in lease request")
            }
            Self::ConnectorNotAdvertised(handle) => {
                write!(
                    f,
                    "requested connector {handle:?} is not currently advertised"
                )
            }
            Self::ConnectorAlreadyLeased(handle) => {
                write!(f, "requested connector {handle:?} is already leased")
            }
        }
    }
}

/// Pure policy check for an incoming [`DrmLeaseRequest`] prior to DRM CRTC/plane allocation.
pub fn validate_lease_request_policy(
    session_locked: bool,
    session_paused: bool,
    node_disabled: bool,
    node_suspended: bool,
    advertised_connectors: &HashSet<connector::Handle>,
    active_leased_connectors: &HashSet<connector::Handle>,
    requested: &[connector::Handle],
) -> Result<(), LeaseRejectionReason> {
    if session_locked {
        return Err(LeaseRejectionReason::SessionLocked);
    }
    if session_paused {
        return Err(LeaseRejectionReason::SessionPaused);
    }
    if node_disabled {
        return Err(LeaseRejectionReason::NodeDisabled);
    }
    if node_suspended {
        return Err(LeaseRejectionReason::NodeSuspended);
    }
    if requested.is_empty() {
        return Err(LeaseRejectionReason::EmptyRequest);
    }

    let mut seen: HashSet<connector::Handle> = HashSet::with_capacity(requested.len());
    for &handle in requested {
        if !seen.insert(handle) {
            return Err(LeaseRejectionReason::DuplicateConnector(handle));
        }
        if !advertised_connectors.contains(&handle) {
            return Err(LeaseRejectionReason::ConnectorNotAdvertised(handle));
        }
        if active_leased_connectors.contains(&handle) {
            return Err(LeaseRejectionReason::ConnectorAlreadyLeased(handle));
        }
    }

    Ok(())
}

/// Ordered 3-step reconciliation plan for resuming/updating a DRM lease node without
/// triggering Smithay's `add_connector` + `resume` double-advertisement hazard.
#[derive(Debug, Clone)]
pub struct ReconcilePlan {
    /// Step 1: Previously advertised connectors no longer present as `non-desktop`.
    pub withdraw: Vec<connector::Handle>,
    /// Step 2: Whether `DrmLeaseState::resume` must run between withdraw and add.
    pub should_resume: bool,
    /// Step 3: Newly present `non-desktop` connectors not yet advertised.
    pub add: Vec<ScannedConnector>,
}

/// Compute the strict 3-step `withdraw -> resume -> add` reconciliation plan for a node.
#[must_use]
pub fn plan_node_reconcile(
    advertised: &HashSet<connector::Handle>,
    scanned: &HashMap<String, ScannedConnector>,
    currently_suspended: bool,
    allow_advertise: bool,
) -> ReconcilePlan {
    let diff = drm::diff_leasable_connectors(advertised, scanned);
    let should_resume = currently_suspended && allow_advertise;
    let add = if allow_advertise {
        diff.added
    } else {
        Vec::new()
    };
    ReconcilePlan {
        withdraw: diff.removed,
        should_resume,
        add,
    }
}

/// Compute the IDs of active leases that reference any connector in `removed`.
#[must_use]
pub fn leases_affected_by_removal(
    active_leases: &[(u32, HashSet<connector::Handle>)],
    removed: &HashSet<connector::Handle>,
) -> Vec<u32> {
    if removed.is_empty() {
        return Vec::new();
    }
    active_leases
        .iter()
        .filter(|(_, conns)| conns.iter().any(|c| removed.contains(c)))
        .map(|(id, _)| *id)
        .collect()
}

/// Initialize (or replace) the `wp_drm_lease_device_v1` global for `node` on `add_device`.
///
/// Logs and continues gracefully if [`DrmLeaseState::new_with_filter`] fails (for example,
/// when a non-master DRM FD cannot be opened for the node).
pub fn init_node(
    state: &mut LeafState,
    node: DrmNode,
    scanned_connectors: &HashMap<String, ScannedConnector>,
) {
    let lease_state = match DrmLeaseState::new_with_filter::<LeafState, _>(
        &state.display_handle,
        &node,
        |client| !ClientState::is_client_sandboxed(client),
    ) {
        Ok(ls) => ls,
        Err(err) => {
            warn!("failed to initialize wp_drm_lease_v1 global for {node}: {err}");
            return;
        }
    };

    let initially_suspended = state.is_session_locked() || state.drm_session_paused;
    let entry = DrmLeaseNodeEntry {
        state: lease_state,
        advertised_connectors: HashSet::new(),
        active_leases: Vec::new(),
        suspended: initially_suspended,
        disabled: false,
    };
    state.drm_lease_nodes.insert(node, entry);
    info!("initialized wp_drm_lease_v1 global for {node} (suspended={initially_suspended})");

    if !initially_suspended {
        reconcile_node_connectors(state, node, scanned_connectors);
    }
}

/// Reconcile `non-desktop` connectors for `node` (used on `add_device` and `device_changed`).
///
/// Drops any active leases referencing removed connectors and withdraws them. Newly added
/// `non-desktop` connectors are advertised only when the node is active (not disabled, not
/// suspended, session unlocked, and DRM session active).
pub fn reconcile_node_connectors(
    state: &mut LeafState,
    node: DrmNode,
    scanned_connectors: &HashMap<String, ScannedConnector>,
) {
    let allow_advertise = !state.is_session_locked() && !state.drm_session_paused;
    let Some(entry) = state.drm_lease_nodes.get_mut(&node) else {
        return;
    };
    if entry.disabled {
        return;
    }

    let can_add = allow_advertise && !entry.suspended;
    let plan = plan_node_reconcile(
        &entry.advertised_connectors,
        scanned_connectors,
        false,
        can_add,
    );

    apply_withdrawals(entry, &plan.withdraw, scanned_connectors, can_add);

    if can_add {
        for conn in plan.add {
            advertise_connector(entry, &conn);
        }
    }
}

/// Execute the strict 3-step `withdraw -> resume -> add` reconciliation for a single
/// non-disabled node (called on `ActivateSession` and `SessionLockHandler::unlock`).
pub fn reconcile_and_resume_node(
    state: &mut LeafState,
    node: DrmNode,
    scanned_connectors: &HashMap<String, ScannedConnector>,
) {
    if state.is_session_locked() || state.drm_session_paused {
        return;
    }
    let Some(entry) = state.drm_lease_nodes.get_mut(&node) else {
        return;
    };
    if entry.disabled {
        return;
    }

    let plan = plan_node_reconcile(
        &entry.advertised_connectors,
        scanned_connectors,
        entry.suspended,
        true,
    );

    // Step 1: Withdraw any previously advertised connectors no longer present as `non-desktop`.
    apply_withdrawals(entry, &plan.withdraw, scanned_connectors, false);

    // Step 2: Resume the node if suspended (re-advertising surviving connectors).
    if plan.should_resume {
        entry.state.resume::<LeafState>();
        entry.suspended = false;
        debug!("resumed wp_drm_lease_v1 connectors for {node}");
    }

    // Step 3: Add any newly present `non-desktop` connectors not yet advertised.
    for conn in plan.add {
        advertise_connector(entry, &conn);
    }
}

/// Drop all active leases and suspend all non-disabled DRM lease nodes (called on
/// `SessionLockHandler::lock` and `DrmManager::pause`).
pub fn suspend_all_nodes(state: &mut LeafState) {
    for (&node, entry) in &mut state.drm_lease_nodes {
        if entry.disabled {
            continue;
        }
        let revoked_count = entry.active_leases.len();
        entry.active_leases.clear();
        if revoked_count > 0 {
            info!("revoked {revoked_count} active DRM lease(s) on {node} due to suspend/lock");
        }
        if !entry.suspended {
            entry.state.suspend();
            entry.suspended = true;
            debug!("suspended wp_drm_lease_v1 connectors for {node}");
        }
    }
}

/// Resume and reconcile all non-disabled DRM lease nodes after `SessionLockHandler::unlock`
/// (only when `!state.drm_session_paused`).
pub fn resume_all_nodes_from_backend(state: &mut LeafState) {
    if state.is_session_locked() || state.drm_session_paused {
        return;
    }

    if let Some(backend_rc) = state.drm_lease_backend.clone() {
        let snapshots: Vec<(DrmNode, HashMap<String, ScannedConnector>)> =
            match backend_rc.try_borrow() {
                Ok(drm_manager) => drm_manager
                    .devices
                    .iter()
                    .map(|(&node, gpu)| (node, gpu.scanned_connectors.clone()))
                    .collect(),
                Err(_) => {
                    warn!("DRM backend borrowed during unlock; deferring lease connector rescan");
                    return;
                }
            };
        for (node, scanned) in snapshots {
            reconcile_and_resume_node(state, node, &scanned);
        }
    } else {
        // Headless/no-backend fallback: simply resume any suspended non-disabled nodes.
        for (&node, entry) in &mut state.drm_lease_nodes {
            if !entry.disabled && entry.suspended {
                entry.state.resume::<LeafState>();
                entry.suspended = false;
                debug!("resumed wp_drm_lease_v1 connectors for {node} (no backend)");
            }
        }
    }
}

/// Disable a removed DRM node's lease global and drain all active leases and connector
/// references **before** `session.close(fd)`.
///
/// The entry is intentionally kept in `state.drm_lease_nodes` (marked `disabled = true`) so
/// late client resource destruction never panics in [`DrmLeaseHandler::drm_lease_state`].
pub fn disable_node(state: &mut LeafState, node: DrmNode) {
    let Some(entry) = state.drm_lease_nodes.get_mut(&node) else {
        return;
    };

    let mut handles_to_withdraw: HashSet<connector::Handle> =
        entry.advertised_connectors.iter().copied().collect();
    for lease in &entry.active_leases {
        handles_to_withdraw.extend(lease.connectors().copied());
    }

    let revoked_count = entry.active_leases.len();
    entry.active_leases.clear();
    if revoked_count > 0 {
        info!("revoked {revoked_count} active DRM lease(s) on removed device {node}");
    }

    for handle in handles_to_withdraw {
        entry.state.withdraw_connector(handle);
    }

    entry.state.disable_global::<LeafState>();
    entry.disabled = true;
    entry.suspended = true;
    entry.advertised_connectors.clear();
    info!("disabled wp_drm_lease_v1 global for removed device {node}");
}

fn advertise_connector(entry: &mut DrmLeaseNodeEntry, conn: &ScannedConnector) {
    let description = drm::format_lease_connector_description(conn);
    entry
        .state
        .add_connector::<LeafState>(conn.handle, conn.name.clone(), description.clone());
    entry.advertised_connectors.insert(conn.handle);
    info!(
        "advertised non-desktop DRM connector '{}' ({description}, handle={:?}) for leasing",
        conn.name, conn.handle
    );
}

fn apply_withdrawals(
    entry: &mut DrmLeaseNodeEntry,
    removed: &[connector::Handle],
    scanned_connectors: &HashMap<String, ScannedConnector>,
    re_advertise_survivors: bool,
) {
    if removed.is_empty() {
        return;
    }

    let removed_set: HashSet<connector::Handle> = removed.iter().copied().collect();
    let mut surviving_leased_connectors: Vec<connector::Handle> = Vec::new();

    // Drop any active leases referencing a removed connector so kernel leases are revoked
    // and clients receive `finished()`.
    entry.active_leases.retain(|lease| {
        let affected = lease.connectors().any(|c| removed_set.contains(c));
        if affected {
            for &c in lease.connectors() {
                if !removed_set.contains(&c) {
                    surviving_leased_connectors.push(c);
                }
            }
            info!(
                "revoking DRM lease {} because connector was disconnected",
                lease.id()
            );
            false
        } else {
            true
        }
    });

    for &handle in removed {
        entry.state.withdraw_connector(handle);
        entry.advertised_connectors.remove(&handle);
        debug!("withdrew DRM lease connector {handle:?}");
    }

    // If a multi-connector lease was revoked due to one connector unplugging, any surviving
    // connector from that lease was marked disabled inside Smithay's `DrmLeaseState` when the
    // lease was granted. Withdraw and (when active) re-add it cleanly so it becomes leasable again.
    for handle in surviving_leased_connectors {
        entry.state.withdraw_connector(handle);
        entry.advertised_connectors.remove(&handle);
        if re_advertise_survivors
            && let Some(conn) = scanned_connectors
                .values()
                .find(|c| c.handle == handle && c.non_desktop)
        {
            advertise_connector(entry, conn);
        }
    }
}

impl DrmLeaseHandler for LeafState {
    fn drm_lease_state(&mut self, node: DrmNode) -> &mut DrmLeaseState {
        &mut self
            .drm_lease_nodes
            .get_mut(&node)
            .expect("DrmLeaseState entry must remain registered for node")
            .state
    }

    fn lease_request(
        &mut self,
        node: DrmNode,
        request: DrmLeaseRequest,
    ) -> Result<DrmLeaseBuilder, LeaseRejected> {
        let Some(entry) = self.drm_lease_nodes.get(&node) else {
            debug!("rejecting DRM lease on unknown node {node}");
            return Err(LeaseRejected::default());
        };

        let active_leased_connectors: HashSet<connector::Handle> = entry
            .active_leases
            .iter()
            .flat_map(DrmLease::connectors)
            .copied()
            .collect();

        if let Err(reason) = validate_lease_request_policy(
            self.is_session_locked(),
            self.drm_session_paused,
            entry.disabled,
            entry.suspended,
            &entry.advertised_connectors,
            &active_leased_connectors,
            &request.connectors,
        ) {
            debug!("rejecting DRM lease on {node}: {reason}");
            return Err(LeaseRejected::default());
        }

        let Some(backend_rc) = self.drm_lease_backend.clone() else {
            warn!("rejecting DRM lease on {node}: DRM backend not attached");
            return Err(LeaseRejected::default());
        };

        let Ok(drm_manager) = backend_rc.try_borrow() else {
            warn!("rejecting DRM lease on {node}: DRM backend is currently borrowed");
            return Err(LeaseRejected::default());
        };

        let Some(gpu) = drm_manager.devices.get(&node) else {
            debug!("rejecting DRM lease on {node}: DRM device no longer attached");
            return Err(LeaseRejected::default());
        };

        let desktop_crtcs: HashSet<crtc::Handle> = gpu.surfaces.keys().copied().collect();
        let leased_crtcs = self.leased_crtcs_for_node(node);
        let Some(assignments) = drm::plan_lease_crtc_assignment(
            &request.connectors,
            &gpu.scanned_connectors,
            &desktop_crtcs,
            &leased_crtcs,
        ) else {
            warn!(
                "rejecting DRM lease on {node}: no free CRTC assignment for connectors {:?}",
                request.connectors
            );
            return Err(LeaseRejected::default());
        };

        let mut builder = DrmLeaseBuilder::new(&gpu.drm);
        for (conn_handle, crtc_handle) in assignments {
            let Ok(planes) = gpu.drm.planes(&crtc_handle) else {
                warn!(
                    "rejecting DRM lease on {node}: failed to query planes for crtc {crtc_handle:?}"
                );
                return Err(LeaseRejected::default());
            };
            let Some((primary_handle, primary_claim)) = planes.primary.iter().find_map(|plane| {
                gpu.drm
                    .claim_plane(plane.handle, crtc_handle)
                    .map(|claim| (plane.handle, claim))
            }) else {
                warn!(
                    "rejecting DRM lease on {node}: no claimable primary plane for crtc {crtc_handle:?}"
                );
                return Err(LeaseRejected::default());
            };

            builder.add_connector(conn_handle);
            builder.add_crtc(crtc_handle);
            builder.add_plane(primary_handle, primary_claim);

            if let Some((cursor_handle, cursor_claim)) = planes.cursor.iter().find_map(|plane| {
                gpu.drm
                    .claim_plane(plane.handle, crtc_handle)
                    .map(|claim| (plane.handle, claim))
            }) {
                builder.add_plane(cursor_handle, cursor_claim);
            }
        }

        Ok(builder)
    }

    fn new_active_lease(&mut self, node: DrmNode, lease: DrmLease) {
        let lease_id = lease.id();
        let connectors: Vec<connector::Handle> = lease.connectors().copied().collect();
        let crtcs: Vec<crtc::Handle> = lease.crtcs().copied().collect();
        if let Some(entry) = self.drm_lease_nodes.get_mut(&node) {
            entry.active_leases.push(lease);
            info!(
                "granted DRM lease {lease_id} on {node} (connectors={connectors:?}, crtcs={crtcs:?})"
            );
        } else {
            warn!("dropping DRM lease {lease_id} for untracked node {node}");
        }
    }

    fn lease_destroyed(&mut self, node: DrmNode, lease_id: u32) {
        if let Some(entry) = self.drm_lease_nodes.get_mut(&node) {
            let before = entry.active_leases.len();
            entry.active_leases.retain(|lease| lease.id() != lease_id);
            if entry.active_leases.len() != before {
                info!("destroyed DRM lease {lease_id} on {node}");
            } else {
                debug!("DRM lease {lease_id} on {node} already revoked prior to client destroy");
            }
            // CRITICAL: Smithay's `DrmLeaseState::remove_lease` calls `resume_internal` before
            // invoking `lease_destroyed`. If the node is suspended (session locked / VT paused)
            // or disabled, immediately re-suspend so connectors are never silently re-advertised.
            if entry.suspended || entry.disabled {
                entry.state.suspend();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use smithay::output::{PhysicalProperties, Subpixel};

    use super::*;

    fn conn_handle(id: u32) -> connector::Handle {
        connector::Handle::from(NonZeroU32::new(id).expect("non-zero connector id"))
    }

    fn crtc_handle(id: u32) -> crtc::Handle {
        crtc::Handle::from(NonZeroU32::new(id).expect("non-zero crtc id"))
    }

    fn mock_connector(handle: u32, name: &str, non_desktop: bool) -> ScannedConnector {
        ScannedConnector {
            handle: conn_handle(handle),
            name: name.to_string(),
            modes: Vec::new(),
            physical_properties: PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Valve".to_string(),
                model: "Index HMD".to_string(),
                serial_number: String::new(),
            },
            current_crtc: None,
            possible_crtcs: vec![crtc_handle(1)],
            vrr_capable: false,
            content_type_prop: None,
            non_desktop,
        }
    }

    #[test]
    fn lease_policy_rejects_locked_paused_disabled_suspended() {
        let advertised = HashSet::from([conn_handle(10)]);
        let leased = HashSet::new();
        let req = [conn_handle(10)];

        assert_eq!(
            validate_lease_request_policy(true, false, false, false, &advertised, &leased, &req),
            Err(LeaseRejectionReason::SessionLocked)
        );
        assert_eq!(
            validate_lease_request_policy(false, true, false, false, &advertised, &leased, &req),
            Err(LeaseRejectionReason::SessionPaused)
        );
        assert_eq!(
            validate_lease_request_policy(false, false, true, false, &advertised, &leased, &req),
            Err(LeaseRejectionReason::NodeDisabled)
        );
        assert_eq!(
            validate_lease_request_policy(false, false, false, true, &advertised, &leased, &req),
            Err(LeaseRejectionReason::NodeSuspended)
        );
    }

    #[test]
    fn lease_policy_rejects_empty_duplicate_unadvertised_and_already_leased() {
        let advertised = HashSet::from([conn_handle(10), conn_handle(11)]);
        let leased = HashSet::from([conn_handle(11)]);

        assert_eq!(
            validate_lease_request_policy(false, false, false, false, &advertised, &leased, &[]),
            Err(LeaseRejectionReason::EmptyRequest)
        );
        assert_eq!(
            validate_lease_request_policy(
                false,
                false,
                false,
                false,
                &advertised,
                &leased,
                &[conn_handle(10), conn_handle(10)],
            ),
            Err(LeaseRejectionReason::DuplicateConnector(conn_handle(10)))
        );
        assert_eq!(
            validate_lease_request_policy(
                false,
                false,
                false,
                false,
                &advertised,
                &leased,
                &[conn_handle(99)],
            ),
            Err(LeaseRejectionReason::ConnectorNotAdvertised(conn_handle(
                99
            )))
        );
        assert_eq!(
            validate_lease_request_policy(
                false,
                false,
                false,
                false,
                &advertised,
                &leased,
                &[conn_handle(11)],
            ),
            Err(LeaseRejectionReason::ConnectorAlreadyLeased(conn_handle(
                11
            )))
        );
        assert_eq!(
            validate_lease_request_policy(
                false,
                false,
                false,
                false,
                &advertised,
                &leased,
                &[conn_handle(10)],
            ),
            Ok(())
        );
    }

    #[test]
    fn reconcile_plan_enforces_three_step_withdraw_resume_add_order() {
        // Previously advertised: HMD-1 (10, now disconnected) and HMD-2 (11, still connected).
        // Fresh scan: HMD-2 (11), newly plugged HMD-3 (12), and desktop DP-1 (20).
        let advertised = HashSet::from([conn_handle(10), conn_handle(11)]);
        let scanned = HashMap::from([
            ("DP-2".to_string(), mock_connector(11, "DP-2", true)),
            ("DP-3".to_string(), mock_connector(12, "DP-3", true)),
            ("DP-1".to_string(), mock_connector(20, "DP-1", false)),
        ]);

        // While suspended and NOT allowed to advertise (e.g. device_changed while locked):
        // only withdraws removed connector; never resumes or adds.
        let while_locked = plan_node_reconcile(&advertised, &scanned, true, false);
        assert_eq!(while_locked.withdraw, vec![conn_handle(10)]);
        assert!(!while_locked.should_resume);
        assert!(while_locked.add.is_empty());

        // On unlock / VT activate (currently_suspended=true, allow_advertise=true):
        // Step 1 withdraws 10, Step 2 resumes surviving 11, Step 3 adds newly plugged 12.
        // Crucially, 11 is NOT in `add`, preventing Smithay double-advertisement!
        let on_resume = plan_node_reconcile(&advertised, &scanned, true, true);
        assert_eq!(on_resume.withdraw, vec![conn_handle(10)]);
        assert!(on_resume.should_resume);
        assert_eq!(on_resume.add.len(), 1);
        assert_eq!(on_resume.add[0].handle, conn_handle(12));

        // When already active (currently_suspended=false, allow_advertise=true):
        // withdraws 10, does not resume, adds 12.
        let while_active = plan_node_reconcile(&advertised, &scanned, false, true);
        assert_eq!(while_active.withdraw, vec![conn_handle(10)]);
        assert!(!while_active.should_resume);
        assert_eq!(while_active.add.len(), 1);
        assert_eq!(while_active.add[0].handle, conn_handle(12));
    }

    #[test]
    fn connector_disconnect_identifies_affected_leases_for_revocation() {
        let active = vec![
            (1, HashSet::from([conn_handle(10)])),
            (2, HashSet::from([conn_handle(11), conn_handle(12)])),
            (3, HashSet::from([conn_handle(13)])),
        ];

        assert!(leases_affected_by_removal(&active, &HashSet::new()).is_empty());
        assert_eq!(
            leases_affected_by_removal(&active, &HashSet::from([conn_handle(12)])),
            vec![2]
        );
        assert_eq!(
            leases_affected_by_removal(&active, &HashSet::from([conn_handle(10), conn_handle(13)])),
            vec![1, 3]
        );
    }
}
