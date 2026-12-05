# `leaf` Interaction Model

This document defines the keyboard and mouse interaction model for `leaf`: a **selection-first, modal tree-editing grammar** unified with a **`Mod4` quasi-mode** so 90% of daily actions require a single held-modifier chord while complex layout surgery flows seamlessly without modifier-combo memorization.

---

## 1. Core Thesis: Quasi-Mode + Latched Normal Mode

Rather than forcing a choice between modifier chords (`Mod4+Ctrl+Alt+...`) and full modal switching, `leaf` treats **holding `Mod4` as a temporary Normal mode (quasi-mode)** with a clean escape hatch into **Latched Normal mode**:

```text
                    hold Mod4
  ┌─────────────┐ ─────────────► ┌──────────────┐
  │ Passthrough │                │ Quasi-Normal │ ──┐
  │  (default)  │ ◄───────────── │ (Mod4 held)  │   │ press Esc while Mod4 held
  └─────────────┘  release Mod4  └──────────────┘   │ (preserves selection, depth,
         ▲                                          │  submode, and mark)
         │ press Esc                                ▼
         │ (from Normal)              ┌───────────────────┐
         └─────────────────────────── │  Latched Normal   │
                                      │ (hands-free mode) │
                                      └───────────────────┘
                                         ▲             │
                                 Esc     │             │ v (Visual) / R (Resize)
                                         │             ▼
                                      ┌───────────────────┐
                                      │ Submode: Visual / │
                                      │      Resize       │
                                      └───────────────────┘
```

### Lifecycle Rules
1. **Passthrough (default)**: All keyboard and mouse input flows normally to Wayland clients.
2. **Quasi-Normal (hold `Mod4`)**:
   - While `Mod4` is held (respecting `--nested-mod` in nested sessions), the compositor enters Normal mode.
   - Single-step chords (`Mod4+l`, `Mod4+1`, `Mod4+x`) and multi-step sequences (hold `Mod4`, tap `u` → `Space` → `l` → `s`, release `Mod4`) work identically.
   - Releasing `Mod4` returns to Passthrough, collapsing any elevated `Split`/`TiledSlice` cursor back to its MRU leaf window and exiting any active submode, while **preserving any `Mark`**.
3. **Latched Normal (`Esc` while holding `Mod4`)**:
   - Pressing `Esc` while in Quasi-Normal transitions cleanly into Latched Normal mode, preserving the current selection, `navigation_depth`, submode (`Visual`/`Resize`), and `Mark`.
   - Releasing `Mod4` afterward stays in Latched Normal mode until `Esc` steps back out (`Visual`/`Resize` → `Normal` → `Passthrough`).
4. **Safety resets**: VT switches, `ext-session-lock-v1` activation, and config reload always reset the mode stack to Passthrough so Quasi-Normal can never get stuck.

---

## 2. Lexicon: Nouns & Verbs

### Nouns (Targets)
1. **Cursor (`focused_target`)**: The active selection — a `Leaf` (window or receptacle), an internal `Split`, a contiguous `TiledSlice`, or a `Floating` window.
2. **Mark (`mark`)**: An optional persistent secondary selection (`TiledNode` or `TiledSlice`, workspace-tracked) toggled with `Space`.
   - **Toggle semantics**: `Space` marks the current selection; pressing `Space` on the already-marked selection clears it. From anywhere else, `Space, Space` moves the mark to the current selection and immediately clears it.
   - **Persistence & consumption**: The mark persists across mode exit (even in Passthrough, with a clear visual indicator) and across workspace switches. Structural binary verbs (`s` swap, `m` move) **consume** (clear) the mark upon execution.
   - **Integrity**: If a marked node is closed, collapsed, or normalized, `leaf-core` repairs or clears the mark automatically.

### Tight Keyboard Vocabulary (Normal & Quasi-Normal)

| Group | Keys | Action | Notes |
| :--- | :--- | :--- | :--- |
| **Navigate** | `h` / `j` / `k` / `l` | Directional focus | Geometric leaf nav at leaf level; sticky-depth symmetric nav when elevated (see §3) |
| | `u` / `d` | Focus parent / child | `u` steps up to parent `Split` (sets target depth); `d` steps down to MRU descendant |
| | `Tab` | Focus MRU window | Jumps to most recent window in `focus_history` |
| **Select & Mark** | `v` | Enter Visual mode | Anchors current selection for `TiledSlice` extension along `parent.axis` |
| | `Space` | Toggle mark | Marks current selection, or clears if already marked |
| **Open Splits** | `i` / `a` / `O` / `o` | Open receptacle W / E / N / S | Splits current selection (`Leaf`, `Split`, or `TiledSlice`) with a new focused **receptacle** |
| **Structure** | `s` | Swap cursor ↔ mark | Exchanges cursor and mark in place (cycle-guarded, cross-workspace); consumes mark; no-op without mark |
| | `m` | Move mark into receptacle | Moves marked node/subtree into the focused receptacle and collapses its old spot cleanly; consumes mark |
| | `r` | Rotate 90° | Flips `Horizontal ↔ Vertical` on target `Split` (or parent/wrapped slice) |
| | `=` | Balance / equalize | Equalizes sibling weights in target `Split` / `TiledSlice` |
| **Resize** | `R` | Enter Resize mode | `h/j/k/l` selects an edge; `H/J/K/L` pushes that edge (see §4) |
| **Window / Layer** | `x` | Close | Closes focused window or deletes focused receptacle (no-op on `Split`/`TiledSlice` for safety) |
| | `F11` | Toggle fullscreen | Force-toggles compositor fullscreen in Normal/Quasi-Normal; bare `F11` in Passthrough goes to the app |
| | `z` | Toggle monocle | "Zoom" current workspace between `Tiled` and `Monocle` |
| | `t` / `T` | Layer toggle / toggle floating | `t` switches focus between tiled and floating layers; `T` toggles floating on focused window |
| **Workspaces** | `1..9` | Focus workspace | Brings workspace onto focused monitor (swapping if viewed elsewhere) |
| | `Shift+1..9` | Send to workspace | Moves focused selection to target workspace |
| **Launch** | `Return` | Spawn terminal | New window lands directly in focused receptacle if one is selected |
| **Mode** | `Esc` | Latch / step back | In Quasi-Normal: latch Normal; in latched submode: back to Normal; in latched Normal: exit to Passthrough |

*(All bindings remain declarative and overridable in `config.kdl`.)*

---

## 3. Sticky-Depth Tree Navigation & Visual Mode

### Solving Asymmetric Tree Navigation
In an alternating N-ary tree such as `H[ V[A, B], C ]`, `V[A, B]` and `C` are siblings at depth 1 while `A` and `B` are leaves at depth 2. Naive geometric navigation breaks symmetry (`V[A, B]` → right → `C` → left → `A`).

`leaf-core` preserves symmetry via **sticky `navigation_depth`**:
- **Leaf level (`navigation_depth == None`)**: `h/j/k/l` performs geometric leaf-to-leaf focus (tie-broken by `focus_history`).
- **Elevated (`navigation_depth == Some(d)`)**: Entering via `u` (focus parent) records the resulting node's depth `d`:
  - Moving **along `parent.axis`** steps to the adjacent sibling in `parent.children` (`V[A, B]` → `C` → `V[A, B]` is 100% symmetric).
  - Moving **orthogonal to `parent.axis`** walks up to the nearest ancestor matching that axis with a neighbor in that direction, steps to that neighbor, and descends toward `min(d, leaf_depth)` using `focus_history`.
- Stepping down with `d` updates `navigation_depth` (clearing to `None` once a leaf is reached). Exiting Normal / Quasi-Normal mode collapses an elevated selection to its MRU leaf and clears `navigation_depth`.

### Visual Mode (`v`)
Pressing `v` enters **Visual mode**, anchoring the current selection inside its `parent`:
- Moving along `parent.axis` (`h`/`l` for `Horizontal`, `j`/`k` for `Vertical`) extends or contracts the contiguous `TiledSlice` `[min(anchor, head)..=max(anchor, head)]`.
- Moving orthogonal to `parent.axis` is a no-op so every navigation produces a valid, representable selection.
- Selecting all children of `parent` canonicalizes cleanly to `TiledNode(parent)`.
- Example: on `H[A, B, C, D]` starting at `A`, `{l, v, l, O}` selects `[B, C]` and opens a focused receptacle above them (`H[A, V[ <receptacle>, H[B, C] ], D]`). Adding `Space` on `A` beforehand and `m` at the end (`{Space, l, v, l, O, m}`) moves `A` cleanly above `[B, C]`.

---

## 4. Resize Mode (`R`)

Entering **Resize mode** constrains actions to the currently selected node (`Leaf`, `Split`, `TiledSlice`, or `Floating`):
1. On entry, `leaf-core` auto-selects the first movable edge (preferring `east`, falling back to `west` → `south` → `north`).
2. **`h` / `j` / `k` / `l`** selects the `west` / `south` / `north` / `east` edge of the selected node.
3. **`H` / `J` / `K` / `L`** pushes that selected edge in the literal direction of the key (`H` pushes left, `L` pushes right, `K` pushes up, `J` pushes down), transferring weight between the adjacent siblings along that divider.
4. Moving a floating window's edge adjusts its floating `Rect` directly.

---

## 5. Unified Mouse Vocabulary

Mouse gestures behave identically whether **`Mod4` is held (Quasi-Normal)** or **Latched Normal mode** is active (no modifier needed):

| Gesture | Behavior |
| :--- | :--- |
| **Left-click** | Select clicked leaf |
| **Scroll wheel** | Step `u` (scroll up) / `d` (scroll down) through the tiling tree (suppressed from clients while in Normal/Quasi-Normal) |
| **Middle-click** | Toggle `Mark` (`Space`) on clicked leaf |
| **Left-drag** | Reposition/swap node with live commit-on-drop zone preview |
| **`Shift` + Left-drag** | Marquee range select — live-snaps to the **minimal covering `FocusTarget`** (LCA `Split` + contiguous child slice) of all tiled leaves intersecting the drag box |
| **Right-drag** | Direct split-divider resize (tiled) or window resize (floating) |

---

## 6. Visual Legibility Requirements

Modal tree editing must be unmistakable at a glance. The renderer and IPC layer expose four distinct visual cues:
1. **Active Mode**: Distinct accent/border state + `mode_changed` IPC event (`default`, `normal`, `visual`, `resize`) for status bars (`waybar`).
2. **Elevated Selection & Receptacles**: Clear bounding outline/tint around any selected `Split`, `TiledSlice`, or focused `Receptacle` so the user always sees the exact structural unit being targeted.
3. **Persistent Mark**: High-contrast border/badge on the marked node or slice that remains visible even in Passthrough until consumed (`s`/`m`) or cleared (`Space`).
4. **Active Resize Edge**: Bright, thick highlight along the currently grabbed edge/divider while in Resize mode.
