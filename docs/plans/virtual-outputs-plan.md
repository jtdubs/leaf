# Virtual Outputs & Headless Backend — Work Plan

**Goal:** Support runtime virtual displays (`VIRTUAL-1`, `VIRTUAL-2`, ... or explicitly named) attachable/detachable via `leafctl output create` / `leafctl output destroy` across DRM, `winit`, and a new standalone `--backend headless` compositor backend, with declarative `output-virtual` configuration in `config.kdl` and GPU-backed EGL/GBM rendering (with automatic `llvmpipe` fallback) for fast zero-copy `wayvnc` / Sunshine / Moonlight capture.

## Architectural Decisions (Locked)

1. **Terminology & Lifecycle:**
   - Standardize user-facing output terminology on **virtual** outputs: `output-virtual "<name>" { ... }` in `config.kdl`, default auto-names `VIRTUAL-1`, `VIRTUAL-2`, ..., and `is_virtual: bool` in `MonitorSnapshot` / `leafctl query monitors`.
   - Use **`--backend headless`** for the standalone display-less compositor backend (which starts with 1 default `VIRTUAL-1` output so remote-desktop tools work immediately).
   - Virtual output creation/teardown is **imperative** (`leafctl output create` / `leafctl output destroy`), treated like attaching/detaching hardware—never auto-spawned by `config.kdl`. Once attached, any matching `output-virtual "<name>" { ... }` block in `config.kdl` configures its mode, scale, position, transform, etc. (including across `leafctl reload`), and `wlr-randr` can adjust it live.
2. **Explicit Names & Validation:**
   - `leafctl output create [--name <name>] [--mode <WxH[@Hz]>] [--scale <factor>] [--pos <X,Y>]` auto-generates `VIRTUAL-N` when `--name` is omitted and rejects collisions with existing physical/virtual output names or `output-device` friendly names.
   - `output-virtual` blocks reject hardware-only directives (`vrr`, `allow-tearing`, `allow-overlay-scanout`) during `leaf-config` validation with clear `miette` diagnostics.
3. **Rendering Path:**
   - GPU-backed EGL/GBM render node (`/dev/dri/renderD128`) for zero-copy DMA-BUF client import and 4K capture (`ext-image-copy-capture-v1`, `wlr-export-dmabuf-v1`, `zwlr_screencopy_manager_v1`), automatically falling back to `llvmpipe` software EGL when no GPU render node is available (containers/VMs).
4. **Input Scope (`ext_transient_seat_v1` Out of Scope):**
   - `ext_transient_seat_v1` is explicitly out of scope (aligned with `leaf`'s single-seat `seat0` model). `wayvnc` already works cleanly via `zwp_virtual_keyboard_v1` + `zwlr_virtual_pointer_v1`, and `crates/leaf/src/handlers/virtual_input.rs` already synthesizes key and button releases on sudden client disconnect.

---

## Batches

- [ ] **Batch 1: `output-virtual` Config Schema, `leafctl output create/destroy`, and `leaf-core` Virtual Output Metadata**
  - **Scope & Primary Files:**
    - `crates/leaf-core/src/monitor.rs`, `crates/leaf-core/src/state.rs`: add `is_virtual: bool` to `Monitor` (default `false`, helper constructor/connect path for virtual monitors).
    - `crates/leaf-config/src/schema.rs`, `crates/leaf-config/src/parser/mod.rs`, `crates/leaf-config/src/parser/blocks.rs`, `crates/leaf-config/src/validate.rs`: add `OutputTarget::Virtual` and `output-virtual "<name>" { ... }`; enforce unique names across `output-port`, `output-device`, and `output-virtual`; reject hardware-only options (`vrr`, `allow-tearing`, `allow-overlay-scanout`) on `output-virtual`; update `resolve_output_config()` so virtual outputs resolve against `output-virtual` blocks.
    - `crates/leaf-ipc/src/snapshot.rs`, `crates/leaf-ipc/src/protocol.rs`: add `is_virtual: bool` to `MonitorSnapshot`; add `Request::OutputCreate` (`name`, `mode`, `scale`, `position`) and `Request::OutputDestroy` (`name`).
    - `crates/leafctl/src/cli.rs`, `crates/leafctl/src/format.rs`: add `leafctl output create` / `leafctl output destroy` subcommands and render `[virtual]` in `leafctl query monitors` text output.
  - **Key Invariants / Acceptance Criteria:**
    - `leaf-core` remains 100% pure/Smithay-free; `leafctl` remains zero-Smithay.
    - `leaf-config` rejects `vrr`, `allow-tearing`, `allow-overlay-scanout`, empty names, and name collisions across `output-port` / `output-device` / `output-virtual`.
    - `leafctl validate`, `leafctl output create --help`, and `leafctl output destroy --help` work cleanly.
    - Unit + `proptest` tests cover parsing, validation, resolution precedence, IPC serialization, and `Monitor.is_virtual`.
    - `just presubmit` passes.
  - **Verification Tier:** Tier 1 (Pure Host Logic)
  - **Suggested Worktree Name:** `.worktrees/virtual-output-schema-ipc`

- [ ] **Batch 2: Offscreen Virtual Output Engine & Runtime `create`/`destroy` in DRM and `winit` Backends**
  - **Scope & Primary Files:**
    - `crates/leaf/src/backend/virtual_output.rs`: shared virtual output manager handling `VIRTUAL-N` auto-naming, collision checks (against physical outputs, virtual outputs, and `output-device` aliases), offscreen FBO/DMA-BUF render targets, damage-driven `calloop::timer::Timer` frame pacing, `wl_output` / `zxdg_output_v1` / `zwlr_output_manager_v1` head registration, and `output-virtual` KDL + `wlr-randr` reconciliation.
    - `crates/leaf/src/ipc/mod.rs`, `crates/leaf/src/state/outputs.rs`, `crates/leaf/src/backend/output_config.rs`: wire `Request::OutputCreate` and `Request::OutputDestroy` into `LeafState` and reject destroying non-virtual outputs with a clear error.
    - `crates/leaf/src/backend/udev/mod.rs`, `crates/leaf/src/backend/winit.rs`: integrate virtual output creation, teardown, damage-paced rendering, and capture (`ext-image-copy-capture-v1`, `wlr-export-dmabuf-v1`, `zwlr_screencopy_manager_v1`) alongside physical DRM and nested `winit` outputs.
  - **Key Invariants / Acceptance Criteria:**
    - Virtual outputs share the active GPU's `GlesRenderer` in DRM/`winit` modes (zero-copy DMA-BUF capture without tearing down physical scanout).
    - Idle virtual outputs with no damage and no active capture do not busy-spin CPU/GPU timers.
    - Destroying a virtual output cleanly detaches its workspace via `leaf-core`'s existing hotplug/detach path (`last_workspace_by_output`) without losing windows.
    - Headless `wayland-client` + offscreen pixel-assertion render tests verify `output create` → tile window on virtual output → capture pixels → `wlr-randr` mode/scale change → `output destroy` → workspace preservation.
    - `just presubmit` passes.
  - **Verification Tier:** Tier 2 (Headless & Nested Wayland)
  - **Suggested Worktree Name:** `.worktrees/virtual-output-runtime`

- [ ] **Batch 3: Standalone `--backend headless` Backend & Docs Closeout**
  - **Scope & Primary Files:**
    - `crates/leaf/src/main.rs`: add `BackendArg::Headless` (`leaf --backend headless`) and optional `--virtual-outputs <N>` (default `1`, spawning `VIRTUAL-1` at `1920x1080@60` unless overridden by `output-virtual "VIRTUAL-1"`).
    - `crates/leaf/src/backend/headless.rs`: standalone headless backend requiring no TTY, `libseat`, DRM master, or `winit`; initializes GPU-backed EGL/GBM on a DRM render node (`/dev/dri/renderD128`) with automatic `llvmpipe` software EGL fallback when no render node is available; drives `virtual_output.rs`, IPC, signals, XWayland (if enabled), and virtual input (`zwp_virtual_keyboard_v1` / `zwlr_virtual_pointer_v1`).
    - Closeout docs: `book/src/` (`output-virtual` config docs, `leafctl output create/destroy`, headless/remote-desktop guide), `docs/architecture.md`, `docs/roadmap.md` (remove completed Virtual Outputs item from `## Backlog`), `docs/testing/README.md`, and remove this plan + its row in `docs/plans/README.md` upon landing.
  - **Key Invariants / Acceptance Criteria:**
    - `leaf --backend headless` boots cleanly without `WAYLAND_DISPLAY`, `DISPLAY`, or a DRM master/TTY (including under software `llvmpipe` in CI).
    - GPU render-node path advertises `zwp_linux_dmabuf_v1` for zero-copy client rendering and capture; software fallback degrades gracefully without panicking.
    - Tier 2 integration test boots the headless backend, connects a Wayland client, creates/destroys a second virtual output over IPC, verifies capture + virtual input, and verifies clean `SIGTERM` teardown.
    - `just presubmit` passes; handoff includes a Tier 3 smoke checklist for desktop Sunshine/Moonlight virtual display + headless `wayvnc`.
  - **Verification Tier:** Tier 2 (Headless & Nested Wayland) + Tier 3 desktop/GPU streaming smoke checklist
  - **Suggested Worktree Name:** `.worktrees/headless-backend-closeout`
