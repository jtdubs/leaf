# `leaf` Spatial & BSP Model

This document defines the domain model and invariants owned by `leaf-core`. The goal is to capture the spatial clarity of `bspwm` (binary space partitioning, preselection, receptacles, monocle) combined with a clean global workspace pool.

---

## 1. Top-Level Entities

```text
State
├── monitors: SlotMap<MonitorId, Monitor>
├── workspaces: SlotMap<WorkspaceId, Workspace>   # Global pool
├── nodes: SlotMap<NodeId, Node>                  # Arena for all BSP nodes
├── windows: SlotMap<WindowId, Window>            # All mapped windows
├── focused_monitor: Option<MonitorId>
└── one_shot_rules: Vec<WindowRule>               # Ephemeral IPC rules
```

Using generational indices (`slotmap` or equivalent) eliminates raw pointer/Rc cycles, makes serialization trivial, and prevents stale-ID bugs.

---

## 2. Monitors & Global Workspace Pool

### Mental Model
- **Workspaces** live in a **global pool** (e.g., numbered `"1"`..`"10"`, or named workspaces created on demand). Each workspace owns:
  - `root: Option<NodeId>` — root of its tiled BSP tree
  - `floating: Vec<WindowId>` — z-ordered floating windows (top-most last)
  - `layout: LayoutMode` — `Tiled` or `Monocle`
  - `fullscreen: Option<WindowId>` — optional per-workspace fullscreen window
  - `focused_target: Option<FocusTarget>` — currently selected target (`TiledNode(NodeId)` — which may be a window leaf, a receptacle, or an internal `Split` node — or `Floating(WindowId)`)
  - `last_focused_window: Option<WindowId>` — most recently focused concrete window on this workspace (used for keyboard focus fallback and `focus child`)
  - `preferred_output: Option<String>` — optional config hint (e.g. `workspace "1" output="DP-1"`)
- **Monitors** are **viewports** onto workspaces:
  - `output_name: String` (e.g., `"DP-1"`, `"eDP-1"`)
  - `geometry: Rect` (full logical output rect)
  - `workarea: Rect` (usable rect after subtracting layer-shell exclusive zones like `waybar`)
  - `active_workspace: WorkspaceId`

### Invariants
1. **Viewport bijection**: No two active monitors may display the same `WorkspaceId` simultaneously.
2. **Every active monitor has a workspace**: Connecting a monitor assigns it either its `preferred_output` workspace (if unviewed), its previously viewed workspace (if reconnected and unviewed), or the lowest-numbered unviewed workspace.
3. **Hotplug / lid-close safety**: Disabling a monitor (e.g., closing the laptop lid on `eDP-1`) simply detaches the viewport. Its workspace remains intact in the global pool, immediately summonable on any remaining monitor.

### Focus & Workspace Switching Semantics
`focused_monitor: Option<MonitorId>` is the single source of truth for where the user is looking — necessary because empty workspaces, focused receptacles, and focused internal `Split` nodes have no single active Wayland window. Wayland keyboard focus is **derived** from `focused_monitor → active_workspace → focused_target` (falling back to `last_focused_window` in the selected subtree when an internal `Split` node is selected, or `None` on empty workspaces/receptacles), preventing focus state from drifting out of sync.

- **Switch to workspace `W`** (always acts on `focused_monitor`, currently viewing `W_cur`):
  - If `W == W_cur`: no-op.
  - If `W` is unviewed: `focused_monitor.active_workspace = W` (`W_cur` becomes unviewed).
  - If `W` is currently viewed on another monitor `M_other`: **swap** workspaces (`focused_monitor` gets `W`, `M_other` gets `W_cur`). Neither monitor is left empty, and `W` always appears where you are looking.
- **Focus another monitor** (`focus-monitor <dir|next|prev|name>`):
  - Explicitly moves `focused_monitor` to the target monitor (and activates its focused target).
  - Moving `W3` onto `M2` is thus a deliberate two-step mental model: focus `M2`, then bring `W3` into view.
- **Send window to workspace `W`**:
  - Detaches the focused window from its current workspace's tree/floating list and inserts it into `W` (following `W`'s insertion rules / preselection / receptacles).

---

## 3. Binary Space Partitioning (BSP) Tree

Every workspace's tiled layer is a **strict binary tree** where every internal node has exactly two children (`first`, `second`), and every leaf is either a **Window** or a **Receptacle** (an empty placeholder). **Any node** (leaf or internal `Split`) can be selected and hold a `Preselect`, enabling splits to be inserted arbitrarily high in the tree.

```rust
struct Node {
    parent: Option<NodeId>,
    kind: NodeKind,
    preselect: Option<Preselect>,
}

enum NodeKind {
    Split {
        axis: SplitAxis,   // Horizontal (left|right) or Vertical (top/bottom)
        ratio: f32,        // Clamped to [MIN_RATIO, MAX_RATIO], e.g. [0.05, 0.95]
        first: NodeId,
        second: NodeId,
    },
    Leaf(LeafContent),
}

enum LeafContent {
    Window(WindowId),
    Receptacle,            // Empty slot reserved for a future window
}

struct Preselect {
    direction: Direction,  // North | South | East | West
    ratio: f32,            // Default 0.5
}
```

### Insertion Rules (When a New Tiled Window Maps)
In priority order on the target workspace:
1. **Explicit target receptacle** (e.g., from a one-shot rule or focused receptacle):
   - Replace `LeafContent::Receptacle` with `LeafContent::Window(new_id)` in place. No split created.
2. **Active preselection** (on the focused node, or any preselected node on the workspace — whether a leaf or an internal `Split` subtree):
   - Wrap that node (or entire subtree) in a new `Split` node with `axis` and child order matching `Preselect.direction` (`West`/`North` puts the new window in `first`; `East`/`South` puts it in `second`) and `Preselect.ratio`.
   - Clear the preselection once consumed and move `focused_target` to the new window leaf.
3. **Automatic insertion** (when no receptacle or preselection applies):
   - Split the currently focused node (wrapping the subtree if an internal `Split` node is focused) using the configured `automatic_scheme`:
     - **`LongestSide`** (default): split horizontally if `rect.width >= rect.height`, else vertically. Keeps windows well-proportioned on ultrawide and 16:9 monitors alike.
     - **`Spiral`**: alternate split axes as depth increases.
   - If the workspace tree is empty, the new window becomes `root`.

### Tree Operations
- **Spatial navigation (`focus <west|south|north|east>`)**: Find the nearest visible leaf in direction `North | South | East | West` based on computed geometry (breaking ties by focus history).
- **Hierarchical tree navigation (`focus parent`, `focus child`)**:
  - `focus parent`: Move `focused_target` from the current node to its parent `Split` node (all the way up to `root`). The renderer highlights the selected subtree's bounding box so the user can see the target region before issuing `preselect`, `insert-receptacle`, `rotate`, `flip`, `balance`, or `equalize`.
  - `focus child`: Step back down toward the last-focused descendant leaf (or `first` child if none).
- **Preselection (`preselect <dir> [ratio]`, `preselect cancel`)**: Arm or cancel a split direction on the currently focused node (leaf or internal `Split` subtree). Emits a redraw so the compositor draws the preselection preview rect over the target region.
- **Receptacles (`insert-receptacle`, `kill-receptacles`)**: Insert an empty `LeafContent::Receptacle` using the same preselection/automatic-split rules as a window (including wrapping a selected internal subtree). Useful for sketching layouts ahead of time or scripting multi-window workspaces.
- **Move / Swap (`swap <dir|biggest|last>`, `move <dir>`)**:
  - Swap two nodes' contents/subtrees in place, or detach and re-insert a window into an adjacent leaf/receptacle.
- **Resize (`resize <edge|dir> <delta>`)**: Adjust the `ratio` of the relevant ancestor `Split` node along the requested axis (clamped to `[0.05, 0.95]`).
- **Rotate & Flip (`rotate <90|180|270>`, `flip <horizontal|vertical>`)**: Transform the currently selected subtree (or the focused leaf's parent if a leaf is selected).
- **Balance / Equalize (`balance`, `equalize`)**:
  - `equalize`: reset all split ratios in the selected subtree to `0.5`.
  - `balance`: adjust split ratios proportional to leaf counts so every leaf gets equal area along its split axis.
- **Removal**: When a tiled window unmaps (and isn't converted to a receptacle), its parent `Split` collapses and its sibling replaces the parent.

---

## 4. Layers: Tiled, Monocle, Floating, Fullscreen

Rendering and input hit-testing follow a strict layer stack per monitor (bottom to top):

1. **Background & Bottom `wlr-layer-shell`** (`swaybg`)
2. **Tiled / Monocle Layer**:
   - In **`Tiled`** mode: all non-receptacle leaves receive their BSP rects (minus inner/outer gaps, respecting `smart_gaps` and `smart_borders` when only 1 window is tiled).
   - In **`Monocle`** mode: the focused tiled window fills the entire monitor `workarea` (no gaps, optional borderless), while the underlying BSP tree is preserved intact. Cycling focus (`next`/`prev`) flips through tiled windows in the workspace.
3. **Floating Layer**:
   - Independent z-ordered stack of floating windows (`floating: Vec<WindowId>`).
   - Toggling floating removes a window from the BSP tree and places it in the floating layer (restoring its last floating rect or centering it), and toggling back re-inserts it into the BSP tree.
   - Supports pointer move/resize with `floating_modifier` (e.g., `Mod4` + left/right drag).
4. **Top `wlr-layer-shell`** (`waybar`, `mako`, `wob`)
5. **Fullscreen Window** (if `workspace.fullscreen` is set): covers the entire monitor `geometry` (above `waybar`).
6. **Overlay `wlr-layer-shell`** (`tofi`) & **Session Lock** (`swaylock`, covers everything when locked).

---

## 5. Window Rules

Rules evaluate when a window maps (and optionally when its title/app_id updates before first map):
- **Static rules** (from KDL config): matched against `app_id`, `title`, `class`, `instance`, `role`, `window_type`, `is_xwayland`.
- **One-shot rules** (from `leaf msg rule --one-shot ...`): evaluated first and consumed upon first match.
- **Supported actions**: `floating true|false`, `workspace <name>`, `focus true|false`, `fullscreen true|false`, `size <w> <h>`, `target-receptacle <node_id>`.

---

## 6. Core Invariants (Property-Tested)

`leaf-core` will enforce these invariants via `proptest` across random sequences of map/unmap/split/preselect/receptacle/swap/resize/workspace-switch/monitor-hotplug operations:
1. Every `NodeId` reachable from a workspace `root` exists in `nodes`, has a consistent `parent` pointer, and forms a valid acyclic binary tree.
2. No `WindowId` appears in both a BSP leaf and a floating list, nor in two workspaces simultaneously.
3. Every `Split.ratio` is finite and within `[MIN_RATIO, MAX_RATIO]`.
4. In `Tiled` mode with zero gaps, the union of all leaf rects equals `monitor.workarea` with zero overlap.
5. No two active monitors reference the same `WorkspaceId`.
6. `focused_monitor` is `Some` iff `monitors` is non-empty, and any focused window belongs to an existing workspace.
