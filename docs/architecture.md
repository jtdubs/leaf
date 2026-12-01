# `leaf` Architecture

## 1. Design Goals

- **Fast iteration & high testability**: Keep all window-management state and geometry computation pure, deterministic, and independent of Wayland/Smithay.
- **Strict crate boundaries & lightweight CLI**: Ship `leaf` (the Smithay compositor) alongside a tiny zero-Smithay `leafctl` binary (IPC + `validate`) so CLI calls and CI config validation never link EGL/DRM/libinput.
- **Daily-driver pragmatism**: Target real hardware from day one (NVIDIA RTX 4070 Ti desktop + HiDPI fractional-scale laptop), keeping visuals minimal (solid borders, gaps, preselection overlays; no rounded corners/blur in initial milestones).
- **Future-proofed for XWayland**: Abstract window identity and metadata in the core so XWayland plugs in cleanly in a later phase.

---

## 2. Cargo Workspace Layout

```text
leaf/
├── Cargo.toml                 # Workspace root + pinned Smithay git rev
├── crates/
│   ├── leaf-core/             # Pure BSP tree, workspaces, monitors, focus, rules, layout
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
leafctl        (depends on leaf-ipc, leaf-config, clap; zero Smithay)
leaf           (depends on leaf-core, leaf-ipc, leaf-config, smithay, calloop, clap)
```

Letting `leaf-ipc` and `leaf-config` depend on pure `leaf-core` avoids duplicating core domain types (`CoreAction`, `WindowRule`, `WindowMeta`, `Direction`, `LayoutMode`, `Rect`). `leaf-ipc` defines `ShellAction` wrapping `Core(CoreAction)` alongside shell-level actions (`Spawn`, `ReloadConfig`, `Exit`, `EnterMode`, `OutputEnable`, `OutputDisable`).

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
- **`min_size` / `max_size`**: BSP slot rects stay strictly independent of client min/max hints (preserving the exact partition invariant). Oversized buffers are clipped to the slot; undersized buffers are centered/anchored cleanly.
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
- **Headless**: Minimal backend for automated end-to-end integration tests with real `wayland-client` connections (including simulated 2+ multi-output and hotplug topologies, synthetic keyboard/pointer/switch input injection, and **offscreen `GlesRenderer` FBO / `llvmpipe` pixel-assertion render tests** for fractional-scaling seams, border uniformity, CSD alignment, overlays, and session-lock opacity).

### Rendering, Borders & Fractional Scaling
- Smithay `GlesRenderer` (with `zwp_linux_dmabuf_v1` enabled from Phase 1 for `alacritty`/`google-chrome-stable`).
- Minimalist visual stack:
  - Solid background color (plus `wlr-layer-shell` background layer for `swaybg`).
  - Solid-color window borders (focused / focused-inactive / unfocused), with `smart_borders` and `smart_gaps`.
  - Translucent solid-color overlay for **preselection feedback** and selected internal-`Split` bounding-box highlighting.
  - No rounded corners, shadows, or blur in initial milestones.
- **Exact Fractional Scaling Rules (`scale 1.5` on `eDP-1`, `scale 2` on 4K `DP-1`/`DP-2`)**:
  - Logical output size = `ceil(physical / scale)` (reporting `round(scale * 120)` via `wp_fractional_scale_v1` and clipping render output to physical mode bounds).
  - Convert logical rects to physical render/damage rects by rounding **edges** (`p_x0 = round(x * s)`, `p_x1 = round((x + w) * s)`, `p_w = p_x1 - p_x0`), never `(x, w)` independently — prevents 1-physical-px background seams or overlaps between adjacent tiled windows.
  - Snap border thickness once to an integer physical pixel count (`max(1, round(border_width * scale))`) so all four borders have uniform physical width.

### Hardware-Specific Requirements (NVIDIA + Laptop)
- **NVIDIA (RTX 4070 Ti)**:
  - Wire up `wp_linux_drm_syncobj_manager_v1` (explicit sync) end-to-end: pass acquire/release timeline sync points through `GlesRenderer` and hold release points until scanout/GL completion.
  - Per-output DRM page-flip / vblank scheduling (so a 60Hz output never throttles a higher-refresh output), with a fallback frame-callback timer for occluded/unviewed/DPMS-off outputs.
  - Software cursor fallback when DRM cursor plane format/modifier constraints fail.
  - Structured panic-hook logging (`$XDG_RUNTIME_DIR/leaf.log`) and clean TTY/libseat teardown in Phase 2 so bare-metal bring-up never fails silently.
- **Laptop Input & Power**:
  - `libinput` configuration for touchpad (`tap`, `dwt`, natural scroll, accel) and XKB keyboard options (`caps:escape`, `numlock`).
  - `libinput` switch events (`lid:on` / `lid:off`) wired into config actions (e.g., disable/enable `eDP-1`).

### Wayland Protocol Surface (Daily-Driver Set)
- **Core (Phase 1)**: `wl_compositor`, `wl_shm`, `wl_seat`, `wl_output`, `xdg_wm_base` (`xdg-shell`), `zxdg_decoration_manager_v1` (prefer SSD/borderless), `wl_data_device_manager`, `zwp_linux_dmabuf_v1`, `wp_fractional_scale_manager_v1`, `wp_viewporter`, `wp_cursor_shape_manager_v1`.
- **Hardware / DRM (Phase 2)**: `wp_linux_drm_syncobj_manager_v1`.
- **Desktop Ecosystem (Phase 3)**:
  - `zwlr_layer_shell_v1` (`waybar`, `mako`, `wob`, `tofi`, `swaybg`)
  - `ext_session_lock_manager_v1` (`swaylock`) + `allow-when-locked=true` bindings
  - `zxdg_output_manager_v1` (logical output geometry for `slurp`/`grim` under fractional scaling)
  - `zwlr_screencopy_manager_v1` (for `grim`/`slurp`/`farge` and `xdg-desktop-portal-wlr` screencasting)
  - `zwlr_data_control_manager_v1` (`wl-copy`/`wl-paste` clipboard persistence)
  - `zwp_primary_selection_device_manager_v1`, `xdg_activation_v1`, `zwp_idle_inhibit_manager_v1`, `ext_idle_notifier_v1`
  - Startup environment export (`WAYLAND_DISPLAY`, `XDG_CURRENT_DESKTOP=leaf`) via `dbus-update-activation-environment` / `systemctl --user import-environment` for `hyprpolkitagent` and portals.

---

## 6. XWayland Extension Point (Deferred)

XWayland is deferred past the initial native-Wayland daily-driver milestone, but the core is designed so it slots in cleanly later:
- `leaf-core` identifies every managed window by an opaque `WindowId` and stores normalized `WindowMeta`:
  - `app_id: Option<String>` (Wayland `app_id` or X11 `WM_CLASS` class)
  - `instance: Option<String>` (X11 `WM_CLASS` instance)
  - `title: Option<String>`
  - `role: Option<String>` (X11 `WM_WINDOW_ROLE`)
  - `window_type: WindowType` (`Normal`, `Dialog`, `Utility`, `Popup`, ...) — for native Wayland, the shell synthesizes `WindowType::Dialog` when `xdg_toplevel.parent().is_some()` or when `min_size == max_size` (and non-zero).
  - `transient_for: Option<WindowId>`
  - `is_xwayland: bool`
- Override-redirect X11 windows bypass `leaf-core` tiling and are rendered as unmanaged popups by the Smithay shell.
- Managed X11 windows emit the exact same lifecycle events into `leaf-core`.

---

## 7. Smithay Pinning Policy

- Pin Smithay in workspace `Cargo.toml` to a specific git `rev` (e.g., `git = "https://github.com/Smithay/smithay", rev = "..."`).
- Schedule periodic, isolated dependency bumps (dedicated commits that only update the Smithay rev and adapt to API changes) so upstream DRM/NVIDIA/protocol fixes are absorbed continuously rather than all at once.
