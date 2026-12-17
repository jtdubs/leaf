# Waybar, Launchers, Night-Light & VMs

`leaf` implements standard `wlroots` and `ext-*` Wayland protocols so it works cleanly with the broader Wayland ecosystem.

---

## Waybar (>= 0.12)

`leaf` implements **`ext-workspace-v1`** natively, so Waybar renders clickable per-workspace buttons via its built-in `ext/workspaces` module with zero polling scripts (and supports `wlr/taskbar` via `zwlr_foreign_toplevel_management_v1`).

Pair it with `leafctl waybar` (`custom/leaf`) for an optional mode/monocle badge that stays hidden during normal tiled operation and appears only in Monocle layout or non-default modes (`layout`, `visual`, `resize`), with no external scripts or `jq` dependency:

```jsonc
{
  "layer": "top",
  "position": "top",
  "modules-left": [
    "ext/workspaces",
    "custom/leaf"
  ],
  "ext/workspaces": {
    "format": "{name}",
    "on-click": "activate",
    "sort-by-coordinates": true
  },
  "custom/leaf": {
    "exec-if": "test -n \"$LEAF_SOCKET\"",
    "exec": "leafctl waybar",
    "return-type": "json",
    "format": "<span style=\"italic\">{}</span>",
    "restart-interval": 2
  }
}
```

See `contrib/waybar/README.md` in the repository for sample CSS styling.

---

## Launchers, Lock, Screenshots & Notifications

Tested and working out of the box:
- **Launchers:** `tofi`, `rofi` (Wayland), `wofi`, `fuzzel`
- **Screen Lock:** `swaylock` (via `ext-session-lock-v1`, crash-safe black fallback if the locker dies)
- **Wallpaper:** `swaybg` (via `zwlr_layer_shell_v1`)
- **Screenshots & Color Picker:** `grim`, `slurp`, `farge`
- **Notifications & OSD:** `mako`, `wob`
- **Clipboard:** `wl-clipboard`, `cliphist` (via `zwlr_data_control_manager_v1` / `ext_data_control_v1`)

---

## Night-Light (`wlsunset` / `gammastep`)

`leaf` implements `zwlr_gamma_control_manager_v1` backed by DRM CRTC gamma LUTs:

```kdl
spawn-at-startup "wlsunset" "-l" "37.7" "-L" "-122.4"
// or:
spawn-at-startup "gammastep" "-l" "37.7:-122.4"
```

- Only one gamma controller may own a given output at a time.
- Active gamma LUTs are automatically re-applied after VT switches (`Ctrl+Alt+F1..F12`).
- Exiting `wlsunset`/`gammastep` cleanly restores the linear identity gamma ramp.

---

## VMs, Remote Desktop & Nested Compositors

`leaf` implements `zwp_keyboard_shortcuts_inhibit_v1`. When a focused client (`virt-manager`/QEMU, Moonlight, Parsec, a VNC viewer, or a nested Wayland compositor) requests keyboard shortcut inhibition:

- Compositor keybinds and <kbd>Mod4</kbd> quasi-mode are automatically bypassed so all keys go directly to the client.
- DRM VT switching (`Ctrl+Alt+F1..F12`) always remains available for recovery.
- Locking the session (`ext-session-lock-v1`) always suspends inhibition until unlock.

---

## Virtual Displays & Headless Remote Desktop (`wayvnc` / Sunshine)

`leaf` supports runtime virtual outputs across the DRM, `winit`, and standalone `--backend headless` backends, backed by a shared offscreen `GlesRenderer` pipeline with zero-copy DMA-BUF capture (`ext-image-copy-capture-v1`, `wlr-export-dmabuf-v1`) and SHM fallback (`zwlr_screencopy_manager_v1`).

### Streaming a Virtual Display on a Desktop Session (Sunshine / Moonlight)

Create a virtual display on demand alongside your physical monitors, configure it declaratively with `output-virtual`, and tear it down when finished:

```kdl
output-virtual "moonlight" {
    mode "2560x1440@120"
    scale 1.0
}
```

```bash
# Attach a virtual display (inherits mode/scale from `output-virtual "moonlight"`)
leafctl output create --name moonlight

# Inspect active monitors (virtual outputs show `[virtual]`)
leafctl query monitors

# Detach when streaming ends (windows remain safely on their workspace)
leafctl output destroy moonlight
```

### Standalone Headless Session (`leaf --backend headless` + `wayvnc`)

Run `leaf` without a TTY, DRM master, `libseat`, or host display server (e.g. on a remote workstation or server):

```bash
# Starts with 1 default `VIRTUAL-1` output (override with `--virtual-outputs <N>`, 0 allowed)
leaf --backend headless
```

- **GPU acceleration:** Opens `/dev/dri/renderD128` (or the first available `/dev/dri/renderD*` node) via EGL/GBM (`GbmBufferFlags::RENDERING`) to advertise `zwp_linux_dmabuf_v1` and DMA-BUF capture constraints for hardware-accelerated clients and `wayvnc` / Sunshine.
- **Automatic software fallback:** In containers or VMs without a GPU render node (or when `LEAF_HEADLESS_SOFTWARE=1` is set), `leaf` automatically falls back to `llvmpipe` software EGL with SHM capture.
- **Remote input:** `wayvnc` injects keyboard and pointer events via `zwp_virtual_keyboard_v1` and `zwlr_virtual_pointer_v1` (with automatic key/button release on disconnect).

