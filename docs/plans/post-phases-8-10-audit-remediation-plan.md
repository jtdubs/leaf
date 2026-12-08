# Post-Phases 8–10 Audit Remediation Plan

Operational work plan translating the confirmed findings from [post-phases-8-10-audit.md](post-phases-8-10-audit.md) into two cohesive, incrementally integrable batches.

All architectural invariants from [AGENTS.md](../../AGENTS.md) apply: `leaf-core`, `leaf-ipc`, `leaf-config`, and `leafctl` remain 100% pure/Smithay-free, no deprecated compatibility shims are introduced, and every batch lands with `just presubmit` green.

---

- [x] **Batch 1: Phase 9–10 Audit Bugfixes (A1–A6)**
  - **Verification Tier**: Tier 3 (Bare-Metal TTY Hardware Gate — A1 and A3 touch the DRM/udev backend; includes a desktop NVIDIA / laptop TTY smoke-test checklist)
  - **Suggested Worktree Name**: `.worktrees/audit-remediation-bugs`
  - **Scope & Primary Files**:
    - **A1 — DRM overlay plane scanout (`Kind::ScanoutCandidate`) & fallback credit**:
      - `crates/leaf/src/render/mod.rs`: `push_window_elements` (~L1577-1591), `push_override_redirect_elements` (~L1623-1635), `push_layer_elements` (~L1674-1686), `push_surface_popups` (~L1737-1748).
      - `crates/leaf/src/backend/udev/surface.rs`: `DrmOutputSurface::render_and_queue` (~L875-990).
      - **Design & edge cases**:
        - Pass `Kind::ScanoutCandidate` (instead of `Kind::Unspecified`) to `render_elements_from_surface_tree` in `push_window_elements` (and `push_layer_elements` / `push_override_redirect_elements`) so pinned Smithay `DrmCompositor::try_assign_overlay_plane` can promote eligible Wayland/X11 surfaces when `FrameFlags::ALLOW_OVERLAY_PLANE_SCANOUT` is enabled on the output. Keep `Kind::Unspecified` on solid decorations/borders and `push_surface_popups` if transient popups should stay composited (or document the exact choice consistently with `FrameFlags::ALLOW_OVERLAY_PLANE_SCANOUT` gating).
        - Fix the progressive fallback ladder in `DrmOutputSurface::render_and_queue`: only call `self.overlay_scanout.on_overlay_fallback_succeeded()` when **Attempt 2** (dropping *only* `ALLOW_OVERLAY_PLANE_SCANOUT`, L912-930) succeeds. Remove the erroneous `on_overlay_fallback_succeeded()` credit from **Attempt 3** (L946-956), where Attempt 2 already failed because of primary-plane rejection and dropping `ALLOW_PRIMARY_PLANE_SCANOUT` was what actually recovered the frame.
    - **A2 — Zero-churn cursor inactivity timer**:
      - `crates/leaf/src/state/mod.rs`: `LeafState` (~L527, L856), `arm_cursor_inactivity_timer` (~L1318-1341), `on_pointer_activity` (~L1345-1348), `reconcile_cursor_auto_hide` (~L1351-1370).
      - **Design & edge cases**:
        - Add `pub last_pointer_activity: Instant` (initialized to `Instant::now()`) on `LeafState`.
        - In `on_pointer_activity()`: update `self.last_pointer_activity = Instant::now()`, call `self.set_cursor_auto_hidden(false)`, and only call `self.arm_cursor_inactivity_timer()` when `self.cursor_inactivity_timer.is_none()`.
        - In `arm_cursor_inactivity_timer()`: keep cancelling/re-inserting only when explicitly called (e.g. startup, config reload in `reconcile_cursor_auto_hide`, or when `cursor_inactivity_timer` is `None`). Inside the `calloop::Timer` callback, compute `let Some(ms) = state.config.cursor.hide_after_inactive_ms.filter(|&ms| ms > 0)` (returning `TimeoutAction::Drop` + clearing `state.cursor_inactivity_timer = None` if disabled); compute `let threshold = Duration::from_millis(ms); let elapsed = state.last_pointer_activity.elapsed();`. If `elapsed < threshold`, return `TimeoutAction::ToDuration(threshold - elapsed)` to reschedule in-place with zero `calloop` source removal/re-insertion; otherwise clear `state.cursor_inactivity_timer = None`, hide cursor if `!state.is_session_locked()`, and return `TimeoutAction::Drop`.
        - In `reconcile_cursor_auto_hide()`: reset `self.last_pointer_activity = Instant::now()` before re-arming when `hide_after_inactive_ms` changes so a shortened timeout does not fire instantaneously on stale activity.
    - **A3 — `ContextLost` recovery backoff re-queue, wakeup clamping & stale surface cleanup**:
      - `crates/leaf/src/backend/udev/drm/mod.rs`: `GpuResetRecoveryPolicy` (expose `retry_at(&self) -> Option<Instant>`), `DrmManager::activate` (clears backoff via `gpu_recovery.reset()`), `flush_redraws` (~L1545-1603), `render_crtc` (~L1607-1737), `recover_from_context_lost` (~L1748-2000).
      - `crates/leaf/src/backend/udev/mod.rs`: `run_udev` `dispatch_timeout` calculation (~L214-228).
      - **Design & edge cases**:
        - Expose `retry_at(&self) -> Option<Instant>` on `GpuResetRecoveryPolicy` as the single source of truth (automatically cleared by `on_frame_queued()` and `reset()`, including on `DrmManager::activate()`), or explicitly clear `gpu_recovery_retry_at = None` in `DrmManager::activate()` alongside `self.gpu_recovery.reset()`.
        - Change `recover_from_context_lost(&mut self, state: &mut LeafState)` to return a structured outcome (e.g., `enum ContextLostRecovery { Recovered, Backoff(Instant), Failed }` or `Option<Instant>` where `Some(retry_at)` indicates backoff).
        - In `flush_redraws`:
          - Short-circuit at the top of `flush_redraws` (leaving `state.redraw_requested` and `self.mirror_redraw_pending` untouched) while `self.gpu_recovery.retry_at().is_some_and(|t| t > Instant::now())`, so unrelated loop wakeups during multi-second backoff do not spam `render_frame` / `ContextLost` logs before `retry_at`.
          - When `render_crtc` triggers `ContextLost` backoff (`Backoff(retry_at)`), re-insert the failed monitor (`self.redraw_scratch[idx]`) and all remaining unvisited `self.redraw_scratch[idx + 1..]` entries back into `state.redraw_requested` (and similarly for `self.mirror_redraw_scratch[idx..]` back into `self.mirror_redraw_pending`), so no redraws are silently dropped.
        - In `run_udev`: expose `drm_manager.context_lost_retry_timeout(Instant::now()) -> Option<Duration>` and clamp `dispatch_timeout` to `retry_at.saturating_duration_since(Instant::now())` when `session_active` is `true` (avoiding a 16ms busy-spin during multi-second backoff by gating the 16ms fallback timeout when `retry_at` is in the future, so the loop wakes right at `retry_at`).
        - In `recover_from_context_lost` CRTC rebuild loop (~L1831-1895): when `select_gpu_render_route`, `allocator_for_render_node`, or `self.gpus.single_renderer(&render_node)` fails for a `(node, crtc)`, do **not** `continue` leaving the dead `DrmOutputSurface` (bound to the torn-down `GpuManager`) inside `gpu.surfaces`; explicitly remove `gpu.surfaces.remove(&crtc)`, drop its `old_compositor`, and clean up `self.monitor_to_crtc` / `state.remove_output(monitor_id)` (or `self.mirror_redraw_pending` for mirror CRTCs), matching the existing cleanup path at L1948-1957.
    - **A4 — `wp_pointer_warp_v1` pointer constraints & nested popup offsets**:
      - `crates/leaf/src/handlers/pointer_warp.rs`: `PointerWarpHandler::warp_pointer` (~L22-94), `resolve_warp_surface_bounds` (~L126-183).
      - `crates/leaf/src/handlers/pointer_constraints.rs`: expose a clean read/clamp helper (e.g., `clamp_point_in_region` or `validate_warp_under_active_constraint`) without nesting `compositor::with_states`.
      - **Design & edge cases**:
        - Before warping in `PointerWarpHandler::warp_pointer`, inspect active pointer constraints on the currently focused surface (`seat_pointer.current_focus()`):
          - If an active `PointerConstraint::Locked` is present, **reject** the warp immediately (do not move pointer or emit `wl_pointer.motion`).
          - If an active `PointerConstraint::Confined` is present, require `surface == constrained_surface` (reject warps targeting any other surface, even of the same client), and validate/clamp the requested surface-local `pos` against the confinement region (rejecting or clamping consistently with `clamp_confined_position` and `SUBPIXEL_INSET` so the warped position never escapes the confinement region).
        - In `resolve_warp_surface_bounds` for `xdg_popup` surfaces (~L162-180): resolve cumulative popup offset via `PopupManager::popups_for_surface(&popup_root)` matching `crates/leaf/src/input/pointer/hit_test.rs:590-594`:
          - Find `(popup, popup_rel_loc)` matching `popup.wl_surface() == &root`.
          - Compute `origin = (parent_rect.x + popup_rel_loc.x - popup_geo.loc.x + sub_offset.x, parent_rect.y + popup_rel_loc.y - popup_geo.loc.y + sub_offset.y)` and `bounds = Rect::new(popup_geo.loc.x - sub_offset.x, popup_geo.loc.y - sub_offset.y, popup_geo.size.w.max(1), popup_geo.size.h.max(1))` (accounting for both nested parent popup offsets and CSD popup geometry `loc`, and handling popups rooted on layer-shell surfaces as well as toplevels if applicable).
    - **A5 — `xwayland.enabled` config reload latch fix**:
      - `crates/leaf/src/config_reload.rs`: `apply_config` (~L257-263).
      - **Design & edge cases**:
        - Keep `state.xwayland_enabled` immutable after session startup (representing whether XWayland was enabled at startup).
        - Remove the latching assignment `state.xwayland_enabled = state.xwayland_enabled && state.config.xwayland.enabled;`.
        - Log the restart-required `info!` diagnostic whenever `state.config.xwayland.enabled != state.xwayland_enabled` (or when `old_xwayland_enabled != state.config.xwayland.enabled` and it differs from `state.xwayland_enabled`, logging cleanly without mutating `state.xwayland_enabled`).
    - **A6 — Deflake `session_lock_client_crash_enters_locked_client_died_and_output_hotplug`**:
      - `crates/leaf/tests/headless_wayland.rs`: `session_lock_client_crash_enters_locked_client_died_and_output_hotplug` (~L3173-3186).
      - **Design & edge cases**:
        - Replace the racy fixed `comp.dispatch(); comp.dispatch(); app_client.roundtrip(&mut comp);` sequence after `drop(lock); drop(lock_client);` with `poll_until(Duration::from_secs(2), Duration::from_millis(5), || { comp.dispatch(); matches!(comp.state().session_lock, SessionLockState::LockedClientDied) })` (plus `app_client.roundtrip(&mut comp)` before asserting keyboard focus), ensuring reliable EOF + `session_lock_disconnect_ping` delivery under parallel test load.
  - **Key Invariants / Acceptance Criteria**:
    - **A1**: Unit/render test verifying surface elements emitted by `push_window_elements` carry `Kind::ScanoutCandidate` (not `Kind::Unspecified`); unit test on `OverlayScanoutPolicy` / fallback helper verifying Attempt 3 recovery after primary-plane failure does **not** credit `on_overlay_fallback_succeeded()`.
    - **A2**: Headless input test (`crates/leaf/tests/headless_input.rs`) verifying repeated pointer motion events while `hide_after_inactive_ms` is active keep the same `RegistrationToken` (no timer teardown/re-insertion churn), reschedule in-place via `TimeoutAction::ToDuration`, and still hide the cursor accurately after inactivity elapses.
    - **A3**: Unit tests covering `ContextLost` backoff re-queue behavior, `dispatch_timeout` wakeup calculation for `retry_at` (both future and already-elapsed), and stale surface removal invariants when renderer re-acquisition fails.
    - **A4**: Headless Wayland tests (`crates/leaf/tests/headless_wayland.rs`) verifying: (1) `wp_pointer_warp_v1` is rejected while `zwp_locked_pointer_v1` is active; (2) `wp_pointer_warp_v1` under `zwp_confined_pointer_v1` rejects warps to another surface of the same client and respects the confinement region; (3) `wp_pointer_warp_v1` targeting a nested `xdg_popup` (and popup with non-zero `geometry().loc`) lands at the exact cumulative global coordinate.
    - **A5**: Unit/reload test in `crates/leaf/src/config_reload.rs` (or `headless_wayland.rs`) verifying reloading `xwayland.enabled` `true -> false -> true` preserves `state.xwayland_enabled == true` throughout.
    - **A6**: `session_lock_client_crash_enters_locked_client_died_and_output_hotplug` passes reliably under repeated parallel execution.
    - `just presubmit` (`cargo test --workspace`, `clippy`, `fmt --check`) passes with zero warnings.
    - Handoff summary includes a concrete bare-metal Tier 3 smoke-test checklist (desktop NVIDIA + laptop TTY: `allow-overlay-scanout #true` video playback + overlay fallback, cursor inactivity hide under 1000 Hz mouse motion, VT switch / GPU recovery sanity).

---

- [ ] **Batch 2: Audit Hygiene, Caching & Docs Sync (B1–B6)**
  - **Verification Tier**: Tier 2 (Headless & Nested Wayland — protocol handlers, input grabs, offscreen mirror/screencopy rendering, and documentation)
  - **Suggested Worktree Name**: `.worktrees/audit-remediation-hygiene`
  - **Scope & Primary Files**:
    - **B1 — Unified input grab teardown (`LeafState::cancel_all_input_grabs`)**:
      - `crates/leaf/src/state/mod.rs`: add `pub fn cancel_all_input_grabs(&mut self)` and call it from `LockedClientDied` transition (~L1057-1071).
      - `crates/leaf/src/backend/udev/mod.rs`: `SessionEvent::PauseSession` (~L244-267).
      - `crates/leaf/src/backend/winit.rs`: `WinitEvent::Focus(false)` (~L115-140).
      - `crates/leaf/src/handlers/session_lock.rs`: `SessionLockHandler::lock` (~L45-77).
      - **Design & edge cases**:
        - Consolidate the four duplicated teardown sequences into `LeafState::cancel_all_input_grabs(&mut self)` (with any site-specific extras like `keyboard.release_source`, `last_absolute_location = None`, `shortcuts_inhibit::deactivate_active_inhibitor`, or `clear_pointer_focus()` kept cleanly at the call site).
        - **Strict teardown ordering (prevents triggering an unintended DnD drop)**:
          1. Cancel active compositor pointer grab (`pointer::cancel_active_grab(self)`) and unset Smithay seat pointer grab (`pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), InputTime::from_millis(0))`) **first** — before releasing buttons — so an active DnD grab is aborted rather than receiving a drop-triggering button release.
          2. Emit synthetic `ButtonEvent { button, state: ButtonState::Released, serial: SERIAL_COUNTER.next_serial(), time: InputTime::from_millis(0) }` + `pointer.frame(self)` for every held button in `self.pointer.pressed_buttons` that is **not** in `self.pointer.suppressed_buttons`, so clients never get stuck with a latched mouse button across VT switch, window focus loss, or screen lock.
          3. Clear `self.pointer.pressed_buttons` and `self.pointer.suppressed_buttons`.
          4. Cancel touch (`touch.cancel(self)` + `touch.unset_grab(self)`), cancel tablet tools (`tablet::cancel_all_tools(self)`), reset gestures (`self.gestures.reset()`), clear `self.dnd_grab_active = false`, call `toplevel_drag::cancel_active_drag(self)`, clear `self.dnd_icon = None`, and deactivate pointer constraints (`pointer_constraints::deactivate_active_constraint(self, false)`).
          5. At session-lock call sites (`SessionLockHandler::lock` and `LockedClientDied`), call `self.clear_pointer_focus()` **after** `cancel_all_input_grabs()` so synthetic releases reach the previously focused client before pointer focus is cleared.
    - **B2 — Touch `touch_output_map` negative caching & empty-config fast path**:
      - `crates/leaf/src/state/mod.rs`: change `pub touch_output_map: HashMap<String, Option<String>>` (~L556).
      - `crates/leaf/src/backend/udev/input.rs`: update `on_device_added` / `on_device_removed` / `apply_input_config` (~L30-108) to insert `Option<String>` (both `Some(output)` and `None` for unmapped touch devices).
      - `crates/leaf/src/input/touch.rs`: `resolve_touch_monitor` (~L28-72), `map_touch_position` (~L97-111).
      - `crates/leaf/tests/headless_input.rs`: update existing `touch_output_map` test assertions (~L5833) to `Option<String>`.
      - **Design & edge cases**:
        - In `resolve_touch_monitor`: if `device_id` is found in `state.touch_output_map`, use that cached `Option<String>` directly (so `Some(None)` short-circuits without calling `config.input.resolve_device` or compiling regexes).
        - In `map_touch_position`: short-circuit before calling `device.id()` / `device.name()` (avoiding per-`TouchMotion` `String` allocations) when `state.touch_output_map.is_empty() && state.config.input.devices.is_empty()`.
    - **B3 — `MirrorRenderCache` persistent `Id` & `DamageBag` for mirror damage tracking**:
      - `crates/leaf/src/render/mod.rs`: `MirrorRenderCache` (~L296-382), `assemble_mirror_output_elements` (~L495-513), `assemble_mirror_output_elements_multigpu` (~L780-799).
      - **Design & edge cases**:
        - Store a stable `id: Id` (minted once via `Id::new()` per cache creation) and `damage_bag: DamageBag<i32, Buffer>` (`smithay::backend::renderer::utils::DamageBag`) on `MirrorRenderCache`.
        - Whenever the offscreen `OutputDamageTracker::render_output` produces non-empty damage (or on initial render / cache recreation), record the damaged buffer-space rects (or full buffer rect `Rectangle::from_size((source_phys.w, source_phys.h).into())`) into `cache.damage_bag.add(...)`, which automatically increments its internal `CommitCounter`. When `render_output` produces empty damage on a previously rendered cache, do **not** call `damage_bag.add(...)` so the `CommitCounter` stays unchanged.
        - In both `assemble_mirror_output_elements` and `assemble_mirror_output_elements_multigpu`, construct the mirror element via `TextureRenderElement::from_texture_with_damage(cache.id.clone(), renderer.context_id(), Point::from((f64::from(dest.loc.x), f64::from(dest.loc.y))), texture, 1, Transform::Flipped180, Some(1.0), None, Some(Size::from((dest.size.w, dest.size.h))), None, cache.damage_bag.snapshot(), Kind::Unspecified)` instead of `TextureBuffer::from_texture(..., None)` (which mints a fresh `Id::new()` every frame and defeats mirror `DrmCompositor` damage tracking).
    - **B4 — `zwlr_screencopy_v1` `last_clear_color` invalidation & lock-time cache eviction**:
      - `crates/leaf/src/handlers/screencopy.rs`: `CachedScreencopyTarget` (~L40-48), `ScreencopyManagerState::clear_cache(&mut self)`, cache reuse path (~L532-617).
      - `crates/leaf/src/handlers/session_lock.rs`: `SessionLockHandler::lock` (~L78-82).
      - **Design & edge cases**:
        - Add `last_clear_color: Option<Color32F>` to `CachedScreencopyTarget`. When reusing a cached target, if `target.last_clear_color != Some(clear_color)`, force `age = 0` (matching `crates/leaf/src/handlers/image_capture.rs:135`) so background/fullscreen-black transitions never leave stale pixels in the cached renderbuffer. Update `target.last_clear_color = Some(clear_color)` after a successful `render_output`.
        - Add `ScreencopyManagerState::clear_cache(&mut self)` (clearing `self.cache`) and invoke it in `SessionLockHandler::lock()` alongside `image_capture::fail_all_pending_frames` and `export_dmabuf::cancel_all_pending` so cached unlocked desktop renderbuffers are evicted immediately on session lock.
    - **B5 — Empty-monitor FFM guard & DPMS-off lock/layer fallback frame callbacks**:
      - `crates/leaf/src/input/pointer/mod.rs`: `focus_follows_mouse` empty-monitor branch (~L330-352).
      - `crates/leaf/src/render/frame_callbacks.rs`: `has_occluded_or_unviewed_windows` (~L66-108), `send_fallback_frame_callbacks` (~L464-489).
      - `crates/leaf/src/backend/udev/mod.rs`: `last_fallback_check` cache key tuple (~L211 and fallback timer arming site).
      - **Design & edge cases**:
        - In `input/pointer/mod.rs`: guard the empty-monitor FFM branch (`else if let Some(mid) = current_monitor ...`) with `!hit.as_ref().is_some_and(|h| h.is_above_workspace_layer() || h.is_popup)` so hovering a `Top`/`Overlay` layer surface (e.g., bar/launcher/notification) or an `xdg_popup` does not unexpectedly switch focused monitor or clear `on_demand_layer_surface`.
        - In `render/frame_callbacks.rs`:
          - Update `has_occluded_or_unviewed_windows` so it does not early-return `false` when `state.mapped_windows.is_empty()` if there is an inactive (DPMS-off) output with a session-lock surface or layer-shell surface (or when `state.is_session_locked()` and any output is inactive).
          - Update `send_fallback_frame_callbacks` to also deliver throttled fallback frame callbacks (`OCCLUDED_FRAME_THROTTLE`) to lock surfaces and layer-shell surfaces (plus their popups) attached to outputs **not** in `active_monitors` (DPMS-off), so lockers and bars never stall while displays are powered off.
        - In `backend/udev/mod.rs`: include `state.layer_surface_to_monitor.len()` in `last_fallback_check`'s cache key tuple so newly mapped non-exclusive `Overlay`/`Top` layer surfaces on a DPMS-off monitor invalidate the cached `false` result and arm the 1 Hz fallback frame callback timer.
    - **B6 — Documentation & man page sync**:
      - `docs/man/leaf-config.5`: remove invalid `.BR "tablet",` (~L294) from `device { match ... type="..." }` (`InputDeviceType::parse` only accepts `pointer`, `touchpad`, `trackpoint`, `touch`).
      - `docs/config-and-ipc.md`: add Phase 10 KDL keys (`output { allow-overlay-scanout }`, `input { touch { output } }`, `device { map-to-output }`, `scroll-button-lock`), document `DESKTOP_STARTUP_ID` / `LEAF_NO_HW_CURSOR=1` / `LEAF_NO_OVERLAY_SCANOUT=1` where appropriate, and update the session-lock IPC policy note (~L286) so read-only `layout save` and `rule list` accurately match the server's lock policy.
      - `docs/architecture.md`: update stale Smithay rev `cb93115` (~L178) to `73a71f65`, add `scroll-button-lock` / `touch` / `map-to-output` (~L127), and ensure `wp_presentation`, `DESKTOP_STARTUP_ID`, and `LEAF_NO_HW_CURSOR=1` are accurately reflected.
      - `book/src/reference/leafctl.md` (~L116), `book/src/reference/protocols.md`, `book/src/reference/configuration.md`, `book/src/guides/hardware.md`: align session-lock read-only `layout save` / `rule list` wording, `LEAF_NO_HW_CURSOR=1`, `DESKTOP_STARTUP_ID`, and `device` type list (ensure `"tablet"` is not advertised as a valid `device { match type="..." }` value).
  - **Key Invariants / Acceptance Criteria**:
    - **B1**: Headless input tests verifying `cancel_all_input_grabs()` unsets active grabs before delivering synthetic `wl_pointer.button(Released)` for held non-suppressed buttons (so active DnD grabs are cancelled without triggering a drop), does **not** emit release for suppressed buttons, clears `dnd_grab_active` / `dnd_icon` / `pressed_buttons` / `suppressed_buttons`, and cancels active `toplevel_drag`.
    - **B2**: Unit/headless input tests verifying negative cache (`Some(None)`) in `touch_output_map` short-circuits `resolve_device` and that `touch_output_map.is_empty() && config.input.devices.is_empty()` resolves touch coordinates without per-device lookup.
    - **B3**: Offscreen render test verifying `MirrorRenderCache` preserves the same element `Id` across mirror frames, reports zero damage to the mirror `OutputDamageTracker` when the source is unchanged, and reports non-empty damage (advancing `damage_bag`'s `CommitCounter`) when the source renders new damage.
    - **B4**: Offscreen screencopy test verifying changing `clear_color` (e.g. normal background -> fullscreen black) invalidates cached renderbuffer age (`age = 0`) and produces exact new pixels, and verifying `SessionLockHandler::lock()` evicts `screencopy_manager_state.cache`.
    - **B5**: Headless input test verifying hovering a `Top`/`Overlay` layer surface or popup on an unfocused monitor does not trigger empty-monitor FFM; unit/headless test verifying `has_occluded_or_unviewed_windows` and `send_fallback_frame_callbacks` service lock surfaces and layer-shell surfaces on DPMS-off outputs even when `mapped_windows` is empty.
    - **B6**: `rg` check confirming `"tablet"` is removed from `leaf-config.5` `device` type list and stale `cb93115` rev is gone from `docs/architecture.md`; `just presubmit` passes cleanly.
