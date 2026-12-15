# Upstream Compositor Issue Tracker Audit

Running log of real, verified gaps in `leaf` discovered by mining closed bug reports and PRs from `niri`, `sway`, `cosmic-comp`, `Smithay`, and `xwayland-satellite`, cross-referenced against `leaf` (baseline: `v0.5.1`).

## Categories

- [x] **1. XWayland** (`sway`, `cosmic-comp`, `Smithay`, `xwayland-satellite`)
- [x] **2. Wayland Protocols & Client Quirks** (`niri`, `sway`)
- [x] **3. DRM / NVIDIA / Hotplug & Suspend-Resume** (`niri`, `Smithay`)
- [x] **4. Input, Keyboard & Session Lock** (`niri`, `sway`)
- [x] **5. Defensive Robustness & Crash/Panic Prevention** (`niri`, `Smithay`)

---

## Category 1: XWayland

### Actionable Gaps

- [x] **X11-1: XShape click-through override-redirect windows eat pointer input**
  - **Source:** `sway` / `Smithay` XWayland input-region handling (X11 OSDs, overlays, shadow windows, Discord/Steam/Zoom click-through helpers set an empty `XShapeInput` region, which XWayland translates to an empty `wl_surface.set_input_region`).
  - **Location:** `crates/leaf/src/input/pointer/hit_test.rs:554-578` (`hit_test_override_redirect`).
  - **Root Cause:** After `utils::under_from_surface_tree(...)` rejects a point via `wl_surface` input region, `hit_test_override_redirect` unconditionally falls back to `rect_contains_f64(global_rect, pos)`. Any non-0-opacity OR window with an empty input region blocks pointer events.
  - **Fix Direction:** Only use the `global_rect` fallback when the surface has no committed buffer yet; when a buffer is attached, trust `under_from_surface_tree`.

- [x] **X11-2: Missing ICCCM §4.1.5 synthetic `ConfigureNotify` on floating & fullscreen-floating `ConfigureRequest`**
  - **Source:** `sway` / `cosmic-comp#3096`, `cosmic-comp#2368` (Wine/Proton, Java, and GTK X11 clients stall or desync when a `ConfigureRequest` produces no `ConfigureNotify`).
  - **Location:** `crates/leaf/src/handlers/xwayland.rs:1014-1078` (`configure_request`).
  - **Root Cause:**
    1. A mapped floating window sending `ConfigureRequest` with only `reorder` (or geometry that clamps to its current `floating_rect`) triggers no `ConfigureWindow` effect and never receives a synthetic `ConfigureNotify` (`window.configure(None)`).
    2. A floating X11 window that is currently fullscreen (`ws.fullscreen == Some(win_id)`) still takes the `is_floating` branch, mutating `floating_rect` underneath fullscreen instead of re-asserting the fullscreen slot rect via `window.configure(slot)`.
  - **Fix Direction:** Treat `ws.fullscreen == Some(win_id)` in the non-floating (slot-locked) branch, and whenever a floating `ConfigureRequest` does not emit a new `ConfigureWindow` configure, send a synthetic `ConfigureNotify` (`window.configure(None)`).

- [x] **X11-3: Override-redirect popups cannot receive keyboard input when a Wayland window has focus**
  - **Source:** `sway` `or_wants_focus` + *"pass focus to previous unmanaged surface on unmap"* (X11 tray menus opened from Waybar, `dmenu`/`rofi` X11, Wine/Java/Steam popups opened while a Wayland client holds keyboard focus).
  - **Location:** `crates/leaf/src/input/pointer/hit_test.rs:539-580`, `crates/leaf/src/state/focus.rs:204-216`.
  - **Root Cause:** XWayland only delivers keystrokes to X11 clients when *some* XWayland surface holds Wayland `wl_keyboard` focus. Because OR windows never acquire keyboard focus in `leaf`, keyboard navigation (`Esc`, arrows, typing) in an X11 OR popup fails whenever a Wayland surface had focus.
  - **Fix Direction:** Track an OR keyboard-focus override stack (gated on `or_wants_focus`: non-tooltip/dnd/notification OR windows with `input_model != None`) in the focus arbiter, restoring previous focus on OR unmap/destroy.

- [x] **X11-4: X11 internal stacking order diverges from `leaf`'s visual stacking order**
  - **Source:** `sway#7608`, `sway#7974` (XWayland uses X11's internal stacking order for `QueryPointer`, X11 grabs, XDND drop-target routing, and sibling-relative OR stacking).
  - **Location:** `crates/leaf/src/state/effects.rs:438-443`.
  - **Root Cause:** `leaf` only calls `xwm.raise_window(...)` when `cfg.activated` is true. `FloatingReorder::Below`/`Bottom`, `_NET_WM_STATE_ABOVE`, or monocle/fullscreen occlusion while a Wayland window is focused leave X11's internal stacking stale.
  - **Fix Direction:** Sync X11 stacking order (`update_stacking_order_upwards` / `update_stacking_order_downwards`) whenever floating z-order or visible X11 stacking changes.

- [x] **X11-5 (Minor): Post-map `WM_HINTS.input` changes do not update `focus_on_activate`**
  - **Location:** `crates/leaf/src/handlers/xwayland.rs:854-858`, `crates/leaf/src/handlers/xwayland.rs:1188-1202`.
  - **Root Cause:** `WmInputModel::None` is checked on `map_window_request`, but `property_notify(WmWindowProperty::Hints)` does not refresh `win.focus_on_activate`.
  - **Fix Direction:** Re-sync `win.focus_on_activate` from `window.input_model() != WmInputModel::None` on `WmWindowProperty::Hints` (and `Protocols` if exposed).

### Watch-list (not actioning unless observed)

- `_JAVA_AWT_WM_NONREPARENTING=1` for legacy Java/Swing apps (left to user `environment {}` config).
- `_GTK_FRAME_EXTENTS` progressive shrinking (handled internally by Smithay's `X11Surface`; watch only if observed).

---

## Category 2: Wayland Protocols & Client Quirks

### Actionable Gaps

- [x] **WL-1: `maximize_request` / `unmaximize_request` send `configure` before initial commit**
  - **Source:** `xdg-shell` spec / `niri` / `Smithay` (Chromium, Qt, GTK, and SDL clients call `set_maximized` during window creation before the initial empty `wl_surface.commit`).
  - **Location:** `crates/leaf/src/handlers/xdg_shell.rs:316-318` (`unmaximize_request`) and inherited Smithay default `XdgShellHandler::maximize_request` (which calls `surface.send_configure()` unconditionally).
  - **Root Cause:** Sending `configure` before the initial commit violates `xdg-shell`, delivers a premature `0×0` configure, and causes Stage 1 (`is_remap = toplevel.is_initial_configure_sent()` at `xdg_shell.rs:561`) to misclassify the initial map as a remap. (`XdgDecorationHandler::request_mode`/`unset_mode` and `fullscreen_request` already guard against this.)
  - **Fix Direction:** Override `maximize_request` and guard both `maximize_request` and `unmaximize_request` with `if surface.is_initial_configure_sent() { surface.send_configure(); }`.

- [x] **WL-2: `xdg_toplevel.move` / `resize` allowed on fullscreen floating Wayland windows**
  - **Source:** `sway` / `niri` fullscreen invariants (same class of bug as X11-2).
  - **Location:** `crates/leaf/src/handlers/xdg_shell.rs:437-442` (`validate_interactive_floating_grab`).
  - **Root Cause:** Checks `if !win.floating` without checking `ws.fullscreen == Some(win_id)`. A floating window that entered fullscreen can still initiate an interactive move/resize grab (whereas `compositor.rs:246-252` already checks `is_floating_non_fs` for `buffer_delta`).
  - **Fix Direction:** Reject interactive move/resize grabs when `win_id` is currently fullscreen on its workspace.

- [x] **WL-3: `wl_data_device.start_drag` missing grab/constraint/popup cleanup & touch `dnd_grab_active` flag**
  - **Source:** `niri` / `sway` DnD grab & cursor-stuck fixes (Firefox tab drag, GTK #7113).
  - **Location:** `crates/leaf/src/handlers/seat.rs:538-622` (`WaylandDndGrabHandler::dnd_requested`).
  - **Root Cause:**
    1. Does not reject `start_drag` when `self.pointer.grab.is_some()` (compositor move/resize grab active).
    2. Does not call `self.dismiss_popup_grabs()` or `pointer_constraints::deactivate_active_constraint(self, false)` before installing `DnDGrab`.
    3. `GrabType::Touch` (`seat.rs:604-620`) never sets `self.dnd_grab_active = true`, bypassing the GTK #7113 guard during touch drags.
  - **Fix Direction:** Reject `start_drag` when `self.pointer.grab.is_some()`, dismiss popup grabs and deactivate pointer constraints on accepted drags, and set `self.dnd_grab_active = true` on `GrabType::Touch` as well.

- [x] **WL-4: Layer-shell geometry changes do not reconfigure reactive child `xdg_popup`s**
  - **Source:** `niri` layer-shell popup fixes (Waybar / Quickshell / `sfwbar` popups near monitor edges).
  - **Location:** `crates/leaf/src/handlers/layer_shell.rs:182-206` (`handle_surface_commit`).
  - **Root Cause:** When a layer surface moves or resizes (`prev_geo != new_geo`), `xdg_shell::update_reactive_popups(state, surface)` is never called.
  - **Fix Direction:** Call `xdg_shell::update_reactive_popups(state, surface)` when `zone_or_geo_changed` is true.

- [x] **WL-5 (Minor): `xdg_toplevel.set_fullscreen(output)` ignores client-requested `WlOutput`**
  - **Source:** `sway` / `niri` multi-monitor fullscreen (`mpv --fs-screen`, LibreOffice Impress, games targeting a specific output).
  - **Location:** `crates/leaf/src/handlers/xdg_shell.rs:246-279` (`fullscreen_request`).
  - **Root Cause:** `_output: Option<WlOutput>` is ignored; window always fullscreens on its current workspace/monitor.
  - **Fix Direction:** If `output` resolves to a different connected monitor's active workspace, move the window to that workspace (or honor it on initial fullscreen) before toggling fullscreen.

### Already Verified Solid in `leaf`

- `pointer-constraints`: requires both pointer + keyboard focus, deactivates on focus/grab/lock, applies `cursor_position_hint` safely (`pointer_constraints.rs`).
- `xdg-activation`: serial/focus verification, unverified → urgency fallback, pre-commit queuing, single-use consumption, session-lock gating (`desktop_protocols.rs`).
- `xdg-decoration`: honors client mode (avoiding SDL2 #8173) and guards pre-initial-configure (`xdg_shell.rs:471-495`).
- Out-of-order `xdg_popup` destruction: drains child grab stack cleanly and sends `popup_done` (`xdg_shell.rs:229-244`).
- Layer-shell null-buffer unmap/re-map lifecycle (`layer_shell.rs`, `compositor.rs:197-222`).

---

## Category 3: DRM / NVIDIA / Hotplug & Suspend-Resume

### Actionable Gaps

- [ ] **DRM-1: `DrmEvent::Error` only logs and can permanently wedge `vblank_state`**
  - **Source:** `niri` / `Smithay` DRM page-flip error recovery (`EACCES` on VT-switch races, `EBUSY`/`EINVAL` on hotplug/suspend-resume, NVIDIA GSP timeouts).
  - **Location:** `crates/leaf/src/backend/udev/drm/mod.rs:1670-1672` (`handle_drm_event`).
  - **Root Cause:** `DrmEvent::Error(err)` only logs `error!(...)`. If a CRTC on `node` had `queue_frame()` succeed (`vblank_state.on_frame_queued()`) and the kernel delivers a DRM error instead of `DrmEvent::VBlank(crtc)`, `vblank_state` remains stuck waiting for a VBlank that will never arrive, freezing output updates until a VT switch or DPMS cycle.
  - **Fix Direction:** On `DrmEvent::Error` (at least for `DrmError::Access` / page-flip failures), reset `vblank_state` (and `compositor.reset_state()` / `reset_buffers()` as appropriate) for active CRTCs on `node` and re-queue redraws (with backoff / session-active guard so it doesn't spin).

- [ ] **DRM-2: System resume (`login1` `PrepareForSleep(false)`) without VT switch skips DRM recovery**
  - **Source:** `niri#3384`, `niri#2236`, Smithay NVIDIA S3 resume issues (black screen, stale buffers/textures, lost gamma LUTs, wedged VBlank state when resuming directly on the active VT without a `libseat` `PauseSession`/`ActivateSession` cycle).
  - **Location:** `crates/leaf/src/dbus/login1.rs:159-175` and `crates/leaf/src/backend/udev/drm/mod.rs:1451-1539`.
  - **Root Cause:** `leaf` already subscribes to `org.freedesktop.login1.Manager.PrepareForSleep(bool)`, but currently only re-queries `LidClosed` on `PrepareForSleep(false)`. If systemd suspends/resumes without switching VTs, `DrmManager::activate()` never runs.
  - **Fix Direction:** Surface a `SystemResumed` event from `login1` on `PrepareForSleep(false)` so the udev backend resets active DRM surface state/buffers (`reset_state()` + `reset_buffers()` + `vblank_state.reset()`), re-scans connectors, marks gamma LUTs dirty, and schedules redraws.

- [ ] **DRM-3 (Minor): `DrmDevice::activate(false)` can leave user-disabled connectors lit after VT switch**
  - **Source:** `niri#4306` / `Smithay` VT-switch modeset handling.
  - **Location:** `crates/leaf/src/backend/udev/drm/mod.rs:1455`.
  - **Root Cause:** `gpu.drm.activate(false)` intentionally avoids blindly disabling all connectors (which can trigger NVIDIA startup/modeset failures), but if another VT/display manager enabled a connector that `leaf` has configured as `disable #true` (no `DrmCompositor` surface), that CRTC can remain lit with stale console/login pixels after switching back.
  - **Fix Direction:** In `reconcile_outputs` / post-`activate`, explicitly disable CRTCs belonging to `disable #true` connectors that have no active surface.

### Already Verified Solid in `leaf`

- **VT-switch hotplug ordering (`niri#3226`)**: `pending_removed_devices` drained before `activate()`, `pending_added_devices` after, and `activate()` unconditionally re-scans connectors + calls `reconcile_outputs` (`backend/udev/mod.rs:296-326`, `drm/mod.rs:1495-1510`).
- **NVIDIA VRAM free-buffer-pool bloat**: `50-limit-free-buffer-pool-in-leaf.json` already shipped (v0.4.0).
- **Cursor-plane + VRR stutter**: `skip_cursor_only_updates_during_vrr` + hardware-cursor fallback ladder already implemented (`surface.rs:1052-1067`).
- **`ContextLost` recovery & backoff**: escalates from `reset_state()`/`reset_buffers()` to full GPU recovery without busy-spinning (`backend/udev/mod.rs:669-696`, `surface.rs:1158-1183`).
- **Early VBlank throttling, HDR/Colorspace reset, post-modeset gamma LUT upload, session-lock hotplug & scanout gating**: all cleanly wired.

---

## Category 4: Input, Keyboard & Session Lock

### Actionable Gaps

- [x] **INP-1: IME-forwarded key releases dropped after grab ends → stuck repeating keys**
  - **Source:** `niri#4737` (*IME passed-through key releases after ungrab dropped*, e.g. `Tab`/`Enter`/`Esc` in `fcitx5` closing a text field mid-keypress).
  - **Location:** `crates/leaf/src/handlers/virtual_input.rs:236-261` (`VirtualKeyboardHandler::process_virtual_keyboard_event`).
  - **Root Cause:** While the IME holds `zwp_input_method_keyboard_grab_v2`, `leaf` forwards the virtual keyboard's `KeyState::Pressed` via `keyboard.input_forward_bypassing_grab(...)`, which does not register `keycode` under `device.source()` in Smithay's per-source pressed-keys table. If the app closes the text field and the IME ungrabs *before* `KeyState::Released` arrives, `grab_client` is now `None`, so the release falls through to `keyboard.input_from_source(device.source(), ...)` — which drops the unmatched release, leaving the key permanently stuck in the focused client.
  - **Fix Direction:** Track keycodes pressed via the IME grab-bypass path (per virtual keyboard device) and forward their matching `KeyState::Released` via `input_forward_bypassing_grab` even after the IME ungrabs (and synthesize releases if the virtual keyboard device disconnects).

- [x] **INP-2: IME virtual-keyboard `Modifiers` events bounce back to IME grab instead of reaching focused client**
  - **Source:** `niri#4826` (virtual keyboard modifiers dropped when `fcitx5`/`fcitx5-rime` forwards combos like `Ctrl+S`).
  - **Location:** `crates/leaf/src/handlers/virtual_input.rs:276-301` (`VirtualKeyboardSpecialEvent::Modifiers`).
  - **Root Cause:** `leaf` already has a grab-loop guard for `InputEvent::Keyboard` (`virtual_input.rs:239-253`), but `VirtualKeyboardSpecialEvent::Modifiers` calls `xkb_ctx.set_modifier_mask(...)` unconditionally. When `grab_client == device.client()`, Smithay dispatches the modifier update through the active `InputMethodKeyboardGrab` (back to the IME) instead of the focused client, so the focused app receives the key without the modifier.
  - **Fix Direction:** When `grab_client == device.client()`, forward the modifier update bypassing the IME grab so the focused client sees the virtual keyboard's modifiers alongside the forwarded key.

- [x] **INP-3: Session-lock keyboard focus becomes `None` if focused monitor lacks a lock surface**
  - **Source:** `sway#6131` / multi-monitor lock-screen unresponsiveness.
  - **Location:** `crates/leaf/src/state/focus.rs:177-186` (`reevaluate_focus`).
  - **Root Cause:** While locked, `session_lock_surface` only checks `self.core.focused_monitor -> output -> lock_surface_for_output(output)`. If the focused monitor is disconnected, disabled, or slow to attach its lock surface while another output has a live lock surface, keyboard focus stays `None` and the user cannot type their password to unlock.
  - **Fix Direction:** Fall back to any alive lock surface in `SessionLockState::Locked { surfaces, .. }` when the focused monitor has none.

### Already Verified Solid in `leaf`

- **Nested `winit` stuck modifiers on focus loss (`niri#1353`)**: `backend/winit.rs:118-121` calls `keyboard.release_source(state, KeyboardSource::MAIN)`.
- **VT-switch stuck keys/grabs**: `backend/udev/mod.rs:289-294` releases `KeyboardSource::MAIN`, clears suppressed keys, resets interaction mode, and cancels all grabs on `PauseSession`.
- **Session-lock security & `swaylock` on paused VT (`niri#1992`, `niri#4406`)**: `session_lock.rs` confirms lock immediately, releases IME grabs, deactivates shortcuts inhibitors, suppresses captures, and gates keybinds on explicit `allow-when-locked=#true`.
- **Shortcuts inhibitor escape hatch**: `Super+Shift+Escape` cleanly breaks out of inhibiting VMs/games (`shortcuts_inhibit.rs`, `keybinds.rs:779-791`).

---

## Category 5: Defensive Robustness & Crash/Panic Prevention

### Actionable Gaps

- [x] **ROB-1 (Minor): Unchecked `i32` subtraction/addition on client-supplied X11 & popup coordinates**
  - **Source:** `niri` / `Smithay` arithmetic-overflow panic fixes on extreme/uninitialized client coordinates.
  - **Location:** `crates/leaf/src/handlers/xwayland.rs:173-174, 204-205` (`gx - workarea.x - border`), `crates/leaf/src/handlers/xdg_shell.rs:850, 872-875` (`offset += ...`, `mon_geom.x - win_rect.x - parent_offset.x`).
  - **Root Cause:** Client-controlled X11 `ConfigureRequest` / initial coordinates or nested `xdg_popup` geometry (`i32::MIN`/`i32::MAX`) can overflow in debug builds (or wrap in release builds), whereas adjacent size math in the same functions already uses `saturating_add`/`saturating_sub`.
  - **Fix Direction:** Use `saturating_sub` / `saturating_add` for client-supplied coordinate math.

### Already Verified Solid in `leaf`

- **Zero client-reachable `.unwrap()` / `.expect()` panics** in production code across `leaf` and `leaf-core` (`assert_invariants` is `#[cfg(debug_assertions)]` only).
- **Safe `RefCell` borrowing on shared `DrmManager`**: `drm_lease.rs` uses `try_borrow()` and preserves `disabled = true` entries so late client destruction cannot panic in `DrmLeaseHandler::drm_lease_state`.
- **Safe duration math**: all backoff/TTL checks use `saturating_duration_since` (immune to `niri`'s duration-subtraction panic).
- **Wayland client buffer overflow protection**: `set_wayland_default_max_buffer_size` raises `libwayland-server` per-client ring buffers to 1 MiB across udev, winit, and headless backends.
- **Dead-surface pruning**: `idle_inhibiting_surfaces`, `pending_surface_activations`, `popup_grab_stack`, and `ime_popups` all prune `!is_alive()` entries.

---

## Summary Rollup (16 Items)

| Priority | IDs | Theme |
| :--- | :--- | :--- |
| **High** | `X11-1`, `X11-2`, `WL-1`, `DRM-1`, `DRM-2`, `INP-1`, `INP-2` | Spec/protocol correctness, IME stuck keys & dropped modifiers, DRM VBlank wedge & S3 resume recovery, XShape click-through OR windows |
| **Medium** | `X11-3`, `X11-4`, `WL-2`, `WL-3`, `WL-4`, `INP-3` | X11 OR keyboard focus & stacking sync, fullscreen-floating grab guard, DnD grab cleanup, reactive layer popups, multi-monitor lock focus fallback |
| **Low / Minor** | `X11-5`, `WL-5`, `DRM-3`, `ROB-1` | Post-map `WM_HINTS.input`, `set_fullscreen(output)`, disabled-connector cleanup on VT return, saturating coordinate math |
