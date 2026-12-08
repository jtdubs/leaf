# Welcome to `leaf`

**`leaf`** is a selection-first, modal Wayland tiling compositor written in Rust on [Smithay](https://github.com/Smithay/smithay).

It combines the spatial clarity of `bspwm`, the **noun → verb** editing ergonomics of modal editors like Vim and Kakoune, and declarative [KDL](https://kdl.dev/) configuration—built around a **canonical alternating N-ary tiling tree**, a **global workspace pool**, and a **`Mod4` quasi-mode** that scales smoothly from single-keystroke chords to modifier-free layout surgery.

<figure class="demo-clip">
  <video autoplay loop muted playsinline controls poster="assets/demos/hero-preview.png">
    <source src="assets/demos/05-mark-move.mp4" type="video/mp4">
  </video>
  <figcaption>Marking window <code>[A]</code>, visually selecting siblings <code>[B, C]</code>, opening a north receptacle, and moving <code>[A]</code> above them in six modifier-free keystrokes.</figcaption>
</figure>

## Where to Start

- **Curious what makes `leaf` different?** Read [Why `leaf`?](getting-started/why-leaf.md).
- **Want to try it right now?** Follow [Installation](getting-started/installation.md) (you can test `leaf` safely inside a nested window on your current desktop with `just run-nested`).
- **Ready to learn the interaction model?** Start the step-by-step [Tutorial](tutorial/01-quasi-mode.md)—each lesson builds one concept at a time with short, focused clips.
- **Looking up a keybind, config block, or `leafctl` command?** Jump straight to the [Reference](reference/keymap.md) section.

## Status

`leaf` is daily-driver ready for native Wayland and XWayland sessions, tested on both **NVIDIA RTX 4070 Ti 4K desktops** (explicit sync) and **HiDPI fractional-scale laptops** (`1.5x`/`2x` with zero 1px seams, touchpad gestures, and lid-switch handling).
