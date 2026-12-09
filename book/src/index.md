<div class="leaf-hero">
  <img src="assets/leaf.svg" alt="leaf logo" width="84" height="84" />
  <div>
    <h1>Welcome to <code>leaf</code></h1>
    <p><strong><code>leaf</code> is a Wayland tiling compositor inspired by <code>bspwm</code> and Vim.</strong></p>
  </div>
</div>

Hold <kbd>Mod4</kbd> for quick everyday chords, or latch into a modifier-free Layout mode to select windows and groups, open slots, and rearrange your workspace with a handful of single-key commands—configured declaratively in [KDL](https://kdl.dev/).

<div class="leaf-stepper" data-src="assets/demos/05-mark-move/steps.json" data-caption="Marking window [A], visually selecting siblings [B, C], opening a north receptacle, and moving [A] above them."></div>

## Where to Start

- **Curious what makes `leaf` different?** Read [Why `leaf`?](getting-started/why-leaf.md).
- **Want to try it right now?** Follow [Installation](getting-started/installation.md) (you can test `leaf` safely inside a nested window on your current desktop with `just run-nested`).
- **Ready to learn the interaction model?** Start the step-by-step [Tutorial](tutorial/01-quasi-mode.md)—each lesson builds one concept at a time with short, focused clips.
- **Looking up a keybind, config block, or `leafctl` command?** Jump straight to the [Reference](reference/keymap.md) section.

## Status & Expectations

<div class="callout callout-warn">
<strong>Early-Stage / Experimental:</strong> <code>leaf</code> is an independent, single-maintainer project and is <strong>not</strong> production-ready software. It is actively tested on two machines (an NVIDIA RTX 4070 Ti 4K desktop and a HiDPI fractional-scale laptop). Many other hardware features and protocols—such as touchscreens, graphics tablets, multi-GPU docks, and other GPU/distro combinations—are implemented on a best-effort basis with limited or no real-hardware testing. Expect rough edges, and please file an issue with logs if something breaks!
</div>
