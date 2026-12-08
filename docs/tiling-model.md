# `leaf` Spatial & Tiling Tree Model

This document defines the domain model and invariants owned by `leaf-core`. The goal is to combine the spatial clarity of `bspwm` (visual directional preselection, receptacles, monocle) with a **canonical alternating N-ary split tree**, **contiguous slice selection**, and a **global workspace pool** — eliminating binary-tree associativity leakage while preserving expressive subtree targeting.

---

## 1. Top-Level Entities

```text
State
├── monitors: SlotMap<MonitorId, Monitor>
├── workspaces: SlotMap<WorkspaceId, Workspace>         # Global pool
├── nodes: SlotMap<NodeId, Node>                        # Arena for all tiling tree nodes
├── windows: SlotMap<WindowId, Window>                  # All mapped windows
├── focused_monitor: Option<MonitorId>
├── last_workspace_by_output: HashMap<String, WorkspaceId>
└── one_shot_rules: Vec<WindowRule>                     # Ephemeral IPC rules
```

Using generational indices (`slotmap`) eliminates raw pointer/Rc cycles, prevents stale-ID bugs, and serializes cleanly as opaque `u64` IDs (`KeyData::as_ffi()`) over IPC.

---

## 2. Monitors & Global Workspace Pool

### Mental Model
- **Workspaces** live in a **global pool** (e.g., numbered `"1"`..`"10"`, or named workspaces created on demand). Each workspace owns:
  - `root: Option<NodeId>` — root of its tiled tree
  - `floating: Vec<WindowId>` — z-ordered floating windows (top-most last); each floating window stores its `Rect` in **workspace-local coordinates relative to the hosting monitor's `workarea` origin** (clamped/re-centered when viewed on a smaller monitor)
  - `layout: LayoutMode` — `Tiled` or `Monocle`
  - `fullscreen: Option<WindowId>` — optional per-workspace fullscreen window
  - `preselect: Option<(PreselectTarget, Preselect)>` — at most **one** active preselection per workspace (can target any leaf, internal `Split`, or contiguous `TiledSlice` in this workspace)
  - `focused_target: Option<FocusTarget>` — currently selected target:
    - `TiledNode(NodeId)` — single window leaf, receptacle, or full internal `Split`
    - `TiledSlice { parent: NodeId, start: usize, end: usize }` — contiguous slice `start..end` of `parent`'s children (canonical invariant: `2 <= end - start < parent.children.len()`; length `1` canonicalizes to `TiledNode(child)` and length `len` canonicalizes to `TiledNode(parent)`)
    - `Floating(WindowId)`
  - `focus_history: Vec<WindowId>` — workspace-scoped MRU list of concrete windows (most recent last, deduplicated, pruned on unmap/move). Drives `Split`/`TiledSlice` keyboard-focus fallback, `focus child`, geometric tie-breaking in `focus <dir>`, and `swap last`
  - `preferred_output: Option<String>` — optional config hint (e.g. `workspace "1" output="DP-1"`)
- **Monitors** are **viewports** onto workspaces:
  - `output_name: String` (e.g., `"DP-1"`, `"eDP-1"`)
  - `geometry: Rect` (full logical output rect)
  - `workarea: Rect` (usable rect after subtracting layer-shell exclusive zones like `waybar`)
  - `active_workspace: WorkspaceId`

### Invariants & Hotplug Rules
1. **Viewport bijection**: No two active monitors may display the same `WorkspaceId` simultaneously.
2. **Monitor connection**: Assigning a workspace to a newly connected monitor checks in priority order:
   1. `last_workspace_by_output[output_name]` (if it still exists and is unviewed),
   2. First unviewed workspace whose `preferred_output == Some(output_name)` (in config/workspace order),
   3. Lowest-numbered unviewed workspace (auto-creating the next integer workspace if all existing workspaces are viewed).
3. **Hotplug / lid-close safety**: Disabling a monitor (e.g., closing the laptop lid on `eDP-1`) records `last_workspace_by_output[output_name] = active_workspace` and detaches the viewport. Its workspace remains intact in the global pool, immediately summonable on any remaining monitor.
4. **Zero-monitor state**: If all monitors disconnect (e.g., lid closed with no external display, or DP hotplug during suspend/resume), `focused_monitor` becomes `None`. Windows mapping while `monitors` is empty are routed to the fallback workspace (lowest-numbered workspace, defaulting `LongestSide` to `Horizontal`).
5. **Workspace retention/GC**: Numbered/configured workspaces and any workspace that is viewed or non-empty (windows or receptacles) persist; empty unviewed ad-hoc named workspaces are pruned on switch-away.

### Focus & Workspace Switching Semantics
`focused_monitor: Option<MonitorId>` is the single source of truth for where the user is looking — necessary because empty workspaces, focused receptacles, and focused internal `Split`/`TiledSlice` selections have no single active Wayland window. `leaf-core` derives the active concrete window from `focused_monitor → active_workspace → focused_target`:
- `Floating(wid)` or `TiledNode(Leaf(Window(wid)))` → `Some(wid)`
- `TiledNode(Split)` → most recent `WindowId` in `ws.focus_history` that is a descendant of that `Split` (falling back to leftmost window leaf in the subtree, or `None` if receptacle-only)
- `TiledSlice { parent, start, end }` → most recent `WindowId` in `ws.focus_history` that is a descendant of any child in `parent.children[start..end]` (falling back to leftmost window leaf in that slice, or `None` if receptacle-only)
- `TiledNode(Leaf(Receptacle))` or `None` → `None`

*(The Smithay shell runs this derived window through its top-level focus arbiter: `SessionLock > xdg_popup grab > layer-shell Exclusive > layer-shell OnDemand > leaf-core derived window`.)*

- **Switch to workspace `W`** (always acts on `focused_monitor`, currently viewing `W_cur`):
  - If `W == W_cur`: no-op.
  - If `W` is unviewed: `focused_monitor.active_workspace = W` (`W_cur` becomes unviewed).
  - If `W` is currently viewed on another monitor `M_other`: **swap** workspaces (`focused_monitor` gets `W`, `M_other` gets `W_cur`). Neither monitor is left empty, and `W` always appears where you are looking.
- **Focus another monitor** (`focus-monitor <dir|next|prev|name>`):
  - Explicitly moves `focused_monitor` to the target monitor. Moving `W3` onto `M2` is a deliberate two-step mental model: focus `M2`, then bring `W3` into view.
- **Send window to workspace `W`**:
  - Detaches the focused window from its current workspace's tree/floating list (clearing `src.fullscreen` if it was fullscreen) and inserts it into `W`.

---

## 3. Canonical Alternating N-ary Split Tree

Every workspace's tiled layer is a **canonical alternating N-ary tree**:
- Every internal `Split` node has an `axis: Horizontal | Vertical` and `children: Vec<SplitChild>` with `children.len() >= 2`.
- **Alternating axis invariant**: No `Split` child ever has the same `axis` as its parent.
- **Normalization (`normalize()`)**: After any structural mutation:
  - Any `Split` whose `children.len() == 1` collapses to its sole child.
  - Any child `Split` whose `axis == parent.axis` is spliced into `parent.children` at that index, scaling its children's weights proportionally so the combined weight equals the spliced child's weight (preserving visual geometry).
- Every leaf is either a **Window** or a **Receptacle** (an empty placeholder).
- **Any node or contiguous sibling slice** can be selected and targeted by `Workspace.preselect`.

```rust
const MIN_RATIO: f32 = 0.05;
const MAX_RATIO: f32 = 0.95;

struct Node {
    parent: Option<NodeId>,
    kind: NodeKind,
}

struct SplitChild {
    node: NodeId,
    weight: f32,           // Strictly > 0.0 and finite; child share = weight / sum(weights)
}

enum NodeKind {
    Split {
        axis: SplitAxis,   // Horizontal (left|right) or Vertical (top/bottom)
        children: Vec<SplitChild>,
    },
    Leaf(LeafContent),
}

enum LeafContent {
    Window(WindowId),
    Receptacle,            // Empty slot reserved for a future window
}

enum PreselectTarget {
    Node(NodeId),
    Slice {
        parent: NodeId,
        start: usize,
        end: usize,
    },
}

struct Preselect {
    direction: Direction,  // North | South | East | West
    ratio: Option<f32>,    // None => auto-equalize (default); Some(r) clamped to [MIN_RATIO, MAX_RATIO]
}
```

### Insertion Rules (When a New Tiled Window Maps)
In priority order on the target workspace:
1. **Explicit target receptacle from a one-shot rule** (if that `NodeId` still exists as a `Receptacle` on the workspace):
   - Replace `LeafContent::Receptacle` with `LeafContent::Window(new_id)` in place (and clear `ws.preselect` if it targeted that node).
2. **Active workspace preselection (`ws.preselect == Some((target, presel))`)**:
   - Determine split axis from `presel.direction` (`West`/`East` → `Horizontal`, `North`/`South` → `Vertical`) and placement side (`West`/`North` → before, `East`/`South` → after).
   - **If `target` is `Node(nid)`**:
     - If `nid`'s parent is already a `Split` with the **same axis** and `presel.ratio.is_none()`: insert `new_id` directly into `parent.children` immediately before/after `nid` with **average sibling weight** (auto-equalizing strips: `[50, 50]` → `[33, 33, 33]`).
     - Otherwise (orthogonal axis, root node, or explicit `presel.ratio`): wrap `nid` and `new_id` in a new `Split` with ratio `presel.ratio.unwrap_or(0.5)` (and run `normalize()`).
   - **If `target` is `Slice { parent, start, end }`**:
     - If `presel.direction`'s axis matches `parent.axis`: insert `new_id` into `parent.children` at `start` (before) or `end` (after) with average sibling weight.
     - If `presel.direction`'s axis is orthogonal to `parent.axis`: replace `parent.children[start..end]` (combined weight `W_slice`) with a new orthogonal `Split` containing `[H/V(slice_children), new_id]` (or `[new_id, H/V(slice_children)]`) with total weight `W_slice` and ratio `presel.ratio.unwrap_or(0.5)`, then run `normalize()`.
     - *(Example: selecting `[A, B]` in `H([A, B, C])` and preselecting `south` yields `H([V([H([A, B]), D]), C])`.)*
   - Clear `ws.preselect` and focus the new window leaf.
3. **Focused receptacle** (when `focused_target == Some(TiledNode(nid))` and `nid` is a `Receptacle` with no active preselection):
   - Replace `LeafContent::Receptacle` with `LeafContent::Window(new_id)` in place.
4. **Automatic insertion** (when no receptacle or preselection applies):
   - Choose target (`focused_target` if tiled, else `root`).
   - Pick split axis via `automatic_scheme`:
     - **`LongestSide`** (default): `Horizontal` if `rect.width >= rect.height`, else `Vertical`.
     - **`Spiral`**: orthogonal to the target's parent axis (or `Horizontal` at root).
   - Insert after the target using the same canonical + auto-equalize rules (same-axis parent inserts as a new sibling with average weight; orthogonal/root wraps in a new `Split` with equal weights `1.0 / 1.0`).
   - If the workspace tree is empty, the new window becomes `root`.

### Removal & Collapse Repair Rules
When a tiled leaf `A` (window or receptacle) is removed:
- If `A` was `root`: `ws.root = None`; clear `ws.preselect`.
- Otherwise, remove `A` from `parent.children` (at index `idx`):
  - Repair `TiledSlice` targets in `ws.focused_target` and `ws.preselect` referencing `parent`: shrink/shift `[start..end]`, canonicalizing length `1` → `TiledNode(sole_child)`, length `len` → `TiledNode(parent)`, or length `0` → fallback focus / cleared preselect.
  - If `parent.children.len() == 1`, collapse `parent` to its sole surviving child `B` (rewriting any `TiledNode(parent)` focus/preselect target to `B`), then run `normalize()` (if `B` is a `Split` with the same axis as `parent`'s parent, splice `B` into grandparent and repair targets cleanly).
  - If `ws.focused_target == Some(TiledNode(A))`: focus the most recent remaining window in `ws.focus_history` (or an adjacent surviving sibling if receptacle-only, or `None` if workspace is empty).
  - If `ws.preselect` targeted `A`: clear `ws.preselect`.
- If `A` was `ws.fullscreen`: clear `ws.fullscreen`.
- `kill-receptacles` removes all receptacles and normalizes; on a receptacle-only workspace, `ws.root` and `ws.focused_target` cleanly become `None`.

### Tree Operations & Dispatch Semantics

| Command | `Leaf(Window)` | `Leaf(Receptacle)` | Internal `Split` | `TiledSlice` | `Floating(Window)` |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `focus <dir>` | Nearest leaf in `<dir>` (tie-break by `focus_history`) | Nearest leaf in `<dir>` | Nearest leaf *outside* subtree from `Split` rect | Nearest leaf *outside* slice from slice rect | Nearest floating neighbor in `<dir>` (use `focus-layer-toggle` to switch layers) |
| `focus parent` | Select parent `Split` | Select parent `Split` | Select parent `Split` (no-op at `root`) | Select `parent` `Split` | No-op |
| `focus child` | No-op | No-op | Step down toward MRU `focus_history` descendant (else `children[0]`) | Narrow to MRU `focus_history` child in slice (else `children[start]`) | No-op |
| `select-extend <dir>` | Extend along parent's axis to include adjacent sibling (creating a `TiledSlice` or full `parent`) | Same as `Leaf(Window)` | Extend along grandparent's axis (if any) | Grow `start..end` by 1 in `<dir>` along `parent.axis` (canonicalizing to `TiledNode(parent)` when full) | No-op |
| `select-shrink` | No-op | No-op | Same as `focus child` | Shrink slice by 1 from the end away from MRU child (canonicalizing length 1 to `TiledNode`) | No-op |
| `focus-layer-toggle` | Focus top floating window (if any) | Focus top floating window | Focus top floating window | Focus top floating window | Focus most-recent tiled node (if any) |
| `preselect <dir>` | Set `ws.preselect` on this leaf | Set `ws.preselect` on this receptacle | Set `ws.preselect` on this `Split` | Set `ws.preselect` on this `TiledSlice` | No-op |
| `close` | Request client close | Delete receptacle | **No-op** (prevents accidental subtree loss) | **No-op** | Request client close |
| `toggle-floating` | Move to floating layer (exits fullscreen first) | No-op | No-op | No-op | Re-insert into tiled tree (exits fullscreen first) |
| `toggle-fullscreen` | Toggle `ws.fullscreen` | No-op | No-op | No-op | Toggle `ws.fullscreen` |
| `move-to-workspace` | Move window to target workspace | No-op | No-op | No-op | Move floating window to target workspace |
| `rotate` / `flip` | Transform parent `Split` | Transform parent `Split` | Transform this `Split` (and re-normalize) | Wrap slice & transform (and re-normalize) | No-op |
| `balance` / `equalize` | Equalize weights in parent `Split` (or subtree) | Equalize weights in parent `Split` | Equalize all weights in subtree to `1.0` | Equalize weights within `start..end` | No-op |

Additional tree operation rules:
- **Preselection (`preselect <dir> [ratio]`, `preselect cancel`)**: Arming replaces any existing `ws.preselect`; `preselect cancel` always clears `ws.preselect` regardless of current focus.
- **Swap (`swap <dir|biggest|last>`)**: Swaps two nodes in place. **Cycle guard**: swapping a node with its own ancestor or descendant is forbidden (clean no-op / IPC error). `swap last` targets the most recent non-self, non-descendant entry in `focus_history`.
- **Move (`move <dir>`)**: Detaches the focused leaf and re-inserts it next to the adjacent leaf in `<dir>` (or into an adjacent receptacle), then runs `normalize()`.
- **Rotate & Flip (`rotate <90|180|270>` clockwise, `flip <horizontal|vertical>`)**:
  - `rotate 90` / `270`: Flips `Horizontal ↔ Vertical` on the target `Split` (reversing `children` order as appropriate for clockwise rotation) and runs `normalize()`.
  - `rotate 180`: Reverses `children` order recursively.
  - `flip`: Reverses `children` order on matching axis.
  - Cancels `ws.preselect` if its target lies inside the transformed subtree.
- **Resize (`resize <west|south|north|east> <delta_px>`)**:
  - `<dir>` specifies the **edge** to move, `<delta_px>` is in **logical pixels**.
  - For tiled nodes: finds the nearest ancestor `Split` of the matching axis where the focused node has a neighbor on the `<dir>` side (i.e. `idx + 1 < len` for `east`/`south`, or `idx > 0` for `west`/`north`), and transfers weight strictly between `children[idx]` and that adjacent sibling (clamped so neither falls below `MIN_RATIO` of their combined pair weight).
  - For floating windows: adjusts the floating rect's corresponding edge directly.
- **Pointer interaction primitives** *(exact gesture feel & thresholds are deferred for hands-on experimentation; the shell owns interactive `PointerGrab` state while `leaf-core` exposes four pure primitives)*:
  - **Rich layout geometry**: `compute_layout` returns every visible leaf `(NodeId, LeafContent, Rect)` (so drags can target receptacles too) and every visible `Split` divider `SplitDivider { split_id, divider_index, axis, rect }` (`N - 1` dividers per N-ary `Split`) for direct divider hover/drag.
  - **Direct split divider set (`set_split_divider(split_id, divider_index, ratio)`)**: Transfers weight strictly between `children[divider_index]` and `children[divider_index + 1]` (clamped to `[MIN_RATIO, MAX_RATIO]` of their combined pair weight), leaving all other siblings completely untouched. Powers both `Mod4 + right-drag` (floating and tiled splits) and direct split-divider dragging.
  - **Atomic reposition (`reposition_node(source, target, DropPlacement)`)**: Supports `DropPlacement::Swap` (center drop: swap in place) and `DropPlacement::Split(Direction)` (edge drop: detach `source` with collapse repair and insert/wrap at `target` on that side, including across monitors/workspaces, followed by `normalize()`), with ancestor/descendant cycle guards.
  - **Commit-on-drop preview**: During tiled left-drags, the shell hit-tests `(x, y)` to classify the target zone (`Center` vs edge band) and renders a translucent drop preview reusing the `preselect` overlay pass, committing the tree mutation only on mouse-up to avoid mid-drag configure thrashing.

---

## 4. Layers: Tiled, Monocle, Floating, Fullscreen

Rendering and input hit-testing follow a strict layer stack per monitor (bottom to top) when the session is unlocked (`SessionLockState::Unlocked`):

1. **Background & Bottom `wlr-layer-shell`** (`swaybg`)
2. **Tiled / Monocle Layer**:
   - In **`Tiled`** mode: all non-receptacle leaves receive their partitioned rects (minus inner/outer gaps; `smart_gaps` and `smart_borders` activate when **total leaf count == 1**). Integer partition arithmetic guarantees the sum of child spans equals the parent span with zero rounding drift; emitted `ConfigureWindow` sizes are clamped to `>= 1x1` (and effective gaps clamped if `workarea` is too small) so `xdg_toplevel.configure(0, ...)` is never sent.
   - In **`Monocle`** mode: the derived focused tiled window fills the entire monitor `workarea` (no gaps, optional borderless), while the underlying tiling tree is preserved intact. `focus next`/`prev` cycles through tiled windows and skips receptacles.
3. **Floating Layer**:
   - Independent z-ordered stack of floating windows (`floating: Vec<WindowId>`).
   - Supports pointer move/resize with `floating_modifier` (`Mod4` + left/right drag).
4. **Top `wlr-layer-shell`** (`waybar`, `mako`, `wob`)
5. **Fullscreen Window** (`workspace.fullscreen`):
   - Covers the entire monitor `geometry` (above `waybar`).
   - **Focus-change policy**: Focusing any other non-transient window on the same workspace (via map, `focus`, or click) automatically **exits fullscreen** so a focused window is never hidden behind a fullscreen surface.
   - **Fullscreen-transient sublayer**: Floating dialogs whose `transient_for == Some(fullscreen_wid)` render *above* the fullscreen window without exiting fullscreen.
6. **Overlay `wlr-layer-shell`** (`tofi`) & **`xdg_popup`s** (above their parent's layer).

*(Session lock via `ext-session-lock-v1` is handled above this stack by the Smithay shell; see [docs/architecture.md](architecture.md#4-shell-focus-arbiter--session-lock-security).)*

---

## 5. Window Rules

Rules are evaluated **once** at initial window placement (on `xdg_toplevel` initial empty commit):
- **One-shot rules** (from `leafctl rule add --one-shot ...`): evaluated first and consumed upon first match.
- **Static rules** (from KDL config): matched against `app_id`, `title`, `class`, `instance`, `role`, `window_type`, `is_xwayland`.
- **Supported actions**: `floating true|false`, `workspace <name>`, `focus true|false`, `fullscreen true|false`, `size <w> <h>`, `target-receptacle <node_id>` (ignored gracefully if that receptacle no longer exists).

---

## 6. Core Invariants (Property-Tested)

`leaf-core` enforces these invariants via `proptest` across random sequences of map/unmap/split/preselect/receptacle/slice-select/swap/reposition/resize/rotate/workspace-switch/monitor-hotplug operations:
1. **Canonical N-ary tree validity**: Every `NodeId` reachable from a workspace `root` exists in `nodes`, has a consistent `parent` pointer, forms an acyclic tree, and no unreachable orphan nodes remain in `nodes`. Every `Split` has `children.len() >= 2`, strictly alternating `axis` (no child `Split` has `child.axis == parent.axis`), and all `weight` values finite and `> 0.0`.
2. **Window exclusivity**: Every `WindowId` in `windows` appears in *exactly one* place (either one tiled leaf or one workspace's `floating` list), never both and never in two workspaces.
3. **Exact partition**: In `Tiled` mode with zero gaps, the union of all leaf rects (windows + receptacles) equals `monitor.workarea` with zero overlap, and every emitted configure rect has `width >= 1 && height >= 1`.
4. **Viewport & workspace-order bijection**: No two active monitors reference the same `WorkspaceId`; `workspace_order` is a bijection with `workspaces.keys()`; every `WorkspaceId` in `last_workspace_by_output` exists in `workspaces`.
5. **Referential workspace integrity**: For every workspace `ws`:
   - `ws.focused_target`: `TiledNode(nid)` is reachable from `ws.root`; `TiledSlice { parent, start, end }` references a reachable `Split` with `start < end`, `end <= parent.children.len()`, and `2 <= end - start < parent.children.len()`; `Floating(wid)` is in `ws.floating`; `Some` iff `ws.root.is_some() || !ws.floating.is_empty()`.
   - `ws.preselect`: if `Some((target, _))`, `target` is a valid reachable `NodeId` or canonical `TiledSlice` in `ws.root`.
   - `ws.fullscreen`: if `Some(wid)`, `wid` belongs to `ws` (tiled or floating).
   - `ws.focus_history`: deduplicated, every `wid` belongs to `ws`, and every entry has `WindowLifecycle::Active`.
6. **Monitor focus**: `focused_monitor` is `Some` iff `monitors` is non-empty.
