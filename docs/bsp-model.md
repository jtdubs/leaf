# `leaf` Spatial & BSP Model

This document defines the domain model and invariants owned by `leaf-core`. The goal is to capture the spatial clarity of `bspwm` (binary space partitioning, preselection, receptacles, monocle) combined with a clean global workspace pool.

---

## 1. Top-Level Entities

```text
State
├── monitors: SlotMap<MonitorId, Monitor>
├── workspaces: SlotMap<WorkspaceId, Workspace>         # Global pool
├── nodes: SlotMap<NodeId, Node>                        # Arena for all BSP nodes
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
  - `root: Option<NodeId>` — root of its tiled BSP tree
  - `floating: Vec<WindowId>` — z-ordered floating windows (top-most last); each floating window stores its `Rect` in **workspace-local coordinates relative to the hosting monitor's `workarea` origin** (clamped/re-centered when viewed on a smaller monitor)
  - `layout: LayoutMode` — `Tiled` or `Monocle`
  - `fullscreen: Option<WindowId>` — optional per-workspace fullscreen window
  - `preselect: Option<(NodeId, Preselect)>` — at most **one** active preselection per workspace (can target any leaf or internal `Split` node in this workspace)
  - `focused_target: Option<FocusTarget>` — currently selected target (`TiledNode(NodeId)` — window leaf, receptacle, or internal `Split` — or `Floating(WindowId)`)
  - `focus_history: Vec<WindowId>` — workspace-scoped MRU list of concrete windows (most recent last, deduplicated, pruned on unmap/move). Drives `Split` keyboard-focus fallback, `focus child`, geometric tie-breaking in `focus <dir>`, and `swap last`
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
`focused_monitor: Option<MonitorId>` is the single source of truth for where the user is looking — necessary because empty workspaces, focused receptacles, and focused internal `Split` nodes have no single active Wayland window. `leaf-core` derives the active concrete window from `focused_monitor → active_workspace → focused_target`:
- `Floating(wid)` or `TiledNode(Leaf(Window(wid)))` → `Some(wid)`
- `TiledNode(Split)` → most recent `WindowId` in `ws.focus_history` that is a descendant of that `Split` (falling back to leftmost window leaf in the subtree, or `None` if receptacle-only)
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

## 3. Binary Space Partitioning (BSP) Tree

Every workspace's tiled layer is a **strict binary tree** where every internal node has exactly two children (`first`, `second`), and every leaf is either a **Window** or a **Receptacle** (an empty placeholder). **Any node** (leaf or internal `Split`) can be selected and targeted by `Workspace.preselect`.

```rust
const MIN_RATIO: f32 = 0.05;
const MAX_RATIO: f32 = 0.95;

struct Node {
    parent: Option<NodeId>,
    kind: NodeKind,
}

enum NodeKind {
    Split {
        axis: SplitAxis,   // Horizontal (left|right) or Vertical (top/bottom)
        ratio: f32,        // Clamped to [MIN_RATIO, MAX_RATIO]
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
    ratio: f32,            // Default 0.5, clamped to [MIN_RATIO, MAX_RATIO]
}
```

### Insertion Rules (When a New Tiled Window Maps)
In priority order on the target workspace:
1. **Explicit target receptacle from a one-shot rule** (if that `NodeId` still exists as a `Receptacle` on the workspace):
   - Replace `LeafContent::Receptacle` with `LeafContent::Window(new_id)` in place (and clear `ws.preselect` if it targeted that node).
2. **Active workspace preselection (`ws.preselect == Some((target_id, presel))`)**:
   - Wrap `target_id` (leaf or internal `Split` subtree) in a new `Split` node with `axis` and child order matching `presel.direction` (`West`/`North` puts the new window in `first`; `East`/`South` puts it in `second`) and `presel.ratio`.
   - Clear `ws.preselect` and focus the new window leaf.
3. **Focused receptacle** (when `focused_target == Some(TiledNode(nid))` and `nid` is a `Receptacle` with no active preselection):
   - Replace `LeafContent::Receptacle` with `LeafContent::Window(new_id)` in place.
4. **Automatic insertion** (when no receptacle or preselection applies):
   - Split the currently focused tiled node (or `root` if a floating window was focused) using the configured `automatic_scheme`:
     - **`LongestSide`** (default): split horizontally if `rect.width >= rect.height`, else vertically.
     - **`Spiral`**: alternate split axes as depth increases.
   - If the workspace tree is empty, the new window becomes `root`.

### Removal & Collapse Repair Rules
When a tiled leaf `A` (window or receptacle) is removed:
- If `A` was `root`: `ws.root = None`; clear `ws.preselect` if it targeted `A`.
- Otherwise, `A`'s parent `S = Split(A, B)` collapses and surviving sibling `B` replaces `S` (updating `B.parent` and `S.parent` / `ws.root`):
  - If `ws.focused_target == Some(TiledNode(S))`: rewrite to `Some(TiledNode(B))`.
  - If `ws.focused_target == Some(TiledNode(A))`: focus the most recent remaining window in `ws.focus_history` (or `TiledNode(B)` if receptacle-only, or `None` if workspace is empty).
  - If `ws.preselect` targeted `S`: transfer preselection target to `B`; if it targeted `A`, clear `ws.preselect`.
- If `A` was `ws.fullscreen`: clear `ws.fullscreen`.
- `kill-receptacles` collapses all receptacles; on a receptacle-only workspace, `ws.root` and `ws.focused_target` cleanly become `None`.

### Tree Operations & Dispatch Semantics

| Command | `Leaf(Window)` | `Leaf(Receptacle)` | Internal `Split` | `Floating(Window)` |
| :--- | :--- | :--- | :--- | :--- |
| `focus <dir>` | Nearest leaf in `<dir>` (tie-break by `focus_history`) | Nearest leaf in `<dir>` | Nearest leaf *outside* subtree from `Split`'s bounding rect | Nearest floating/tiled target (or no-op; use `focus-layer-toggle`) |
| `focus parent` | Select parent `Split` | Select parent `Split` | Select parent `Split` (no-op at `root`) | No-op |
| `focus child` | No-op | No-op | Step one level toward most-recent `focus_history` descendant (else `first`) | No-op |
| `focus-layer-toggle` | Focus top floating window (if any) | Focus top floating window | Focus top floating window | Focus most-recent tiled node (if any) |
| `preselect <dir>` | Set `ws.preselect` on this leaf | Set `ws.preselect` on this receptacle | Set `ws.preselect` on this `Split` | No-op |
| `close` | Request client close | Delete receptacle | **No-op** (prevents accidental subtree loss) | Request client close |
| `toggle-floating` | Move to floating layer (exits fullscreen first) | No-op | No-op | Re-insert into BSP tree (exits fullscreen first) |
| `toggle-fullscreen` | Toggle `ws.fullscreen` | No-op | No-op | Toggle `ws.fullscreen` |
| `move-to-workspace` | Move window to target workspace | No-op | No-op | Move floating window to target workspace |
| `rotate` / `flip` | Transform parent `Split` | Transform parent `Split` | Transform this `Split` | No-op |
| `balance` / `equalize` | Transform parent `Split` (or `root`) | Transform parent `Split` | Transform this `Split` | No-op |

Additional tree operation rules:
- **Preselection (`preselect <dir> [ratio]`, `preselect cancel`)**: Arming replaces any existing `ws.preselect`; `preselect cancel` always clears `ws.preselect` regardless of current focus.
- **Swap (`swap <dir|biggest|last>`)**: Swaps two nodes/subtrees in place. **Cycle guard**: swapping a node with its own ancestor or descendant is forbidden (clean no-op / IPC error). `swap last` targets the most recent non-self, non-descendant entry in `focus_history`.
- **Move (`move <dir>`)**: Detaches the focused leaf and re-inserts it next to the adjacent leaf in `<dir>` (or into an adjacent receptacle).
- **Rotate & Flip (`rotate <90|180|270>` clockwise, `flip <horizontal|vertical>`)**: Cancels `ws.preselect` if its target lies inside the transformed subtree.
- **Resize (`resize <west|south|north|east> <delta_px>`)**:
  - `<dir>` specifies the **edge** to move, `<delta_px>` is in **logical pixels**.
  - For tiled nodes: finds the nearest ancestor `Split` of the matching axis where the focused node is in `first` (`east`/`south`) or `second` (`west`/`north`), converts `delta_px` to a ratio delta against that split's current rect, and clamps to `[MIN_RATIO, MAX_RATIO]`.
  - For floating windows: adjusts the floating rect's corresponding edge directly.
- **Pointer interaction primitives** *(exact gesture feel & thresholds are deferred for hands-on experimentation; the shell owns interactive `PointerGrab` state while `leaf-core` exposes four pure primitives)*:
  - **Rich layout geometry**: `compute_layout` returns every visible leaf `(NodeId, LeafContent, Rect)` (so drags can target receptacles too) and every visible `Split` divider `(NodeId, SplitAxis, Rect)` for direct divider hover/drag.
  - **Direct split ratio set (`set_split_ratio(split_id, ratio)`)**: Sets a `Split`'s ratio directly from pointer position along the split's span (clamped to `[MIN_RATIO, MAX_RATIO]`), powering both `Mod4 + right-drag` (floating and tiled splits) and direct split-divider dragging.
  - **Atomic reposition (`reposition_node(source, target, DropPlacement)`)**: Supports `DropPlacement::Swap` (center drop: swap in place) and `DropPlacement::Split(Direction)` (edge drop: detach `source` with collapse repair and wrap `target` on that side, including across monitors/workspaces), with ancestor/descendant cycle guards.
  - **Commit-on-drop preview**: During tiled left-drags, the shell hit-tests `(x, y)` to classify the target zone (`Center` vs edge band) and renders a translucent drop preview reusing the `preselect` overlay pass, committing the tree mutation only on mouse-up to avoid mid-drag configure thrashing.

---

## 4. Layers: Tiled, Monocle, Floating, Fullscreen

Rendering and input hit-testing follow a strict layer stack per monitor (bottom to top) when the session is unlocked (`SessionLockState::Unlocked`):

1. **Background & Bottom `wlr-layer-shell`** (`swaybg`)
2. **Tiled / Monocle Layer**:
   - In **`Tiled`** mode: all non-receptacle leaves receive their BSP rects (minus inner/outer gaps; `smart_gaps` and `smart_borders` activate when **total leaf count == 1**). Raw partition integer arithmetic guarantees `first + second == parent`; emitted `ConfigureWindow` sizes are clamped to `>= 1x1` (and effective gaps clamped if `workarea` is too small) so `xdg_toplevel.configure(0, ...)` is never sent.
   - In **`Monocle`** mode: the derived focused tiled window fills the entire monitor `workarea` (no gaps, optional borderless), while the underlying BSP tree is preserved intact. `focus next`/`prev` cycles through tiled windows and skips receptacles.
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

`leaf-core` enforces these invariants via `proptest` across random sequences of map/unmap/split/preselect/receptacle/swap/resize/rotate/workspace-switch/monitor-hotplug operations:
1. **Tree validity**: Every `NodeId` reachable from a workspace `root` exists in `nodes`, has a consistent `parent` pointer, and forms a valid acyclic binary tree; no unreachable orphan nodes remain in `nodes`.
2. **Window exclusivity**: Every `WindowId` in `windows` appears in *exactly one* place (either one BSP leaf or one workspace's `floating` list), never both and never in two workspaces.
3. **Ratio bounds**: Every `Split.ratio` is finite and within `[MIN_RATIO, MAX_RATIO]`.
4. **Exact partition**: In `Tiled` mode with zero gaps, the union of all leaf rects (windows + receptacles) equals `monitor.workarea` with zero overlap, and every emitted configure rect has `width >= 1 && height >= 1`.
5. **Viewport bijection**: No two active monitors reference the same `WorkspaceId`.
6. **Referential workspace integrity**: For every workspace `ws`:
   - `ws.focused_target`: `TiledNode(nid)` is reachable from `ws.root`; `Floating(wid)` is in `ws.floating`; `Some` iff `ws.root.is_some() || !ws.floating.is_empty()`.
   - `ws.preselect`: if `Some((nid, _))`, `nid` is reachable from `ws.root`.
   - `ws.fullscreen`: if `Some(wid)`, `wid` belongs to `ws` (tiled or floating).
   - `ws.focus_history`: deduplicated, and every `wid` belongs to `ws`.
7. **Monitor focus**: `focused_monitor` is `Some` iff `monitors` is non-empty.
