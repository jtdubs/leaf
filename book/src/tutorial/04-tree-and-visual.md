# 4. Tree Depth & Visual Slices

Everything so far targeted a single window (a *leaf*). The real power of `leaf` begins when your cursor targets a **container** (a parent split) or a **contiguous slice of siblings**—and every verb (`i`/`a`/`O`/`o`, `/`, `=`, `s`, `m`) works on that group as a single unit.

<figure class="demo-clip">
  <video autoplay loop muted playsinline controls>
    <source src="../assets/demos/04-tree-and-visual.mp4" type="video/mp4">
  </video>
  <figcaption>Sticky-depth navigation (<kbd>u</kbd>/<kbd>d</kbd> + <kbd>h</kbd>/<kbd>l</kbd>) followed by Visual slice selection (<kbd>v</kbd>, <kbd>l</kbd>) and 90° rotation (<kbd>/</kbd>).</figcaption>
</figure>

---

## Walking Up and Down the Tree (`u` / `d`)

Suppose your workspace looks like this:

```text
┌─────────┬─────────┐
│    A    │         │
├─────────┤    C    │      Tree:  H[ V[A, B], C ]
│    B    │         │
└─────────┴─────────┘
```

Starting with cursor on `A` in Layout mode:
- Tap <kbd>u</kbd> (**u**p) — your selection expands to the parent split `V[A, B]`. The blue border now wraps both `A` and `B` together.
- Tap <kbd>d</kbd> (**d**own) — steps back down to the most recently used child (`A`).

### Sticky-Depth Navigation

Notice something subtle about `H[ V[A, B], C ]`: `V[A, B]` and `C` are siblings at depth 1, while `A` and `B` are leaves at depth 2.

In naive geometric tilers, selecting `V[A, B]`, moving right to `C`, and moving left again drops you onto `A` instead of `V[A, B]`. `leaf` fixes this with **sticky navigation depth**:

- When you step up with <kbd>u</kbd>, `leaf` remembers your elevated depth.
- Pressing <kbd>l</kbd> moves from `V[A, B]` → `C`.
- Pressing <kbd>h</kbd> moves symmetrically back from `C` → `V[A, B]`!
- Exiting Layout mode (releasing <kbd>Mod4</kbd> or pressing <kbd>Esc</kbd>) automatically collapses an elevated selection back to its most recently used leaf window so your keyboard always has a real app to type into.

<div class="callout">
<strong>Safety rule:</strong> Pressing <kbd>x</kbd> (close) while an internal split or slice is selected is intentionally a <strong>no-op</strong>, so you can never accidentally close a whole group of windows with one stray keystroke.
</div>

---

## Visual Mode: Selecting Any Contiguous Slice (`v`)

What if you have a 4-column strip `H[ A, B, C, D ]` and want to operate on **just `[B, C]`**—not a single window, and not the entire 4-column split?

Enter **Visual mode** with <kbd>v</kbd> (or <kbd>V</kbd>):

1. Move cursor to `B`.
2. Tap <kbd>v</kbd> — the border turns purple (<span class="mode-badge mode-visual">Visual</span>), anchoring a slice at `B`.
3. Tap <kbd>l</kbd> — the slice extends east to cover **`[B, C]`**!
4. Tap <kbd>h</kbd> — contracts back to `B` (or extends west to `[A, B]`).

### Why Visual Mode Is Always Valid

Visual mode only moves along the parent container’s axis (`h`/`l` in a horizontal strip, `j`/`k` in a vertical stack). Moving orthogonal to the parent axis is a no-op. That guarantees **every Visual selection is a valid structural unit**—never an awkward L-shaped set of windows that can’t be wrapped or moved.

And if you extend a slice to cover *all* children of the parent (`[A, B, C, D]`), `leaf` automatically canonicalizes it into the parent split itself.

### Verbs Available Right Inside Visual Mode

Once your slice `[B, C]` is highlighted in purple, you can act on it directly without even leaving Visual mode:
- <kbd>i</kbd> / <kbd>a</kbd> / <kbd>O</kbd> / <kbd>o</kbd> — open a receptacle W / E / N / S *wrapping* `[B, C]`
- <kbd>Space</kbd> — toggle a persistent **Mark** on `[B, C]`
- <kbd>/</kbd> — rotate `[B, C]` 90° (turns two side-by-side columns into a vertical stack!)
- <kbd>=</kbd> — equalize weights across `[B, C]`
- <kbd>s</kbd> — swap `[B, C]` with the current Mark
- <kbd>Esc</kbd> — return to Layout mode

---

## Try It Yourself

1. Open four terminals in a row: `H[ A, B, C, D ]`.
2. Latch Layout mode (<kbd>Mod4</kbd>+<kbd>Esc</kbd>) and focus `B`.
3. Press <kbd>v</kbd> then <kbd>l</kbd> to highlight `[B, C]` in purple.
4. Press <kbd>/</kbd> to rotate `[B, C]` into a vertical stack right in the middle of the strip: `H[ A, V[B, C], D ]`!
5. Press <kbd>u</kbd> / <kbd>d</kbd> and <kbd>h</kbd> / <kbd>l</kbd> to feel sticky-depth navigation.

Next, let’s combine **Mark**, **Visual slices**, and **Receptacles** to perform effortless layout surgery.
