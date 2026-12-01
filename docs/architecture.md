# `leaf` Architecture

## 1. Design Goals

- **Fast iteration & high testability**: Keep all window-management state and geometry computation pure, deterministic, and independent of Wayland/Smithay.
- **Single binary, strict internal crates**: Ship a single `leaf` binary (`leaf`, `leaf msg`, `leaf validate`) while enforcing clean dependency boundaries via a Cargo workspace.
- **Daily-driver pragmatism**: Target real hardware from day one (NVIDIA RTX 4070 Ti desktop + HiDPI fractional-scale laptop), keeping visuals minimal (solid borders, gaps, preselection overlays; no rounded corners/blur in initial milestones).
- **Future-proofed for XWayland**: Abstract window identity and metadata in the core so XWayland plugs in cleanly in a later phase.

---

## 2. Cargo Workspace Layout

```text
leaf/
├── Cargo.toml                 # Workspace root + pinned Smithay git rev
├── crates/
│   ├── leaf-core/             # Pure BSP tree, workspaces, monitors, focus, rules, layout
│   ├── leaf-ipc/              # Wire protocol types (serde JSON), query/selector types
│   ├── leaf-config/           # KDL config AST, parser, validator, default config
│   └── leaf/                  # Single binary: Smithay compositor + `msg` + `validate` CLI
└── docs/
```

### Dependency Graph

```text
leaf-core      (no Wayland/Smithay, no async runtime)
leaf-ipc       (depends on serde/serde_json; minimal shared IDs)
leaf-config    (depends on kdl/miette/leaf-ipc; no Smithay)
leaf           (depends on leaf-core, leaf-ipc, leaf-config, smithay, calloop, clap)
```

If a zero-Smithay thin CLI binary (`leafc`) is ever wanted for minimal startup overhead, it is a trivial wrapper over `leaf-ipc`.

---

## 3. The `leaf-core` ↔ Smithay Boundary

The single most important architectural boundary in `leaf` is separating **synchronous logical state** from **asynchronous Wayland protocol state**.

### Command / Effect Loop

```text
Wayland / Input / IPC / Output Event
        │
        ▼
  [ Smithay Shell (leaf) ]
        │  translates to leaf_core::Action / CoreEvent
        ▼
  [ leaf-core::State::apply(...) ]   (pure, synchronous, deterministic)
        │  returns Vec<Effect>
        ▼
  [ Smithay Shell (leaf) ]
        ├─ ConfigureWindow { id, rect, tiled, fullscreen, activated }
        ├─ CloseWindow { id }
        ├─ SetKeyboardFocus { id }
        ├─ EmitIpcEvent { event }
        └─ RequestRedraw { monitor_id }
```

### Handling Asynchronous Wayland Sizing

Unlike X11, a Wayland compositor cannot synchronously move/resize a client:
1. `leaf-core` computes the **desired** `Rect` for every visible window from the BSP tree and monitor usable workarea (after subtracting `wlr-layer-shell` exclusive zones like `waybar`).
2. When a desired rect or state changes, `leaf-core` emits `Effect::ConfigureWindow`.
3. The Smithay shell sends `xdg_toplevel.configure(width, height, states)` and tracks the pending serial.
4. Until the client commits a buffer acknowledging the new size, the shell renders the last committed buffer (clipped or anchored cleanly inside the target slot) so resizing never tears or corrupts the BSP tree.
5. Client `min_size` / `max_size` hints are reported into `leaf-core` as metadata so layout can respect or gracefully center constrained windows.

---

## 4. Compositor Subsystems (`crates/leaf`)

### Backends
- **Nested (`winit`)**: Primary development backend — runs `leaf` in a window inside `sway` for instant edit-compile-test cycles.
- **Native TTY (`drm` / `gbm` / `udev` / `libinput` / `libseat`)**: Daily-driver backend for bare-metal sessions.
- **Headless**: Minimal backend for automated end-to-end integration tests with real `wayland-client` connections.

### Rendering & Visuals
- Smithay `GlesRenderer` (with DMA-BUF import/export).
- Minimalist visual stack:
  - Solid background color (plus `wlr-layer-shell` background layer for `swaybg`).
  - Solid-color 1–N px window borders (focused / focused-inactive / unfocused), with `smart_borders` and `smart_gaps` support.
  - Translucent solid-color overlay for **preselection feedback** (showing the exact sub-rect where the next window will spawn).
  - No rounded corners, shadows, or blur in initial milestones. (If modal/popup background blur is explored later, it belongs strictly in the renderer's layer pass, never in `leaf-core`.)

### Hardware-Specific Requirements (NVIDIA + Laptop)
- **NVIDIA (RTX 4070 Ti)**:
  - Wire up `linux-drm-syncobj-v1` (explicit sync) early in the DRM/Wayland backend to avoid flickering and out-of-order frames on NVIDIA drivers.
  - Support software cursor fallback when DRM cursor plane format/modifier constraints fail.
  - Handle EGL/GBM modifier negotiation carefully and expose diagnostic logging for DRM/DMA-BUF failures.
- **HiDPI & Fractional Scaling**:
  - Implement `wp_fractional_scale_v1` + `wp_viewporter` so `scale 1.5` (`eDP-1`) and `scale 2` (4K `DP-1`/`DP-2`) render crisply.
  - `leaf-core` operates in **logical coordinates** per monitor; the Smithay shell handles physical-to-logical scaling.
- **Laptop Input & Power**:
  - `libinput` configuration for touchpad (`tap`, `dwt`, natural scroll, accel) and XKB keyboard options (`caps:escape`, `numlock`).
  - `libinput` switch events (`lid:on` / `lid:off`) wired into config actions (e.g., disable/enable `eDP-1`).

### Wayland Protocol Surface (Daily-Driver Set)
- **Core**: `wl_compositor`, `wl_shm`, `wl_seat`, `wl_output`, `xdg_wm_base` (`xdg-shell`), `zxdg_decoration_manager_v1` (prefer server-side decorations / borderless), `wl_data_device_manager`, `zwp_primary_selection_device_manager_v1`, `zwp_linux_dmabuf_v1`, `wp_linux_drm_syncobj_manager_v1`.
- **Desktop Ecosystem**:
  - `zwlr_layer_shell_v1` (`waybar`, `mako`, `wob`, `tofi`, `swaybg`)
  - `ext_session_lock_manager_v1` (`swaylock`) + `--locked` keybindings
  - `zwlr_screencopy_manager_v1` (and/or `ext_image_copy_capture_v1`) for `grim`/`slurp`/`farge`
  - `wp_fractional_scale_manager_v1` + `wp_viewporter`
  - `xdg_activation_v1`, `zwp_idle_inhibit_manager_v1`, `ext_idle_notifier_v1`

---

## 5. XWayland Extension Point (Deferred)

XWayland is deferred past the initial native-Wayland daily-driver milestone, but the core is designed so it slots in cleanly later:
- `leaf-core` identifies every managed window by an opaque `WindowId` and stores normalized `WindowMeta`:
  - `app_id: Option<String>` (Wayland `app_id` or X11 `WM_CLASS` class)
  - `instance: Option<String>` (X11 `WM_CLASS` instance)
  - `title: Option<String>`
  - `role: Option<String>` (X11 `WM_WINDOW_ROLE`)
  - `window_type: WindowType` (`Normal`, `Dialog`, `Utility`, `Popup`, ...)
  - `transient_for: Option<WindowId>`
  - `is_xwayland: bool`
- Override-redirect X11 windows bypass `leaf-core` tiling and are rendered as unmanaged popups by the Smithay shell.
- Managed X11 windows emit the exact same `WindowMapped` / `WindowUnmapped` / `WindowMetadataChanged` events into `leaf-core`.

---

## 6. Smithay Pinning Policy

- Pin Smithay in workspace `Cargo.toml` to a specific git `rev` (e.g., `git = "https://github.com/Smithay/smithay", rev = "..."`).
- Schedule periodic, isolated dependency bumps (dedicated commits that only update the Smithay rev and adapt to API changes) so upstream DRM/NVIDIA/protocol fixes are absorbed continuously rather than all at once.
