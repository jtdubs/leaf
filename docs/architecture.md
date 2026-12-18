# `leaf` Architecture

## 1. Design Goals

- **Fast iteration & high testability**: Keep all window-management state and geometry computation pure, deterministic, and independent of Wayland/Smithay.
- **Strict crate boundaries & lightweight CLI**: Ship `leaf` (the Smithay compositor) alongside a tiny zero-Smithay `leafctl` binary (IPC + `validate`) so CLI calls and CI config validation never link EGL/DRM/libinput.
- **Daily-driver pragmatism**: Target real hardware from day one (NVIDIA RTX 4070 Ti desktop + HiDPI fractional-scale laptop), keeping visuals minimal (solid borders, gaps, drop-preview overlays; no rounded corners/blur in initial milestones).
- **Integrated XWayland**: Abstract window identity and metadata in `leaf-core` so native `xdg-shell` and `xwayland_shell_v1` windows share one unified tiling, rule, and focus pipeline.

---

## 2. Cargo Workspace Layout

```text
leaf/
├── Cargo.toml                 # Workspace root + pinned Smithay git rev
├── crates/
│   ├── leaf-core/             # Pure canonical N-ary tiling tree, workspaces, monitors, focus, rules, layout
│   ├── leaf-ipc/              # Wire protocol types (NDJSON), ShellAction wrapper over CoreAction
│   ├── leaf-config/           # KDL config AST, parser, validator, default config
│   ├── leafctl/               # Tiny zero-Smithay CLI binary (IPC client + `validate`)
│   └── leaf/                  # Smithay Wayland compositor binary
└── docs/
```

### Dependency Graph

```text
leaf-core      (100% pure Rust + serde; zero Wayland/Smithay/IO)
leaf-ipc       (depends on leaf-core, serde/serde_json)
leaf-config    (depends on leaf-core, leaf-ipc, kdl, miette)
leafctl        (depends on leaf-ipc, leaf-config, clap, clap_complete, clap_mangen; zero Smithay)
leaf           (depends on leaf-core, leaf-ipc, leaf-config, smithay, calloop, clap, clap_mangen)
```

Letting `leaf-ipc` and `leaf-config` depend on pure `leaf-core` avoids duplicating core domain types (`CoreAction`, `WindowRule`, `WindowMeta`, `Direction`, `LayoutMode`, `Rect`). `leaf-ipc` defines `ShellAction` wrapping `Core(CoreAction)` alongside shell-level actions (`Spawn`, `ReloadConfig`, `Exit`, `EnterMode`, `LatchNormal`, `StepBackMode`, `OutputEnable`, `OutputDisable`, `OutputMirror`, `SwitchXkbLayout`).

---

## 3. The `leaf-core` ↔ Smithay Boundary

The single most important architectural boundary in `leaf` is separating **synchronous logical state** from **asynchronous Wayland protocol state**.

### Command / Effect Loop

```text
Wayland / Input / IPC / Output Event
        │
        ▼
  [ Smithay Shell (leaf) ]
        │  translates to leaf_core::CoreAction / CoreEvent
        ▼
  [ leaf-core::State::apply(...) ]   (pure, synchronous, deterministic)
        │  returns Vec<Effect>
        ▼
  [ Smithay Shell (leaf) ]
        ├─ ConfigureWindow { id, rect, tiled, fullscreen, activated }
        ├─ CloseWindow { id }
        ├─ ReevaluateFocus   (processed by shell-level focus arbiter)
        ├─ EmitIpcEvent { event }
        └─ RequestRedraw { monitor_id }
```

### Two-Stage `xdg_toplevel` Initial-Configure / Initial-Map Lifecycle

In `xdg-shell`, clients create an `xdg_toplevel`, set `app_id`/`title`/`parent`, perform an **initial commit with no buffer**, and block waiting for the compositor's initial `xdg_surface.configure` before attaching their first buffer:
1. **Pending stage (shell-only)**: Newly created `xdg_toplevel`s live in a shell-only `pending_toplevels` map until their initial empty commit (when initial metadata is populated).
2. **Initial configure**: On initial empty commit, the shell queries/registers the pending window in `leaf-core` (evaluating window rules once) so the **initial `configure`** already carries the exact target inner `Rect` (minus border width, clamped to `>= 1x1`), all four `xdg_toplevel::State::Tiled{Left,Right,Top,Bottom}` states when tiled, and `xdg_toplevel.set_bounds`, without stealing focus or rendering borders yet.
3. **Activation (first buffer commit)**: On the first non-null buffer commit, the window is promoted to active/visible/focusable in `leaf-core`. If the surface is destroyed before committing a buffer, it is cleanly discarded without leaving ghost slots.

### Asynchronous Sizing, CSD Geometry, `min_size`, & Interactive Resize

- **In-flight configures**: `leaf-core` owns desired `Rect`s. Until a client commits a buffer acknowledging a new serial, the shell renders the last committed buffer cleanly anchored/clipped inside the target slot.
- **CSD `window_geometry` offset**: Always offset surface rendering and pointer hit-testing by `-xdg_surface.window_geometry.loc` so CSD clients (GTK4/libadwaita, Chrome) with shadow margins align flush with server borders.
- **`min_size` / `max_size`**: Tiled slot rects stay strictly independent of client min/max hints (preserving the exact partition invariant). Oversized buffers are clipped to the slot; undersized buffers are centered/anchored cleanly.
- **Interactive resize throttling**: During pointer-drag resizing (`Mod4 + right-drag` or direct split-divider drag), coalesce intermediate motion deltas so at most **one pending configure is in flight** (or once per output frame) per window, preventing configure-flood lag.
- **`xdg_popup` constraints**: Constrain `xdg_popup` positioners against the full monitor `geometry` (never the parent's narrow tiled slot) and render popups in a dedicated pass above their parent's layer, unclipped by sibling tiled windows.

---

## 4. Shell Focus Arbiter & Session Lock Security

### Shell-Level Focus Arbiter
Wayland keyboard focus is determined by a single shell-level arbiter evaluated whenever `leaf-core`, layer-shell, popup, or session-lock state changes (highest priority first):
1. Active `ext-session-lock-v1` lock surface (for the focused output)
2. Active `xdg_popup` keyboard grab
3. Highest-layer `wlr-layer-shell` surface with `KeyboardInteractivity::Exclusive` (`Overlay`, then `Top` — e.g., `tofi`)
4. Focused `wlr-layer-shell` surface with `KeyboardInteractivity::OnDemand` (until focus changes or click outside)
5. `leaf-core`'s derived `focused_window`

### `ext-session-lock-v1` (`swaylock`) Security Invariants
`SessionLockState` (`Unlocked | Locked { lock, lock_surfaces } | LockedClientDied`) is a **top-level shell state**, strictly separate from `leaf-core`'s layer stack:
- When `!= Unlocked`:
  - **Never render** workspace windows, floating windows, or `wlr-layer-shell` surfaces underneath (prevents leakage through translucent lock surfaces or `zwlr_screencopy` via `allow-when-locked` screenshot binds).
  - If `swaylock` crashes without calling `unlock_and_destroy`, transition to `LockedClientDied` and keep rendering a solid opaque screen — never fall back to the desktop.
  - Newly hotplugged outputs render solid opaque black until the lock client creates a `lock_surface` for them.
  - Suppress normal keybindings, layer-shell grabs, and mutating IPC commands; only `allow-when-locked=true` bindings and read-only IPC queries are permitted.

---

## 5. Compositor Subsystems (`crates/leaf`)

### Backends
- **Nested (`winit`)**: Primary development backend — runs `leaf` in a window inside `sway` (supports `--config <path>` / alternate modifier so host `sway` doesn't intercept `Mod4`).
- **Native TTY (`drm` / `gbm` / `udev` / `libinput` / `libseat`)**: Daily-driver backend for bare-metal sessions.
- **Standalone Headless (`--backend headless`)**: Display-less compositor backend (`crates/leaf/src/backend/headless/runner.rs`) requiring no TTY, `libseat`, DRM master, or host windowing system. Opens a GPU render node (`/dev/dri/renderD128` via EGL/GBM with `GbmBufferFlags::RENDERING`) for zero-copy `zwp_linux_dmabuf_v1` client rendering and DMA-BUF capture (`ext-image-copy-capture-v1`, `wlr-export-dmabuf-v1`, `zwlr_screencopy_manager_v1`), automatically falling back to `llvmpipe` software EGL (SHM capture) in containers/VMs without GPU nodes. Spawns `VIRTUAL-1..=N` via `--virtual-outputs <N>` (default `1`, `0` allowed).
- **Shared Runtime Virtual Outputs (`VirtualOutputManager`)**: Offscreen `GlesRenderbuffer` + `OutputDamageTracker` + damage-paced `calloop::timer::Timer` engine (`crates/leaf/src/backend/virtual_output.rs`) shared across `udev`, `winit`, and `--backend headless` for runtime `leafctl output create`/`destroy` displays without busy-spinning when idle.
- **In-Process Headless Harness (`HeadlessCompositor`)**: Minimal harness (`crates/leaf/src/backend/headless/harness.rs`) for automated end-to-end integration tests with real `wayland-client` connections (including simulated 2+ multi-output and hotplug topologies, synthetic keyboard/pointer/switch input injection, and **offscreen `GlesRenderer` FBO / `llvmpipe` pixel-assertion render tests** for fractional-scaling seams, border uniformity, CSD alignment, overlays, and session-lock opacity).

### Rendering, Borders & Fractional Scaling
- Smithay `GlesRenderer` (with `zwp_linux_dmabuf_v1` enabled from Phase 1 for `alacritty`/`google-chrome-stable`).
- Minimalist visual stack:
  - Solid background color (plus `wlr-layer-shell` background layer for `swaybg`).
  - Solid-color window borders (focused / focused-inactive / unfocused), with `smart_borders` and `smart_gaps`.
  - Translucent solid-color overlay for **drag-and-drop reposition previews** and selected internal-`Split` bounding-box highlighting.
  - No rounded corners, shadows, or blur in initial milestones.
- **Exact Fractional Scaling Rules (`scale 1.5` on `eDP-1`, `scale 2` on 4K `DP-1`/`DP-2`)**:
  - Logical output size = `ceil(physical / scale)` (reporting `round(scale * 120)` via `wp_fractional_scale_v1` and clipping render output to physical mode bounds).
  - Convert logical rects to physical render/damage rects by rounding **edges** (`p_x0 = round(x * s)`, `p_x1 = round((x + w) * s)`, `p_w = p_x1 - p_x0`), never `(x, w)` independently — prevents 1-physical-px background seams or overlaps between adjacent tiled windows.
  - Snap border thickness once to an integer physical pixel count (`max(1, round(border_width * scale))`) so all four borders have uniform physical width.

### Hardware-Specific Requirements (NVIDIA + Laptop)
- **NVIDIA (RTX 4070 Ti)**:
  - Wire up `wp_linux_drm_syncobj_manager_v1` (explicit sync) end-to-end: pass acquire/release timeline sync points through `GlesRenderer` and hold release points until scanout/GL completion.
  - Per-output DRM page-flip / vblank scheduling (so a 60Hz output never throttles a higher-refresh output), with a fallback frame-callback timer for occluded/unviewed/DPMS-off outputs.
  - Software cursor fallback when DRM cursor plane format/modifier constraints fail (or forced globally via `LEAF_NO_HW_CURSOR=1`).
  - Structured panic-hook logging (`$XDG_RUNTIME_DIR/leaf.log`) and clean TTY/libseat teardown in Phase 2 so bare-metal bring-up never fails silently.
- **Laptop & Per-Device Input / Power**:
  - Per-device `libinput` configuration (`touchpad`, `pointer`, `trackpoint`, `touch`, plus regex/type `device` override rules covering `accel-profile`, `accel-speed`, `click-method`, `tap-button-map`, `drag`, `drag-lock`, `dwt`, `disable-while-trackpointing`, `natural-scroll`, `left-handed`, `middle-emulation`, `scroll-method`, `scroll-button`, `scroll-button-lock`, `map-to-output`, and axis `scroll-factor`) re-applied live on `leafctl reload`.
  - Multi-layout XKB switching (`switch-xkb-layout`, `leafctl input switch-layout`, `leafctl query inputs`) and keyboard options (`caps:escape`, `numlock`).
  - `libinput` switch events (`lid:on` / `lid:off`) wired into config actions (e.g., disable/enable `eDP-1`).

### Wayland Protocol Surface (Daily-Driver Set)
- **Core (Phase 1)**: `wl_compositor`, `wl_shm`, `wl_seat`, `wl_output`, `xdg_wm_base` (`xdg-shell`), `zxdg_decoration_manager_v1` (prefer SSD/borderless), `wl_data_device_manager`, `zwp_linux_dmabuf_v1`, `wp_fractional_scale_manager_v1`, `wp_viewporter`, `wp_cursor_shape_manager_v1`.
- **Hardware / DRM (Phase 2)**: `wp_linux_drm_syncobj_manager_v1`.
- **Desktop Ecosystem (Phase 3)**:
  - `zwlr_layer_shell_v1` (`waybar`, `mako`, `wob`, `tofi`, `swaybg`)
  - `ext_session_lock_manager_v1` (`swaylock`) + `allow-when-locked=true` bindings
  - `ext_workspace_manager_v1` (native `waybar` workspace bar without scripts)
  - `zxdg_output_manager_v1` (logical output geometry for `slurp`/`grim` under fractional scaling)
  - `zwlr_output_manager_v1` & `zwlr_output_power_manager_v1` (`kanshi`, `wlr-randr`, DPMS power toggles)
  - `zwlr_screencopy_manager_v1` (for `grim`/`slurp`/`farge` and `xdg-desktop-portal-wlr` screencasting)
  - `zwlr_data_control_manager_v1` (`wl-copy`/`wl-paste` clipboard persistence)
  - `zwp_primary_selection_device_manager_v1`, `xdg_activation_v1` (with `XDG_ACTIVATION_TOKEN` and `DESKTOP_STARTUP_ID` export for spawned apps), `zwp_idle_inhibit_manager_v1`, `ext_idle_notifier_v1`
  - `zwp_pointer_constraints_v1` & `zwp_relative_pointer_manager_v1` (pointer lock/confine and relative motion for games/3D apps)
  - Startup environment export (`WAYLAND_DISPLAY`, `XDG_CURRENT_DESKTOP=leaf`, `XDG_SESSION_TYPE=wayland`, `XDG_SESSION_ID` when set, `DISPLAY`, `XCURSOR_THEME`, `XCURSOR_SIZE`) via `dbus-update-activation-environment` / `systemctl --user import-environment` for polkit agents (`polkit-soteria`, `hyprpolkitagent`) and portals.
- **XWayland (Phase 4)**: `xwayland_shell_v1` (Smithay `XWayland` + `X11Wm` surface adapter).
- **Public Release Readiness (Phase 5)**:
  - `zwp_keyboard_shortcuts_inhibit_v1`: Allows focused VM/remote-desktop/nested-compositor clients to inhibit compositor keybinds and quasi-mode while preserving DRM VT switching (`Ctrl+Alt+F1..F12`) and session-lock override.
  - `ext_foreign_toplevel_list_v1` & `zwlr_foreign_toplevel_management_v1`: Exposes active managed windows, state/output updates, and actions (`activate`, `close`, `set_fullscreen`) for taskbars (`waybar`'s `wlr/taskbar`), window switchers (`rofi`/`wofi`), and portal pickers (mutating requests gated on `!is_session_locked()`).
  - `zwlr_gamma_control_manager_v1`: Single-controller-per-output DRM CRTC gamma LUT control (`wlsunset`, `gammastep`) with safe non-`mmap` fd reads, automatic identity-ramp restore on disconnect, and VT-switch re-application.
  - **Drag-and-drop (DnD) drag-icon rendering & Wayland ↔ XWayland DnD**: Unified `PointerFocusTarget` (`Wayland(WlSurface)` | `X11(Box<X11Surface>)`) implementing `PointerTarget` and `DndFocus`, rendering active drag-icon surfaces above windows/popups and below the cursor (strictly cancelled and suppressed while session-locked).
  - **Session integration**: `contrib/leaf-portals.conf` (`xdg-desktop-portal` routing) and best-effort, non-blocking `systemd --user` `leaf-session.target` start/stop lifecycle.
- **Broader Ecosystem, Input & Desktop Parity (Phase 6)**:
  - **Modern Wayland & Flatpak sandbox protocols**:
    - `wp_single_pixel_buffer_v1` and `wp_alpha_modifier_v1` (composed natively via `render_elements_from_surface_tree`).
    - `xdg_foreign_v2`, `xdg_dialog_v1`, and `xdg_toplevel_tag_v1` (`xdg_toplevel_tag_manager_v1`) for cross-process portal/Flatpak transient dialog parenting (`transient_for` + `WindowType::Dialog`), modal dialog hints, and client-supplied toplevel tags (`WindowMeta.tag`).
    - `ext_data_control_v1` coexisting with `zwlr_data_control_manager_v1` through Smithay's unified `SelectionHandler`.
    - `wp_security_context_v1` (`handlers/security_context.rs`): accepts sandboxed clients on dedicated `calloop` listener sockets, tags `ClientState.security_context`, and filters privileged globals (`wp_security_context_manager_v1`, `zwlr_layer_shell_v1`, `ext_session_lock_manager_v1`, `zwlr_screencopy_manager_v1`, `zwlr_output_manager_v1`, `zwlr_output_power_manager_v1`, `zwlr_gamma_control_manager_v1`, `zwlr_data_control_manager_v1`, `ext_data_control_v1`, `zwlr_foreign_toplevel_management_v1`, `ext_foreign_toplevel_list_v1`, `ext_workspace_manager_v1`, `zwp_input_method_manager_v2`, `ext_output_image_capture_source_manager_v1`, `ext_foreign_toplevel_image_capture_source_manager_v1`, `ext_image_copy_capture_manager_v1`, `zwlr_export_dmabuf_manager_v1`, `zwp_virtual_keyboard_manager_v1`, `zwlr_virtual_pointer_manager_v1`) out of sandboxed registries.
  - **IME, touch, gestures & graphics tablets**:
    - `zwp_text_input_v3` + `zwp_input_method_v2` (`handlers/input_method.rs`): coordinates `InputMethodKeyboardGrab` below compositor keybind/VT-switch filters, renders IME candidate popups in the top overlay pass clamped to monitor bounds, and strictly suppresses `text_input` focus and unsets IME keyboard grabs while session-locked.
    - `wl_touch` (`input/touch.rs`) and `zwp_pointer_gestures_v1` (`input/gestures.rs`): absolute touch coordinate mapping onto outputs with session-lock isolation, client pinch/hold/swipe forwarding, and configurable multi-finger swipe bindings (`gestures { swipe ... }`).
    - `zwp_tablet_v2` / `zwp_tablet_tool_v2` (`input/tablet.rs`, `TabletSeatHandler`): `libinput` `DeviceCapability::TabletTool` registration, configurable output mapping (`input { tablet { output } }`), stylus proximity/axis/pressure/tilt/tip/button forwarding, and session-lock suppression (`zwp_tablet_pad_v2` deferred pending upstream Smithay support).
  - **Output mirroring / cloning**:
    - Mirrored outputs are tracked as explicit `OutputSurfaceRole::Mirror { source_name }` CRTCs in `DrmManager` (never added to `leaf-core`'s `Monitor` table, preserving the monitor-to-workspace bijection and avoiding phantom pointer space).
    - Source monitor damage propagates redraws to all mirror CRTCs; each mirror CRTC renders the source monitor's scene into an offscreen `Dmabuf` (on the primary GPU, imported into `MultiRenderer` via `ImportDma::import_dmabuf` for cross-GPU compatibility, with an `Offscreen<GlesTexture>` path for `GlesRenderer`-only tests) and composites a single `LeafRenderElement::Texture` (`TextureRenderElement`) scaled with aspect-ratio-preserving letterboxing/pillarboxing (opaque black bars) and full session-lock parity.
    - If a mirror's source output disconnects or is disabled, `output_config::reconcile_outputs` automatically promotes the mirror back to an independent monitor and cleanly re-attaches it if the source reconnects.
- **Gaming, Capture, Remote Desktop & Multi-GPU (Phase 7)**:
  - **Hybrid & Multi-GPU rendering (`backend/udev/drm/`, `backend/udev/surface.rs`)**:
    - Single-GPU systems stay on the zero-copy `single_renderer` fast path.
    - Render-capable secondary GPUs (`gpu.render_node == Some(target_rn)` with `target_rn != primary_rn`) acquire `GpuManager::renderer(&primary_rn, &target_rn, Fourcc::Abgr8888)` (`MultiRenderer`) for cross-GPU dmabuf import/copy.
    - Render-less secondary DRM devices (`gpu.render_node == None`, e.g. DisplayLink/USB-C docks) composite on `primary_rn` and scan out via `GbmFramebufferExporter::new(secondary.gbm.clone(), Some(primary_rn))` PRIME dmabuf export.
    - Client `Dmabuf`s are validated against primary and secondary render nodes; per-surface `zwp_linux_dmabuf_v1` feedback tranches strictly use `render_node.dev_id()` (never mismatched `cardN` dev IDs) and cleanly refresh + re-elect `primary_gpu` on GPU hotplug.
  - **Zero-copy GPU screen capture (`handlers/image_capture.rs`, `handlers/export_dmabuf.rs`)**:
    - `ext_image_copy_capture_v1` (`ext_output_image_capture_source_manager_v1` + `ext_foreign_toplevel_image_capture_source_manager_v1`) supporting both zero-copy DMABUF target buffers (`Bind<Dmabuf>`) and SHM fallback buffers for output and per-toplevel capture.
    - `zwlr_export_dmabuf_manager_v1` rendering outputs directly into GPU GBM `Dmabuf`s with zero CPU readback.
    - All capture globals are hidden from `wp_security_context_v1` sandboxed clients and strictly suppress desktop pixels while session-locked.
  - **Gaming & frame pacing (`handlers/tearing.rs`, `render/frame_callbacks.rs`)**:
    - `wp_presentation` (`PresentationState`): per-output presentation-time feedback with `Kind::ZeroCopy` reporting for direct-scanout planes.
    - `wp_fifo_v1` (`FifoManagerState`) and `wp_commit_timing_v1` (`CommitTimingManagerState`): signaled across full surface trees (toplevels + subsurfaces) on both output vblank and the occluded/unviewed fallback timer, invoking `blocker_cleared` so blocked commits resume without deadlocking hidden windows.
    - `wp_tearing_control_v1`: strictly opt-in (`output-port` / `output-device` `allow-tearing #true` + unoccluded fullscreen + client `PresentationHint::Async` + `!is_session_locked()`). Actual DRM `PAGE_FLIP_ASYNC` submission awaits upstream Smithay `DrmCompositor` async-flip flags beyond pinned rev `908eee48`, safely falling back to VSync/VRR scanout.
  - **Virtual input (`handlers/virtual_input.rs`)**:
    - `zwp_virtual_keyboard_v1` and `zwlr_virtual_pointer_v1` (filtered out of `wp_security_context_v1` sandboxed clients) routing through `leaf`'s standard keyboard/pointer pipelines, session-lock focus arbiter, and keybind filter, with custom keymap/cleanup handling and Smithay's IME grab loop guard (`input_forward_bypassing_grab`).
- **Wayland Ecosystem, Capture Efficiency & DRM Resilience (Phase 10)**:
  - **Modern client protocols**: Self-contained `xdg_toplevel_drag_v1` (browser/IDE tab tear-off with pointer hit-test exclusion of the dragged toplevel), `wp_pointer_warp_v1` (`PointerWarpManager` with `last_enter()` serial & bounds validation), and `wp_content_type_v1` (`ContentTypeState` driving `VrrMode::OnDemand` and best-effort DRM connector `"content type"` hints).
  - **Capture efficiency & toplevel cursors (`handlers/image_capture.rs`)**: Persistent per-session `OutputDamageTracker` separating scene damage from target buffer render age (skipping static 4K re-renders on reused buffers) plus toplevel-local cursor compositing (`Options::PaintCursors`).
  - **DRM overlay plane scanout, `ContextLost` recovery & scoped OR damage (`backend/udev/surface.rs`, `backend/udev/drm/mod.rs`)**: Opt-in `output-port` / `output-device` `allow-overlay-scanout #true` (`FrameFlags::ALLOW_OVERLAY_PLANE_SCANOUT`, `LEAF_NO_OVERLAY_SCANOUT` kill-switch) guarded by `OverlayScanoutPolicy` with automatic GL compositing fallback; bounded `GpuResetRecoveryPolicy` + `DrmManager::recover_from_context_lost()` tearing down and rebuilding `GpuManager`, EGL displays (re-binding `wl_display`), cursor/dmabuf/capture state, and per-CRTC `LeafDrmCompositor` surfaces in-place (preserving `MonitorId`, `wl_output`, `role`, `snapshot`, `drm_mode`, and `dpms_on`) on unrecoverable `SwapBuffersError::ContextLost` from either `render_frame()` or `queue_frame()`; and output-scoped damage (`request_redraw_for_rect`) for X11 override-redirect windows and untracked surface commits.

### D-Bus Desktop Integration (`crates/leaf/src/dbus/`)
- **Feature-gated & pure-crate isolated**: Enabled by default (`default = ["dbus"]` in `crates/leaf/Cargo.toml`, opt-out via `--no-default-features` with a zero-overhead stub). `leaf-core`, `leaf-ipc`, `leaf-config`, and `leafctl` remain 100% D-Bus-free.
- **Shared `async-io` worker (`dbus/mod.rs`)**: A single dedicated background thread (`leaf-dbus`, `zbus` on `async-io` with no `tokio`) owns one shared session-bus connection and one shared system-bus connection, bridged to the compositor's `calloop` loop via a bounded `DbusCommand` channel (compositor → worker) and `calloop::channel::Sender<DbusEvent>` (worker → compositor). Dropping `DbusBridge` cancels in-flight D-Bus work immediately and joins the thread cleanly.
- **Session gating & graceful degradation**: `LeafState.dbus` defaults to `None` and is only started in `backend::start_session_services()` when `manages_user_session` is `true` (bare-metal `udev` only), keeping nested `winit` and `HeadlessCompositor` completely isolated from host D-Bus. If either bus or any D-Bus service is unreachable, the worker logs once and degrades silently to a no-op.
- **Active integrations (zero new config surface)**:
  - **`org.freedesktop.systemd1` (`dbus/systemd.rs`)**: Fire-and-forget `StartTransientUnit` on the session bus moves spawned application PIDs into `app-leaf-<sanitized>-<pid>.scope` under `app.slice` (`CollectMode = "inactive-or-failed"`) for `systemd-oomd` isolation.
  - **`org.freedesktop.locale1` (`dbus/locale.rs`)**: One-shot startup read of `X11Layout`/`X11Model`/`X11Variant`/`X11Options` on the system bus supplies fallback XKB defaults for unset `input.keyboard` KDL fields (explicit KDL always wins, with paired layout/variant preservation across `leafctl reload`).
  - **`org.freedesktop.ScreenSaver` (`dbus/screensaver.rs`)**: Exported on the session bus at both `/org/freedesktop/ScreenSaver` and `/ScreenSaver` with per-sender cookie tracking, `org.freedesktop.DBus.NameOwnerChanged` disconnect cleanup, and session-lock suppression folded into `update_idle_inhibit_state()`.
  - **`org.freedesktop.login1` (`dbus/login1.rs`)**: Subscribes to `PrepareForSleep(bool)` and queries `LidClosed` on startup and post-resume (`PrepareForSleep(false)`) on the system bus, reconciling against `LeafState.last_known_lid_closed` and live `libinput` `Switch::Lid` events to dispatch `switches.lid_close` / `switches.lid_open` without duplicate dispatches or spurious desktop `lid_open` triggers.

---

## 6. XWayland Integration

XWayland is integrated as a clean surface adapter alongside native `xdg-shell` using Smithay's `XWayland`, `XWaylandShellState` (`xwayland_shell_v1`), and `X11Wm`:
- `leaf-core` identifies every managed window by an opaque `WindowId` and stores normalized `WindowMeta`:
  - `app_id: Option<String>` (Wayland `app_id` or X11 `WM_CLASS` class)
  - `class: Option<String>` (X11 `WM_CLASS` class)
  - `instance: Option<String>` (X11 `WM_CLASS` instance)
  - `title: Option<String>`
  - `role: Option<String>` (X11 `WM_WINDOW_ROLE`)
  - `tag: Option<String>` (Wayland `xdg_toplevel_tag_v1` tag; empty strings normalized to `None`)
  - `window_type: WindowType` (`Normal`, `Dialog`, `Utility`, `Popup`, `Splash`, `Toolbar`) — for native Wayland, the shell synthesizes `WindowType::Dialog` when `xdg_toplevel.parent().is_some()` or when `min_size == max_size` (and non-zero); for X11, mapped directly from `_NET_WM_WINDOW_TYPE`.
  - `transient_for: Option<WindowId>`
  - `is_xwayland: bool`
- **Crisp HiDPI XWayland scaling**: Configured via `xwayland { scale "auto" | "integer" | "none" | <factor> }` (default `"auto"` = max active output scale, clamped to `>= 1.0`; `"none"` = `1.0`). Applies `CompositorClientState::set_client_scale(scale)` to the XWayland client, pushes `Xft/DPI`, `Gdk/WindowScalingFactor`, and `Gdk/UnscaledDPI` via `X11Wm::set_xsettings`, updates the X11 root window `RESOURCE_MANAGER` property (`Xft.dpi`) on a dedicated background worker thread (never blocking `calloop`), and keeps `X11Wm::set_randr_primary_output` synchronized while `leaf-core` remains 100% in logical coordinates.
- **Override-redirect tracking**: Override-redirect X11 windows (menus, tooltips, dropdowns) bypass `leaf-core` tiling, are tracked separately in `LeafState`, and are rendered monitor-culled above managed windows.
- **Selection & DnD sync**: Clipboard, primary selection, and drag-and-drop synchronize bidirectionally between Wayland and X11 via `XwmHandler` and `PointerFocusTarget` (`DndFocus`), gated on `!is_session_locked()`.
- **Crash-respawn policy**: `XWaylandStatus` (`Stopped | Starting | Running | RespawnScheduled`) manages clean teardown of orphaned X11 windows on unexpected `Xwayland` exit and schedules delayed respawn with a bounded consecutive-crash cap (`MAX_XWAYLAND_RESPAWN_ATTEMPTS`).
- Managed X11 windows emit the exact same lifecycle events (`on_window_pending`, `WindowActivated`, `WindowClosed`, interactive move/resize) into `leaf-core`.

---

## 7. Smithay Pinning Policy

- Pin Smithay in workspace `Cargo.toml` to a specific git `rev` (e.g., `git = "https://github.com/Smithay/smithay", rev = "..."`).
- Schedule periodic, isolated dependency bumps (dedicated commits that only update the Smithay rev and adapt to API changes) so upstream DRM/NVIDIA/protocol fixes are absorbed continuously rather than all at once.
