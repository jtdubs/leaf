# 9. The Ring: Orthogonal Utility Overlay

Lessons 1–8 covered `leaf`’s **workspace tiling model**: canonical N-ary trees, receptacles, Visual slices, Marks, and workspaces. Alongside that system, `leaf` provides a second, completely **orthogonal** spatial layer called **the Ring**.

The Ring is a global circular carousel of floating utility windows—ideal for a dropdown terminal, scratchpad notes, calculator, password manager, or music player—that is **independent of workspaces**.

---

## Mental Model: Why a Ring Instead of a Scratchpad?

Traditional tiling window managers bolt on a "scratchpad" by hiding floating windows on a special hidden workspace, which often leads to awkward edge cases (multiple scratchpads piling on top of each other, getting lost behind fullscreen windows, or losing track of which window is active).

`leaf` models the Ring as its own top-level overlay:

- **Completely orthogonal to workspaces:** Ring windows do not belong to any workspace tree or per-workspace floating list.
- **One visible window at a time:** At most **one** Ring member is shown at any moment, centered on its monitor—rotate through the carousel whenever you need another utility.
- **Floats above everything:** The Ring renders above tiled windows, per-workspace floating windows, status bars, **and fullscreen apps**.

```text
Layer stack (top → bottom)
  1. Overlay shells (tofi) & popups
  2. ★ The Ring (at most 1 centered window — global, workspace-independent)
  3. Fullscreen window (per-workspace)
  4. Top bar (waybar, notifications)
  5. Floating layer (per-workspace)
  6. Tiled / Monocle tree (per-workspace)
```

---

## Everyday Ring Workflow

<div class="leaf-stepper" data-src="../assets/demos/09-ring-basics/steps.json" data-caption="Stashing windows into the Ring, toggling visibility, rotating between Ring members, and ejecting a window back to the tiled tree."></div>

### Default Ring Bindings

| Keys (in Layout / Quasi-Layout) | Action |
| :--- | :--- |
| <kbd>-</kbd> (`minus`) | **Toggle Ring visibility** — hide if visible on the focused monitor, or show/summon it here |
| <kbd>_</kbd> (`Shift+minus`) | **Toggle Ring membership** — stash the focused workspace window into the Ring, or eject the focused Ring window back into the active workspace |
| <kbd>[</kbd> / <kbd>]</kbd> | **Rotate Ring backward / forward** — cycles the carousel and automatically shows & focuses the Ring if hidden |

### How Membership & Ordering Work

- **Insertion order:** Adding a window with <kbd>Mod4</kbd>+<kbd>_</kbd> detaches it from its workspace and inserts it **immediately after** the current Ring slot, advancing the Ring to the newly added window.
- **Quiet stash vs. open-add:** By default (`ring-show-on-add #false`), stashing a window while the Ring is hidden tucks it away quietly without interrupting your workspace. Adding a window while the Ring is *already* visible keeps the Ring open and focuses the new window.
- **Ejecting back to tiling:** Pressing <kbd>Mod4</kbd>+<kbd>_</kbd> while a Ring window is focused ejects it back into your current workspace’s tiled tree and focuses it there.
- **Rotating from hidden:** You don’t need to press <kbd>-</kbd> before <kbd>[</kbd> or <kbd>]</kbd>—rotating automatically reveals and focuses the Ring on your current monitor.

---

## Across Workspaces & Over Fullscreen

Because the Ring is orthogonal to workspaces, it solves two workflows that per-workspace floating windows cannot:

1. **Cross-workspace reference:** Switching from Workspace `1` to Workspace `2` while the Ring is open leaves the Ring **visible and focused** right where it is—great for copying notes, running commands against multiple workspaces, or keeping a checklist in view.
2. **Peeking over fullscreen:** Summoning the Ring while an app is fullscreen (`F11`) floats the Ring window cleanly **above** the fullscreen surface without exiting fullscreen. Dismiss the Ring with <kbd>Mod4</kbd>+<kbd>-</kbd> and you’re right back in your fullscreen app.

<div class="leaf-stepper" data-src="../assets/demos/09-ring-orthogonal/steps.json" data-caption="Keeping a Ring window open across workspace switches, and summoning the Ring cleanly above a fullscreen window."></div>

---

## Multi-Monitor Summoning & Hotplug

The Ring lives globally across all monitors, and shows on at most one monitor at a time:

- **Summon to any monitor:** If the Ring is currently visible on Monitor A and you focus Monitor B, pressing <kbd>Mod4</kbd>+<kbd>-</kbd> (or <kbd>[</kbd> / <kbd>]</kbd>) **summons** the Ring onto Monitor B rather than hiding it.
- **Hide in place:** Pressing <kbd>Mod4</kbd>+<kbd>-</kbd> while focused on the monitor already displaying the Ring hides it.
- **Hotplug-safe:** Disconnecting the monitor currently displaying the Ring hides it cleanly without losing any Ring members—summon it immediately on any remaining display.

---

## Configuring & Automating the Ring

### Auto-Show on Add

If you prefer the Ring to pop open whenever you stash a window into it (even when hidden), opt in under `general`:

```kdl
general {
    ring-show-on-add #true
}
```

### Routing Apps Straight Into the Ring

Use `window-rule` with `ring #true` (and an optional `size`) so dedicated utility apps land directly in the Ring on launch:

```kdl
window-rule {
    match app-id="^dropdown-term$"
    ring #true
    size width=900 height=560
}

window-rule {
    match app-id="^org\\.gnome\\.Calculator$"
    ring #true
    size width=420 height=520
}
```

### Controlling the Ring via `leafctl`

Everything is also scriptable over IPC:

```bash
leafctl ring toggle
leafctl ring toggle-window
leafctl ring prev
leafctl ring next

# Inspect current Ring members
leafctl query windows --ring

# Route the next launched window into the Ring with a one-shot rule
leafctl rule add --one-shot --app-id "^foot$" --ring --size 900x560
```

---

## Try It Yourself

1. Open two tiled windows on Workspace `1`, then open a third terminal to act as your utility window.
2. Press <kbd>Mod4</kbd>+<kbd>_</kbd> to stash it into the Ring, then press <kbd>Mod4</kbd>+<kbd>-</kbd> to toggle it open and closed.
3. Switch to Workspace `2` (<kbd>Mod4</kbd>+<kbd>2</kbd>) while the Ring is open—notice it stays right in front of you.
4. Hide the Ring (<kbd>Mod4</kbd>+<kbd>-</kbd>), fullscreen a window (<kbd>Mod4</kbd>+<kbd>F11</kbd>), and summon the Ring again (<kbd>Mod4</kbd>+<kbd>-</kbd>) right on top of it.

---

## You’ve Got the Whole Grammar!

That’s the entire `leaf` interaction model:
- **Hold <kbd>Mod4</kbd>** for fast chords; **<kbd>Mod4</kbd>+<kbd>Esc</kbd>** to latch hands-free.
- **<kbd>i</kbd>/<kbd>a</kbd>/<kbd>O</kbd>/<kbd>o</kbd>** for receptacles, **<kbd>u</kbd>/<kbd>d</kbd>** for tree depth, **<kbd>v</kbd>** for Visual slices.
- **<kbd>Space</kbd>** for persistent Mark, **<kbd>s</kbd>/<kbd>m</kbd>/<kbd>/</kbd>/<kbd>=</kbd>** for structural surgery.
- **<kbd>z</kbd>** for edge-based Resize, and the exact same vocabulary on the mouse.
- **<kbd>1</kbd>.. <kbd>0</kbd>** for global workspaces across monitor viewports, and **<kbd>-</kbd>/<kbd>_</kbd>/<kbd>[</kbd>/<kbd>]</kbd>** for the orthogonal Ring overlay.

From here, check out the [Default Keymap Cheat Sheet](../reference/keymap.md), customize your [Configuration](../reference/configuration.md), or explore [Hardware & Desktop Guides](../guides/hardware.md).
