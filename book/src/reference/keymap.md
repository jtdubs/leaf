# Default Keymap Cheat Sheet

The starter configuration (`contrib/config.kdl` / `/etc/leaf/config.kdl`) wires up the full interaction model below. Every binding is declarative and fully customizable in `~/.config/leaf/config.kdl`.

---

## Layout / Quasi-Layout Mode

Active while holding <kbd>Mod4</kbd> (Quasi-Layout), or modifier-free after <kbd>Mod4</kbd>+<kbd>Esc</kbd> (Latched Layout).

| Group | Key(s) | Action |
| :--- | :--- | :--- |
| **Navigate** | <kbd>h</kbd> <kbd>j</kbd> <kbd>k</kbd> <kbd>l</kbd> / Arrows | Directional focus (geometric at leaf level; sticky-depth when elevated) |
| | <kbd>u</kbd> / <kbd>d</kbd> | Focus parent split / focus MRU child |
| | <kbd>Tab</kbd> | Focus most recently used window |
| **Swap** | <kbd>H</kbd> <kbd>J</kbd> <kbd>K</kbd> <kbd>L</kbd> / <kbd>Shift</kbd>+Arrows | Swap active selection with neighbor in direction |
| **Select & Mark** | <kbd>v</kbd> / <kbd>V</kbd> | Enter **Visual** mode (slice selection) |
| | <kbd>Space</kbd> | Toggle persistent **Mark** on current selection |
| **Open Splits** | <kbd>i</kbd> / <kbd>a</kbd> / <kbd>O</kbd> / <kbd>o</kbd> | Open focused receptacle West / East / North / South |
| **Structure** | <kbd>s</kbd> | Swap cursor ↔ mark (cross-workspace, consumes mark) |
| | <kbd>m</kbd> | Move mark into focused receptacle (consumes mark) |
| | <kbd>/</kbd> | Rotate 90° (`Horizontal ↔ Vertical`) |
| | <kbd>=</kbd> | Equalize / balance weights |
| **Resize** | <kbd>z</kbd> / <kbd>Z</kbd> | Enter **Resize** mode |
| **Window & Layer** | <kbd>x</kbd> | Close focused window or delete receptacle (no-op on splits/slices for safety) |
| | <kbd>f</kbd> | Toggle Monocle layout on workspace |
| | <kbd>F11</kbd> | Toggle compositor fullscreen (bare <kbd>F11</kbd> in Passthrough goes to the app) |
| | <kbd>t</kbd> / <kbd>T</kbd> | Toggle focus between tiled & floating / toggle floating on window |
| **The Ring** | <kbd>-</kbd> | Toggle Ring visibility (hide on focused monitor, or show/summon here) |
| | <kbd>_</kbd> (<kbd>Shift</kbd>+<kbd>-</kbd>) | Toggle focused window's membership in the Ring |
| | <kbd>[</kbd> / <kbd>]</kbd> | Rotate Ring backward / forward (auto-shows Ring) |
| **The HUD** | <kbd>p</kbd> | Pin focused window to the monitor-anchored HUD, or unpin back to workspace floating |
| | <kbd>\\</kbd> (`backslash`) | Toggle HUD visibility across monitors without stealing focus |
| **Workspaces** | <kbd>1</kbd>.. <kbd>9</kbd>, <kbd>0</kbd> | Focus workspace `1`..`10` (swaps if viewed on another monitor) |
| | <kbd>Shift</kbd>+<kbd>1</kbd>.. <kbd>9</kbd>, <kbd>Shift</kbd>+<kbd>0</kbd> | Move focused window to workspace `1`..`10` |
| **Monitors** | <kbd>,</kbd> / <kbd>.</kbd> | Focus previous / next monitor |
| | <kbd>Shift</kbd>+<kbd>,</kbd> / <kbd>Shift</kbd>+<kbd>.</kbd> | Move active workspace to previous / next monitor (swaps and follows focus) |
| **Launch & Session** | <kbd>Return</kbd> | Spawn terminal (`alacritty`) |
| | <kbd>r</kbd> / <kbd>R</kbd> | App launcher (`tofi-drun`) / command runner (`tofi-run`) |
| | <kbd>Shift</kbd>+<kbd>c</kbd> | Atomically reload `config.kdl` |
| | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>l</kbd> | Lock session (`swaylock`) |
| | <kbd>Shift</kbd>+<kbd>q</kbd> | Exit `leaf` |
| **Mode** | <kbd>Esc</kbd> | Latch Layout (from Quasi-Layout) / exit to Passthrough (from Latched Layout) |

---

## Visual Mode (<kbd>v</kbd> / <kbd>V</kbd>)

| Key(s) | Action |
| :--- | :--- |
| <kbd>h</kbd> <kbd>j</kbd> <kbd>k</kbd> <kbd>l</kbd> | Extend / contract contiguous sibling slice along `parent.axis` |
| <kbd>Space</kbd> | Toggle Mark on selected slice |
| <kbd>i</kbd> / <kbd>a</kbd> / <kbd>O</kbd> / <kbd>o</kbd> | Open receptacle W / E / N / S wrapping selected slice |
| <kbd>s</kbd>, <kbd>/</kbd>, <kbd>=</kbd> | Swap with Mark / rotate 90° / equalize slice weights |
| <kbd>Esc</kbd> | Return to Layout mode |

---

## Resize Mode (<kbd>z</kbd> / <kbd>Z</kbd>)

| Key(s) | Action |
| :--- | :--- |
| <kbd>h</kbd> <kbd>j</kbd> <kbd>k</kbd> <kbd>l</kbd> | Select West / South / North / East edge of focused node |
| <kbd>H</kbd> <kbd>J</kbd> <kbd>K</kbd> <kbd>L</kbd> | Push selected edge left / down / up / right (40px steps) |
| <kbd>Esc</kbd> | Return to Layout mode |

---

## Mouse Gestures (Quasi-Layout or Latched Layout)

| Gesture | Behavior |
| :--- | :--- |
| **Left-click** | Select clicked window or receptacle |
| **Scroll wheel** | Step <kbd>u</kbd> (up) / <kbd>d</kbd> (down) through the tiling tree |
| **Middle-click** | Toggle Mark (<kbd>Space</kbd>) on clicked window |
| **Left-drag** | Reposition or swap with live drop-zone preview |
| **<kbd>Shift</kbd> + Left-drag** | Marquee range select (snaps live to minimal covering split/slice) |
| **Right-drag** | Direct split-divider resize (tiled) or window resize (floating) |

---

## Passthrough & Locked-Screen Bindings

Media (`XF86Audio*`), brightness (`XF86MonBrightness*`), and screenshot (<kbd>Mod4</kbd>+<kbd>Print</kbd>) bindings live in the top-level `binds` block with `allow-when-locked=#true` so they work in Passthrough and while the session is locked.
