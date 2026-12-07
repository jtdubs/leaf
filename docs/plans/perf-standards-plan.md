# Performance, Latency & Standards Compliance Remediation Plan

Operational execution plan derived from [perf-standards-audit.md](perf-standards-audit.md).

Batches are ordered so all **Tier 1/2** batches land first with full automated verification, leaving the **Tier 3 (Hardware Gate)** DRM/VBlank batch last for real-hardware verification before landing.

---

- [x] **Batch 1: Layout Cache & Zero-Alloc Core/Input Hot Paths**
  - **Findings**: `I-H1`, `I-H2`, `I-H3`, `I-M1`, `I-M2`, `I-M3`, `I-M4`, `R-M4` (plus trivial same-function low items if clean: `ext_workspace` skip on same-workspace `FocusChanged`, `ipc_events` capacity reuse)
  - **Scope & Primary Files**:
    - `crates/leaf-core`: `src/state/mod.rs` (monotonic `layout_generation: u64` bumped on all layout-affecting mutations), `src/layout.rs`, `src/tree.rs`, `src/geometry.rs` (zero-alloc `for_each_split_child_rect`, O(1) `Node::is_leaf` for `single_leaf`, pre-sized `WorkspaceLayout` vecs), `src/command.rs` (combined H+V tiled resize action).
    - `crates/leaf`: `src/state/mod.rs` (`HashMap<MonitorId, WorkspaceLayout>` cache keyed by `(layout_generation, ...)`), `src/input/pointer/mod.rs`, `src/input/pointer/hit_test.rs`, `src/input/pointer/grab.rs`, `src/handlers/pointer_constraints.rs`, `src/handlers/compositor.rs`, `src/state/effects.rs`, `src/render/mod.rs`, `src/backend/udev/mod.rs`, `src/backend/udev/drm/mod.rs`.
  - **Key Invariants / Acceptance Criteria**:
    - `leaf-core` remains 100% pure (zero Smithay/IO deps).
    - `LeafState::cached_layout(monitor_id)` returns the exact same `WorkspaceLayout` as an uncached `layout::compute_layout(...)` for all state mutations (window add/remove/move/resize/fullscreen/monocle/float/swap, monitor workarea/scale/output changes, config reload, workspace switch). Verified by unit tests and `proptest` invariants.
    - `partition_split_children` / `for_each_split_child_rect` produces identical geometry to the previous implementation with zero intermediate `Vec` allocations.
    - `SplitDivider` / `ResizeTiled` quantizes to integer pixels and combines H+V resize into a single core action; `sync_surface_output` skips redundant work when `host_monitor` is unchanged.
    - `CompositorHandler::commit` uses O(1) `surface_to_window` and `layer_surface_to_monitor` lookups, gates `session_lock` commit on `is_session_locked()`, routes cursor commits to `request_cursor_redraw()`, and skips `sync_workarea`/`reevaluate_focus` when layer geometry/interactivity is unchanged.
    - `pointer_constraints` clamps confined pointer regions without cloning `RegionAttributes`.
    - Active popup counter short-circuits popup hit-test and render loops in O(1) when 0 popups exist; `has_occluded_or_unviewed_windows` gated behind dirty flag; `prune_stale_receptacles` gated on receptacle-mutating actions; per-frame render `Vec` allocations eliminated.
  - **Verification Tier**: Tier 1/2 (`just presubmit` including `proptest` invariants + headless `wayland-client` integration tests)
  - **Suggested Worktree Name**: `.worktrees/perf-batch-1-layout-cache`

- [x] **Batch 2: High-Impact Wayland & XWayland Standards Compliance**
  - **Findings**: `S-H1`, `S-H2`, `S-H3`, `S-H5`, `S-M6`
  - **Scope & Primary Files**:
    - `crates/leaf/src/handlers/xdg_shell.rs`, `crates/leaf/src/state/focus.rs`, `crates/leaf/src/input/pointer/mod.rs`, `crates/leaf/src/handlers/session_lock.rs` (`xdg_popup` grab stack `Vec<PopupSurface>`, `serial` validation in `grab()`, `dismiss_popup_grabs()` sending `popup_done` top-to-bottom on outside click, session lock, workspace switch, or parent unmap).
    - `crates/leaf/src/state/outputs.rs`, `crates/leaf/src/handlers/compositor.rs`, `crates/leaf/src/handlers/seat.rs`, `crates/leaf/src/state/mod.rs` (`with_surface_tree_downward` + `PopupManager::popups_for_surface` in `sync_surface_output()`, `new_fractional_scale()` root/popup monitor resolution, client cursor surface output/scale sync, `CompositorState::new_v6` + `send_surface_state`).
    - `crates/leaf/src/input/pointer/mod.rs` (`handle_pointer_axis`: distinguish `Some(0.0)` vs `None` so `axis_stop` is not emitted for unaffected axes on `AxisSource::Finger`).
    - `crates/leaf/src/handlers/xwayland.rs` (`XwmHandler::active_window_request` gated on `!is_session_locked()`).
  - **Key Invariants / Acceptance Criteria**:
    - Headless `wayland-client` integration tests verify:
      - Nested `xdg_popup` grab stack dismisses top-to-bottom with `popup_done` on outside click, session lock, and workspace switch; invalid grab serials are rejected.
      - Subsurfaces, `xdg_popup`s, and client cursor surfaces receive `wl_surface.enter`/`leave`, `wp_fractional_scale_v1::preferred_scale`, and `wl_surface::preferred_buffer_scale`/`preferred_buffer_transform` (`wl_compositor` v6).
      - Vertical `AxisSource::Finger` scroll events do not emit `axis_stop(Horizontal)`, while explicit `Some(0.0)` finger-lift does emit `axis_stop`.
    - Unit/integration test verifies `active_window_request` focuses window / switches workspace and is blocked when session is locked.
  - **Verification Tier**: Tier 2 (`just presubmit` + headless `wayland-client` integration tests)
  - **Suggested Worktree Name**: `.worktrees/perf-batch-2-wayland-standards`

- [x] **Batch 3: Screencopy & Remaining Protocol Compliance Polish**
  - **Findings**: `S-H4`, `R-M5`, `S-M1`, `S-M2`, `S-M3`, `S-M4`, `S-M5`, `S-M7`
  - **Scope & Primary Files**:
    - `crates/leaf/src/handlers/screencopy.rs` (capture in untransformed physical `mode.size` with output `Transform`, transform `CaptureOutputRegion` logical rects into physical buffer coordinates, cache `GlesRenderbuffer` + `OutputDamageTracker` per `(MonitorId, size)` while active, advertise `Xbgr8888`/`Abgr8888` to avoid CPU swizzle).
    - `crates/leaf/src/state/mod.rs`, `crates/leaf/src/handlers/xdg_shell.rs`, `crates/leaf/src/state/effects.rs` (`XdgShellState::new_with_capabilities([WmCapabilities::Fullscreen])`, floating `move_request`/`resize_request`, `unmaximize_request` configure, floating `min_size`/`max_size` clamping).
    - `crates/leaf/src/handlers/layer_shell.rs`, `crates/leaf/src/state/focus.rs` (`BufferCommit::Removed` unmap handling, cross-monitor `Exclusive` keyboard interactivity preferring focused monitor).
    - `crates/leaf/src/handlers/desktop_protocols.rs` (`xdg_activation_v1` token age/serial validation).
    - `crates/leaf/src/handlers/pointer_constraints.rs` (live `set_region` immediate pointer re-clamp).
    - `crates/leaf/src/handlers/ext_workspace.rs` (multi-monitor `Active` state + stable immutable workspace `id`).
  - **Key Invariants / Acceptance Criteria**:
    - Offscreen `GlesRenderer` pixel-assertion test verifies `zwlr_screencopy_manager_v1` output on rotated (90°/180°/270°) outputs captures in physical `mode.size` without double-rotation and transforms `CaptureOutputRegion` correctly, reusing cached renderbuffer across consecutive captures.
    - Headless `wayland-client` integration tests verify: `wm_capabilities` advertises only `Fullscreen`, floating `min_size`/`max_size` clamping, `unmaximize_request` sends configure, `layer_shell` null-buffer unmap + cross-monitor `Exclusive` focus, `xdg_activation_v1` stale/invalid token rejection, `pointer_constraints` live `set_region` re-clamp, and `ext_workspace_v1` multi-monitor `Active` + immutable `id`.
  - **Verification Tier**: Tier 2 (`just presubmit` + headless `wayland-client` + offscreen pixel-assertion render tests)
  - **Suggested Worktree Name**: `.worktrees/perf-batch-3-screencopy-polish`

- [ ] **Batch 4: Direct Scanout, VBlank Pacing & `wp_presentation`**
  - **Findings**: `R-H1`, `R-H2`, `R-H3`, `R-H4`, `R-M1`, `R-M2`, `R-M3`
  - **Scope & Primary Files**:
    - `crates/leaf/src/backend/udev/drm/mod.rs`, `crates/leaf/src/backend/udev/surface.rs`, `crates/leaf/src/backend/udev/mod.rs` (`Xrgb8888`/`Xbgr8888` first in `SUPPORTED_COLOR_FORMATS`, `ALLOW_PRIMARY_PLANE_SCANOUT_ANY`, opaque black `clear_color` during direct-scanout-eligible fullscreen, VBlank-timed `send_output_frame_callbacks` + `flush_x11_coalesced_configures`, eliminate phantom extra VBlank render pass via `redraw_requested` clearing, `wp_presentation` via Smithay `PresentationState` + `DrmEventMetadata`, `render_result.needs_sync()` wait guard, consecutive-failure resilience for HW cursor & VRR).
    - `crates/leaf/src/render/mod.rs`, `crates/leaf/src/render/frame_callbacks.rs`, `crates/leaf/src/handlers/compositor.rs` (omit `Top`/`Bottom`/`Background` layers and their frame callbacks during unoccluded fullscreen, 1 Hz occluded/unviewed fallback frame tick, skip `redraw_requested` for commits on windows occluded by fullscreen or monocle).
  - **Key Invariants / Acceptance Criteria**:
    - Offscreen render tests verify unoccluded fullscreen omits `Top`/`Bottom`/`Background` layers and uses black clear color when direct-scanout-eligible; occluded layer/window commits do not schedule redraws or receive 60 Hz frame callbacks.
    - Unit/headless tests verify `wp_presentation` global binds and feedback lifecycle, VBlank state machine does not schedule phantom double renders, and HW cursor / VRR tolerate single transient errors.
    - **Hardware Verification Gate (Tier 3)**: Must be validated on real hardware (NVIDIA desktop and/or HiDPI laptop TTY) before advancing `main`.
  - **Verification Tier**: Tier 3 (Bare-Metal TTY / Hardware Gate)
  - **Suggested Worktree Name**: `.worktrees/perf-batch-4-drm-scanout-vblank`
