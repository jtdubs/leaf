# 6. Resize Mode & Mouse Gestures

## Edge-Based Resize Mode (`z` / `Z`)

Most tiling WMs make resizing confusing: does "grow right" shrink the left edge or push the right edge? `leaf` removes all ambiguity by separating **picking an edge** from **pushing that edge**:

1. Press <kbd>z</kbd> (or <kbd>Z</kbd>) in Layout mode to enter **Resize mode** (orange <span class="mode-badge mode-resize">Resize</span> border).
   - On entry, `leaf` automatically grabs the first movable edge (preferring East, then West → South → North) and highlights that exact divider in bright cyan (<span class="mode-badge mode-edge">Resize Edge</span>).
2. **Pick an edge** with lowercase <kbd>h</kbd> / <kbd>j</kbd> / <kbd>k</kbd> / <kbd>l</kbd> (West / South / North / East edge of your selected node).
3. **Push that edge** in the *literal direction* of the key with uppercase <kbd>H</kbd> / <kbd>J</kbd> / <kbd>K</kbd> / <kbd>L</kbd> (40px per step):
   - <kbd>L</kbd> always pushes the highlighted edge **right**.
   - <kbd>H</kbd> always pushes it **left**.
   - <kbd>J</kbd> always pushes it **down**.
   - <kbd>K</kbd> always pushes it **up**.
4. Tap <kbd>Esc</kbd> to step back to Layout mode (or <kbd>Esc</kbd>, <kbd>Esc</kbd> to return to Passthrough).

<figure class="demo-clip">
  <video autoplay loop muted playsinline controls>
    <source src="../assets/demos/07-resize-mode.mp4" type="video/mp4">
  </video>
  <figcaption>Entering Resize mode (<kbd>z</kbd>), pushing the highlighted East edge (<kbd>L</kbd>/<kbd>H</kbd>), then selecting and pushing a South edge (<kbd>j</kbd>, <kbd>J</kbd>).</figcaption>
</figure>

Resize mode works on single windows, internal splits, sibling slices, and floating windows alike.

---

## Unified Mouse Vocabulary

Prefer reaching for the mouse occasionally? You don’t have to learn a second mental model. **Every mouse gesture works identically whether you hold <kbd>Mod4</kbd> (Quasi-Layout) or have Latched Layout mode active (no modifier held):**

| Mouse Gesture | Keyboard Equivalent | What It Does |
| :--- | :--- | :--- |
| **Left-click** | `h/j/k/l` | Select the clicked window or receptacle |
| **Scroll wheel up / down** | <kbd>u</kbd> / <kbd>d</kbd> | Walk up to parent split / down to MRU child (scroll is suppressed from clients while in Layout mode) |
| **Middle-click** | <kbd>Space</kbd> | Toggle the persistent **Mark** on the clicked window |
| **Left-drag** | Move / Swap | Reposition or swap a window with a live commit-on-drop zone preview (center = swap, edge = split) |
| **<kbd>Shift</kbd> + Left-drag** | Visual mode (<kbd>v</kbd>) | Marquee range select — snaps live to the minimal covering split or contiguous sibling slice of all intersected windows |
| **Right-drag** | Resize mode (<kbd>z</kbd>) | Directly drag a split divider (tiled) or resize a floating window |

<div class="callout callout-tip">
<strong>Mix keyboard and mouse freely:</strong> For example, hold <kbd>Mod4</kbd>, <kbd>Shift</kbd>+drag a marquee across two windows to select a slice, tap <kbd>/</kbd> on the keyboard to rotate them 90°, and release <kbd>Mod4</kbd>.
</div>

Next, let’s wrap up the tutorial with **Workspaces, Monitors & Scratchpad**.
