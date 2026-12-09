<div align="center">
  <img src="assets/leaf.svg" alt="leaf logo" width="128" height="128" />
  <h1>leaf</h1>
  <p><strong>A Wayland tiling compositor inspired by <code>bspwm</code> and Vim.</strong></p>

  <p>
    <a href="https://github.com/jtdubs/leaf/actions/workflows/ci.yml"><img src="https://github.com/jtdubs/leaf/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
    <a href="https://jtdubs.github.io/leaf/"><img src="https://img.shields.io/badge/docs-GitHub%20Pages-81A1C1.svg" alt="Docs" /></a>
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT--0-blue.svg" alt="License: MIT-0" /></a>
    <a href="https://github.com/jtdubs/leaf/releases"><img src="https://img.shields.io/github/v/release/jtdubs/leaf" alt="Release" /></a>
    <a href="Cargo.toml"><img src="https://img.shields.io/badge/rust-1.100%2B-orange.svg" alt="Rust 1.100+" /></a>
  </p>
</div>

Hold `Mod4` for quick everyday chords, or latch into a modifier-free Layout mode to select windows and groups, open slots, and rearrange your workspace with a handful of single-key commands—configured declaratively in [KDL](https://kdl.dev/).

**[Read the Documentation & Step-by-Step Tutorial →](https://jtdubs.github.io/leaf/)**

> [!WARNING]
> **Early-Stage / Experimental:** `leaf` is a single-maintainer project, **not** production-ready software. It is actively used and tested primarily on two machines (an NVIDIA RTX 4070 Ti 4K desktop and a HiDPI laptop). Many hardware features and protocols (such as touchscreens, graphics tablets, multi-GPU docks, and other GPU/distro combinations) are implemented on a best-effort basis with limited or no real-hardware testing. Expect rough edges—bug reports with logs are welcome! See the [Protocol & Hardware Matrix](https://jtdubs.github.io/leaf/reference/protocols.html) and [docs/roadmap.md](docs/roadmap.md).

<!--
Hero preview clip: once uploaded to the rolling `docs-media` release or GitHub attachment,
embed the README highlight clip / preview image here.
-->

---

## Why `leaf`?

- **Canonical Alternating N-ary Tree** — Same-axis splits automatically normalize into even N-ary strips (`[33%, 33%, 33%]`, never lopsided nested binary splits), while letting you target any internal split *or* contiguous sibling slice (`[B, C]` out of `[A, B, C, D]`) as a single unit.
- **Quasi-Mode + Latched Layout Mode** — Hold `Mod4` for instant single-keystroke chords (`Mod4+l`, `Mod4+1`, `Mod4+x`) or multi-step chains; tap `Mod4+Esc` to **latch** Layout mode and reorganize completely modifier-free.
- **Noun → Verb Layout Grammar** — Select a leaf, subtree (`u`/`d`), or sibling slice (`v`), drop a persistent **Mark** (`Space`), open **Receptacles** (`i`/`a`/`O`/`o`), and apply orthogonal verbs (`s` swap, `m` move, `/` rotate, `=` equalize). The mouse speaks the exact same grammar.
- **Monitors as Viewports** — Workspaces live in a global pool. Summoning a workspace shown on another monitor cleanly swaps viewports; unplugging a display or closing a laptop lid never loses windows.
- **Pure Core, Tiny CLI, Modern Wayland + XWayland** — All tiling and workspace logic lives in 100% pure, property-tested Rust (`leaf-core`). `leafctl` is a zero-Smithay CLI for queries, scripting, layout save/restore, and offline config validation. Includes NVIDIA explicit sync, multi-GPU rendering, zero-seam fractional scaling, native `ext-workspace-v1` (Waybar), and HiDPI XWayland.

---

## Quick Start

### Install

- **Debian / Ubuntu:** Download the latest `.deb` from [GitHub Releases](https://github.com/jtdubs/leaf/releases) and run `sudo apt install ./leaf_<version>-1_amd64.deb`.
- **Arch Linux / Nix / Fedora:** See [`packaging/aur/PKGBUILD`](packaging/aur/PKGBUILD), [`flake.nix`](flake.nix), and [`packaging/fedora/leaf.spec`](packaging/fedora/leaf.spec).
- **From Source:** Requires Rust 1.100+ and Smithay native libraries; install with `just install`.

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
