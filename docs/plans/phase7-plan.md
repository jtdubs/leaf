# Phase 7 Operational Work Plan: Gaming, Capture, Remote Desktop & Hardware Diversity

This plan decomposes **Phase 7** of [`docs/roadmap.md`](../roadmap.md) into 6 cohesive, topologically ordered implementation batches grounded in the pinned Smithay revision (`cb93115b2c1861a8bb8f54da4e5a234e05f42a29`) and current `leaf` architecture.

## Ground-Truth Smithay & Protocol Notes

- **Multi-GPU (`renderer_multi`)**: `GpuManager<GbmGlesBackend<GlesRenderer, DrmDeviceFd>>::renderer(&render_node, &target_node, copy_format)` is available, and `LeafRenderElement<R>` plus `assemble_output_elements*` are already generic over `R: Renderer + ImportAll + ImportMem`. However, `MultiRenderer` implements `Offscreen<GlesTexture>` (not `Offscreen<MultiTexture>`), so cross-GPU mirror rendering must render the source output into an offscreen `Dmabuf` (via `GbmAllocator` + `Bind<Dmabuf>`) and import it into `MultiRenderer` via `ImportDma::import_dmabuf` rather than unwrapping `renderer.as_mut()`.
- **HiDPI XWayland**: `CompositorClientState::set_client_scale(f64)` is plumbed directly into `X11Wm` (`xwm.client_scale`) for window configure/geometry/opaque-region/DnD translation. `X11Wm` also provides `set_xsettings`, `remove_xsettings`, `clear_xsettings`, and `set_randr_primary_output`.
- **Zero-Copy Capture**: Smithay `cb93115` natively provides `ext_image_capture_source_v1` (`ImageCaptureSourceState`, `OutputCaptureSourceState`, `ToplevelCaptureSourceState`) and `ext_image_copy_capture_v1` (`ImageCopyCaptureState`, `ImageCopyCaptureHandler`) via `delegate_dispatch2!` (already enabled in `handlers/mod.rs`). `zwlr_export_dmabuf_manager_v1` is in `wayland-protocols-wlr` (`0.3.12`) and implemented via direct `GlobalDispatch`/`Dispatch` handlers.
- **Gaming & Frame Pacing**: Smithay `cb93115` natively provides `wp_fifo_v1` (`FifoManagerState`, `FifoBarrierCachedState`) and `wp_commit_timing_v1` (`CommitTimingManagerState`, `CommitTimerBarrierStateUserData`) via `delegate_dispatch2!`. `wp_tearing_control_v1` is in `wayland-protocols` (`0.32.13`) and implemented via direct `GlobalDispatch`/`Dispatch` handlers. **DRM async-flip note**: Smithay `cb93115`'s `DrmCompositor`/`FrameFlags` and DRM surfaces do not yet expose `AtomicCommitFlags::PAGE_FLIP_ASYNC` / `PageFlipFlags::ASYNC`; `leaf` will implement full protocol negotiation, config gating, fullscreen eligibility, and capability probing while safely falling back to VSync/VRR scanout until Smithay adds async-flip flags.
- **Virtual Input**: Smithay `cb93115` natively provides `zwp_virtual_keyboard_v1` (`VirtualKeyboardManagerState`, `VirtualKeyboardHandler`) and `zwlr_virtual_pointer_v1` (`VirtualPointerManagerState`, `VirtualPointerHandler`) via `delegate_dispatch2!`, both supporting client-filter closures for `wp_security_context_v1` sandbox isolation.

---

## Batches

- [x] **Batch 1: Hybrid & Multi-GPU Rendering (`MultiRenderer`, Cross-GPU Dmabuf & Hotplug)**
  - **Scope & Primary Files**:
    - `crates/leaf/src/render/mod.rs`: Keep `assemble_output_elements*` generic over `R: Renderer + ImportAll + ImportMem` and add a cross-GPU-safe mirror rendering pipeline for `MultiRenderer`: render the source output into an offscreen `Dmabuf` (allocated on `primary_render_node` via `GbmAllocator`, bound via `Bind<Dmabuf>`) and import it into `MultiRenderer` via `ImportDma::import_dmabuf` (producing a `MultiTexture` compatible with `TextureBuffer::from_texture` and `DrmCompositor::render_frame` on the target GPU), removing the `renderer.as_mut()` escape hatch in `surface.rs` while retaining the `Offscreen<GlesTexture>` path for `GlesRenderer`-only tests.
    - `crates/leaf/src/backend/udev/drm/mod.rs` & `crates/leaf/src/backend/udev/surface.rs`:
      - Upgrade `DrmManager::render_crtc` and `DrmOutputSurface::render_and_queue` / `render_and_queue_mirror` with explicit two-case secondary-GPU routing (keeping the fast `single_renderer` path when `target_rn == primary_rn`):
        - **Render-capable secondary GPU** (`gpu.render_node == Some(target_rn)` with `target_rn != primary_rn`): acquire `self.gpus.renderer(&primary_rn, &target_rn, Fourcc::Abgr8888)`.
        - **Render-less secondary DRM device** (`gpu.render_node == None`, e.g. DisplayLink/USB-C docks): acquire `self.gpus.single_renderer(&primary_rn)` and construct its `DrmCompositor` with the primary GPU's `GbmAllocator` plus the secondary device's `GbmFramebufferExporter::new(secondary.gbm.clone(), Some(primary_rn))` for PRIME dmabuf scanout (with linear modifier fallback if needed).
      - Update `DrmManager::process_dmabuf_imports` to validate client `Dmabuf`s against the primary renderer and any secondary render nodes (instead of failing secondary-GPU client buffers).
      - Extend `zwp_linux_dmabuf_v1` feedback management to publish per-surface scanout/render tranches when windows reside on a secondary GPU's output (strictly preserving the existing `render_node.dev_id()` tranche rule so NVIDIA `libnvidia-egl-wayland2.so.1` never hits its `wl_array_release` double-free on mismatched `cardN` vs `renderDN` dev IDs) and cleanly refresh feedback + re-elect `primary_gpu`/`primary_render_node` on GPU hotplug (`add_device` / `remove_device`).
  - **Key Invariants / Acceptance Criteria**:
    - Single-GPU systems stay on the zero-copy `single_renderer` fast path with no regression in direct scanout, explicit sync, or VRR.
    - Render-capable secondary GPUs (dGPU-wired HDMI/DP on hybrid laptops) and render-less secondary DRM devices (USB-C/DisplayLink docks) composite buffers allocated on the primary GPU—including mirrored outputs—without black screens, `Offscreen<MultiTexture>` type mismatches, or EGL context errors.
    - Per-surface dmabuf feedback tranches always use `render_node.dev_id()` (never mismatched `cardN` dev IDs).
    - Hot-unplugging a secondary GPU cleanly destroys its CRTC surfaces, detaches its monitors in `leaf-core`, and leaves primary-GPU outputs unaffected; hot-unplugging the primary GPU re-elects a surviving GPU without panicking.
    - Unit tests covering GPU node selection, render-capable vs. render-less secondary routing decisions, and primary GPU re-election; offscreen `GlesRenderer` render tests continue passing with the cross-GPU-safe `render` API.
    - Include a concrete bare-metal hardware smoke-test checklist (hybrid iGPU+dGPU laptop / multi-GPU desktop / USB-C dock, `amdgpu`, `i915`/`xe`, NVIDIA) in the handoff summary.
  - **Verification Tier**: `Tier 3: Bare-Metal TTY Hardware Gate`
  - **Suggested Worktree Name**: `.worktrees/phase7-multi-gpu`

- [x] **Batch 2: HiDPI XWayland Scaling (`client_scale`, `XSettings` & `RESOURCE_MANAGER`)**
  - **Scope & Primary Files**:
    - `crates/leaf-config/src/schema.rs`, `crates/leaf-config/src/parser/blocks.rs`, `crates/leaf-config/src/validate.rs`, `crates/leaf-config/tests/config_parsing.rs`:
      - Add `xwayland { scale ... }` config block supporting `"auto"` (default: resolves to the max active output scale, clamped to `>= 1.0`, so 1.0x setups remain 1.0 and 1.5x/2.0x HiDPI setups render natively), `"integer"` (ceil of max active output scale), or an explicit positive finite `f64` scale factor (e.g. `1.0`, `1.5`, `2.0`).
    - `crates/leaf/Cargo.toml`: Promote `x11rb` to `[dependencies]` for root-window `RESOURCE_MANAGER` updates alongside `X11Wm::set_xsettings`.
    - `crates/leaf/src/handlers/xwayland.rs`, `crates/leaf/src/state/outputs.rs`, `crates/leaf/src/config_reload.rs`:
      - Compute the effective XWayland scale from config + active output scales and apply it via `CompositorClientState::set_client_scale(scale)` on the XWayland client.
      - Synchronize X11 DPI hints on XWayland ready, output scale/hotplug changes, and live `leafctl reload`:
        - Push `Xft/DPI` (`(96.0 * scale * 1024.0).round() as i32`), `Gdk/WindowScalingFactor`, and `Gdk/UnscaledDPI` via `X11Wm::set_xsettings(...)`.
        - Update the X11 root window `RESOURCE_MANAGER` property (`Xft.dpi: <dpi>\n`, preserving unrelated existing keys) **off the main compositor thread** (e.g. via a dedicated short-lived helper thread or background worker channel) so the Wayland event loop can never deadlock waiting on synchronous X11 replies from `Xwayland`.
        - Keep `X11Wm::set_randr_primary_output` synchronized with the focused/primary output and re-notify the XWayland client of updated `wl_output` logical geometry/scale when `client_scale` changes.
  - **Key Invariants / Acceptance Criteria**:
    - `leaf-core` remains 100% pure and in logical coordinates; XWayland window geometry, pointer hit-testing, override-redirect popup placement, and X11 DnD remain aligned under `scale = 1.0`, `1.5`, and `2.0`.
    - `x11rb` `RESOURCE_MANAGER` updates never block the main `calloop` Wayland event loop.
    - Invalid `xwayland.scale` values (`<= 0.0`, `NaN`, unknown strings) are rejected atomically by `leaf-config` validation.
    - Unit tests for scale resolution (`auto` / `integer` / explicit), `Xft/DPI` & `RESOURCE_MANAGER` merge/formatting, and config parsing/reload; headless integration test verifying `client_scale` updates when outputs change scale or config reloads.
  - **Verification Tier**: `Tier 2: Headless/Nested Wayland`
  - **Suggested Worktree Name**: `.worktrees/phase7-xwayland-hidpi`

- [x] **Batch 3: GPU-Accelerated Screen Capture (`ext_image_copy_capture_v1` & `zwlr_export_dmabuf_manager_v1`)**
  - **Scope & Primary Files**:
    - `crates/leaf/src/handlers/image_capture.rs` (new) & `crates/leaf/src/handlers/mod.rs`, `crates/leaf/src/state/mod.rs`:
      - Register Smithay's `ImageCaptureSourceState`, `OutputCaptureSourceState` (`ext_output_image_capture_source_manager_v1`), `ToplevelCaptureSourceState` (`ext_foreign_toplevel_image_capture_source_manager_v1`, wired to existing `ForeignToplevelListState` handles), and `ImageCopyCaptureState` (`ext_image_copy_capture_manager_v1`).
      - Implement `ImageCaptureSourceHandler`, `OutputCaptureSourceHandler`, `ToplevelCaptureSourceHandler`, and `ImageCopyCaptureHandler`:
        - Support both zero-copy DMABUF target buffers (rendered directly via `Bind<Dmabuf>` on `GlesRenderer`/`MultiRenderer`) and SHM fallback buffers (for headless/CPU clients).
        - Support both output capture (with optional cursor overlay and damage tracking) and per-toplevel capture (rendering the targeted window's surface tree at its logical/physical size).
    - `crates/leaf/src/handlers/export_dmabuf.rs` (new):
      - Implement `GlobalDispatch` and `Dispatch` for `zwlr_export_dmabuf_manager_v1` and `zwlr_export_dmabuf_frame_v1` (`wayland-protocols-wlr`), allocating/reusing a GPU GBM `Dmabuf`, rendering the output directly into it with zero CPU readback, and sending `frame`, `object`, and `ready` events (or `cancel` on session lock, mode change, or headless/non-DMABUF backend).
    - `crates/leaf/src/backend/udev/drm/mod.rs`, `crates/leaf/src/backend/winit.rs`, `crates/leaf/src/handlers/session_lock.rs`:
      - Drain pending `ext_image_copy_capture_v1` and `zwlr_export_dmabuf_v1` frames alongside `zwlr_screencopy_v1` in the render loop.
  - **Key Invariants / Acceptance Criteria**:
    - **Sandbox isolation**: `ext_image_copy_capture_manager_v1`, `ext_output_image_capture_source_manager_v1`, `ext_foreign_toplevel_image_capture_source_manager_v1`, and `zwlr_export_dmabuf_manager_v1` MUST all be hidden from `wp_security_context_v1` sandboxed clients (`!ClientState::is_client_sandboxed(&client)`).
    - **Session-lock security**: While `SessionLockState != Unlocked`, desktop/toplevel pixels MUST never be exported; active capture frames fail/cancel or render opaque black matching `zwlr_screencopy_v1` guarantees.
    - Headless `wayland-client` integration tests verifying output + toplevel `ext_image_copy_capture_v1` sessions, `zwlr_export_dmabuf_manager_v1` lifecycle/cancel, `wp_security_context_v1` global filtering, and session-lock suppression; offscreen `GlesRenderer` pixel-assertion render test verifying captured output & toplevel pixel fidelity.
  - **Verification Tier**: `Tier 2: Headless/Nested Wayland`
  - **Suggested Worktree Name**: `.worktrees/phase7-gpu-capture`

- [x] **Batch 4: Gaming & Frame Pacing (`wp_tearing_control_v1`, `wp_fifo_v1`, `wp_commit_timing_v1`)**
  - **Scope & Primary Files**:
    - `crates/leaf-config/src/schema.rs`, `crates/leaf-config/src/parser/blocks.rs`, `crates/leaf-config/src/validate.rs`:
      - Add opt-in `allow-tearing` boolean on `output` blocks (default `#false`) so tearing is never enabled unless both compositor config and client explicitly opt in.
    - `crates/leaf/src/handlers/tearing.rs` (new) & `crates/leaf/src/handlers/mod.rs`, `crates/leaf/src/state/mod.rs`:
      - Implement `GlobalDispatch` and `Dispatch` for `wp_tearing_control_manager_v1` and `wp_tearing_control_v1` (`wayland-protocols`), tracking per-surface `PresentationHint` (`Vsync` | `Async`) in surface user data and enforcing protocol errors (e.g. duplicate `tearing_control` object on the same surface).
      - Register Smithay's `FifoManagerState` (`wp_fifo_v1`) and `CommitTimingManagerState` (`wp_commit_timing_v1`) on `LeafState`.
    - `crates/leaf/src/render/frame_callbacks.rs`, `crates/leaf/src/backend/udev/surface.rs`, `crates/leaf/src/backend/udev/mod.rs`, `crates/leaf/src/backend/winit.rs`:
      - On output vblank / frame completion AND on the fallback frame timer for occluded/unviewed/DPMS-off surfaces, walk the full surface tree via `compositor::with_surface_tree_downward`, signal both `FifoBarrierCachedState` barriers and `CommitTimerBarrierStateUserData::signal_until(target)`, and invoke `state.client_compositor_state(&client).blocker_cleared(state, &dh)` for each affected client so blocked subsurface/toplevel commits immediately resume and FIFO/commit-timing clients never deadlock when hidden or switched away.
      - Add `OutputScanoutState::tearing_allowed` evaluation (`output.allow_tearing && is_unoccluded_fullscreen() && fullscreen_surface_requests_async()`) and DRM capability logging; document clearly that actual DRM `PAGE_FLIP_ASYNC` submission awaits upstream Smithay `DrmCompositor` async-flip flags and safely falls back to VSync/VRR scanout in `cb93115`.
  - **Key Invariants / Acceptance Criteria**:
    - Tearing is strictly opt-in (`allow-tearing #true` on the output + unoccluded fullscreen + client `PresentationHint::Async` + `!is_session_locked()`).
    - `wp_fifo_v1` `wait_barrier` holds subsequent commits (on toplevels and subsurfaces) until the previous barrier is cleared and `blocker_cleared` is invoked on vblank (or fallback tick), never deadlocking hidden/occluded windows.
    - `wp_commit_timing_v1` `set_timestamp` holds commits (on toplevels and subsurfaces) until the target presentation time is reached and `blocker_cleared` is invoked (or fallback tick).
    - Unit tests for tearing eligibility policy & config parsing; headless `wayland-client` integration tests verifying `wp_tearing_control_v1` protocol semantics/duplicate-object error, `wp_fifo_v1` barrier blocking & release (including subsurfaces), and `wp_commit_timing_v1` timestamp gating & release.
  - **Verification Tier**: `Tier 2: Headless/Nested Wayland`
  - **Suggested Worktree Name**: `.worktrees/phase7-gaming-pacing`

- [x] **Batch 5: Virtual Input (`zwp_virtual_keyboard_v1` & `zwlr_virtual_pointer_v1`)**
  - **Scope & Primary Files**:
    - `crates/leaf/src/handlers/virtual_input.rs` (new), `crates/leaf/src/handlers/mod.rs`, `crates/leaf/src/state/mod.rs`:
      - Initialize Smithay's `VirtualKeyboardManagerState::new::<LeafState, _>(&display_handle, |client| !ClientState::is_client_sandboxed(client))` and `VirtualPointerManagerState::new::<LeafState, _>(&display_handle, |client| !ClientState::is_client_sandboxed(client))`.
      - Implement `VirtualKeyboardHandler` and `VirtualPointerHandler`.
    - `crates/leaf/src/input/mod.rs`, `crates/leaf/src/input/keybinds.rs`, `crates/leaf/src/input/pointer/`:
      - Route `InputEvent<VirtualKeyboardBackend>` through `leaf`'s keyboard pipeline:
        - Activate the virtual keyboard's custom keymap (`VirtualKeyboardDevice::keymap()`) when provided, or share the seat keymap when `no_keymap` is used.
        - Handle `VirtualKeyboardSpecialEvent::Modifiers` and clean key release on `DeviceRemoved`.
        - Implement Smithay's IME grab loop guard: if `seat.input_method().keyboard_grab_client() == device.client()`, forward via `input_forward_bypassing_grab` to prevent infinite loops with `fcitx5`/IMEs.
      - Route `InputEvent<VirtualPointerBackend>` (relative motion, absolute motion mapped to the bound `Output` or combined output bounding box, buttons, buffered axis frames) through `leaf`'s pointer pipeline, updating idle notifier and pointer focus identically to physical devices.
  - **Key Invariants / Acceptance Criteria**:
    - **Sandbox isolation**: Both `zwp_virtual_keyboard_manager_v1` and `zwlr_virtual_pointer_manager_v1` are strictly hidden from `wp_security_context_v1` sandboxed clients.
    - **Session-lock safety**: Virtual input routes through the standard shell focus arbiter and keybind filter — while locked, normal bindings and desktop focus remain inaccessible (only the lock surface receives input and only `allow-when-locked` bindings execute).
    - **No stuck keys/modifiers**: Destroying a virtual keyboard cleanly releases held keys and restores the seat keymap if a custom keymap was active.
    - Headless `wayland-client` integration tests verifying virtual keyboard typing/modifiers/keybinds, virtual pointer relative+absolute motion/clicks/scroll, `wp_security_context_v1` rejection, and IME grab bypass without looping.
  - **Verification Tier**: `Tier 2: Headless/Nested Wayland`
  - **Suggested Worktree Name**: `.worktrees/phase7-virtual-input`

- [ ] **Batch 6: Man Pages, Expanded Distro Packaging (AUR, Nix, Fedora Copr) & Phase 7 Docs**
  - **Scope & Primary Files**:
    - `Cargo.toml`, `crates/leaf/Cargo.toml`, `crates/leafctl/Cargo.toml`, `crates/leaf/src/main.rs`, `crates/leafctl/src/cli.rs`:
      - Add `clap_mangen` to generate `leaf(1)` and `leafctl(1)` man pages cleanly (via `leaf --generate-man <out-dir>` and `leafctl man <out-dir>`).
      - In `crates/leaf/src/main.rs`, parse `Cli` and handle `--generate-man <out-dir>` **before** `logging::init_logging()` and `load_startup_config()` so packaging sandboxes never touch `$XDG_RUNTIME_DIR/leaf.log`, user/system config files, or GPU/DRM devices.
    - `docs/man/leaf-config.5` (new): Author a complete, idiomatic `leaf-config(5)` roff man page documenting all KDL blocks (`general`, `theme`, `cursor`, `include`, `input`, `gestures`, `output`, `workspace`, `xwayland`, `switches`, `window-rule`, `binds`, `mode`), options, and actions.
    - `packaging/aur/PKGBUILD` (new): Arch Linux AUR package recipe building `leaf` + `leafctl` + session files + completions + man pages with accurate `depends`/`makedepends`/`optdepends`.
    - `flake.nix` (new): Nix flake providing `packages.<system>.default` (`leaf` + `leafctl` + session files + completions + man pages) and `devShells.<system>.default` with all Wayland/DRM/libinput build dependencies.
    - `packaging/fedora/leaf.spec` (new): Fedora Copr RPM spec file installing binaries, desktop/portal/systemd files, default config, shell completions, and man pages.
    - `Justfile`, `crates/leaf/Cargo.toml` (`[package.metadata.deb]`), `.github/workflows/release.yml`:
      - Add `just manpages` target, install man pages in `just install`, bundle man pages in `.deb` and release tarballs, and update `release.yml`.
    - `README.md`, `docs/architecture.md`, `docs/config-and-ipc.md`, `docs/releasing.md`, `docs/roadmap.md`:
      - Document all Phase 7 protocols, multi-GPU architecture, HiDPI XWayland scaling, zero-copy capture, gaming/frame-pacing, virtual input, man pages, and distro packaging (AUR / Nix / Fedora Copr).
      - Mark **Phase 7** as **Complete** in `docs/roadmap.md`.
  - **Key Invariants / Acceptance Criteria**:
    - `leafctl` remains 100% Smithay-free (`cargo tree -p leafctl` has zero Smithay/DRM/EGL dependencies).
    - `leaf --generate-man <out-dir>` succeeds in an empty environment (`XDG_RUNTIME_DIR` unset, no config, no GPU/DRM) without creating log files or touching hardware.
    - Generated `leaf.1`, `leafctl.1`, and authored `leaf-config.5` are valid non-empty roff documents (verified by automated CLI tests in `crates/leafctl/tests/` and `crates/leaf/tests/`).
    - `just presubmit` passes cleanly and packaging manifests (`PKGBUILD`, `flake.nix`, `leaf.spec`, `Cargo.toml` deb metadata) stay consistent with `Justfile` install paths.
  - **Verification Tier**: `Tier 1: Host`
  - **Suggested Worktree Name**: `.worktrees/phase7-packaging-docs`
