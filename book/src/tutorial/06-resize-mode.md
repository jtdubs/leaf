# 6. Resize Mode

Most tiling window managers make resizing confusing: does "grow right" shrink the left edge or push the right edge? `leaf` removes all ambiguity by separating **picking an edge** from **pushing that edge**.

<div class="leaf-stepper" data-src="../assets/demos/07-resize-mode/steps.json" data-caption="Entering Resize mode, pushing the highlighted East edge, then selecting and pushing a South edge."></div>

---

## How Resize Mode Works (`z` / `Z`)

1. Press <kbd>z</kbd> (or <kbd>Z</kbd>) in Layout mode to enter **Resize mode** (orange <span class="mode-badge mode-resize">Resize</span> border).
   - On entry, `leaf` automatically grabs the first movable edge (preferring East, then West → South → North) and highlights that exact divider in bright cyan (<span class="mode-badge mode-edge">Resize Edge</span>).
2. **Pick an edge** with lowercase <kbd>h</kbd> / <kbd>j</kbd> / <kbd>k</kbd> / <kbd>l</kbd> (West / South / North / East edge of your selected node).
3. **Push that edge** in the *literal direction* of the key with uppercase <kbd>H</kbd> / <kbd>J</kbd> / <kbd>K</kbd> / <kbd>L</kbd> (40px per step):
   - <kbd>L</kbd> always pushes the highlighted edge **right**.
   - <kbd>H</kbd> always pushes it **left**.
   - <kbd>J</kbd> always pushes it **down**.
   - <kbd>K</kbd> always pushes it **up**.
4. Tap <kbd>Esc</kbd> to step back to Layout mode (or <kbd>Esc</kbd>, <kbd>Esc</kbd> to return to Passthrough).

Resize mode works on single windows, internal splits, sibling slices, and floating windows alike.

---

## Quick Reset: Equalize (`=`)

Done adjusting weights and want to snap a strip back to even proportions? Tap <kbd>=</kbd> in Layout or Visual mode to equalize sibling weights cleanly.

Next, let’s see how **Mouse Gestures** speak the exact same grammar.
