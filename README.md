# leaf

[![CI](https://github.com/jtdubs/leaf/actions/workflows/ci.yml/badge.svg)](https://github.com/jtdubs/leaf/actions/workflows/ci.yml)
[![Docs](https://img.shields.io/badge/docs-GitHub%20Pages-81A1C1.svg)](https://jtdubs.github.io/leaf/)
[![License: MIT-0](https://img.shields.io/badge/license-MIT--0-blue.svg)](LICENSE)
[![Release](https://img.shields.io/github/v/release/jtdubs/leaf?include_prereleases)](https://github.com/jtdubs/leaf/releases)
[![Rust 1.85+](https://img.shields.io/badge/rust-1.85%2B-orange.svg)](Cargo.toml)

**A selection-first, modal Wayland tiling compositor written in Rust on [Smithay](https://github.com/Smithay/smithay).**

`leaf` combines the spatial clarity of `bspwm`, the **noun → verb** tree-editing ergonomics of modal editors like Vim and Kakoune, and declarative [KDL](https://kdl.dev/) configuration—built around a **canonical alternating N-ary tiling tree**, a **global workspace pool**, and a **`Mod4` quasi-mode** that scales smoothly from single-keystroke chords to modifier-free layout surgery.

**[Read the Documentation & Step-by-Step Tutorial →](https://jtdubs.github.io/leaf/)**

> **Status:** Daily-driver ready for native Wayland and XWayland sessions (tested on NVIDIA RTX 4070 Ti 4K desktops and HiDPI fractional-scale laptops). See the [Protocol & Hardware Matrix](https://jtdubs.github.io/leaf/reference/protocols.html) and [docs/roadmap.md](docs/roadmap.md).

<!--
Hero preview clip: once uploaded to the rolling `docs-media` release or GitHub attachment,
embed the README highlight clip / preview image here.
-->

---

## Why `leaf`?

- **Canonical Alternating N-ary Tree** — Same-axis splits automatically normalize into even N-ary strips (`[33%, 33%, 33%]`, never lopsided nested binary splits), while letting you target any internal split *or* contiguous sibling slice (`[B, C]` out of `[A, B, C, D]`) as a single unit.
- **Quasi-Mode + Latched Layout Mode** — Hold `Mod4` for instant single-keystroke chords (`Mod4+l`, `Mod4+1`, `Mod4+x`) or multi-step chains; tap `Mod4+Esc` to **latch** Layout mode and reorganize completely modifier-free.
- **Selection-First, Noun → Verb Grammar** — Select a leaf, subtree (`u`/`d`), or sibling slice (`v`), drop a persistent **Mark** (`Space`), open **Receptacles** (`i`/`a`/`O`/`o`), and apply orthogonal verbs (`s` swap, `m` move, `/` rotate, `=` equalize). The mouse speaks the exact same grammar.
- **Monitors as Viewports** — Workspaces live in a global pool. Summoning a workspace shown on another monitor cleanly swaps viewports; unplugging a display or closing a laptop lid never loses windows.
- **Pure Core, Tiny CLI, Modern Wayland + XWayland** — All tiling and workspace logic lives in 100% pure, property-tested Rust (`leaf-core`). `leafctl` is a zero-Smithay CLI for queries, scripting, layout save/restore, and offline config validation. Includes NVIDIA explicit sync, multi-GPU rendering, zero-seam fractional scaling, native `ext-workspace-v1` (Waybar), and HiDPI XWayland.

---

## Quick Start

### Install

- **Debian / Ubuntu:** Download the latest `.deb` from [GitHub Releases](https://github.com/jtdubs/leaf/releases) and run `sudo apt install ./leaf_<version>-1_amd64.deb`.
- **Arch Linux / Nix / Fedora:** See [`packaging/aur/PKGBUILD`](packaging/aur/PKGBUILD), [`flake.nix`](flake.nix), and [`packaging/fedora/leaf.spec`](packaging/fedora/leaf.spec).
- **From Source:** Requires Rust 1.85+ and Smithay native libraries; install with `just install`.

### Try It Nested (No Logout Required)

Run `leaf` inside a nested window on your current desktop (using `Alt` as the quasi-modifier so your host WM doesn't intercept `Mod4`):

```bash
just run-nested
# or:
cargo run --bin leaf -- --config contrib/config.kdl --nested-mod alt
```

Then follow along with the **[Interaction Model Tutorial](https://jtdubs.github.io/leaf/tutorial/01-quasi-mode.html)**.

---

## Documentation

### User Guide (GitHub Pages)
- **[Interactive Tutorial](https://jtdubs.github.io/leaf/tutorial/01-quasi-mode.html)** — Step-by-step walkthrough of Quasi-Mode, Receptacles, Visual slices, Mark/Move/Swap, Resize, and Mouse gestures
- **[Installation & Setup](https://jtdubs.github.io/leaf/getting-started/installation.html)** — Packages, source builds, NVIDIA explicit sync, portals, Waybar, and troubleshooting
- **[Keymap Cheat Sheet](https://jtdubs.github.io/leaf/reference/keymap.html)** · **[`config.kdl` Reference](https://jtdubs.github.io/leaf/reference/configuration.html)** · **[`leafctl` CLI & IPC](https://jtdubs.github.io/leaf/reference/leafctl.html)** · **[Protocol Matrix](https://jtdubs.github.io/leaf/reference/protocols.html)**

### Architecture & Contributing (`docs/`)
`leaf` is a five-crate Cargo workspace separating pure domain logic (`leaf-core`, `leaf-ipc`, `leaf-config`, `leafctl`) from the Smithay compositor (`leaf`).

```bash
just presubmit   # fmt, clippy, unit/proptest invariants, headless Wayland & offscreen GLES render tests
```

- [CONTRIBUTING.md](CONTRIBUTING.md) — Contributor guidelines and PR workflow
- [docs/architecture.md](docs/architecture.md) — Crate boundaries, async `configure`/`commit` lifecycle, rendering, and hardware architecture
- [docs/tiling-model.md](docs/tiling-model.md) — Domain model and property-tested invariants
- [docs/roadmap.md](docs/roadmap.md) — Completed phases and upcoming milestones

---

## License

[MIT-0 (MIT No Attribution)](LICENSE)
