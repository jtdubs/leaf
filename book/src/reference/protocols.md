# Supported Wayland Protocols & Hardware Matrix

This page lists what is implemented in `leaf` today across backends, Wayland protocols, input, XWayland, and packaging—followed by what is still planned for future milestones.

<div class="callout callout-warn">
<strong>Testing Scope:</strong> <code>leaf</code> is maintained by a single developer and tested on real hardware primarily across two devices (an NVIDIA RTX 4070 Ti desktop and a HiDPI laptop). While all listed protocols are covered by automated headless tests where possible, hardware-dependent features outside those two machines—such as touchscreens, graphics tablets, multi-GPU docks, and other GPU drivers—are best-effort and lightly tested or untested on real hardware.
</div>

---

## Backends & Hardware

- **Native TTY backend:** `drm`, `gbm`, `udev`, `libseat`, and `libinput` with per-output page-flip scheduling, EDID make/model/serial parsing, and bounded in-place GPU reset (`ContextLost`) recovery.
- **Multi-GPU & hybrid rendering:**
  - `MultiRenderer` cross-GPU dmabuf import/copy
  - Render-less secondary DRM & USB-C dock outputs (`GbmFramebufferExporter`)
  - Per-surface `render_node.dev_id()` dmabuf feedback tranches
  - GPU hotplug & primary re-election
- **NVIDIA explicit sync:** `wp_linux_drm_syncobj_manager_v1` (driver 555+).
- **HiDPI & display features:**
  - Edge-rounded fractional scaling (`1.5x`, `2x`, etc.) with zero 1px seams
  - Variable Refresh Rate (VRR: `off`, `on`, `on-demand`, plus `zwlr_output_manager_v1` `adaptive_sync`)
  - Output mirroring / cloning (`output { mirror }`, `leafctl output mirror`)
  - Hardware cursor planes (`LEAF_NO_HW_CURSOR=1` forces software fallback) and opt-in hardware overlay plane scanout (`output { allow-overlay-scanout #true }`, disable globally via `LEAF_NO_OVERLAY_SCANOUT=1`) with automatic software/GL fallback
- **Development & testing backends:** Nested `winit` window (`--nested-mod`) and headless test backend with offscreen `GlesRenderer`.

---

## Core & Desktop Wayland Protocols

### Windowing, Buffers & Surfaces
- `xdg_wm_base` (`xdg-shell`, including v6 `State::Suspended`), `zxdg_decoration_manager_v1` (server-side borders + CSD `window_geometry` offsets), and `org_kde_kwin_server_decoration_manager` (legacy KDE/Qt5 server-side decoration negotiation)
- `xdg_toplevel_drag_manager_v1` (`xdg_toplevel_drag_v1` — browser tab tear-off & pointer-tracked window drag-and-drop)
- `zxdg_exporter_v2` / `zxdg_importer_v2` (`xdg_foreign_v2`), `xdg_wm_dialog_v1`, & `xdg_toplevel_tag_manager_v1` (`xdg_toplevel_tag_v1`)
- `zwp_linux_dmabuf_v1`
- `wp_fractional_scale_manager_v1` & `wp_viewporter`
- `wp_single_pixel_buffer_manager_v1` & `wp_alpha_modifier_v1`
- `wp_cursor_shape_manager_v1`

### Desktop Shell, Workspaces & Lock Screen
- `zwlr_layer_shell_v1` (panels, wallpapers, launchers, overlays)
- `ext_session_lock_manager_v1` (crash-safe screen lock with black fallback)
- `ext_workspace_manager_v1` (native Waybar `ext/workspaces`, including `Urgent` state)
- `zwlr_foreign_toplevel_manager_v1` & `ext_foreign_toplevel_list_v1` (taskbars & window switchers)
- `zxdg_output_manager_v1`, `zwlr_output_manager_v1` (including v4 `adaptive_sync`), `zwlr_output_power_manager_v1`
- `zwlr_gamma_control_manager_v1` (night-light tools like `wlsunset` / `gammastep`)

### Screen Capture & Zero-Copy Sharing
- `zwlr_screencopy_manager_v1` (`grim`, `xdg-desktop-portal-wlr`)
- `ext_image_copy_capture_manager_v1` (cross-frame damage tracking & toplevel cursor compositing)
- `ext_output_image_capture_source_manager_v1`
- `ext_foreign_toplevel_image_capture_source_manager_v1`
- `zwlr_export_dmabuf_manager_v1`

### Gaming & Frame Pacing
- `wp_presentation` (presentation-time feedback)
- `wp_fifo_manager_v1` & `wp_commit_timing_manager_v1`
- `wp_content_type_manager_v1` (`wp_content_type_v1` — `VrrMode::OnDemand` content heuristics & DRM connector `"content type"` hints)
- `wp_tearing_control_manager_v1` (opt-in per-output `allow-tearing` & unoccluded fullscreen gating; DRM `PAGE_FLIP_ASYNC` submission pending upstream Smithay support)
- `wp_drm_lease_device_v1` (`wp_drm_lease_v1` — direct `non-desktop` DRM connector leasing for wired VR headsets / SteamVR / Monado)
- `zwp_pointer_constraints_v1`, `zwp_relative_pointer_manager_v1`, `wp_pointer_warp_v1`
- `zwp_keyboard_shortcuts_inhibit_manager_v1` (VMs, remote desktop, nested compositors)

### Clipboard, Activation, Idle & Security
- `zwlr_data_control_manager_v1` & `ext_data_control_manager_v1` (`wl-clipboard`, `cliphist`)
- `zwp_primary_selection_device_manager_v1` & DnD drag-icon rendering
- `xdg_activation_v1` (startup notification via `XDG_ACTIVATION_TOKEN` / `DESKTOP_STARTUP_ID`, verified focus, and unverified urgency hints)
- `zwp_idle_inhibit_manager_v1` & `ext_idle_notifier_v1`
- `wp_security_context_manager_v1` (Flatpak sandbox global isolation)

---

## Input & XKB

- **Per-device `libinput` config:** Separate blocks for `touchpad`, `pointer`, `trackpoint`, `tablet`, `touch`, plus regex-matched `device` overrides (`scroll-factor`, `scroll-button-lock`, `map-to-output`, `click-method`, `tap-button-map`, `drag`, `drag-lock`, `dwt`, `disable-while-trackpointing`).
- **Keyboards & IME:** Multi-layout XKB switching (`switch-xkb-layout`, `leafctl input switch-layout`), lid-switch bindings, and IME (`zwp_text_input_manager_v3` + `zwp_input_method_manager_v2` with popup placement & lock-screen isolation).
- **Touch, gestures & tablets:**
  - Touchscreen (`wl_touch`, with `input.touch.output` and per-device `map-to-output`)
  - Touchpad gestures (`zwp_pointer_gestures_v1` + configurable `gestures { swipe ... }`)
  - Graphics tablets (`zwp_tablet_manager_v2`: `zwp_tablet_v2`, `zwp_tablet_tool_v2`)
- **Virtual input:** `zwp_virtual_keyboard_manager_v1` and `zwlr_virtual_pointer_manager_v1` (`wayvnc`, `wtype`, `espanso`, `deskflow`) with sandbox isolation & IME grab bypass.

---

## XWayland

- Integrated `xwayland_shell_v1` + `X11Wm` with automatic crash respawn (disable via `xwayland { enabled #false }`).
- **Crisp HiDPI scaling:** `xwayland { scale "auto" | "integer" | "none" | <factor> }`, `client_scale`, `XSettings` (`Xft/DPI`, `Gdk/WindowScalingFactor`), off-thread `RESOURCE_MANAGER` sync, and RandR primary output.
- Full override-redirect popup tracking (output-scoped damage), X11 window rules (`class`, `instance`, `role`, `window-type`, `is-xwayland`), EWMH/ICCCM parity (`_NET_STARTUP_ID`, `_NET_WM_STATE_DEMANDS_ATTENTION`, `_NET_WM_STATE_ABOVE`, `WM_NORMAL_HINTS` floating bounds, `configure_request` floating reorder), `WM_HINTS` urgency, bidirectional clipboard/primary selection sync, and Wayland ↔ XWayland drag-and-drop.

---

## Config, IPC & Packaging

- Declarative KDL config (`~/.config/leaf/config.kdl`) with `include` directives, `environment`, `spawn-on-reload`, atomic reload with `miette` diagnostics, and safe built-in fallback config.
- Global Ring overlay (`ring-toggle`, `ring-toggle-window`, `ring-prev`, `ring-next`) & urgency hints (`urgent-border`, `focus-urgent`).
- Zero-Smithay `leafctl` CLI/IPC (`query`, `node`, `workspace`, `ring`, `monitor`, `output mirror`, `input`, `rule`, `layout save/restore`, `spawn`, `subscribe`, `validate`, `completions`, `man`).
- Man pages (`leaf(1)`, `leafctl(1)`, `leaf-config(5)`), `leaf-portals.conf`, and `leaf-session.target`.
- Packaging for Debian/Ubuntu (`.deb`), Arch Linux (AUR `PKGBUILD`), Nix (`flake.nix`), and Fedora (Copr `leaf.spec`).

---

## Planned / Not Yet Implemented

- **HDR / 10-bit+ color management:** `wp_color_management_v1` (Icebox — deferred)
- **Wayland accessibility** (Icebox — deferred)
- **Tablet pad rings/strips/express-keys:** `zwp_tablet_pad_v2` (Icebox — pending upstream Smithay support)
- **DRM async page-flip submission:** `PAGE_FLIP_ASYNC` (Icebox — pending upstream Smithay support)
