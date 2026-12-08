# Waybar, Launchers, Night-Light & VMs

`leaf` implements standard `wlroots` and `ext-*` Wayland protocols so it works cleanly with the broader Wayland ecosystem.

---

## Waybar (>= 0.12)

`leaf` implements **`ext-workspace-v1`** natively, so Waybar renders clickable per-workspace buttons via its built-in `ext/workspaces` module with zero polling scripts (and supports `wlr/taskbar` via `zwlr_foreign_toplevel_management_v1`).

Pair it with `contrib/waybar/leaf-waybar.sh` (`custom/leaf`) for an optional mode/monocle badge that stays hidden during normal tiled operation and appears only in Monocle layout or non-default modes (`layout`, `visual`, `resize`):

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
    "exec": "/path/to/leaf/contrib/waybar/leaf-waybar.sh",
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
