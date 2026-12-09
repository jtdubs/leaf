# 7. Mouse Gestures

Prefer reaching for the mouse occasionally? You don’t have to learn a second mental model.

**Every mouse gesture in `leaf` works identically whether you hold <kbd>Mod4</kbd> (Quasi-Layout) or have Latched Layout mode active (no modifier held).**

---

## The Unified Mouse Vocabulary

| Mouse Gesture | Keyboard Equivalent | What It Does |
| :--- | :--- | :--- |
| **Left-click** | `h` / `j` / `k` / `l` | Select the clicked window or receptacle |
| **Scroll wheel up / down** | <kbd>u</kbd> / <kbd>d</kbd> | Walk up to the parent split / step down to the MRU child (scroll events are suppressed from apps while in Layout mode) |
| **Middle-click** | <kbd>Space</kbd> | Toggle the persistent **Mark** on the clicked window |
| **Left-drag** | Move / Swap | Reposition or swap a window with a live commit-on-drop zone preview (center = swap, edges = split) |
| **<kbd>Shift</kbd> + Left-drag** | Visual mode (<kbd>v</kbd>) | Marquee range select — snaps live to the minimal covering split or contiguous sibling slice of all intersected windows |
| **Right-drag** | Resize mode (<kbd>z</kbd>) | Directly drag a split divider (tiled) or resize a floating window |

---

## Mixing Keyboard and Mouse Freely

Because the mouse manipulates the exact same selection (`focused_target`) and `Mark` as the keyboard, you can mix them mid-gesture:

- **Marquee + Rotate:** Hold <kbd>Mod4</kbd>, <kbd>Shift</kbd>+drag across two side-by-side windows to select them as a slice, tap <kbd>/</kbd> on the keyboard to rotate them 90° into a vertical stack, and release <kbd>Mod4</kbd>.
- **Middle-click Mark + Keyboard Move:** Hold <kbd>Mod4</kbd>, middle-click a window to drop the gold <span class="mode-badge mode-mark">Mark</span> on it, click another window, tap <kbd>o</kbd> (open south receptacle), tap <kbd>m</kbd> (move), and release <kbd>Mod4</kbd>.
- **Scroll-wheel Subtree Swap:** Hold <kbd>Mod4</kbd>, scroll up once to highlight an entire split container, then drag-and-drop it onto another slot.

---

## Touchpad Gestures

On laptops, you can also bind multi-finger touchpad swipes (`zwp_pointer_gestures_v1`) directly in `config.kdl`:

```kdl
gestures {
    swipe-threshold 120
    swipe fingers=3 direction="left"  { workspace-next }
    swipe fingers=3 direction="right" { workspace-prev }
}
```

Next, let’s explore **Workspaces & Monitors**—how `leaf` decouples workspaces from physical displays.
