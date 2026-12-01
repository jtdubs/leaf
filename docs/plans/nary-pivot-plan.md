# Work Plan: Canonical Alternating N-ary Split Tree & Contiguous Slice Selection Pivot

Operational work plan to pivot `leaf`'s tiling tree from strict binary BSP to a **Canonical Alternating N-ary Split Tree** with **auto-equalizing strip insertion**, **contiguous slice selection** (`TiledSlice`), and **local N-ary divider dragging**, per [docs/bsp-model.md](../bsp-model.md) and [docs/config-and-ipc.md](../config-and-ipc.md).

Under Zero Backwards Compatibility, `leaf-core` and all downstream touchpoints (`leaf-ipc`, `leaf-config`, `leafctl`, and `leaf`) are updated in lockstep in a single atomic batch so the workspace never passes through a broken intermediate state.

---

- [ ] **Batch 1: Pivot to Canonical Alternating N-ary Split Tree + Contiguous Slice Selection**
  - **Scope & Primary Files**:
    - `crates/leaf-core/`:
      - `src/tree.rs`: Replace binary `NodeKind::Split { axis, ratio, first, second }` with `NodeKind::Split { axis, children: Vec<SplitChild> }` (`SplitChild { node: NodeId, weight: f32 }`), implement `normalize()` (1-child collapse + same-axis child splice with proportional weight preservation), canonical auto-equalize insertion (same-axis sibling insertion with average weight; orthogonal/slice wrap with `preselect.ratio.unwrap_or(0.5)`), and removal/collapse repair (updating `TiledSlice` ranges & canonicalizing length `1` / `len`).
      - `src/types.rs` & `src/workspace.rs`: Add `FocusTarget::TiledSlice { parent: NodeId, start: usize, end: usize }`, `PreselectTarget::{Node(NodeId), Slice { parent, start, end }}`, and `Preselect { direction, ratio: Option<f32> }`.
      - `src/focus.rs`: Update derived keyboard focus, `focus <dir>`, `focus parent`, `focus child`, and add `select_extend(Direction)` & `select_shrink()`.
      - `src/layout.rs`: Partition N children proportionally by weight with zero-drift integer rounding; emit `N - 1` `SplitDivider { split_id, divider_index, axis, rect }` entries per `Split`; compute bounding/preview rects for both `Node` and `TiledSlice` selections & preselections.
      - `src/tree_ops.rs` & `src/action.rs`: Replace `SetSplitRatio` with `SetSplitDivider { split_id, divider_index, ratio }` (strictly transferring weight between `children[i]` and `children[i + 1]`); add `SelectExtend(Direction)` and `SelectShrink`; update `resize`, `swap`, `move`, `rotate`, `flip`, `balance`, `equalize`, and `reposition_node` for N-ary splits + slices + `normalize()`.
      - `src/state.rs` & `tests/proptest_invariants.rs`: Enforce all 6 N-ary invariants (`children.len() >= 2`, strict alternating axes, finite `weight > 0.0`, canonical `TiledSlice` bounds, exact zero-gap partition, referential integrity) and include `SelectExtend`/`SelectShrink`/`SetSplitDivider` in the `proptest` operation generator.
    - `crates/leaf-ipc/`:
      - `src/snapshot.rs`: Update `TreeNodeKindSnapshot::Split` to `children: Vec<TreeSplitChildSnapshot>` (with `weight`), `PreselectSnapshot` for `PreselectTarget`, and `FocusedSnapshot` for `TiledSlice`.
    - `crates/leaf-config/` & `crates/leafctl/`:
      - `crates/leaf-config/src/parser.rs`, `validate.rs`, `tests/fixtures/daily-driver.kdl`: Parse & validate `select-extend <dir>` and `select-shrink` actions and optional `preselect` ratio.
      - `crates/leafctl/src/cli.rs` & `src/format.rs`: Add `leafctl node select-extend <dir>` and `leafctl node select-shrink`; format N-ary `Split` snapshots and `TiledSlice` focus targets.
    - `crates/leaf/` (Smithay compositor):
      - `src/input/pointer.rs`: Update `PointerGrab::SplitDivider` and `ResizeTiled` to use `SplitDivider.divider_index` and `CoreAction::SetSplitDivider` (leaving non-adjacent siblings untouched).
      - `src/render/mod.rs`: Render selection highlight and preselection overlay rects for both `TiledNode` and `TiledSlice` targets.
  - **Key Invariants / Acceptance Criteria**:
    - Canonical uniqueness: opening 3 windows horizontally produces `H([A, B, C])` with equal `[1/3, 1/3, 1/3]` widths.
    - Slice preselection: selecting `[A, B]` via `select-extend east` in `H([A, B, C])` and running `preselect south` then mapping `D` yields `H([V([H([A, B]), D]), C])`.
    - Local divider drag: dragging divider `0` in `H([A, B, C])` modifies only `A` and `B`, leaving `C`'s rect unchanged.
    - All Tier 1 (`just presubmit`, unit + `proptest` suites) and Tier 2 (headless `wayland-client` + offscreen pixel-assertion render tests, including slice selection highlight & preselect overlay rendering) tests pass cleanly.
  - **Verification Tier**: Tier 2: Headless & Nested Wayland (`just presubmit` + headless integration & offscreen pixel render tests).
  - **Suggested Worktree Name**: `.worktrees/nary-tree-pivot`
