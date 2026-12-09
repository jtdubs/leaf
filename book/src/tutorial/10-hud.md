# 10. The HUD: Monitor-Anchored Overlay

Lesson 9 introduced **the Ring**—a focus-following, one-at-a-time utility carousel that pops above everything (including fullscreen apps). Alongside Workspaces and the Ring, `leaf` provides a third and final orthogonal window collection: **the HUD** (Heads-Up Display).

The HUD is a **physical-monitor-anchored, multi-window floating composition** for ambient, cross-cutting windows—Picture-in-Picture videos, live build dashboards, video calls, or countdown timers—that stay pinned to your monitor as you switch workspaces, while politely tucking underneath fullscreen apps and the Ring.

---

## Mental Model: Workspaces vs. The Ring vs. The HUD

Each of `leaf`’s three orthogonal collections serves a distinct role:

| Collection | Scope | Visibility | Layering | Ideal For |
| :--- | :--- | :--- | :--- | :--- |
| **Workspaces** | Virtual task space (global pool) | 1 workspace per monitor | Tiled / Monocle / Workspace Floating | Primary coding, browsing, and project layouts |
| **The Ring** | Global focus-following carousel | At most **1** centered window at a time | **Above** fullscreen & top bar | Modal utilities (dropdown terminal, calculator, notes) |
| **The HUD** | Anchored to a **physical monitor** | **Multiple** positioned floating windows | Above workspace floating; **below** top bar, fullscreen & Ring | Ambient/glanceable windows (PiP, calls, dashboards, timers) |

```text
Layer stack (top → bottom)
  1. Overlay shells (tofi) & popups
  2. The Ring (at most 1 centered window — above fullscreen)
  3. Fullscreen window (per-workspace)
  4. Top bar (waybar, notifications)
  5. ★ The HUD (multi-window, monitor-anchored — workspace-independent)
  6. Floating layer (per-workspace)
  7. Tiled / Monocle tree (per-workspace)
```

Because HUD windows live below `workspace.fullscreen`, entering fullscreen (`Mod4+F11`) cleanly occludes them—preserving full-screen immersion and direct scanout without requiring you to manually hide the HUD first.

---

## Everyday HUD Workflow

### Default HUD Bindings

| Keys (in Layout / Quasi-Layout) | Action |
| :--- | :--- |
| <kbd>p</kbd> | **Pin / unpin HUD window** (`hud-toggle-window`) — pin the focused window into the HUD on its current monitor, or unpin a HUD window back into the active workspace’s floating layer |
| <kbd>\\</kbd> (`backslash`) | **Toggle HUD visibility** (`hud-toggle`) — show or hide the entire HUD across all monitors as a unit **without stealing keyboard focus** |

### How Pinning, Focus & Visual Cues Work

- **Pinning (`Mod4+p`):** Detaches a tiled or floating window from its workspace (or from the Ring) and anchors it to the current physical monitor inside the HUD. By default (`hud-show-on-add #true`), pinning a window while the HUD is hidden automatically reveals the HUD.
- **Unpinning (`Mod4+p` on a HUD window):** Drops the window back into its monitor’s active workspace floating layer at its exact position and size, and focuses it there.
- **Non-intrusive show/hide (`Mod4+\`):** Toggling the HUD **on** reveals your pinned windows without stealing keyboard focus from your active workspace window. Toggling it **off** while a HUD window is focused falls back cleanly to your active workspace.
- **Clicking & focus handoff:** Click any HUD window to focus and raise it within the HUD. Switching workspaces, focusing a workspace window/monitor, entering fullscreen on that monitor, or summoning the Ring automatically hands focus back out of the HUD.
- **Unmistakable borders:** HUD windows render with dedicated **`hud-border`** (unfocused, default `#5E81AC`) and **`hud-focused-border`** (focused, default `#A3BE8C`) borders in **both** Passthrough and Layout modes (overridden only by `urgent-border`), so you can always tell at a glance which floating windows are pinned to the HUD versus owned by the current workspace.

---

## Physical-Monitor Anchoring, Cross-Monitor Drag & Hotplug

Unlike workspaces (which float freely across monitors) and the Ring (which follows your focus), every HUD window is anchored to a **physical display** (`hud_output`) with `workarea`-relative coordinates:

- **Cross-monitor drag:** Hold <kbd>Mod4</kbd> and left-drag any HUD window onto another monitor to re-anchor it to that display; <kbd>Mod4</kbd> + right-drag resizes it in place.
- **Disconnect fallback & automatic restore:** If a HUD window’s preferred monitor disconnects while another monitor is attached, `leaf` deterministically displays it on the first remaining monitor in canonical spatial order (clamped to its workarea) while remembering its original `hud_output`. When you plug that display back in, the window snaps right back where you left it.

---

## Configuring & Automating the HUD

### Auto-Show Behavior & Border Colors

Customize HUD auto-show behavior under `general` and border accents under `theme`:

```kdl
general {
    hud-show-on-add #true        // #false to pin quietly while the HUD is hidden
}

theme {
    hud-border "#5E81AC"         // Unfocused HUD window border
    hud-focused-border "#A3BE8C" // Focused HUD window border
}
```

### Routing Apps Straight Into the HUD

Use `window-rule` with `hud #true` (mutually exclusive with `ring #true`) to pin Picture-in-Picture windows or live dashboards automatically on launch:

```kdl
window-rule {
    match title="^Picture-in-Picture$"
    hud #true
    floating-rect x=1420 y=740 width=480 height=270
}

window-rule {
    match app-id="^dashboard-monitor$"
    hud #true
    size width=520 height=320
}
```

### Controlling the HUD via `leafctl`

Everything is scriptable over IPC:

```bash
# Toggle global HUD visibility (without stealing focus)
leafctl hud toggle

# Pin or unpin the focused (or explicitly targeted) window
leafctl hud toggle-window
leafctl hud toggle-window --window 42

# Inspect HUD visibility, focus, and pinned windows
leafctl query hud
leafctl query windows --hud

# Route the next launched window straight into the HUD with a one-shot rule
leafctl rule add --one-shot --app-id "^mpv$" --hud --floating-rect 1420,740,480x270
```

---

## Try It Yourself

1. Open a video or small terminal window on Workspace `1` and press <kbd>Mod4</kbd>+<kbd>p</kbd> to pin it to the HUD—notice its distinct HUD border color.
2. Position it in a corner with <kbd>Mod4</kbd> + left-drag and resize it with <kbd>Mod4</kbd> + right-drag.
3. Switch to Workspace `2` (<kbd>Mod4</kbd>+<kbd>2</kbd>)—your HUD window stays pinned right where you placed it while your keyboard focus stays on Workspace `2`.
4. Tap <kbd>Mod4</kbd>+<kbd>\\</kbd> twice to hide and reveal the HUD without losing focus on your workspace window, then press <kbd>Mod4</kbd>+<kbd>F11</kbd> on a workspace window to see the HUD tuck cleanly underneath fullscreen.

---

## You’ve Got the Whole Grammar!

That’s the entire `leaf` interaction model:
- **Hold <kbd>Mod4</kbd>** for fast chords; **<kbd>Mod4</kbd>+<kbd>Esc</kbd>** to latch hands-free.
- **<kbd>i</kbd>/<kbd>a</kbd>/<kbd>O</kbd>/<kbd>o</kbd>** for receptacles, **<kbd>u</kbd>/<kbd>d</kbd>** for tree depth, **<kbd>v</kbd>** for Visual slices.
- **<kbd>Space</kbd>** for persistent Mark, **<kbd>s</kbd>/<kbd>m</kbd>/<kbd>/</kbd>/<kbd>=</kbd>** for structural surgery.
- **<kbd>z</kbd>** for edge-based Resize, and the exact same vocabulary on the mouse.
- **<kbd>1</kbd>.. <kbd>0</kbd>** for global workspaces across monitor viewports, **<kbd>-</kbd>/<kbd>_</kbd>/<kbd>[</kbd>/<kbd>]</kbd>** for the orthogonal Ring overlay, and **<kbd>p</kbd>/<kbd>\\</kbd>** for the monitor-anchored HUD.

From here, check out the [Default Keymap Cheat Sheet](../reference/keymap.md), customize your [Configuration](../reference/configuration.md), or explore [Hardware & Desktop Guides](../guides/hardware.md).
