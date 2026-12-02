# Phase 2 Work Plan: Native TTY / DRM Backend & Hardware Support

**Goal:** Boot `leaf` directly on bare metal on both target machines — desktop (NVIDIA RTX 4070 Ti, 4K `DP-1`/`DP-2` at `scale 2.0`) and HiDPI laptop (`eDP-1` at `scale 1.5`, touchpad, lid switch) — with tear/flicker-free explicit sync, per-output vblank scheduling, hardware/software cursor rendering, multi-monitor hotplug, VT switching, and crash-safe logging.

**Reference Docs:** [docs/roadmap.md](../roadmap.md), [docs/architecture.md](../architecture.md), [docs/config-and-ipc.md](../config-and-ipc.md).

---

## Batches

- [x] **Batch 1: Output Config Reconciliation, Switch/VT Input Wiring, & Crash-Safe Logging**
  - **Scope & Primary Files:**
    - `crates/leaf/src/logging.rs`: Initialize structured `tracing-subscriber` logging to both stderr (respecting `RUST_LOG`) and `$XDG_RUNTIME_DIR/leaf.log` (falling back gracefully if unset), plus a panic hook that writes the panic message + backtrace to `leaf.log` and invokes a registered TTY/session teardown callback so bare-metal crashes never fail silently or wedge the TTY.
    - `crates/leaf/src/backend/output_config.rs`: Pure output reconciliation helpers:
      - Match `leaf_config::OutputConfig` (`mode`, `scale`, `position`, `transform`, `enabled`) and runtime `output_enabled_overrides` (`OutputEnable`/`OutputDisable`) against discovered connector modes (`WxH@Hz` exact/closest refresh, `WxH` highest refresh, or connector preferred mode fallback).
      - Map `leaf_config::OutputTransform` to Smithay `Transform`.
      - Compute multi-monitor layout positions honoring explicit `position` coordinates and stacking unpositioned outputs left-to-right using logical sizes (`ceil(phys / scale)`).
      - Diff active output state against reloaded `Config.outputs` so removed `output` blocks revert cleanly to preferred/auto defaults.
    - `crates/leaf/src/state.rs` & `crates/leaf/src/config_reload.rs`:
      - Extend `LeafState::add_output` and `update_output_geometry` to accept refresh rate (`mHz`), `Transform`, and `PhysicalProperties`.
      - Add `pending_vt_switch: Option<i32>`, `output_config_dirty: bool`, and `input_config_dirty: bool` flags; mark dirty on `OutputEnable`/`OutputDisable` and `config_reload::apply_config`.
    - `crates/leaf/src/input/keybinds.rs` & `crates/leaf/src/input/mod.rs`:
      - Intercept `XF86Switch_VT_1..12` (`Ctrl+Alt+F1..F12`) in `keybinds.rs`, set `state.pending_vt_switch = Some(vt)`, and suppress the keycode (zero key-leak to clients).
      - Handle `InputEvent::SwitchToggle` (`Switch::Lid`, `SwitchState::On` / `Off`) in `input/mod.rs` by dispatching `config.switches.lid_close` / `config.switches.lid_open` through `dispatch_shell_action`.
      - Apply `config.input.keyboard.numlock` initial state on seat keyboard initialization/reload.
    - `crates/leaf/src/main.rs`: Initialize `logging`, add `--backend <auto|winit|drm>` CLI flag (auto-selecting `winit` when `WAYLAND_DISPLAY` or `DISPLAY` is set; returning a clear diagnostic for `drm` until Batch 2 wires it).
  - **Key Invariants / Acceptance Criteria:**
    - Unit tests in `output_config.rs` verify mode matching (exact Hz, closest Hz, preferred fallback), `OutputTransform` conversion, multi-monitor auto-positioning (including `eDP-1` at `scale 1.5` alongside 4K `DP-1` at `scale 2.0`), `output_enabled_overrides` precedence, and reload diffing when an `output` block is removed.
    - Headless tests verify `XF86Switch_VT_1..12` sets `pending_vt_switch` without leaking press/release to focused Wayland clients, and synthetic `Switch::Lid` toggle events dispatch `lid-close` / `lid-open` actions (updating `output_enabled_overrides` and `output_config_dirty`).
    - Logging/panic-hook unit test verifies panic formatting and log file creation in a temp runtime dir.
    - `just presubmit` and all existing Tier 2 headless/offscreen tests pass with zero regressions.
  - **Verification Tier:** `Tier 2: Headless/Nested Wayland`
  - **Suggested Worktree Name:** `.worktrees/phase2-output-input-logging`

- [x] **Batch 2: Native TTY Backend (`udev` / `libseat` / `drm` / `gbm` / `libinput`), Multi-Output Hotplug, & Per-Output VBlank Scheduling**
  - **Scope & Primary Files:**
    - `Cargo.toml`: Enable Smithay features `backend_drm`, `backend_gbm`, `backend_udev`, `backend_libinput`, `backend_session_libseat`, and `renderer_multi` (as needed for `GpuManager<GbmGlesBackend<GlesRenderer, DrmDeviceFd>>`).
    - `crates/leaf/src/backend/udev/` (`mod.rs`, `drm.rs`, `input.rs`, `surface.rs`):
      - **Session & VT lifecycle (`libseat`)**: Open `LibSeatSession`, register teardown callback with `logging`, handle `SessionEvent::PauseSession` (pause `libinput`, pause DRM devices, clear suppressed keys & active pointer grabs) and `SessionEvent::ActivateSession` (resume `libinput`, reset/resume DRM devices, schedule full redraw on all outputs), and execute `state.pending_vt_switch` via `session.change_vt(vt)`.
      - **`libinput` integration**: Attach `LibinputInputBackend` + `LibinputSessionInterface` to `calloop`, forward all events (including `SwitchToggle`) into `input::handle_input_event`, track attached input devices, and apply `config.input.touchpad` (`tap`, `dwt`, `natural_scroll`, `accel_speed`, `middle_emulation`) on `DeviceAdded` and whenever `state.input_config_dirty` is set on reload.
      - **DRM / GBM / EGL / `udev` GPU & scanout**: Initialize `UdevBackend`, open primary GPU (`DrmDevice`, `GbmDevice`, `GbmAllocator`, `EGLDisplay`/`EGLContext`, `GlesRenderer`), advertise `zwp_linux_dmabuf_v1` with `DmabufFeedback` (scanout + render tranches), and process `pending_dmabuf_imports`.
      - **Multi-output & live hotplug**: Scan connectors (`DrmScanner`), reconcile against `output_config` (mode, `scale 1.5` on `eDP-1`, `scale 2.0` on 4K `DP-1`/`DP-2`, position, transform, enabled), create/destroy per-CRTC `DrmCompositor` surfaces, and handle `UdevEvent::Changed`/`Added`/`Removed` plus runtime `state.output_config_dirty` (live `leafctl reload` and `lid-close`/`lid-open` `output-disable`/`output-enable` cleanly turning CRTCs off/on and detaching/reattaching `leaf-core` monitors so `last_workspace_by_output` restores workspaces).
      - **Per-output vblank scheduling & fallback frame timers**: Independent per-CRTC render/page-flip state machine (`Idle` / `WaitingForVBlank` / `RedrawPending`) driven by `DrmEvent::VBlank` so a 60Hz output never throttles a higher-refresh output, paired with a fallback `calloop` timer (~60Hz) that delivers `wl_surface.frame` callbacks for occluded, unviewed, or DPMS-off outputs so Wayland clients never stall.
    - `crates/leaf/src/backend/mod.rs` & `crates/leaf/src/main.rs`: Expose `backend::udev::run_udev` and wire `--backend drm` / `auto` TTY selection.
  - **Key Invariants / Acceptance Criteria:**
    - `just presubmit` passes cleanly (including all Tier 1 & Tier 2 headless/offscreen tests).
    - **Tier 3 Hardware Gate (confirmed on real hardware before landing):**
      - Boots cleanly from a bare-metal TTY on desktop (NVIDIA RTX 4070 Ti) and/or laptop (`eDP-1`) with `$XDG_RUNTIME_DIR/leaf.log` populated.
      - Multi-monitor positioning, fractional scaling (`1.5x` on `eDP-1`, `2.0x` on 4K `DP-1`/`DP-2`), and connector hotplug work without crashing or losing workspaces.
      - Touchpad settings (`tap`, `dwt`), XKB (`caps:escape`), and lid switch (`lid-close` disables `eDP-1`, `lid-open` re-enables `eDP-1`) work live and survive `leafctl reload`.
      - `Ctrl+Alt+F1..F12` VT switching pauses and resumes cleanly without wedging input or display, and exiting returns cleanly to the TTY.
  - **Verification Tier:** `Tier 3: Bare-Metal TTY Hardware Gate`
  - **Suggested Worktree Name:** `.worktrees/phase2-drm-udev-backend`

- [x] **Batch 3: Explicit Sync (`wp_linux_drm_syncobj_manager_v1`) & Hardware/Software Cursor Rendering**
  - **Scope & Primary Files:**
    - **Explicit Sync (`wp_linux_drm_syncobj_manager_v1`)**:
      - `crates/leaf/src/handlers/syncobj.rs` & `crates/leaf/src/handlers/mod.rs`: Implement `DrmSyncobjHandler` (`delegate_drm_syncobj!`) and advertise `DrmSyncobjState` on `LeafState` when the DRM render node supports `syncobj_eventfd`.
      - `crates/leaf/src/handlers/compositor.rs` & `crates/leaf/src/backend/udev/surface.rs`: Wire client acquire/release timeline sync points end-to-end through surface commits, `GlesRenderer` import/rendering, and `DrmCompositor` scanout so release points are signaled only after GL/scanout completion.
    - **Cursor Rendering (Hardware Plane + Software Fallback)**:
      - `crates/leaf/src/render/cursor.rs`: Load system `xcursor` theme (honoring `XCURSOR_THEME` / `XCURSOR_SIZE` with a built-in crisp bitmap fallback if no theme is present), cache `MemoryRenderBuffer` textures per `(CursorIcon, scale)`, and render `CursorImageStatus::Named`, `CursorImageStatus::Surface` (respecting surface hotspot), and `CursorImageStatus::Hidden`.
      - `crates/leaf/src/render/mod.rs`: Add software cursor render element assembly (topmost in front-to-back order) for outputs using software cursors.
      - `crates/leaf/src/backend/udev/surface.rs` & `crates/leaf/src/input/pointer.rs`: Attempt DRM hardware cursor plane presentation on active CRTCs and automatically fall back to composited software cursor rendering when DRM cursor plane format/modifier/size constraints fail; schedule cursor update / redraw on pointer motion and `CursorImageStatus` changes.
    - **Tests**:
      - `crates/leaf/tests/offscreen_render.rs`: Offscreen `GlesRenderer` pixel-assertion tests verifying software cursor rendering at `1.0x` and `1.5x` fractional scale (hotspot alignment, `Named` vs `Surface` vs `Hidden`).
      - `crates/leaf/tests/headless_wayland.rs` (or `e2e_phase1.rs`): Verify `CursorImageStatus` transitions (`wp_cursor_shape_manager_v1` + `wl_pointer.set_cursor`) trigger redraw/cursor updates cleanly.
  - **Key Invariants / Acceptance Criteria:**
    - `just presubmit` and all Tier 2 headless + offscreen pixel-assertion tests pass.
    - **Tier 3 Hardware Gate (confirmed on real hardware before landing):**
      - GPU-accelerated apps (`alacritty`, `google-chrome-stable`) negotiate `wp_linux_drm_syncobj_manager_v1` on NVIDIA RTX 4070 Ti with tear- and flicker-free rendering.
      - Pointer cursor renders smoothly on both desktop (NVIDIA) and laptop (`eDP-1` at `1.5x`), automatically falling back to software cursor if hardware cursor plane commit is rejected, with no ghost cursors on output switch or `Hidden` status.
  - **Verification Tier:** `Tier 3: Bare-Metal TTY Hardware Gate`
  - **Suggested Worktree Name:** `.worktrees/phase2-syncobj-cursor`

---

## Exit Criteria

Phase 2 is complete when all 3 batches are checked off and landed on `main`, and `leaf` boots cleanly from a bare-metal TTY on both desktop (NVIDIA RTX 4070 Ti) and laptop (`eDP-1` HiDPI) with explicit sync, per-output vblank scheduling, hardware/software cursor, multi-monitor + fractional scaling, touchpad + lid switch, VT switching, and crash-safe `$XDG_RUNTIME_DIR/leaf.log` logging.
