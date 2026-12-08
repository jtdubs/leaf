# Production Readiness & Feature Parity Audit (`leaf` vs. `wlroots + sway`)

**Date:** 2026-12-07
**Baseline Commit:** `b7f10913` (`main`)
**Pinned Smithay Rev:** `73a71f65586544c45778300bfbc902c967d154db` (`https://github.com/jtdubs/smithay.git`)
**Scope:** Honest, code-verified gap analysis of `leaf` against a mature production Wayland compositor stack (`wlroots + sway` and the 2025–2026 Wayland client ecosystem) as `leaf` enters daily-driver usage and prepares for public GitHub release.

---

## Executive Summary

`leaf` is significantly further along than most early Wayland compositors. Phases 0–7 of [docs/roadmap.md](roadmap.md) are implemented, including:

- Pure, property-tested tiling/workspace state machine (`leaf-core`), KDL config with atomic reload and `include`, and typed NDJSON IPC (`leafctl`).
- DRM/GBM/udev/libseat/libinput backend with `wp_linux_drm_syncobj_manager_v1` explicit sync, fullscreen direct scanout, per-output VRR (`off`/`on`/`on-demand`), multi-GPU `MultiRenderer`, hardware cursor planes, output mirroring, damage tracking, and VT/suspend-resume handling.
- Broad protocol surface: `zwlr_layer_shell_v1`, `ext_session_lock_manager_v1`, `ext_workspace_manager_v1`, `zwlr_output_manager_v1`, `zwlr_output_power_manager_v1`, `zwlr_gamma_control_manager_v1`, `zwlr_foreign_toplevel_manager_v1`, `ext_foreign_toplevel_list_v1`, `zwlr_screencopy_manager_v1`, `zwlr_export_dmabuf_manager_v1`, `ext_image_copy_capture_manager_v1`, `wp_presentation`, `wp_fifo_manager_v1`, `wp_commit_timing_manager_v1`, `zwp_text_input_v3` + `zwp_input_method_v2`, `zwp_tablet_v2`, `zwp_pointer_gestures_v1`, `zwp_virtual_keyboard_v1`, `zwlr_virtual_pointer_v1`, `zwp_keyboard_shortcuts_inhibit_v1`, `xdg_foreign_v2`, `xdg_dialog_v1`, and `wp_security_context_v1` filtering across 19 privileged globals.
- Rootless XWayland (`xwayland_shell_v1` + `X11Wm`) with crash respawn, HiDPI XSettings/XRDB scaling, and bidirectional clipboard/primary/DnD.
- CI (`fmt`, `clippy`, `proptest`, headless `wayland-client`, offscreen `llvmpipe` pixel assertions), `.deb`/AUR/Fedora/Nix packaging, man pages, and `mdBook` documentation.

The remaining gaps fall into five categories:
1. **High-friction pre-public / daily-driver paper cuts** (small, self-contained fixes with immediate user impact).
2. **Everyday WM, config, and IPC ergonomics** compared to `sway` / `i3` / `bspwm`.
3. **Display, GPU, and backend capabilities** compared to `wlroots`.
4. **Wayland protocol & input ecosystem gaps** (both missing protocols and partial implementations).
5. **Public-repo, packaging, and real-world maturity** (packaging nits, personal Smithay fork, and hardware/client quirk tail).

---

## 1. High-Friction Gaps & Quick Wins (Pre-Public Polish)

These are the items most likely to bite you during daily-driving or trip up first-time external users immediately after installing `leaf`.

| # | Gap | Evidence | User Impact |
| :--- | :--- | :--- | :--- |
| 1.1 | **Packaged starter config hardcodes `alacritty`** | `contrib/config.kdl:165` uses `spawn "alacritty"` (shipped to `/etc/leaf/config.kdl` by `.deb`/AUR/Fedora/Nix), whereas `Config::fallback_default()` (`crates/leaf-config/src/schema.rs:1135`) probes `$TERMINAL` and common terminals (`alacritty`, `foot`, `kitty`, `wezterm`, `ghostty`, `gnome-terminal`, `xterm`). | New users installing the package without `alacritty` get a silent failure on `Mod4+Return`. |
| 1.2 | **`xdg_toplevel::State::Suspended` never sent** | `crates/leaf/src/state/effects.rs:205-232` never sets `Suspended` (xdg-shell v6) on occluded, unviewed-workspace, scratchpad, or DPMS-off windows. | Modern browsers, Electron apps, and GTK4 apps keep ticking animations, timers, and video decoding in the background, burning CPU and laptop battery. |
| 1.3 | **No EDID `make` / `serial_number` parsing** | `crates/leaf/src/backend/udev/drm/connector.rs:160-162` hardcodes `PhysicalProperties.make` and `serial_number` to `"Unknown"`. | Breaks `kanshi` profiles that match outputs by make/model/serial (essential on laptops where `DP-*` connector indices change across docks/boots). |
| 1.4 | **`zwlr_output_manager_v1` rejects `adaptive_sync`** | `crates/leaf/src/handlers/output_management/heads.rs:350,453` hardcode `AdaptiveSyncState::Disabled`; `config.rs:175-177` rejects `set_adaptive_sync(Enabled)` even though `leaf` supports VRR in `config.kdl`. | `kanshi` and `wlr-randr` cannot query or toggle VRR. |
| 1.5 | **No `SIGTERM` / `SIGINT` / `SIGHUP` handler** | `crates/leaf/src/state/mod.rs:644` registers `SIGCHLD`, but not termination signals via `calloop::signals::Signals`. | Stopping `leaf` from a display manager or `systemd` can skip clean shutdown (`stop_session_target()`, IPC socket removal, DRM teardown). |
| 1.6 | **`xdg_activation_v1` launch & early-activation gaps** | `spawn` (`crates/leaf/src/input/mod.rs:195-249`) does not mint/export `XDG_ACTIVATION_TOKEN`; `request_activation` (`crates/leaf/src/handlers/desktop_protocols.rs:140-143`) drops requests for surfaces not yet in `surface_to_window` (before first buffer commit). | Apps launched on a workspace cannot reliably bind to that workspace via startup notification, and fast-activating clients may have their activation dropped. |
| 1.7 | **Idle-inhibit ignores DPMS power state** | `is_surface_visible()` (`crates/leaf/src/state/focus.rs:247-302`) does not check `is_output_powered_on()`, and `set_output_power()` (`crates/leaf/src/state/outputs.rs:80-101`) does not call `update_idle_inhibit_state()`. Also `idle_inhibiting_surfaces` is an undeduplicated `Vec`. | An idle-inhibiting window on a DPMS-off monitor can keep preventing idle lock/suspend. |

---

## 2. Everyday WM, Config & IPC Gaps (vs. `sway` / `i3` / `bspwm`)

### 2.1 Window Management (`leaf-core` & Shell)

- **Sticky floating windows**: `Window` (`crates/leaf-core/src/window.rs:21-42`) belongs to a single `Option<WorkspaceId>` (or `State.scratchpad`). There is no `sticky` flag to make a floating window (e.g., PiP video, floating notes/chat) follow workspace switches on its monitor.
- **Urgency jump action**: Urgency is tracked (`Window.urgent`, `theme.urgent_border`, `ext-workspace-v1` Urgent state, `leafctl query`), but there is no `CoreAction` / keybind / `leafctl` subcommand to focus the latest/next urgent window (equivalent to `[urgent=latest] focus`).
- **Workspace ergonomics**:
  - No `workspace_auto_back_and_forth` / `FocusWorkspaceBackAndForth` (`focus_workspace_by_id` in `crates/leaf-core/src/workspace.rs:160-162` is a no-op when `target_ws == cur_ws`).
  - No `rename workspace` action.
  - No `move workspace to output` action (only static `workspace "<name>" output="..."` preference hints on unviewed hotplug).
- **Compositor-side window opacity**: `wp_alpha_modifier_v1` is implemented for client-requested surface opacity (`crates/leaf/src/handlers/compositor.rs:147-170`), but there is no `opacity` action, `window-rule` directive, or inactive-window opacity setting in `ThemeConfig` (`crates/leaf-config/src/schema.rs:237-258`).
- **Floating min/max size constraints (XWayland & keyboard resize)**:
  - Wayland `xdg_toplevel` `min_size`/`max_size` hints are enforced in `send_window_configure` (`crates/leaf/src/state/effects.rs:195-203`) and interactive pointer resize (`crates/leaf/src/input/pointer/grab.rs:525-565`).
  - XWayland `WM_NORMAL_HINTS` are ignored in both places (`_ => (0, 0, 0, 0)` in `grab.rs:525-532`).
  - Keyboard floating resize (`CoreAction::Resize`) only clamps to `MIN_FLOATING_DIM`, and there are no user-configurable `min-size`/`max-size` rule overrides.
- **Limited `window-rule` actions** (`crates/leaf-core/src/rules.rs:46-57`, `crates/leaf-config/src/parser/blocks.rs:1049-1176`):
  - Currently supported: `floating`, `workspace`, `focus`, `fullscreen`, `scratchpad`, `size`, `floating_rect` (not exposed in KDL or `leafctl`), `target_receptacle` (`leafctl` only).
  - Missing vs. `sway`: `sticky`, `opacity`, `border` style/width override, `inhibit-idle`, `max-render-time`, `move-to-output`.

### 2.2 Cursor & Pointer Ergonomics

- **No `hide_cursor` on typing or inactivity timeout**: `CursorImageStatus::Hidden` (`crates/leaf/src/render/cursor.rs:724-751`, `handlers/seat.rs:459-470`) is only set when a client passes a null cursor surface. `CursorConfig` (`schema.rs:786-789`) has no `hide-when-typing` or idle timeout.
- **No mouse warping on keyboard focus/monitor switch**: Pointer warping only runs for `zwp_locked_pointer_v1::cursor_position_hint` (`handlers/pointer_constraints.rs:466-501`) and output removal/geometry clamping (`state/outputs.rs:259,376`).
- **Focus-follows-mouse on empty monitors**: `general.focus-follows-mouse` (`input/pointer/mod.rs:319-333`) focuses hovered windows, but moving the pointer onto an empty monitor does not focus that monitor.
- **No `focus_wrapping` toggle**.

### 2.3 Configuration & Keybindings (`leaf-config`)

- **No variables / `$set` substitution** in KDL (repeated values like terminal command, launcher, or palette colors must be duplicated across bindings/files).
- **No `environment { ... }` block**: `export_session_environment` (`crates/leaf/src/config_reload.rs:281-386`) exports standard Wayland/XDG/cursor vars, but users cannot declare custom session env vars (e.g., `QT_QPA_PLATFORM`, `MOZ_ENABLE_WAYLAND`, `NVD_BACKEND`) inside `config.kdl`.
- **No `spawn-on-reload` (`exec_always`)**: `spawn-at-startup` explicitly never re-runs on reload (`config_reload.rs:169`), with no reload-time hook for companion tools.
- **Keybinding limitations**:
  - Strictly one action per keybind (`parse_single_action_block` in `crates/leaf-config/src/parser/actions.rs:77-96` enforces `nodes.len() == 1`).
  - No `--release` bindings (`handle_key_event_from_source` in `input/keybinds.rs:502-513` never matches on `KeyState::Released`).
  - No `--repeat` bindings.
  - No per-bind `--inhibited` flag to bypass `zwp_keyboard_shortcuts_inhibit_v1` (only the hardcoded `Super+Shift+Escape` escape chord, `keybinds.rs:529-548`).
  - No `bindcode` (layout-independent raw keycode bindings; `schema.rs:121-123` only accepts XKB keysym identifiers).
  - No configurable mouse wheel or side-button bindings (`input/pointer/mod.rs:453-517,600-613,700-705` hardcode `Mod + Left/Right/Middle` and `Mod + vertical scroll`).
- **No config toggle to disable XWayland**: `XWaylandConfig` (`schema.rs:928-931`) only configures `scale`; `start_session_services` (`backend/mod.rs:61-64`) always starts XWayland.

### 2.4 IPC & `leafctl` (vs. `swaymsg`)

- **No criteria targeting** (`[app_id="..."]`, `[title="..."]`, `[urgent=latest]`): `NodeSelector` (`crates/leaf-core/src/action.rs:17-20`) only accepts numeric `--node <u64>` or `--window <u64>` IDs, requiring scripts to query JSON + `jq`.
- **No runtime config mutation via `leafctl`**: `leafctl` (`crates/leafctl/src/cli.rs:28-59`) can trigger `reload`, `output mirror`, `input switch-layout`, and one-shot `rule add/clear`, but cannot tweak gaps, borders, `focus-follows-mouse`, background color, DPMS power, or output mode/scale/position at runtime without editing `config.kdl` and reloading.
- **No command batching or `leafctl spawn` subcommand**: `ShellAction::Spawn` exists in `crates/leaf-ipc/src/action.rs:29`, but is not exposed as a `leafctl` CLI subcommand, and `leafctl` sends one action per invocation.
- **Semantic no-op reporting**: `Request::Action` returns `{ "ok": true }` even when a `CoreAction` was a no-op (e.g., closing an internal split or moving past a boundary).

---

## 3. Display, GPU & Backend Capabilities (vs. `wlroots`)

| Capability | Status in `leaf` | Details & Evidence |
| :--- | :--- | :--- |
| **Runtime headless / virtual outputs** (`create_output`) | **Missing** | `crates/leaf/src/backend/headless.rs` is a test-only harness with no renderer; `BackendArg` in `main.rs` only allows `Auto`, `Winit`, `Drm`. Blocks headless `wayvnc` and Sunshine/Moonlight virtual displays. |
| **Software renderer (`PixmanRenderer`) fallback** | **Missing** | Both `winit` and `drm` backends require `GlesRenderer`. Systems/VMs without 3D acceleration (`simpledrm`, `bochs`, non-virgl `virtio-gpu`) cannot run `leaf`. |
| **Hardware overlay planes** | **Missing** | `compute_frame_flags` (`backend/udev/surface.rs:348-358`) only uses primary fullscreen scanout and hardware cursor planes; `ALLOW_OVERLAY_PLANE_SCANOUT` is never enabled and `DrmCompositor::new` passes `planes: None` (`drm/mod.rs:992-1002`). Affects laptop power efficiency during windowed video playback. |
| **True tearing (`PAGE_FLIP_ASYNC`)** | **Partial (stubbed HW path)** | `wp_tearing_control_v1`, per-output `allow-tearing`, and driver capability probing are implemented (`handlers/tearing.rs`, `drm/mod.rs:210-216`), but `surface.rs:553-562` falls back to VSync/VRR because pinned Smithay `DrmCompositor`/`FrameFlags` lacks `PAGE_FLIP_ASYNC`. |
| **10-bit / HDR / Color Management / ICC** | **Missing** (Phase 8) | Scanout formats are hardcoded to 8-bit `SUPPORTED_COLOR_FORMATS` (`drm/mod.rs:70-75`), `ShmState` exposes 8-bit formats (`state/mod.rs:521-524`), and `MultiRenderer`/mirror targets hardcode `Fourcc::Abgr8888`. Only 16-bit CRTC gamma LUTs (`zwlr_gamma_control_manager_v1`) are supported. |
| **Custom modelines (CVT/GTF)** | **Missing** | `select_mode` (`output_config.rs:127-167`), `find_matching_drm_mode` (`drm/connector.rs:250-267`), and `SetCustomMode` (`output_management/config.rs:142-163`) only match kernel-advertised connector modes. |
| **GPU reset recovery** | **Partial** | `SwapBuffersError::ContextLost` resets compositor state/buffers (`surface.rs:780-808,888-917`), and `DrmEvent::Error` is logged (`drm/mod.rs:1410-1412`), but there is no full EGL display / `GpuManager` teardown-and-rebuild if a GPU hang permanently invalidates the context without a udev remove/add. |
| **Nested Wayland/X11 backend (non-`winit`)** | **Missing** | Only `winit` is available for nested runs; `winit` also only registers `zwp_linux_dmabuf_v1` v3 (`backend/winit.rs:60`), not v4 feedback. |
| **Damage tracking** | **Implemented (minor edge)** | Per-output `OutputDamageTracker`, `DrmCompositor`, `MirrorRenderCache`, and `SolidElementCache` are solid. Minor inefficiency: untracked/X11 override-redirect commits request redraw on all outputs (`handlers/compositor.rs:287-289`, `handlers/xwayland.rs:668,787,795,809,945`). |

---

## 4. Wayland Protocols, Input & XWayland Ecosystem

### 4.1 Missing Wayland Protocols

Protocols supported by `wlroots + sway` or increasingly expected by 2025–2026 Wayland clients:

- **Modern XDG Shell extensions**:
  - `xdg_toplevel_drag_v1` — browser/IDE tab tear-off dragging into new windows (Chrome, Firefox, VS Code).
  - `xdg_toplevel_icon_v1` — window icons for taskbars and window switchers.
  - `xdg_system_bell_v1` — terminal/application bell.
  - `xdg_toplevel_tag_v1` & `xdg_session_management_v1` — persistent window tagging and session restore.
  - `xdg_foreign_v1` (`zxdg_exporter_v1`/`zxdg_importer_v1`; only `v2` is implemented).
- **Input, seat & IME**:
  - `wp_pointer_warp_v1` — client-initiated cursor warping (games, Blender/CAD).
  - `zwp_tablet_pad_v2` — tablet express keys, rings, and strips (blocked on Smithay; noted in `input/tablet.rs:5-6`).
  - `ext_transient_seat_v1` — isolated seats for remote desktop (`wayvnc`, portals).
  - `zwp_text_input_v1` / `v2` & `zwp_input_method_v1` — legacy IME protocols still used by older Electron/Chromium/Qt setups (only `text_input_v3` + `input_method_v2` are implemented).
- **Display, color, VR & accessibility**:
  - `wp_content_type_v1` — game/video/photo surface hints for displays/TVs.
  - `wp_color_management_v1` & `wp_color_representation_v1` — HDR, wide color gamut, ICC profiles, YCbCr metadata (Phase 8).
  - `wp_drm_lease_v1` — direct VR HMD output leasing (Phase 8).
  - Wayland accessibility (`at-spi` / `xdg-a11y`) (Phase 8).
- **Legacy compatibility protocols**:
  - `zwp_linux_explicit_synchronization_v1` — legacy explicit sync used by some Android/Waydroid/older EGL clients (superseded by `wp_linux_drm_syncobj_v1`).
  - `wl_drm` (superseded by `zwp_linux_dmabuf_v1`) and `org_kde_kwin_idle` (superseded by `ext_idle_notifier_v1`).

### 4.2 Partial Protocol Implementations & Caveats

- **`xdg_wm_base`**: Only advertises `[WmCapabilities::Fullscreen]` (`state/mod.rs:546`); `Maximize`/`Minimize`/`WindowMenu` are omitted and `xdg_toplevel::State::Suspended` is never emitted (`state/effects.rs:205-232`).
- **`ext_workspace_manager_v1`**: Exposes a single group spanning all outputs with `WorkspaceCapabilities::Activate` only; `CreateWorkspace`, `Deactivate`, `Remove`, and `Assign` are no-ops (`handlers/ext_workspace.rs:436-439,477-479`).
- **`zwlr_foreign_toplevel_manager_v1`**: `SetMaximized`/`UnsetMaximized`/`SetMinimized`/`UnsetMinimized` are no-ops, `SetRectangle` discards coordinates, and `parent` events are never emitted (`handlers/foreign_toplevel.rs:451-462`).
- **`zwlr_screencopy_manager_v1`**: `wl_shm` only (no v3 `linux_dmabuf` buffer offers); `copy_with_damage` reports the entire captured region as damage (`handlers/screencopy.rs:667-674`).
- **`ext_image_copy_capture_manager_v1`**: Reports `full_damage` without cross-frame damage tracking (`handlers/image_capture.rs:568-569,630-631`) and ignores `draw_cursor` for `Toplevel` sources (`489-516`).
- **`wp_security_context_v1`**: Properly filters 19 privileged globals. Worth reviewing: `xwayland_shell_v1` (`state/mod.rs:620`, only needed by the XWayland process) and `ext_idle_notifier_v1` (`state/mod.rs:579`) are currently unfiltered.

### 4.3 Input Hardware & Device Configuration Gaps

- **Touchscreen output mapping**: `input.tablet.output` exists (`schema.rs:567-572`), but `input/touch.rs:19-32` has no `input.touch.output` or per-device `map_to_output` (falls back to focused/first monitor on multi-monitor setups).
- **Per-device calibration matrix**: Not exposed in `EffectiveDeviceConfig` (`schema.rs:525-541`) or `apply_device_settings` (`udev/input.rs:113-280`).
- **`scroll_button_lock`**: `scroll-button` and `scroll-method "on-button-down"` are wired (`udev/input.rs:254-279`), but `config_scroll_set_button_lock` is not.
- **Switch events**: Only `Switch::Lid` is handled; `Switch::TabletMode` is ignored (`input/mod.rs:255`).
- **Multi-seat**: Single `"seat0"` only (`state/mod.rs:526`, `udev/mod.rs:73-74,104`).

### 4.4 XWayland Limitations (`crates/leaf/src/handlers/xwayland.rs`)

- **`WM_WINDOW_ROLE` unexposed**: Hardcoded to `role: None` (`xwayland.rs:145-146`) because Smithay's `X11Surface` does not currently expose it.
- **Size hints (`WM_NORMAL_HINTS`)**: Used for `is_fixed_size` detection (`136-139`), but ignored during floating resize/configure.
- **Missing EWMH/ICCCM properties & requests**: `property_notify` (`949-983`) does not handle `_NET_STARTUP_ID`, `_MOTIF_WM_HINTS`, or `_NET_WM_STATE_DEMANDS_ATTENTION` (only `WM_HINTS.urgent`); no `_NET_WM_STATE_ABOVE`/`STICKY`/`HIDDEN` or `minimize_request`; `configure_request` (`822`) ignores `_reorder`.

---

## 5. Public-Repo, Packaging & Production Maturity

- **Pinned personal Smithay fork**: `Cargo.toml:37` pins `https://github.com/jtdubs/smithay.git` (rev `73a71f65`). External contributors and distro packagers (Debian/Fedora/Arch) will expect either upstreamed patches or a clear note documenting the delta from upstream Smithay.
- **Release & packaging gaps**:
  - `.github/workflows/release.yml` only builds `x86_64-unknown-linux-gnu` artifacts (even though `PKGBUILD`, `leaf.spec`, and `flake.nix` list `aarch64`).
  - `packaging/aur/PKGBUILD:37` has `sha256sums=('SKIP')` (must be populated for AUR submission).
  - The optional static APT repository on GitHub Pages mentioned in `docs/roadmap.md:100` is not wired in `.github/workflows/`.
  - `.github/workflows/docs.yml` uses `actions/checkout@v4` while `ci.yml`/`release.yml` use `actions/checkout@v7`.
- **Documentation drift**:
  - `wp_presentation` is implemented (`state/mod.rs:616`, `render/frame_callbacks.rs:117-226`) but omitted from `book/src/reference/protocols.md`.
- **Real-world hardware & client quirk tail**:
  - `wlroots + sway` has 6+ years of workarounds for unusual EDIDs, MST daisy-chain docks, Steam/Wine/Java/JetBrains XWayland focus & popup grabs, multi-GPU laptops/docks, touchscreens, tablets, and driver suspend/resume races. Daily-driving and early public beta reports are the primary way to close this tail.

---

## 6. Intentionally Out of Scope (By Design)

Per [docs/maintenance.md](maintenance.md) and [docs/roadmap.md](roadmap.md), the following `sway` features are deliberately omitted rather than missing:

- **Alternative container/layout engines**: No tabbed/stacked containers, scrolling strips, or dynamic master-stack layouts (`leaf` uses canonical alternating N-ary trees + monocle + floating).
- **Server-side titlebars**: Enforces borderless SSD (`Mode::ServerSide`) with uniform solid borders.
- **Visual eye candy**: No window animations, backdrop blur, rounded corners, or drop shadows.
- **Built-in status bar & image wallpaper**: Delegated to `waybar` (via `ext_workspace_manager_v1` / `leafctl subscribe`) and `swaybg` (via `zwlr_layer_shell_v1`).

---

## 7. Suggested Prioritization

1. **Before Opening the Repo Publicly (Small, High-Impact)**
   - Fix `contrib/config.kdl` terminal fallback (`$TERMINAL` + probe loop) to match `Config::fallback_default()`.
   - Wire `SIGTERM`/`SIGINT`/`SIGHUP` clean shutdown in `calloop`.
   - Implement `xdg_toplevel::State::Suspended` for occluded/unviewed/scratchpad/DPMS-off windows.
   - Parse EDID make/model/serial for `PhysicalProperties` (unblocks `kanshi` laptop profiles) and wire `adaptive_sync` in `zwlr_output_manager_v1`.
   - Fix idle-inhibit DPMS visibility check and add `wp_presentation` to `book/src/reference/protocols.md`.
2. **Early Daily-Driver Polish (As Friction Appears)**
   - `environment { ... }` block in `config.kdl`, `spawn-on-reload`, and `XDG_ACTIVATION_TOKEN` on `spawn`.
   - Sticky floating windows, jump-to-urgent, workspace back-and-forth, and `hide_cursor` on typing/idle.
   - `xdg_toplevel_drag_v1` (browser tab tear-off) and `xdg_toplevel_icon_v1`.
   - Runtime `leafctl` config/DPMS controls, `leafctl spawn`, and criteria targeting.
3. **Broader Production Maturity (Post-Beta)**
   - Runtime virtual/headless outputs (`create_output`) and `ext_transient_seat_v1` for remote desktop.
   - Software renderer (`PixmanRenderer`) fallback for non-3D VMs and hardware overlay planes for laptop video power efficiency.
   - Upstream Smithay patches (and pick up `PAGE_FLIP_ASYNC` tearing + `zwp_tablet_pad_v2` as upstream lands them).
   - Phase 8 backlog: `wp_color_management_v1` / 10-bit / HDR, `wp_drm_lease_v1`, and Wayland accessibility.
