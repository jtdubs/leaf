# `leaf` Phased Roadmap

The roadmap is structured to prove out the pure canonical alternating N-ary tiling/workspace core first, then get a working nested Wayland compositor quickly, and then close the gap to replacing `sway` as a daily driver on desktop (NVIDIA RTX 4070 Ti) and laptop (`eDP-1` HiDPI).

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
- [ ] Optional future explorations (non-blocking): packaging and modal/popup backdrop blur.
