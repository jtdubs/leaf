# Portals, Polkit & Systemd Session

## `xdg-desktop-portal` & Screen Sharing

`leaf` ships `/usr/share/xdg-desktop-portal/leaf-portals.conf`:

```ini
[preferred]
default=gtk
org.freedesktop.impl.portal.Screencast=wlr
org.freedesktop.impl.portal.Screenshot=wlr
```

Because `leaf` exports `XDG_CURRENT_DESKTOP=leaf` on startup, `xdg-desktop-portal` automatically loads `leaf-portals.conf` and routes:
- **Screen sharing & screenshots** → `xdg-desktop-portal-wlr` (backed by `zwlr_screencopy_manager_v1` and zero-copy `ext-image-copy-capture-v1`)
- **File pickers & desktop settings** → `xdg-desktop-portal-gtk`

Make sure `xdg-desktop-portal`, `xdg-desktop-portal-wlr`, and `xdg-desktop-portal-gtk` are installed. If screen sharing fails in browsers, verify `pipewire` and `wireplumber` are running:

```bash
systemctl --user status pipewire wireplumber xdg-desktop-portal xdg-desktop-portal-wlr
```

---

## Polkit Authentication Agent

Launch a polkit agent either via `spawn-at-startup` in `config.kdl`:

```kdl
spawn-at-startup "/usr/libexec/hyprpolkitagent"
```

or as a `systemd --user` service bound to `leaf-session.target`. If your polkit prompt opens as a tiled window instead of floating, add a `window-rule`:

```kdl
window-rule {
    match app-id="hyprpolkitagent"
    floating #true
}
```

---

## Optional `systemd --user` Session (`leaf-session.target`)

On bare-metal (`drm`) startup, `leaf` exports the session environment (`WAYLAND_DISPLAY`, `LEAF_SOCKET`, `XDG_CURRENT_DESKTOP=leaf`, `XDG_SESSION_TYPE=wayland`, `XDG_SESSION_ID` when set, `DISPLAY`, `XCURSOR_THEME`, `XCURSOR_SIZE`) to `dbus-update-activation-environment` and `systemctl --user import-environment`, then starts `leaf-session.target` (and stops it and unsets those session variables on clean exit). Nested `winit` sessions leave the host's D-Bus and `systemd --user` session untouched, and on non-systemd systems this is silently skipped.

To run companion daemons (`waybar`, `mako`, `gammastep`, `hyprpolkitagent`) as user services instead of `spawn-at-startup`, add a drop-in or unit containing:

```ini
[Unit]
PartOf=graphical-session.target
After=graphical-session.target

[Install]
WantedBy=leaf-session.target
```

Then enable it:

```bash
systemctl --user enable <service>
```
