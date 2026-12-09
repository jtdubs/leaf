# `leaf` Hardware & Manual Test Plans

This directory contains structured manual and semi-automated validation plans for `leaf` (`v0.1.0`, Phases 0–10), complementing the automated Tier 1 (`leaf-core`/`leaf-config`/`leaf-ipc`) and Tier 2 (headless Wayland & offscreen `GlesRenderer` pixel-assertion) test suites.

---

## Layout

Test plans are layered so hardware-independent compositor behavior is maintained in one place and composed with hardware-specific profiles:

| Document | Scope |
| :--- | :--- |
| [core.md](core.md) | Hardware-agnostic suites (`BASE`, `TILE`, `INPUT`, `SHELL`, `XWL`, `CFG`) applicable to every machine |
| [profiles/desktop-nvidia-single.md](profiles/desktop-nvidia-single.md) | Single-GPU NVIDIA RTX 40-series + single high-refresh VRR ultrawide (`DRM` suite & profile manifest) |
| `profiles/laptop-hidpi-multimonitor.md` *(planned)* | HiDPI internal panel (`eDP-1`), multi-monitor topology/hotplug/mirroring, touchpad gestures, lid switch, PRIME/dock |

To run a full validation pass on a machine, execute **[core.md](core.md)** together with the matching file in **`profiles/`**.

---

## Pre-Flight Checklist

1. **Automated Tier 1 & Tier 2 baseline:**
   ```bash
   just presubmit
   ```
2. **Back up your active configuration** before running reload/mutation tests:
   ```bash
   cp ~/.config/leaf/config.kdl /tmp/leaf-config.backup.kdl
   ```
3. **Stream compositor logs** in a dedicated terminal throughout the test pass to catch warnings, protocol errors, or DRM/EGL fallbacks:
   ```bash
   tail -f "$XDG_RUNTIME_DIR/leaf.log"
   ```

### Optional Helper Packages

Core tests run with standard Wayland desktop tools (`foot`/`alacritty`, `firefox`/`google-chrome`, `mpv`, `waybar`, `mako`, `swaybg`, `swaylock`, `swayidle`, `fuzzel`, `grim`, `slurp`, `wl-copy`/`wl-paste`, `xrandr`/`xprop`/`xdpyinfo`). Installing these optional helpers unlocks direct CLI verification of specialized protocols:

- `wayland-utils` (`wayland-info`) — inspect exact advertised Wayland globals & versions
- `wlr-randr` — test `zwlr_output_manager_v1` v4 (modes, transforms, fractional scale, `adaptive_sync`)
- `wlopm` — test `zwlr_output_power_manager_v1` (DPMS on/off)
- `wlsunset` or `gammastep` — test `zwlr_gamma_control_manager_v1`
- `wtype` — test `zwp_virtual_keyboard_manager_v1`
- `mesa-utils` / `vulkan-tools` / `x11-apps` (`glxgears`, `vkcube`, `xeyes`) — lightweight XWayland / Vulkan / VRR clients
- `xdg-desktop-portal-wlr` — PipeWire screencasting via `ext_image_copy_capture_manager_v1` / `zwlr_screencopy_manager_v1`
- `fcitx5` or `ibus` — test `zwp_text_input_manager_v3` + `zwp_input_method_manager_v2`

---

## Wayland Protocol & Extension Coverage Matrix

Every Wayland protocol registered in `crates/leaf/src/` is mapped below:

| Protocol / Extension | Test Location | Test Case ID(s) |
| :--- | :--- | :--- |
| `wl_compositor` (v6), `wl_shm`, `wl_seat`, `wl_output` | `core.md`, `profiles/` | `BASE-02`, `DRM-01`, `SHELL-01` |
| `xdg_wm_base` (`xdg-shell`, v6 `Suspended`, `xdg_popup`) | `core.md` | `SHELL-01`, `TILE-07` |
| `zxdg_decoration_manager_v1`, `org_kde_kwin_server_decoration_manager` | `core.md` | `SHELL-01` |
| `xdg_wm_dialog_v1` | `core.md` | `SHELL-01`, `TILE-07` |
| `xdg_toplevel_tag_manager_v1` (v1) | `core.md` | `SHELL-01` |
| `zxdg_exporter_v2` / `zxdg_importer_v2` (`xdg_foreign_v2`) | `core.md` | `SHELL-01` |
| `xdg_toplevel_drag_manager_v1` (v1) | `core.md` | `SHELL-02` |
| `zwp_linux_dmabuf_v1` (v4 feedback) | `profiles/`, `core.md` | `DRM-01`, `SHELL-08` |
| `wp_linux_drm_syncobj_manager_v1` | `profiles/desktop-nvidia-single.md` | `DRM-01` |
| `wp_fractional_scale_manager_v1`, `wp_viewporter` | `profiles/` | `DRM-07` |
| `wp_single_pixel_buffer_manager_v1`, `wp_alpha_modifier_v1` | `core.md` | `SHELL-01`, `SHELL-03` |
| `wp_cursor_shape_manager_v1` | `core.md` | `INPUT-05`, `INPUT-06` |
| `zwlr_layer_shell_v1` | `core.md` | `SHELL-03` |
| `ext_session_lock_manager_v1` | `core.md` | `SHELL-04` |
| `ext_workspace_manager_v1` (v1) | `core.md` | `SHELL-05` |
| `ext_foreign_toplevel_list_v1`, `zwlr_foreign_toplevel_manager_v1` (v3) | `core.md` | `SHELL-05` |
| `zxdg_output_manager_v1` | `profiles/` | `DRM-07` |
| `zwlr_output_manager_v1` (v4, incl. `adaptive_sync`) | `profiles/` | `DRM-03`, `DRM-07` |
| `zwlr_output_power_manager_v1` (v1) | `profiles/` | `DRM-08` |
| `zwlr_gamma_control_manager_v1` (v1) | `profiles/` | `DRM-09` |
| `zwlr_screencopy_manager_v1` (v3) | `core.md` | `SHELL-08` |
| `ext_image_copy_capture_manager_v1` + output/toplevel source managers | `core.md` | `SHELL-08` |
| `zwlr_export_dmabuf_manager_v1` (v1) | `core.md` | `SHELL-08` |
| `wp_presentation` | `profiles/` | `DRM-02` |
| `wp_fifo_manager_v1`, `wp_commit_timing_manager_v1` | `profiles/` | `DRM-02`, `DRM-08` |
| `wp_content_type_manager_v1` | `profiles/` | `DRM-03` |
| `wp_tearing_control_manager_v1` (v1, VSync/VRR fallback) | `profiles/` | `DRM-06` |
| `zwp_pointer_constraints_v1`, `zwp_relative_pointer_manager_v1` | `core.md` | `INPUT-07` |
| `wp_pointer_warp_v1` | `core.md` | `INPUT-07` |
| `zwp_keyboard_shortcuts_inhibit_manager_v1` | `core.md` | `INPUT-08` |
| `wl_data_device_manager`, `zwp_primary_selection_device_manager_v1` | `core.md` | `SHELL-07`, `XWL-04` |
| `zwlr_data_control_manager_v1`, `ext_data_control_manager_v1` | `core.md` | `SHELL-07` |
| `xdg_activation_v1` | `core.md` | `SHELL-06` |
| `zwp_idle_inhibit_manager_v1`, `ext_idle_notifier_v1` | `core.md` | `SHELL-06` |
| `wp_security_context_manager_v1` | `core.md` | `SHELL-09` |
| `zwp_text_input_manager_v3`, `zwp_input_method_manager_v2` | `core.md` (requires IME) | `INPUT-09` |
| `zwp_virtual_keyboard_manager_v1`, `zwlr_virtual_pointer_manager_v1` | `core.md` (requires `wtype`) | `INPUT-10` |
| `xwayland_shell_v1` | `core.md` | `XWL-01` – `XWL-05` |
| `zwp_pointer_gestures_v1` | *Planned: Laptop Profile* | Touchpad gestures |
| `zwp_tablet_manager_v2` | *Planned: Peripheral Profile* | Graphics tablet stylus |
| `wp_drm_lease_device_v1` (`wp_drm_lease_v1`) | `crates/leaf/tests/drm_lease.rs`, *Tier 3 VR HMD* | Headless global/sandbox test + VR headset smoke check |

---

## D-Bus Desktop Integration (`crates/leaf/src/dbus/`)

- **Automated unit & state-machine tests (`just presubmit`)**: Cover systemd transient `.scope` unit-name sanitization (`dbus/systemd.rs`), `locale1` XKB fallback precedence and reload reversion (`dbus/locale.rs`, `dbus/mod.rs`), `org.freedesktop.ScreenSaver` cookie lifecycle, `NameOwnerChanged` disconnect cleanup, and session-lock suppression (`dbus/screensaver.rs`, `dbus/mod.rs`), `org.freedesktop.login1` startup/live-toggle/resume lid reconciliation (`dbus/login1.rs`, `dbus/mod.rs`), and graceful no-bus degradation / clean worker shutdown (`dbus/mod.rs`), plus `--no-default-features` compilation checks.
- **Tier 3 bare-metal smoke checks** (requires a live `udev` session with `manages_user_session = true`):
  - **Transient `.scope` isolation**: Launch an app via keybind / `leafctl spawn` and verify `systemd-cgls --user-unit app.slice` lists `app-leaf-<name>-<pid>.scope`.
  - **`locale1` XKB fallback**: Omit `input { keyboard { xkb-layout ... } }` in `config.kdl` and verify `leafctl query inputs` inherits the `localectl` system layout.
  - **`ScreenSaver` idle inhibition**: Verify Steam / Electron / `dbus-send` `org.freedesktop.ScreenSaver.Inhibit` suppresses idle blanking while unlocked, releases on `UnInhibit` or client exit, and never blocks screen blanking while locked.
  - **`login1` lid reconciliation**: Boot a docked laptop with the lid closed (verifies `switches.lid_close` runs on startup without waiting for a live `libinput` toggle), and toggle the lid while suspended then resume (verifies `PrepareForSleep(false)` reconciles `LidClosed` without duplicate dispatches).

---

## Virtual Outputs & Standalone Headless Backend (`crates/leaf/tests/virtual_outputs.rs`, `crates/leaf/tests/headless_backend.rs`)

- **Automated Tier 2 tests (`just presubmit`)**:
  - `crates/leaf/tests/virtual_outputs.rs`: Verifies `leafctl output create`/`destroy` IPC lifecycle, `output-virtual` config resolution/reload, `wlr-randr` custom modes/scales, offscreen pixel capture, and workspace preservation on detach.
  - `crates/leaf/tests/headless_backend.rs`: Spawns the real `leaf --backend headless` binary (isolated `XDG_RUNTIME_DIR`, no `WAYLAND_DISPLAY`/`DISPLAY`/TTY, `LEAF_HEADLESS_SOFTWARE=1`) and verifies `VIRTUAL-1` creation, `zwlr_screencopy_manager_v1` pixel capture, `zwlr_virtual_pointer_v1` input delivery, runtime `OutputCreate`/`OutputDestroy` over IPC, `--virtual-outputs 0`, and clean `SIGTERM` exit.

---

## Out of Scope (Not Yet Implemented / Explicit Non-Goals)

- **Icebox (Deferred)**: HDR/color management (`wp_color_management_v1`), Wayland accessibility / AT-SPI, and upstream-Smithay-blocked items (true DRM `PAGE_FLIP_ASYNC` tearing submission — `wp_tearing_control_manager_v1` negotiates and safely falls back to VSync/VRR, tested in `DRM-06`; `zwp_tablet_pad_v2`; X11 `WM_WINDOW_ROLE` extraction; `ext_idle_notifier_v1` `new_with_filter`).
- **Explicit Non-Goals**: Blur, drop shadows, rounded corners, window animations, compositor-forced opacity, minimize/maximize, cross-workspace sticky windows, focus wrap-around, multi-action macros.

---

## Diagnostic Bundle on Failure

When any test case fails, capture:
1. Relevant tail of `$XDG_RUNTIME_DIR/leaf.log`
2. Compositor state snapshot:
   ```bash
   leafctl query monitors --json && leafctl query workspaces --json && leafctl query focused --json
   ```
3. Kernel / GPU driver messages:
   ```bash
   dmesg -T | grep -iE 'nvidia|amdgpu|i915|xe|drm|nvrm' | tail -n 40
   ```
