# leaf

**A selection-first, modal Wayland tiling compositor written in Rust on [Smithay](https://github.com/Smithay/smithay).**

`leaf` combines the spatial clarity of `bspwm`, the noun → verb tree-editing ergonomics of modal editors like Vim and Kakoune, and the declarative KDL configuration of modern Wayland compositors—built around a **canonical alternating N-ary tiling tree**, a **global workspace pool**, and a **`Mod4` quasi-mode** that scales smoothly from single-keystroke chords to modifier-free layout surgery.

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

## Getting Started

### Prerequisites

- **Rust 1.85+** (edition 2024)
- System libraries required by Smithay: `libwayland`, `libxkbcommon`, `libudev`, `libinput`, `libseat`, `libgbm`, `libdrm`, `libegl`, `libglesv2`, `pkg-config`
- Optional: [`just`](https://github.com/casey/just) for convenience recipes

### 1. Copy the Starter Config

```bash
mkdir -p ~/.config/leaf
cp contrib/config.kdl ~/.config/leaf/config.kdl
# Edit outputs, startup apps, and keybindings to match your machine, then validate:
cargo run --bin leafctl -- validate
```

### 2. Try `leaf` Nested (Inside Your Current Session)

When `WAYLAND_DISPLAY` or `DISPLAY` is set, `leaf` automatically starts in a nested `winit` window. Pass `--nested-mod alt` so your host compositor doesn't intercept `Mod4`:

```bash
cargo run --bin leaf -- --config contrib/config.kdl --nested-mod alt
```

*(Or simply `just run-nested`.)*

### 3. Install for Native TTY / Display Manager

```bash
just install
```

This builds release binaries and installs:
- `/usr/local/bin/leaf`
- `/usr/local/bin/leafctl`
- `/usr/share/wayland-sessions/leaf.desktop`

You can then select **leaf** from your display manager or launch `leaf --backend drm` directly from a TTY.

### Companion Tools & Waybar

`leaf` implements the standard Wayland desktop ecosystem protocols (`zwlr_layer_shell_v1`, `ext_session_lock_manager_v1`, `ext_workspace_v1`, `zwlr_screencopy_manager_v1`, `zxdg_output_manager_v1`, `zwlr_data_control_manager_v1`, `zwp_primary_selection_v1`, `xdg_activation_v1`, `ext_idle_notifier_v1`, `zwp_idle_inhibit_v1`).

- **Waybar (>= 0.12):** Works natively with the built-in `ext/workspaces` module—plus an optional mode/monocle badge script in [contrib/waybar/README.md](contrib/waybar/README.md).
- **Launchers, Lock, Screenshots, Notifications:** Tested with `tofi`, `swaylock`, `swaybg`, `grim`/`slurp`/`farge`, `mako`, `wob`, `wl-clipboard`, and `xdg-desktop-portal-wlr`.

---

## Architecture & Development

`leaf` is organized as a five-crate Cargo workspace with a strict boundary between pure domain logic and the Smithay Wayland shell:

```text
crates/
├── leaf-core/    # 100% pure Rust state machine (N-ary tree, workspaces, focus, rules, layout)
├── leaf-ipc/     # Pure NDJSON protocol types and ShellAction wrapper
├── leaf-config/  # Pure KDL parser, schema, and miette semantic validator
├── leafctl/      # Zero-Smithay CLI client + offline `validate`
└── leaf/         # Smithay compositor (winit, DRM/GBM/udev/libinput, GLES, Wayland protocols)
```

Run the full check suite (formatting, clippy, unit tests, `proptest` invariants, headless `wayland-client` integration tests, and offscreen GLES pixel-assertion render tests):

```bash
just presubmit
```

### Further Reading

- [docs/interaction-model.md](docs/interaction-model.md) — Quasi-mode, latched Layout/Visual/Resize modes, sticky-depth nav, and mouse vocabulary
- [docs/bsp-model.md](docs/bsp-model.md) — Canonical alternating N-ary tree, global workspace pool, layers, and property-tested invariants
- [docs/config-and-ipc.md](docs/config-and-ipc.md) — KDL schema, atomic reload, `leafctl` CLI, and NDJSON IPC
- [docs/architecture.md](docs/architecture.md) — Crate boundaries, async `configure`/`commit` lifecycle, NVIDIA explicit sync, fractional scaling, and session-lock security
- [docs/roadmap.md](docs/roadmap.md) — Implementation phases and XWayland plan

---

## License

MIT
