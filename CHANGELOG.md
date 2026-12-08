# Changelog

All notable changes to `leaf` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0] - 2026-12-07

### Added
- **Pure BSP Tiling Engine (`leaf-core`)**: Alternating N-ary binary space partitioning tree, global workspace pool with monitors-as-viewports, preselection, persistent receptacles, monocle mode, floating layer, persistent Mark, sticky-depth tree navigation, scratchpad drawer, window urgency propagation, and declarative window rules.
- **Declarative KDL Config (`leaf-config`)**: `config.kdl` schema with `miette` diagnostics, atomic live reload, multi-file `include` directives (with `optional=#true`, cycle detection, and bounded include depth/size), built-in safe fallback configuration, per-device `libinput` configuration (`touchpad`, `pointer`, `trackpoint`, `tablet`, `device` rules), multi-finger `gestures`, output `mirror` and `allow-tearing`, and `xwayland { scale }` configuration.
- **IPC & CLI (`leaf-ipc`, `leafctl`)**: NDJSON Unix socket IPC server, zero-Smithay `leafctl` CLI (`validate`, `query`, `subscribe`, `scratchpad`, `output mirror`, `layout save`/`restore`, `input switch-layout`, `completions <bash|zsh|fish>`, `man`).
- **Smithay Wayland Compositor (`leaf`)**:
  - Nested `winit`, headless, and bare-metal DRM/GBM/udev/libseat backends with hybrid/multi-GPU rendering (`MultiRenderer` cross-GPU dmabuf import/copy, render-less secondary DRM/USB-C docks via `GbmFramebufferExporter`, per-surface `render_node.dev_id()` dmabuf feedback tranches, and GPU hotplug primary re-election).
  - NVIDIA explicit sync (`linux-drm-syncobj-v1`), fractional scaling (`wp-fractional-scale-v1` + `wp-viewporter`), hardware cursor planes, output mirroring/cloning (`OutputSurfaceRole::Mirror` with aspect-preserving letterboxing/pillarboxing), and VT switching.
  - Core & desktop ecosystem protocols: `wlr-layer-shell-v1`, `ext-session-lock-v1`, `zwlr-screencopy-manager-v1`, `zwlr-gamma-control-manager-v1`, `zwlr-foreign-toplevel-management-v1`, `ext-foreign-toplevel-list-v1`, `ext-workspace-v1` (with `Urgent` state), `zwp-keyboard-shortcuts-inhibit-v1` (with uninhibitable `Super+Shift+Escape` escape hatch), pointer constraints & relative pointer, idle notify/inhibit, `zwlr-data-control-v1` & `ext-data-control-v1`, primary selection, Drag-and-Drop drag-icon rendering, `wp-single-pixel-buffer-v1`, `wp-alpha-modifier-v1`, `xdg-foreign-v2`, `xdg-dialog-v1`, and `wp-security-context-v1` Flatpak sandbox global isolation.
  - Zero-copy GPU screen capture (`ext-image-copy-capture-v1`, `ext-output-image-capture-source-manager-v1`, `ext-foreign-toplevel-image-capture-source-manager-v1`, `zwlr-export-dmabuf-manager-v1`), gaming & frame pacing (`wp-fifo-v1`, `wp-commit-timing-v1`, opt-in `wp-tearing-control-v1`), IME (`zwp-text-input-v3` + `zwp-input-method-v2`), touch (`wl-touch`), touchpad gestures (`zwp-pointer-gestures-v1`), graphics tablets (`zwp-tablet-v2`), and virtual input (`zwp-virtual-keyboard-v1`, `zwlr-virtual-pointer-v1`).
  - Integrated XWayland support with crisp HiDPI scaling (`xwayland { scale "auto" | "integer" | "none" | <factor> }`, `XSettings`, off-thread `RESOURCE_MANAGER` sync), override-redirect tracking, clipboard/selection sync, and bidirectional Wayland ↔ XWayland DnD.
  - Session integration assets (`contrib/leaf.desktop`, `contrib/leaf-portals.conf`, `contrib/systemd/leaf-session.target`) and man pages (`leaf(1)`, `leafctl(1)`, `leaf-config(5)`).
- **CI, Packaging & Releases**: GitHub Actions CI (`ubuntu-24.04` with headless `wayland-client` and offscreen `llvmpipe` pixel-assertion tests), `cargo-deb` `.deb`, Arch AUR `PKGBUILD`, Nix `flake.nix`, Fedora Copr `leaf.spec`, and tag-triggered GitHub Releases.

### Fixed
- **Audit Hardening**: Hardened `leaf-core` split-divider bounds checks and modal state cleanup; fixed IPC subscriber `EPOLLHUP` cleanup and atomic keysym compilation on config reload; prevented stuck modifiers/grabs across VT switch, `winit` focus loss, and virtual-pointer disconnects; suppressed unlocked client custom cursor surfaces while session-locked; and improved DRM gamma ordering, persistent mirror render caching/damage gating, and multi-GPU capture routing.
