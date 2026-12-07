# leaf

[![CI](https://github.com/jtdubs/leaf/actions/workflows/ci.yml/badge.svg)](https://github.com/jtdubs/leaf/actions/workflows/ci.yml)
[![License: MIT-0](https://img.shields.io/badge/license-MIT--0-blue.svg)](LICENSE)
[![Release](https://img.shields.io/github/v/release/jtdubs/leaf?include_prereleases)](https://github.com/jtdubs/leaf/releases)
[![Rust 1.85+](https://img.shields.io/badge/rust-1.85%2B-orange.svg)](Cargo.toml)

**A selection-first, modal Wayland tiling compositor written in Rust on [Smithay](https://github.com/Smithay/smithay).**

`leaf` combines the spatial clarity of `bspwm`, the noun → verb tree-editing ergonomics of modal editors like Vim and Kakoune, and the declarative KDL configuration of modern Wayland compositors—built around a **canonical alternating N-ary tiling tree**, a **global workspace pool**, and a **`Mod4` quasi-mode** that scales smoothly from single-keystroke chords to modifier-free layout surgery.

[Why `leaf`?](#why-leaf) · [Interaction Model](#the-interaction-model) · [Default Keymap](#default-keymap) · [Config & `leafctl`](#configuration--leafctl) · [Status](#current-status-supported-vs-missing) · [Getting Started](#getting-started) · [Development](#architecture--development)

> **Status:** Daily-driver ready for native Wayland and XWayland sessions (tested on NVIDIA RTX 4070 Ti 4K desktops and HiDPI fractional-scale laptops). See [docs/roadmap.md](docs/roadmap.md) for completed phases and future milestones.

<!--
## Preview

TODO: Add screenshots / short recordings showcasing:
- Layout mode with always-visible borders & receptacles
- Visual slice selection (`TiledSlice`) + persistent Mark
- Resize edge highlight & unified mouse drop preview
-->

---

## Why `leaf`?

Most tiling window managers force an awkward tradeoff:

- **Static / automatic tilers** keep ergonomics simple, but fight you whenever you want a non-standard split or want to reorganize a subtree.
- **Manual BSP tilers** (`bspwm`) give you expressive trees and receptacles, but leak binary-tree associativity quirks (splitting twice horizontally creates nested binary splits instead of an even 3-column strip) and rely on sprawling `Mod4+Ctrl+Alt+Shift` modifier chords.
- **Purely modal tilers** eliminate modifier gymnastics, but add a mode-switch tax to the 90% of actions that should just be a quick chord.

`leaf` takes a different approach:

1. **Canonical Alternating N-ary Split Tree** — Same-axis splits automatically normalize into flat N-ary strips (splitting a 2-column strip horizontally yields an even 3-column strip `[33%, 33%, 33%]`, never a lopsided `[50%, [25%, 25%]]`). At the same time, you can select any internal `Split` *or* any contiguous sibling slice (`[B, C]` out of `[A, B, C, D]`) and split, wrap, rotate, equalize, swap, or move it as a single unit.
2. **Quasi-Mode + Latched Layout Mode** — Holding `Mod4` temporarily enters **Layout mode** (quasi-mode). Tap one key and release for instant chords (`Mod4+l`, `Mod4+1`, `Mod4+x`), or keep `Mod4` held across a multi-step sequence. Want to reorganize without holding a modifier? Press `Esc` while holding `Mod4` to **latch** Layout mode, preserving your current selection, tree depth, submode, and mark.
3. **Selection-First, Noun → Verb Grammar** — Instead of memorizing dozens of single-purpose commands, you navigate and select a target (a leaf, a subtree, or a contiguous slice), optionally drop a persistent **Mark** (`Space`), open **Receptacles** (`i`/`a`/`O`/`o`) as empty structural slots, and apply orthogonal verbs (`s` swap, `m` move, `/` rotate, `=` equalize). The mouse speaks the exact same grammar.
4. **Monitors as Viewports over a Global Workspace Pool** — Workspaces live in a global pool rather than being pinned to monitors. Summoning a workspace currently visible on another monitor cleanly swaps viewports; closing a laptop lid detaches the viewport while keeping every workspace and window intact.
5. **Pure Core, Tiny CLI, Modern Wayland + XWayland** — The entire tiling/workspace state machine lives in a 100% pure, property-tested crate (`leaf-core`) decoupled from Wayland/Smithay. `leafctl` is a lightweight zero-Smithay CLI for live queries, tree commands, event streaming, layout save/restore, and offline config validation. On the compositor side: native `ext-workspace-v1` (zero-script Waybar), integrated XWayland (`xwayland_shell_v1` with override-redirect tracking, clipboard/primary selection sync, and crash respawn), explicit sync (`wp_linux_drm_syncobj_manager_v1`) for NVIDIA, edge-rounded fractional scaling (`1.5x`/`2x`) with zero 1px seams, and crash-safe `ext-session-lock-v1`.

---

## The Interaction Model

### Quasi-Mode + Latched Layout Mode

```mermaid
flowchart LR
    Passthrough["Passthrough (default)"]
    Quasi["Quasi-Layout (Mod4 held)"]
    Latched["Latched Layout (modifier-free)"]
    Submode["Visual / Resize Submode"]

    Passthrough -- "hold Mod4" --> Quasi
    Quasi -- "release Mod4" --> Passthrough
    Quasi -- "press Esc (latch)" --> Latched
    Latched -- "press Esc" --> Passthrough
    Latched -- "v/V or z/Z" --> Submode
    Submode -- "press Esc" --> Latched
```

- **Passthrough (default):** All keyboard and mouse input goes straight to Wayland clients.
- **Quasi-Layout (hold `Mod4`):** Enters Layout mode while `Mod4` is held. Releasing `Mod4` returns to Passthrough, collapsing any elevated subtree/slice selection back to its most-recently-used leaf while **keeping any `Mark` intact**.
- **Latched Layout (`Mod4+Esc`):** Persistent, modifier-free Layout mode. `Esc` steps back out one level (`Visual`/`Resize` → `Layout` → `Passthrough`).

### Core Concepts

- **Cursor (`focused_target`):** Your active selection—a single window, an empty **Receptacle**, an internal `Split`, a contiguous `TiledSlice`, or a floating window.
- **Sticky-Depth Tree Navigation (`u` / `d` + `h/j/k/l`):** Pressing `u` steps up to the parent `Split` and remembers your tree depth, keeping directional navigation symmetric (`V[A, B]` → right → `C` → left → `V[A, B]`). Pressing `d` steps back down toward the most recently used descendant.
- **Visual Mode (`v` / `V`):** Anchors the current selection and lets you extend/contract a contiguous sibling slice along `parent.axis`—every selection is guaranteed to be a valid structural unit.
- **Persistent Mark (`Space`):** Marks the current selection (node or slice) with a high-contrast border that persists across mode exits and workspace switches. Binary verbs (`s` swap, `m` move) consume the mark when executed.
- **Receptacles (`i` / `a` / `O` / `o`):** Opens a focused empty slot west, east, north, or south of your current selection. Launching an app (`Return`, `r`) fills the focused receptacle in place; pressing `m` moves your marked window/subtree into it.
- **Resize Mode (`z` / `Z`):** Select which edge of the active node to grab (`h/j/k/l`) and push that edge in the literal direction of the key (`H/J/K/L`).

#### Example Workflows

- **Open a terminal below the current window:** Hold `Mod4`, tap `o` (open south receptacle), tap `Return` (spawn terminal into it), release `Mod4`.
- **Move window `A` above windows `[B, C]` in a 4-column strip `H[A, B, C, D]`:** Starting on `A`, enter Layout mode and press:
  `Space` (mark `A`) → `l` (move to `B`) → `v` (Visual) → `l` (select `[B, C]`) → `O` (open receptacle north of `[B, C]`) → `m` (move `A` into the receptacle).
  Result: `H[ V[A, H[B, C]], D ]`.

### Visual Legibility

Modal tree editing only works when state is unmistakable at a glance:

- **Always-visible mode borders:** Distinct accent borders for Layout, Visual, and Resize modes—plus visible unfocused window/receptacle outlines—appear automatically even if `smart-borders` or `border-width 0` hides borders during Passthrough.
- **Elevated selection & receptacles:** Selected internal `Split`s, `TiledSlice`s, and focused receptacles render a clear bounding outline/tint.
- **Persistent Mark:** Highlighted with a dedicated `mark-border` color that stays visible in Passthrough until consumed or toggled off.
- **Active resize edge:** Bright highlight along the currently selected edge/divider in Resize mode.

### Unified Mouse Vocabulary

Every mouse gesture works identically whether **`Mod4` is held (Quasi-Layout)** or **Latched Layout mode** is active (no modifier needed):

| Gesture | Behavior |
| :--- | :--- |
| **Left-click** | Select clicked leaf |
| **Scroll wheel** | Step `u` (scroll up) / `d` (scroll down) through the tiling tree |
| **Middle-click** | Toggle `Mark` (`Space`) on clicked leaf |
| **Left-drag** | Reposition or swap node with live commit-on-drop zone preview |
| **`Shift` + Left-drag** | Marquee range select — snaps live to the minimal covering `Split` / `TiledSlice` (LCA) of intersected leaves |
| **Right-drag** | Direct split-divider resize (tiled) or window resize (floating) |

*(For the complete interaction specification, see [docs/interaction-model.md](docs/interaction-model.md).)*

---

## Default Keymap

The starter configuration ([`contrib/config.kdl`](contrib/config.kdl)) wires up the full interaction model below. Every binding is declarative and fully customizable in `~/.config/leaf/config.kdl`.

### Layout / Quasi-Layout Mode (`Mod4` held, or latched via `Mod4+Esc`)

| Group | Key(s) | Action |
| :--- | :--- | :--- |
| **Navigate** | `h` `j` `k` `l` / Arrow keys | Directional focus (geometric at leaf level; sticky-depth when elevated) |
| | `u` / `d` | Focus parent `Split` / focus MRU child |
| | `Tab` | Focus most recently used window |
| **Swap** | `H` `J` `K` `L` / `Shift`+Arrows | Swap active selection with neighbor in direction |
| **Select & Mark** | `v` / `V` | Enter **Visual** mode (slice selection) |
| | `Space` | Toggle persistent `Mark` on current selection |
| **Open Splits** | `i` / `a` / `O` / `o` | Open focused receptacle West / East / North / South |
| **Structure** | `s` | Swap cursor ↔ mark (cross-workspace, consumes mark) |
| | `m` | Move mark into focused receptacle (consumes mark) |
| | `/` | Rotate 90° (`Horizontal ↔ Vertical`) |
| | `=` | Equalize / balance weights |
| **Resize** | `z` / `Z` | Enter **Resize** mode |
| **Window & Layer** | `x` | Close focused window or delete receptacle (no-op on `Split`/`Slice` for safety) |
| | `f` | Toggle Monocle layout on workspace |
| | `F11` | Toggle compositor fullscreen (bare `F11` in Passthrough goes to the app) |
| | `t` / `T` | Toggle focus between tiled & floating / toggle floating on window |
| **Workspaces** | `1`..`9`, `0` | Focus workspace `1`..`10` (swaps if viewed on another monitor) |
| | `Shift+1`..`9`, `Shift+0` | Move focused window to workspace `1`..`10` |
| **Launch & Session** | `Return` | Spawn terminal (`alacritty`) |
| | `r` / `R` | App launcher (`tofi-drun`) / command runner (`tofi-run`) |
| | `Shift+c` | Atomically reload `config.kdl` |
| | `Ctrl+Shift+l` | Lock session (`swaylock`) |
| | `Shift+q` | Exit `leaf` |
| **Mode** | `Esc` | Latch Layout (from Quasi-Layout) / exit to Passthrough (from Latched Layout) |

### Visual Mode (`v` / `V`)

| Key(s) | Action |
| :--- | :--- |
| `h` `j` `k` `l` | Extend / contract contiguous `TiledSlice` along `parent.axis` |
| `Space` | Toggle mark on selected slice |
| `i` / `a` / `O` / `o` | Open receptacle W / E / N / S around selected slice |
| `s`, `/`, `=` | Swap with mark / rotate 90° / equalize slice weights |
| `Esc` | Return to Layout mode |

### Resize Mode (`z` / `Z`)

| Key(s) | Action |
| :--- | :--- |
| `h` `j` `k` `l` | Select West / South / North / East edge of focused node |
| `H` `J` `K` `L` | Push selected edge left / down / up / right (40px steps) |
| `Esc` | Return to Layout mode |

### Passthrough / Locked-Screen Bindings

Media (`XF86Audio*`), brightness (`XF86MonBrightness*`), and screenshot (`Mod4+Print`) bindings live in the top-level `binds` block with `allow-when-locked=#true` so they work in Passthrough and while locked.

---

## Configuration & `leafctl`

`leaf` is configured declaratively in **`~/.config/leaf/config.kdl`** using [KDL](https://kdl.dev/). Config reloads are **atomic**—syntax and semantic validation run to completion before touching live state, with rich [`miette`](https://github.com/zkat/miette) diagnostics on errors.

```kdl
general {
    quasi-modifier "Mod4"
    quasi-mode "layout"
    floating-modifier "Mod4"
    automatic-scheme "longest-side"
    smart-borders #true
    smart-gaps #true
    background "#161920"
}

output "eDP-1" {
    mode "2256x1504@59.999"
    position x=1920 y=0
    scale 1.5
}

switches {
    lid-close { output-disable "eDP-1" }
    lid-open  { output-enable  "eDP-1" }
}

window-rule {
    match window-type="dialog"
    floating #true
}
```

### `leafctl` CLI & IPC

`leafctl` talks to `leaf` over a newline-delimited JSON Unix socket (`$LEAF_SOCKET`) and never links GPU/DRM/Wayland libraries:

```bash
# Offline config validation (works in CI or before reloading)
leafctl validate --config ~/.config/leaf/config.kdl

# Live queries (human-readable by default, --json for scripts)
leafctl query monitors
leafctl query workspaces --json
leafctl query tree

# Tree, workspace, and ephemeral one-shot rule control
leafctl node open-receptacle south
leafctl rule add --one-shot --app-id "alacritty" --floating --size 900x600

# Save and restore entire workspace layouts (with or without apps)
leafctl layout save --all --with-apps > layout.json
leafctl layout restore --file layout.json --spawn --replace

# Stream NDJSON events (workspace, focus, window, monitor, mode)
leafctl subscribe workspace focus mode
```

See [docs/config-and-ipc.md](docs/config-and-ipc.md) for the full KDL schema and `leafctl` reference.

---

## Current Status (Supported vs. Missing)

`leaf` is a daily-driver Wayland tiling compositor for desktop (including NVIDIA & multi-GPU) and HiDPI laptop setups. The matrix below summarizes what works today versus what is planned for future phases (see [docs/roadmap.md](docs/roadmap.md)):

| Area | Supported Today | Planned / Missing |
| :--- | :--- | :--- |
| **Backends & Hardware** | Native TTY (`drm`/`gbm`/`udev`/`libseat`/`libinput`), **multi-GPU / hybrid rendering** (`MultiRenderer` cross-GPU dmabuf import/copy, render-less secondary DRM/USB-C docks via `GbmFramebufferExporter`, per-surface `render_node.dev_id()` dmabuf feedback tranches, GPU hotplug & primary re-election), NVIDIA explicit sync (`wp_linux_drm_syncobj_manager_v1`), HiDPI fractional scaling (`1.5x`/`2x`, edge-rounded, zero seams), per-output page-flip scheduling, VRR, hardware cursor w/ software fallback, output mirroring/cloning (`output { mirror }`, `leafctl output mirror`), nested `winit`, headless test backend | HDR / 10-bit+ scanout (`wp_color_management_v1`), VR DRM leasing (`wp_drm_lease_v1`) (Phase 8) |
| **Core & Desktop Protocols** | `xdg-shell`, `xdg-decoration`, `xdg_foreign_v2`, `xdg_dialog_v1`, `zwp_linux_dmabuf_v1`, `wp_fractional_scale_v1`, `wp_viewporter`, `wp_single_pixel_buffer_v1`, `wp_alpha_modifier_v1`, `wp_security_context_v1` (Flatpak sandbox global isolation), `wp_cursor_shape_manager_v1`, `zwlr_layer_shell_v1`, `ext_session_lock_manager_v1`, `ext_workspace_manager_v1` (including `Urgent` state), `zxdg_output_manager_v1`, `zwlr_output_manager_v1`, `zwlr_output_power_manager_v1`, `zwlr_screencopy_manager_v1`, **zero-copy GPU capture** (`ext_image_copy_capture_v1`, `ext_output_image_capture_source_manager_v1`, `ext_foreign_toplevel_image_capture_source_manager_v1`, `zwlr_export_dmabuf_manager_v1`), **gaming & frame pacing** (`wp_fifo_v1`, `wp_commit_timing_v1`, `wp_tearing_control_v1` opt-in protocol & fullscreen gating; DRM `PAGE_FLIP_ASYNC` submission pending upstream Smithay support), `zwlr_data_control_manager_v1`, `ext_data_control_v1`, `zwp_primary_selection_v1`, `xdg_activation_v1` (verified focus + unverified urgency), `zwp_idle_inhibit_v1`, `ext_idle_notifier_v1`, `zwp_pointer_constraints_v1`, `zwp_relative_pointer_manager_v1`, `zwp_keyboard_shortcuts_inhibit_v1`, `zwlr_gamma_control_manager_v1`, `zwlr_foreign_toplevel_management_v1`, `ext_foreign_toplevel_list_v1`, DnD drag-icon rendering | HDR / `wp_color_management_v1`, `wp_drm_lease_v1`, Wayland accessibility (Phase 8) |
| **Input & XKB** | Per-device `libinput` configuration (`touchpad`, `pointer`, `trackpoint`, `tablet`, `device` name/type rules, `scroll-factor`, `click-method`, `tap-button-map`, `drag`/`drag-lock`, `dwt`, `disable-while-trackpointing`), multi-layout XKB switching (`switch-xkb-layout`, `leafctl input switch-layout`, `leafctl query inputs`), lid switch bindings, IME (`zwp_text_input_v3` + `zwp_input_method_v2` with popup placement & lock-screen isolation), touchscreen (`wl_touch`), touchpad gestures (`zwp_pointer_gestures_v1` + configurable `gestures { swipe ... }` bindings), graphics tablets (`zwp_tablet_v2` / `zwp_tablet_tool_v2`), **virtual input** (`zwp_virtual_keyboard_v1`, `zwlr_virtual_pointer_v1` for `wayvnc`/`wtype`/`espanso`/`deskflow` with sandbox isolation & IME grab bypass) | Tablet pad rings/strips/express-keys (`zwp_tablet_pad_v2`, deferred pending upstream Smithay support) |
| **XWayland** | Integrated `xwayland_shell_v1` + `X11Wm`, **crisp HiDPI XWayland scaling** (`xwayland { scale "auto" \| "integer" \| "none" \| <factor> }`, `client_scale`, `XSettings` `Xft/DPI` & `Gdk/WindowScalingFactor`, off-thread `RESOURCE_MANAGER` sync, RandR primary output), override-redirect popups, X11 window rules (`class`, `instance`, `role`, `window-type`, `is-xwayland`), `WM_HINTS` urgency, bidirectional clipboard/primary selection sync, Wayland ↔ XWayland DnD, automatic crash respawn | — |
| **Config, IPC & Packaging** | Declarative KDL config with `include` directives, atomic reload with `miette` diagnostics, safe built-in fallback config, scratchpad drawer & urgency hints (`urgent-border`), `leafctl` CLI/IPC (`query`, `node`, `workspace`, `scratchpad`, `monitor`, `output mirror`, `input`, `rule`, `layout save/restore`, `subscribe`, `validate`, `completions`, `man`), **man pages** (`leaf(1)`, `leafctl(1)`, `leaf-config(5)`), Debian/Ubuntu `.deb`, **Arch AUR `PKGBUILD`**, **Nix `flake.nix`**, **Fedora Copr `leaf.spec`**, `leaf-portals.conf`, `leaf-session.target` | — |

---

## Getting Started

For a full walkthrough covering NVIDIA explicit sync, `xdg-desktop-portal`, polkit, `systemd --user` services, night-light (`wlsunset`/`gammastep`), and VM shortcut inhibition, see **[docs/getting-started.md](docs/getting-started.md)**.

### Option 1: Distro Packages (`.deb`, AUR, Nix, Fedora Copr)

- **Debian / Ubuntu:** Download the latest `.deb` from [GitHub Releases](https://github.com/jtdubs/leaf/releases) and install via `sudo apt install ./leaf_<version>-1_amd64.deb`.
- **Arch Linux (AUR):** Build from [`packaging/aur/PKGBUILD`](packaging/aur/PKGBUILD) (`makepkg -si`).
- **Nix / NixOS:** Build or run directly from [`flake.nix`](flake.nix) (`nix build` / `nix develop`).
- **Fedora (Copr / RPM):** Build from [`packaging/fedora/leaf.spec`](packaging/fedora/leaf.spec) (`rpmbuild` / Copr).

### Option 2: Build and Install from Source

Requires **Rust 1.85+** (edition 2024), Smithay native libraries (`libwayland`, `libxkbcommon`, `libudev`, `libinput`, `libseat`, `libgbm`, `libdrm`, `libegl`, `libglesv2`, `pkg-config`), and optionally [`just`](https://github.com/casey/just):

```bash
just install
```

This builds release binaries and installs (respecting `PREFIX`, default `/usr/local`, and `DESTDIR`):
- `${PREFIX}/bin/leaf` and `${PREFIX}/bin/leafctl`
- `/usr/share/wayland-sessions/leaf.desktop`
- `/usr/share/xdg-desktop-portal/leaf-portals.conf`
- `/usr/lib/systemd/user/leaf-session.target`
- `/etc/leaf/config.kdl`
- Shell completions for `bash`, `zsh`, and `fish` (also available via `leafctl completions <bash|zsh|fish>`)
- Man pages `leaf(1)`, `leafctl(1)`, and `leaf-config(5)` (also generated via `just manpages`, `leaf --generate-man <dir>`, `leafctl man <dir>`)

### Configuration & Safe First Boot

When `--config` is omitted, `leaf` loads `$XDG_CONFIG_HOME/leaf/config.kdl` → `/etc/leaf/config.kdl` → a **built-in safe fallback config** (terminal, navigation, close window, workspaces `1`..`10`, reload, exit), so booting from a display manager without pre-writing a config never traps you on a blank screen.

```bash
mkdir -p ~/.config/leaf
cp /etc/leaf/config.kdl ~/.config/leaf/config.kdl   # or contrib/config.kdl
leafctl validate                                    # offline syntax & semantic check
```

Split large configs across files with top-level `include "outputs.kdl"` or `include "local.kdl" optional=#true` directives—validated atomically on `leafctl reload`.

### Try `leaf` Nested (Inside Your Current Session)

When `WAYLAND_DISPLAY` or `DISPLAY` is set, `leaf` automatically starts in a nested `winit` window. Pass `--nested-mod alt` so your host compositor doesn't intercept `Mod4`:

```bash
cargo run --bin leaf -- --config contrib/config.kdl --nested-mod alt
# or:
just run-nested
```

### Companion Tools & Ecosystem

- **Waybar (>= 0.12):** Native `ext/workspaces` module and `wlr/taskbar` (via `zwlr_foreign_toplevel_management_v1`), plus an optional mode/monocle badge script in [contrib/waybar/README.md](contrib/waybar/README.md).
- **Launchers, Switchers, Lock, Screenshots, Notifications:** Tested with `tofi`, `rofi`/`wofi`, `swaylock`, `swaybg`, `grim`/`slurp`/`farge`, `mako`, `wob`, `wl-clipboard`, and `xdg-desktop-portal-wlr` (routed via `contrib/leaf-portals.conf`).
- **Night-Light & VMs:** `wlsunset`/`gammastep` (`zwlr_gamma_control_manager_v1`) and `virt-manager`/QEMU/Moonlight (`zwp_keyboard_shortcuts_inhibit_v1`).

---

## Architecture & Development

`leaf` is organized as a five-crate Cargo workspace with a strict boundary between pure domain logic and the Smithay Wayland shell:

```text
crates/
├── leaf-core/    # 100% pure Rust state machine (N-ary tree, workspaces, focus, rules, layout)
├── leaf-ipc/     # Pure NDJSON protocol types and ShellAction wrapper
├── leaf-config/  # Pure KDL parser, schema, and miette semantic validator
├── leafctl/      # Zero-Smithay CLI client + offline `validate` + shell `completions`
└── leaf/         # Smithay compositor (winit, DRM/GBM/udev/libinput, GLES, Wayland protocols)
```

Run the full check suite (formatting, clippy, unit tests, `proptest` invariants, headless `wayland-client` integration tests, and offscreen GLES pixel-assertion render tests):

```bash
just presubmit
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for contributor guidelines and PR expectations.

### Further Reading

- [docs/getting-started.md](docs/getting-started.md) — Installation, NVIDIA explicit sync, portals, polkit, `leaf-session.target`, night-light, VMs, and troubleshooting
- [docs/interaction-model.md](docs/interaction-model.md) — Quasi-mode, latched Layout/Visual/Resize modes, sticky-depth nav, and mouse vocabulary
- [docs/bsp-model.md](docs/bsp-model.md) — Canonical alternating N-ary tree, global workspace pool, layers, and property-tested invariants
- [docs/config-and-ipc.md](docs/config-and-ipc.md) — KDL schema, `include`, atomic reload, `leafctl` CLI, and NDJSON IPC
- [docs/architecture.md](docs/architecture.md) — Crate boundaries, async `configure`/`commit` lifecycle, NVIDIA explicit sync, fractional scaling, and session-lock security
- [docs/releasing.md](docs/releasing.md) — Local `.deb` builds and tag-driven GitHub Releases
- [docs/roadmap.md](docs/roadmap.md) — Completed phases and upcoming milestones

---

## License

[MIT-0 (MIT No Attribution)](LICENSE)
