# VR DRM Leasing (`wp_drm_lease_v1`) — Work Plan

**Goal:** Enable wired VR headsets and VR runtimes (SteamVR, Monado) launched from `leaf` to lease `non-desktop` DRM connectors directly via `wp_drm_lease_v1` using pinned Smithay's `DrmLeaseState` / `DrmLeaseHandler`, while keeping VR headsets excluded from desktop output management and protecting active desktop CRTCs and planes.

## Architectural Decisions (Locked)

1. **Scope & Crate Boundaries:**
   - Pure compositor-side feature inside `crates/leaf` (`backend/udev/drm/` + `handlers/drm_lease.rs` + `state/`). No `leaf-core`, `leaf-config`, `leaf-ipc`, or `leafctl` schema changes are required; `leaf-core` remains 100% Smithay-free and `leafctl` remains zero-Smithay.
   - No new Cargo dependencies or Smithay feature flags are needed (`backend_drm`, `wayland_frontend`, and `wayland-protocols` `staging` client features are already enabled in workspace `Cargo.toml`).
   - `smithay::delegate_dispatch2!(LeafState)` (already in `crates/leaf/src/handlers/mod.rs`) covers all `wp_drm_lease_v1` objects; no separate delegate macro is needed.
2. **`non-desktop` Connector Partitioning & Single Source of Truth for Leased CRTCs:**
   - Connectors advertising the DRM `"non-desktop"` property with a non-zero value are treated exclusively as leasable VR/HMD connectors.
   - They are excluded from desktop output creation (`reconcile_outputs_inner`) and from `zwlr_output_manager_v1` head advertisement/configuration (`sync_output_management_heads`, `handle_pending_output_config`) so `wlr-randr` / `kanshi` never see or accidentally enable a headset as a desktop monitor.
   - `LeafState` is the **single source of truth** for active leased CRTCs via `LeafState::leased_crtcs_for_node(&self, node: DrmNode) -> HashSet<crtc::Handle>` (computed directly from active `DrmLease` handles, with no mirrored shadow copy on `DrmManager`). All desktop CRTC allocation paths (`reconcile_outputs_inner`, `enable_output` / `select_free_crtc`, `handle_pending_output_config`) query `state.leased_crtcs_for_node(node)`.
3. **Synchronous `DrmLeaseHandler` ↔ `DrmManager` Bridge:**
   - Smithay invokes `DrmLeaseHandler::lease_request` synchronously inside `display.dispatch_clients(&mut state)` and immediately calls `DrmLeaseBuilder::build()`.
   - `run_udev` wraps `DrmManager` in `Rc<RefCell<DrmManager>>` and shares a clone with `LeafState` (never holding a `DrmManager` borrow across `display.dispatch_clients(&mut state)`), allowing `lease_request` to synchronously inspect `DrmGpu`, reserve CRTCs, and claim DRM planes without `unsafe`.
4. **Infallible `drm_lease_state(node)` & Device Teardown Safety:**
   - Smithay's `DrmLeaseHandler::drm_lease_state(&mut self, node: DrmNode) -> &mut DrmLeaseState` is infallible and is called during client disconnect/resource teardown.
   - `LeafState` **never removes** a `DrmLeaseState` entry on `remove_device`. Instead, **before** `device_fd.try_into()` / `session.close(fd)`, it drops all active `DrmLease` handles for `node`, calls `withdraw_connector` for all advertised and leased connectors on `node` (draining `DrmLeaseState::active_leases`, which hold cloned `DrmDeviceFd`s), calls `disable_global::<LeafState>()`, and marks the entry disabled (replacing it only if the same `DrmNode` is later hotplugged back).
5. **Security Context, Session Lock, VT Pause & Smithay `suspend`/`resume` Ordering:**
   - `DrmLeaseState::new_with_filter` applies `!ClientState::is_client_sandboxed(client)` to match `leaf`'s existing privileged hardware/output global policy.
   - Track per-node `suspended: bool` + `state.drm_session_paused: bool`. Connectors may only be active/advertised when `!state.is_session_locked() && !state.drm_session_paused`.
   - `suspend()` / `resume()` transitions are idempotent via `entry.suspended`:
     - On `SessionLockHandler::lock` or `PauseSession` (`DrmManager::pause(&mut self, state: &mut LeafState)`): drop active `DrmLease`s and, if `!entry.suspended`, call `entry.state.suspend()` and set `entry.suspended = true`.
     - While `entry.suspended`:
       - `lease_request` returns `Err(LeaseRejected::default())`.
       - `device_changed` only withdraws removed connectors (never calls `add_connector`, which would advertise while suspended).
       - `lease_destroyed` checks `if entry.suspended { entry.state.suspend(); }` so a client destroying its `wp_drm_lease_v1` in response to `finished()` does not leave connectors silently re-advertised by Smithay's `remove_lease -> resume_internal`.
     - On `ActivateSession` (only if `!state.is_session_locked()`) and `SessionLockHandler::unlock` (only if `!state.drm_session_paused`), strictly order the 3 steps per non-disabled node to avoid Smithay's `add_connector` + `resume` double-advertisement hazard:
       1. `withdraw_connector` for any previously advertised connector no longer present as `non-desktop`.
       2. If `entry.suspended`: call `entry.state.resume::<LeafState>()` and set `entry.suspended = false`.
       3. `add_connector` for any newly present `non-desktop` connector not yet advertised.

---

## Batches

- [ ] **Batch 1: `non-desktop` Connector Detection, Desktop/Output-Mgmt Exclusion & CRTC Reservation**
  - **Scope & Primary Files:**
    - `crates/leaf/src/backend/udev/drm/connector.rs`:
      - Read the DRM `"non-desktop"` property in `read_connector_properties` into `ScannedConnector.non_desktop: bool`.
      - Delete `can_assign_crtcs` (updating its existing test to use `assign_crtcs_with_reserved`) so `clippy --all-targets -- -D warnings` has zero dead-code warnings.
      - Add and `pub` re-export (from `backend::udev::drm`) pure helpers:
        - `format_lease_connector_description(conn: &ScannedConnector) -> String` (formats EDID `make`/`model`, falling back to `conn.name`).
        - `diff_leasable_connectors(advertised: &HashSet<connector::Handle>, scanned: &HashMap<String, ScannedConnector>)` returning newly added `non-desktop` connectors and removed handles.
        - `plan_lease_crtc_assignment(requested: &[connector::Handle], scanned: &HashMap<String, ScannedConnector>, desktop_crtcs: &HashSet<crtc::Handle>, leased_crtcs: &HashSet<crtc::Handle>) -> Option<Vec<(connector::Handle, crtc::Handle)>>` using `assign_crtcs_with_reserved` so multi-connector lease requests get distinct free CRTCs via backtracking without colliding with desktop outputs or existing leases.
    - `crates/leaf/src/state/mod.rs`:
      - Add `pub fn leased_crtcs_for_node(&self, _node: DrmNode) -> HashSet<crtc::Handle>` (returning empty in Batch 1; backed by active leases in Batch 2) as the single source of truth for leased CRTCs.
    - `crates/leaf/src/backend/udev/drm/mod.rs` & `crates/leaf/src/backend/udev/drm/output_mgmt.rs`:
      - Skip `conn.non_desktop` connectors in `reconcile_outputs_inner`, `sync_output_management_heads`, and `handle_pending_output_config`.
      - Include `state.leased_crtcs_for_node(node)` in reserved CRTC sets across `reconcile_outputs_inner`, `enable_output` (`select_free_crtc`), and `handle_pending_output_config` (using `assign_crtcs_with_reserved`).
  - **Key Invariants / Acceptance Criteria:**
    - `non-desktop` connectors are never materialized as desktop outputs or exposed via `zwlr_output_manager_v1`.
    - Desktop CRTC allocation (`reconcile_outputs_inner`, `enable_output`, `handle_pending_output_config`) never steals a CRTC in `state.leased_crtcs_for_node(node)`.
    - `plan_lease_crtc_assignment` rejects empty requests, duplicate connector handles, unknown/desktop/disconnected connectors, and unsatisfiable CRTC conflicts; succeeds with backtracking on multi-connector requests.
    - Unit tests in `crates/leaf/src/backend/udev/drm/connector.rs` cover `non-desktop` partitioning, EDID description formatting, connector hotplug diffing, and CRTC reservation across desktop + leased CRTCs.
    - `just presubmit` passes cleanly with zero dead-code or clippy warnings.
  - **Verification Tier:** Tier 1 (Pure Host Logic)
  - **Suggested Worktree Name:** `.worktrees/drm-lease-connectors`

- [ ] **Batch 2: `wp_drm_lease_v1` Protocol Handler, `udev` Lifecycle Integration, Tests & Docs Closeout**
  - **Scope & Primary Files:**
    - `crates/leaf/src/handlers/drm_lease.rs`, `crates/leaf/src/handlers/mod.rs`, `crates/leaf/src/state/mod.rs`, `crates/leaf/src/handlers/session_lock.rs`:
      - Add per-node DRM lease tracking on `LeafState`: `drm_lease_nodes: HashMap<DrmNode, DrmLeaseNodeEntry>` (holding `DrmLeaseState`, `advertised_connectors: HashSet<connector::Handle>`, `active_leases: Vec<DrmLease>`, `suspended: bool`, `disabled: bool`), `drm_session_paused: bool`, and `drm_lease_backend: Option<Rc<RefCell<DrmManager>>>`.
      - Back `LeafState::leased_crtcs_for_node(node)` directly from `drm_lease_nodes.get(&node)`'s `active_leases`.
      - Implement `DrmLeaseHandler` for `LeafState` (dispatched via existing `smithay::delegate_dispatch2!(LeafState)`):
        - `drm_lease_state`: returns `&mut entry.state` (never removed on unplug).
        - `lease_request`: rejects if `is_session_locked()`, `drm_session_paused`, node disabled/suspended, request empty/duplicate, any connector not currently advertised or already leased; synchronously borrows `DrmManager` (`try_borrow()`) to plan CRTCs (`plan_lease_crtc_assignment`) and build `DrmLeaseBuilder` with CRTCs, connectors, and claimed planes via `gpu.drm.planes(&crtc)` + `gpu.drm.claim_plane(...)` (claiming the first claimable primary plane from `planes.primary` — rejecting if none is available — and optionally claiming `planes.cursor` if available).
        - `new_active_lease`: stores `lease` in `entry.active_leases` and logs grant.
        - `lease_destroyed`: removes matching `DrmLease` from `entry.active_leases` (releasing `PlaneClaim`s and CRTCs); if `entry.suspended`, immediately calls `entry.state.suspend()` to prevent Smithay's `remove_lease -> resume_internal` from silently re-advertising connectors while locked/paused.
      - Wire `SessionLockHandler::lock` / `unlock` to revoke active leases + suspend on lock, and run the 3-step reconcile/resume on unlock (only when `!drm_session_paused`).
    - `crates/leaf/src/backend/udev/mod.rs` & `crates/leaf/src/backend/udev/drm/mod.rs`:
      - Wrap `drm_manager` in `Rc<RefCell<DrmManager>>` in `run_udev` and attach to `LeafState` (ensuring no borrow is held across `display.dispatch_clients(&mut state)`).
      - `add_device`: initialize `DrmLeaseState::new_with_filter` (`!ClientState::is_client_sandboxed(client)`), gracefully log and continue on failure, respect current `is_session_locked() || drm_session_paused` state, and advertise initial `non-desktop` connectors if active.
      - `device_changed`: reconcile `non-desktop` connectors — drop active leases referencing removed connectors and `withdraw_connector`; if not suspended, `add_connector` for newly added `non-desktop` connectors.
      - `remove_device`: **before** `device_fd.try_into()` / `session.close(fd)`, drop all active `DrmLease`s for `node`, call `withdraw_connector` for all advertised + leased connectors on `node` (draining `DrmLeaseState::active_leases`), call `disable_global::<LeafState>()`, and mark `entry.disabled = true`.
      - `pause(&mut self, state: &mut LeafState)` / `activate(&mut self, state: &mut LeafState)`: set `drm_session_paused = true`, drop active leases, and suspend all non-disabled nodes on `PauseSession`; on `ActivateSession`, set `drm_session_paused = false`, rescan connectors, and if `!state.is_session_locked()`, run the 3-step `withdraw -> resume -> add` reconciliation.
    - Tests & Docs Closeout:
      - Unit tests covering lease state lifecycle invariants (duplicate connector rejection, already-leased connector rejection, session-lock / pause rejection, connector-disconnect revocation, disabled-node preservation, 3-step suspend/resume ordering).
      - Headless Wayland integration test in `crates/leaf/tests/` probing for an accessible `/dev/dri/cardN` (skipping cleanly when none is accessible in container CI) to verify `wp_drm_lease_device_v1` global advertisement and `SecurityContext` filtering.
      - Update `book/src/reference/protocols.md` (move `wp_drm_lease_v1` to Implemented), `docs/testing/README.md` (add to protocol matrix & remove from Backlog), and `docs/roadmap.md` (remove completed VR DRM Leasing item from `## Backlog`).
  - **Key Invariants / Acceptance Criteria:**
    - `DrmLeaseState` is never removed from `LeafState`'s map after `remove_device` (no panic on late client disconnect).
    - All `DrmLease` handles and `DrmLeaseState::active_leases` for a removed device are drained *before* `session.close(fd)`.
    - `withdraw_connector` is always paired with dropping matching `DrmLease` handles so kernel leases are revoked and clients receive `finished()`.
    - No duplicate connector advertisements or silent re-advertisements occur across lock/unlock, VT pause/resume, or hotplug cycles.
    - `DrmManager` `RefCell` is never borrowed across `display.dispatch_clients(&mut state)` (zero `BorrowMutError` panic risk).
    - `just presubmit` passes; handoff includes a concrete Tier 3 bare-metal VR headset / DRM smoke-test checklist.
  - **Verification Tier:** Tier 3 (Bare-Metal TTY / Hardware Gate)
  - **Suggested Worktree Name:** `.worktrees/drm-lease-protocol`
