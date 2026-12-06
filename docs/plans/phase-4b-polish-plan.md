# Phase 4b Work Plan: Display Management, Direct Scanout / VRR & Cursor Theme Fix

Operational work plan for the high-ROI display, gaming, and desktop-polish items from **Phase 4** of [docs/roadmap.md](../roadmap.md):
- Dynamic external display management (`zwlr_output_manager_v1` for `kanshi`/`wdisplays`) alongside static `config.kdl` defaults, plus DPMS (`zwlr_output_power_management_v1` for `swayidle`/`wlopm`) and cross-monitor pointer seam clamping.
- Fullscreen primary-plane direct scanout and Adaptive Sync / VRR (`on-demand`) for low-latency Steam gaming on NVIDIA RTX 4070 Ti / LG UltraGear.
- Declarative KDL `cursor` theme configuration, env export to child processes, and fixing the xcursor theme fallback bug seen in live TTY sessions.

---

- [x] **Batch 1: `zwlr_output_manager_v1`, `zwlr_output_power_management_v1` & Multi-Monitor Pointer Seam Polish**
  - **Scope & Primary Files**:
    - `crates/leaf/src/handlers/output_management.rs` & `crates/leaf/src/handlers/mod.rs`:
      - Implement `zwlr_output_manager_v1` (advertise all connected output heads with modes, current mode, position, logical scale, transform, enabled state, make/model/serial; handle `test` and `apply` configuration requests atomically, returning `succeeded`/`failed`/`cancelled` and broadcasting updated serial/head state).
      - Implement `zwlr_output_power_management_v1` (`get_output_power` → `set_mode(Off | On)`).
    - `crates/leaf/src/backend/udev/drm.rs`, `surface.rs`, `mod.rs` & `crates/leaf/src/state.rs`:
      - Route `zwlr_output_manager_v1` apply requests through the existing `udev` output reconfiguration path (`mode`, `scale`, `position`, `transform`, `enable`/`disable`), updating `leaf-core` monitor geometry/workarea and `zxdg_output_v1` cleanly.
      - Wire `set_output_power(output, On | Off)` to pause/resume DRM scanout and toggle DPMS cleanly (ensuring unviewed/DPMS-off clients don't stall on frame callbacks).
    - `crates/leaf/src/input/pointer.rs`:
      - Cross-monitor pointer seam clamping: when moving across mismatched-height/mismatched-scale outputs (e.g., `DP-1` 4K @ `2x` next to `eDP-1` @ `1.5x`), smoothly project/clamp pointer coordinates onto the nearest valid monitor edge so the cursor never catches on dead corners or escapes into unmapped space.
    - `crates/leaf/tests/headless_wayland.rs` & `headless_input.rs`:
      - Headless `wayland-client` tests verifying `zwlr_output_manager_v1` head advertisement, `test` rejection of invalid configs, live `apply` updating `leaf-core` + `zxdg_output_v1`, `zwlr_output_power_management_v1` `Off`/`On` mode transitions, and cross-monitor pointer seam clamping across mismatched virtual outputs.
  - **Key Invariants / Acceptance Criteria**:
    - `config.kdl` `output` blocks continue to work as startup/fallback defaults; `zwlr_output_manager_v1` cleanly overrides them at runtime without fighting reload or hotplug.
    - Rejecting an invalid `zwlr_output_manager_v1` configuration leaves live DRM/core state untouched.
    - `just presubmit` passes all Tier 1 + Tier 2 tests; Tier 3 bare-metal verification confirms `kanshi`/`wdisplays`/`wlopm` on real hardware.
  - **Verification Tier**: Tier 3: Bare-Metal TTY / Hardware Gate (`just presubmit` + Tier 2 headless tests + live `kanshi`/`wdisplays`/`wlopm` check on TTY).
  - **Suggested Worktree Name**: `.worktrees/phase4b-output-management`

- [ ] **Batch 2: Fullscreen Direct Scanout, VRR (`on-demand`), & KDL `cursor` Theme Fix**
  - **Scope & Primary Files**:
    - `crates/leaf-config/src/schema.rs`, `parser.rs`, `validate.rs`, `tests/fixtures/daily-driver.kdl`:
      - Add `vrr "off" | "on" | "on-demand"` option to `output "<name>"` blocks (default `"off"`).
      - Add top-level `cursor { theme "<name>"; size <u32> }` block (optional; defaults to `XCURSOR_THEME`/`XCURSOR_SIZE` env vars, then `"default"` → `"Adwaita"` → `"Yaru"`).
    - `crates/leaf/src/render/cursor.rs`, `crates/leaf/src/state.rs`, `crates/leaf/src/config_reload.rs`:
      - Wire `CursorThemeCache` to KDL `cursor` config (rebuilding cache on `leafctl reload`), export `XCURSOR_THEME` and `XCURSOR_SIZE` to spawned child processes and `dbus-update-activation-environment`.
      - Investigate and fix xcursor theme resolution falling back to the built-in 16×16 bitmaps in live TTY sessions (verify `index.theme` `Inherits=` resolution, XDG icon search paths, and CSS/X11 cursor icon name aliases such as `default`/`left_ptr`, `ew-resize`/`col-resize`/`sb_h_double_arrow`, `ns-resize`/`row-resize`/`sb_v_double_arrow`, logging clearly which theme/icon loaded).
    - `crates/leaf/src/backend/udev/surface.rs` & `drm.rs`:
      - Enable `FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT` on `DrmCompositor::render_frame` when an output displays a single unoccluded fullscreen window (no overlays/popups/layer-shell above it and `SessionLockState::Unlocked`), with automatic fallback to GL compositing if DRM rejects scanout.
      - Query DRM connector `vrr_capable` and dynamically toggle `set_vrr` per `OutputConfig.vrr` (`Off` → false, `On` → true if capable, `OnDemand` → true iff displaying a fullscreen window and capable).
    - `crates/leaf/tests/` & `crates/leaf-config/tests/`:
      - Unit tests for KDL `cursor` and `vrr` parsing/validation, `CursorThemeCache` inheritance & alias resolution (verifying real system xcursor themes load non-fallback cursors when installed), and direct-scanout / VRR-on-demand eligibility predicate tests.
  - **Key Invariants / Acceptance Criteria**:
    - Configured/system xcursor theme renders crisp scaled cursors in live TTY sessions and matches child apps via exported `XCURSOR_THEME`/`XCURSOR_SIZE` (built-in 16×16 bitmap used only when no theme exists or in deterministic `with_fallback_only` pixel tests).
    - Fullscreen direct scanout and VRR (`on-demand`) never activate while session-locked or when overlays/popups are visible, and fall back cleanly if DRM/NVIDIA rejects scanout.
    - `just presubmit` passes cleanly; Tier 3 hardware verification confirms crisp xcursors, fullscreen direct scanout, and VRR on RTX 4070 Ti / LG UltraGear.
  - **Verification Tier**: Tier 3: Bare-Metal TTY / Hardware Gate (`just presubmit` + Tier 1/2 tests + real-hardware TTY check).
  - **Suggested Worktree Name**: `.worktrees/phase4b-scanout-vrr-cursor`
