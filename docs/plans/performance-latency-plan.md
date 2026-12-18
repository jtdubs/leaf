# Performance & Latency Optimization Plan

Data-driven instrumentation and high-ROI latency/throughput optimizations for `leaf`, targeting minimal commit-to-scanout latency on both fixed-refresh and VRR-capable bare-metal displays.

## Batches

- [x] **Batch 1: Zero-Alloc Frame Telemetry (`leafctl query perf`) & Reproducible Wayland Latency Probe**
  - **Scope & Primary Files**:
    - `crates/leaf-ipc/src/protocol.rs`, `crates/leaf-ipc/src/snapshot.rs`, `crates/leaf-ipc/src/lib.rs`: Add read-only `Query::Perf` and `ResponseData::Perf(PerfSnapshot)` with per-output rolling-window latency percentiles (`p50`/`p95`/`p99`/`max` in µs) and frame/scanout/contention counters.
    - `crates/leafctl/src/`: Add `leafctl query perf` (supporting `--json` and human-readable table output).
    - `crates/leaf/src/metrics.rs` (new cohesive module): Zero-allocation fixed-size ring buffers (`N = 512` per output) for `scene_assembly_us`, `render_frame_us`, `queue_frame_us`, `sync_wait_us`, `event_to_flush_us`, `commit_to_render_us`, `render_to_vblank_us`, `commit_to_vblank_us`, plus counters (`frames_presented`, `empty_damage`, `primary_scanout`, `overlay_scanout`, `cursor_only_flips`, `cursor_locked_out_commits`, `vblank_throttled`, `missed_deadlines`, `vrr_active`).
    - `crates/leaf/src/state/mod.rs`, `crates/leaf/src/ipc/server.rs`, `crates/leaf/src/handlers/compositor.rs`, `crates/leaf/src/backend/udev/mod.rs`, `crates/leaf/src/backend/udev/drm/mod.rs`, `crates/leaf/src/backend/udev/surface.rs`: Wire telemetry recording on commit, flush, render, queue, and VBlank paths.
    - `crates/leaf/examples/latency_probe.rs`: Standalone Wayland latency probe using `wp_presentation` (`CLOCK_MONOTONIC` presentation timestamp minus commit timestamp), `wl_surface.frame`, `wp_content_type_v1`, and `zwlr_virtual_pointer_v1` with 4 modes (`paced`, `cursor-contention`, `sporadic`, `fullscreen-vrr`).
    - `crates/leaf/tests/perf_telemetry.rs`: Unit and headless Wayland IPC integration tests verifying zero-alloc ring percentiles, `leafctl query perf` / IPC roundtrip (including session-lock read-only allowance), and metric recording.
  - **Key Invariants / Acceptance Criteria**:
    - `Query::Perf` is strictly read-only (`!Request::is_mutating()`), permitted while session-locked.
    - Recording a frame sample performs zero heap allocations on the hot path.
    - `latency_probe` builds cleanly and produces reproducible JSON + summary stats across all 4 modes.
    - Baseline captured on bare-metal VRR-capable monitor (VRR off & VRR on) before starting Batch 2.
  - **Verification Tier**: Tier 2: Headless/Nested Wayland (+ bare-metal baseline capture).
  - **Suggested Worktree Name**: `.worktrees/perf-instrumentation`

- [ ] **Batch 2: Early `flush_clients()`, Hardware-Timestamp `VBlankThrottle`, and VRR `RequiresModeset` Guard**
  - **Scope & Primary Files**:
    - `crates/leaf/src/backend/udev/mod.rs`: Call `display.flush_clients()` right after `event_loop.dispatch` + `event_queue` drain (before `flush_redraws` and `process_pending_screencopies`), keeping end-of-loop flush for events generated during render/capture.
    - `crates/leaf/src/backend/udev/drm/mod.rs`, `crates/leaf/src/backend/udev/surface.rs`: Use kernel hardware VBlank timestamps (`DrmEventMetadata::time`) in `VBlankThrottle` (with CPU fallback when absent) so main-thread stalls do not trigger spurious throttle deferrals.
    - `crates/leaf/src/backend/udev/drm/mod.rs`: Restrict `VrrMode::OnDemand` transitions to `VrrSupport::Supported` (never silently modesetting `VrrSupport::RequiresModeset` connectors on overlay/popup transitions).
  - **Key Invariants / Acceptance Criteria**:
    - Unit tests verify `VBlankThrottle` does not spuriously defer a genuine hardware VBlank following a simulated main-thread stall.
    - Unit tests verify `VrrMode::OnDemand` skips `RequiresModeset` while explicit `VrrMode::On` still works.
    - `event_to_flush_us` drops measurably in `leafctl query perf` on bare-metal re-run.
  - **Verification Tier**: Tier 3: Bare-Metal TTY Hardware Gate.
  - **Suggested Worktree Name**: `.worktrees/perf-flush-and-vblank`

- [ ] **Batch 3: Per-CRTC Fixed-Refresh Late-Latching Scheduler & Cursor-Contention Elimination**
  - **Scope & Primary Files**:
    - `crates/leaf-config/src/`: Optional per-output `max-render-time` (`"auto"` | `"off"` | `<ms>`) KDL setting for live A/B toggling via `leafctl reload`.
    - `crates/leaf/src/backend/udev/surface.rs`, `crates/leaf/src/backend/udev/drm/mod.rs`, `crates/leaf/src/backend/udev/mod.rs`: Per-CRTC adaptive late-latching deadline scheduler (`next_vblank - estimated_render_time`) for fixed-refresh outputs, coalescing client commits and cursor motion into a single pre-VBlank flip; bypassed immediately when `vrr_enabled` is true.
  - **Key Invariants / Acceptance Criteria**:
    - Fixed-refresh cursor motion no longer locks out same-frame client commits (`cursor_locked_out_commits` drops to ~0).
    - `paced` and `cursor-contention` commit-to-present latency drops measurably on fixed refresh while `fullscreen-vrr` and `sporadic` stay optimal.
    - Missed deadlines automatically widen `estimated_render_time` headroom cleanly without oscillating.
    - Deterministic unit tests cover fixed-refresh deadline math, VRR immediate bypass, cursor+commit coalescing, and missed-deadline backoff.
  - **Verification Tier**: Tier 3: Bare-Metal TTY Hardware Gate.
  - **Suggested Worktree Name**: `.worktrees/perf-late-latching`

- [ ] **Batch 4: Per-Frame CPU & Capture/Mirror Hot-Path Cleanup**
  - **Scope & Primary Files**:
    - `crates/leaf/src/backend/udev/surface.rs`, `crates/leaf/src/render/frame_callbacks.rs`, `crates/leaf/src/handlers/desktop_protocols.rs`: Gate `send_output_dmabuf_feedback` on topology/window-output changes and gate `surface_tree_content_type` walks on active `wp_content_type_v1` usage.
    - `crates/leaf/src/state/effects.rs`: Replace O(N²) `reconcile_suspended_states()` with an O(N) visible-window `HashSet` pass gated on visibility-relevant effects.
    - `crates/leaf/src/render/mod.rs`, `crates/leaf/src/backend/udev/drm/mod.rs`: Guard popup loops in `push_output_elements` with `if has_popups`, eliminate per-frame `above_fs` `Vec` allocation, short-circuit `enqueue_mirrors_for_monitor` when `active_mirrors.is_empty()`, pass `opaque_regions` on mirror `TextureRenderElement`.
    - `crates/leaf/src/handlers/image_capture.rs`, `crates/leaf/src/handlers/screencopy.rs`: Reuse `GlesRenderbuffer` in SHM `ext_image_copy_capture_v1`, remove redundant double-`bind` in `screencopy.rs`, and evict idle `screencopy` VRAM cache on a timer.
  - **Key Invariants / Acceptance Criteria**:
    - All existing headless/offscreen render and capture tests pass with zero regressions.
    - `scene_assembly_us` and CPU per-frame time drop cleanly in `leafctl query perf`.
  - **Verification Tier**: Tier 2: Headless/Nested Wayland.
  - **Suggested Worktree Name**: `.worktrees/perf-hotpath-cleanup`
