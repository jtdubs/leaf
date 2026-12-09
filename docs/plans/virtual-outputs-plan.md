# Virtual Outputs & Headless Backend — Work Plan

**Goal:** Support runtime virtual displays (`VIRTUAL-1`, `VIRTUAL-2`, ... or explicitly named) attachable/detachable via `leafctl output create` / `leafctl output destroy` across DRM, `winit`, and a new standalone `--backend headless` compositor backend, with declarative `output-virtual` configuration in `config.kdl` and GPU-backed EGL/GBM rendering (with automatic `llvmpipe` fallback) for fast zero-copy `wayvnc` / Sunshine / Moonlight capture.

## Architectural Decisions (Locked)

1. **Terminology & Lifecycle:**
   - Standardize user-facing output terminology on **virtual** outputs: `output-virtual "<name>" { ... }` in `config.kdl`, default auto-names `VIRTUAL-1`, `VIRTUAL-2`, ..., and `is_virtual: bool` in `MonitorSnapshot` / `leafctl query monitors`.
   - Use **`--backend headless`** for the standalone display-less compositor backend (which starts with 1 default `VIRTUAL-1` output so remote-desktop tools work immediately).
   - Virtual output creation/teardown is **imperative** (`leafctl output create` / `leafctl output destroy`), treated like attaching/detaching hardware—never auto-spawned by `config.kdl`. Once attached, any matching `output-virtual "<name>" { ... }` block in `config.kdl` configures its mode, scale, position, transform, etc. (including across `leafctl reload`), and `wlr-randr` can adjust it live.
2. **Explicit Names & Validation:**
   - `leafctl output create [--name <name>] [--mode <WxH[@Hz]>] [--scale <factor>] [--pos <X,Y>]` auto-generates `VIRTUAL-N` when `--name` is omitted and rejects collisions with existing physical/virtual output names, `output-management` heads, or `output-device` friendly names. `--pos` allows negative coordinates (`allow_hyphen_values = true`).
   - Precedence on `output create`: explicit `--mode`/`--scale`/`--pos` flags override matching `output-virtual "<name>"` KDL settings on creation; omitted flags inherit from `output-virtual "<name>"`, falling back to `1920x1080@60`, scale `1.0`, auto-positioned to the right of existing outputs.
   - `output-virtual` blocks reject hardware-only directives (`vrr`, `allow-tearing`, `allow-overlay-scanout`, `mirror`) regardless of value (e.g. even `vrr "off"` or `allow-tearing #false`) during `leaf-config` parsing/validation with clear `miette` diagnostics.
3. **Rendering Path & Capture:**
   - GPU-backed EGL/GBM render node (`/dev/dri/renderD128` via `GbmBufferFlags::RENDERING`, no `SCANOUT` flag or DRM master required) for zero-copy DMA-BUF client import (`zwp_linux_dmabuf_v1` v4) and 4K capture (`ext-image-copy-capture-v1` with `dmabuf_constraints`, `wlr-export-dmabuf-v1`, `zwlr_screencopy_manager_v1`), automatically falling back to `llvmpipe` software EGL (`EGLDevice::enumerate()` + `is_software()`) when no GPU render node is available (containers/VMs).
   - Zero-copy `wlr-export-dmabuf-v1` works on DRM and GPU-backed headless; `winit` (no GBM allocator) and `llvmpipe` software headless cleanly cancel `wlr-export-dmabuf-v1` with `CancelReason::Permanent` and serve `zwlr_screencopy_manager_v1` + `ext-image-copy-capture-v1` (SHM).
4. **Input Scope (`ext_transient_seat_v1` Out of Scope):**
   - `ext_transient_seat_v1` is explicitly out of scope (aligned with `leaf`'s single-seat `seat0` model). `wayvnc` already works cleanly via `zwp_virtual_keyboard_v1` + `zwlr_virtual_pointer_v1`, and `crates/leaf/src/handlers/virtual_input.rs` already synthesizes key and button releases on sudden client disconnect.

---

## Batches

- [ ] **Batch 1: `output-virtual` Config Schema, `leafctl output create/destroy`, and `leaf-core` Virtual Output Metadata**
  - **Scope & Primary Files:**
    - `crates/leaf-core/src/monitor.rs`, `crates/leaf-core/src/state.rs`: add `is_virtual: bool` to `Monitor` (default `false`, helper constructor/connect path for virtual monitors).
    - `crates/leaf-config/src/schema.rs`, `crates/leaf-config/src/parser/mod.rs`, `crates/leaf-config/src/parser/blocks.rs`, `crates/leaf-config/src/validate.rs`: add `OutputTarget::Virtual` and `output-virtual "<name>" { ... }`; enforce unique names across `output-port`, `output-device`, and `output-virtual`; reject hardware-only options (`vrr`, `allow-tearing`, `allow-overlay-scanout`, `mirror`) on `output-virtual` regardless of value; update `resolve_output_config()` (or add `resolve_virtual_output_config()` / `is_virtual` parameter) so virtual outputs match **only** `OutputTarget::Virtual` and physical outputs match **only** `OutputTarget::Device`/`Port`, updating all call sites.
    - `crates/leaf-ipc/src/snapshot.rs`, `crates/leaf-ipc/src/protocol.rs`: add `is_virtual: bool` (`#[serde(default)]`) to `MonitorSnapshot`; define pure wire type `OutputModeSpec { width: u32, height: u32, refresh_mhz: Option<u32> }` in `leaf-ipc` (keeping `leaf-ipc` free of `leaf-config`); add `Request::OutputCreate { name: Option<String>, mode: Option<OutputModeSpec>, scale: Option<f64>, position: Option<leaf_core::Point> }` and `Request::OutputDestroy { name: String }`; mark both `is_mutating() == true` (session-lock guarded); add a return payload variant (e.g. `ResponseData::Monitor(MonitorSnapshot)`) so `output create` returns the created output metadata (including auto-generated `VIRTUAL-N` name).
    - `crates/leafctl/src/cli.rs`, `crates/leafctl/src/format.rs`: add `leafctl output create` (with `allow_hyphen_values = true` on `--pos`, parsing `--mode` via `leaf_config::OutputMode::parse`) and `leafctl output destroy` subcommands; print the created output name/summary (or JSON with `--json`) and render `[virtual]` in `leafctl query monitors` text output.
  - **Key Invariants / Acceptance Criteria:**
    - `leaf-core` remains 100% pure/Smithay-free; `leaf-ipc` depends only on `leaf-core`; `leafctl` remains zero-Smithay.
    - `leaf-config` rejects `vrr`, `allow-tearing`, `allow-overlay-scanout`, `mirror` (even with default values like `vrr "off"`), empty names, and name collisions across `output-port` / `output-device` / `output-virtual`.
    - `leafctl validate`, `leafctl output create --help`, and `leafctl output destroy --help` work cleanly.
    - Unit + `proptest` tests cover parsing, validation, resolution precedence (no cross-matching between virtual and physical configs), IPC serialization, `is_mutating()`, and `Monitor.is_virtual`.
    - `just presubmit` passes.
  - **Verification Tier:** Tier 1 (Pure Host Logic)
  - **Suggested Worktree Name:** `.worktrees/virtual-output-schema-ipc`

- [ ] **Batch 2: Offscreen Virtual Output Engine & Runtime `create`/`destroy` in DRM and `winit` Backends**
  - **Scope & Primary Files:**
    - `crates/leaf/src/state/outputs.rs`, `crates/leaf/src/ipc/server.rs`, `crates/leaf/src/backend/output_config.rs`:
      - `LeafState` owns the synchronous virtual output registry/metadata: validates collisions against `state.outputs`, `state.output_management_state.heads()`, and `state.config.outputs` `output-device` names; allocates `VIRTUAL-N`; registers `wl_output` / `zxdg_output_v1` / `leaf-core` `Monitor` (with `is_virtual: true`) immediately on `Request::OutputCreate` so IPC returns the `MonitorSnapshot` or error synchronously; rejects `Request::OutputDestroy` on non-virtual outputs with a clear error and detaches virtual outputs cleanly via `leaf-core`'s hotplug/detach path (`last_workspace_by_output`).
    - `crates/leaf/src/backend/virtual_output.rs`: shared backend `VirtualOutputManager` keyed by `MonitorId`, owning offscreen FBO/DMA-BUF render targets (`Transform::Normal`), `OutputDamageTracker`, damage-driven `calloop::timer::Timer` frame pacing (armed only when `redraw_requested` contains that `MonitorId` or capture is pending), frame callbacks / commit barriers / presentation feedback, and capture servicing (`zwlr_screencopy_manager_v1`, `ext-image-copy-capture-v1`, and `wlr-export-dmabuf-v1` when a GBM allocator is available).
    - `crates/leaf/src/handlers/output_management/config.rs`, `crates/leaf/src/backend/udev/drm/output_mgmt.rs`:
      - Merge virtual output heads into `DrmManager::sync_output_management_heads` so DRM hotplug/reload never wipes virtual heads.
      - Partition physical DRM heads vs. virtual heads in `DrmManager::handle_pending_output_config` (CRTC validation for physical heads only; atomic apply/rollback for both).
      - Allow arbitrary valid custom modes (`w > 0, h > 0, refresh >= 0`, defaulting `0` to `60_000` mHz) on virtual heads in `validate_configuration` and `reconcile_outputs`.
      - Ensure non-udev `wlr-randr` changes (`apply_configuration_non_udev`) and `state.output_config_dirty` reloads reconcile virtual outputs and reallocate FBOs in both DRM and `winit`.
    - `crates/leaf/src/backend/udev/mod.rs`, `crates/leaf/src/backend/udev/drm/mod.rs`, `crates/leaf/src/backend/winit.rs`:
      - Integrate `VirtualOutputManager` alongside physical DRM and nested `winit` outputs (reusing the active GPU's `GlesRenderer`).
      - Count active virtual outputs in `DrmManager::is_monitor_active` / `active_monitor_ids` (preventing permanent 1 Hz fallback timer arming) and mark rendered virtual `MonitorId`s in `damaged_monitors` for `CopyWithDamage` screencopy.
      - Pause virtual output rendering during DRM `PauseSession` (VT switch away); in `winit`, keep `export-dmabuf` cancelling with `CancelReason::Permanent` while serving SHM screencopy/image-capture.
  - **Key Invariants / Acceptance Criteria:**
    - Virtual outputs share the active GPU's `GlesRenderer` in DRM/`winit` modes (zero-copy DMA-BUF capture in DRM without tearing down physical scanout).
    - Idle virtual outputs with no damage and no active capture do not busy-spin CPU/GPU timers.
    - Destroying a virtual output cleanly detaches its workspace via `leaf-core`'s existing hotplug/detach path (`last_workspace_by_output`) without losing windows.
    - Headless `wayland-client` + offscreen pixel-assertion render tests verify `output create` → tile window on virtual output → capture pixels → `wlr-randr` custom mode/scale change → `config.kdl` reload → `output destroy` → workspace preservation.
    - `just presubmit` passes.
  - **Verification Tier:** Tier 2 (Headless & Nested Wayland)
  - **Suggested Worktree Name:** `.worktrees/virtual-output-runtime`

- [ ] **Batch 3: Standalone `--backend headless` Backend & Docs Closeout**
  - **Scope & Primary Files:**
    - `crates/leaf/src/main.rs`: add `BackendArg::Headless` (`leaf --backend headless`) and `--virtual-outputs <N>` (default `1`, `0` allowed, warns/ignored if passed with non-headless backend; spawns `VIRTUAL-1..=N` at `1920x1080@60` unless overridden by `output-virtual "VIRTUAL-N"`).
    - `crates/leaf/src/backend/headless/` (convert existing `crates/leaf/src/backend/headless.rs` into `headless/mod.rs` + `headless/harness.rs` + `headless/runner.rs`, preserving `pub use` of `HeadlessCompositor` and `DEFAULT_HEADLESS_GAMMA_SIZE` so all existing integration tests compile unchanged):
      - Standalone headless backend requiring no TTY, `libseat`, DRM master, or `winit`.
      - GPU-backed path: open `/dev/dri/renderD128` (or first available render node) via `OpenOptions` -> `DeviceFd` -> `DrmDeviceFd` -> `GbmDevice` -> `GbmAllocator::new(gbm, GbmBufferFlags::RENDERING)` + `EGLDisplay`/`EGLContext`/`GlesRenderer`; advertise `zwp_linux_dmabuf_v1` via `state.init_dmabuf_global_with_feedback(...)` and set `state.image_capture_manager_state.set_dmabuf_constraints(image_capture::build_dmabuf_constraints(...))`; serve `wlr-export-dmabuf-v1`, `ext-image-copy-capture-v1` (DMA-BUF + SHM), and `zwlr_screencopy_manager_v1`.
      - Software fallback path: when no GPU render node is available, fall back to `llvmpipe` via `EGLDevice::enumerate()` + `is_software()` -> `EGLDisplay::new` -> `EGLContext::new` -> `GlesRenderer::new`, leave `dmabuf_constraints` as `None` (SHM capture), and cancel `wlr-export-dmabuf-v1` with `CancelReason::Permanent`.
      - Drive `VirtualOutputManager`, `state.output_config_dirty` live reload, IPC, signals (`SIGTERM`/`SIGINT`), XWayland (if enabled), and virtual input (`zwp_virtual_keyboard_v1` / `zwlr_virtual_pointer_v1`).
    - Closeout docs: `book/src/` (`output-virtual` config docs, `leafctl output create/destroy`, headless/remote-desktop guide), `docs/man/leaf-config.5`, `docs/architecture.md`, `docs/roadmap.md` (remove completed Virtual Outputs item from `## Backlog`), `docs/testing/README.md`, and remove this plan + its row in `docs/plans/README.md` upon landing.
  - **Key Invariants / Acceptance Criteria:**
    - `leaf --backend headless` boots cleanly without `WAYLAND_DISPLAY`, `DISPLAY`, or a DRM master/TTY (including under software `llvmpipe` in CI).
    - GPU render-node path advertises `zwp_linux_dmabuf_v1` and `image_capture_manager_state` DMA-BUF constraints for zero-copy client rendering and capture; software fallback degrades gracefully without panicking.
    - Tier 2 integration test boots the headless backend, connects a Wayland client, creates/destroys a second virtual output over IPC, verifies capture + virtual input, and verifies clean `SIGTERM` teardown.
    - `just presubmit` passes; handoff includes a Tier 3 smoke checklist for desktop Sunshine/Moonlight virtual display + headless `wayvnc`.
  - **Verification Tier:** Tier 2 (Headless & Nested Wayland) + Tier 3 desktop/GPU streaming smoke checklist
  - **Suggested Worktree Name:** `.worktrees/headless-backend-closeout`
