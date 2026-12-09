# HUD Orthogonal Window Collection — Implementation Plan

Introduce the **HUD** (Heads-Up Display) as `leaf`'s third and final orthogonal window collection alongside **Workspaces** (virtual task spaces) and **The Ring** (focus-following modal 1-at-a-time utility carousel).

## Architectural Summary

- **Concept**: A physical-monitor-anchored, multi-window floating composition for ambient/cross-cutting concerns (PiP videos, live dashboards, calls, timers). Windows are pinned/unpinned (`hud-toggle-window`, default `p` in Layout/Quasi-Layout mode) and the entire HUD is shown/hidden as a unit (`hud-toggle`, default `backslash` in Layout/Quasi-Layout mode).
- **Layering (bottom → top)**:
  1. Background & Bottom `wlr-layer-shell`
  2. Tiled / Monocle
  3. Workspace Floating
  4. **HUD** (above workspace floating & monocle; below Top `wlr-layer-shell`, `workspace.fullscreen`, and The Ring)
  5. Top `wlr-layer-shell` (`waybar`, `mako`)
  6. `workspace.fullscreen` (+ fullscreen transients)
  7. The Ring (`above_fullscreen: true`)
  8. Overlay `wlr-layer-shell` (`tofi`) & `xdg_popup`s
- **Physical-Monitor Anchoring & Hotplug**:
  - Each HUD window stores its preferred physical `hud_output: Option<String>` and `workarea`-relative `floating_rect`.
  - When `hud_output` is connected, the window renders on that monitor. If `hud_output` disconnects while other monitors remain connected, `effective_hud_monitor(wid)` falls back deterministically (and **focus-independently**) to the first connected monitor in canonical spatial order `(m.geometry.x, m.geometry.y, mid.to_ffi())` (matching `crates/leaf-core/src/monitor.rs`), clamped to `workarea`, while preserving `hud_output` so reconnecting that display restores it automatically unless the user drags it onto another monitor.
  - Dragging a HUD window across physical monitors (`Mod4 + left-drag`) updates `hud_output` and converts `floating_rect` to the new monitor's `workarea` coordinates atomically via `CoreAction::SetHudOutput`.
- **Lifecycle & Focus**:
  - Pinning a tiled or floating window moves it into `State.hud` (`workspace = None`, `floating = true`, `hud_output = Some(output_name)`), clears `ws.fullscreen` if needed, and auto-shows the HUD when `config.hud_show_on_add` is `true` (default `#true`).
  - Unpinning a HUD window drops it into its effective monitor's `active_workspace.floating` at its exact `floating_rect` and focuses `FocusTarget::Floating(wid)`.
  - Toggling HUD visibility on does **not** steal focus; hiding while a HUD window is focused falls back cleanly to `focused_monitor.active_workspace`'s derived window.
  - Clicking a HUD window focuses it, raises it within `State.hud`, clears urgency, clears `ring_focused`, and updates `focused_monitor` to its effective monitor.
  - Switching workspaces (including pressing the already-active workspace key), moving workspaces to another output, focusing a workspace target/monitor, entering fullscreen on the HUD window's monitor, or activating the Ring clears `hud_focused`.
  - Transients (`transient_for`) spawned by a HUD window open as normal floating windows on the monitor's active workspace (matching existing transient placement rules).
- **Theming**: Dedicated `hud-border` and `hud-focused-border` colors in `theme {}` so HUD windows are visually unmistakable from workspace floating windows in both Passthrough and Layout mode.

---

## Batches

- [x] **Batch 1: `leaf-core` — HUD State Machine, Physical-Monitor Anchoring, Layout & Property Invariants**
  - **Scope & Primary Files**:
    - `crates/leaf-core/src/window.rs`: Add `pub hud_output: Option<String>` to `Window` (invariant: `None` for non-HUD windows; `Some(output_name)` for HUD windows pinned while a monitor exists, or `None` only if pinned in 0-monitor mode until a monitor connects/drags it). Update doc comments on `Window.workspace`.
    - `crates/leaf-core/src/types.rs`: Add `pub hud_show_on_add: bool` to `CoreConfig` (default `true`).
    - `crates/leaf-core/src/rules.rs`: Add `pub hud: Option<bool>` to `RuleAction` with `merge_fallback` support.
    - `crates/leaf-core/src/action.rs`: Add `CoreAction::HudToggle`, `CoreAction::HudToggleWindow { target: Option<NodeSelector> }`, and `CoreAction::SetHudOutput { window_id: WindowId, output_name: String, rect: Rect }`.
    - Lockstep workspace compile-preservation edits (so Batch 1 passes `just presubmit` independently):
      - `crates/leaf-ipc/src/action.rs` (`format_core_action`): Add exhaustive match arms for `HudToggle`, `HudToggleWindow`, and `SetHudOutput`.
      - `crates/leaf-config/src/schema.rs` (`Config::to_core_config`): Initialize `hud_show_on_add: true` (wired to `self.general.hud_show_on_add` in Batch 2).
    - `crates/leaf-core/src/state.rs`:
      - Add `pub hud: Vec<WindowId>`, `pub hud_visible: bool`, `pub hud_focused: Option<WindowId>` to `State`.
      - Helpers:
        - `is_hud_window(&self, wid: WindowId) -> bool`
        - `effective_hud_monitor(&self, wid: WindowId) -> Option<MonitorId>`: matches `win.hud_output` against connected monitors; falls back focus-independently to the first connected monitor in canonical spatial order `(m.geometry.x, m.geometry.y, mid.to_ffi())`.
        - `monitor_for_window(&self, wid: WindowId) -> Option<MonitorId>`: for HUD windows, return `self.hud_visible.then(|| self.effective_hud_monitor(wid)).flatten()` (automatically drives visibility, `reconcile_suspended_states`, `wl_surface::enter`/`leave`, `foreign_toplevel`, `image_capture`, `pointer_constraints`, and grab invalidation).
        - `activate_hud_window(&mut self, wid: WindowId) -> Vec<Effect>`: shows HUD (`hud_visible = true`), clears `ring_focused`, raises `wid` to top of `hud`, updates `focused_monitor` to `effective_hud_monitor(wid)`, sets `hud_focused = Some(wid)`, clears urgency, and emits configures/redraws/focus effects (used by `focus_most_recent_urgent` and shell activation protocols).
      - Implement `HudToggle`: no-op when `hud.is_empty()`; flips `hud_visible` without stealing focus; clears `hud_focused` when hiding; emits configures/redraws for affected monitors.
      - Implement `HudToggleWindow`:
        - On workspace tiled window: compute the leaf's current `frame_rect` via `compute_workspace_layout` **before** calling `remove_tiled_leaf(src_ws, nid)`, convert to workarea-relative coords `(frame.x - workarea.x, frame.y - workarea.y, frame.width, frame.height)` (falling back to `win.last_floating_rect.unwrap_or(default_floating_rect)` if `src_ws` is unviewed), detach from tree, call `gc_workspace_if_eligible(src_ws)`, clear `ws.fullscreen` if needed, set `floating = true`, `workspace = None`, `hud_output`, push to `hud`, auto-show if `config.hud_show_on_add`, and focus HUD window if it was focused (and HUD is now visible).
        - On workspace floating window: detach from `ws.floating`, clear `ws.fullscreen` if needed, call `gc_workspace_if_eligible(src_ws)`, keep exact `floating_rect`, push to `hud`, auto-show if `config.hud_show_on_add`, and focus HUD window if it was focused (and HUD is now visible).
        - On Ring window: detach from `ring` (repairing `ring_index`/`ring_monitor`/`ring_focused`), push to `hud` anchored to `focused_monitor`, auto-show if `config.hud_show_on_add`.
        - On HUD window: remove from `hud`, insert into `effective_hud_monitor(wid)`'s `active_workspace.floating` (or fallback workspace in 0-monitor mode) at exact `floating_rect`, set `FocusTarget::Floating(wid)`, clear `hud_focused`, and reset `hud_visible = false` if `hud` becomes empty.
      - Symmetric Ring interop: update `add_window_to_ring` so `RingToggleWindow` on a HUD window cleanly moves it from `hud` → `ring` (updating `hud_focused` / `hud_visible`).
      - Implement `SetHudOutput`: updates `win.hud_output = Some(output_name)` and `win.floating_rect = rect.clamp_min_one()` for a HUD window, updates `focused_monitor` if `hud_focused == Some(wid)`, and emits configures/redraws on old and new monitors.
      - Update `derived_focused_window()` priority: `ring_focused` > `hud_focused` (when `hud_visible` and active on a connected monitor) > `focused_monitor.active_workspace`.
      - Update `AddOneShotRule`: reject `rule.action.ring == Some(true) && rule.action.hud == Some(true)` with `CoreError::InvalidRule`.
      - Update `WindowPending` / `WindowActivated` / `WindowUnmapped` for `rule.hud == Some(true)` (stage 1 placement into `hud`, stage 2 auto-show if `hud_show_on_add`, urgency clearing on focus, unmap cleanup & empty-HUD reset).
      - Update `PointerFocusWindow` on HUD windows (raise in `hud`, update `focused_monitor`, set `hud_focused`, clear `ring_focused` & `urgent`).
      - Clear `hud_focused` on: `FocusWorkspace` (even when `ws_changed == false`!), `FocusWorkspaceNext`, `FocusWorkspacePrev`, `MoveWorkspaceToOutput`, `FocusMonitor`, `Focus { direction }` (on workspace), `RingToggle` / `RingPrev` / `RingNext`, and when `ToggleFullscreen` or `WindowActivated` (`fullscreen_on_activate`) activates fullscreen on `effective_hud_monitor(hud_wid)`.
      - Update `MonitorRemoved` / `MonitorAdded`: clear `hud_focused` if `hud_focused`'s effective monitor changes away from `focused_monitor` or if 0 monitors remain; emit `ConfigureWindow` and `RequestRedraw` on both old fallback and reconnected monitors when `hud_visible`.
      - Update `MonitorGeometryChanged` and `ConfigUpdated` to emit `ConfigureWindow` for visible HUD windows on affected monitors.
      - Extend `MoveFloating`, `SetFloatingRect`, `FloatingSizeCommitted`, `Resize`, `Close`, `ToggleFloating` (no-op on HUD; use `hud-toggle-window` to unpin), `ToggleFullscreen` (no-op on HUD), `MoveToWorkspace` (no-op on HUD), `FloatingReorder` (no-op on HUD, matching Ring), and `FocusUrgent` (calls `activate_hud_window`) with explicit `is_hud_window(wid)` branches.
    - `crates/leaf-core/src/layout.rs`:
      - In `compute_layout`: when `state.hud_visible`, append all `Active` HUD windows with `effective_hud_monitor(wid) == Some(monitor_id)` to `layout.floating` in `state.hud` z-order (after workspace floating, before Ring) with `above_fullscreen: false`.
    - `crates/leaf-core/src/focus.rs` & `crates/leaf-core/src/layers.rs`: Ensure floating move/resize/focus helpers handle HUD membership cleanly (including `FocusDirection::ToggleLayer` from a HUD window returning focus to the workspace's tiled layer).
    - `crates/leaf-core/src/invariants.rs`:
      - Extend window-exclusivity check to `tiled ⊕ ws.floating ⊕ ring ⊕ hud`.
      - Update the `always_above` ordering check in `layout.floating` to skip `self.is_in_ring(fl.window_id) || self.is_hud_window(fl.window_id)`.
      - Add HUD integrity invariants: `hud.is_empty() => !hud_visible && hud_focused.is_none()`, every HUD member has `workspace == None && floating == true`, `!(ring_focused && hud_focused.is_some())`, and `hud_focused == Some(wid) => hud_visible && hud.contains(&wid) && effective_hud_monitor(wid) == focused_monitor`.
    - `crates/leaf-core/tests/dispatch_and_lifecycle.rs` & `crates/leaf-core/tests/proptest_invariants.rs`: Unit tests for every HUD transition, hotplug fallback/restore, fullscreen occlusion focus-clear, Ring ↔ HUD interop, and randomized `proptest` action generators including `HudToggle`, `HudToggleWindow`, and `SetHudOutput`.
  - **Key Invariants / Acceptance Criteria**:
    - `leaf-core` remains 100% pure (zero Smithay/IO dependencies).
    - `just presubmit` passes across the entire workspace including extended `proptest` invariants.
  - **Verification Tier**: Tier 1: Host
  - **Suggested Worktree Name**: `.worktrees/hud-core`

- [x] **Batch 2: `leaf-ipc`, `leaf-config` & `leafctl` — Protocol, KDL Schema, Theme, Default Keybinds & CLI**
  - **Scope & Primary Files**:
    - `crates/leaf-ipc/src/snapshot.rs`, `crates/leaf-ipc/src/protocol.rs`, `crates/leaf-ipc/src/lib.rs`:
      - Add `in_hud: bool` and `hud_output: Option<String>` to `WindowSnapshot` (and include HUD windows in `snapshot_windows` unfiltered results; optionally support `hud_only: bool` on `Query::Windows`, updating `crates/leaf/tests/e2e_phase1.rs` if added).
      - Add `HudSnapshot { visible: bool, focused_window: Option<WindowId>, windows: Vec<WindowSnapshot> }`.
      - Add `Query::Hud` and `ResponseData::Hud(HudSnapshot)` and handle it in `execute_query`.
      - Update `FocusedSnapshot` if needed to reflect HUD focus cleanly.
    - `crates/leaf-config/src/schema.rs`, `crates/leaf-config/src/parser/actions.rs`, `crates/leaf-config/src/parser/blocks.rs`, `crates/leaf-config/src/lib.rs`:
      - Add `GeneralConfig::hud_show_on_add: bool` (`hud-show-on-add`, default `true`) wired into `Config::to_core_config`.
      - Add `ThemeConfig::hud_border: Color` and `ThemeConfig::hud_focused_border: Color` (KDL `hud-border`, `hud-focused-border`) with cohesive defaults matching the existing Nord palette.
      - Parse `hud #true|#false` in `window-rule` blocks and validate mutual exclusion when both `ring #true` and `hud #true` are set in the same rule.
      - Parse `hud-toggle` and `hud-toggle-window` keybind actions.
      - Wire default bindings inside `mode "layout"` only (matching Ring's `minus`/`[`/`]` placement under `quasi-modifier "Mod4"`): `p { hud-toggle-window }` and `backslash { hud-toggle }` in both `FALLBACK_CONFIG_KDL` (`schema.rs`) and `contrib/config.kdl`.
      - Add parser/validator/round-trip tests in `crates/leaf-config/tests/config_parsing.rs` and `crates/leaf-config/tests/fixtures/full-config.kdl`.
    - `crates/leafctl/src/cli.rs`, `crates/leafctl/src/format.rs`, `crates/leafctl/src/main.rs`, `crates/leafctl/tests/cli_integration.rs`:
      - Add `leafctl hud toggle` and `leafctl hud toggle-window [--window <id>]`.
      - Add `leafctl query hud` and `ResponseData::Hud` formatting in `format.rs`.
      - Update `format.rs` window listing so HUD windows display `ws=hud` and `[hud]` badge instead of falling back to `"ring"`.
      - Add `--hud` flag to `leafctl rule add`.
      - Add CLI parsing and formatting tests in `crates/leafctl/tests/cli_integration.rs`.
  - **Key Invariants / Acceptance Criteria**:
    - `leaf-ipc`, `leaf-config`, and `leafctl` remain 100% Smithay-free.
    - Atomic config validation rejects invalid HUD colors or conflicting `ring #true` + `hud #true` rules cleanly.
    - `just presubmit` passes.
  - **Verification Tier**: Tier 1: Host
  - **Suggested Worktree Name**: `.worktrees/hud-ipc-config`

- [ ] **Batch 3: `leaf` (Smithay Shell) — HUD Rendering, Borders, Cross-Monitor Drag, Protocol Wiring & Tier 2 Tests**
  - **Scope & Primary Files**:
    - `crates/leaf/src/render/mod.rs`:
      - Update `ws_focused_window` derivation so `state.core.hud_focused` on `monitor_id` resolves as the monitor's focused window (removing focused border from workspace windows while a HUD window is focused).
      - Update `window_border_color` for HUD windows with explicit precedence: `urgent` > `theme.hud_focused_border` (when focused) > `theme.hud_border` (when unfocused), visible in both Passthrough and Layout/Visual/Resize modes so HUD windows are always visually distinct from workspace floats.
      - Verify strict z-order: `Tiled/Monocle` → `Workspace Floating` → `HUD` → `Top wlr-layer-shell` → `Fullscreen` (+ fullscreen transients) → `The Ring` → `Overlay wlr-layer-shell` & `xdg_popup`s.
    - `crates/leaf/src/render/frame_callbacks.rs` & `crates/leaf/src/state/mod.rs`:
      - Update fullscreen occlusion checks (`has_occluded_windows` in `frame_callbacks.rs` and `request_window_redraw` in `state/mod.rs`) so HUD windows (`above_fullscreen: false`) on a monitor whose active workspace has `fullscreen.is_some()` are treated as occluded (suppressing redraws to preserve direct scanout, while throttling frame callbacks).
    - `crates/leaf/src/input/pointer/grab.rs` & `crates/leaf/src/state/effects.rs`:
      - In `MoveFloating` motion handling: when dragging a HUD window and the pointer crosses onto another monitor (`monitor_at`), compute the new monitor's `workarea`-relative `floating_rect`, emit `CoreAction::SetHudOutput`, and reset the grab's delta anchor (`start_pos = pos; last_applied_dx = 0; last_applied_dy = 0;`) so subsequent motion deltas never double-apply or drift.
      - Add `CoreAction::HudToggle | CoreAction::HudToggleWindow { .. }` to `may_hide_window` in `state/effects.rs` so hiding/unpinning a HUD window mid-drag cancels any active grab cleanly via `cancel_grab_if_invalidated`.
      - Verify `ResizeFloating` works seamlessly on HUD windows.
    - Shell & protocol integration (auditing all Ring / `workspace == None` touchpoints):
      - `crates/leaf/src/handlers/desktop_protocols.rs`: guard startup-token workspace placement with `!self.core.is_hud_window(wid)` (so `xdg_activation_v1` tokens don't yank `hud #true` windows out of the HUD) and wire activation requests for HUD windows to `activate_hud_window`.
      - `crates/leaf/src/handlers/xwayland.rs`: guard `_NET_STARTUP_ID` workspace placement with `!self.core.is_hud_window(wid)` and wire `_NET_ACTIVE_WINDOW` for HUD windows to `activate_hud_window`.
      - `crates/leaf/src/handlers/foreign_toplevel.rs`: wire `zwlr_foreign_toplevel_handle_v1::Activate` for HUD windows to `activate_hud_window` and verify minimized/output state.
      - Audit `state/focus.rs`, `state/outputs.rs`, `render/cursor.rs`, `handlers/image_capture.rs`, `handlers/pointer_constraints.rs`, and `handlers/toplevel_drag.rs` for any remaining `workspace.is_none()` / `is_in_ring` assumptions.
    - Tier 2 integration & render tests:
      - `crates/leaf/tests/headless_wayland.rs`: pin/unpin tiled & floating windows, show/hide HUD without stealing focus, workspace-switch persistence & focus drop, fullscreen occlusion suppressing HUD redraws, multi-monitor anchoring + disconnect fallback + reconnect restore, cross-monitor pointer drag re-anchoring, `xdg_activation_v1` / `foreign_toplevel` activation, and IPC `leafctl hud` & `query hud`.
      - `crates/leaf/tests/offscreen_render.rs`: pixel-assertion tests verifying HUD renders above workspace floating, below `workspace.fullscreen`, below The Ring, and renders its distinct HUD border colors in both Passthrough and Layout mode.
  - **Key Invariants / Acceptance Criteria**:
    - All Tier 1 + Tier 2 checks pass via `just presubmit` (including headless Wayland and offscreen `llvmpipe` pixel-assertion tests).
    - Session lock (`ext-session-lock-v1`) continues to hide HUD surfaces cleanly.
  - **Verification Tier**: Tier 2: Headless/Nested Wayland
  - **Suggested Worktree Name**: `.worktrees/hud-shell`

- [ ] **Batch 4: Canonical Docs, User Book & Manpages**
  - **Scope & Primary Files**:
    - `docs/tiling-model.md`: Document the HUD in §1 Top-Level Entities, §4 Layer Stack (between Workspace Floating and Top `wlr-layer-shell` / Fullscreen / Ring), §5 Window Rules (`hud`), and §6 Core Invariants.
    - `docs/interaction-model.md`: Add HUD bindings (`p`, `\`) to §2 Tight Keyboard Vocabulary and visual border cues to §6.
    - `docs/config-and-ipc.md`: Document `hud-show-on-add`, `hud-border` / `hud-focused-border`, `hud #true` window rule, `hud-toggle` / `hud-toggle-window` binds, and `leafctl hud` / `leafctl query hud`.
    - `docs/man/leaf-config.5` & `docs/testing/core.md`: Update manpage and core testing checklist.
    - `book/src/SUMMARY.md`, `book/src/reference/configuration.md`, `book/src/reference/keymap.md`, `book/src/reference/leafctl.md`, and a dedicated HUD tutorial section/lesson alongside The Ring.
  - **Key Invariants / Acceptance Criteria**:
    - All docs and book references match the implemented schema, keybinds, and CLI subcommands verbatim.
    - `just presubmit` passes.
  - **Verification Tier**: Tier 1: Host
  - **Suggested Worktree Name**: `.worktrees/hud-docs`
