# Phase 3 Work Plan: Daily-Driver Ecosystem Parity (Standard Wayland Protocols & `waybar`)

Operational work plan for **Phase 3** of [docs/roadmap.md](../roadmap.md): implement the standard Wayland desktop protocols needed to daily-drive `leaf` in place of `sway` on both desktop (NVIDIA RTX 4070 Ti) and laptop (`eDP-1` HiDPI), plus the external `waybar` custom-module integration.

All compositor changes are 100% standard Wayland protocols (zero app-specific hacks) and are **Tier 2 verifiable** via headless `wayland-client` integration tests and offscreen `GlesRenderer` pixel-assertion tests.

**Phase 3 Exit Criteria:** `just presubmit` passes all Tier 1 + Tier 2 tests (including layer-shell z-order, `ext-session-lock` crash-safety opacity, `screencopy` pixel readback, `xdg-output`, `data-control`, `primary-selection`, `idle`, and `xdg-activation`), and native Wayland companion tools (`waybar`, `tofi`, `mako`, `wob`, `swaylock`, `grim`/`slurp`/`farge`, `wl-copy`, `hyprpolkitagent`, `xdg-desktop-portal-wlr`) work cleanly in a live session.

---

- [x] **Batch 1: `zwlr_layer_shell_v1` & Shell Focus Arbiter (`waybar`, `mako`, `wob`, `tofi`, `swaybg`)**
  - **Scope & Primary Files**:
    - `crates/leaf/src/handlers/layer_shell.rs` & `crates/leaf/src/handlers/mod.rs`: Register `WlrLayerShellState` and implement `WlrLayerShellHandler` (`new_layer_surface`, `layer_destroyed`, `new_popup` wired into `PopupManager`, `delegate_layer_shell!(LeafState)`).
    - `crates/leaf/src/state.rs`:
      - Arrange per-output `smithay::desktop::layer_map_for_output(&output)` on surface commit, output resize/scale change, and layer destroy.
      - Push updated non-exclusive `workarea` (`Rect`) into `leaf-core` via `CoreEvent::MonitorGeometryChanged` so tiled/monocle layouts and floating clamping automatically respect `waybar` exclusive zones.
      - Wire `ShellFocusArbiter.exclusive_layer_surface` (highest `Overlay` → `Top` layer surface with `KeyboardInteractivity::Exclusive` on the focused monitor, e.g., `tofi`) and `on_demand_layer_surface` (focused on click inside an `OnDemand` layer surface, cleared on click outside or unmap).
    - `crates/leaf/src/render/mod.rs`: Render layer-shell surfaces in exact z-order per [docs/bsp-model.md](../bsp-model.md#4-layers-tiled-monocle-floating-fullscreen):
      `Background → Bottom → Tiled/Monocle → Floating → Top → Fullscreen → Fullscreen-Transients → Overlay → Popups`.
    - `crates/leaf/src/input/pointer.rs`: Layer-shell pointer hit-testing (respecting input regions so `mako`/`wob` pass clicks through transparent/empty areas while `waybar`/`tofi` receive pointer events).
    - `crates/leaf/tests/headless_wayland.rs` & `crates/leaf/tests/offscreen_render.rs`: Add Tier 2 tests for exclusive-zone `workarea` updates, `Overlay + Exclusive` keyboard focus grab/restore, `OnDemand` click focus, and pixel-assertion z-ordering (`Bottom < Tiled < Top < Fullscreen < Overlay`).
  - **Key Invariants / Acceptance Criteria**:
    - Mapping a `Top` layer surface with `exclusive_zone = 32` shrinks tiled window `configure` rects by 32 logical px; destroying it restores full output `workarea`.
    - Mapping an `Overlay` layer surface with `KeyboardInteractivity::Exclusive` immediately takes keyboard focus away from tiled windows and restores focus cleanly on destroy.
    - Offscreen pixel tests verify exact layer z-ordering and that a fullscreen window covers `Top` (`waybar`) while `Overlay` (`tofi`) renders above fullscreen.
    - `just presubmit` passes cleanly.
  - **Verification Tier**: Tier 2: Headless & Nested Wayland (`just presubmit` + headless `wayland-client` & offscreen pixel tests).
  - **Suggested Worktree Name**: `.worktrees/phase3-layer-shell`

- [ ] **Batch 2: `ext_session_lock_manager_v1` (`swaylock`) & Crash-Safe Lock Security**
  - **Scope & Primary Files**:
    - `crates/leaf/src/handlers/session_lock.rs` & `crates/leaf/src/handlers/mod.rs`: Register `SessionLockManagerState` and implement `SessionLockHandler` (`lock_state`, `lock`, `unlock`, `new_surface`, `delegate_session_lock!(LeafState)`).
    - `crates/leaf/src/state.rs`:
      - Add top-level `SessionLockState` (`Unlocked | Locked { locker, surfaces: HashMap<Output, LockSurface> } | LockedClientDied`) and wire `is_session_locked()` + `ShellFocusArbiter.session_lock_surface`.
      - Detect lock-client crash/disconnect without `unlock_and_destroy` (via `ClientData::disconnected` / resource drop) and transition to `LockedClientDied` — **never** falling back to `Unlocked`.
      - On output hotplug while `!= Unlocked`, configure new output as opaque black until a `lock_surface` is attached for it.
    - `crates/leaf/src/input/mod.rs`, `keybinds.rs`, `pointer.rs`: When `!= Unlocked`, suppress normal keybinds (permit only `allow-when-locked=#true`), cancel any active pointer grab, suppress layer-shell focus, and route keyboard/pointer strictly to the focused output's `lock_surface`.
    - `crates/leaf/src/render/mod.rs`: When `!= Unlocked`, bypass rendering all workspace, floating, fullscreen, and layer-shell surfaces completely — render *only* the output's `lock_surface` (or solid opaque black when missing / `LockedClientDied`).
    - `crates/leaf/tests/headless_wayland.rs` & `crates/leaf/tests/offscreen_render.rs`: Add Tier 2 security tests covering lock/unlock lifecycle, `allow-when-locked` vs suppressed binds, mutating IPC rejection vs read-only `query`, output hotplug while locked, and **abrupt lock-client crash** asserting 100% opaque black framebuffer pixels (zero tiled window pixels leaking).
  - **Key Invariants / Acceptance Criteria**:
    - Desktop surfaces are never rendered underneath a lock surface (even if the lock surface is translucent).
    - Killing the lock client without `unlock_and_destroy` keeps the session locked (`LockedClientDied`) with 100% opaque black output.
    - Mutating IPC requests (`node`, `workspace`, `reload`, `exit`, `layout restore`) are rejected while locked; read-only `query` / `subscribe` remain available.
    - `unlock_and_destroy` cleanly restores desktop rendering, focus, and normal input/IPC.
    - `just presubmit` passes cleanly.
  - **Verification Tier**: Tier 2: Headless & Nested Wayland (`just presubmit` + headless `wayland-client` & offscreen pixel tests).
  - **Suggested Worktree Name**: `.worktrees/phase3-session-lock`

- [ ] **Batch 3: Ecosystem Protocols (`xdg-output`, `screencopy`, `data-control`, `primary-selection`, `xdg-activation`, `idle`), Session Env Export & `waybar` Integration**
  - **Scope & Primary Files**:
    - `crates/leaf/src/state.rs`: Upgrade `OutputManagerState::new()` → `OutputManagerState::new_with_xdg_output::<Self>(&display_handle)` (`zxdg_output_manager_v1`) so `slurp`/`grim`/`xdg-desktop-portal-wlr` receive exact logical output geometry under fractional scaling (`1.5x`, `2x`).
    - `crates/leaf/src/handlers/selection.rs`: Register `DataControlState` (`zwlr_data_control_manager_v1` for `wl-copy`/`wl-paste`/clipboard persistence) and `PrimarySelectionState` (`zwp_primary_selection_v1` for middle-click paste) with `delegate_data_control!` and `delegate_primary_selection!`.
    - `crates/leaf/src/handlers/desktop_protocols.rs`: Register `XdgActivationState` (`xdg_activation_v1` — focus/activate target window on valid token), `IdleInhibitManagerState` (`zwp_idle_inhibit_manager_v1`), and `IdleNotifierState` (`ext_idle_notifier_v1`, notified on keyboard/pointer/touch/switch activity and respecting active idle inhibitors on visible surfaces).
    - `crates/leaf/src/handlers/screencopy.rs`: Implement `zwlr_screencopy_manager_v1` (`capture_output` and `capture_output_region` into `wl_shm` buffers via `GlesRenderer` frame readback, respecting `overlay_cursor` and `SessionLockState` — capturing only the locked framebuffer / opaque black when locked, never leaking desktop windows).
    - `crates/leaf/src/main.rs` & `crates/leaf/src/config_reload.rs`: On non-headless startup, export `WAYLAND_DISPLAY` and `XDG_CURRENT_DESKTOP=leaf` via best-effort non-blocking `dbus-update-activation-environment --systemd WAYLAND_DISPLAY XDG_CURRENT_DESKTOP` so `hyprpolkitagent` and `xdg-desktop-portal-*` connect cleanly.
    - `contrib/waybar/leaf-waybar.sh` & `contrib/waybar/README.md`: Lightweight `waybar` custom-module script consuming `leafctl subscribe workspace focus mode` and emitting `waybar` JSON (active workspaces, `tiled`/`monocle` indicator, current keybinding mode).
    - `crates/leaf/tests/headless_wayland.rs` & `crates/leaf/tests/offscreen_render.rs`: Add Tier 2 tests verifying:
      - `zxdg_output_v1` logical size/position at `1.5x` (`2256x1504` → `1504x1003`) and `2x` (`3840x2160` → `1920x1080`).
      - `zwlr_data_control_v1` and `zwp_primary_selection_v1` set/read roundtrips.
      - `zwlr_screencopy_v1` full-output and sub-region pixel readback (plus opaque black verification while session-locked).
      - `ext_idle_notifier_v1` `idled`/`resumed` transitions and `zwp_idle_inhibit_v1` suppression.
      - `xdg_activation_v1` token request and window focus activation.
  - **Key Invariants / Acceptance Criteria**:
    - All standard protocols cleanly registered and verified via headless `wayland-client` tests.
    - `zwlr_screencopy_v1` strictly honors `SessionLockState` (zero desktop pixel leakage while locked or in `LockedClientDied`).
    - Phase 3 exit criteria fully met (`just presubmit` green across all workspace crates).
  - **Verification Tier**: Tier 2: Headless & Nested Wayland (`just presubmit` + headless `wayland-client` & offscreen pixel tests).
  - **Suggested Worktree Name**: `.worktrees/phase3-ecosystem-protocols`
