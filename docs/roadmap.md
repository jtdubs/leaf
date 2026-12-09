# `leaf` Phased Roadmap

The roadmap is structured to prove out the pure canonical alternating N-ary tiling/workspace core first, then get a working nested Wayland compositor quickly, close the gap to replacing `sway` as a personal daily driver on desktop (NVIDIA RTX 4070 Ti) and laptop (`eDP-1` HiDPI), and finally harden `leaf` for a public GitHub release and broad community use.

---

## Phase 0: Workspace Scaffold & Pure `leaf-core` — **Complete**
**Goal:** Build and thoroughly test the entire window-management brain, config parser, and IPC types before writing a single line of Smithay code.

- [x] Initialize Cargo workspace (`leaf-core`, `leaf-ipc`, `leaf-config`, `leafctl`, `leaf`), `Justfile`, `.rustfmt.toml`, and `clippy.toml`.
- [x] Implement `leaf-core`:
  - Global workspace pool + monitor viewports (bijection invariant, swap-on-conflict, hotplug detach/reattach with `last_workspace_by_output`, 0-monitor fallback).
  - Canonical alternating N-ary tiling tree: splits, leaves, receptacles, contiguous `TiledSlice` selections, persistent `Mark`, workspace-scoped preselection (supporting leaves, internal `Split` nodes, and slices), longest-side & spiral auto-insertion, collapse/unmap repair, swap (with ancestor/descendant cycle guard), move, rotate, flip, edge-based pixel resize, balance/equalize.
  - Monocle layout mode, floating layer (workspace-local coords), fullscreen layer (with `transient_for` sublayer & auto-exit policy), and workspace `focus_history` MRU.
  - Layout rect solver (gaps, `smart_gaps`/`smart_borders` on leaf count == 1, `>= 1x1` configure clamping, exclusive workarea).
  - Static + one-shot window rule matcher.
- [x] Add comprehensive unit tests + `proptest` invariant suite for `leaf-core`.
- [x] Implement `leaf-ipc` (NDJSON protocol + `ShellAction` wrapping `CoreAction`), `leaf-config` (KDL parser + validator), and `leafctl` (`leafctl validate` + IPC CLI).

**Exit criteria:** `just presubmit` passes full unit + property tests; `leafctl validate` parses and validates a real KDL config mirroring the current `sway` setup without linking any GPU/Wayland libraries.

---

## Phase 1: Nested Wayland Compositor (`winit` Backend) — **Complete**
**Goal:** Run `leaf` in a window inside `sway` and actually tile real Wayland apps (`alacritty`, `foot`, `google-chrome-stable`) with live `leafctl` control.

- [x] Pin Smithay git commit in `Cargo.toml`.
- [x] Build `winit` backend + `GlesRenderer` + `calloop` event loop, with `--config <path>` (or nested modifier override) so host `sway` doesn't intercept `Mod4`.
- [x] Implement core Wayland protocols: `wl_compositor`, `wl_shm`, `wl_seat`, `wl_output`, `xdg-shell` (two-stage initial-configure/initial-map toplevels + monitor-constrained popups), `xdg-decoration` (SSD/borderless), `wl_data_device`, **`zwp_linux_dmabuf_v1`** (required by `alacritty`/`google-chrome-stable`), **`wp_fractional_scale_v1` + `wp_viewporter`** (edge-based physical rounding), and **`wp_cursor_shape_manager_v1`**.
- [x] Wire `leaf-core` ↔ Smithay async `configure`/`commit` loop (CSD `window_geometry` offset, all four `Tiled*` states + `set_bounds`, `min_size` clipping, interactive resize configure-coalescing).
- [x] Render solid background, basic window borders (snapped to integer physical px), preselection preview overlay, and internal-`Split` / `TiledSlice` / `Mark` / resize-edge highlights.
- [x] Wire up keyboard/pointer input, KDL keybindings (including quasi-mode, latched modes, and one-shot support), `Mod4` floating & tiled split move/resize, and direct split-divider dragging.
- [x] Wire up Unix socket IPC server (non-blocking bounded subscriber queues, `0o600` + `SO_PEERCRED`) + `leafctl` subcommands + `leafctl subscribe` + atomic `reload`.
- [x] Add headless integration tests with `wayland-client` simulating **2+ outputs and output hotplug** + synthetic input, verifying initial-configure → tile → preselect → split → swap/reposition → IPC query end-to-end, plus **offscreen pixel-assertion render tests** (verifying zero fractional-scaling seams at `1.5x`, uniform borders, CSD alignment, and preselect overlays).

**Exit criteria:** Comfortable interactive tiling session inside a `winit` window with GPU-accelerated apps, crisp fractional scaling, preselection, receptacles, monocle, floating, workspaces, and `leafctl` working cleanly.

---

## Phase 2: Native TTY / DRM Backend & Hardware Support — **Complete**
**Goal:** Boot `leaf` directly on bare metal (desktop NVIDIA RTX 4070 Ti + laptop `eDP-1`).

- [x] Implement `udev` / `libseat` / `drm` / `gbm` / `libinput` backend.
- [x] Wire up **`wp_linux_drm_syncobj_manager_v1` (explicit sync)** end-to-end through `GlesRenderer` and scanout for tear/flicker-free NVIDIA rendering.
- [x] **Per-output DRM page-flip / vblank scheduling** with on-demand fallback frame-callback timers for occluded/unviewed/DPMS-off outputs.
- [x] Hardware cursor plane with software cursor fallback.
- [x] Multi-monitor layout positioning and live hotplug handling (`scale 1.5` on `eDP-1`, `scale 2` on 4K `DP-1`/`DP-2`).
- [x] `libinput` configuration (XKB `caps:escape`, numlock, touchpad `tap`/`dwt`) and lid switch events (`lid:on`/`lid:off`).
- [x] VT switching (`Ctrl+Alt+F1..F12`), clean session pause/resume, and **structured panic-hook logging (`$XDG_RUNTIME_DIR/leaf.log`) + TTY teardown safety**.

**Exit criteria:** `leaf` boots cleanly from a TTY on both desktop (NVIDIA) and laptop, handles multi-monitor + fractional scaling + lid switch reliably (verified at Tier 3 Hardware Gate).

---

## Phase 3: Daily-Driver Ecosystem Parity (Replacing `sway`) — **Complete**
**Goal:** Support all companion tools used in the current daily-driver setup.

- [x] **`zwlr_layer_shell_v1`** + shell-level focus arbiter: `waybar` (exclusive zone reservation), `mako`, `wob`, `tofi-drun`/`tofi-run` (`Exclusive` keyboard interactivity), `swaybg`.
- [x] **`waybar` integration**: Native **`ext_workspace_manager_v1`** support for zero-script workspace bars, plus `leafctl subscribe` for custom mode/layout indicators.
- [x] **`ext_session_lock_manager_v1`**: `swaylock` support with top-level `SessionLockState` (crash-safe opaque lock, suppressed desktop render/screencopy/mutating IPC, `allow-when-locked=true` bindings).
- [x] **`zxdg_output_manager_v1`**, **`zwlr_output_manager_v1`**, **`zwlr_output_power_manager_v1`**, and **`zwlr_screencopy_manager_v1`**: `grim`, `slurp`, `farge`, `kanshi`/`wlr-randr`, DPMS power toggles, and screen sharing via **`xdg-desktop-portal-wlr`**.
- [x] **`zwlr_data_control_manager_v1`** (`wl-copy`/`wl-paste` clipboard persistence), **`zwp_primary_selection_v1`**, **`xdg_activation_v1`**, **`zwp_idle_inhibit_manager_v1`**, **`ext_idle_notifier_v1`**, **`zwp_pointer_constraints_v1`**, and **`zwp_relative_pointer_manager_v1`**.
- [x] Startup D-Bus/systemd environment export (`WAYLAND_DISPLAY`, `XDG_CURRENT_DESKTOP=leaf`, `DISPLAY`, `XCURSOR_THEME`, `XCURSOR_SIZE`) for `hyprpolkitagent` and portals.
- [x] Finalize ergonomic interaction model: `Mod4` quasi-mode + latched Layout/Visual/Resize modes, persistent `Mark`, receptacles, and unified mouse vocabulary (see [docs/interaction-model.md](interaction-model.md)).

**Exit criteria:** Daily-driving `leaf` full-time in place of `sway` for native Wayland workflows.

---

## Phase 4: XWayland & Polish — **Complete**
**Goal:** Seamless legacy X11 app support and quality-of-life improvements.

- [x] Integrate Smithay's XWayland manager (`xwayland_shell_v1` + `X11Wm` window adapter emitting normalized `WindowMeta` into `leaf-core`, logical scale 1.0, override-redirect popups, bidirectional clipboard/primary selection sync, and crash-respawn policy).
- [x] Verify X11 window rules (`instance`, `class`, `role`, `window_type`, `is-xwayland` for `feh`, dialogs, etc.).
- [x] Multi-monitor polish, damage tracking optimizations, layout save/restore (`leafctl layout save/restore`), and post-roadmap audit hardening.

---

## Phase 5: Public Release Readiness (Public Beta Gate) — **Complete**
**Goal:** Close the day-1 usability, protocol, packaging, and CI gaps needed to publish `leaf` publicly on GitHub so outside users can install and try it safely.

### First-Run UX, Config & Session Plumbing
- [x] **Safe built-in fallback config:** Ship sane default keybindings (open terminal, close window, focus/navigate, reload, exit) when `~/.config/leaf/config.kdl` is absent so new users launching from GDM/SDDM are never trapped on a blank screen.
- [x] **Config `include` directives:** Allow splitting outputs, themes, rules, and keybinds across multiple KDL files (validated atomically on reload).
- [x] **Session integration & install layout:** Add `leaf-portals.conf` (`xdg-desktop-portal` routing), optional `systemd --user` `leaf-session.target`, install targets (`leaf`, `leafctl`, `contrib/leaf.desktop`, default config), and `clap_complete` shell completions for `leafctl`.

### Day-1 Input & Wayland Protocols
- [x] **Richer per-device `libinput` configuration:**
  - Mouse/pointer/trackpoint settings: `accel_profile` (`flat` / `adaptive`), `accel_speed`, `natural_scroll`, `left_handed`, `scroll_method`, `scroll_button`, `scroll_factor`.
  - Expanded touchpad settings: `click_method` (`"button-areas"` / `"clickfinger"`), `tap_button_map` (`lrm` / `lmr`), `drag`, `drag_lock`, `disable_while_trackpointing`.
  - Per-device / per-type matching rules and multi-layout XKB switching (including IPC layout toggle).
- [x] **`zwp_keyboard_shortcuts_inhibit_v1`:** Allow VMs (`virt-manager`/QEMU), remote desktop clients (Moonlight, Parsec, VNC), and nested compositors to inhibit compositor keybinds while focused.
- [x] **`zwlr_gamma_control_manager_v1`:** DRM CRTC gamma LUT control for night-light tools (`gammastep`, `wlsunset`).
- [x] **`zwlr_foreign_toplevel_management_v1` & `ext_foreign_toplevel_list_v1`:** Expose window lists and actions for taskbars (`waybar`'s `wlr/taskbar`), window switchers (`rofi`/`wofi`), and per-window portal pickers.
- [x] **Drag-and-drop (DnD) polish:** Render client drag-icon surfaces in `WaylandDndGrabHandler` and bridge Wayland ↔ XWayland DnD.

### Packaging, CI, Releases & Public Docs
- [x] **GitHub Actions CI:** Automated `just presubmit`, headless `wayland-client` integration tests, and offscreen `llvmpipe` pixel-assertion render tests on every push/PR.
- [x] **Debian/Ubuntu `.deb` packaging:** Configure `cargo-deb` (bundling `leaf`, `leafctl`, `leaf.desktop`, `leaf-portals.conf`, default config, and shell completions with declared runtime shared-library dependencies) built automatically in CI.
- [x] **Versioning & release process:** Define SemVer versioning, changelog/release-notes workflow, and tag-triggered GitHub Releases publishing `.deb` packages and release artifacts (with optional static APT repo on GitHub Pages).
- [x] **Public documentation & repo hygiene:** Add a transparent "Current Status / Supported vs. Missing" matrix to `README.md`, quick-start & troubleshooting guides (NVIDIA, portals, polkit), `CONTRIBUTING.md`, and issue templates.

**Exit criteria:** A new user can install `leaf` via a GitHub Release `.deb` (or `just install` from source), boot from a display manager without pre-writing a config, configure mouse/touchpad/night-light/VMs cleanly, and report issues against a CI-verified public repo with a repeatable tag-driven release pipeline.

---

## Phase 6: Broader Ecosystem, Input & Desktop Parity — **Complete**
**Goal:** Close the remaining day-to-day feature gaps with mature `wlroots + sway` setups for international users, laptop workflows, Flatpak apps, and WM power users.

### Internationalization & Rich Input
- [x] **Input Methods / IME (`zwp_text_input_v3` + `zwp_input_method_v2`):** Full `fcitx5` / `ibus` support for CJK input, emoji pickers, and compose workflows, including IME popup placement and keyboard-grab coordination with compositor keybinds.
- [x] **Touchscreen & Touchpad Gestures (`wl_touch`, `zwp_pointer_gestures_v1`):** Wire `InputEvent::Touch*` to `wl_touch` surfaces; forward pinch/hold/swipe gestures to clients (browser/PDF pinch-to-zoom) and support configurable compositor swipe bindings (e.g. 3-finger workspace switching).
- [x] **Graphics Tablets (`zwp_tablet_v2`):** Wire `libinput` tablet tool events (`zwp_tablet_v2` / `zwp_tablet_tool_v2`) through `TabletSeatHandler` for Wacom/stylus apps (Krita, Xournal++). *(Note: `zwp_tablet_pad_v2` express-key pads/rings/strips are deferred until upstream Smithay adds pad support beyond pinned rev `73a71f65`.)*

### Modern Wayland & Flatpak Protocols
- [x] **`xdg_foreign_v2` & `xdg_dialog_v1`:** Proper cross-process modal dialog parenting (Flatpak file pickers, portals) and modal dialog hints.
- [x] **Modern client efficiency & sandboxing:** `wp_single_pixel_buffer_v1`, `wp_alpha_modifier_v1`, `wp_security_context_v1` (Flatpak sandbox isolation), and `ext_data_control_v1` (standardized successor to `zwlr_data_control_manager_v1`).

### Window Management Quality-of-Life
- [x] **Scratchpad:** Persistent hidden drawer for toggling floating or tiled utility windows across workspaces.
- [x] **Urgency hints:** Track window urgency from `xdg_activation_v1` and X11 `WM_HINTS` and surface it on window borders and IPC/bar events.
- [x] **Output mirroring / cloning:** Mirror one output onto another for projectors and presentations.

**Exit criteria:** Comfortable daily-driver parity for international, laptop-gesture, Flatpak, and Sway/bspwm-migrating users.

---

## Phase 7: Gaming, Capture, Remote Desktop & Hardware Diversity — **Complete**
**Goal:** Harden `leaf` across diverse GPU topologies, HiDPI X11 apps, high-FPS screen capture, and gaming/remote-desktop tooling.

### Multi-GPU & Hardware Matrix
- [x] **Hybrid & Multi-GPU rendering:** Complete `MultiRenderer` cross-GPU buffer import/copy paths for hybrid laptops (Intel/AMD iGPU + NVIDIA dGPU with dGPU-wired outputs, USB-C/DisplayLink docks) and validate across `amdgpu`, `i915`/`xe`, and NVIDIA drivers.

### HiDPI XWayland Scaling
- [x] **Crisp HiDPI X11 apps:** Eliminate 1.0x upscaling blur on fractional/2x displays via `Xft.dpi` + unscaled XWayland surface scaling (`xwayland { scale ... }`, `CompositorClientState::set_client_scale`, `XSettings`, and off-thread `RESOURCE_MANAGER` sync).

### Zero-Copy Capture & Gaming Protocols
- [x] **GPU-accelerated screen capture:** Implement `wlr-export-dmabuf-v1` and `ext-image-copy-capture-v1` to avoid CPU readback overhead during 4K OBS/WebRTC screen sharing.
- [x] **Gaming & frame pacing:** Implement `wp_tearing_control_v1` (opt-in tearing for low-latency fullscreen gaming) and `wp_fifo_v1` / `wp_commit_timing_v1`. *(Note: DRM `AtomicCommitFlags::PAGE_FLIP_ASYNC` / `PageFlipFlags::ASYNC` submission awaits upstream Smithay `DrmCompositor` async-flip support beyond pinned rev `73a71f65`; protocol negotiation, config gating, fullscreen eligibility, and capability probing are complete and safely fall back to VSync/VRR scanout.)*

### Remote Desktop, Automation & Expanded Packaging
- [x] **Virtual input (`zwp_virtual_keyboard_v1`, `zwlr_virtual_pointer_v1`):** Enable `wayvnc`, `wtype`, `espanso`, and `deskflow`/`input-leap` KVM sharing.
- [x] **Expanded distro packaging & man pages:** AUR `PKGBUILD`, Nix `flake.nix`, Fedora Copr spec, and generated `leaf(1)` / `leafctl(1)` / `leaf-config(5)` man pages.

**Exit criteria:** Verified reliability across multi-GPU hardware, crisp HiDPI XWayland, low-overhead 4K capture, and remote-desktop/gaming workflows.

---

## Phase 8: Pre-Public Polish & Session Correctness — **Complete**
**Goal:** Eliminate high-friction day-1 bugs, power/lifecycle leaks, and packaging nits before opening the repository publicly.

### Session Lifecycle & Power Efficiency
- [x] **Clean signal shutdown (`SIGTERM`/`SIGINT`/`SIGHUP`):** Extend process-wide signal masking in `mask_sigchld_for_process()` (`crates/leaf/src/state/mod.rs`) before spawning worker threads so `calloop::signals::Signals` catches termination signals reliably (`reset_child_signals()` already clears the mask before `exec`). Ensure `config_reload::stop_session_target()` runs on both `Ok` and `Err` exits from `run_winit`/`run_udev`, alongside IPC socket cleanup and DRM teardown.
- [x] **`xdg_toplevel::State::Suspended`:** Add a compositor-side visibility reconciliation pass with cached last-sent `suspended: bool` state (`crates/leaf/src/state/effects.rs`) so occluded (monocle/fullscreen), unviewed-workspace, scratchpad, and DPMS-off windows receive `State::Suspended` (xdg-shell v6) without spamming redundant configures. Trigger reconciliation on workspace switches, scratchpad moves, monocle/fullscreen transitions, and DPMS power changes.
- [x] **Idle-inhibit DPMS visibility & deduplication:** Update `is_surface_visible()` (`crates/leaf/src/state/focus.rs`) to check `is_output_powered_on()` across tiled, floating, layer-shell, and override-redirect surfaces; invoke `update_idle_inhibit_state()` on `set_output_power()` (`crates/leaf/src/state/outputs.rs`); and deduplicate `idle_inhibiting_surfaces` (`crates/leaf/src/handlers/desktop_protocols.rs`) so duplicate inhibitors on one surface cannot leak inhibition on uninhibit.

### Output & Startup Notification Interop
- [x] **EDID `make`/`model`/`serial_number` parsing:** Parse DRM connector EDID blobs into `PhysicalProperties` (`crates/leaf/src/backend/udev/drm/connector.rs`) instead of hardcoding `"Unknown"` so `kanshi` laptop profiles can match displays across dock/connector renumbering. Preserve EDID `model` in `disambiguate_connectors()` instead of overwriting it on multi-GPU connector-name collisions (`handlers/output_management/heads.rs` already builds descriptions from non-`"Unknown"` fields).
- [x] **`zwlr_output_manager_v1` `adaptive_sync` (VRR):** Add `adaptive_sync`/`vrr` state to `OutputHeadState`, `RequestedHeadConfig`, and `RuntimeOutputOverride`; expose current VRR state and track diffs in `send_head_diff()` (not only when `just_enabled`); gate `Enabled` requests on DRM `vrr_capable`; and define a clean mapping between `leaf`'s 3-state `VrrMode` (`Off`/`On`/`OnDemand`) and the protocol's binary `Enabled`/`Disabled`.
- [x] **`xdg_activation_v1` startup notification:** Mint and export `XDG_ACTIVATION_TOKEN` (bound to the originating `WorkspaceId`) in `spawn_command_in_dir()` (`crates/leaf/src/input/mod.rs`), and queue `request_activation` calls arriving before a surface's Stage-1 empty commit (`crates/leaf/src/handlers/desktop_protocols.rs`) so fast-activating apps and slow-launching apps reliably land on their originating workspace.

### First-Run & Release Hygiene
- [x] **Starter config terminal fallback:** Update `contrib/config.kdl` (shipped to `/etc/leaf/config.kdl`) so `Mod4+Return` probes `$TERMINAL` and common terminals (`alacritty`, `foot`, `kitty`, `wezterm`, `ghostty`, `gnome-terminal`, `xterm`) matching `Config::fallback_default()` (`crates/leaf-config/src/schema.rs`).
- [x] **Packaging & reference docs:** Populate `packaging/aur/PKGBUILD` `sha256sums` in `.github/workflows/release.yml` (replacing `'SKIP'`), align `aarch64` release build/packaging declarations across `release.yml`/`PKGBUILD`/`leaf.spec`/`flake.nix`, and document `wp_presentation` plus exact Wayland global interface names (`*_manager_v1`) in `book/src/reference/protocols.md`.

**Exit criteria:** Clean shutdown under display managers/systemd, zero background CPU/battery burn from suspended Wayland apps, working `kanshi` EDID + VRR profiles on docked laptops, reliable startup-notification workspace placement, and out-of-the-box terminal launch without `alacritty`.

---

## Phase 9: Daily-Driver Ergonomics (WM, Config, Input & `leafctl`) — **Complete**
**Goal:** Close high-value everyday window-management, cursor, declarative-config, keybinding, and `leafctl` gaps while preserving `leaf-core`'s invariants and simple noun/verb vocabulary.

### Window Management & Floating Constraints (`leaf-core` + Shell)
- [x] **Urgency & multi-monitor workspace actions:** Add `focus-urgent` (jump to latest/next urgent window, completing the urgency workflow alongside `Window.urgent` and `theme.urgent_border`) and `move-workspace-to-output` (push the active workspace to a target output).
- [x] **Floating min/max size constraints:** Enforce XWayland `WM_NORMAL_HINTS` in `send_window_configure` (`crates/leaf/src/state/effects.rs`) and interactive pointer resize (`crates/leaf/src/input/pointer/grab.rs`), and clamp keyboard floating resize (`CoreAction::Resize`) to client `min_size`/`max_size` bounds while keeping tiled slots strictly governed by the exact-partition invariant.
- [x] **Expanded `window-rule` actions:** Expose existing `floating-rect` in KDL (`crates/leaf-config/src/parser/blocks.rs`) and add `border` (style/width override) and `inhibit-idle` rule directives (`crates/leaf-core/src/rules.rs`).

### Cursor & Focus Ergonomics
- [x] **Cursor auto-hide:** Add `cursor { hide-when-typing; hide-after-inactive-ms }` (`CursorConfig` in `crates/leaf-config/src/schema.rs`) driving `CursorImageStatus::Hidden` (`crates/leaf/src/render/cursor.rs`) on typing and pointer inactivity, unhiding cleanly on pointer motion/button input.
- [x] **Pointer & focus polish:** Fix `general.focus-follows-mouse` (`crates/leaf/src/input/pointer/mod.rs`) so moving the pointer onto an empty monitor focuses that monitor, and add optional pointer warping to the newly focused window/monitor on keyboard focus switches.

### Declarative KDL Config, Keybindings & `leafctl`
- [x] **Session environment & reload hooks (`leaf-config` + Shell):** Add an `environment { ... }` block exported alongside standard Wayland/XDG vars in `export_session_environment()` (`crates/leaf/src/config_reload.rs`) and spawned processes (e.g. `QT_QPA_PLATFORM`, `MOZ_ENABLE_WAYLAND`, `NVD_BACKEND`), add `spawn-on-reload` (`exec_always`) for companion reload hooks, and add `xwayland { enabled false }` to allow pure-Wayland sessions without launching `Xwayland`.
- [x] **Keybinding repeat & inhibit bypass:** Add `repeat=#true` (hold-to-repeat for volume/brightness/resize binds) and per-bind `allow-when-inhibited=#true` (bypass `zwp_keyboard_shortcuts_inhibit_v1` for media/lock keys while inside VMs or remote-desktop clients) while preserving the single-trigger, single-verb binding model.
- [x] **`leafctl` scripting polish:** Expose existing `ShellAction::Spawn` as `leafctl spawn` (`crates/leafctl/src/cli.rs`) and include `changed: bool` in `Request::Action` JSON responses (keeping `ok: true` for non-fatal boundary no-ops).

**Exit criteria:** `leaf-core` property tests remain green; everyday urgency jump, floating size constraints, cursor auto-hide, custom session env vars, `--repeat`/`--inhibited` keybinds, and `leafctl spawn` work seamlessly.

---

## Phase 10: Wayland Ecosystem, Capture & Backend Hardening — **Complete**
**Goal:** Close remaining client-visible protocol, capture-efficiency, XWayland EWMH, input-device, and DRM/GPU resilience gaps using capabilities already available in pinned Smithay (`73a71f65`) or self-contained dispatch in `leaf` (no Smithay fork changes required).

### Modern Wayland Protocols
- [x] **Tab tear-off (`xdg_toplevel_drag_v1`):** Implement `xdg_toplevel_drag_v1` via self-contained Wayland dispatch in `leaf` (protocol present in `wayland-protocols 0.32`) to enable browser/IDE tab tear-off into new windows (Chrome, Firefox, VS Code).
- [x] **Pinned-Smithay client protocols:** Wire `wp_pointer_warp_v1` (`PointerWarpManager`, for games/Blender/CAD) and `wp_content_type_v1` (`ContentTypeState`, game/video/photo surface hints for displays and VRR `on-demand` heuristics), both already available in pinned Smithay `73a71f65`.

### Capture, XWayland EWMH & Input Hardware Polish
- [x] **`ext_image_copy_capture_manager_v1` efficiency & cursor:** Replace `full_damage` (`crates/leaf/src/handlers/image_capture.rs`) with cross-frame damage tracking to avoid re-encoding static 4K frames, and support `draw_cursor` for `Toplevel` capture sources.
- [x] **XWayland EWMH/ICCCM parity:** Wire properties/requests already parsed by pinned Smithay `X11Surface`/`XwmHandler` in `crates/leaf/src/handlers/xwayland.rs`: `_NET_STARTUP_ID` (startup workspace binding), `_NET_WM_STATE_DEMANDS_ATTENTION` (urgency), `_NET_WM_STATE_ABOVE`, and `configure_request` stacking `_reorder`.
- [x] **Input hardware polish:** Add touchscreen `input.touch.output` / per-device `map-to-output` (`crates/leaf/src/input/touch.rs`) for multi-monitor setups and `scroll-button-lock` (`config_scroll_set_button_lock` in `crates/leaf/src/backend/udev/input.rs`).

### DRM / GPU Backend Resilience (Tier 3)
- [x] **Hardware overlay plane scanout:** Enable `FrameFlags::ALLOW_OVERLAY_PLANE_SCANOUT` in `compute_frame_flags()` (`crates/leaf/src/backend/udev/surface.rs`, guarded by config/fallback; `DrmCompositor::new(..., planes: None)` already registers all planes) for laptop windowed-video power savings.
- [x] **GPU reset recovery & damage refinement:** Add full EGL display / `GpuManager` teardown-and-rebuild recovery when `SwapBuffersError::ContextLost` permanently invalidates a context without a udev remove/add, and scope untracked/X11 override-redirect damage (`handlers/compositor.rs`, `handlers/xwayland.rs`) to affected outputs rather than redrawing all outputs.

**Exit criteria:** Browser tab tear-off, pointer warping, damage-tracked 4K capture with toplevel cursors, XWayland EWMH hints, and multi-monitor touch mapping work cleanly; overlay plane scanout and GPU reset recovery are validated at Tier 3.

---

## Backlog
In-scope capabilities ready to be scoped into upcoming phases as they are defined. Tagged with `[Priority · Size]`.

- [ ] **`[P1 · M]` D-Bus Desktop Integration (`zbus`):** Introduce an optional/background `zbus` D-Bus bridge into `calloop` to support `org.freedesktop.ScreenSaver` idle inhibition (Steam, SDL games, Electron media apps), `org.freedesktop.login1` `LidClosed` + `PrepareForSleep` synchronization (booting docked with lid closed and preventing lid-state drift across suspend), `org.freedesktop.locale1` system XKB fallback, and `systemd1` transient `.scope` isolation for spawned apps (`systemd-oomd` protection).
- [ ] **`[P2 · S]` Toplevel Tagging (`xdg_toplevel_tag_v1`):** Wire pinned Smithay's `XdgToplevelTagManager` into `WindowMeta.tag`, expose `tag` matching in KDL `window-rule` blocks, and surface tags in `leafctl` window queries.
- [ ] **`[P2 · M]` VR DRM Leasing (`wp_drm_lease_v1`):** Lease `non-desktop` DRM connectors to VR runtimes (SteamVR, Monado) so wired VR headsets and games work when launched from `leaf` *(available in pinned Smithay `DrmLeaseState`)*.
- [ ] **`[P2 · L]` Virtual Outputs & Headless Backend:** Runtime `leafctl output create/destroy` virtual displays (`VIRTUAL-*` / custom-named, configured via `output-virtual`) + standalone `--backend headless` with GPU render-node EGL/GBM (and `llvmpipe` fallback) for `wayvnc` / Sunshine / Moonlight streaming.

---

## Icebox (Deferred)
In-scope for `leaf`, but explicitly deferred and not ready for execution until upstream dependencies or surrounding ecosystems mature.

- [ ] **HDR & Color Management:** `wp_color_management_v1`, `wp_color_representation_v1`, 10-bit/16-bit scanout pipelines, and ICC profile support. *Intentionally deferred until the surrounding ecosystem matures: (1) upstream Smithay gains first-class color-managed/FP16 renderer primitives (avoiding a bespoke custom-shader pipeline on top of `GlesRenderer`), (2) the Linux DRM Color Pipeline API stabilizes across `amdgpu`/`i915`/`xe`/NVIDIA so color-managed compositing does not forfeit direct scanout and hardware overlay planes, and (3) client/driver HDR + VRR + multi-monitor support settles. Opt-in 10-bit SDR scanout (`Xrgb2101010`) is decoupled and can be pulled forward independently if needed.*
- [ ] **Accessibility:** AT-SPI / `accesskit` integration and Wayland-native assistive technology support. *Intentionally deferred until the Wayland accessibility ecosystem matures: (1) upstream Wayland-native accessibility protocols (e.g., Newton) are not yet finalized in `wayland-protocols` or supported in Smithay, and (2) screen-reader integration (Orca) currently relies on compositor-specific D-Bus keyboard-monitor interfaces and AT-SPI bridges that are still evolving alongside sandboxed Flatpak workflows. Standalone compositor features (such as XKB sticky/slow/bounce keys, screen magnification, or an Orca `org.freedesktop.a11y.KeyboardMonitor` D-Bus bridge) are decoupled and can be pulled forward independently if needed.*
- [ ] **Upstream-Smithay-Blocked Capabilities:** True `PAGE_FLIP_ASYNC` tearing, `zwp_tablet_pad_v2` express keys/rings/strips, `X11Surface` `WM_WINDOW_ROLE`, and `ext_idle_notifier_v1` `new_with_filter`. *Deferred until upstream Smithay adds support beyond the pinned revision and we converge with upstream.*

---

## Explicit Non-Goals

- **Visual eye candy (backdrop blur, rounded corners, drop shadows, window animations, compositor-forced window opacity):** `leaf` intentionally prioritizes instant, minimalist, zero-distraction tiling in the spirit of `bspwm` and `sway` (clients that want transparency already use native ARGB alpha or `wp_alpha_modifier_v1`).
- **Minimized/maximized window states & sticky windows:** `leaf`'s spatial model uses canonical alternating N-ary tiling, monocle, floating, and the global Ring overlay rather than minimize/maximize or per-window sticky layers.
- **Spatial wrap-around & implicit workspace toggling (`focus-wrapping`, `workspace-auto-back-and-forth`):** Navigation and workspace selection are explicit and deterministic — pressing `2` goes to `2`, and pressing left at an edge does not teleport to the opposite edge.
- **Macro / multi-action keybinds & KDL templating (`$set` variables):** Keybindings intentionally map one trigger to one verb in `leaf`'s noun/verb vocabulary, and `config.kdl` stays strictly standard KDL (complex sequences belong in external scripts driving `leafctl`, and modularity uses `include`).
- **Runtime config mutation via `leafctl`:** `config.kdl` + atomic `leafctl reload` is the sole source of truth for configuration; `leafctl` is for queries, window/workspace actions, and subscriptions.
- **App-driven session restore (`xdg_session_management_v1`):** Compositor-persisted per-app window state conflicts with `leaf`'s explicit, deterministic tiling model and introduces hidden on-disk state competing with `window-rule`s and `XDG_ACTIVATION_TOKEN`. Users who want repeatable desktop layouts should use `leafctl layout save/restore` (which restores actual tiling tree geometry and launches apps) or `leafctl`-driven login scripts.
- **Deprecated protocols & out-of-envelope topologies:** Superseded Wayland protocols (`wl_drm`, `org_kde_kwin_idle`, `xdg_foreign_v1`, `zwp_linux_explicit_synchronization_v1`, legacy IME `v1`/`v2`, `zwlr_screencopy` v3 dmabuf), `PixmanRenderer` software-only VM fallbacks, multi-seat beyond `seat0` (including `ext_transient_seat_v1`; `wayvnc` uses `seat0` virtual input with automatic key/button release on disconnect), non-`winit` nested backends, and custom CVT/GTF modelines are out of scope unless concrete daily-driver needs arise.



