# Phase 4a Work Plan: XWayland & Gaming Pointer Protocols

Operational work plan for the XWayland portion of **Phase 4** of [docs/roadmap.md](../roadmap.md), focused on making Steam, Steam/Proton games, and legacy X11 apps (`feh`, `Farge`, dialogs) work seamlessly in a daily-driver `leaf` session.

*(Post-daily-driver polish items — multi-monitor polish, damage tracking optimizations, packaging, backdrop blur — are intentionally deferred and will be tackled as needed.)*

**Exit Criteria:** `just presubmit` passes all Tier 1 + Tier 2 tests; Steam launches cleanly via XWayland with properly positioned dropdown menus/popups, clipboard sync, X11 window rules, and working `pointer-constraints` + `relative-pointer` in 3D/FPS games.

---

- [x] **Batch 1: XWayland Server, `ManagedWindow` Adapter, Override-Redirect Popups & X11 Clipboard Sync**
  - **Scope & Primary Files**:
    - `Cargo.toml`: Enable Smithay `"xwayland"` feature.
    - `crates/leaf/src/state.rs`:
      - Refactor the compositor's per-`WindowId` surface table from `ToplevelSurface` to a shell-only enum `ManagedWindow::Wayland(ToplevelSurface) | ManagedWindow::X11(X11Surface)` (updating `render/mod.rs`, `input/pointer.rs`, `ipc/server.rs`, and `state.rs` in lockstep; **`leaf-core` remains untouched and 100% pure**).
      - Add `xwayland_shell_state: XWaylandShellState`, `xwm: Option<X11Wm>`, `xwayland_display: Option<u32>`, and `override_redirect_windows: Vec<X11Surface>`.
      - Export `DISPLAY=:<n>` to all spawned child processes and `dbus-update-activation-environment --systemd WAYLAND_DISPLAY XDG_CURRENT_DESKTOP DISPLAY`.
    - `crates/leaf/src/handlers/xwayland.rs` & `crates/leaf/src/handlers/mod.rs`:
      - Eagerly spawn `/usr/bin/Xwayland` in rootless mode at startup (when non-headless; with automatic respawn on unexpected exit) and attach `X11Wm` on `calloop`.
      - Implement `XWaylandShellHandler` (`delegate_xwayland_shell!(LeafState)`) and `XwmHandler`:
        - **Managed X11 windows**: Extract `WM_CLASS` (`class` → `app_id`, `instance`), `WM_NAME` (`title`), `WM_WINDOW_ROLE` (`role`), `_NET_WM_WINDOW_TYPE` (`window_type`), `WM_TRANSIENT_FOR` (`transient_for`), and `is_xwayland: true` into `leaf-core`'s `WindowMeta`. Feed `map_request` / property updates / `unmapped_window` / `destroyed_window` into the existing `leaf-core` lifecycle.
        - **Global X11 coordinates & HiDPI scaling**: Pass global logical coordinates `(monitor.geometry.x + slot.x, monitor.geometry.y + slot.y)` to `x11_surface.configure(...)` so Steam menus/popups align with their parent window; configure XWayland coordinate scaling consistently across HiDPI (`scale 1.5` / `scale 2`) outputs.
        - Handle X11 client requests: `configure_request` (respecting floating vs tiled policy), `fullscreen_request` / `unfullscreen_request`, `move_request`, `resize_request`, `maximize_request`.
        - **Override-redirect (OR) windows**: Track `is_override_redirect() == true` surfaces in `override_redirect_windows` (bypassing `leaf-core` tiling completely); render them in `crates/leaf/src/render/mod.rs` above tiled/floating/fullscreen windows at their self-requested global X11 `(x, y)` coordinates (strictly bypassed when `SessionLockState != Unlocked`); hit-test them in `crates/leaf/src/input/pointer.rs` without stealing tiling focus.
        - **Clipboard & Primary Selection sync**: Wire `XwmHandler` selection hooks (`new_selection`, `send_selection`, `allow_selection_access`, `cleared_selection`) to `DataDeviceState` and `PrimarySelectionState`.
    - `crates/leaf/tests/`: Add unit tests for X11 `WindowMeta` extraction & rule matching (`instance="feh"`, `window_role="dialog"`, `is_xwayland=true`) and `ManagedWindow` dispatch, plus an automated XWayland bring-up smoke test (verifying `XWayland::spawn` → `DISPLAY` → `X11Wm` ready when `/usr/bin/Xwayland` is available).
  - **Key Invariants / Acceptance Criteria**:
    - `leaf-core` stays 100% pure with zero X11/Smithay dependencies.
    - Managed X11 windows tile, float, fullscreen, match KDL `window-rule`s (`class`, `instance`, `role`, `window_type`), and receive accurate global `(x, y)` coordinates.
    - Override-redirect popups render at their requested coordinates without corrupting the tiling tree and never render while `SessionLockState != Unlocked`.
    - Copy/paste works bidirectionally between X11 and Wayland clients.
    - `just presubmit` passes cleanly.
  - **Verification Tier**: Tier 2: Headless & Nested Wayland (`just presubmit` + XWayland smoke test, plus manual Steam verification in a live session).
  - **Suggested Worktree Name**: `.worktrees/phase4-xwayland`

- [ ] **Batch 2: Gaming Pointer Protocols (`zwp_pointer_constraints_v1` & `zwp_relative_pointer_manager_v1`)**
  - **Scope & Primary Files**:
    - `crates/leaf/src/handlers/pointer_constraints.rs` & `crates/leaf/src/handlers/mod.rs`: Register `PointerConstraintsState` (`PointerConstraintsHandler`, `delegate_pointer_constraints!(LeafState)`) and `RelativePointerManagerState` (`delegate_relative_pointer!(LeafState)`).
    - `crates/leaf/src/state.rs`: Store `pointer_constraints_state` and `relative_pointer_manager_state`; deactivate active constraints automatically on keyboard/pointer focus change, window unmap, or `SessionLockState != Unlocked`.
    - `crates/leaf/src/input/pointer.rs`, `crates/leaf/src/backend/udev/input.rs`, `crates/leaf/src/backend/winit.rs`:
      - Forward `RelativeMotionEvent` (`delta`, `delta_unaccel`, `utime`) through Smithay's `PointerHandle::relative_motion` on every pointer motion event.
      - Enforce active `PointerConstraint::Locked` (keep logical pointer position pinned while continuing to deliver `RelativeMotionEvent`s; honor `cursor_position_hint` on unlock) and `PointerConstraint::Confined` (clamp pointer movement inside the surface's constraint region).
      - Ensure compositor keybindings (workspace switching, `Mod4+w`, VT switching) remain responsive even while a game holds a pointer lock so the user can never be trapped.
    - `crates/leaf/tests/headless_input.rs` (or `headless_wayland.rs`): Add Tier 2 headless `wayland-client` integration tests verifying:
      - `zwp_relative_pointer_v1` receives relative deltas on synthetic pointer motion.
      - `zwp_locked_pointer_v1` pins pointer coordinates while continuing to deliver relative motion, and releases cleanly on focus change or session lock.
      - `zwp_confined_pointer_v1` clamps pointer coordinates to the confined region.
  - **Key Invariants / Acceptance Criteria**:
    - Relative motion events fire accurately in both `udev` (`libinput` unaccelerated deltas) and `winit`/headless backends.
    - Locked/confined constraints never leak across focus switches, window unmaps, or session locks, and never block compositor keybindings.
    - `just presubmit` passes cleanly across all workspace crates.
  - **Verification Tier**: Tier 2: Headless & Nested Wayland (`just presubmit` + headless `wayland-client` constraint/relative-pointer tests).
  - **Suggested Worktree Name**: `.worktrees/phase4-pointer-constraints`
