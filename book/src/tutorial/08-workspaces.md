# 8. Workspaces & Monitors

## Monitors as Viewports

In `leaf`, workspaces live in a **global pool** rather than being permanently owned by a monitor. Each physical monitor is simply a **viewport** displaying one workspace from the pool.

<div class="leaf-stepper" data-src="../assets/demos/08-workspaces/steps.json" data-caption="Switching workspaces, sending windows across workspaces, toggling floating, and Monocle mode."></div>

What this means in practice:

- **Summon any workspace to your current monitor:** Pressing <kbd>Mod4</kbd>+<kbd>3</kbd> brings Workspace `3` onto your focused monitor.
- **Clean viewport swapping:** If Workspace `3` is currently visible on your *other* monitor, `leaf` cleanly swaps the two viewports—your eyes stay on the monitor you’re looking at, and nothing disappears.
- **Graceful hotplug & laptop lids:** Unplugging an external display or closing a laptop lid simply detaches that viewport. Every workspace and window stays intact in the pool and can be summoned immediately onto your remaining display.
- **Optional affinity hints:** You can still hint where workspaces prefer to start in `config.kdl`:
  ```kdl
  workspace "1" output="DP-1"
  workspace "2" output="eDP-1"
  ```

### Workspace & Monitor Bindings

| Keys (in Layout / Quasi-Layout) | Action |
| :--- | :--- |
| <kbd>1</kbd>.. <kbd>9</kbd>, <kbd>0</kbd> | Focus workspace `1`..`10` (swaps if viewed on another monitor) |
| <kbd>Shift</kbd>+<kbd>1</kbd>.. <kbd>9</kbd>, <kbd>Shift</kbd>+<kbd>0</kbd> | Move focused window/selection to workspace `1`..`10` |
| <kbd>,</kbd> / <kbd>.</kbd> | Focus previous / next monitor |
| <kbd>Shift</kbd>+<kbd>,</kbd> / <kbd>Shift</kbd>+<kbd>.</kbd> (<kbd>&lt;</kbd> / <kbd>&gt;</kbd>) | Move active workspace to previous / next monitor (swapping viewports and following focus) |
| <kbd>f</kbd> | Toggle **Monocle** mode (active window fills the workspace; `h/j/k/l` or `Tab` cycles) |

### Navigating Multiple Monitors

Directional focus (<kbd>h</kbd>/<kbd>j</kbd>/<kbd>k</kbd>/<kbd>l</kbd>) intentionally stays within the focused monitor's workspace so you never accidentally spill onto another screen while navigating tiles. To work across displays:

- **Switch monitors:** Press <kbd>Mod4</kbd>+<kbd>,</kbd> / <kbd>Mod4</kbd>+<kbd>.</kbd> (or move the pointer across the shared edge and click).
- **Push a workspace to another monitor:** Press <kbd>Mod4</kbd>+<kbd>&lt;</kbd> / <kbd>Mod4</kbd>+<kbd>&gt;</kbd> (<kbd>Shift</kbd>+<kbd>,</kbd> / <kbd>Shift</kbd>+<kbd>.</kbd>) to swap the current workspace onto the adjacent monitor and move focus with it.
- **Move windows across monitors:** Send a window to whatever workspace is visible on the other monitor (<kbd>Mod4</kbd>+<kbd>Shift</kbd>+<kbd>1..0</kbd>), drag it across with <kbd>Mod4</kbd>+Left-drag, or mark it (<kbd>Space</kbd>), switch monitors, and swap (<kbd>s</kbd>) or move into a receptacle (<kbd>m</kbd>).
- **Cursor warping (optional):** Set `general { warp-cursor "monitor" }` in `config.kdl` if you want the pointer to jump to the newly focused monitor whenever you switch displays from the keyboard (or `"window"` to warp on every keyboard window focus change).

---

## Floating Layer

Every workspace maintains an independent floating layer on top of the tiled tree:

- **<kbd>Mod4</kbd>+<kbd>T</kbd>** (<kbd>Shift</kbd>+<kbd>t</kbd>): Toggle floating on the focused window.
- **<kbd>Mod4</kbd>+<kbd>t</kbd>**: Toggle focus between the tiled layer and the floating layer.
- **<kbd>Mod4</kbd>+Left-drag / Right-drag**: Move or resize floating windows directly.
- Dialog windows (`window-type="dialog"`) float automatically via the starter `window-rule`.

<div class="callout callout-note">
<strong>Per-workspace floating vs. the Ring:</strong> A floating window still belongs to a single workspace and sits beneath fullscreen apps. When you want a floating utility (a dropdown terminal, scratch notes, calculator, or music player) that follows you across <em>every</em> workspace—and even floats over fullscreen—use <strong>the Ring</strong>.
</div>

Next, let’s finish the tutorial with **[The Ring: Orthogonal Utility Overlay](09-ring.md)**.
