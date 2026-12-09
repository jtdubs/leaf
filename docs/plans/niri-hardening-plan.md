# Work Plan: Hardware, Protocol & Input Hardening (Niri-Derived)

Operational plan to port 18 high-value real-world hardware, Wayland client, and input/session workarounds identified from `~/dev/niri` plus the `org_kde_kwin_server_decoration_manager` protocol into `leaf`.

All batches preserve `AGENTS.md` non-negotiables (`leaf-core` 100% pure, zero-Smithay `leafctl`, no backwards-compatibility shims, atomic config reload).

---

- [x] **Batch 1: DRM / GPU / NVIDIA Backend Hardening & VRAM Profile**
  - **Scope & Primary Files**:
    - `crates/leaf/src/backend/udev/drm/mod.rs`
    - `crates/leaf/src/backend/udev/mod.rs`
    - `crates/leaf/src/backend/udev/surface.rs`
    - `contrib/nvidia/50-limit-free-buffer-pool-in-leaf.json`
    - `book/src/guides/hardware.md`, `book/src/guides/troubleshooting.md`
    - `crates/leaf/Cargo.toml` (`[package.metadata.deb]`), `packaging/aur/PKGBUILD`, `packaging/fedora/leaf.spec`, `Justfile`
  - **Items**:
    1. **`DrmGpu` drop order (Smithay #1102) + `libseat` FD cleanup**: Reorder `DrmGpu` fields so `surfaces`, `allocator`, and `exporter` are declared *before* `gbm` and `drm` (with a `// SAFETY:` comment explaining Rust field drop order). In `remove_device`, pass `&mut LibSeatSession` and follow this exact sequence so `Arc::try_unwrap` succeeds: capture `let device_fd = gpu.drm.device_fd().device_fd();` → drain surfaces → `self.gpus.as_mut().remove_node(&rn); let _ = self.gpus.devices();` → `drop(gpu);` → `reelect_primary_gpu` + `state.reconcile_drm_syncobj_device(...)` → *then* `if let Ok(fd) = device_fd.try_into() { let _ = session.close(fd); }`.
    2. **High-priority EGL context**: Switch `GbmGlesBackend::default()` to `GbmGlesBackend::with_context_priority(ContextPriority::High)` in both `DrmManager::new` and `recover_from_context_lost`.
    3. **Reset buffer ages on `queue_frame` `TemporaryFailure`**: Call `self.compositor.reset_buffer_ages()` in both primary and mirror `SwapBuffersError::TemporaryFailure` arms in `crates/leaf/src/backend/udev/surface.rs` so `EBUSY` / VT-switch retries don't drop frames due to empty damage.
    4. **Intel CCS modifier filtering + universal `Modifier::Invalid` fallback**: Filter Intel CCS modifiers by matching raw `u64::from(modifier)` kernel `fourcc_mod_code(INTEL, ...)` constants (covering `Y_TILED_CCS`, `Yf_TILED_CCS`, `Y_TILED_GEN12_RC_CCS`, `Y_TILED_GEN12_MC_CCS`, `Y_TILED_GEN12_RC_CCS_CC`, `4_TILED_DG2_RC_CCS`, `4_TILED_DG2_MC_CCS`, `4_TILED_DG2_RC_CCS_CC`, `4_TILED_MTL_RC_CCS`, `4_TILED_MTL_MC_CCS`, `4_TILED_MTL_RC_CCS_CC`, `4_TILED_LNL_CCS`, `4_TILED_BMG_CCS` — since `drm-fourcc 2.2.0` deserializes newer variants as `Modifier::Unrecognized(u64)`). In both `enable_output` and `recover_from_context_lost`, preserve the existing `is_renderless_prime` linear fallback and chain a universal `Modifier::Invalid` retry after it.
    5. **Reject software EGL renderers**: Check `egl_device.is_software()` in `init_egl_render_node` and return `Err(...)` so DisplayLink/`evdi`/`udl`/`simpledrm` (`llvmpipe`) devices fall back to `SecondaryRenderlessPrime` instead of `SecondaryMultiGpu`.
    6. **NVIDIA VRAM retention profile (`GLVidHeapReuseRatio = 0`)**: Add `contrib/nvidia/50-limit-free-buffer-pool-in-leaf.json` matching `procname: "leaf"` with `GLVidHeapReuseRatio: 0`, document it in `book/src/guides/hardware.md` / `troubleshooting.md`, and install it to `/etc/nvidia/nvidia-application-profiles-rc.d/` (or document/bundle appropriately in `crates/leaf/Cargo.toml`, `PKGBUILD`, `leaf.spec`, `Justfile`).
  - **Key Invariants / Acceptance Criteria**:
    - Unit tests for Intel CCS modifier filtering (both named `drm-fourcc` variants and `Modifier::Unrecognized(u64)` newer Gen12/DG2/MTL/LNL/BMG CCS codes, verifying non-CCS modifiers are preserved) and `Modifier::Invalid` fallback format construction.
    - `DrmGpu` drop order documented with `// SAFETY:` comment.
    - `cargo fmt --all && just presubmit` passes with zero warnings.
    - Tier 3 bare-metal smoke checklist included (NVIDIA RTX 4070 Ti VRAM/load + VT switch + Intel HiDPI multi-monitor).
  - **Verification Tier**: Tier 3 (Bare-Metal TTY / Hardware Gate)
  - **Suggested Worktree Name**: `.worktrees/drm-gpu-hardening`

- [x] **Batch 2: KDE Server Decoration Protocol & Wayland Client Compatibility Quirks**
  - **Scope & Primary Files**:
    - `crates/leaf/src/state/mod.rs`
    - `crates/leaf/src/handlers/xdg_shell.rs`
    - `crates/leaf/src/handlers/compositor.rs`
    - `book/src/reference/protocols.md`
    - Headless integration tests (`crates/leaf/tests/`)
  - **Items**:
    1. **`org_kde_kwin_server_decoration_manager` (`KdeDecorationState`)**: Register Smithay's `KdeDecorationState::new::<LeafState>(&display_handle, Mode::Server)` on `LeafState` and implement `KdeDecorationHandler` in `crates/leaf/src/handlers/xdg_shell.rs` (note: pinned Smithay uses `Dispatch2`/`GlobalDispatch2`, already covered by `smithay::delegate_dispatch2!(LeafState);`; in `new_decoration` call `decoration.mode(Mode::Server)` and handle `request_mode` cleanly). Document it in `book/src/reference/protocols.md`.
    2. **GTK DnD `xdg_toplevel.move` bug (`GNOME/gtk#7113`)**: Guard `validate_interactive_floating_grab` in `crates/leaf/src/handlers/xdg_shell.rs` with `|| state.dnd_grab_active` so spurious `xdg_toplevel.move` requests during an active DnD grab cannot hijack the pointer.
    3. **`xdg-decoration-v1` SDL2 hidden-window bug & required `configure`**: In `request_mode` and `unset_mode` (`crates/leaf/src/handlers/xdg_shell.rs`), honor explicit `request_mode(mode)` (keeping `ServerSide` as default in `new_decoration`/`unset_mode`) and call `toplevel.send_configure()` (not `send_pending_configure()`) whenever `is_initial_configure_sent()` is true.
    4. **Cursor surface `wl_surface.offset` (`buffer_delta`) hotspot**: On root cursor surface commits in `crates/leaf/src/handlers/compositor.rs`, consume `SurfaceAttributes::buffer_delta` and update `CursorImageSurfaceData::hotspot -= buffer_delta`.
    5. **Reactive `xdg_popup` (`positioner.reactive`)**: In `reposition_request`, store `state.positioner = positioner;` inside `surface.with_pending_state(...)` (since Smithay only sets it in `new_popup`). Add `update_reactive_popups` in `crates/leaf/src/handlers/xdg_shell.rs` (iterating `PopupManager::popups_for_surface` for `positioner.reactive == true`, re-unconstraining, and calling `send_pending_configure()`) and invoke it on parent toplevel resize/move and commit.
    6. **GTK fixed-size dialogs (`min_size == max_size` between Stage-1 and Stage-2)**: At Stage-2 first buffer commit (before `sync_floating_committed_size` and `CoreEvent::WindowActivated`), re-extract `WindowMeta`, emit `CoreEvent::WindowMetaUpdated`, and if the window is currently tiled (`!win.floating`) and now qualifies as fixed-size/`WindowType::Dialog` (without an explicit `floating = Some(false)` user window rule), apply `CoreAction::ToggleFloating { target: Some(NodeSelector::Window(win_id)) }` so `leaf-core` detaches it from the tiling tree, reflows siblings, and sends a floating configure before activation.
  - **Key Invariants / Acceptance Criteria**:
    - Headless `wayland-client` integration tests verifying:
      - `org_kde_kwin_server_decoration_manager` binds and advertises `Server` default mode.
      - `xdg_decoration` `set_mode`/`unset_mode` after initial configure always emits a `configure` event, and explicit `ClientSide` request is honored.
      - Cursor surface `wl_surface.offset` updates `CursorImageSurfaceData::hotspot`.
      - Reactive `xdg_popup` receives a new configure when its parent toplevel resizes (including after `reposition_request`).
      - Fixed-size toplevel setting `min_size == max_size` after Stage-1 empty commit maps as floating on Stage-2 buffer commit (while respecting an explicit `floating #false` window rule).
      - Floating `xdg_toplevel.move` is rejected when `dnd_grab_active` is true.
    - `cargo fmt --all && just presubmit` passes cleanly.
  - **Verification Tier**: Tier 2 (Headless & Nested Wayland)
  - **Suggested Worktree Name**: `.worktrees/wayland-client-quirks`

- [ ] **Batch 3: Input, Keybindings & Process/Session Hardening**
  - **Scope & Primary Files**:
    - `crates/leaf/src/handlers/seat.rs`
    - `crates/leaf/src/backend/udev/input.rs`
    - `crates/leaf/src/backend/udev/mod.rs`
    - `crates/leaf/src/backend/winit.rs`
    - `crates/leaf/src/input/keybinds.rs`
    - `crates/leaf/src/input/pointer/mod.rs`
    - `crates/leaf/src/input/touch.rs`
    - `crates/leaf/src/input/tablet.rs`
    - `crates/leaf/src/main.rs`
    - `crates/leaf/src/state/mod.rs`
    - `crates/leaf/tests/headless_input.rs`
  - **Items**:
    1. **Hardware keyboard LED syncing**: Store `pub current_led_state: LedState` and `pub pending_led_sync: bool` on `LeafState`, implement `SeatHandler::led_state_changed` in `crates/leaf/src/handlers/seat.rs` to update them, drain `pending_led_sync` in `crates/leaf/src/backend/udev/mod.rs`'s event loop into `device_tracker.update_keyboard_leds(state.current_led_state)`, and apply `state.current_led_state` on `DeviceAdded` for `DeviceCapability::Keyboard`.
    2. **Non-Latin / multi-layout keybinding fallback (`raw_ascii`)**: In `crates/leaf/src/input/keybinds.rs`, reuse pinned Smithay's `KeysymHandle::raw_latin_sym_or_raw_current_sym()` when matching keybindings so alphabetic/symbol bindings keep working when switched to Cyrillic/Greek/Arabic/Hebrew layouts.
    3. **Raise `libwayland-server` default client buffer size to `1 MiB`**: Dynamically resolve `wl_display_set_default_max_buffer_size` via `libc::dlopen(ptr::null(), RTLD_NOLOAD)` + `libc::dlsym` (graceful no-op on libwayland < 1.23) and invoke it with `display.backend().handle().display_ptr()` and `1024 * 1024` right after `Display::new()` in `udev` and `winit` backends.
    4. **Raise `RLIMIT_NOFILE` at startup & restore in `pre_exec`**: Raise soft `RLIMIT_NOFILE` to `rlim_max` early in `crates/leaf/src/main.rs` (storing original `rlimit` in a process-global `OnceLock`/`AtomicU64` safe for async-signal-safe `pre_exec`) and restore it inside `reset_child_signals` (`crates/leaf/src/state/mod.rs`) before `exec` of spawned children.
    5. **Suspend `libinput` at startup if `!session.is_active()`**: Immediately call `libinput_context.suspend()` after `udev_assign_seat` in `crates/leaf/src/backend/udev/mod.rs` when `!session.is_active()`.
    6. **Forward `wl_pointer::axis_relative_direction` + `v120` scroll detent accumulation**: Pass `event.relative_direction(...)` onto `AxisFrame` in `handle_pointer_axis_raw` (updating the 3 call sites in `crates/leaf/tests/headless_input.rs` in lockstep), and add a `ScrollTracker` (120-unit wheel detent threshold / finger threshold, reset on modal mode exit, `floating_modifier` release, or direction reversal) gating modal `FocusParent`/`FocusChild` scroll actions.
    7. **Output `Transform` for touch & tablet coordinates + tablet physical aspect ratio**: Apply `output.current_transform()` in `map_touch_position` (`touch.rs`) and `map_tablet_position` (`tablet.rs`). Record `tablet_sizes: HashMap<String, (f64, f64)>` on `LeafState` (populated in `LibinputDeviceTracker::on_device_added`/`on_device_removed` for `DeviceCapability::TabletTool` keyed by `device.sysname()`) and use it in `map_tablet_position` (looked up via `event.device().id()`) to preserve tablet physical aspect ratio.
  - **Key Invariants / Acceptance Criteria**:
    - Unit tests for:
      - Multi-layout non-Latin keybinding fallback (e.g. `us,ru` XKB layout matching `Mod4+h` while Russian layout is active).
      - `ScrollTracker` `v120` accumulation (hi-res wheel steps `15 * 8 = 120` firing once, direction reversal reset, mode-exit / modifier-release reset).
      - Touch & tablet coordinate mapping across all `Transform` variants (`Normal`, `_90`, `_180`, `_270`, flipped) and tablet aspect-ratio preservation.
      - `RLIMIT_NOFILE` save/raise/restore helper.
    - `cargo fmt --all && just presubmit` passes cleanly.
    - Tier 3 bare-metal smoke checklist included (physical Caps/Num Lock LEDs, hi-res scroll wheel, multi-layout XKB, high-polling-rate mouse).
  - **Verification Tier**: Tier 2 & Tier 3
  - **Suggested Worktree Name**: `.worktrees/input-session-hardening`
