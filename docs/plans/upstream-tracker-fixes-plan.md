# Upstream Compositor Audit Fixes — Operational Work Plan

Operational batch plan remediating all actionable findings from [upstream-tracker-audit.md](upstream-tracker-audit.md) (baseline `v0.5.1`, Smithay pinned at `908eee4889596c92edcba1a0d1b6d1f505fd4b66`).

> **Coverage Note:** `upstream-tracker-audit.md` contains 17 distinct actionable IDs across 5 categories (`X11-1..5`, `WL-1..5`, `DRM-1..3`, `INP-1..3`, `ROB-1`; the audit's summary header says "16 Items" due to a count typo). All 17 IDs are explicitly assigned below.

## Batch Sequence

- [x] **Batch 1: Wayland Protocol Quirks & Saturating Client Coordinate Math**
  - **Audit IDs Covered**: `WL-1`, `WL-2`, `WL-3`, `WL-4`, `WL-5`, `ROB-1`
  - **Scope & Primary Files**:
    - `crates/leaf/src/handlers/xdg_shell.rs` + `crates/leaf/src/state/mod.rs`:
      - **`WL-1`**: Override `XdgShellHandler::maximize_request` and guard both `maximize_request` and `unmaximize_request` with `if surface.is_initial_configure_sent() { surface.send_configure(); }` so pre-initial-commit requests never emit premature `0×0` configures or misclassify Stage-1 initial map as a remap.
      - **`WL-2`**: In `validate_interactive_floating_grab`, reject interactive move/resize grabs when `win_id` is currently fullscreen on its workspace (`ws.fullscreen == Some(win_id)`), matching `compositor.rs`'s `is_floating_non_fs` guard.
      - **`WL-5`**: Honor `output: Option<WlOutput>` in `XdgShellHandler::fullscreen_request`:
        - For pre-map (`PendingToplevel`), store `initial_fullscreen_output: Option<WlOutput>` alongside `initial_fullscreen: bool` (cleared on `unfullscreen_request`) and resolve it on initial map.
        - For mapped windows, follow the existing `foreign_toplevel.rs:532-561` pattern (`Output::from_resource(&wl_out)` → target `MonitorId` → target monitor's `active_workspace` name → `CoreAction::MoveToWorkspace`), and evaluate `already_fs` **after** `MoveToWorkspace` so an already-fullscreen window calling `set_fullscreen(Some(other_output))` cleanly moves to `other_output` and re-enters fullscreen there; ensure `surface.send_configure()` is still sent if no `Effect::ConfigureWindow` was emitted for `win_id`.
      - **`ROB-1` (Wayland popups)**: Replace unchecked `+=` / `-` in `parent_popup_offset` (`offset.x = offset.x.saturating_add(...)`, `offset.y = offset.y.saturating_add(...)`) and `compute_popup_geometry` (`mon_geom.x.saturating_sub(win_rect.x).saturating_sub(parent_offset.x)`, and matching `y`) with saturating arithmetic.
    - `crates/leaf/src/handlers/xwayland.rs`:
      - **`ROB-1` (X11 coordinates)**: Replace unchecked `gx - workarea.x - border` / `gy - workarea.y - border` in `x11_configure_request_to_local_floating_rect` and `x11_initial_floating_rect` with `saturating_sub`.
    - `crates/leaf/src/handlers/seat.rs`:
      - **`WL-3`**: In `WaylandDndGrabHandler::dnd_requested`:
        1. Reject `start_drag` (`source.cancel(); return;`) when `self.pointer.grab.is_some()` (compositor move/resize grab active).
        2. Before installing `DnDGrab` (for accepted pointer or touch drags), call `self.dismiss_popup_grabs()` and `pointer_constraints::deactivate_active_constraint(self, false)`.
        3. Set `self.dnd_grab_active = true` in the `GrabType::Touch` branch as well (matching `GrabType::Pointer`).
    - `crates/leaf/src/handlers/layer_shell.rs`:
      - **`WL-4`**: In `handle_surface_commit`, call `xdg_shell::update_reactive_popups(state, surface)` whenever `zone_or_geo_changed` is true.
    - `crates/leaf/tests/client_quirks.rs` (and unit tests in `crates/leaf/src/handlers/xwayland.rs`):
      - Add headless Wayland integration tests and unit tests covering every item above.
  - **Key Invariants / Acceptance Criteria**:
    - Calling `xdg_toplevel.set_maximized` or `unset_maximized` before the initial empty `wl_surface.commit` does **not** send an early `configure`, and Stage-1 initial commit still sends the single proper tiled/floating initial configure; post-map `maximize_request` / `unmaximize_request` still reply with `send_configure()`.
    - Interactive `xdg_toplevel.move` / `resize` on a floating window that is currently fullscreen is rejected and does not mutate `floating_rect` or install a pointer grab.
    - `wl_data_device.start_drag` is cancelled when an interactive compositor pointer grab is active; accepted pointer and touch drags dismiss active popup grabs, deactivate pointer constraints, and set `dnd_grab_active = true` (cleared on drop).
    - Resizing or repositioning a `wlr-layer-shell` surface triggers `xdg_popup.configure` on reactive child popups.
    - `xdg_toplevel.set_fullscreen(Some(other_output))` moves the window to `other_output`'s active workspace and fullscreens it there (both pre-map and post-map).
    - Extreme `i32::MIN` / `i32::MAX` client coordinates in X11 floating rect helpers and nested `xdg_popup` offset calculations never panic in debug builds.
    - Check off `WL-1`, `WL-2`, `WL-3`, `WL-4`, `WL-5`, and `ROB-1` in `docs/plans/upstream-tracker-audit.md`.
  - **Verification Tier**: Tier 2: Headless/Nested Wayland (`just presubmit` + `cargo test --test client_quirks`).
  - **Suggested Worktree Name**: `.worktrees/wayland-protocol-quirks`

- [x] **Batch 2: Input, IME Virtual-Keyboard Grab Bypass & Session-Lock Focus Fallback**
  - **Audit IDs Covered**: `INP-1`, `INP-2`, `INP-3`
  - **Scope & Primary Files**:
    - `crates/leaf/src/state/mod.rs` + `crates/leaf/src/handlers/virtual_input.rs`:
      - **`INP-1`**: Add a per-device set of keycodes pressed via the IME grab-bypass path (e.g., `bypassed_grab_pressed_keys: HashMap<VirtualKeyboardDevice, HashSet<Keycode>>` on `VirtualKeyboardState`).
        - When `KeyState::Pressed` takes the `input_forward_bypassing_grab` branch (`grab_client == device.client()`), insert `keycode` for `device`.
        - On `KeyState::Released`, if `bypassed_grab_pressed_keys` contains `keycode` for `device`, remove it and forward the release via `keyboard.input_forward_bypassing_grab(...)` **even if `grab_client` is now `None` or changed** (instead of falling through to `handle_key_event_from_source`, where Smithay's per-source table would drop the unmatched release).
        - On `InputEvent::DeviceRemoved { device }`, drain any remaining `bypassed_grab_pressed_keys` for `device` and (when `!self.is_session_locked()`) synthesize `KeyState::Released` via `keyboard.input_forward_bypassing_grab(...)` so a crashing IME never leaves stuck repeating keys in the focused client.
        - On session lock activation (mandatory), clear/drain `bypassed_grab_pressed_keys` so a `DeviceRemoved` arriving while locked cannot synthesize `KeyState::Released` to the lock surface.
      - **`INP-2`**: In `VirtualKeyboardSpecialEvent::Modifiers`, handle the IME grab-bypass case (`!self.is_session_locked() && grab_client.is_some() && grab_client == device.client()`). Note on pinned Smithay (`908eee4`): `KeyboardHandle::with_xkb_state` dispatches `focus.modifiers(...)` directly to `internal.focus` (not the grab), **but only when `xkb.state.update_mask(...) != 0` (`mods_changed == true`)**. When a physical modifier (e.g., `Ctrl`) is already depressed in `xkb.state` (having been routed to `InputMethodKeyboardGrab` rather than `focus`), the IME virtual keyboard sending `Modifiers(Ctrl)` sees `mods_changed == false` and the focused client never receives the modifier state. Capture `prev_mods = keyboard.modifier_state().serialized` before `with_xkb_state`, apply `set_modifier_mask(...)`, and when `grab_client == device.client()` and `keyboard.modifier_state().serialized == prev_mods`, clone `let seat = self.seat.clone();` and explicitly invoke `KeyboardTarget::modifiers(&focus, &seat, self, keyboard.modifier_state(), SERIAL_COUNTER.next_serial())` on `keyboard.current_focus()`.
    - `crates/leaf/src/state/focus.rs`:
      - **`INP-3`**: In `LeafState::reevaluate_focus`, while `self.is_session_locked()`, first check the focused monitor's lock surface (`self.core.focused_monitor -> self.outputs -> self.lock_surface_for_output`), and if `None`, fall back deterministically to any alive lock surface in `SessionLockState::Locked { lock, surfaces }` (e.g., lowest `output.name()` among alive surfaces in `surfaces`, only when `lock.is_alive()`). `LockedClientDied` must still resolve to `None`.
    - `crates/leaf/tests/virtual_input.rs` (and `crates/leaf/tests/phase10_protocols.rs` or `crates/leaf/tests/headless_wayland.rs`):
      - Add headless integration tests for `INP-1`, `INP-2`, and `INP-3`.
  - **Key Invariants / Acceptance Criteria**:
    - Press key via IME virtual keyboard while IME holds `zwp_input_method_keyboard_grab_v2` → IME ungrabs → release key via IME virtual keyboard → focused Wayland client receives both `Pressed` and `Released` (no dropped release / stuck key).
    - Disconnecting the IME virtual keyboard while a grab-bypassed key is still held synthesizes `Released` to the focused client.
    - While IME holds the keyboard grab and physical `Ctrl` is depressed (so `xkb.state` already has `Ctrl` depressed while the focused client still has `mods = 0`), IME virtual keyboard sending `Modifiers(Ctrl)` delivers `wl_keyboard.modifiers(Ctrl)` to the focused client (not dropped and not bounced back to the IME grab).
    - On a 2-output locked session where the focused monitor lacks a lock surface (unattached or disconnected) while the second monitor has a live lock surface, `reevaluate_focus()` focuses the second monitor's lock surface so the user can type their password; `LockedClientDied` still keeps keyboard focus `None`.
    - Check off `INP-1`, `INP-2`, and `INP-3` in `docs/plans/upstream-tracker-audit.md`.
  - **Verification Tier**: Tier 2: Headless/Nested Wayland (`just presubmit` + `cargo test --test virtual_input` + session-lock test target).
  - **Suggested Worktree Name**: `.worktrees/input-ime-lock-fixes`

- [ ] **Batch 3: XWayland Hit-Testing, ICCCM `ConfigureNotify` & Post-Map `WM_HINTS` Sync**
  - **Audit IDs Covered**: `X11-1`, `X11-2`, `X11-5`
  - **Scope & Primary Files**:
    - `crates/leaf/src/input/pointer/hit_test.rs`:
      - **`X11-1`**: In `hit_test_override_redirect`, check whether `surface` already has a committed buffer (via `compositor::with_states(&surface, ...)` reading `RendererSurfaceStateUserData::buffer().is_some()` / `surface_size().is_some()`, noting `on_commit_buffer_handler` moves `SurfaceAttributes::buffer` into `RendererSurfaceStateUserData`). Only fall back to `rect_contains_f64(global_rect, pos)` when no buffer has been committed yet; once a buffer is attached, trust `utils::under_from_surface_tree(...)` so XShape empty-input-region OR overlays are click-through.
    - `crates/leaf/src/handlers/xwayland.rs`:
      - **`X11-2`**: In `XwmHandler::configure_request`:
        1. Compute `is_fullscreen = self.core.windows.get(win_id).and_then(|w| w.workspace).and_then(|ws| self.core.workspaces.get(ws)).is_some_and(|ws| ws.fullscreen == Some(win_id))` and route `is_floating && !is_fullscreen` to the floating branch; fullscreen floating windows fall into the slot-locked branch and receive `window.configure(slot)` without mutating `floating_rect`.
        2. In the floating branch, track whether `apply_core_action(CoreAction::SetFloatingRect { .. })` actually emitted `Effect::ConfigureWindow { id, .. }` for `win_id` (e.g., check before/after or inspect returned effects). Whenever no `ConfigureWindow` was emitted (reorder-only `ConfigureRequest`, or geometry clamping to the existing `floating_rect`), send a synthetic ICCCM §4.1.5 `ConfigureNotify` via `let _ = window.configure(None);`.
      - **`X11-5`**: In `XwmHandler::property_notify`, handle both `WmWindowProperty::Hints` and `WmWindowProperty::Protocols` (both exposed by pinned Smithay `908eee4`) by refreshing `win.focus_on_activate = window.input_model() != WmInputModel::None` on the managed `leaf-core` window.
    - `crates/leaf/tests/xwayland.rs`:
      - Add live XWayland (`x11rb`) integration tests covering `X11-1`, `X11-2`, and `X11-5`.
  - **Key Invariants / Acceptance Criteria**:
    - An override-redirect X11 window with a committed buffer and empty `XShapeInput` (empty `wl_surface` input region) is transparent to `hit_test_override_redirect`, allowing pointer clicks to reach the window underneath; an OR window with a normal input region (or before first buffer commit) still receives pointer hits.
    - A floating X11 window sending a reorder-only or no-op/clamped `ConfigureRequest` receives a synthetic `ConfigureNotify` (`window.configure(None)`).
    - A fullscreen floating X11 window sending a `ConfigureRequest` does not mutate `win.floating_rect` and receives a `ConfigureNotify` re-asserting its fullscreen slot rect.
    - Updating `WM_HINTS.input` or `WM_PROTOCOLS` (`WM_TAKE_FOCUS`) post-map updates `win.focus_on_activate` to match `window.input_model() != WmInputModel::None`.
    - Check off `X11-1`, `X11-2`, and `X11-5` in `docs/plans/upstream-tracker-audit.md`.
  - **Verification Tier**: Tier 2: Headless/Nested Wayland (`just presubmit` + `cargo test --test xwayland`).
  - **Suggested Worktree Name**: `.worktrees/xwayland-input-configure`

- [ ] **Batch 4: XWayland Override-Redirect Keyboard Focus & Internal Stacking Order Sync**
  - **Audit IDs Covered**: `X11-3`, `X11-4`
  - **Scope & Primary Files**:
    - `crates/leaf/src/state/focus.rs` + `crates/leaf/src/handlers/xwayland.rs`:
      - **`X11-3`**:
        - Add `or_keyboard_focus_stack: Vec<X11Surface>` to `ShellFocusArbiter`.
        - Define `pub(crate) fn or_wants_focus(window: &X11Surface) -> bool`: returns `true` when `window.input_model() != WmInputModel::None`, `window.opacity() != Some(0)`, and `window.window_type()` is NOT one of `Tooltip`, `Dnd`, `Notification`, `Splash`, `Desktop`, `Dock` (`None` and menu/popup/combo/dialog/normal/utility types are allowed, matching `sway`'s `or_wants_focus`).
        - Update `ShellFocusArbiter::resolve`: priority order becomes `session_lock_surface` → `top_popup_grab_surface` → `exclusive_layer_surface` → top alive+mapped `or_keyboard_focus_stack` (as `KeyboardFocusTarget::X11(Box::new(or))`) → `on_demand_layer_surface` → `core_focused_target`. (Pinned Smithay `908eee4`'s `KeyboardTarget for X11Surface` calls `set_input_focus` / `WM_TAKE_FOCUS` and enters the `wl_surface` — or queues `pending_enter` if the `wl_surface` is not yet associated — and releases on `leave`.)
        - In `mapped_override_redirect_window`, if `!self.is_session_locked() && or_wants_focus(&window)`, push (deduplicated to top) onto `focus_arbiter.or_keyboard_focus_stack` and call `self.reevaluate_focus()`.
        - Clear `or_keyboard_focus_stack` on explicit user focus transitions — mirroring how `leaf` clears `on_demand_layer_surface` (pointer/touch/tablet press on a non-OR surface, `CoreIpcEvent::FocusChanged` / workspace switch in `state/effects.rs`, `xdg-activation`, `foreign_toplevel` activate, and X11 activate) — and re-push an OR window when clicked via `hit_test_override_redirect` if `or_wants_focus(&x11)`.
        - On `unmapped_window`, `destroyed_window`, XWayland teardown, and session lock activation, remove the OR window (or clear the stack) and call `self.reevaluate_focus()` so keyboard focus cleanly restores to the previous Wayland/X11 target.
        - In `reevaluate_focus()`, prune `!w.alive() || !w.is_mapped()` entries from `or_keyboard_focus_stack` (and clear it while locked).
    - `crates/leaf/src/state/mod.rs` + `crates/leaf/src/state/effects.rs` + `crates/leaf/src/handlers/xwayland.rs`:
      - **`X11-4`**:
        - Add `last_x11_stacking_order: Vec<u32>` on `LeafState` (cleared on XWayland teardown) and a `pub(crate) fn sync_x11_stacking_order(&mut self)` helper.
        - Build the bottom-to-top list of mapped `&X11Surface`s in `leaf`'s authoritative visual stacking order (note: because Smithay skips windows absent from `order`, hidden / non-active monocle mapped X11 windows **must** be explicitly included at the bottom so they are lowered below active visible windows):
          1. Hidden / off-workspace / non-active monocle mapped X11 windows
          2. Active visible tiled windows (including active monocle window)
          3. Normal floating windows in `ws.floating_order` (bottom → top)
          4. Always-on-top (`above`) floating windows in `ws.floating_order` (bottom → top)
          5. Fullscreen window (`ws.fullscreen`)
        - Extract the corresponding `Vec<u32>` of X11 window IDs; if it differs from `last_x11_stacking_order`, pass `&X11Surface` references (which implement `X11Relatable`, unlike `u32`) to `xwm.update_stacking_order_upwards(surfaces.iter().copied())` (verified in pinned Smithay `908eee4` `src/xwayland/xwm/mod.rs:342-356, 1126-1155`: `StackingDirection::Upwards` uses `StackMode::ABOVE` so passing a **bottom → top** slice places later elements above earlier ones and writes `_NET_CLIENT_LIST_STACKING` in bottom → top order; `Downwards` uses `StackMode::BELOW` and would invert it).
        - Call `sync_x11_stacking_order()` at the end of `execute_effects` (replacing the narrow `cfg.activated`-only `xwm.raise_window`), after `apply_x11_floating_reorder`, and on X11 map/unmap.
    - `crates/leaf/tests/xwayland.rs`:
      - Add live XWayland integration tests verifying OR popup keyboard focus delivery while a Wayland toplevel holds tiling focus (plus focus restoration on unmap and non-stealing by tooltips), and verifying `_NET_CLIENT_LIST_STACKING` / X11 stacking order stays synced across `FloatingReorder::Bottom`/`Below`, `_NET_WM_STATE_ABOVE`, and fullscreen/monocle occlusion.
  - **Key Invariants / Acceptance Criteria**:
    - Mapping a focusable X11 OR popup (e.g., menu / `None` type with `Passive` input) while a native Wayland window holds focus delivers `wl_keyboard` / X11 keystrokes to the OR popup without changing `leaf-core`'s focused window, and unmapping/destroying it restores keyboard focus to the Wayland window.
    - Mapping an X11 OR `Tooltip` / `Notification` / `Dnd` or `WmInputModel::None` window never steals keyboard focus.
    - While session-locked, OR windows never acquire keyboard focus.
    - Reordering floating X11 windows (`Below`/`Bottom`), toggling `_NET_WM_STATE_ABOVE`, or switching monocle/fullscreen updates X11's internal stacking order (`_NET_CLIENT_LIST_STACKING`) to match `leaf`'s visual z-order even when a Wayland window is focused.
    - Check off `X11-3` and `X11-4` in `docs/plans/upstream-tracker-audit.md`.
  - **Verification Tier**: Tier 2: Headless/Nested Wayland (`just presubmit` + `cargo test --test xwayland`).
  - **Suggested Worktree Name**: `.worktrees/xwayland-or-focus-stacking`

- [ ] **Batch 5: DRM Error VBlank Recovery, `login1` S3 Resume & Disabled-Connector VT Cleanup**
  - **Audit IDs Covered**: `DRM-1`, `DRM-2`, `DRM-3`
  - **Scope & Primary Files**:
    - `crates/leaf/src/backend/udev/drm/mod.rs` (and `crates/leaf/src/backend/udev/surface.rs` if recovery state lives per-surface):
      - **`DRM-1`**: In `DrmManager::handle_drm_event` (`DrmEvent::Error(err)`):
        - If `state.drm_session_paused` (session inactive during VT-switch race), log at `debug!` and return without spinning.
        - Otherwise, for active CRTCs on `node` whose `vblank_state` is waiting (or on fatal/access errors), reset `vblank_state.reset()`, cancel `vblank_throttle`, call `surface.compositor.reset_state()` + `surface.compositor.reset_buffers()`, and re-queue redraws for `dpms_on` surfaces — gated by a bounded retry/backoff helper (e.g., `DrmErrorBackoff` or reusing `GpuRecoveryState` / per-node backoff) so persistent hardware errors never busy-spin.
      - **`DRM-2`**: Add `DrmManager::on_system_resumed(&mut self, state: &mut LeafState)` that shares the surface-recovery + connector-rescan + `reconcile_outputs` + gamma-LUT-dirty + redraw-queue path with `DrmManager::activate(&mut self, state: &mut LeafState)` (factoring a shared helper so `activate` and `on_system_resumed` never drift, while skipping `gpu.drm.activate(false)` when already active on the current VT).
      - **`DRM-3`**: Add a `disable_unmanaged_disabled_connectors(&mut self, state: &LeafState)` helper called at the end of `DrmManager::activate` and `on_system_resumed` (after `reconcile_outputs`): for each GPU, inspect scanned connectors configured as `disable #true` that have no active `DrmCompositor` surface in `gpu.surfaces` and are not currently leased out (`drm_lease`). If the connector currently has an active encoder/CRTC in kernel KMS state, disable that CRTC:
        - When `gpu.drm.is_atomic()`: iterate `gpu.drm.plane_handles()`, find every plane whose `get_plane(p).crtc() == Some(target_crtc)` (e.g., an `fbcon` primary plane left attached after VT switch, which would otherwise fail kernel `drm_atomic_crtc_check` with `-EINVAL`), and add `CRTC_ID = property::Value::CRTC(None)` and `FB_ID = property::Value::Framebuffer(None)` to the `AtomicModeReq` alongside connector `CRTC_ID = property::Value::CRTC(None)` and CRTC `ACTIVE = 0`, `MODE_ID = 0`, committing with `AtomicCommitFlags::ALLOW_MODESET`.
        - Otherwise (legacy KMS): call `gpu.drm.set_crtc(crtc, None, (0, 0), &[], None)`.
        - Never touch CRTCs owned by active `gpu.surfaces` or leased connectors.
    - `crates/leaf/src/dbus/mod.rs`, `crates/leaf/src/dbus/login1.rs`, `crates/leaf/src/state/mod.rs`, `crates/leaf/src/backend/udev/mod.rs`:
      - **`DRM-2`**: Add `DbusEvent::SystemResumed`. In `login1::watch_prepare_for_sleep`, emit `DbusEvent::SystemResumed` on every `PrepareForSleep(false)` (even if `proxy.lid_closed().await` fails or is unavailable on desktops). In `LeafState::handle_dbus_event`, set `self.pending_system_resume = true`. In `backend/udev/mod.rs`'s main loop, when `state.pending_system_resume` is set and cleared: if `session_active`, call `drm_manager.borrow_mut().on_system_resumed(&mut state)` (if `!session_active`, ignore because `SessionEvent::ActivateSession` will run `activate()` on VT return).
    - Unit tests in `crates/leaf/src/backend/udev/drm/mod.rs`, `crates/leaf/src/dbus/mod.rs`, and `crates/leaf/src/dbus/login1.rs`:
      - Test `DrmEvent::Error` recovery/backoff state transitions (active vs paused, bounded backoff, reset on successful VBlank).
      - Test `DbusEvent::SystemResumed` setting `pending_system_resume` and no-oping safely on non-udev state.
      - Test disabled-connector CRTC selection filter (skips active surfaces, skips leased connectors, skips non-disabled connectors, selects only `disable #true` connectors with an attached CRTC not shared with an active surface).
  - **Key Invariants / Acceptance Criteria**:
    - `DrmEvent::Error` on an active session cannot permanently wedge `vblank_state` and cannot busy-spin on repeated errors.
    - `PrepareForSleep(false)` triggers full DRM surface/buffer/vblank/connector/gamma-LUT recovery even when systemd resumes directly onto `leaf`'s VT without a `libseat` pause/activate cycle.
    - Switching back to `leaf`'s VT after another VT/greeter lit a connector configured as `disable #true` cleanly blanks that connector without disturbing active or leased outputs.
    - Check off `DRM-1`, `DRM-2`, and `DRM-3` in `docs/plans/upstream-tracker-audit.md`.
    - **Bare-Metal Hardware Smoke-Test Checklist (required in handoff summary)**:
      1. Desktop (NVIDIA RTX 4070 Ti, 4K outputs): S3 suspend (`systemctl suspend`) directly from `leaf`'s active VT and resume — verify all outputs wake cleanly with no black screen, live frames, and intact gamma/night-light LUTs.
      2. Desktop / Laptop: Configure one connected output with `disable #true`, switch to another VT (`Ctrl+Alt+F3`) where the console lights that output, switch back to `leaf`'s VT — verify the disabled connector blanks cleanly and active outputs remain unaffected.
      3. Laptop (HiDPI `eDP-1`): Close lid to suspend, open lid to resume on active VT — verify both lid-state reconciliation and DRM resume recovery complete cleanly.
  - **Verification Tier**: Tier 3: Bare-Metal TTY / Hardware Gate (`just presubmit` + independent `/review` `APPROVE` + bare-metal smoke-test checklist in handoff).
  - **Suggested Worktree Name**: `.worktrees/drm-recovery-and-resume`
