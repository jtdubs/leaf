# Changelog

All notable changes to `leaf` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- **Pure BSP Tiling Engine (`leaf-core`)**: Alternating N-ary binary space partitioning tree, global workspace pool with monitors-as-viewports, preselection, persistent receptacles, monocle mode, floating layer, persistent Mark, sticky-depth tree navigation, and declarative window rules.
- **Declarative KDL Config (`leaf-config`)**: `config.kdl` schema with `miette` diagnostics, atomic live reload, multi-file `include` directives (with `optional=#true` and cycle detection), built-in safe fallback configuration, and per-device `libinput` configuration (`touchpad`, `pointer`, `trackpoint`, `device` rules).
- **IPC & CLI (`leaf-ipc`, `leafctl`)**: NDJSON Unix socket IPC server, zero-Smithay `leafctl` CLI (`validate`, `query`, `subscribe`, `layout save`/`restore`, `input switch-layout`, `completions <bash|zsh|fish>`).
- **Smithay Wayland Compositor (`leaf`)**:
  - Nested `winit`, headless, and bare-metal DRM/GBM/udev/libseat backends.
  - NVIDIA explicit sync (`linux-drm-syncobj-v1`), fractional scaling (`wp-fractional-scale-v1` + `wp-viewporter`), hardware cursor planes, and VT switching.
  - Layer shell (`wlr-layer-shell-v1`), session lock (`ext-session-lock-v1`), screencopy (`zwlr-screencopy-manager-v1`), gamma control (`zwlr-gamma-control-manager-v1`), foreign toplevel protocols (`zwlr-foreign-toplevel-management-v1` and `ext-foreign-toplevel-list-v1`), keyboard shortcuts inhibition (`zwp-keyboard-shortcuts-inhibit-v1`), pointer constraints & relative pointer, idle notify/inhibit, data control, primary selection, and Drag-and-Drop drag-icon rendering.
  - XWayland support with WM integration, clipboard/selection sync, and bidirectional Wayland ↔ XWayland DnD.
  - Session integration assets (`contrib/leaf.desktop`, `contrib/leaf-portals.conf`, `contrib/systemd/leaf-session.target`).
- **CI, Packaging & Releases**: GitHub Actions CI (`ubuntu-24.04` with headless `wayland-client` and offscreen `llvmpipe` pixel-assertion tests), `cargo-deb` `.deb` packaging, and tag-triggered GitHub Releases.
