# 3. Latched Layout Mode

Holding <kbd>Mod4</kbd> is effortless for 1–3 keystrokes, but when you want to reorganize a workspace—opening slots, selecting groups, swapping, and resizing—holding a modifier down gets tiring.

`leaf` gives you a one-key escape hatch: **while holding <kbd>Mod4</kbd>, tap <kbd>Esc</kbd> to latch Layout mode.**

<figure class="demo-clip">
  <video autoplay loop muted playsinline controls>
    <source src="../assets/demos/03-latched-mode.mp4" type="video/mp4">
  </video>
  <figcaption>Latching Layout mode (<kbd>Mod4</kbd>+<kbd>Esc</kbd>), navigating and opening/closing slots modifier-free, and stepping back to Passthrough (<kbd>Esc</kbd>).</figcaption>
</figure>

---

## The Mode Lifecycle

```text
                    hold Mod4
  ┌─────────────┐ ─────────────► ┌──────────────┐
  │ Passthrough │                │ Quasi-Layout │ ──┐
  │  (default)  │ ◄───────────── │ (Mod4 held)  │   │ tap Esc while Mod4 held
  └─────────────┘  release Mod4  └──────────────┘   │ (latches hands-free!)
         ▲                                          ▼
         │ tap Esc                     ┌───────────────────┐
         │                             │  Latched Layout   │
         └──────────────────────────── │ (modifier-free)   │
                                       └───────────────────┘
                                          ▲             │
                                  Esc     │             │ v (Visual) / z (Resize)
                                          │             ▼
                                       ┌───────────────────┐
                                       │  Visual / Resize  │
                                       │     Submode       │
                                       └───────────────────┘
```

### Key Rules to Remember

1. **Preserves everything on latch:** If you’re already halfway through a sequence while holding <kbd>Mod4</kbd> and decide you want both hands free, tapping <kbd>Esc</kbd> latches Layout mode *without* losing your current selection, tree depth, or Mark.
2. **Submodes auto-latch:** Entering **Visual** (<kbd>v</kbd>) or **Resize** (<kbd>z</kbd>) while holding <kbd>Mod4</kbd> automatically latches hands-free, so you can release <kbd>Mod4</kbd> immediately.
3. **<kbd>Esc</kbd> always steps back one level:**
   - From **Visual** or **Resize** → back to **Latched Layout**.
   - From **Latched Layout** → back to **Passthrough**.
4. **Never gets stuck:** VT switches, screen locking (`ext-session-lock-v1`), and config reloads always reset the mode stack cleanly to Passthrough.

---

## Visual Legibility at a Glance

Modal window management only feels safe when you can tell what mode you’re in without looking at a status bar. `leaf` draws distinct, always-visible borders whenever you leave Passthrough (even if `smart-borders` or `border-width 0` hides borders during normal typing):

| Visual Cue | Default Color | Meaning |
| :--- | :--- | :--- |
| <span class="mode-badge mode-layout">Layout</span> | `#81A1C1` (steel blue) | Active Layout or Quasi-Layout selection |
| <span class="mode-badge mode-visual">Visual</span> | `#B48EAD` (purple) | Visual slice selection active |
| <span class="mode-badge mode-resize">Resize</span> | `#D08770` (orange) | Resize mode active |
| <span class="mode-badge mode-edge">Resize Edge</span> | `#88C0D0` (cyan) | Currently grabbed edge/divider in Resize mode |
| <span class="mode-badge mode-mark">Mark</span> | `#EBCB8B` (gold) | Persistent Mark (stays visible even in Passthrough) |

Unfocused windows and empty receptacles also get a subtle outline (`mode-unfocused-border`) while in any mode so you can always see the exact tree boundaries.

---

## Try It Yourself

1. Press <kbd>Mod4</kbd>+<kbd>Esc</kbd> and release both keys. Notice the blue <span class="mode-badge mode-layout">Layout</span> border stays on.
2. Tap <kbd>h</kbd>, <kbd>l</kbd>, <kbd>a</kbd>, <kbd>x</kbd> with no modifiers held.
3. Tap <kbd>Esc</kbd> to return to Passthrough.

Now that you can move around hands-free, let’s select **groups of windows** using tree depth and Visual slices.
