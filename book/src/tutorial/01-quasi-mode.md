# 1. Quasi-Mode: Everyday Tiling

Most modal tools ask you to pay a mode-switch tax on every single action. `leaf` avoids that with a **quasi-mode**: **holding <kbd>Mod4</kbd> temporarily puts you in Layout mode**, and **releasing <kbd>Mod4</kbd> returns you to Passthrough**.

<div class="callout callout-tip">
<strong>Following along nested?</strong> If you launched <code>leaf</code> with <code>just run-nested</code> (<code>--nested-mod alt</code>), use <kbd>Alt</kbd> everywhere this tutorial says <kbd>Mod4</kbd>.
</div>

<div class="leaf-stepper" data-src="../assets/demos/01-quasi-mode/steps.json" data-caption="Everyday chords in Quasi-Layout: spawning windows, moving focus, swapping, and toggling Monocle."></div>

---

## Two Modes to Start

1. **Passthrough (default):** Every keystroke and mouse click goes straight to your apps.
2. **Quasi-Layout (while <kbd>Mod4</kbd> is held):** A blue <span class="mode-badge mode-layout">Layout</span> border appears around the focused window (and subtle outlines around unfocused windows), signaling that your keys now control the compositor.

Because releasing <kbd>Mod4</kbd> immediately drops back to Passthrough, single-keystroke actions feel identical to a traditional tiling WM:

| Hold <kbd>Mod4</kbd> and tap… | What happens |
| :--- | :--- |
| <kbd>Return</kbd> | Open a terminal |
| <kbd>r</kbd> / <kbd>R</kbd> | Open app launcher (`tofi-drun`) / command runner (`tofi-run`) |
| <kbd>h</kbd> <kbd>j</kbd> <kbd>k</kbd> <kbd>l</kbd> (or Arrow keys) | Move focus West / South / North / East |
| <kbd>H</kbd> <kbd>J</kbd> <kbd>K</kbd> <kbd>L</kbd> (or <kbd>Shift</kbd>+Arrows) | Swap the focused window with its neighbor |
| <kbd>Tab</kbd> | Jump back to the most recently used window |
| <kbd>x</kbd> | Close the focused window |
| <kbd>f</kbd> | Toggle Monocle (single-window maximized) layout on the workspace |
| <kbd>F11</kbd> | Force-toggle compositor fullscreen (bare <kbd>F11</kbd> in Passthrough still goes to your app) |
| <kbd>1</kbd>.. <kbd>9</kbd>, <kbd>0</kbd> | Switch to workspace `1`..`10` |
| <kbd>-</kbd> | Toggle the global **Ring** overlay (orthogonal to workspaces—covered in [Lesson 9](09-ring.md)) |

<div class="callout callout-note">
<strong>Two orthogonal systems:</strong> Lessons 1–8 build the <strong>workspace tiling grammar</strong>—trees, receptacles, Visual slices, Marks, and workspaces. Alongside it, <code>leaf</code> provides a separate, workspace-independent <strong>Ring</strong> overlay for floating utility windows (dropdown terminals, notes, calculators) that floats above any workspace—even fullscreen apps. We’ll dive into it in <a href="09-ring.md">Lesson 9: The Ring</a>.
</div>

---

## Chaining Without Releasing

Here is where quasi-mode starts to diverge from ordinary shortcuts: **you don’t have to release <kbd>Mod4</kbd> between actions.**

Try holding <kbd>Mod4</kbd> down continuously and tapping:

1. <kbd>Return</kbd> — opens terminal A.
2. <kbd>Return</kbd> — opens terminal B next to it.
3. <kbd>h</kbd> — moves focus back to A.
4. <kbd>L</kbd> (<kbd>Shift</kbd>+<kbd>l</kbd>) — swaps A and B.
5. Release <kbd>Mod4</kbd> — you’re immediately typing in terminal A again.

You never had to memorize a single `Mod4+Ctrl+Alt+...` chord. Every key inside Layout mode is a plain letter.

---

## Try It Yourself

1. Open two terminals with <kbd>Mod4</kbd>+<kbd>Return</kbd>.
2. Notice the blue <span class="mode-badge mode-layout">Layout</span> border that lights up the moment you press <kbd>Mod4</kbd>—even if `smart-borders` hides borders during normal typing.
3. Move focus back and forth with <kbd>Mod4</kbd>+<kbd>h</kbd> / <kbd>Mod4</kbd>+<kbd>l</kbd>, then close one with <kbd>Mod4</kbd>+<kbd>x</kbd>.

Next, let’s control *exactly* where new windows land using **Receptacles** and **N-ary strips**.
