# Getting Started with `leaf`

This guide covers installing `leaf`, booting your first session, configuring outputs/inputs/includes, integrating desktop services (portals, polkit, `systemd --user`, night-light, VMs), and troubleshooting common issues.

---

## 1. Installation

### Option A: Debian / Ubuntu `.deb` Package (Recommended)

Download the latest `.deb` from the [GitHub Releases](https://github.com/jtdubs/leaf/releases) page and install it with `apt` (so runtime shared-library dependencies are resolved automatically):

```bash
sudo apt install ./leaf_<version>-1_amd64.deb
```

The `.deb` installs:
- `/usr/bin/leaf` and `/usr/bin/leafctl`
- `/usr/share/wayland-sessions/leaf.desktop` (display manager session entry)
- `/usr/share/xdg-desktop-portal/leaf-portals.conf` (`xdg-desktop-portal` routing)
- `/usr/lib/systemd/user/leaf-session.target` (optional `systemd --user` session target)
- `/etc/leaf/config.kdl` (system-wide starter config, marked as a `conffile`)
- Shell completions for `bash`, `zsh`, and `fish`
- Man pages: `leaf(1)`, `leafctl(1)`, and `leaf-config(5)`

Recommended companion packages on Debian/Ubuntu:

```bash
sudo apt install xwayland xdg-desktop-portal-wlr xdg-desktop-portal-gtk
```

### Option B: Arch Linux (AUR), Nix Flake, or Fedora (Copr / RPM)

- **Arch Linux:** Build and install using [`packaging/aur/PKGBUILD`](../packaging/aur/PKGBUILD):
  ```bash
  cd packaging/aur && makepkg -si
  ```
- **Nix / NixOS:** Build or enter a dev shell via [`flake.nix`](../flake.nix):
  ```bash
  nix build       # builds leaf + leafctl + session files + completions + man pages
  nix develop     # dev shell with Rust toolchain and native Wayland/DRM deps
  ```
- **Fedora (Copr / RPM):** Build from [`packaging/fedora/leaf.spec`](../packaging/fedora/leaf.spec) using `rpmbuild` or Fedora Copr.

### Option C: Build and Install from Source

#### Prerequisites

- **Rust 1.85+** (edition 2024)
- Native build libraries (Debian/Ubuntu package names):
  ```bash
  sudo apt install \
    libwayland-dev libxkbcommon-dev libudev-dev libinput-dev \
    libseat-dev libgbm-dev libdrm-dev libegl-dev libgles2-mesa-dev \
    libgl1-mesa-dri pkg-config xwayland
  ```
- Optional: [`just`](https://github.com/casey/just) for build/install recipes

#### Install

```bash
just install
```

`just install` builds release binaries and installs `leaf`, `leafctl`, `leaf.desktop`, `leaf-portals.conf`, `leaf-session.target`, `/etc/leaf/config.kdl`, shell completions, and man pages (`leaf(1)`, `leafctl(1)`, `leaf-config(5)`) (`PREFIX` defaults to `/usr/local`; `DESTDIR` is supported for staging).

### Option D: Try `leaf` Nested Inside Your Current Session

If `WAYLAND_DISPLAY` or `DISPLAY` is set, `leaf` automatically starts inside a nested `winit` window. Pass `--nested-mod alt` so your host compositor does not intercept `Mod4`:

```bash
cargo run --bin leaf -- --config contrib/config.kdl --nested-mod alt
# or:
just run-nested
```

---

## 2. First-Run Configuration & `include`

When `--config <path>` is omitted, `leaf` resolves configuration in this order:

1. `$XDG_CONFIG_HOME/leaf/config.kdl` (defaults to `~/.config/leaf/config.kdl`)
2. `/etc/leaf/config.kdl` (installed by the `.deb` or `just install`)
3. Built-in safe fallback config (`Config::fallback_default()`)

Because of the built-in fallback config, booting `leaf` from GDM/SDDM without writing a config file first will never trap you on a blank screen—you always have working bindings to spawn a terminal (`Mod4+Return`, probing `$TERMINAL`, `alacritty`, `foot`, `kitty`, `wezterm`, `ghostty`, `gnome-terminal`, `xterm`), navigate (`Mod4+h/j/k/l`), close windows (`Mod4+x`), switch workspaces (`Mod4+1..0`), reload config (`Mod4+Shift+c`), and exit (`Mod4+Shift+q`).

To customize your setup:

```bash
mkdir -p ~/.config/leaf
cp /etc/leaf/config.kdl ~/.config/leaf/config.kdl   # or contrib/config.kdl from the repo
leafctl validate                                    # offline syntax & semantic check
```

If `leaf` started using `/etc/leaf/config.kdl` or the built-in fallback, creating `~/.config/leaf/config.kdl` and running `leafctl reload` (or `Mod4+Shift+c`) picks up your new user config immediately.

### Splitting Config with `include`

You can split outputs, themes, rules, or host-specific overrides into separate files:

```kdl
include "theme.kdl"
include "outputs.kdl"
include "local.kdl" optional=#true
```

- Paths resolve relative to the including file's directory (and support `~/` expansion).
- `optional=#true` silently skips missing files.
- `leafctl reload` and `leafctl validate` validate the entire include graph atomically; if any included file has a syntax, cycle, or validation error, the running session is left untouched and diagnostics point to the exact file and span.

### Shell Completions

Both `.deb` and `just install` install `leafctl` completions automatically. To generate them manually:

```bash
leafctl completions bash > ~/.local/share/bash-completion/completions/leafctl
leafctl completions zsh  > ~/.zfunc/_leafctl
leafctl completions fish > ~/.config/fish/completions/leafctl.fish
```

---

## 3. Launching a Native Session

- **Display Manager (GDM, SDDM, greetd):** Select **leaf** from the session menu (provided by `/usr/share/wayland-sessions/leaf.desktop`).
- **TTY:** Run `leaf --backend drm` (or simply `leaf` when neither `WAYLAND_DISPLAY` nor `DISPLAY` is set).

On startup, `leaf` exports `WAYLAND_DISPLAY`, `XDG_CURRENT_DESKTOP=leaf`, `DISPLAY` (when XWayland is active), `XCURSOR_THEME`, and `XCURSOR_SIZE` to `dbus-update-activation-environment` and `systemctl --user import-environment`.

---

## 4. NVIDIA Setup & Troubleshooting

`leaf` supports NVIDIA GPUs via DRM/GBM and `wp_linux_drm_syncobj_manager_v1` (explicit sync).

### Kernel & Driver Requirements

1. **Driver:** NVIDIA 555+ open or proprietary kernel modules (required for Wayland explicit sync).
2. **Kernel parameters:** Ensure DRM KMS modesetting is enabled:
   ```text
   nvidia-drm.modeset=1 nvidia-drm.fbdev=1
   ```
   Verify after reboot:
   ```bash
   cat /sys/module/nvidia_drm/parameters/modeset   # should print Y
   ```
3. **Explicit sync:** Enabled automatically when the driver exposes DRM syncobj support.
4. **Hardware cursor fallback:** If a cursor buffer format/modifier is rejected by the NVIDIA DRM cursor plane, `leaf` automatically falls back to software cursor rendering.

### Common NVIDIA Issues

- **Black screen on TTY launch:** Check `/sys/module/nvidia_drm/parameters/modeset` and inspect `$XDG_RUNTIME_DIR/leaf.log` for DRM permission/device errors. Ensure your user has an active `logind`/`seatd` session.
- **Flickering or out-of-order frames in Chromium/Electron/Alacritty:** Verify you are on NVIDIA driver 555+ and that `wp_linux_drm_syncobj_manager_v1` is active in `$XDG_RUNTIME_DIR/leaf.log`.
- **Electron/Chromium apps launching under XWayland:** Pass `--ozone-platform=wayland` (or set `ELECTRON_OZONE_PLATFORM_HINT=auto`) for native Wayland + crisp fractional scaling.

---

## 5. Desktop Integration

### `xdg-desktop-portal` & Screen Sharing

`leaf` ships `/usr/share/xdg-desktop-portal/leaf-portals.conf`:

```ini
[preferred]
default=gtk
org.freedesktop.impl.portal.Screencast=wlr
org.freedesktop.impl.portal.Screenshot=wlr
```

Because `leaf` exports `XDG_CURRENT_DESKTOP=leaf`, `xdg-desktop-portal` automatically loads `leaf-portals.conf` and routes screen sharing/screenshots to `xdg-desktop-portal-wlr` (backed by `zwlr_screencopy_manager_v1`) and file pickers/settings to `xdg-desktop-portal-gtk`.

Make sure `xdg-desktop-portal`, `xdg-desktop-portal-wlr`, and `xdg-desktop-portal-gtk` are installed. If screen sharing fails in browsers, verify `pipewire` and `wireplumber` are running (`systemctl --user status pipewire wireplumber xdg-desktop-portal xdg-desktop-portal-wlr`).

### Polkit Authentication Agent

Launch a polkit agent either via `spawn-at-startup` in `config.kdl`:

```kdl
spawn-at-startup "/usr/libexec/hyprpolkitagent"
```

or as a `systemd --user` service bound to `leaf-session.target`. If your polkit agent opens as a tiled window instead of floating, add a `window-rule`:

```kdl
window-rule {
    match app-id="hyprpolkitagent"
    floating #true
}
```

### Optional `systemd --user` Session (`leaf-session.target`)

On non-headless startup, `leaf` exports the session environment and performs a best-effort, non-blocking `systemctl --user start --no-block leaf-session.target` (and stops it on clean exit). On non-systemd systems, this is silently skipped.

To run companion daemons (`waybar`, `mako`, `gammastep`, `hyprpolkitagent`) as user services instead of `spawn-at-startup`, add a drop-in or unit with:

```ini
[Unit]
PartOf=graphical-session.target
After=graphical-session.target

[Install]
WantedBy=leaf-session.target
```

Then enable it with `systemctl --user enable <service>`.

### Night-Light (`wlsunset` / `gammastep`)

`leaf` implements `zwlr_gamma_control_manager_v1` backed by DRM CRTC gamma LUTs:

```kdl
spawn-at-startup "wlsunset" "-l" "37.7" "-L" "-122.4"
// or:
spawn-at-startup "gammastep" "-l" "37.7:-122.4"
```

- Only one gamma controller may own a given output at a time (a second client receives `failed`).
- Active gamma LUTs are automatically re-applied after VT switches (`Ctrl+Alt+F1..F12`).
- Exiting `wlsunset`/`gammastep` cleanly restores the linear identity gamma ramp.

### VMs, Remote Desktop & Nested Compositors

`leaf` implements `zwp_keyboard_shortcuts_inhibit_v1`. When a focused client (such as `virt-manager`/QEMU, Moonlight, Parsec, a VNC viewer, or a nested Wayland compositor) requests keyboard shortcut inhibition:

- Compositor keybinds and `Mod4` quasi-mode are automatically bypassed so all keys go directly to the client.
- DRM VT switching (`Ctrl+Alt+F1..F12`) remains available for recovery.
- Locking the session (`ext-session-lock-v1`) always suspends inhibition until unlock.

### Multi-Layout Keyboards

Configure multiple XKB layouts in `config.kdl` and bind `switch-xkb-layout` (or use `leafctl`):

```kdl
input {
    keyboard {
        xkb-layout "us,de"
        xkb-options "caps:escape"
    }
}

binds {
    Mod4+Alt+Space { switch-xkb-layout "next" }
}
```

Inspect or switch layouts from the CLI or status bar scripts:

```bash
leafctl query inputs --json
leafctl input switch-layout next
leafctl input switch-layout 0
```

---

## 6. Collecting Logs & Reporting Bugs

`leaf` writes structured logs and panic traces to `$XDG_RUNTIME_DIR/leaf.log` (and stderr when launched interactively).

For verbose diagnostics when reproducing a bug:

```bash
RUST_LOG=leaf=debug leaf --backend drm
```

Helpful information to attach to a [GitHub bug report](https://github.com/jtdubs/leaf/issues/new/choose):
- `leaf --version` / `leafctl --version`
- GPU & driver version (`lspci -k | grep -A3 -E 'VGA|3D'`, `nvidia-smi` if NVIDIA)
- Output & input state: `leafctl query monitors --json` and `leafctl query inputs --json`
- Config validation output: `leafctl validate`
- Relevant excerpt from `$XDG_RUNTIME_DIR/leaf.log`
