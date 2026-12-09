# 8. Workspaces, Monitors & The Ring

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

### Workspace Bindings

| Keys (in Layout / Quasi-Layout) | Action |
| :--- | :--- |
| <kbd>1</kbd>.. <kbd>9</kbd>, <kbd>0</kbd> | Focus workspace `1`..`10` |
| <kbd>Shift</kbd>+<kbd>1</kbd>.. <kbd>9</kbd>, <kbd>Shift</kbd>+<kbd>0</kbd> | Move focused window/selection to workspace `1`..`10` |
| <kbd>f</kbd> | Toggle **Monocle** mode (active window fills the workspace; `h/j/k/l` or `Tab` cycles) |

---

## Floating Layer

Every workspace maintains an independent floating layer on top of the tiled tree:

- **<kbd>Mod4</kbd>+<kbd>T</kbd>** (<kbd>Shift</kbd>+<kbd>t</kbd>): Toggle floating on the focused window.
- **<kbd>Mod4</kbd>+<kbd>t</kbd>**: Toggle focus between the tiled layer and the floating layer.
- **<kbd>Mod4</kbd>+Left-drag / Right-drag**: Move or resize floating windows directly.
- Dialog windows (`window-type="dialog"`) float automatically via the starter `window-rule`.

---

## The Ring

`leaf` includes a global **Ring** — a circular overlay of floating utility windows (like a dropdown terminal, notes app, calculator, or music player) that is completely **orthogonal to workspaces**.

- At most **one** Ring window is visible at a time, centered on its monitor above both tiled/floating windows and fullscreen apps.
- Switching workspaces leaves the Ring's visibility and focus intact so you can reference a Ring window across any workspace.
- On multi-monitor setups, focusing another monitor and pressing <kbd>Mod4</kbd>+<kbd>-</kbd> summons the Ring to that monitor; pressing <kbd>Mod4</kbd>+<kbd>-</kbd> again on the same monitor hides it.

### Default Ring Bindings

| Keys (in Layout / Quasi-Layout) | Action |
| :--- | :--- |
| <kbd>-</kbd> (`minus`) | **Toggle Ring visibility** (hide if visible on focused monitor, or show/summon it here) |
| <kbd>_</kbd> (`Shift+minus`) | **Toggle Ring membership** (add focused window to the Ring, or eject a Ring window back into the active workspace) |
| <kbd>[</kbd> / <kbd>]</kbd> | **Rotate Ring backward / forward** (automatically shows and focuses the Ring if hidden) |

By default, adding a window while the Ring is hidden stashes it quietly (`ring-show-on-add #false`); adding a window while the Ring is already visible keeps the Ring open and focuses the newly added window. You can opt into auto-showing on add in `general`:

```kdl
general {
    ring-show-on-add #true
}
```

Or route an app straight into the Ring on launch with a `window-rule`:

```kdl
window-rule {
    match app-id="^dropdown-term$"
    ring #true
}
```

---

## You’ve Got the Whole Grammar!

That’s the entire `leaf` interaction model:
- **Hold <kbd>Mod4</kbd>** for fast chords; **<kbd>Mod4</kbd>+<kbd>Esc</kbd>** to latch hands-free.
- **<kbd>i</kbd>/<kbd>a</kbd>/<kbd>O</kbd>/<kbd>o</kbd>** for receptacles, **<kbd>u</kbd>/<kbd>d</kbd>** for tree depth, **<kbd>v</kbd>** for Visual slices.
- **<kbd>Space</kbd>** for persistent Mark, **<kbd>s</kbd>/<kbd>m</kbd>/<kbd>/</kbd>/<kbd>=</kbd>** for structural surgery.
- **<kbd>-</kbd>/<kbd>_</kbd>/<kbd>[</kbd>/<kbd>]</kbd>** for the global Ring overlay.
- **<kbd>z</kbd>** for edge-based Resize, and the exact same vocabulary on the mouse.

From here, check out the [Default Keymap Cheat Sheet](../reference/keymap.md), customize your [Configuration](../reference/configuration.md), or explore [Hardware & Desktop Guides](../guides/hardware.md).
