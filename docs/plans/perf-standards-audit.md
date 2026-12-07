# `leaf` Performance, Latency & Standards Compliance Audit

**Target**: `main` @ `msstkyrp` (`45fa59ae`), verified directly against `leaf` source and pinned Smithay (`8137aa2`).

---

## Executive Summary

After the initial 7-batch audit + polish pass, `leaf`'s architecture, safety, and maintainability are in great shape. This focused re-audit drilled exclusively into **runtime rendering/interaction overhead** and **Wayland/XWayland protocol spec compliance**, uncovering **12 High-impact** and **16 Medium-impact** items that directly affect frame pacing, direct scanout, 1000 Hz+ mouse/resize latency, laptop battery life, and real-world app compatibility (Firefox, Chromium, Electron, GTK4/Qt, mpv, Waybar, games).

The single highest-leverage architectural upgrade is **caching `WorkspaceLayout` per monitor in `LeafState`** (keyed by a monotonic `core.layout_generation: u64`) combined with **zero-allocation `partition_split_children`**, **VBlank-timed frame callbacks**, and **unblocking fullscreen direct scanout**.

---

## 1. Rendering, DRM, Direct Scanout & Frame Pacing

### High Impact

#### R-H1. Three stacked blockers prevent fullscreen primary-plane direct scanout (and cause GPU overdraw + bar-driven repaints)
- **Locations**: `crates/leaf/src/render/mod.rs:290-294`, `crates/leaf/src/backend/udev/surface.rs:151-160, 299`, `crates/leaf/src/backend/udev/drm/mod.rs:56-61`, `crates/leaf-config/src/schema.rs:211`
- **Evidence**:
  1. `SUPPORTED_COLOR_FORMATS` puts `Argb8888` first, and `compute_frame_flags` sets only `ALLOW_PRIMARY_PLANE_SCANOUT` (omitting `ALLOW_PRIMARY_PLANE_SCANOUT_ANY`). Without `ALLOW_PRIMARY_PLANE_SCANOUT_ANY`, Smithay rejects direct scanout for any fullscreen client using `Xrgb8888`, `Abgr8888`, `Xbgr8888`, or 10-bit formats.
  2. `render/mod.rs:291-293` pushes `WlrLayer::Top`, `Bottom`, and `Background` *behind* the fullscreen window. For fullscreen clients with alpha-capable formats without `set_opaque_region` (games, mpv, XWayland), Smithay cannot cull those layers—blocking primary-plane scanout, causing GPU overdraw, and allowing `waybar` ticks to damage/re-composite the fullscreen output. `frame_callbacks.rs:163-169` also keeps sending frame callbacks to those occluded layers.
  3. `surface.rs:299` clears to `general.background` (`#161920`, non-black), which fails Smithay's `crtc_background_matches_clear_color` check for non-opaque or letterboxed fullscreen content (e.g. 16:9 on `2256×1504` 16:10 laptop).
- **Fix**: Put opaque formats (`Xrgb8888`, `Xbgr8888`) first in `SUPPORTED_COLOR_FORMATS`; add `FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT_ANY` when `allow_primary_scanout` is true; pass opaque black `clear_color` during direct-scanout-eligible fullscreen; omit `Top`/`Bottom`/`Background` layers and their frame callbacks during unoccluded fullscreen.

#### R-H2. `wl_surface.frame` callbacks sent on `queue_frame` instead of `DrmEvent::VBlank` (extra frame latency + NVIDIA explicit-sync release race)
- **Locations**: `crates/leaf/src/backend/udev/surface.rs:414-425`, `crates/leaf/src/backend/udev/drm/mod.rs:812-825`
- **Evidence**: Sending `send_output_frame_callbacks` immediately after `queue_frame()` wakes clients ~1 refresh period *before* scanout—adding nearly a full frame of input-to-photon latency. Worse, on GL-composited frames, waking clients before GPU completion lets them commit a replacement buffer that drops the previous `InnerBuffer` and signals `linux-drm-syncobj-v1` `release_point` on the CPU while the GPU is still reading it.
- **Fix**: Move `send_output_frame_callbacks` and `flush_x11_coalesced_configures` for queued frames to `DrmEvent::VBlank` after `frame_submitted()` (keeping immediate delivery only for the `render_result.is_empty` fast-path).

#### R-H3. Phantom extra render pass on every VBlank where a commit arrived in the same dispatch cycle
- **Locations**: `crates/leaf/src/backend/udev/mod.rs:208, 295, 361`, `crates/leaf/src/backend/udev/drm/mod.rs:812-825, 834-881`
- **Evidence**: `display.dispatch_clients` inserts `mid` into `state.redraw_requested`, then `handle_drm_event` (`VBlank`) immediately calls `render_crtc` → `render_and_queue` without removing `mid` from `state.redraw_requested`. At the end of the same loop turn, `flush_redraws` sees `mid` still in `redraw_requested` and arms `RedrawPending`, guaranteeing a wasted render pass on the next VBlank.
- **Fix**: Clear `self.monitor_id` from `state.redraw_requested` inside `render_and_queue` (or let `handle_drm_event` merely transition `vblank_state` and insert into `redraw_requested`, letting the single `flush_redraws` pass at the end of the turn render after `reconcile_outputs` and `process_dmabuf_imports`).

#### R-H4. Permanent 60 Hz `FallbackFrameTick` wakeups + 60 FPS background rendering of hidden/occluded windows
- **Locations**: `crates/leaf/src/backend/udev/mod.rs:367-392`, `crates/leaf/src/render/frame_callbacks.rs:51-88, 191-214`, `crates/leaf/src/handlers/compositor.rs:130-135`
- **Evidence**: Whenever *any* window exists on an unviewed workspace (the normal state of a tiling WM) or behind monocle/fullscreen, `FallbackFrameTick` fires every **16 ms (60 Hz)** forever, feeding 60 FPS frame callbacks to hidden/occluded clients. Clients behind monocle/fullscreen then commit at 60 FPS and hit `compositor.rs:130-135`, triggering 60 unnecessary `render_and_queue` dry-runs/sec on the active monitor.
- **Fix**: Throttle occluded/unviewed fallback frame callbacks to ~1 Hz (`Duration::from_secs(1)`); skip inserting `mid` into `redraw_requested` in `compositor.rs` when `wid` is occluded by fullscreen or monocle on that workspace.

### Medium Impact

- **R-M1. Missing `wp_presentation` (`presentation-time`) & discarded `DrmEventMetadata`** (`crates/leaf/src/backend/udev/drm/mod.rs:136`): Wire Smithay's `PresentationState`, forward `DrmEventMetadata` timestamps/sequences, and deliver `OutputPresentationFeedback` on `DrmEvent::VBlank` for smooth A/V sync and VRR frame pacing.
- **R-M2. `render_result.needs_sync()` ignored before `queue_frame`** (`crates/leaf/src/backend/udev/surface.rs:412-414`): Call `elem.sync.wait()` *only* when `render_result.needs_sync()` is `true` (when kernel/EGL fence export is unavailable) to guarantee no incomplete GPU scanout while staying 100% non-blocking when fencing works.
- **R-M3. Single transient error permanently latches HW cursor / VRR off** (`crates/leaf/src/backend/udev/surface.rs:285-287, 337, 371`): Require consecutive cursor failures (or reset on `cursor_status` change) and don't permanently clear `vrr_capable` on transient errors.
- **R-M4. Per-frame render allocations** (`crates/leaf/src/render/mod.rs:910-918, 984`, `crates/leaf/src/backend/udev/drm/mod.rs:838, 885`): Avoid per-frame `Vec` in `push_layer_elements`, skip popup loops when 0 popups exist, use `damaged_monitors.clear()` instead of `mem::take`, and cache `vrr_mode` on `DrmOutputSurface`.
- **R-M5. Screencopy per-frame 4K `GlesRenderbuffer` allocation + full-output `age=0` re-render + CPU swizzle** (`crates/leaf/src/handlers/screencopy.rs:432-570`): Cache offscreen `GlesRenderbuffer` + `OutputDamageTracker` per `(MonitorId, size)` while active and advertise `Xbgr8888`/`Abgr8888` to avoid 8.3M-pixel CPU swizzle.

*(Low: animated cursor commits waking all monitors `handlers/compositor.rs:150`; per-surface `DmabufFeedback` tranches; refresh-rate-derived retry timeout instead of hardcoded 16 ms for 144 Hz monitors.)*

---

## 2. Input, Interaction & Event-Loop Latency

### High Impact

#### I-H1. Uncached `layout::compute_layout()` runs 1–3× on every 1000 Hz+ pointer motion event (and every frame)
- **Locations**: `crates/leaf/src/input/pointer/mod.rs:236, 310, 357`, `crates/leaf/src/handlers/pointer_constraints.rs:110-180`, `crates/leaf/src/input/pointer/grab.rs:165, 626, 650, 678`
- **Evidence**: Normal hover runs `compute_layout()` 1× per 1000 Hz motion event; active/pending `zwp_pointer_constraints_v1` (games at 1000–8000 Hz) runs it **2–3×** per event plus heap-clones `RegionAttributes` (`confined.region().cloned()`); `RepositionTiled` and `MarqueeSelect` run it on every motion event even though the tree is static.
- **Fix**: Add a monotonic `layout_generation: u64` on `leaf_core::State` (bumped on mutations) and cache `HashMap<MonitorId, WorkspaceLayout>` in `LeafState::cached_layout(monitor_id)`, reused across `hit_test_and_layout`, `is_surface_visible`, `window_content_rect`, `pointer_constraints`, `grab`, and render. Clamp confined pointer regions inside `with_pointer_constraint` without cloning.

#### I-H2. `compute_workspace_layout` & `partition_split_children` perform `2 + 3S + 3` heap allocations per call (~18 allocs on a 6-window workspace)
- **Locations**: `crates/leaf-core/src/layout.rs:95, 114, 268`, `crates/leaf-core/src/tree.rs:1485-1491`, `crates/leaf-core/src/geometry.rs:247-325`
- **Evidence**: `layout.rs:95` calls `collect_leaves().len()` (allocating 2 `Vec`s) solely to check `leaf_count == 1` (in a canonical alternating tree, `nodes.get(root).is_some_and(Node::is_leaf)` is O(1) with 0 allocations!). Every internal `Split` node then allocates 3 `Vec`s (`weights`, `spans`, `out`) in `partition_split_children` → `partition_span`.
- **Fix**: Use `Node::is_leaf` for `single_leaf`, replace the 3-`Vec` pipeline with a zero-allocation `for_each_split_child_rect` callback, and pre-size `layout.leaves`/`dividers`/`floating`.

#### I-H3. 1000–2000 Hz unquantized `SetSplitDivider` during `SplitDivider` / `ResizeTiled`
- **Locations**: `crates/leaf/src/input/pointer/grab.rs:551, 577-620`, `crates/leaf/src/state/effects.rs:135, 184`
- **Evidence**: Comparing raw `f32::to_bits()` dispatches `SetSplitDivider` on every subpixel delta (and `ResizeTiled` dispatches it **twice** per motion event—for H and V separately—recomputing and configuring the entire workspace up to 2000×/sec, plus running `sync_surface_output` on every configure).
- **Fix**: Quantize `SplitDivider`/`ResizeTiled` to integer pixels (`(ratio * pair_span).round() as i32 != last_applied_px`), combine H+V resize into a single core action, and skip `sync_surface_output` when `host_monitor` hasn't changed.

### Medium Impact

- **I-M1. `CompositorHandler::commit` runs O(outputs × layers) scan & double `root_surface_of` on every client frame** (`crates/leaf/src/handlers/compositor.rs:97-157`): Fast-path `surface_to_window` O(1), gate `session_lock::handle_surface_commit` on `is_session_locked()`, add `layer_surface_to_monitor: HashMap<ObjectId, MonitorId>`, route cursor commits to `request_cursor_redraw()`, and skip `sync_workarea`/`reevaluate_focus` on layer commits whose geometry/interactivity didn't change.
- **I-M2. Redundant `monitor_at()`, `set_compositor_cursor`, and empty popup scans at 1000 Hz** (`crates/leaf/src/input/pointer/mod.rs:306, 787`, `crates/leaf/src/input/pointer/hit_test.rs:232-295`): Resolve `monitor_id` once per motion, short-circuit unchanged `set_compositor_cursor`, and track active popup count to skip popup hit-test loops in O(1) when zero popups exist.
- **I-M3. Per-wakeup `has_occluded_or_unviewed_windows` O(W × M) scan & `flush_redraws` `Vec` allocation on every 1000 Hz input wakeup** (`crates/leaf/src/backend/udev/mod.rs:367-370`, `crates/leaf/src/backend/udev/drm/mod.rs:838`): Gate fallback timer check behind a dirty flag; reuse a scratch buffer in `flush_redraws`.
- **I-M4. `prune_stale_receptacles` scans all `SolidElementCache` entries on every core action whenever any receptacle exists** (`crates/leaf/src/state/effects.rs:20, 37`): Gate on actions/events that can actually remove/consume receptacles.

*(Low: skip `ext_workspace::sync_ext_workspaces` on same-workspace `FocusChanged`; pre-apply `nested_mod` in `CompiledKeymap`; reuse `ipc_events` capacity.)*

---

## 3. Wayland & XWayland Standards Compliance

### High Impact (Real Client-Breaking Spec Violations)

#### S-H1. `xdg_popup` grab dismissal never sends `popup_done`, ignores `serial`, and lacks a grab stack
- **Locations**: `crates/leaf/src/handlers/xdg_shell.rs:88-124, 324-340`, `crates/leaf/src/input/pointer/mod.rs:525-528`, `crates/leaf/src/handlers/session_lock.rs:39`, `crates/leaf/src/state/focus.rs:80, 102-104`
- **Impact**: Clicking outside a menu, switching workspace, or locking the session clears `popup_grab_surface` without sending `xdg_popup.popup_done`, leaving context menus/dropdowns stuck open in Firefox, Chromium, Electron, GTK4, and Qt; nested submenus overwrite the single grab slot instead of cascading top-to-bottom.
- **Fix**: Track a `Vec<PopupSurface>` grab stack on `ShellFocusArbiter`, validate `serial` in `grab()`, and add a `dismiss_popup_grabs()` helper that sends `send_popup_done()` top-to-bottom on outside click, session lock, or parent unmap/invisibility.

#### S-H2. `wl_surface.enter`/`leave` & `wp_fractional_scale_v1` never propagate to subsurfaces, `xdg_popup`s, or client cursor surfaces
- **Locations**: `crates/leaf/src/state/outputs.rs:309-323`, `crates/leaf/src/handlers/compositor.rs:171-193`, `crates/leaf/src/handlers/seat.rs:119-125`
- **Impact**: Blurry or mis-scaled GPU subsurfaces (Firefox, Chromium, Electron, mpv), menus (`xdg_popup` in GTK4/Qt), and client-rendered cursors on mixed-DPI / fractional-scale setups.
- **Fix**: Traverse `with_surface_tree_downward` (and attached `PopupManager::popups_for_surface`) inside `sync_surface_output()`, resolve root/popup monitor in `new_fractional_scale()`, and sync client cursor surface output/scale on monitor crossing and `cursor_image`.

#### S-H3. Spurious `wl_pointer.axis_stop` sent on every `AxisSource::Finger` touchpad scroll frame
- **Location**: `crates/leaf/src/input/pointer/mod.rs:614-648` (`handle_pointer_axis`)
- **Impact**: Collapsing `event.amount(axis): Option<f64>` from `None` to `0.0` causes every vertical touchpad scroll frame to emit `axis_stop(Horizontal)` (and vice versa), breaking kinetic scrolling / inertia in Firefox, Chromium, and GTK4 on laptop touchpads.
- **Fix**: Distinguish `Some(0.0)` (actual finger lift -> emit `frame.stop(axis)`) from `None` (axis not part of this event -> do **not** emit `stop`).

#### S-H4. `zwlr_screencopy_manager_v1` double-rotates captures on transformed (90°/180°/270°) outputs
- **Location**: `crates/leaf/src/handlers/screencopy.rs:183, 190-214, 369, 474`
- **Impact**: `grim` and `xdg-desktop-portal-wlr` produce sideways/upside-down screenshots on rotated monitors because `screencopy` captures in pre-transformed logical orientation instead of physical `mode.size` buffer orientation (and clients apply `wl_output.transform` themselves).
- **Fix**: Capture in untransformed `mode.size` with the output's `Transform` (and transform `CaptureOutputRegion` logical rects into physical buffer coordinates).

#### S-H5. XWayland `_NET_ACTIVE_WINDOW` (`XwmHandler::active_window_request`) is unimplemented
- **Location**: `crates/leaf/src/handlers/xwayland.rs:383-857`
- **Impact**: XWayland apps (Steam, JetBrains IDEs, Discord/Electron under X11, `wmctrl`/`xdotool`) cannot focus/activate existing windows via `_NET_ACTIVE_WINDOW`.
- **Fix**: Implement `XwmHandler::active_window_request` (gated on `!is_session_locked()`, routing through `CoreAction::FocusWindow` / workspace switch).

### Medium Impact

- **S-M1. `xdg_toplevel.wm_capabilities` & CSD `move_request`/`resize_request`** (`crates/leaf/src/state/mod.rs:380`, `crates/leaf/src/handlers/xdg_shell.rs:34-186`): Use `XdgShellState::new_with_capabilities(&display_handle, [WmCapabilities::Fullscreen])` so CSD apps don't draw dead maximize/minimize buttons; implement `move_request`/`resize_request` for floating Wayland windows and send configure on `unmaximize_request`.
- **S-M2. `zwlr_layer_shell_v1` null-buffer unmap & cross-monitor `Exclusive` focus** (`crates/leaf/src/handlers/layer_shell.rs:97-130`, `crates/leaf/src/state/focus.rs:215-234`): Handle `BufferCommit::Removed` and check `Exclusive` layer surfaces across all outputs (preferring focused monitor).
- **S-M3. `xdg_activation_v1` token validation** (`crates/leaf/src/handlers/desktop_protocols.rs:23-58`): Validate token age/serial before switching workspaces or stealing focus.
- **S-M4. `zwp_pointer_constraints_v1` live `set_region` re-clamp** (`crates/leaf/src/handlers/pointer_constraints.rs:193-204`): Re-clamp pointer immediately when an active confined pointer's region shrinks past current pointer location.
- **S-M5. `ext_workspace_v1` multi-monitor `Active` state & immutable `id`** (`crates/leaf/src/handlers/ext_workspace.rs:118-128, 252`): Mark workspaces visible on any monitor as `Active` (or track stable numeric IDs separate from mutable names).
- **S-M6. `wl_compositor` v6 (`preferred_buffer_scale` / `preferred_buffer_transform`)** (`crates/leaf/src/state/mod.rs:360`): Upgrade to `CompositorState::new_v6` and call `compositor::send_surface_state` in `sync_surface_output`.
- **S-M7. Floating `xdg_toplevel` `min_size`/`max_size` clamping** (`crates/leaf/src/state/effects.rs:130-164`): Clamp floating window configures and interactive floating resizes to client-committed `min_size`/`max_size`.

*(Low: defer `ext_session_lock_v1::locked` until post-scanout; XWayland initial configure before `set_mapped(true)` + `Xft.dpi`; `set_fullscreen` target `WlOutput`; scale-only output change window sync; `send_head_diff` `description` update.)*

---

## 4. Recommended Remediation Batches

These break down cleanly into **4 tight, high-impact batches**:

| Batch | Focus | Tier | Findings Addressed |
| :--- | :--- | :---: | :--- |
| **1. Layout Cache & Zero-Alloc Core/Input Hot Paths** | `core.layout_generation` + `LeafState` layout cache, zero-alloc `partition_split_children` & `single_leaf`, quantized/combined tiled resize, fast-path `CompositorHandler::commit`, popup counter, dirty-gated fallback check | Tier 1/2 | I-H1, I-H2, I-H3, I-M1–M4, R-M4 |
| **2. Direct Scanout, VBlank Pacing & `wp_presentation`** | Unblock fullscreen direct scanout (`Xrgb8888`, `ALLOW_PRIMARY_PLANE_SCANOUT_ANY`, black clear, fullscreen layer culling), VBlank-timed frame callbacks (fixing latency + NVIDIA syncobj release race), eliminate phantom double VBlank render, 1 Hz occluded fallback + occluded commit skip, `wp_presentation`, `needs_sync()` guard, HW cursor/VRR latch resilience | Tier 3 | R-H1, R-H2, R-H3, R-H4, R-M1–M3 |
| **3. High-Impact Wayland & XWayland Standards Compliance** | `xdg_popup` grab stack + `popup_done` + serial validation, subsurface/popup/cursor `enter`/`leave` & `fractional_scale` propagation, `wl_compositor` v6, touchpad `axis_stop` fix, `screencopy` transform fix + cached renderbuffer, XWayland `_NET_ACTIVE_WINDOW` | Tier 2 | S-H1–H5, S-M6, R-M5 |
| **4. Remaining Protocol Compliance Polish** | `wm_capabilities([Fullscreen])` + floating Wayland `move_request`/`resize_request` + `min_size`/`max_size`, `layer_shell` null-buffer unmap + cross-monitor `Exclusive`, `xdg_activation` token validation, `pointer_constraints` live `set_region` re-clamp, `ext_workspace` multi-monitor `Active` & stable `id` | Tier 2 | S-M1–M5, S-M7 |
