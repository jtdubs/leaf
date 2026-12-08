# 2. Receptacles & N-ary Splits

When you just hit <kbd>Mod4</kbd>+<kbd>Return</kbd>, `leaf` splits along the longest side automatically. That’s great for quick terminals—but when you want a specific layout, `leaf` gives you **Receptacles**: empty, focused structural slots that show you *exactly* where the next window will go.

<figure class="demo-clip">
  <video autoplay loop muted playsinline controls>
    <source src="../assets/demos/02-receptacles.mp4" type="video/mp4">
  </video>
  <figcaption>Opening receptacles with <kbd>a</kbd> and <kbd>o</kbd>, launching terminals into them, and watching a 3-column N-ary strip normalize automatically to 33% / 33% / 33%.</figcaption>
</figure>

---

## Opening a Receptacle

In Layout mode (holding <kbd>Mod4</kbd>, or latched), four Vim-inspired keys open an empty receptacle next to your current selection and immediately focus it:

| Key | Mnemonic | Opens receptacle… |
| :--- | :--- | :--- |
| <kbd>i</kbd> | **i**nsert before | **West** (left) |
| <kbd>a</kbd> | **a**ppend after | **East** (right) |
| <kbd>O</kbd> | **O**pen above | **North** (above) |
| <kbd>o</kbd> | **o**pen below | **South** (below) |

Once a receptacle is focused:
- Launching any app (<kbd>Return</kbd> for terminal, <kbd>r</kbd> for app launcher) **fills that receptacle in place**.
- Pressing <kbd>x</kbd> deletes the empty receptacle cleanly.
- You can also move an existing window into a receptacle (we’ll cover that in [Lesson 5: Mark, Move & Swap](05-mark-move-swap.md)).

### Quick Chord Example

Want a terminal *below* your current window? Hold <kbd>Mod4</kbd>, tap <kbd>o</kbd>, tap <kbd>Return</kbd>, release <kbd>Mod4</kbd>.

---

## Why N-ary Strips Beat Binary Trees

In a classic binary-tree tiler (`bspwm`), opening a window to the east twice creates nested binary splits:

```text
Binary tree (lopsided):     H[ A (50%),  H[ B (25%), C (25%) ] ]
```

In `leaf`, consecutive splits along the **same axis** automatically normalize into a flat **N-ary strip**:

```text
leaf N-ary tree (even):     H[ A (33%),  B (33%),  C (33%) ]
```

And if you then open a receptacle **south** of `C` (`o`), only `C` splits vertically—the parent stays a clean 3-column horizontal strip:

```text
H[ A,  B,  V[ C, D ] ]
```

Every split container strictly alternates axes (`Horizontal` children inside `Vertical`, `Vertical` children inside `Horizontal`), so your tree never accumulates invisible redundant nesting.

---

## Try It Yourself

1. Start with one terminal `[A]`.
2. Hold <kbd>Mod4</kbd>, tap <kbd>a</kbd>, tap <kbd>Return</kbd> → two even columns `[A | B]`.
3. Hold <kbd>Mod4</kbd>, tap <kbd>a</kbd>, tap <kbd>Return</kbd> → three even columns `[A | B | C]`.
4. Hold <kbd>Mod4</kbd>, tap <kbd>o</kbd>, tap <kbd>Return</kbd> → `[D]` opens cleanly below `[C]`.

Next, let’s learn how to let go of <kbd>Mod4</kbd> completely with **Latched Layout Mode**.
