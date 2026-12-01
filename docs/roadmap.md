# `leaf` Phased Roadmap

The roadmap is structured to prove out the pure BSP/workspace core first, then get a working nested Wayland compositor quickly, and then close the gap to replacing `sway` as a daily driver on desktop (NVIDIA RTX 4070 Ti) and laptop (`eDP-1` HiDPI).

---

## Phase 0: Workspace Scaffold & Pure `leaf-core`
**Goal:** Build and thoroughly test the entire window-management brain before writing a single line of Smithay code.

- Initialize Cargo workspace (`leaf-core`, `leaf-ipc`, `leaf-config`, `leaf`).
- Implement `leaf-core`:
  - Global workspace pool + monitor viewports (bijection invariant, swap-on-conflict, hotplug detach/reattach).
  - BSP tree: splits, leaves, receptacles, preselection, longest-side & spiral auto-insertion, swap, rotate, flip, resize, balance/equalize.
  - Monocle layout mode, floating layer, fullscreen layer, focus history.
  - Layout rect solver (gaps, `smart_gaps`, `smart_borders`, exclusive workarea).
  - Static + one-shot window rule matcher.
- Add comprehensive unit tests + `proptest` invariant suite for `leaf-core`.
- Implement `leaf-config` (KDL parser + validator + `leaf validate` subcommand) and `leaf-ipc` (NDJSON protocol types).

**Exit criteria:** `cargo test` passes full unit + property tests; `leaf validate` parses and validates a real KDL config mirroring the current `sway` setup.

---

## Phase 1: Nested Wayland Compositor (`winit` Backend)
**Goal:** Run `leaf` in a window inside `sway` and actually tile real Wayland apps (`alacritty`, `foot`, `google-chrome-stable`) with live `leaf msg` control.

- Pin Smithay git commit in `Cargo.toml`.
- Build `winit` backend + `GlesRenderer` + `calloop` event loop.
- Implement core Wayland protocols: `wl_compositor`, `wl_shm`, `wl_seat`, `xdg-shell` (toplevels + popups), `xdg-decoration` (SSD/borderless), `wl_data_device` (clipboard).
- Wire `leaf-core` ↔ Smithay async `configure`/`commit` loop.
- Render solid background, basic window borders (focused/unfocused), and preselection preview overlay.
- Wire up keyboard/pointer input, KDL keybindings (including mode/one-shot support), floating move/resize with `Mod4`.
- Wire up Unix socket IPC server + `leaf msg` subcommands + `leaf msg subscribe` + atomic `reload`.
- Add headless integration tests with `wayland-client` verifying map → tile → preselect → split → IPC query end-to-end.

**Exit criteria:** Comfortable interactive tiling session inside a `winit` window with preselection, receptacles, monocle, floating, workspaces, and `leaf msg` working cleanly.

---

## Phase 2: Native TTY / DRM Backend & Hardware Support
**Goal:** Boot `leaf` directly on bare metal (desktop NVIDIA RTX 4070 Ti + laptop `eDP-1`).

- Implement `udev` / `libseat` / `drm` / `gbm` / `libinput` backend.
- Wire up `zwp_linux_dmabuf_v1` and **`wp_linux_drm_syncobj_v1` (explicit sync)** for tear/flicker-free NVIDIA rendering.
- Hardware cursor plane with software cursor fallback.
- Multi-monitor layout positioning, hotplug handling, and `wp_fractional_scale_v1` + `wp_viewporter` (`scale 1.5` on `eDP-1`, `scale 2` on 4K `DP-1`/`DP-2`).
- `libinput` configuration (XKB `caps:escape`, numlock, touchpad `tap`/`dwt`) and lid switch events (`lid:on`/`lid:off`).
- VT switching (`Ctrl+Alt+F1..F12`) and clean session pause/resume.

**Exit criteria:** `leaf` boots cleanly from a TTY on both desktop (NVIDIA) and laptop, handles multi-monitor + fractional scaling + lid switch reliably.

---

## Phase 3: Daily-Driver Ecosystem Parity (Replacing `sway`)
**Goal:** Support all companion tools used in the current daily-driver setup.

- **`zwlr_layer_shell_v1`**: `waybar` (including exclusive zone reservation), `mako`, `wob`, `tofi-drun`/`tofi-run`, `swaybg`.
- **`waybar` integration**: Custom module or script consuming `leaf msg subscribe` for active workspace / layout / mode display.
- **`ext_session_lock_manager_v1`**: `swaylock` support + `allow-when-locked=true` keybindings (volume, brightness, screenshots).
- **`zwlr_screencopy_manager_v1`**: `grim`, `slurp`, `farge`, and screen sharing compatibility.
- **`zwp_primary_selection_v1`**, **`xdg_activation_v1`**, **`zwp_idle_inhibit_manager_v1`**, **`ext_idle_notifier_v1`**.
- Polkit agent (`hyprpolkitagent`) and `xdg-desktop-portal-gtk` verification.
- Experiment with chord vs. vim-modal vs. tmux-leader keybinding ergonomics in real daily use.

**Exit criteria:** Daily-driving `leaf` full-time in place of `sway` for native Wayland workflows.

---

## Phase 4: XWayland & Polish
**Goal:** Seamless legacy X11 app support and quality-of-life improvements.

- Integrate Smithay's XWayland manager (`Xwayland` spawn-on-demand, XWM window adapter emitting normalized `WindowMeta` into `leaf-core`, override-redirect popups, clipboard sync).
- Verify X11 window rules (`instance`, `class`, `role`, `window_type` for `feh`, dialogs, etc.).
- Multi-monitor polish, damage tracking optimizations, crash/panic diagnostics, and packaging.
- Optional future explorations (non-blocking): modal/popup backdrop blur, thin standalone `leafc` binary if ever desired.
