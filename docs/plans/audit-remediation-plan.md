# Post-Roadmap Audit Remediation Plan

Operational work plan addressing the findings from the post-roadmap architecture, correctness, performance, security, test coverage, and documentation audit (baseline `cargo llvm-cov`: **72.82% lines**, **75.47% functions**).

---

## Execution Order

Batches 1–5 deliver surgical correctness, performance, and security fixes first (minimizing rebase noise). Batch 6 performs pure structural decomposition once behavior is stabilized. Batch 7 consolidates test harnesses, closes `llvm-cov` blind spots, and brings `docs/*.md` and `README.md` into alignment.

---

## Batches

- [x] **Batch 1: Pure Core Correctness, Invariants & O(N) Hot Paths (`leaf-core`)**
  - **Scope & Primary Files**:
    - `crates/leaf-core/src/tree.rs`, `tree_ops.rs`, `focus.rs`, `state.rs`, `geometry.rs`, `workspace.rs`, `rules.rs`
    - `crates/leaf-core/tests/proptest_invariants.rs`
  - **Key Invariants / Acceptance Criteria**:
    - Unify slice/target repair (`focused_target`, `preselect`, `mark`, `visual_anchor`) behind a single `State::repair_workspace_targets(ws_id, TargetOp)` helper; fix missing `ws.preselect` repair in `insert_node_at_target` orthogonal slice branch and missing `self.mark` repair in `wrap_slice_into_split`.
    - Handle 0-child `Split` nodes in `normalize_step` Pass 1; fix `derived_monocle_window` fallback to scan for first `Active` leaf; guard `move_mark_to_focused` source-workspace focus repair with shared `needs_focus_repair`.
    - Emit `ConfigureWindow { activated: false }` and `RequestRedraw` for previously focused monitors on `FocusMonitor`, `PointerFocusWindow`, and `MonitorRemoved` fallback.
    - Eliminate O(N²) hot-path traversals/allocations: maintain O(1) `window_nodes: SecondaryMap<WindowId, NodeId>` for `find_window_node`, compute leaf rects in a single O(N) pass for `find_tiled_neighbor_for_target` / `find_biggest_other_leaf`, walk parent pointers in `node_rect_in_tree`, and compute post-order leaf counts in `balance_split_subtree`.
    - Use saturating / widened `i64` arithmetic in `Rect::{center, inset_sides_clamped, union}` and `directional_distance`; remove `focused.unwrap()` in `focus_cardinal` and avoid double `check_invariants()` calls in `debug_assert!`.
    - Strengthen `State::check_invariants()` (`workspace_order` bijection, `last_workspace_by_output` validity, `Active`-only `focus_history`), add regression test for orthogonal `OpenReceptacle` with `Preselect(Slice)`, and expand `proptest_invariants.rs` with explicit `NodeSelector`, `MoveFloating`, `SetFloatingRect`, and `target_receptacle` ops.
  - **Verification Tier**: Tier 1: Host (`just presubmit`).
  - **Suggested Worktree Name**: `.worktrees/audit-batch1-core`

- [x] **Batch 2: Input 1000 Hz Hot Path, Grab Robustness & Keymap Compilation**
  - **Scope & Primary Files**:
    - `crates/leaf/src/input/pointer.rs`, `crates/leaf/src/input/keybinds.rs`, `crates/leaf/src/input/mod.rs`
    - `crates/leaf/src/handlers/pointer_constraints.rs`, `crates/leaf/src/state.rs`
    - `crates/leaf/tests/headless_input.rs`
  - **Key Invariants / Acceptance Criteria**:
    - Short-circuit `pointer_constraints::active_constraint` and `sync_pointer_constraint` on `with_pointer_constraint(...).is_some()` *before* calling `surface_geometry_in_global()` / `compute_layout()`; avoid firing `compute_layout()` on every post-commit when no constraint is attached.
    - Compute `(monitor_id, WorkspaceLayout, HitTestResult)` once per pointer motion event and once per button press, passing them into `update_hover_cursor` / divider / click-to-focus instead of recomputing 2–5×; avoid heap `Vec<Rect>` in `clamp_pointer_to_outputs_from` and avoid collecting popups when empty.
    - Guard `handle_pointer_motion_relative` / `handle_pointer_motion_at` against non-finite (`NaN`/`Inf`) deltas/locations and use `saturating_sub` in `normalized_drag_rect`; use `discrete.round() as i32` for `v120` scroll and `.get(monitor_id)?` in `hit_test`.
    - Track initiating `button: u32` on active `PointerGrab`; swallow concurrent `ButtonState::Pressed` events while grabbed and finish grab only on matching button release (preventing `interactive_resize_active` leaks and stuck client buttons).
    - Skip redundant `apply_core_action` calls in `ResizeFloating`, `SplitDivider`, and `ResizeTiled` when rounded `Rect` / clamped `ratio` is unchanged; frame-coalesce `ManagedWindow::X11` configures during `interactive_resize_active`.
    - Guard `apply_cursor_position_hint` against active compositor grabs (`state.pointer.grab.is_some()`).
    - Pre-compile `CompiledKeymap` in `KeybindEngine` on startup and config reload (eliminating per-keypress `xkb::keysym_from_name` FFI and linear scan).
    - Replace per-child `"leaf-reaper"` OS threads in `spawn_command_in_dir` with a `calloop` `SIGCHLD` non-blocking reaper (or double-fork/signal handling).
    - Add headless input tests for mid-grab secondary button press (no `interactive_resize_active` leak), `NaN` delta immunity, and compiled keymap reload.
  - **Verification Tier**: Tier 2: Headless/Nested Wayland (`just presubmit`).
  - **Suggested Worktree Name**: `.worktrees/audit-batch2-input`

- [ ] **Batch 3: Protocol Correctness, Lifecycle Cleanup & XWayland Hardening**
  - **Scope & Primary Files**:
    - `crates/leaf/src/state.rs`, `crates/leaf/src/handlers/compositor.rs`, `xdg_shell.rs`, `layer_shell.rs`, `screencopy.rs`, `xwayland.rs`, `output_management.rs`, `ext_workspace.rs`, `desktop_protocols.rs`
    - `crates/leaf/tests/headless_wayland.rs`, `crates/leaf/tests/offscreen_render.rs`
  - **Key Invariants / Acceptance Criteria**:
    - Validate focus/serial in `XdgShellHandler::grab` (sending `popup_done` if invalid), prune `!alive()` / invisible `popup_grab_surface` in `reevaluate_focus()`, and clear on parent window unmap.
    - Fix `CompositorHandler::commit` so commits on hidden/unviewed workspaces and while session-locked do not mark all outputs dirty.
    - Fix `zwlr_screencopy_frame_v1::CopyWithDamage` to wait for actual output damage rather than unconditionally inserting `redraw_requested`.
    - Walk `compositor::get_parent` to root surface in `LeafState::is_surface_visible` so `zwp_idle_inhibitor_v1` works for video subsurfaces.
    - Route `remove_output_keep_head` through `self.apply_core_event(CoreEvent::MonitorRemoved { monitor_id })` and invoke `screencopy::fail_pending_screencopies` and `pointer::cancel_grab_if_invalidated` (plus grab invalidation on `update_output_geometry`).
    - Deduplicate `ConfigureWindow` effects by `WindowId` on initial fullscreen `xdg_toplevel` instead of stripping all sibling configures.
    - Fix XWayland respawn race with explicit `XWaylandStatus` state machine; avoid `(0,0,1,1)` fallback and `u32 -> i32` wrap in `configure_request`; validate button state + deactivate pointer constraints in X11 `move_request`/`resize_request`; gate `XwmHandler::new_selection` on `!is_session_locked()`.
    - Prune dead handles in `output_management.rs` and `ext_workspace.rs`; gate `ext_workspace::sync_ext_workspaces` on workspace/monitor/focus changes rather than every `execute_effects`; replace mutex `.unwrap()`/`.expect()` in `layer_shell.rs` and `output_management.rs` with poison-safe handling.
    - Add integration tests for hidden-workspace commit isolation, `CopyWithDamage` idle non-busy-loop, subsurface `idle_inhibit`, `popup_grab` death recovery, and output-removal screencopy failure.
  - **Verification Tier**: Tier 2: Headless/Nested Wayland (`just presubmit`).
  - **Suggested Worktree Name**: `.worktrees/audit-batch3-protocols`

- [ ] **Batch 4: IPC Security, Framing Hardening & Atomic Config Reload**
  - **Scope & Primary Files**:
    - `crates/leaf/src/ipc/server.rs`, `crates/leaf/src/ipc/mod.rs`, `crates/leaf/src/config_reload.rs`, `crates/leaf/src/logging.rs`
    - `crates/leaf-config/src/validate.rs`, `schema.rs`, `parser.rs`
    - `crates/leaf-ipc/src/snapshot.rs`, `crates/leaf-core/src/state.rs`, `crates/leafctl/src/client.rs`, `cli.rs`
    - `crates/leaf/tests/e2e_phase1.rs`
  - **Key Invariants / Acceptance Criteria**:
    - Restrict IPC socket permissions to `0o600` (and `0o700` per-UID subdir if falling back from `XDG_RUNTIME_DIR`) + verify peer UID via `SO_PEERCRED` on accept; align fallback path with `leafctl`.
    - Enforce concurrent IPC client cap (`MAX_IPC_CLIENTS`), per-tick accept and request-line budgets, and outbound `queued_bytes`/`write_queue.len()` caps for *all* clients (not just subscribers).
    - Fix `O(N²)` `Vec::drain` line extraction with a `consumed` cursor; stop polling `Interest::READ` when `close_after_flush` is set; preserve subscribers on `shutdown(SHUT_WR)` half-close.
    - Skip JSON serialization in `broadcast_events` when no client subscribes to the event kind and share `Rc<[u8]>`; remove redundant full-monitor layout recomputation in `snapshot_tree` and filtered `snapshot_windows`.
    - Preserve `ConfigError::Syntax` line/column details in `format_config_error`; apply/validate XKB config before committing `state.config` so invalid XKB fails atomically without desync.
    - Validate regex patterns in `CoreAction::AddOneShotRule` (and `leafctl rule add`); add semantic validation in `leaf-config/src/validate.rs` for duplicate `workspace` blocks, duplicate `KeyChord`s per mode, and empty action string arguments.
    - Add default request timeout in `leafctl/src/client.rs::send_request`; rotate/truncate `leaf.log` on startup.
    - Add IPC tests covering `>1 MiB` overflow, invalid UTF-8, malformed JSON, pipelined request cap, and subscriber half-close, plus config reload failure rollback tests.
  - **Verification Tier**: Tier 2: Headless/Nested Wayland (`just presubmit`).
  - **Suggested Worktree Name**: `.worktrees/audit-batch4-ipc-config`

- [ ] **Batch 5: Rendering & DRM/Udev Hot Paths, HiDPI Borders & Backend Lifecycle**
  - **Scope & Primary Files**:
    - `crates/leaf/src/backend/udev/surface.rs`, `drm.rs`, `mod.rs`
    - `crates/leaf/src/backend/winit.rs`
    - `crates/leaf/src/render/mod.rs`, `geometry.rs`, `cursor.rs`
    - `crates/leaf/tests/offscreen_render.rs`
  - **Key Invariants / Acceptance Criteria**:
    - Remove synchronous `element.sync.wait()` on the main thread in `DrmOutputSurface::render_and_queue`; check `render_result.is_empty` before sync/queueing.
    - Eliminate unconditional 60 Hz idle wakeups: pass `None` to `event_loop.dispatch(None, &mut state)` in `run_udev` and `run_winit`, and arm `FallbackFrameTick` only when active sessions have occluded/unviewed/DPMS-off windows needing fallback frame callbacks.
    - Do not permanently latch `use_hardware_cursor = false` on generic `render_frame` errors (re-enable on VT `activate()` / `use_mode()`).
    - Clamp `frame_phys` right/bottom edges to `output_phys_bounds` before computing `border_phys`/`content_phys`/`border_strips()` so `1.5×` / `1.75×` fractional scaling preserves uniform physical border thickness on all 4 sides (verified by offscreen pixel test on `2256×1504 @ 1.5×`).
    - Compute `Option<Layout>` once per rendered frame (not 3×); return stack `[Option<Rectangle<i32, Physical>>; 4]` from `border_strips()`; eliminate redundant `Vec` copy in `assemble_output_elements_with_cursor` and per-frame `solid_elements.prune_stale()` scan.
    - Monitor-cull X11 override-redirect windows in both `push_override_redirect_elements` and `send_output_frame_callbacks`.
    - Handle `SwapBuffersError::TemporaryFailure` (re-request redraw) and `ContextLost` (reset compositor state/buffers); return explicit CRTC assignment plan from `can_assign_crtcs` so `enable_output` never rejects a validated topology; re-elect `primary_render_node` on GPU removal; disambiguate multi-GPU duplicate connector names; queue `UdevEvent::Added` while VT-paused and deactivate pointer constraints in `PauseSession`; skip `winit` `submit` on zero-damage frames; clear `output_config_dirty` in `activate()`; pre-resolve `index.theme` inheritance chain and use `Entry` API in `CursorThemeCache`.
    - Add unit tests in `drm.rs` for `can_assign_crtcs`, `select_free_crtc`, `compute_mode_refresh_mhz`, `find_matching_drm_mode`, and `map_drm_subpixel`.
  - **Verification Tier**: Tier 3: Bare-Metal TTY Hardware Gate *(user waived manual gate for this audit loop; verify thoroughly via Tier 1/2 + `drm.rs` unit tests + `offscreen_render` pixel tests)*.
  - **Suggested Worktree Name**: `.worktrees/audit-batch5-render-drm`

- [ ] **Batch 6: Structural Refactoring & Module Decomposition**
  - **Scope & Primary Files**:
    - `crates/leaf/src/input/pointer.rs` → `crates/leaf/src/input/pointer/{mod.rs, hit_test.rs, grab.rs, clamp.rs}`
    - `crates/leaf-config/src/parser.rs` → `crates/leaf-config/src/parser/{mod.rs, blocks.rs, actions.rs}`
    - `crates/leaf/src/state.rs` → `crates/leaf/src/state/{mod.rs, focus.rs, outputs.rs, effects.rs, layout_io.rs}` + unified `window_content_rect` and `cleanup_unmapped_window` helpers
    - `crates/leaf/src/handlers/output_management.rs` → `handlers/output_power.rs` + `handlers/output_management/{mod.rs, heads.rs, config.rs}`
    - `crates/leaf/src/render/mod.rs` → `render/{mod.rs, solid_cache.rs, frame_callbacks.rs}`
    - `crates/leaf/src/backend/udev/drm.rs` → `backend/udev/drm/{mod.rs, connector.rs, output_mgmt.rs}` + shared backend bootstrap helper in `backend/mod.rs`
    - `crates/leaf-core/src/state.rs` (extract `invariants.rs`)
  - **Key Invariants / Acceptance Criteria**:
    - Pure structural refactor with zero intentional behavior regressions; unify the 4 duplicated content-rect lookups (fixing the monocle/floating precedence mismatch in `pointer_constraints.rs`) and 4 duplicated window-unmap teardowns.
    - Deduplicate `parse_action_node` direction/zero-arg arms and `parse_theme` color parsing in `leaf-config`.
    - All existing tests pass unchanged under `just presubmit`.
  - **Verification Tier**: Tier 2: Headless/Nested Wayland (`just presubmit`).
  - **Suggested Worktree Name**: `.worktrees/audit-batch6-refactor`

- [ ] **Batch 7: Test Harness Consolidation, `llvm-cov` Coverage Gaps & Docs Alignment**
  - **Scope & Primary Files**:
    - `crates/leaf/tests/common/mod.rs` (shared `TestClient`, SHM, `MappedWindow`, IPC helpers) + split `headless_wayland.rs` by protocol domain
    - `crates/leaf-config/tests/config_parsing.rs`, `crates/leaf-ipc/src/lib.rs`, `crates/leafctl/tests/cli_integration.rs`
    - `crates/leaf/tests/xwayland.rs`, `headless_input.rs`, `offscreen_render.rs`
    - `README.md`, `AGENTS.md`, `docs/architecture.md`, `docs/config-and-ipc.md`, `docs/roadmap.md`, `docs/bsp-model.md`
  - **Key Invariants / Acceptance Criteria**:
    - Eliminate ~2.8k LOC of duplicated Wayland/SHM/IPC test harness boilerplate across `crates/leaf/tests/`; replace fragile fixed `thread::sleep()`s with bounded deadline polling and atomic temp-file writes.
    - Close major `llvm-cov` gaps: comprehensive `leaf-config` parser/validator negative tests (lifting `parser.rs` from 55% and `validate.rs` from 63%), `leaf-ipc` edge cases, `config_reload` edge cases, `screencopy` (`overlay_cursor`, invalid buffer rejection), `output_management` (`test_configuration`, stale serial), `leafctl` subcommands/formatters, and `xwayland` unit/integration tests where headless-testable.
    - Update `README.md`, `AGENTS.md`, `docs/architecture.md`, `docs/config-and-ipc.md`, `docs/roadmap.md`, and `docs/bsp-model.md` to accurately reflect implemented XWayland, quasi-mode/interaction-model, all 6 newer Wayland protocols, KDL schema options, and `leafctl` CLI flags.
    - Run `cargo llvm-cov --workspace --summary-only` to record post-remediation coverage improvement.
  - **Verification Tier**: Tier 2: Headless/Nested Wayland (`just presubmit`).
  - **Suggested Worktree Name**: `.worktrees/audit-batch7-tests-docs`
