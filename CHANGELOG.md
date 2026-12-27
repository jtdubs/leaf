# Changelog

All notable changes to `leaf` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.8.0] - 2026-12-27

### Added
- **First-Class Focusable Receptacles**: Treated receptacles as first-class focus targets across keyboard, pointer, touch, and tablet input, and automatically consumed existing receptacles in tree order when new tiled windows map.
- **Runtime Output Toggle (`output-toggle` & `leafctl output`)**: Added the `output-toggle` KDL/IPC action and `leafctl output enable` / `disable` / `toggle` CLI subcommands to dynamically enable or disable connected outputs at runtime.

### Fixed
- **DRM Modeset Key-Repeat Prevention**: Suspended keyboard focus before blocking DRM modesets to prevent stuck-key repeat spam during display reconfiguration.
- **Interaction Mode Overlay Borders**: Respected non-zero `border-width` settings when rendering interaction mode overlay borders.

## [0.7.1] - 2026-12-19

### Fixed
- **XWayland CSD `_GTK_FRAME_EXTENTS` Support**: Honored X11 `_GTK_FRAME_EXTENTS` for client-side decorated XWayland windows so visible content aligns flush with layout slots (clipping transparent drop shadows) across configure, rendering, pointer hit-testing, pointer constraints, and IME popup placement.

## [0.7.0] - 2026-12-19

### Added
- **Frame Telemetry & Latency Tooling (`leafctl query perf`)**: Added zero-alloc per-output frame latency telemetry, the `leafctl query perf` IPC/CLI subcommand, a standalone `latency_probe` example, and `scripts/bench-tty.sh` for bare-metal VT latency benchmarking.
- **Per-CRTC Late-Latching Scheduler & `max-render-time` Config**: Added a fixed-refresh late-latching frame scheduler in the DRM/udev backend alongside a configurable per-output `max-render-time` KDL directive.
- **Default Multi-Monitor Keybindings**: Added default multi-monitor keybindings to the starter config and expanded multi-monitor coverage in the user tutorial and keymap reference.

### Changed
- **DRM/Render & VRR Latency Optimizations**: Flushed Wayland clients before rendering, adopted hardware VBlank timestamps, guarded VRR `RequiresModeset` transitions, coalesced cursor-only redraws under VRR while keeping client commits immediate, gated per-frame tree walks, eliminated an `O(N^2)` suspend reconciliation path, and trimmed screencopy/image-capture/render hot paths.

### Fixed
- **Per-Monitor `ext-workspace-v1` Groups**: Emitted separate `ext-workspace-v1` workspace groups per monitor with accurate per-output active state.
- **XWayland Override-Redirect Menu Focus**: Prevented X11 override-redirect menus from stealing keyboard focus and deferred X11 focus assignment until the corresponding `wl_surface` is ready.

## [0.6.0] - 2026-12-17

### Added
- **Native Waybar Integration (`leafctl waybar`)**: Added `leafctl waybar` to stream deduplicated Waybar custom-module JSON for active mode, monocle state, and workspace status (replacing the legacy shell script) and exported `LEAF_SOCKET` into the `systemd --user` / D-Bus session environment so companion services discover the IPC socket automatically.
- **NixOS Module & Flake Packaging**: Added `nixosModules.default` (`programs.leaf.enable`) in `flake.nix` to install `leaf` and `leafctl`, register `leaf.desktop` and `leaf-session.target`, configure `xdg-desktop-portal` routing (`wlr` + `gtk`), and enable XWayland, along with `libgbm` and `passthru.providedSessions` in the flake package.

### Changed
- **Dev Environment & MSRV**: Added `nix-direnv` `.envrc` support (guarded by `has nix`) and set the workspace Rust MSRV to `1.99`.

### Fixed
- **Polkit / Logind Session Export (`XDG_SESSION_ID`)**: Forwarded `XDG_SESSION_ID` (when set in the compositor environment) to `dbus-update-activation-environment --systemd` before starting `leaf-session.target` so `polkit-soteria` and similar session services start cleanly, and unset `XDG_SESSION_ID` alongside the other session variables on clean compositor exit.
- **Touchpad `dwt` Default**: Deferred touchpad disable-while-typing (`dwt`) to libinput's hardware default when unset in `config.kdl` instead of forcing it off.

## [0.5.3] - 2026-12-16

### Changed
- **Third-Party License Bundling & Enforcement**: Added `deny.toml` (`cargo-deny` permissive license allowlist enforced in CI and release workflows) and `scripts/generate-third-party-licenses.py` to generate and bundle `THIRD_PARTY_LICENSES.txt` (including full crate inventory, Apache-2.0 `NOTICE` files, and deduplicated license texts) inside GitHub Release `.tar.gz` archives and `.deb` packages (`/usr/share/doc/leaf/THIRD_PARTY_LICENSES.txt`).

### Fixed
- **Integration Test Reliability**: Hardened timing, X11 event-drain, and IPC `EPOLLHUP` race conditions in the integration test suite.

## [0.5.2] - 2026-12-15

### Fixed
- **DRM Error Recovery, S3 Resume & VT Return**: Added automatic DRM commit/page-flip error recovery, handled `systemd-logind` `PrepareForSleep(false)` S3 resume reconciliation, and disabled unmanaged/stale CRTCs when returning to the compositor VT.
- **XWayland Override-Redirect Focus, Stacking & XShape Hit-Testing**: Supported keyboard focus and restoration for focusable X11 override-redirect popups, synchronized internal X11 stacking order with `leaf`'s layer order, fixed click-through pointer hit-testing for `XShapeInput` empty-input-region override-redirect overlays, sent ICCCM `ConfigureNotify` for floating/fullscreen configure requests, and synchronized post-map `WM_HINTS` and `WM_PROTOCOLS`.
- **IME Virtual-Keyboard Grab & Session-Lock Focus**: Prevented IME virtual-keyboard events from bypassing active grabs and fixed session-lock focus fallback behavior.
- **Wayland Protocol Quirks & Client Coordinate Math**: Fixed `xdg-shell`, drag-and-drop, and `wlr-layer-shell` client quirks along with pointer/touch/tablet surface coordinate math.

## [0.5.1] - 2026-12-14

### Fixed
- **Floating Size-Hint Clamping & X11 Geometry Sync**: Clamped floating window frames to client `min_size`/`max_size` hints (preserving window center) on `WindowSizeHintsChanged`, ordered initial XWayland size-hint sync after pending map effects, and reconciled managed floating X11 sizes from `ConfigureNotify` so fixed-size dialogs and splash screens always get exact flush borders.
- **ICCCM No-Input Focus Handling**: Prevented ICCCM §4.1.7 No-Input X11 windows (`WM_HINTS.input = False` without `WM_TAKE_FOCUS`) from stealing focus on map or `_NET_ACTIVE_WINDOW` requests, while preserving focus for Globally Active (`WM_TAKE_FOCUS`) X11 apps such as Wine/Proton.
- **X11 Window Opacity & Invisible Override-Redirect Hit-Testing**: Honored `_NET_WM_WINDOW_OPACITY` when rendering X11 managed and override-redirect windows (skipping rendering and pointer hit-testing for `0`-opacity override-redirect helper containers such as `xembedsniproxy` over Waybar) and scheduled redraws on opacity property changes.
- **Initial X11 Floating Window Positioning**: Honored non-`(0, 0)` initial positions requested by floating X11 windows (such as tray context menus) clamped inside the hosting monitor's workarea, while keeping unpositioned dialogs centered and respecting explicit `floating-rect` window rules.
- **XWayland Cursor Synchronization**: Synchronized `X11Wm` root cursor, `XSETTINGS` (`Gtk/CursorThemeName`, `Gtk/CursorThemeSize`), and root-window `RESOURCE_MANAGER` (`Xcursor.theme`, `Xcursor.size`) at the effective XWayland scale on startup, output scale changes, and live cursor config reloads.

## [0.5.0] - 2026-12-12

### Added
- **Monocle Directional Cycling (`general.monocle-cycle-axis`)**: Added `general { monocle-cycle-axis "both" | "horizontal" | "vertical" | "none" }` (default `"both"`), so cardinal `focus-direction` keys cycle predictably through tiled windows in monocle mode (skipping receptacles and anchoring elevated split targets cleanly) while keeping 2D spatial navigation for floating windows.

### Fixed
- **Flicker-Free Monocle Switching**: Kept all tiled windows on a monocle workspace configured at their monocle rect (restoring tiled rects on exit to tiled mode), eliminating resize flicker when cycling between monocled windows.

## [0.4.0] - 2026-12-09

### Breaking Changes
- **Output Configuration Split**: Replaced the legacy `output` KDL block with connector-matched `output-port` and EDID-matched `output-device` (supporting friendly names resolved first by `workspace ... output=` and `mirror`).

### Added
- **Virtual Outputs & Headless Backend**: Added declarative `output-virtual` configuration, runtime `leafctl output create`/`destroy` commands, an offscreen virtual output engine for DRM and `winit`, and a standalone `--backend headless` compositor backend for remote streaming and CI/testing.
- **VR DRM Leasing (`wp_drm_lease_v1`)**: Added non-desktop connector detection, leased CRTC reservation, and full `wp_drm_lease_v1` lifecycle support for VR headsets.
- **D-Bus Desktop Integration (`zbus`)**: Added a feature-gated D-Bus worker bridge with `systemd1` transient scope isolation for spawned apps, `locale1` XKB layout fallback, `org.freedesktop.ScreenSaver` idle inhibition, and `login1` lid/suspend reconciliation.
- **Toplevel Tagging (`xdg_toplevel_tag_v1`)**: Added `xdg_toplevel_tag_v1` window tag tracking, declarative window-rule matching, and `leafctl` query support.
- **KDE Server Decorations**: Added `org_kde_kwin_server_decoration_manager` protocol support alongside client compatibility fixes for cross-toolkit Wayland apps.
- **Input & Wayland Polish**: Added keyboard LED synchronization, non-Latin keybind fallback, high-resolution scroll detents, output/input transforms, process resource limits, and refinements across session unlock, DnD drop, `OnDemand` layer focus, floating offsets, gestures, and `libinput` modes.

### Fixed
- **DRM, Multi-GPU & NVIDIA Hardening**: Hardened DRM/GPU teardown, EGL context priority, CCS modifier filtering, cross-GPU scanout, HDR/gamma reset, VBlank throttling, session hygiene, and added an NVIDIA application profile (`50-limit-free-buffer-pool-in-leaf.json`) to limit VRAM buffer-pool bloat.

## [0.3.0] - 2026-12-09

### Breaking Changes
- **Ring Replaces Scratchpad**: Replaced the legacy scratchpad drawer with the global **Ring** overlay across `leaf-core`, `leaf-config`, `leaf-ipc`, and `leafctl` (`ring-*` actions, config rules/theme borders, and CLI subcommands replace `scratchpad-*`).
- **Preselection Removed**: Removed preselection (`preselect-*` actions, config options, and CLI commands) in favor of first-class receptacles.

### Added
- **HUD Orthogonal Window Collection**: Added the HUD layer for persistent, monitor-local floating overlay windows across `leaf-core`, `leaf-ipc`, `leaf-config`, `leafctl`, and `leaf` (state machine & invariants, HUD query/rules/theme borders/default binds, `leafctl` commands, rendering, and cross-monitor dragging).
- **Global Ring Overlay**: Added the Ring global overlay for cycling and toggling quick-access windows across workspaces, with Lesson 9 documentation and interactive slideshows.
- **Input Device Inspection**: Added attached `libinput` device reporting to `leafctl query inputs`.
- **Canonical Icon**: Added the canonical `leaf` icon across the compositor binary, desktop session entry, packaging manifests, README, and documentation.

### Fixed
- **Nested Sessions**: Isolated nested `winit` sessions from the host systemd/D-Bus session environment.
- **Floating Geometry**: Synchronized floating window frame sizes with committed Wayland content geometry.
- **Ring Urgency**: Cleared window urgency when activating an already-focused Ring window.
- **Testing Docs**: Fixed the `automatic-scheme` config key and clarified `INPUT-07`/`INPUT-08` verification steps in `docs/testing/core.md`.

## [0.2.0] - 2026-12-08

### Added
- **Wayland Protocol Parity**:
  - `xdg_activation_v1` startup notification with workspace-scoped token validation, urgency/focus handoff, and pre-commit queuing.
  - `xdg_toplevel_drag_v1` window-detach dragging (e.g. Chrome/Firefox tab tearing), `wp_pointer_warp_v1`, and `wp_content_type_v1`.
  - `xdg_toplevel` `Suspended` state reporting for off-workspace/occluded windows.
  - Cross-frame damage tracking and toplevel cursor compositing for `ext_image_copy_capture_v1`.
- **DRM, Display & GPU Hardening**:
  - DRM EDID metadata parsing (`make`, `model`, `serial`) and `adaptive_sync` (VRR) control via `wlr-output-management`.
  - Opt-in per-output DRM hardware overlay plane scanout (`allow-overlay-scanout #true`) and GPU `ContextLost` recovery.
  - Scoped override-redirect damage tracking for XWayland popups and tooltips.
- **Window Management & Ergonomics**:
  - `focus-urgent` and `move-workspace-to-output` actions, floating min/max size constraints, and expanded declarative window rules.
  - Cursor auto-hide (`hide-when-typing`, `hide-after-inactive-ms`), empty-monitor focus-follows-mouse, and optional pointer warping on focus changes.
  - Touchscreen output mapping, per-device `map-to-output`, and `scroll-button-lock` input configuration.
  - XWayland EWMH parity: startup ID (`_NET_STARTUP_ID`), `_NET_WM_STATE_DEMANDS_ATTENTION`, `_NET_WM_STATE_ABOVE`, and floating window reorder.
- **Config, Session & CLI (`leaf-config`, `leaf-ipc`, `leafctl`)**:
  - Declarative `environment` block, `spawn-on-reload`, optional `xwayland { enabled #false }`, and keybind `repeat` / `inhibited` flags.
  - `leafctl spawn`, `leafctl version` (`--json`), `leafctl query keybinds` (with optional `--mode` filter), and explicit `changed` field in IPC action responses.
  - Graceful `SIGTERM`/`SIGINT` signal shutdown handling.
- **Documentation**:
  - Published mdBook user documentation site (`book/`) with interactive guides, updated `leaf-config(5)` man page, and layered hardware test plans (`docs/testing/`).

### Changed
- Bumped Minimum Supported Rust Version (MSRV) to `1.100`.
- Returned to upstream `Smithay/smithay` pin.

### Fixed
- **XWayland**: Re-asserted `NormalState` on `WM_STATE` transitions to keep X11 windows responsive after workspace/minimization transitions.
- **Session Lifecycle**: Stopped `graphical-session.target` and `leaf-session.target` before dropping the Wayland display on compositor exit.
- **Power Management**: Fixed DPMS idle-inhibit interaction so active inhibitors prevent display power-off.
- **Audit Remediation**: Resolved post-audit bugs across focus/input state, capture routing, and renderer caching/hygiene.

## [0.1.0] - 2026-12-07

### Added
- **Pure BSP Tiling Engine (`leaf-core`)**: Alternating N-ary binary space partitioning tree, global workspace pool with monitors-as-viewports, preselection, persistent receptacles, monocle mode, floating layer, persistent Mark, sticky-depth tree navigation, scratchpad drawer, window urgency propagation, and declarative window rules.
- **Declarative KDL Config (`leaf-config`)**: `config.kdl` schema with `miette` diagnostics, atomic live reload, multi-file `include` directives (with `optional=#true`, cycle detection, and bounded include depth/size), built-in safe fallback configuration, per-device `libinput` configuration (`touchpad`, `pointer`, `trackpoint`, `tablet`, `device` rules), multi-finger `gestures`, output `mirror` and `allow-tearing`, and `xwayland { scale }` configuration.
- **IPC & CLI (`leaf-ipc`, `leafctl`)**: NDJSON Unix socket IPC server, zero-Smithay `leafctl` CLI (`validate`, `query`, `subscribe`, `scratchpad`, `output mirror`, `layout save`/`restore`, `input switch-layout`, `completions <bash|zsh|fish>`, `man`).
- **Smithay Wayland Compositor (`leaf`)**:
  - Nested `winit`, headless, and bare-metal DRM/GBM/udev/libseat backends with hybrid/multi-GPU rendering (`MultiRenderer` cross-GPU dmabuf import/copy, render-less secondary DRM/USB-C docks via `GbmFramebufferExporter`, per-surface `render_node.dev_id()` dmabuf feedback tranches, and GPU hotplug primary re-election).
  - NVIDIA explicit sync (`linux-drm-syncobj-v1`), fractional scaling (`wp-fractional-scale-v1` + `wp-viewporter`), hardware cursor planes, output mirroring/cloning (`OutputSurfaceRole::Mirror` with aspect-preserving letterboxing/pillarboxing), and VT switching.
  - Core & desktop ecosystem protocols: `wlr-layer-shell-v1`, `ext-session-lock-v1`, `zwlr-screencopy-manager-v1`, `zwlr-gamma-control-manager-v1`, `zwlr-foreign-toplevel-management-v1`, `ext-foreign-toplevel-list-v1`, `ext-workspace-v1` (with `Urgent` state), `zwp-keyboard-shortcuts-inhibit-v1` (with uninhibitable `Super+Shift+Escape` escape hatch), pointer constraints & relative pointer, idle notify/inhibit, `zwlr-data-control-v1` & `ext-data-control-v1`, primary selection, Drag-and-Drop drag-icon rendering, `wp-single-pixel-buffer-v1`, `wp-alpha-modifier-v1`, `xdg-foreign-v2`, `xdg-dialog-v1`, and `wp-security-context-v1` Flatpak sandbox global isolation.
  - Zero-copy GPU screen capture (`ext-image-copy-capture-v1`, `ext-output-image-capture-source-manager-v1`, `ext-foreign-toplevel-image-capture-source-manager-v1`, `zwlr-export-dmabuf-manager-v1`), gaming & frame pacing (`wp-fifo-v1`, `wp-commit-timing-v1`, opt-in `wp-tearing-control-v1`), IME (`zwp-text-input-v3` + `zwp-input-method-v2`), touch (`wl-touch`), touchpad gestures (`zwp-pointer-gestures-v1`), graphics tablets (`zwp-tablet-v2`), and virtual input (`zwp-virtual-keyboard-v1`, `zwlr-virtual-pointer-v1`).
  - Integrated XWayland support with crisp HiDPI scaling (`xwayland { scale "auto" | "integer" | "none" | <factor> }`, `XSettings`, off-thread `RESOURCE_MANAGER` sync), override-redirect tracking, clipboard/selection sync, and bidirectional Wayland ↔ XWayland DnD.
  - Session integration assets (`contrib/leaf.desktop`, `contrib/leaf-portals.conf`, `contrib/systemd/leaf-session.target`) and man pages (`leaf(1)`, `leafctl(1)`, `leaf-config(5)`).
- **CI, Packaging & Releases**: GitHub Actions CI (`ubuntu-24.04` with headless `wayland-client` and offscreen `llvmpipe` pixel-assertion tests), `cargo-deb` `.deb`, Arch AUR `PKGBUILD`, Nix `flake.nix`, Fedora Copr `leaf.spec`, and tag-triggered GitHub Releases.

### Fixed
- **Audit Hardening**: Hardened `leaf-core` split-divider bounds checks and modal state cleanup; fixed IPC subscriber `EPOLLHUP` cleanup and atomic keysym compilation on config reload; prevented stuck modifiers/grabs across VT switch, `winit` focus loss, and virtual-pointer disconnects; suppressed unlocked client custom cursor surfaces while session-locked; and improved DRM gamma ordering, persistent mirror render caching/damage gating, and multi-GPU capture routing.
