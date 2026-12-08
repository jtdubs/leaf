# 5. Mark, Move & Swap

Now everything comes together. With a **Cursor** (your active selection) and a **Mark** (a second, persistent selection), you can rearrange any window, subtree, or sibling slice across your workspace—or even across different workspaces—in a handful of keystrokes.

---

## The Persistent Mark (`Space`)

Press <kbd>Space</kbd> in Layout or Visual mode to drop a **Mark** on your current selection:

- A gold <span class="mode-badge mode-mark">Mark</span> border highlights the marked window, subtree, or slice.
- **Persistent:** The Mark stays active even if you release <kbd>Mod4</kbd>, exit Layout mode, or switch to another workspace!
- **Toggle:** Pressing <kbd>Space</kbd> on the already-marked target clears it. Pressing <kbd>Space</kbd> elsewhere moves the Mark to the new target.
- **Consumed on use:** Applying a binary verb (<kbd>s</kbd> swap or <kbd>m</kbd> move) executes the operation and automatically clears the Mark.

---

## Moving with Receptacles (`Space` → `i`/`a`/`O`/`o` → `m`)

Suppose you have a 4-column strip `H[ A, B, C, D ]` and want to move window `A` **above** the pair `[B, C]`.

In Layout mode, starting on `A`:

1. <kbd>Space</kbd> — mark `A` (gold border).
2. <kbd>l</kbd> — move cursor to `B`.
3. <kbd>v</kbd>, <kbd>l</kbd> — visually select `[B, C]` (purple border).
4. <kbd>O</kbd> — open a north receptacle wrapping `[B, C]`.
5. <kbd>m</kbd> — move the marked `A` into the focused receptacle!

Result: `H[ V[ A, H[B, C] ], D ]`. `A`’s old column collapses cleanly, and the Mark clears automatically.

<figure class="demo-clip">
  <video autoplay loop muted playsinline controls>
    <source src="../assets/demos/05-mark-move.mp4" type="video/mp4">
  </video>
  <figcaption>Full workflow: Mark <code>[A]</code> → Visual select <code>[B, C]</code> → open North receptacle (<kbd>O</kbd>) → Move (<kbd>m</kbd>).</figcaption>
</figure>

---

## Swapping Subtrees, Rotating & Equalizing (`u` → `Space` → `s` → `/` → `=`)

Binary verbs work identically on whole subtrees. Suppose you have `H[ V[A, B], C ]` and want to swap the entire `V[A, B]` stack with `C`, then flatten it into a 3-column strip:

1. Starting on `A`, tap <kbd>u</kbd> to select the parent split `V[A, B]`.
2. Tap <kbd>Space</kbd> to mark `V[A, B]`.
3. Tap <kbd>l</kbd> to move to `C`.
4. Tap <kbd>s</kbd> to **swap** `C` ↔ `V[A, B]` in place → `H[ C, V[A, B] ]`.
5. Tap <kbd>l</kbd>, <kbd>u</kbd> to select `V[A, B]` again.
6. Tap <kbd>/</kbd> to **rotate 90°** — because `V[A, B]` turns horizontal inside a horizontal parent, `leaf` automatically normalizes it into a flat strip `H[ C, A, B ]`!
7. Tap <kbd>=</kbd> to **equalize** weights back to `33% / 33% / 33%`.

<figure class="demo-clip">
  <video autoplay loop muted playsinline controls>
    <source src="../assets/demos/06-subtree-swap.mp4" type="video/mp4">
  </video>
  <figcaption>Selecting parent <code>V[A, B]</code> (<kbd>u</kbd>), marking it (<kbd>Space</kbd>), swapping with <code>[C]</code> (<kbd>s</kbd>), rotating 90° (<kbd>/</kbd>), and equalizing (<kbd>=</kbd>).</figcaption>
</figure>

---

## Cross-Workspace Mark

Because the Mark persists across workspace switches, you can:
1. Mark a window or subtree on Workspace `1` (<kbd>Mod4</kbd>+<kbd>Space</kbd>).
2. Switch to Workspace `2` (<kbd>Mod4</kbd>+<kbd>2</kbd>).
3. Either swap it with a window there (<kbd>Mod4</kbd>+<kbd>s</kbd>) or open a receptacle (<kbd>a</kbd>/<kbd>o</kbd>) and pull it straight in (<kbd>m</kbd>)!

Next, let’s look at **Resize Mode** and how the **mouse** speaks the exact same grammar.
