# Welcome to `leaf`

**`leaf` is a Wayland tiling compositor inspired by `bspwm` and Vim.**

Hold <kbd>Mod4</kbd> for quick everyday chords, or latch into a modifier-free Layout mode to select windows and groups, open slots, and rearrange your workspace with a handful of single-key commands—configured declaratively in [KDL](https://kdl.dev/).

<div class="leaf-stepper" data-src="assets/demos/05-mark-move/steps.json" data-caption="Marking window [A], visually selecting siblings [B, C], opening a north receptacle, and moving [A] above them."></div>

## Where to Start

- **Curious what makes `leaf` different?** Read [Why `leaf`?](getting-started/why-leaf.md).
- **Want to try it right now?** Follow [Installation](getting-started/installation.md) (you can test `leaf` safely inside a nested window on your current desktop with `just run-nested`).
- **Ready to learn the interaction model?** Start the step-by-step [Tutorial](tutorial/01-quasi-mode.md)—each lesson builds one concept at a time with short, focused clips.
- **Looking up a keybind, config block, or `leafctl` command?** Jump straight to the [Reference](reference/keymap.md) section.

## Status

`leaf` is daily-driver ready for native Wayland and XWayland sessions, tested on both **NVIDIA RTX 4070 Ti 4K desktops** (explicit sync) and **HiDPI fractional-scale laptops** (`1.5x`/`2x` with zero 1px seams, touchpad gestures, and lid-switch handling).
