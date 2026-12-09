# Work Plan: DRM, Wayland Client & Input Polish (Niri-Derived Groups 1 & 2)

Operational plan to port the remaining 14 zero-new-dependency real-world DRM/GPU, Wayland client, session-lock, and input polish fixes identified from `~/dev/niri`.

All batches preserve `AGENTS.md` non-negotiables (`leaf-core` 100% pure, zero-Smithay `leafctl`, no backwards-compatibility shims, atomic config reload).

---

- [x] **Batch 1: DRM, Multi-GPU, Atomic Gamma LUT, VBlank Throttle & Session Hygiene**
  - **Scope & Primary Files**:
    - `crates/leaf-config/src/schema.rs`, `crates/leaf-config/src/parser/blocks.rs` (opt-in `general.skip-cursor-only-updates-during-vrr`)
    - `crates/leaf/src/backend/udev/drm/mod.rs`
    - `crates/leaf/src/backend/udev/drm/multigpu.rs`
    - `crates/leaf/src/backend/udev/surface.rs`
    - `crates/leaf/src/backend/udev/mod.rs`
    - `crates/leaf/src/config_reload.rs`
    - `crates/leaf/src/input/mod.rs`
    - `book/src/reference/configuration.md`
  - **Items**:
    1. **Cross-GPU secondary scanout tranche `Modifier::Linear` + `dmabuf.set_node()`**: In `build_dmabuf_feedback_spec` (`crates/leaf/src/backend/udev/drm/multigpu.rs`), filter secondary scanout tranche formats to `fmt.modifier == Modifier::Linear` whenever `sec_rn != primary_render_node` (preventing hybrid AMD iGPU+dGPU tiled scanout corruption; update existing unit test `dmabuf_feedback_tranches_always_use_render_node_dev_id_never_card_node` to assert tiled formats are stripped on cross-GPU secondary scanout tranches). In `process_dmabuf_imports` (`crates/leaf/src/backend/udev/drm/mod.rs`), call `dmabuf.set_node(*rn)` on successful import to avoid redundant GPU probing.
    2. **Reset `HDR_OUTPUT_METADATA` and `Colorspace` on connect & VT resume**: Add a helper resetting connector `HDR_OUTPUT_METADATA` (to `0`) and `Colorspace` (to `"Default"`) in `enable_output` and `activate` (VT resume), guarding atomic commit with `if gpu.drm.is_atomic()` (or `set_property` fallback on legacy DRM) so switching VTs from an HDR session (Gamescope/KDE) into SDR `leaf` doesn't leave displays washed out.
    3. **Force `use_vrr(false)` when `!vrr_capable` + opt-in `general.skip-cursor-only-updates-during-vrr`**: Call `let _ = compositor.use_vrr(false);` in `enable_output` even when `!vrr_capable` (guards against kernel DRM state reset leaving `VRR_ENABLED=1`). Add opt-in `skip_cursor_only_updates_during_vrr: bool` (KDL: `skip-cursor-only-updates-during-vrr`, default `false`) on `GeneralConfig` (`crates/leaf-config/src/schema.rs` + `parser/blocks.rs`, documented in `book/src/reference/configuration.md`) and pass `FrameFlags::SKIP_CURSOR_ONLY_UPDATES` in `compute_frame_flags()` when enabled and VRR is active.
    4. **Atomic `GAMMA_LUT` property support + reset stale gamma on connect**: Add a `GammaMode` per DRM surface preferring atomic `GAMMA_LUT`/`GAMMA_LUT_SIZE` property blobs with fallback to legacy `set_gamma`. Because `drm 0.14`'s `create_property_blob<T>` requires `T: Sized`, add a small safe wrapper around `libc::ioctl(fd, DRM_IOCTL_MODE_CREATEPROPBLOB, ...)` with `#[repr(C)] struct DrmColorLut { red: u16, green: u16, blue: u16, reserved: u16 }` (and use `gpu.drm.destroy_property_blob(blob_id)` cleanly on update/teardown). Reset gamma to identity/linear on `enable_output` so stale night-light LUTs don't persist across sessions.
    5. **`VBlankThrottle` timer for early/spurious VBlanks**: Track `last_vblank` and an optional `calloop::RegistrationToken` per `DrmOutputSurface`. When `DrmEvent::VBlank` arrives with `elapsed < refresh_period / 2`, defer delivery via a calloop `Timer` emitting `UdevLoopEvent::DeferredVBlank { node, crtc, metadata }` (which skips re-throttling so it cannot loop). Cancel/clear any pending throttle timer token on `pause()`, DPMS Off (`reconcile_output_power`), `disable_output()`, and device removal.
    6. **Defer `UdevEvent::Removed` while `!session_active`**: Mirror `pending_added_devices` in `crates/leaf/src/backend/udev/mod.rs` with `pending_removed_devices: Vec<DrmNode>`:
       - On `UdevEvent::Removed` while `!session_active`: drop any matching entry from `pending_added_devices` and record `node` in `pending_removed_devices` (deduplicated).
       - On `UdevEvent::Added` while `!session_active`: cancel any matching entry in `pending_removed_devices` (or process removals before additions).
       - On `ActivateSession`: drain `pending_removed_devices` **before** `drm_manager.activate(&mut state)` (so `activate()` never touches a removed device), then drain `pending_added_devices`.
    7. **Systemd user env cleanup on exit + detach spawned child stdio**: In `stop_session_target()` (`crates/leaf/src/config_reload.rs`), run `systemctl --user unset-environment WAYLAND_DISPLAY DISPLAY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE LEAF_SOCKET`. In `spawn_command_in_dir()` (`crates/leaf/src/input/mod.rs`), detach stdio (`stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())`) and `env_remove("NOTIFY_SOCKET")`.
  - **Key Invariants / Acceptance Criteria**:
    - Unit tests for:
      - Cross-GPU linear-only scanout tranche filtering (`sec_rn != primary_render_node` vs same-GPU).
      - `VBlankThrottle` delay calculation (sub-half-period defers to `refresh / 2 - elapsed`; normal period fires immediately; zero/unknown refresh doesn't panic).
      - Atomic `DrmColorLut` identity/ramp conversion helper (verifying 16-bit ramp packing and zero-size safety).
      - KDL config parsing & default for `general { skip-cursor-only-updates-during-vrr #true }`.
    - `cargo fmt --all && just presubmit` passes cleanly with zero warnings.
    - Tier 3 bare-metal smoke checklist included.
  - **Verification Tier**: Tier 3 (Bare-Metal TTY / Hardware Gate)
  - **Suggested Worktree Name**: `.worktrees/drm-session-polish`

- [ ] **Batch 2: Wayland Client, Session-Lock & Input Polish**
  - **Scope & Primary Files**:
    - `crates/leaf-config/src/schema.rs`, `crates/leaf-config/src/parser/blocks.rs`, `crates/leaf-config/src/validate.rs`
    - `crates/leaf/src/handlers/session_lock.rs`
    - `crates/leaf/src/handlers/seat.rs`
    - `crates/leaf/src/handlers/layer_shell.rs`
    - `crates/leaf/src/handlers/compositor.rs`
    - `crates/leaf/src/input/gestures.rs`
    - `crates/leaf/src/backend/udev/input.rs`
    - `crates/leaf/src/backend/udev/mod.rs`
    - `crates/leaf/tests/`
    - `book/src/reference/configuration.md`
  - **Items**:
    1. **Session unlock resets idle notifier + wakes DPMS**: In `SessionLockHandler::unlock` (`crates/leaf/src/handlers/session_lock.rs`), call `self.notify_idle_activity()` and wake any DPMS-off outputs via `self.set_output_power(&name, true)` so unlocking via PAM/fingerprint or near an idle timeout never leaves monitors off or immediately re-locks.
    2. **DnD drop activates target window or focuses target output**: In `DndGrabHandler::dropped` (`crates/leaf/src/handlers/seat.rs`), guard against `!self.is_session_locked()`: when `validated` is `true` and `target` (`DndTarget::Pointer` / `DndTarget::Touch`) resolves via `root_surface_of` → `surface_to_window` to a window, focus that window; otherwise focus the monitor at `location` (fixing Firefox tab tear-off onto another monitor and dropping files into unfocused windows).
    3. **Newly mapped `OnDemand` layer surfaces receive initial keyboard focus**: Track `has_committed_buffer: bool` on `LayerSurfaceMeta` (`crates/leaf/src/handlers/layer_shell.rs`, cleared on null-buffer unmap). On the first non-null buffer commit (`!was_mapped && buffer_commit == BufferCommit::Attached`) of a `KeyboardInteractivity::OnDemand` layer surface (when `!self.is_session_locked()`), set `focus_arbiter.on_demand_layer_surface = Some(surface.clone())` (which still yields to any `Exclusive` layer surface) and update keyboard focus.
    4. **Floating toplevel `wl_surface.offset` (`buffer_delta`) on commit**: In `crates/leaf/src/handlers/compositor.rs`, unconditionally check `self.surface_to_window.get(&surface_id)` for mapped floating non-fullscreen toplevels (so it still runs even when `self.has_active_popups()` is true!), consume `SurfaceAttributes::buffer_delta`, and dispatch existing `CoreAction::MoveFloating { window_id, dx, dy }` (zero `leaf-core` changes needed).
    5. **Unaccelerated touchpad swipe gesture deltas**: Update `handle_gesture_swipe_update_raw` (`crates/leaf/src/input/gestures.rs`) to accept both `delta` (accelerated, forwarded to Wayland clients via `pointer.gesture_swipe_update(...)`) and `delta_unaccelerated` (accumulated in `state.gestures.active_swipe`). Extract `dx_unaccelerated()` / `dy_unaccelerated()` from `libinput::event::gesture::GestureEventCoordinates` in `crates/leaf/src/backend/udev/mod.rs` (falling back to `event.delta()` on generic/test backends).
    6. **Touchpad/device `SendEventsMode` (`off`, `disabled-on-external-mouse`) & `calibration-matrix`**: Add `off: bool` and `calibration_matrix: Option<[f32; 6]>` to `TouchpadConfig`, `PointerConfig`, `TrackpointConfig`, `TouchConfig`, `TabletConfig`, `DeviceInputOverrides`, and `EffectiveDeviceConfig`, plus `disabled_on_external_mouse: bool` on `TouchpadConfig` & `DeviceInputOverrides` (with validation rejecting non-finite calibration matrix entries). In `crates/leaf/src/backend/udev/input.rs`, wire `config_send_events_set_mode` and `config_calibration_set_matrix` in `apply_device_settings` AND ensure `on_device_added` / `apply_input_config` invoke `apply_device_settings` for `Touch` and `TabletTool` devices (not only `Pointer`). Document in `book/src/reference/configuration.md`.
  - **Key Invariants / Acceptance Criteria**:
    - Headless integration & unit tests verifying:
      - Session unlock triggers idle activity notification and wakes DPMS-off outputs.
      - DnD drop focuses validated target window or target output under drop location (and no-ops when locked).
      - Newly mapped `OnDemand` layer surface receives initial keyboard focus on first buffer commit, does not re-steal focus on subsequent frame commits, and still yields to `Exclusive` layer surfaces.
      - Floating toplevel `wl_surface.offset` shifts `floating_rect` by `(dx, dy)` (even while a popup is active) without affecting tiled windows.
      - Unaccelerated swipe deltas drive `ActiveSwipe` threshold while accelerated deltas reach the Wayland client.
      - KDL config parsing & validation for `off`, `disabled-on-external-mouse`, and `calibration-matrix` (accepting 6 finite floats, rejecting wrong-length/non-finite matrices).
    - `cargo fmt --all && just presubmit` passes cleanly with zero warnings.
  - **Verification Tier**: Tier 2 & Tier 3
  - **Suggested Worktree Name**: `.worktrees/wayland-input-polish`
