//! Strict binary BSP tree data structures, traversal helpers, insertion, and collapse repair.

use serde::{Deserialize, Serialize};
use slotmap::SlotMap;

use crate::geometry::{Rect, clamp_ratio};
use crate::id::{NodeId, WindowId, WorkspaceId};
use crate::state::State;
use crate::types::{AutomaticScheme, Direction, FocusTarget, SplitAxis};

/// Workspace-scoped preselection targeting a leaf or internal `Split` node.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Preselect {
    pub direction: Direction,
    pub ratio: f32,
}

impl Preselect {
    #[must_use]
    pub fn new(direction: Direction, ratio: f32) -> Self {
        Self {
            direction,
            ratio: clamp_ratio(ratio),
        }
    }
}

/// Content of a BSP leaf node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "window_id", rename_all = "kebab-case")]
pub enum LeafContent {
    Window(WindowId),
    Receptacle,
}

/// Discriminant of a BSP tree node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum NodeKind {
    Split {
        axis: SplitAxis,
        ratio: f32,
        first: NodeId,
        second: NodeId,
    },
    Leaf(LeafContent),
}

/// A node in the BSP arena.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub parent: Option<NodeId>,
    pub kind: NodeKind,
}

impl Node {
    #[must_use]
    pub fn is_leaf(&self) -> bool {
        matches!(self.kind, NodeKind::Leaf(_))
    }

    #[must_use]
    pub fn is_receptacle(&self) -> bool {
        matches!(self.kind, NodeKind::Leaf(LeafContent::Receptacle))
    }

    #[must_use]
    pub fn window_id(&self) -> Option<WindowId> {
        match self.kind {
            NodeKind::Leaf(LeafContent::Window(wid)) => Some(wid),
            _ => None,
        }
    }
}

/// Collect all node IDs in the subtree rooted at `root` (pre-order).
#[must_use]
pub fn collect_subtree(nodes: &SlotMap<NodeId, Node>, root: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(nid) = stack.pop() {
        out.push(nid);
        if let Some(Node {
            kind: NodeKind::Split { first, second, .. },
            ..
        }) = nodes.get(nid)
        {
            stack.push(*second);
            stack.push(*first);
        }
    }
    out
}

/// Collect all leaf node IDs in the subtree rooted at `root` (left-to-right).
#[must_use]
pub fn collect_leaves(nodes: &SlotMap<NodeId, Node>, root: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(nid) = stack.pop() {
        if let Some(node) = nodes.get(nid) {
            match node.kind {
                NodeKind::Leaf(_) => out.push(nid),
                NodeKind::Split { first, second, .. } => {
                    stack.push(second);
                    stack.push(first);
                }
            }
        }
    }
    out
}

/// Collect all window leaves `(NodeId, WindowId)` in the subtree rooted at `root` (left-to-right).
#[must_use]
pub fn collect_window_leaves(
    nodes: &SlotMap<NodeId, Node>,
    root: NodeId,
) -> Vec<(NodeId, WindowId)> {
    collect_leaves(nodes, root)
        .into_iter()
        .filter_map(|nid| nodes.get(nid)?.window_id().map(|wid| (nid, wid)))
        .collect()
}

/// Collect all receptacle leaf node IDs in the subtree rooted at `root`.
#[must_use]
pub fn collect_receptacles(nodes: &SlotMap<NodeId, Node>, root: NodeId) -> Vec<NodeId> {
    collect_leaves(nodes, root)
        .into_iter()
        .filter(|&nid| nodes.get(nid).is_some_and(Node::is_receptacle))
        .collect()
}

/// Returns `true` if `maybe_ancestor` is equal to `node` or is an ancestor of `node`.
#[must_use]
pub fn is_ancestor(nodes: &SlotMap<NodeId, Node>, maybe_ancestor: NodeId, node: NodeId) -> bool {
    let mut cur = Some(node);
    while let Some(nid) = cur {
        if nid == maybe_ancestor {
            return true;
        }
        cur = nodes.get(nid).and_then(|n| n.parent);
    }
    false
}

/// Depth of `node` from the root (`0` for root).
#[must_use]
pub fn node_depth(nodes: &SlotMap<NodeId, Node>, node: NodeId) -> usize {
    let mut depth = 0;
    let mut cur = nodes.get(node).and_then(|n| n.parent);
    while let Some(nid) = cur {
        depth += 1;
        cur = nodes.get(nid).and_then(|n| n.parent);
    }
    depth
}

/// Number of leaves in the subtree rooted at `node`.
#[must_use]
pub fn subtree_leaf_count(nodes: &SlotMap<NodeId, Node>, node: NodeId) -> usize {
    collect_leaves(nodes, node).len()
}

/// Leftmost window leaf in the subtree rooted at `node`, if any.
#[must_use]
pub fn leftmost_window_leaf(nodes: &SlotMap<NodeId, Node>, node: NodeId) -> Option<WindowId> {
    collect_window_leaves(nodes, node)
        .into_iter()
        .next()
        .map(|(_, wid)| wid)
}

/// Find the `NodeId` holding `window_id` under `root`.
#[must_use]
pub fn find_window_node(
    nodes: &SlotMap<NodeId, Node>,
    root: Option<NodeId>,
    window_id: WindowId,
) -> Option<NodeId> {
    let root = root?;
    collect_window_leaves(nodes, root)
        .into_iter()
        .find_map(|(nid, wid)| (wid == window_id).then_some(nid))
}

/// Replace `old_child` with `new_child` in `parent_opt` (or in `ws_root` if `parent_opt` is `None`).
pub(crate) fn replace_child_link(
    nodes: &mut SlotMap<NodeId, Node>,
    ws_root: &mut Option<NodeId>,
    parent_opt: Option<NodeId>,
    old_child: NodeId,
    new_child: NodeId,
) {
    if let Some(parent_id) = parent_opt {
        if let Some(Node {
            kind: NodeKind::Split { first, second, .. },
            ..
        }) = nodes.get_mut(parent_id)
        {
            if *first == old_child {
                *first = new_child;
            } else if *second == old_child {
                *second = new_child;
            }
        }
    } else if *ws_root == Some(old_child) {
        *ws_root = Some(new_child);
    }
}

impl State {
    /// Wrap `target_id` with a new `Split` containing `new_leaf_id` according to `direction` and `ratio`.
    /// Returns the newly created `Split` node ID.
    pub(crate) fn wrap_node_with_split(
        &mut self,
        ws_id: WorkspaceId,
        target_id: NodeId,
        new_leaf_id: NodeId,
        direction: Direction,
        ratio: f32,
    ) -> NodeId {
        let parent_opt = self.nodes.get(target_id).and_then(|n| n.parent);
        let axis = direction.split_axis();
        let (first, second) = if direction.is_first_child() {
            (new_leaf_id, target_id)
        } else {
            (target_id, new_leaf_id)
        };
        let clamped = clamp_ratio(ratio);

        let split_id = self.nodes.insert(Node {
            parent: parent_opt,
            kind: NodeKind::Split {
                axis,
                ratio: clamped,
                first,
                second,
            },
        });

        if let Some(t) = self.nodes.get_mut(target_id) {
            t.parent = Some(split_id);
        }
        if let Some(nl) = self.nodes.get_mut(new_leaf_id) {
            nl.parent = Some(split_id);
        }

        if let Some(ws) = self.workspaces.get_mut(ws_id) {
            replace_child_link(
                &mut self.nodes,
                &mut ws.root,
                parent_opt,
                target_id,
                split_id,
            );
        }

        split_id
    }

    /// Compute the automatic split direction for splitting `target_id` on `ws_id`.
    pub(crate) fn auto_split_direction(&self, ws_id: WorkspaceId, target_id: NodeId) -> Direction {
        match self.config.automatic_scheme {
            AutomaticScheme::Spiral => {
                if node_depth(&self.nodes, target_id).is_multiple_of(2) {
                    Direction::East
                } else {
                    Direction::South
                }
            }
            AutomaticScheme::LongestSide => {
                // Find the monitor hosting ws_id (if any) to measure target_id's current rect.
                let rect = self.node_raw_rect(ws_id, target_id);
                match rect {
                    Some(r) if r.height > r.width => Direction::South,
                    _ => Direction::East,
                }
            }
        }
    }

    /// Insert a new tiled window into `ws_id` following the 4-priority BSP insertion rules:
    /// 1. Explicit `target_receptacle` (if it still exists as a receptacle in `ws_id`),
    /// 2. Active `ws.preselect`,
    /// 3. Focused receptacle (when `focused_target == Some(TiledNode(nid))` and `nid` is a receptacle),
    /// 4. Automatic insertion (`LongestSide` or `Spiral`), or `root` if tree is empty.
    pub(crate) fn insert_window_into_tree(
        &mut self,
        ws_id: WorkspaceId,
        win_id: WindowId,
        target_receptacle: Option<NodeId>,
    ) -> NodeId {
        // Priority 1: explicit target receptacle from a one-shot rule.
        if let Some(rec_id) = target_receptacle
            && self.is_receptacle_in_workspace(ws_id, rec_id)
        {
            if let Some(node) = self.nodes.get_mut(rec_id) {
                node.kind = NodeKind::Leaf(LeafContent::Window(win_id));
            }
            if let Some(ws) = self.workspaces.get_mut(ws_id)
                && ws.preselect.is_some_and(|(nid, _)| nid == rec_id)
            {
                ws.preselect = None;
            }
            return rec_id;
        }

        // Priority 2: active workspace preselection.
        let active_presel = self.workspaces.get(ws_id).and_then(|ws| ws.preselect);
        if let Some((target_id, presel)) = active_presel
            && self.node_belongs_to_workspace(ws_id, target_id)
        {
            let new_leaf = self.nodes.insert(Node {
                parent: None,
                kind: NodeKind::Leaf(LeafContent::Window(win_id)),
            });
            self.wrap_node_with_split(ws_id, target_id, new_leaf, presel.direction, presel.ratio);
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.preselect = None;
            }
            return new_leaf;
        }

        // Priority 3: focused receptacle (with no active preselection).
        let focused_target = self.workspaces.get(ws_id).and_then(|ws| ws.focused_target);
        if let Some(FocusTarget::TiledNode(nid)) = focused_target
            && self.is_receptacle_in_workspace(ws_id, nid)
        {
            if let Some(node) = self.nodes.get_mut(nid) {
                node.kind = NodeKind::Leaf(LeafContent::Window(win_id));
            }
            return nid;
        }

        // Priority 4: automatic insertion or empty root.
        let new_leaf = self.nodes.insert(Node {
            parent: None,
            kind: NodeKind::Leaf(LeafContent::Window(win_id)),
        });

        let root_opt = self.workspaces.get(ws_id).and_then(|ws| ws.root);
        let Some(root_id) = root_opt else {
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.root = Some(new_leaf);
                if ws.focused_target.is_none() {
                    ws.focused_target = Some(FocusTarget::TiledNode(new_leaf));
                }
            }
            return new_leaf;
        };

        let split_target = match focused_target {
            Some(FocusTarget::TiledNode(nid)) if self.node_belongs_to_workspace(ws_id, nid) => nid,
            _ => root_id,
        };
        let direction = self.auto_split_direction(ws_id, split_target);
        self.wrap_node_with_split(ws_id, split_target, new_leaf, direction, 0.5);
        new_leaf
    }

    /// Insert a new empty `Receptacle` leaf into `ws_id` using active preselection or auto-split.
    pub(crate) fn insert_receptacle_in_workspace(&mut self, ws_id: WorkspaceId) -> NodeId {
        let new_leaf = self.nodes.insert(Node {
            parent: None,
            kind: NodeKind::Leaf(LeafContent::Receptacle),
        });

        let active_presel = self.workspaces.get(ws_id).and_then(|ws| ws.preselect);
        if let Some((target_id, presel)) = active_presel
            && self.node_belongs_to_workspace(ws_id, target_id)
        {
            self.wrap_node_with_split(ws_id, target_id, new_leaf, presel.direction, presel.ratio);
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.preselect = None;
            }
            return new_leaf;
        }

        let root_opt = self.workspaces.get(ws_id).and_then(|ws| ws.root);
        let Some(root_id) = root_opt else {
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.root = Some(new_leaf);
                if ws.focused_target.is_none() {
                    ws.focused_target = Some(FocusTarget::TiledNode(new_leaf));
                }
            }
            return new_leaf;
        };

        let focused_target = self.workspaces.get(ws_id).and_then(|ws| ws.focused_target);
        let split_target = match focused_target {
            Some(FocusTarget::TiledNode(nid)) if self.node_belongs_to_workspace(ws_id, nid) => nid,
            _ => root_id,
        };
        let direction = self.auto_split_direction(ws_id, split_target);
        self.wrap_node_with_split(ws_id, split_target, new_leaf, direction, 0.5);
        new_leaf
    }

    /// Remove a leaf node from `ws_id`'s BSP tree with full parent collapse & reference repair.
    pub(crate) fn remove_tiled_leaf(
        &mut self,
        ws_id: WorkspaceId,
        leaf_id: NodeId,
    ) -> Option<LeafContent> {
        let node = self.nodes.get(leaf_id)?;
        let content = match node.kind {
            NodeKind::Leaf(c) => c,
            NodeKind::Split { .. } => return None,
        };
        let parent_opt = node.parent;
        self.nodes.remove(leaf_id);

        let mut surviving_sibling = None;

        match parent_opt {
            None => {
                if let Some(ws) = self.workspaces.get_mut(ws_id) {
                    if ws.root == Some(leaf_id) {
                        ws.root = None;
                    }
                    if ws.preselect.is_some_and(|(nid, _)| nid == leaf_id) {
                        ws.preselect = None;
                    }
                }
            }
            Some(split_id) => {
                if let Some(split_node) = self.nodes.remove(split_id) {
                    let grandparent_opt = split_node.parent;
                    if let NodeKind::Split { first, second, .. } = split_node.kind {
                        let sibling_id = if first == leaf_id { second } else { first };
                        surviving_sibling = Some(sibling_id);
                        if let Some(sib) = self.nodes.get_mut(sibling_id) {
                            sib.parent = grandparent_opt;
                        }
                        if let Some(ws) = self.workspaces.get_mut(ws_id) {
                            replace_child_link(
                                &mut self.nodes,
                                &mut ws.root,
                                grandparent_opt,
                                split_id,
                                sibling_id,
                            );
                            if ws.focused_target == Some(FocusTarget::TiledNode(split_id)) {
                                ws.focused_target = Some(FocusTarget::TiledNode(sibling_id));
                            }
                            if let Some((presel_nid, presel)) = ws.preselect {
                                if presel_nid == split_id {
                                    ws.preselect = Some((sibling_id, presel));
                                } else if presel_nid == leaf_id {
                                    ws.preselect = None;
                                }
                            }
                        }
                    }
                }
            }
        }

        if let LeafContent::Window(wid) = content
            && let Some(ws) = self.workspaces.get_mut(ws_id)
        {
            ws.focus_history.retain(|&id| id != wid);
            if ws.fullscreen == Some(wid) {
                ws.fullscreen = None;
            }
        }

        // Repair ws.focused_target if it pointed to the removed leaf.
        let needs_focus_repair = self
            .workspaces
            .get(ws_id)
            .is_some_and(|ws| ws.focused_target == Some(FocusTarget::TiledNode(leaf_id)));
        if needs_focus_repair {
            self.repair_workspace_focus(ws_id, surviving_sibling);
        }

        Some(content)
    }

    /// Collapse all receptacles in `ws_id`, returning the number removed.
    pub(crate) fn kill_receptacles_in_workspace(&mut self, ws_id: WorkspaceId) -> usize {
        let Some(root) = self.workspaces.get(ws_id).and_then(|ws| ws.root) else {
            return 0;
        };
        let recs = collect_receptacles(&self.nodes, root);
        let count = recs.len();
        for rec_id in recs {
            self.remove_tiled_leaf(ws_id, rec_id);
        }
        count
    }

    /// Check whether `nid` is reachable from `ws_id.root`.
    #[must_use]
    pub fn node_belongs_to_workspace(&self, ws_id: WorkspaceId, nid: NodeId) -> bool {
        let Some(root) = self.workspaces.get(ws_id).and_then(|ws| ws.root) else {
            return false;
        };
        is_ancestor(&self.nodes, root, nid)
    }

    /// Check whether `nid` is a `Receptacle` reachable from `ws_id.root`.
    #[must_use]
    pub fn is_receptacle_in_workspace(&self, ws_id: WorkspaceId, nid: NodeId) -> bool {
        self.node_belongs_to_workspace(ws_id, nid)
            && self.nodes.get(nid).is_some_and(Node::is_receptacle)
    }

    /// Compute the raw (zero-gap) rectangle of `node_id` on `ws_id` using its hosting monitor's
    /// `workarea` (or `None` if `ws_id` is not currently viewed on any monitor).
    #[must_use]
    pub fn node_raw_rect(&self, ws_id: WorkspaceId, node_id: NodeId) -> Option<Rect> {
        let root = self.workspaces.get(ws_id)?.root?;
        let workarea = self
            .monitor_for_workspace(ws_id)
            .and_then(|mid| self.monitors.get(mid))
            .map(|m| m.workarea)?;
        node_rect_in_tree(&self.nodes, root, workarea, node_id)
    }
}

/// Recursively compute the raw bounding rectangle of `target` within `root` starting from `area`.
#[must_use]
pub fn node_rect_in_tree(
    nodes: &SlotMap<NodeId, Node>,
    current: NodeId,
    area: Rect,
    target: NodeId,
) -> Option<Rect> {
    if current == target {
        return Some(area);
    }
    let Node {
        kind:
            NodeKind::Split {
                axis,
                ratio,
                first,
                second,
            },
        ..
    } = nodes.get(current)?
    else {
        return None;
    };
    let (r1, r2) = match axis {
        SplitAxis::Horizontal => area.split_horizontal(*ratio),
        SplitAxis::Vertical => area.split_vertical(*ratio),
    };
    node_rect_in_tree(nodes, *first, r1, target)
        .or_else(|| node_rect_in_tree(nodes, *second, r2, target))
}
