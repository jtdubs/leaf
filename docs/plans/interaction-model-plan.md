# Interaction Model Implementation Plan

Execution plan for implementing the modal + `Mod4` quasi-mode interaction model specified in [docs/interaction-model.md](../interaction-model.md).

Batches are ordered topologically along crate boundaries (`leaf-core` → `leaf-ipc`/`leaf-config`/`leafctl` → `leaf` shell & renderer) so every landed batch keeps the workspace compiling and all tests green.

---

- [ ] **Batch 1: Pure `leaf-core` Mark, Sticky-Depth Navigation, Visual/Resize Primitives & Marquee LCA**
  - **Scope & Primary Files**:
    - `crates/leaf-core/src/state.rs`, `workspace.rs`, `focus.rs`, `tree_ops.rs`, `action.rs`, `types.rs`, `effect.rs`, `layout.rs`
    - `crates/leaf-core/tests/` (unit tests + `proptest` state-machine invariants)
  - **Key Invariants / Acceptance Criteria**:
    - **Persistent `Mark`**: Add workspace-scoped/global `mark: Option<MarkTarget>` (`TiledNode` or `TiledSlice` with owning `WorkspaceId`). Implement `ToggleMark` (`Space`, `Space` clears from anywhere) and `ClearMark`. Maintain referential integrity across node removal, collapse, and normalization (verified via `proptest`).
    - **Binary structural verbs**:
      - `SwapWithMark` (`s`): Swaps `focused_target` and `mark` in place (cycle-guarded, supports cross-workspace swap), consumes mark; no-op when no mark is set.
      - `MoveMarkToFocused` (`m`): Moves marked node/subtree into a focused `Receptacle` and collapses its old parent cleanly, consumes mark; no-op when no mark is set or cursor is not a receptacle.
    - **Directional receptacle splits**: `OpenReceptacle { direction }` (`i`/`a`/`O`/`o`) splits the current selection (`Leaf`, `Split`, or `TiledSlice`) on West/East/North/South with a new `Receptacle` and focuses it.
    - **Sticky-depth navigation**: Track `navigation_depth: Option<usize>` on workspace focus state. `FocusParent` (`u`) sets depth; directional `Focus` preserves depth symmetrically across uneven trees (e.g. `H[ V[A, B], C ]`); `FocusChild` (`d`) steps toward MRU descendant and clears depth at leaves; `CollapseToLeaf` snaps elevated `Split`/`TiledSlice` selections back to MRU leaf on mode exit while preserving `mark`.
    - **Visual slice mode**: `VisualStart`, `VisualMove { direction }` (strictly constrained to `parent.axis`, promoting to `TiledNode(parent)` when full, no-op off-axis), `VisualExit`.
    - **Resize edge mode**: Track `resize_edge: Option<Direction>` on workspace/state; `ResizeAutoEdge` picks first movable edge (`east` → `west` → `south` → `north`); `ResizeSelectEdge { direction }` selects an edge; `ResizePushEdge { direction, delta_px }` pushes the active edge in the literal direction (no-op on orthogonal directions).
    - **Marquee LCA query**: Pure helper `select_marquee(monitor_id, rect) -> Option<FocusTarget>` computing the minimal covering `TiledNode` or `TiledSlice` for all tiled leaves intersecting `rect`, plus `SetFocusTarget`.
  - **Verification Tier**: `Tier 1: Host` (`just presubmit`, including `proptest` invariants covering mark repair, sticky-depth symmetry, visual slice canonicalization, and marquee LCA).
  - **Suggested Worktree Name**: `.worktrees/core-interaction-model`

- [ ] **Batch 2: IPC Protocol, KDL Config Schema & `leafctl` CLI Wiring**
  - **Scope & Primary Files**:
    - `crates/leaf-ipc/src/action.rs`, `protocol.rs`, `snapshot.rs`
    - `crates/leaf-config/src/schema.rs`, `parser.rs`, `validate.rs`, `tests/fixtures/daily-driver.kdl`
    - `crates/leafctl/src/`
  - **Key Invariants / Acceptance Criteria**:
    - `leaf-ipc`: Wire all new `CoreAction` variants and `ShellAction` mode controls (`LatchNormal`, `StepBackMode`, `EnterMode` for `normal`/`visual`/`resize`). Extend `FocusSnapshot` / `WorkspaceSnapshot` with `mark`, `resize_edge`, and `navigation_depth` metadata so `leafctl query` and `waybar` scripts can inspect live state.
    - `leaf-config`: Add declarative `quasi-modifier` config (default `"Mod4"`) binding a named mode (default `"normal"`) to quasi-mode activation, plus submode declarations (`visual`, `resize`) and action names (`toggle-mark`, `clear-mark`, `swap-mark`, `move-mark`, `open-receptacle`, `collapse-to-leaf`, `visual-start`, `visual-move`, `resize-select-edge`, `resize-push-edge`, etc.). Validate mode references and modifier names; update `daily-driver.kdl` to the cohesive default keymap (`h/j/k/l`, `u/d`, `Tab`, `v`, `Space`, `i/a/O/o`, `s`, `m`, `r`, `=`, `R`, `x`, `F11`, `z`, `t`/`T`, `1..9`, `Return`).
    - `leafctl`: Add CLI subcommands (`node mark`, `node open-receptacle <dir>`, `node swap --mark`, `node move --mark`) and verify offline `leafctl validate` against updated fixtures.
  - **Verification Tier**: `Tier 1: Host` (`just presubmit`).
  - **Suggested Worktree Name**: `.worktrees/ipc-config-interaction-model`

- [ ] **Batch 3: Smithay Quasi-Mode Engine, Unified Pointer Gestures & Visual Overlays**
  - **Scope & Primary Files**:
    - `crates/leaf/src/input/keybinds.rs`, `crates/leaf/src/input/pointer.rs`, `crates/leaf/src/state.rs`, `crates/leaf/src/config_reload.rs`
    - `crates/leaf/src/render/mod.rs`, `crates/leaf/src/render/geometry.rs`
    - `crates/leaf/tests/headless_input.rs`, `crates/leaf/tests/` (offscreen pixel-assertion render tests)
  - **Key Invariants / Acceptance Criteria**:
    - **Quasi-mode + Latched Normal engine**:
      - Holding `quasi-modifier` (`Mod4`, respecting `--nested-mod`) enters `Quasi-Normal` without leaking keys to clients; releasing returns to `Passthrough`, invokes `CollapseToLeaf` (preserving `Mark`), and emits `mode_changed`.
      - Pressing `Esc` while in `Quasi-Normal` latches into `Latched Normal` preserving selection, `navigation_depth`, submode (`Visual`/`Resize`), and `Mark`.
      - In latched modes, `Esc` steps back one level (`Visual`/`Resize` → `Normal` → `Passthrough`).
      - VT switch, session lock, and config reload cleanly reset quasi/latched mode state.
    - **Unified mouse vocabulary** (identical when `Mod4` is held or in Latched Normal):
      - Left-click selects leaf; scroll wheel steps `u`/`d` up/down tree (suppressed from clients); middle-click toggles `Mark`; left-drag triggers commit-on-drop preview; `Shift` + left-drag performs live marquee range selection via `select_marquee`; right-drag resizes divider/floating window.
    - **Visual legibility overlays**:
      - Render distinct outline/tint for elevated `Split`/`TiledSlice` selections and focused `Receptacle`.
      - Render persistent high-contrast `Mark` border/badge (visible in Passthrough until consumed/cleared).
      - Render bright edge highlight bar on the active `resize_edge` in Resize mode.
      - Render subtle mode accent + emit `mode_changed` (`default`, `normal`, `visual`, `resize`).
    - **Tests**: Headless `wayland-client` input tests covering quasi-mode press/release, `Mod4+Esc` latch, `Visual`/`Resize` submodes, scroll-wheel tree nav, middle-click mark, and `Shift`-drag marquee; offscreen `GlesRenderer` pixel-assertion tests verifying elevated selection outline, persistent mark border, and resize edge highlight.
  - **Verification Tier**: `Tier 2: Headless/Nested Wayland` (`just presubmit` + headless integration & offscreen pixel-assertion render tests + nested `winit` smoke check).
  - **Suggested Worktree Name**: `.worktrees/shell-interaction-model`
