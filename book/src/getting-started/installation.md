# Installation

You can install `leaf` from a distro package, build it from source, or try it safely inside a nested window on your current desktop before switching sessions.

---

## Debian / Ubuntu (`.deb` Package)

Download the latest `.deb` from [GitHub Releases](https://github.com/jtdubs/leaf/releases) and install it via `apt` (so runtime shared-library dependencies are resolved automatically):

```bash
sudo apt install ./leaf_<version>-1_amd64.deb
```

The package installs:
- `/usr/bin/leaf` and `/usr/bin/leafctl`
- `/usr/share/wayland-sessions/leaf.desktop` (display manager entry)
- `/usr/share/xdg-desktop-portal/leaf-portals.conf` (portal routing)
- `/usr/lib/systemd/user/leaf-session.target` (optional `systemd --user` target)
- `/etc/leaf/config.kdl` (system-wide starter config)
- Shell completions for `bash`, `zsh`, and `fish`
- Man pages: `leaf(1)`, `leafctl(1)`, and `leaf-config(5)`

Recommended companion packages:

```bash
sudo apt install xwayland xdg-desktop-portal-wlr xdg-desktop-portal-gtk
```

---

## Arch Linux, Nix, and Fedora

- **Arch Linux (AUR):** Build and install from `packaging/aur/PKGBUILD`:
  ```bash
  cd packaging/aur && makepkg -si
  ```
- **Nix / NixOS:** Build, enter a dev shell, or enable the NixOS module via `flake.nix`:
  ```bash
  nix build       # builds leaf + leafctl + session files + completions + man pages
  nix develop     # dev shell with Rust toolchain and native Wayland/DRM deps
  ```
  On NixOS, import `inputs.leaf.nixosModules.default` and set `programs.leaf.enable = true;` to automatically install `leaf` + `leafctl`, register `leaf.desktop` and `leaf-session.target`, link `xdg-desktop-portal` routing (`wlr` + `gtk`), and enable XWayland.
- **Fedora (Copr / RPM):** Build from `packaging/fedora/leaf.spec` via `rpmbuild` or Copr.

---

## Build and Install from Source

### Prerequisites

- **Rust 1.100+** (edition 2024)
- Native Smithay build libraries (Debian/Ubuntu package names):
  ```bash
  sudo apt install \
    libwayland-dev libxkbcommon-dev libudev-dev libinput-dev \
    libseat-dev libgbm-dev libdrm-dev libegl-dev libgles2-mesa-dev \
    libgl1-mesa-dri pkg-config xwayland
  ```
- Optional: [`just`](https://github.com/casey/just) for build/install recipes

### Install

```bash
git clone https://github.com/jtdubs/leaf.git
cd leaf
just install
```

`just install` builds release binaries and installs `leaf`, `leafctl`, session files, `/etc/leaf/config.kdl`, shell completions, and man pages (`PREFIX` defaults to `/usr/local`; `DESTDIR` is supported for staging).

---

## Try `leaf` Nested (No Logout Required)

If `WAYLAND_DISPLAY` or `DISPLAY` is already set, `leaf` automatically starts inside a nested `winit` window. Pass `--nested-mod alt` so your host compositor doesn’t intercept <kbd>Mod4</kbd>:

```bash
cargo run --bin leaf -- --config contrib/config.kdl --nested-mod alt
# or:
just run-nested
```

<div class="callout callout-tip">
<strong>Tip:</strong> Running nested with <code>--nested-mod alt</code> is the easiest way to follow along with the <a href="../tutorial/01-quasi-mode.html">Interaction Model Tutorial</a>—just substitute <kbd>Alt</kbd> wherever the tutorial says <kbd>Mod4</kbd>.
</div>
