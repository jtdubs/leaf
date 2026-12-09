# Why `leaf`?

Most tiling window managers force an awkward tradeoff:

- **Static / automatic tilers** keep everyday ergonomics simple, but fight you whenever you want a non-standard split or want to reorganize a group of windows.
- **Manual binary-tree tilers (`bspwm`)** give you expressive trees and receptacles, but leak binary-tree associativity quirks (splitting twice horizontally creates nested binary splits `[50%, [25%, 25%]]` instead of an even 3-column strip) and rely on sprawling `Mod4+Ctrl+Alt+Shift` chords.
- **Purely modal tilers** eliminate modifier gymnastics, but add a mode-switch tax to the 90% of actions that should just be a quick chord.

`leaf` is designed to resolve that tradeoff with six core ideas.

---

## 1. Canonical Alternating N-ary Split Tree

Same-axis splits automatically normalize into flat N-ary strips. Splitting a 2-column strip horizontally yields an even 3-column strip `[33%, 33%, 33%]`—never a lopsided `[50%, [25%, 25%]]`.

At the same time, you never lose structural expressiveness: you can select any internal split container *or* any contiguous sibling slice (`[B, C]` out of `[A, B, C, D]`) and split, wrap, rotate, equalize, swap, or move it as a single unit.

## 2. Quasi-Mode + Latched Layout Mode

Holding <kbd>Mod4</kbd> temporarily enters **Layout mode** (a *quasi-mode*).

- **For 90% of daily actions:** Hold <kbd>Mod4</kbd>, tap one key (<kbd>l</kbd>, <kbd>1</kbd>, <kbd>x</kbd>), and release—it feels just like a normal chord.
- **For multi-step layout surgery:** Keep <kbd>Mod4</kbd> held across a sequence, or tap <kbd>Esc</kbd> while holding <kbd>Mod4</kbd> to **latch** Layout mode and work completely modifier-free.

## 3. Noun → Verb Layout Grammar

Instead of memorizing dozens of single-purpose commands, you learn a tiny, orthogonal vocabulary:

1. **Select a noun** — a single window, an empty receptacle, a parent subtree, or a contiguous sibling slice.
2. **Optionally drop a persistent Mark** (<kbd>Space</kbd>) or **open a Receptacle** (<kbd>i</kbd>/<kbd>a</kbd>/<kbd>O</kbd>/<kbd>o</kbd>).
3. **Apply a verb** — <kbd>s</kbd> swap, <kbd>m</kbd> move, <kbd>/</kbd> rotate, <kbd>=</kbd> equalize.

The mouse speaks the exact same grammar: scroll wheel walks up/down the tree, middle-click toggles the Mark, and <kbd>Shift</kbd>+drag marquee-selects a sibling slice.

## 4. Monitors as Viewports over a Global Workspace Pool

Workspaces live in a global pool rather than being pinned to a specific monitor.

- Summoning a workspace that is currently visible on another monitor cleanly **swaps** the two viewports.
- Disconnecting a monitor or closing a laptop lid detaches the viewport while keeping every workspace and window intact.

## 5. The Global Ring (Orthogonal Utility Overlay)

Not every window belongs in a tiling tree. Alongside workspaces and tiling, `leaf` provides a completely **orthogonal** spatial layer called **the Ring**—a global circular overlay of floating utility windows (dropdown terminal, notes, calculator, music player).

- At most **one** Ring window is visible at a time, centered above tiled, floating, and even fullscreen windows.
- Switching workspaces leaves the Ring visible and focused, and on multi-monitor setups a single keystroke summons it to whichever monitor you’re looking at.

## 6. Pure Core, Tiny CLI, Modern Wayland + XWayland

- **`leaf-core`** holds the entire tiling, workspace, focus, and window-rule state machine in 100% pure, property-tested Rust—completely decoupled from Wayland and Smithay.
- **`leafctl`** is a lightweight zero-Smithay CLI for live queries, tree commands, event streaming, layout save/restore, and offline config validation.
- **Modern daily-driver stack:** Native `ext-workspace-v1` (zero-script Waybar), integrated XWayland with crisp HiDPI scaling, NVIDIA explicit sync (`wp_linux_drm_syncobj_manager_v1`), multi-GPU / hybrid rendering, edge-rounded fractional scaling (`1.5x`/`2x`) with zero 1px seams, and crash-safe `ext-session-lock-v1`.
