# 7. Workspaces, Monitors & Scratchpad

## Monitors as Viewports

In `leaf`, workspaces live in a **global pool** rather than being permanently owned by a monitor. Each physical monitor is simply a **viewport** displaying one workspace from the pool.

<figure class="demo-clip">
  <video autoplay loop muted playsinline controls>
    <source src="../assets/demos/08-workspaces.mp4" type="video/mp4">
  </video>
  <figcaption>Switching workspaces (<kbd>1</kbd>/<kbd>2</kbd>), sending windows across workspaces (<kbd>Shift</kbd>+<kbd>2</kbd>), toggling floating (<kbd>T</kbd>), and Monocle mode (<kbd>f</kbd>).</figcaption>
</figure>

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

## Scratchpad Drawer

`leaf` includes a global **scratchpad** drawer for windows you want to summon and hide from any workspace (like a dropdown terminal, notes app, or music player).

You can bind scratchpad actions in `config.kdl`:

```kdl
mode "layout" {
    Shift+minus { scratchpad-move }     // Send focused window to scratchpad
    minus       { scratchpad-toggle }   // Toggle top scratchpad window on current workspace
    Ctrl+minus  { scratchpad-show }     // Cycle / show next scratchpad window
}
```

Or route an app straight to the scratchpad on launch with a `window-rule`:

```kdl
window-rule {
    match app-id="^dropdown-term$"
    scratchpad #true
}
```

---

## You’ve Got the Whole Grammar!

That’s the entire `leaf` interaction model:
- **Hold <kbd>Mod4</kbd>** for fast chords; **<kbd>Mod4</kbd>+<kbd>Esc</kbd>** to latch hands-free.
- **<kbd>i</kbd>/<kbd>a</kbd>/<kbd>O</kbd>/<kbd>o</kbd>** for receptacles, **<kbd>u</kbd>/<kbd>d</kbd>** for tree depth, **<kbd>v</kbd>** for Visual slices.
- **<kbd>Space</kbd>** for persistent Mark, **<kbd>s</kbd>/<kbd>m</kbd>/<kbd>/</kbd>/<kbd>=</kbd>** for structural surgery.
- **<kbd>z</kbd>** for edge-based Resize, and the exact same vocabulary on the mouse.

From here, check out the [Default Keymap Cheat Sheet](../reference/keymap.md), customize your [Configuration](../reference/configuration.md), or explore [Hardware & Desktop Guides](../guides/hardware.md).
