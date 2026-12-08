# Post-Phases 8–10 Codebase Audit (Pruned)

Read-only full-codebase audit performed after landing Phases 8–10, then adversarially pressure-tested against the source tree and pinned Smithay (`73a71f65`) to strip out severity-inflated or low-value noise.

## Phase 0 Baseline

- **Codebase size:** 58,625 LOC (`src/`) + 39,865 LOC (`tests/`) across `leaf-core` (10.8k), `leaf-ipc` (1.6k), `leaf-config` (6.0k), `leafctl` (2.7k), and `leaf` (37.6k).
- **Purity:** `leaf-core`, `leaf-ipc`, `leaf-config`, and `leafctl` remain 100% Smithay/Wayland/IO-free.
- **Static signal:** 0 `clippy::perf` warnings, 0 `clippy::unwrap_used`, 0 `TODO`/`FIXME`/`HACK`, 7 justified `unsafe` blocks.
- **Coverage (`cargo llvm-cov --workspace --summary-only`):** 43.86% line / 50.04% function / 35.46% region workspace-wide. Strong coverage on new modules (`edid.rs` 99%, `render/geometry.rs` 99%, `solid_cache.rs` 93%, `multigpu.rs` 93%, `toplevel_drag.rs` 90%, `tearing.rs` 89%).
- **Severity summary (post-triage):** **0 P0**, **4 confirmed P1/P2 high-signal bugs + 1 observed flaky test**, **6 optional hygiene/cleanup fixes**.

---

## 1. Confirmed Bugs (Batch A — High Signal)

### A1. DRM overlay plane scanout (`allow-overlay-scanout #true`) is currently a no-op
- **Location:** `crates/leaf/src/render/mod.rs:1583, 1630, 1681, 1743` (`push_window_elements`, `push_override_redirect_elements`, `push_layer_elements`, `push_surface_popups`), `crates/leaf/src/backend/udev/surface.rs:876-890, 933-961` (`DrmOutputSurface::render_and_queue`).
- **Evidence:** Pinned Smithay (`73a71f6/src/backend/drm/compositor/mod.rs:3738`) gates `try_assign_overlay_plane` on:
  ```rust
  if element.kind() != Kind::ScanoutCandidate && element.kind() != Kind::Cursor {
      return Err(None);
  }
  ```
  `Kind::ScanoutCandidate` appears **0 times** in `crates/leaf/src/`; every surface element in `render/mod.rs` hardcodes `Kind::Unspecified`, so no window, video subsurface, or layer surface can ever be promoted to an overlay plane.
- **Related fallback bug:** In `surface.rs:946-956`, when Attempt 1 (`OVERLAY | PRIMARY | CURSOR`) and Attempt 2 (`PRIMARY | CURSOR`) both fail due to primary-plane rejection and Attempt 3 (`CURSOR`) succeeds, `overlay_scanout.on_overlay_fallback_succeeded()` is still credited, falsely latching overlay scanout off.
- **Fix:** Pass `Kind::ScanoutCandidate` for Wayland/X11 surface elements in `push_window_elements` (and optionally `push_layer_elements` / `push_override_redirect_elements`), relying on `FrameFlags::ALLOW_OVERLAY_PLANE_SCANOUT` to gate promotion per output. Only credit `on_overlay_fallback_succeeded()` when dropping *only* `ALLOW_OVERLAY_PLANE_SCANOUT` (Attempt 2, line 913) succeeds.

### A2. Cursor inactivity timer destroys and re-inserts a `calloop` source on every pointer event
- **Location:** `crates/leaf/src/state/mod.rs:1318-1348` (`arm_cursor_inactivity_timer`, `on_pointer_activity`), called from `crates/leaf/src/input/pointer/mod.rs:206, 449, 752`.
- **Evidence:** When `cursor.hide_after_inactive_ms` is configured, every 1000 Hz+ motion, button, and scroll event removes the `calloop::Timer` token and inserts a new timer source.
- **Fix:** Track `last_pointer_activity: Instant` on `LeafState`. Only call `arm_cursor_inactivity_timer()` when `self.cursor_inactivity_timer.is_none()`. In the timer callback, compute `elapsed = state.last_pointer_activity.elapsed()`; if `elapsed < threshold`, return `TimeoutAction::ToDuration(threshold - elapsed)` to reschedule in-place with zero allocations.

### A3. `ContextLost` recovery backoff drops drained redraws without scheduling a wakeup
- **Location:** `crates/leaf/src/backend/udev/drm/mod.rs:1558-1581, 1718-1721, 1748-1760, 1833-1895`, `crates/leaf/src/backend/udev/mod.rs:215-221`.
- **Evidence:** On `RenderQueueOutcome::ContextLost`, `render_crtc` ignores the `bool` return from `recover_from_context_lost(state)`. When rate-limited by `GpuRecoveryDecision::Backoff { retry_at }`, `state.redraw_requested` has already been drained into `redraw_scratch`, `flush_redraws` breaks without re-queuing, and `run_udev` computes `dispatch_timeout = None`—leaving outputs stale until an unrelated input or client event wakes the loop. Also, if a CRTC fails to re-acquire a renderer during recovery (`drm/mod.rs:1833-1895`), the stale `DrmOutputSurface` remains in `gpu.surfaces`.
- **Fix:** Return `Option<Instant>` (`retry_at`) from `recover_from_context_lost`. On backoff, re-insert the failed CRTC and unvisited scratch monitors, and clamp `run_udev`'s `dispatch_timeout` to `retry_at.saturating_duration_since(Instant::now())`.

### A4. `wp_pointer_warp_v1` ignores active `zwp_pointer_constraints_v1` (locked/confined) and nested popup offsets
- **Location:** `crates/leaf/src/handlers/pointer_warp.rs:22-93, 162-180` (`PointerWarpHandler::warp_pointer`, `resolve_warp_surface_bounds`).
- **Evidence:**
  1. `warp_pointer` never checks active pointer constraints on `seat_pointer.current_focus()`: under `Locked`, it illegally moves the pointer and emits `wl_pointer.motion`; under `Confined`, it can warp outside the confinement region or to another surface of the same client before snapping back.
  2. `resolve_warp_surface_bounds` adds `popup_kind.geometry().loc` directly to `popup_root`'s rect, omitting intermediate parent popup offsets for nested popups and CSD popup geometry offsets (contrast `hit_test.rs:590-594`).
- **Fix:** Reject warps when a `Locked` constraint is active; under `Confined`, require `surface == constrained_surface` and validate/clamp against the confinement region. Resolve cumulative popup position via `PopupManager::popups_for_surface(&popup_root)` matching `hit_test.rs:591-594`.

### A5. `xwayland.enabled` reload permanently latches `state.xwayland_enabled = false`
- **Location:** `crates/leaf/src/config_reload.rs:257-263` (`apply_config`).
- **Evidence:** Reloading `true -> false` latches `state.xwayland_enabled = false` while XWayland is still running, and reloading `false -> true` cannot restore it (`false && true == false`).
- **Fix:** Keep `state.xwayland_enabled` reflecting session-startup state and only log the restart-required info message when `state.config.xwayland.enabled != state.xwayland_enabled`.

### A6. Observed flaky test: `session_lock_client_crash_enters_locked_client_died_and_output_hotplug`
- **Location:** `crates/leaf/tests/headless_wayland.rs:3173-3186`.
- **Evidence:** Failed during `cargo llvm-cov` under parallel load because dropping `lock_client` followed by two fixed `comp.dispatch()` calls + `app_client.roundtrip()` is racy for client EOF + `session_lock_disconnect_ping` delivery.
- **Fix:** Poll with a bounded timeout (`poll_until`) until `matches!(comp.state().session_lock, SessionLockState::LockedClientDied)`.

---

## 2. Optional Hygiene & Cleanup (Batch B)

Low-effort, real improvements that are low-frequency in daily use:

1. **Unified input grab teardown (`cancel_all_input_grabs`):**
   - `crates/leaf/src/backend/udev/mod.rs:250-266`, `crates/leaf/src/backend/winit.rs:123-139`, `crates/leaf/src/handlers/session_lock.rs:45-77`, `crates/leaf/src/state/mod.rs:1058-1071`.
   - Consolidate duplicated teardown into one helper that sends synthetic `ButtonState::Released` for held non-suppressed pointer buttons before clearing `pressed_buttons`/`suppressed_buttons`, and consistently clears `dnd_grab_active` + calls `toplevel_drag::cancel_active_drag`.
2. **Touch `touch_output_map` negative caching:**
   - `crates/leaf/src/input/touch.rs:44-59, 97-111`, `crates/leaf-config/src/schema.rs:540-558`.
   - Cache `HashMap<String, Option<String>>` in `state.touch_output_map` and short-circuit when `touch_output_map.is_empty() && config.input.devices.is_empty()` so unmapped touchscreens never recompile `input.devices` regexes or allocate `String`s per `TouchMotion`.
3. **`MirrorRenderCache` persistent `TextureBuffer` / `Id`:**
   - `crates/leaf/src/render/mod.rs:503-512, 789-798`.
   - Reuse a stable `Id` + `CommitCounter` (or persistent `TextureBuffer`) instead of calling `TextureBuffer::from_texture(..., None)` (`Id::new()`) every mirror frame, restoring mirror `DrmCompositor` damage tracking.
4. **`zwlr_screencopy_v1` `clear_color` invalidation & lock-time cache eviction:**
   - `crates/leaf/src/handlers/screencopy.rs:41-48, 532-617`, `crates/leaf/src/handlers/session_lock.rs:80-81`.
   - Track `last_clear_color` on `CachedScreencopyTarget` (forcing `age = 0` on change, matching `image_capture.rs`) and clear the screencopy cache in `SessionLockHandler::lock()`.
5. **Empty-monitor FFM on layer surfaces & DPMS-off lock/layer fallback callbacks:**
   - `crates/leaf/src/input/pointer/mod.rs:340-351`: avoid triggering empty-monitor FFM when hovering `Top`/`Overlay` layer surfaces or popups.
   - `crates/leaf/src/render/frame_callbacks.rs:66-108, 464-489`: include inactive (DPMS-off) outputs with lock or layer surfaces in `has_occluded_or_unviewed_windows` and `send_fallback_frame_callbacks`.
6. **Docs sync (factual fix + Phase 10 drift):**
   - Remove invalid `.BR "tablet",` from `docs/man/leaf-config.5:294` (`InputDeviceType::parse` rejects `"tablet"`).
   - Sync Phase 10 KDL keys (`allow-overlay-scanout`, `touch.output`, `map-to-output`, `scroll-button-lock`), `DESKTOP_STARTUP_ID`, `wp_presentation`, `LEAF_NO_HW_CURSOR=1`, Smithay rev `73a71f65`, and read-only `layout save` / `rule list` lock wording across `docs/config-and-ipc.md`, `docs/architecture.md`, and `book/`.

---

## 3. Explicitly Pruned / Skipped (Low Value or Churn)

- **Monolithic test file splitting / harness consolidation:** Pure churn unless test compile times become a bottleneck.
- **`xdg_activation_v1` serial-only check (`desktop_protocols.rs:172-176`):** Requiring `set_surface` risks breaking legitimate Wayland launchers/clients that only pass `set_serial`, for minimal practical security gain in a single-UID session.
- **IPC `/tmp` & config-file TOCTOU (`ipc/mod.rs`, `parser/mod.rs`):** `$XDG_RUNTIME_DIR` is `0700` user-owned on systemd Linux, `SO_PEERCRED` gates every IPC connection, and config files are user-owned.
- **Minor `leaf-core` / `snapshot.rs` micro-allocations & P3 polish:** Not worth dedicated churn.

---

## Recommended Remediation Plan

| Batch | Scope | Items | Verification Tier |
| :---: | :--- | :--- | :---: |
| **A** | **Phase 9–10 Bugfixes** | A1 (`Kind::ScanoutCandidate` + overlay fallback), A2 (cursor inactivity timer), A3 (`ContextLost` backoff wakeup), A4 (`wp_pointer_warp_v1` constraints & nested popups), A5 (`xwayland.enabled` reload latch), A6 (flaky `session_lock_client_crash` test) | **Tier 3** *(A1/A3 touch DRM)* |
| **B** | **Optional Hygiene & Docs Sync** | Unified `cancel_all_input_grabs()`, touch `touch_output_map` negative cache, `MirrorRenderCache` stable `Id`, `screencopy` clear-color/lock cache, empty-monitor FFM / DPMS-off layer callbacks, `leaf-config(5)` & Phase 10 docs sync | **Tier 2** |
