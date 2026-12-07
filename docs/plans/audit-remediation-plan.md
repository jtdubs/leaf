# Post-Phase 5–7 Audit Remediation Plan

Operational work plan to remediate all `P1` (12), `P2` (24), and `P3` (16) findings from the post-Phase 5–7 full codebase audit (baseline `573a40a3749b`).

---

## Batches

- [x] **Batch 1: Pure Core Hardening & Invariants**
  - **Scope & Primary Files**:
    - `crates/leaf-core/src/tree_ops.rs`
    - `crates/leaf-core/src/focus.rs`
    - `crates/leaf-core/src/layers.rs`
    - `crates/leaf-core/src/state.rs`
    - `crates/leaf-core/src/workspace.rs`
    - `crates/leaf-core/src/layout_template.rs`
    - `crates/leaf-core/src/geometry.rs`
    - `crates/leaf-core/src/invariants.rs`
    - `crates/leaf-core/tests/dispatch_and_lifecycle.rs`, `crates/leaf-core/tests/interaction_model.rs`, `crates/leaf-core/tests/proptest_invariants.rs`
  - **Fixes & Key Invariants**:
    1. **P1 (`SetSplitDividers` overflow/OOB panic)**: Replace `update.divider_index + 1 >= children.len()` in `validate_split_divider` and `apply_split_divider_validated` with `checked_add(1)` so `usize::MAX` returns an error instead of panicking.
    2. **P1 (Stale modal state)**: Clear `ws.navigation_depth`, `ws.visual_anchor`, and `ws.resize_edge` in `focus_window_in_workspace`, `focus_tiled_layer`, `focus_cycle_tiled`, `toggle_window_floating`, `move_leaf_in_direction` (receptacle branch), and `reposition_node`. Clear `ws.visual_anchor` in `rotate_subtree` / `flip_subtree` when `va.parent` is in `subtree`. Add checks in `invariants.rs` asserting `navigation_depth.is_none()` when `root.is_none()` or `focused_target` is `Floating(_)`/`None`, and `resize_edge.is_none()` when `focused_target.is_none()`.
    3. **P2 (`move_mark_to_focused` fullscreen & focus history)**: Route focus update after normalization through `set_focus_target` (or `maybe_exit_fullscreen_for_focus` + `push_focus_history`) so moving a marked node onto a workspace with active fullscreen obeys `docs/bsp-model.md`.
    4. **P2 (`restore_layout` GC'd workspace event)**: Guard `CoreIpcEvent::WorkspaceChanged` emission with `self.workspaces.contains_key(ws_id)`.
    5. **P2 (`directional_distance` 4K tie-break inversion)**: Return lexicographic tuple `(perp_overlap == 0, primary_gap, perp_dist)` so perpendicular overlap strictly outranks non-overlap at all resolutions.
    6. **P2 (`PointerFocusWindow` no-op chatter)**: Return `false` from `focus_window_in_workspace` when `focused_target`, floating z-order, fullscreen, and `focus_history` are already unchanged.
    7. **P2 (Explicit `Close` on hidden scratchpad window)**: Handle `Some(NodeSelector::Window(wid))` directly in `CoreAction::Close` by checking `self.windows.contains_key(wid)` regardless of `win.workspace`.
    8. **P3s**: Scope `emit_workspace_switch_effects` to `focused_monitor` (+ swapped monitor if any); use `saturating_sub(1) / 2` in `Rect::inset_clamped`; add `MAX_TEMPLATE_DEPTH = 64` in `validate_tree_template`; add `tree::count_window_leaves` helper for `leaf-ipc`; expand `proptest_invariants.rs` with `RestoreLayout`, `WorkspacePreferredOutputUpdated`, `WindowMetaUpdated`, and fullscreen/floating-rect one-shot rules.
  - **Acceptance Criteria**: All new unit tests and expanded `proptest` suite pass; `leaf-core` stays 100% pure; `just presubmit` green.
  - **Verification Tier**: `Tier 1: Host`
  - **Suggested Worktree Name**: `.worktrees/audit-b1-core`

- [x] **Batch 2: IPC, Config Validation & Reload Hardening**
  - **Scope & Primary Files**:
    - `crates/leaf/src/ipc/server.rs`, `crates/leaf/src/ipc/mod.rs`
    - `crates/leaf-ipc/src/snapshot.rs`
    - `crates/leaf-config/src/schema.rs`, `crates/leaf-config/src/validate.rs`, `crates/leaf-config/src/parser/mod.rs`, `crates/leaf-config/src/parser/blocks.rs`
    - `crates/leaf/src/config_reload.rs`, `crates/leaf/src/input/keybinds.rs`
    - `crates/leaf-config/tests/config_parsing.rs`, `crates/leaf/tests/e2e_phase1.rs`, `crates/leaf/tests/headless_wayland.rs`
  - **Fixes & Key Invariants**:
    1. **P1 (IPC subscriber `EPOLLHUP` busy-loop & slot leak)**: Forward `readiness.error` from `register_client` into `handle_client_event`; on `readiness.error`, remove `client_id` from `server.clients` and return `PostAction::Remove` (preserving half-closed `SHUT_WR` subscribers). Add regression test verifying closed subscriber is immediately cleaned up without spinning.
    2. **P2 (Keysym validation & atomic keymap compile)**: In `leaf-config`, validate keysym syntax (non-empty ASCII `[A-Za-z0-9_]` / no whitespace) and normalize keysym identity case-insensitively during duplicate-chord detection (keeping `leaf-config`/`leafctl` Smithay-free without a partial allowlist that would reject valid XKB keysyms). Add fallible `CompiledKeymap::try_compile` (using `xkb::keysym_from_name`) and run it in `config_reload::apply_config` **before step 0 (`keyboard.set_xkb_config`)** so invalid keysyms fail reload atomically without mutating live XKB state; update `KeybindEngine::new`/startup callers in lockstep.
    3. **P2 (Exponential `include` DAG / file-size DoS)**: Cap total includes (`MAX_TOTAL_INCLUDES = 256`) in `ParseCtx` and verify regular file + bounded size (`MAX_CONFIG_FILE_BYTES = 4 MiB`) via `fs::metadata` before reading. Reject relative `include`s when `base_dir` is `None` (in-memory parse).
    4. **P2 (`output_mirror_overrides` on reload)**: Clear `state.output_mirror_overrides` (or entries whose declarative `mirror` changed) in `apply_config` before setting `state.output_config_dirty = true`.
    5. **P3s**: Only call `keyboard.set_xkb_config` when XKB layout/variant/model/options actually changed (not on `repeat-rate`/`repeat-delay`/`numlock`-only edits); reject whitespace-only `ws.output` in `validate_config`; call `expect_no_args` on parameterless block headers in `blocks.rs`; use zero-allocation `tree::count_window_leaves` in `snapshot_workspaces`; verify `/tmp/leaf-<uid>` fallback directory ownership (`symlink_metadata` + `geteuid` + `0o700`) in `ipc/mod.rs`.
  - **Acceptance Criteria**: Unit & integration tests cover subscriber disconnect cleanup (while preserving `SHUT_WR` half-close), invalid keysym rejection in `leafctl validate` and atomic reload, diamond `include` DAG cap, `output_mirror_overrides` reload reconciliation, and non-XKB keyboard reload; `leaf-config`/`leaf-ipc`/`leafctl` remain Smithay-free; `just presubmit` green.
  - **Verification Tier**: `Tier 2: Headless/Nested Wayland`
  - **Suggested Worktree Name**: `.worktrees/audit-b2-ipc-config`

- [x] **Batch 3: Input, Grabs, Virtual Input & IME Hardening**
  - **Scope & Primary Files**:
    - `crates/leaf/src/backend/udev/mod.rs`, `crates/leaf/src/backend/udev/input.rs`, `crates/leaf/src/backend/winit.rs`
    - `crates/leaf/src/input/keybinds.rs`, `crates/leaf/src/input/pointer/mod.rs`, `crates/leaf/src/input/pointer/grab.rs`, `crates/leaf/src/input/pointer/hit_test.rs`, `crates/leaf/src/input/tablet.rs`
    - `crates/leaf/src/handlers/shortcuts_inhibit.rs`, `crates/leaf/src/handlers/virtual_input.rs`, `crates/leaf/src/handlers/input_method.rs`, `crates/leaf/src/handlers/pointer_constraints.rs`
    - `crates/leaf/tests/headless_input.rs`, `crates/leaf/tests/virtual_input.rs`, `crates/leaf/tests/headless_wayland.rs`
  - **Fixes & Key Invariants**:
    1. **P1 (`PauseSession` & `winit` `Focus(false)` stuck modifiers/grabs)**: On `SessionEvent::PauseSession` and `WinitEvent::Focus(false)`, call `keyboard.release_source(&mut state, KeyboardSource::MAIN)`, `state.reset_interaction_mode()`, `state.gestures.reset()`, cancel/unset touch grabs, and unset active seat pointer grabs + clear `state.dnd_icon`.
    2. **P1 (`shortcuts_inhibit` modal trap & escape hatch)**: Reset interaction mode when activating an inhibitor (or defer activation while `is_modal_active()`), gate `pointer/mod.rs` modal interception on `!is_shortcuts_inhibited`, and add an uninhibitable compositor escape chord (`Super+Shift+Escape`, remapped via `apply_nested_mod` in nested mode, checked before `is_shortcuts_inhibited`) that deactivates the active inhibitor and resets modal state.
    3. **P1 (Virtual pointer disconnect leaks held buttons/grabs)**: Track pressed buttons per `VirtualPointerDevice` and synthesize `ButtonState::Released` through `pointer::handle_pointer_button_raw` on `InputEvent::DeviceRemoved`.
    4. **P2 (IME popup hit-testing & subsurface offsets)**: Add an `ime_popups` hit-test pass in `hit_test_with_layout` above workspace windows (`window_id: None, is_popup: true`); accumulate `SubsurfaceCachedState::location` offsets in `parent_geometry` and `resolve_ime_popup_placement`.
    5. **P2 (Active pointer-constraint & scroll-axis hot paths)**: Merge double `with_pointer_constraint` locks in `active_constraint`, skip `surface_geometry_in_global` when `Locked`, and combine visibility+rect lookup; avoid per-tick `String` allocation / config scan in `handle_pointer_axis` via cached `scroll_factor`.
    6. **P2 (Non-grab button release during active grab)**: In `handle_pointer_button_raw`, only return early when `button == active.button || was_suppressed`; otherwise forward the release to the client.
    7. **P2 (Virtual keyboard `saved_seat_keymap` leak & lock-screen mutation)**: Only store `saved_seat_keymap` after `set_keymap_from_keymap_file` succeeds; gate custom keymap activation and raw `Modifiers` overrides while `is_session_locked()`.
    8. **P3s**: Reset `libinput` `tap` to `device.config_tap_default_enabled()` when `cfg.tap` is `None`; skip `focus_follows_mouse` and divider hover cursor overrides while `pointer.is_grabbed()`; deactivate pointer constraints/grabs on tablet proximity/tip; memoize `last_drag_rect` in `PointerGrab::MarqueeSelect`; replace the 4 `xkb().lock().unwrap()` calls in `virtual_input.rs` and `keybinds.rs` with `.unwrap_or_else(PoisonError::into_inner)`.
  - **Acceptance Criteria**: Headless integration tests verify virtual-pointer disconnect button release, `shortcuts_inhibit` modal reset & escape chord, IME popup hit-test + subsurface offset, non-grab button release during grab, and virtual-keyboard lock-screen gating; `just presubmit` green.
  - **Verification Tier**: `Tier 2: Headless/Nested Wayland` *(note: `udev/mod.rs` and `udev/input.rs` changes also noted for Tier 3 VT-switch/touchpad smoke checklist)*
  - **Suggested Worktree Name**: `.worktrees/audit-b3-input-grabs`

- [x] **Batch 4: Protocol Handler Spec & Lifecycle Hardening**
  - **Scope & Primary Files**:
    - `crates/leaf/src/handlers/ext_workspace.rs`
    - `crates/leaf/src/handlers/desktop_protocols.rs`
    - `crates/leaf/src/handlers/xdg_shell.rs`
    - `crates/leaf/src/handlers/xwayland.rs`
    - `crates/leaf/src/handlers/image_capture.rs`
    - `crates/leaf/src/handlers/output_management/mod.rs`, `crates/leaf/src/handlers/output_management/config.rs`
    - `crates/leaf/src/handlers/screencopy.rs`, `crates/leaf/src/handlers/output_power.rs`
    - `crates/leaf/src/backend/udev/drm/output_mgmt.rs`
    - `crates/leaf/tests/headless_wayland.rs`, `crates/leaf/tests/gpu_capture.rs`, `crates/leaf/tests/xwayland.rs`
  - **Fixes & Key Invariants**:
    1. **P2 (`ext_workspace` destroy tombstone)**: Change `ManagerInstance::workspaces` to `HashMap<WorkspaceId, Option<(ExtWorkspaceHandleV1, WorkspaceSnapshot)>>` (matching `foreign_toplevel.rs`) so client-destroyed handles are not re-announced while the workspace remains active.
    2. **P2 (`xdg_activation` token pruning)**: Prune expired tokens in `XdgActivationHandler::token_created` as well as `request_activation` (plus a reasonable cap on live tokens).
    3. **P2 (`xdg_shell` no-op/rejected fullscreen configure)**: Emit `surface.send_configure()` whenever `fullscreen_request` / `unfullscreen_request` is a no-op, rejected (e.g., hidden scratchpad), or blocked while session-locked.
    4. **P2 (`image_capture` DMA-BUF format/modifier constraints)**: Validate `dmabuf.format()` against advertised constraints before `renderer.bind` and emit `CaptureFailureReason::BufferConstraints` (`fail_constraints`) on mismatch.
    5. **P3s**: Implement `Dispatch::destroyed` cleanup in `output_management/config.rs`, `screencopy.rs`, `ext_workspace.rs`, `output_power.rs`, and `output_management/mod.rs`, and skip dead `!req.config.is_alive()` in `handle_pending_output_config`; call `dismiss_popup_grabs()` and `pointer::set_compositor_cursor` in XWayland `move_request`/`resize_request`; ignore `xdg_shell`/`xwayland` fullscreen mutations while `is_session_locked()`.
  - **Acceptance Criteria**: Headless tests verify `ext_workspace` destroy tombstone, `xdg_activation` expiration pruning on creation, `xdg_shell` no-op & locked fullscreen configure replies, `image_capture` constraints failure, and `Dispatch::destroyed` cleanup; `just presubmit` green.
  - **Verification Tier**: `Tier 2: Headless/Nested Wayland`
  - **Suggested Worktree Name**: `.worktrees/audit-b4-protocols`

- [x] **Batch 5: Session-Lock Cursor & Frame-Pacing Hardening**
  - **Scope & Primary Files**:
    - `crates/leaf/src/render/cursor.rs`
    - `crates/leaf/src/render/frame_callbacks.rs`
    - `crates/leaf/src/backend/udev/mod.rs`, `crates/leaf/src/backend/udev/surface.rs`, `crates/leaf/src/backend/winit.rs`
    - `crates/leaf/src/state/mod.rs`, `crates/leaf/src/handlers/compositor.rs`
    - `crates/leaf/tests/offscreen_render.rs`, `crates/leaf/tests/gaming_pacing.rs`, `crates/leaf/tests/headless_wayland.rs`
  - **Fixes & Key Invariants**:
    1. **P1 (Session-lock unlocked client cursor surface leak)**: When `state.is_session_locked()`, only render (`push_cursor_elements`) and signal (`send_output_frame_callbacks`, `signal_output_commit_barriers`) `CursorImageStatus::Surface(surface)` if its Wayland client matches the active lock client (and never in `LockedClientDied`); otherwise fall back to `CursorIcon::Default`.
    2. **P2 (1 Hz fallback frame/FIFO timer while session-locked)**: Return `true` in `has_occluded_or_unviewed_windows` when `state.is_session_locked() && !state.mapped_windows.is_empty()` and include `state.is_session_locked()` in `run_udev`'s `last_fallback_check` cache key.
    3. **P2 (`OutputScanoutState::from_layout` DnD & IME occlusion)**: Add `has_ime_popup` and `has_dnd_icon` to `OutputScanoutState` and require both `false` in `is_unoccluded_fullscreen()`.
    4. **P3s**: Gate `next_commit_timer_deadline` behind a `has_pending_commit_timers: Cell<bool>` flag on `LeafState` (armed inside `CompositorHandler::new_surface`'s `add_pre_commit_hook` by checking `CommitTimerStateUserData` / `CommitTimerBarrierStateUserData` so it fires before Smithay's `CommitTimingManagerState` blocks `commit()`, and cleared when `next_commit_timer_deadline` returns `None`); walk `PopupManager::popups_for_surface(layer.wl_surface())` in `signal_output_commit_barriers`, `signal_expired_commit_timers`, `signal_fallback_commit_barriers`, and `next_commit_timer_deadline`.
  - **Acceptance Criteria**: Offscreen pixel test verifies an unlocked client's custom cursor surface is suppressed (not rendered and not signaled) during `Locked` and `LockedClientDied`; unit/headless tests verify `has_occluded_or_unviewed_windows` while locked, `OutputScanoutState` DnD/IME occlusion, and layer-popup FIFO/commit-timing barriers; `just presubmit` green.
  - **Verification Tier**: `Tier 2: Headless/Nested Wayland`
  - **Suggested Worktree Name**: `.worktrees/audit-b5-render-pacing`

- [x] **Batch 6: DRM Gamma, Mirroring & Multi-GPU Capture Hardening**
  - **Scope & Primary Files**:
    - `crates/leaf/src/backend/udev/mod.rs`
    - `crates/leaf/src/backend/udev/drm/mod.rs`
    - `crates/leaf/src/backend/udev/surface.rs`
    - `crates/leaf/src/render/mod.rs`
    - `crates/leaf/src/state/mod.rs`
    - `crates/leaf/tests/offscreen_render.rs`, `crates/leaf/tests/gpu_capture.rs`
  - **Fixes & Key Invariants**:
    1. **P1 (`reconcile_gamma` ordering)**: Move `drm_manager.reconcile_gamma(&mut state)` in `run_udev` to run *after* `drm_manager.flush_redraws(&mut state, elapsed)`, and remove the eager `self.reconcile_gamma(state)` call in `DrmManager::activate` (keeping `mark_active_luts_dirty()`).
    2. **P1 (Mirror rendering efficiency, damage gating & retry)**:
       - Persist per-mirror offscreen `Dmabuf` (or persistent `GlesTexture` via `MultiTexture::from_native_texture` for same-GPU) + `OutputDamageTracker` in a dedicated `mirror_cache: Option<MirrorRenderCache>` field on `DrmOutputSurface` (keeping `OutputSurfaceRole`'s derives clean, reallocated only when source size/scale changes) to eliminate per-frame BO allocation, `age=0` full redraws, and redundant same-GPU CPU `sync.wait()`.
       - Only enqueue mirror CRTCs into `mirror_redraw_pending` when the source's `render_and_queue` rendered non-empty damage or when session-lock state transitions.
       - Return a retry signal from `render_and_queue_mirror` on `TemporaryFailure`/`ContextLost` so `render_crtc` re-inserts `(node, crtc)` into `mirror_redraw_pending`.
    3. **P1 (Multi-GPU `zwlr_screencopy` & `zwlr_export_dmabuf`)**: Render `zwlr_screencopy` and `zwlr_export_dmabuf` on `self.primary_render_node` (matching `ext_image_copy_capture_v1`) using the primary allocator.
    4. **P2 (`drm_syncobj_state` on GPU hotplug)**: When `self.primary_gpu` changes in `add_device`/`remove_device`, call `DrmSyncobjState::update_device(&mut state, fd)` if `state.drm_syncobj_state` is `Some` and the new primary supports `supports_syncobj_eventfd(&fd)`, initialize it via `init_drm_syncobj_global` if it was `None`, or remove the global via `let g = old.into_global(); state.display_handle.remove_global::<LeafState>(g);` if the new primary lacks `syncobj_eventfd` (or all GPUs are removed).
    5. **P3**: Only call `allocator_for_render_node` in `render_crtc` when the target surface is `OutputSurfaceRole::Mirror`.
  - **Acceptance Criteria**: Unit & offscreen render tests verify persistent mirror rendering / damage tracking and `OutputSurfaceRole::Mirror` retry logic; `just presubmit` green; concrete Tier 3 bare-metal hardware smoke-test checklist included in handoff.
  - **Verification Tier**: `Tier 3: Bare-Metal TTY / Hardware Gate`
  - **Suggested Worktree Name**: `.worktrees/audit-b6-drm-mirror`

- [ ] **Batch 7: Packaging, Test Coverage & Documentation Sync**
  - **Scope & Primary Files**:
    - `LICENSE` (new root MIT license file)
    - `packaging/fedora/leaf.spec`, `packaging/aur/PKGBUILD`, `.github/workflows/release.yml`
    - `crates/leaf/tests/common/mod.rs`, `crates/leaf/tests/xwayland.rs`, `crates/leaf/tests/offscreen_render.rs`, `crates/leaf/tests/gpu_capture.rs`, `crates/leaf/tests/gaming_pacing.rs`
    - `crates/leafctl/tests/cli_integration.rs`
    - `crates/leaf-config/tests/fixtures/full-config.kdl`
    - `CHANGELOG.md`, `docs/architecture.md`, `docs/config-and-ipc.md`, `docs/man/leaf-config.5`, `docs/roadmap.md`, `docs/README.md`, `README.md`
  - **Fixes & Key Invariants**:
    1. **P1 (Fedora RPM `systemd-rpm-macros`)**: Add `BuildRequires: systemd-rpm-macros` to `packaging/fedora/leaf.spec`.
    2. **P1 (Root MIT `LICENSE`)**: Add root MIT `LICENSE` file; remove `if [[ -f LICENSE ]]` guard in `packaging/aur/PKGBUILD`; add `%license LICENSE` in `packaging/fedora/leaf.spec`; include `LICENSE` in release tarball in `.github/workflows/release.yml`.
    3. **P2 (Eliminate silent EGL pass & deduplicate offscreen helpers)**: Extract `create_offscreen_renderer` (software-first + panic on failure) and RGBA image/pixel assertion helpers into `crates/leaf/tests/common/mod.rs` and use them in `xwayland.rs`, `offscreen_render.rs`, and `gpu_capture.rs`.
    4. **P2 (Phase 7 test gaps)**: Add `wl_subsurface` async tearing hint and `Overlay`-layer occluded-fullscreen tests to `gaming_pacing.rs`; add non-GBM guard-path tests for `process_pending_export_dmabufs` (session-lock cancellation, missing-output cancellation, `overlay_cursor` grouping) and remove unused fields in `gpu_capture.rs`; add `output mirror`, `input switch-layout`, and `query inputs` tests to `crates/leafctl/tests/cli_integration.rs`.
    5. **P2/P3 (`CHANGELOG.md`, `full-config.kdl`, docs & release workflow sync)**: Update `CHANGELOG.md` `[Unreleased]` for Phases 6–7; add Phase 6–7 blocks to `full-config.kdl`; fix `docs/architecture.md` (`ShellAction::OutputMirror`, Phase 5/6 nesting, 6 Phase 7 `wp_security_context_v1` globals), `docs/man/leaf-config.5` & `docs/config-and-ipc.md` & `README.md` (`"none"` xwayland scale alias, reload/session-lock lists), `docs/roadmap.md` (`"button-areas"`), and `docs/README.md` (`latched Layout mode`); cross-check `PKGBUILD`/`flake.nix`/`leaf.spec` versions and `.deb` contents in `.github/workflows/release.yml`.
  - **Acceptance Criteria**: `just presubmit` green; `leafctl validate --config crates/leaf-config/tests/fixtures/full-config.kdl` passes; no silent EGL skips remain.
  - **Verification Tier**: `Tier 2: Headless/Nested Wayland`
  - **Suggested Worktree Name**: `.worktrees/audit-b7-pkg-tests-docs`
