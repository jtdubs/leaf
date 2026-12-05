//! Canonical alternating N-ary split tree data structures, traversal helpers,
//! normalization, auto-equalizing insertion, and collapse repair.

use serde::{Deserialize, Serialize};
use slotmap::SlotMap;

use crate::geometry::{Rect, clamp_ratio};
use crate::id::{NodeId, WindowId, WorkspaceId};
use crate::state::State;
use crate::types::{AutomaticScheme, Direction, FocusTarget, Mark, SplitAxis};

/// Target of a workspace preselection (any node or canonical contiguous sibling slice).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "kebab-case")]
pub enum PreselectTarget {
    Node(NodeId),
    Slice {
        parent: NodeId,
        start: usize,
        end: usize,
    },
}

/// Workspace-scoped preselection targeting a leaf, internal `Split`, or contiguous `TiledSlice`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Preselect {
    pub direction: Direction,
    /// `None` => auto-equalize (default); `Some(r)` clamped to `[MIN_RATIO, MAX_RATIO]`.
    pub ratio: Option<f32>,
}

impl Preselect {
    #[must_use]
    pub fn new(direction: Direction, ratio: Option<f32>) -> Self {
        Self {
            direction,
            ratio: ratio.map(clamp_ratio),
        }
    }
}

/// Content of a tree leaf node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "window_id", rename_all = "kebab-case")]
pub enum LeafContent {
    Window(WindowId),
    Receptacle,
}

/// A weighted child entry inside an internal N-ary [`NodeKind::Split`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SplitChild {
    pub node: NodeId,
    /// Strictly `> 0.0` and finite; child share = `weight / sum(weights)`.
    pub weight: f32,
}

/// Discriminant of a tiling tree node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum NodeKind {
    Split {
        axis: SplitAxis,
        children: Vec<SplitChild>,
    },
    Leaf(LeafContent),
}

/// A node in the tiling tree arena.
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
    pub fn is_split(&self) -> bool {
        matches!(self.kind, NodeKind::Split { .. })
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

/// Rescale weights in `children` if they drift near float underflow/overflow, preserving ratios.
pub(crate) fn stabilize_weights(children: &mut [SplitChild]) {
    if children.is_empty() {
        return;
    }
    let mut min_w = f32::INFINITY;
    let mut max_w = 0.0_f32;
    let mut sum: f64 = 0.0;
    for ch in children.iter() {
        if ch.weight.is_finite() && ch.weight > 0.0 {
            min_w = min_w.min(ch.weight);
            max_w = max_w.max(ch.weight);
            sum += f64::from(ch.weight);
        } else {
            min_w = 0.0;
        }
    }
    if !sum.is_finite() || sum <= 0.0 {
        for ch in children.iter_mut() {
            ch.weight = 1.0;
        }
        return;
    }
    if min_w < 1e-4 || max_w > 1e4 {
        let target_sum = children.len() as f64;
        for ch in children.iter_mut() {
            let scaled = if ch.weight.is_finite() && ch.weight > 0.0 {
                (f64::from(ch.weight) / sum * target_sum) as f32
            } else {
                1e-4
            };
            ch.weight = scaled.max(1e-4);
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
            kind: NodeKind::Split { children, .. },
            ..
        }) = nodes.get(nid)
        {
            for ch in children.iter().rev() {
                stack.push(ch.node);
            }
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
            match &node.kind {
                NodeKind::Leaf(_) => out.push(nid),
                NodeKind::Split { children, .. } => {
                    for ch in children.iter().rev() {
                        stack.push(ch.node);
                    }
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

/// Returns `true` if `node` lies within `target` (either inside `Node(nid)` or inside any
/// child of `Slice { parent, start, end }`).
#[must_use]
pub fn is_node_in_target(
    nodes: &SlotMap<NodeId, Node>,
    target: PreselectTarget,
    node: NodeId,
) -> bool {
    match target {
        PreselectTarget::Node(nid) => is_ancestor(nodes, nid, node),
        PreselectTarget::Slice { parent, start, end } => {
            let Some(Node {
                kind: NodeKind::Split { children, .. },
                ..
            }) = nodes.get(parent)
            else {
                return false;
            };
            children
                .get(start..end)
                .is_some_and(|slice| slice.iter().any(|ch| is_ancestor(nodes, ch.node, node)))
        }
    }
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

/// Find the index of `child_id` inside `parent_id`'s `children`.
#[must_use]
pub fn child_index_in_parent(
    nodes: &SlotMap<NodeId, Node>,
    parent_id: NodeId,
    child_id: NodeId,
) -> Option<usize> {
    let Node {
        kind: NodeKind::Split { children, .. },
        ..
    } = nodes.get(parent_id)?
    else {
        return None;
    };
    children.iter().position(|ch| ch.node == child_id)
}

/// Canonicalize a slice `(parent, start..end)` into a [`FocusTarget`]:
/// - length `1` -> `TiledNode(child)`
/// - length `len` -> `TiledNode(parent)`
/// - `2 <= len_slice < len` -> `TiledSlice { parent, start, end }`
#[must_use]
pub fn canonicalize_focus_slice(
    nodes: &SlotMap<NodeId, Node>,
    parent: NodeId,
    start: usize,
    end: usize,
) -> Option<FocusTarget> {
    let Node {
        kind: NodeKind::Split { children, .. },
        ..
    } = nodes.get(parent)?
    else {
        return None;
    };
    let len = children.len();
    if start >= end || end > len {
        return None;
    }
    let count = end - start;
    if count == 1 {
        Some(FocusTarget::TiledNode(children[start].node))
    } else if count == len {
        Some(FocusTarget::TiledNode(parent))
    } else {
        Some(FocusTarget::TiledSlice { parent, start, end })
    }
}

/// Canonicalize a slice `(parent, start..end)` into a [`PreselectTarget`].
#[must_use]
pub fn canonicalize_preselect_slice(
    nodes: &SlotMap<NodeId, Node>,
    parent: NodeId,
    start: usize,
    end: usize,
) -> Option<PreselectTarget> {
    let Node {
        kind: NodeKind::Split { children, .. },
        ..
    } = nodes.get(parent)?
    else {
        return None;
    };
    let len = children.len();
    if start >= end || end > len {
        return None;
    }
    let count = end - start;
    if count == 1 {
        Some(PreselectTarget::Node(children[start].node))
    } else if count == len {
        Some(PreselectTarget::Node(parent))
    } else {
        Some(PreselectTarget::Slice { parent, start, end })
    }
}

/// Check whether `(parent, start..end)` is a valid canonical slice (`2 <= end - start < len`).
#[must_use]
pub fn is_valid_canonical_slice(
    nodes: &SlotMap<NodeId, Node>,
    parent: NodeId,
    start: usize,
    end: usize,
) -> bool {
    let Some(Node {
        kind: NodeKind::Split { children, .. },
        ..
    }) = nodes.get(parent)
    else {
        return false;
    };
    let len = children.len();
    start < end && end <= len && (end - start) >= 2 && (end - start) < len
}

/// Replace `old_child` with `new_child` in `parent_opt` (preserving the slot's weight)
/// or in `ws_root` if `parent_opt` is `None`.
pub(crate) fn replace_child_link(
    nodes: &mut SlotMap<NodeId, Node>,
    ws_root: &mut Option<NodeId>,
    parent_opt: Option<NodeId>,
    old_child: NodeId,
    new_child: NodeId,
) {
    if let Some(parent_id) = parent_opt {
        if let Some(Node {
            kind: NodeKind::Split { children, .. },
            ..
        }) = nodes.get_mut(parent_id)
            && let Some(slot) = children.iter_mut().find(|ch| ch.node == old_child)
        {
            slot.node = new_child;
        }
    } else if *ws_root == Some(old_child) {
        *ws_root = Some(new_child);
    }
}

/// Compute the average weight of a `Split`'s children (falling back to `1.0`).
fn average_child_weight(children: &[SplitChild]) -> f32 {
    if children.is_empty() {
        return 1.0;
    }
    let sum: f64 = children.iter().map(|ch| f64::from(ch.weight)).sum();
    let avg = (sum / (children.len() as f64)) as f32;
    if avg.is_finite() && avg > 0.0 {
        avg
    } else {
        1.0
    }
}

impl State {
    /// Enforce canonical alternating N-ary tree invariants on `ws_id` until fixed point:
    /// - Collapses any `Split` with `children.len() == 1` to its sole child.
    /// - Splices any child `Split` whose `axis == parent.axis` into `parent.children`
    ///   with proportional weight preservation.
    /// - Repairs `ws.focused_target` and `ws.preselect` across collapses and splices.
    pub(crate) fn normalize_workspace(&mut self, ws_id: WorkspaceId) {
        loop {
            if !self.normalize_step(ws_id) {
                break;
            }
        }
    }

    fn normalize_step(&mut self, ws_id: WorkspaceId) -> bool {
        let Some(root) = self.workspaces.get(ws_id).and_then(|ws| ws.root) else {
            return false;
        };
        let all_nodes = collect_subtree(&self.nodes, root);

        // Pass 1: Collapse any Split with 0 or 1 children.
        for &nid in &all_nodes {
            let Some(node) = self.nodes.get(nid) else {
                continue;
            };
            let NodeKind::Split { children, .. } = &node.kind else {
                continue;
            };
            if children.len() == 1 {
                let sole_child = children[0].node;
                let parent_opt = node.parent;
                self.nodes.remove(nid);

                if let Some(child_node) = self.nodes.get_mut(sole_child) {
                    child_node.parent = parent_opt;
                }
                if let Some(ws) = self.workspaces.get_mut(ws_id) {
                    replace_child_link(&mut self.nodes, &mut ws.root, parent_opt, nid, sole_child);
                    match ws.focused_target {
                        Some(FocusTarget::TiledNode(id)) if id == nid => {
                            ws.focused_target = Some(FocusTarget::TiledNode(sole_child));
                        }
                        Some(FocusTarget::TiledSlice { parent, .. }) if parent == nid => {
                            ws.focused_target = Some(FocusTarget::TiledNode(sole_child));
                        }
                        _ => {}
                    }
                    if let Some((pt, presel)) = ws.preselect {
                        match pt {
                            PreselectTarget::Node(id) if id == nid => {
                                ws.preselect = Some((PreselectTarget::Node(sole_child), presel));
                            }
                            PreselectTarget::Slice { parent, .. } if parent == nid => {
                                ws.preselect = Some((PreselectTarget::Node(sole_child), presel));
                            }
                            _ => {}
                        }
                    }
                    if ws.visual_anchor.is_some_and(|va| va.parent == nid) {
                        ws.visual_anchor = None;
                    }
                }
                if let Some(mark) = self.mark
                    && mark.workspace_id == ws_id
                {
                    match mark.target {
                        PreselectTarget::Node(id) if id == nid => {
                            self.mark = Some(Mark {
                                workspace_id: ws_id,
                                target: PreselectTarget::Node(sole_child),
                            });
                        }
                        PreselectTarget::Slice { parent, .. } if parent == nid => {
                            self.mark = Some(Mark {
                                workspace_id: ws_id,
                                target: PreselectTarget::Node(sole_child),
                            });
                        }
                        _ => {}
                    }
                }
                return true;
            }
        }

        // Pass 2: Splice any child Split whose axis matches its parent Split's axis.
        for &pid in &all_nodes {
            let splice_candidate = {
                let Some(Node {
                    kind:
                        NodeKind::Split {
                            axis: parent_axis,
                            children,
                        },
                    ..
                }) = self.nodes.get(pid)
                else {
                    continue;
                };
                children.iter().enumerate().find_map(|(idx, ch)| {
                    if let Some(Node {
                        kind: NodeKind::Split { axis, .. },
                        ..
                    }) = self.nodes.get(ch.node)
                        && *axis == *parent_axis
                    {
                        Some((idx, ch.node, ch.weight))
                    } else {
                        None
                    }
                })
            };

            if let Some((idx, child_split_id, slot_weight)) = splice_candidate {
                let Some(Node {
                    kind:
                        NodeKind::Split {
                            children: grand_children,
                            ..
                        },
                    ..
                }) = self.nodes.remove(child_split_id)
                else {
                    return true;
                };

                let k = grand_children.len();
                let gc_sum: f64 = grand_children.iter().map(|ch| f64::from(ch.weight)).sum();
                let scaled: Vec<SplitChild> = grand_children
                    .into_iter()
                    .map(|ch| {
                        let w = if gc_sum.is_finite() && gc_sum > 0.0 {
                            (f64::from(ch.weight) / gc_sum * f64::from(slot_weight)) as f32
                        } else {
                            slot_weight / (k.max(1) as f32)
                        };
                        SplitChild {
                            node: ch.node,
                            weight: if w.is_finite() && w > 0.0 { w } else { 1e-4 },
                        }
                    })
                    .collect();

                for ch in &scaled {
                    if let Some(gc) = self.nodes.get_mut(ch.node) {
                        gc.parent = Some(pid);
                    }
                }

                if let Some(Node {
                    kind: NodeKind::Split { children, .. },
                    ..
                }) = self.nodes.get_mut(pid)
                {
                    children.splice(idx..=idx, scaled);
                    stabilize_weights(children);
                }

                // Repair focused_target, preselect, and mark for the splice of `child_split_id` at `idx` (len `k`).
                let cur_focus = self.workspaces.get(ws_id).and_then(|ws| ws.focused_target);
                let new_focus = cur_focus.and_then(|ft| match ft {
                    FocusTarget::TiledNode(id) if id == child_split_id => {
                        canonicalize_focus_slice(&self.nodes, pid, idx, idx + k)
                    }
                    FocusTarget::TiledSlice { parent, start, end } if parent == child_split_id => {
                        canonicalize_focus_slice(&self.nodes, pid, idx + start, idx + end)
                    }
                    FocusTarget::TiledSlice { parent, start, end } if parent == pid => {
                        let ns = if idx < start { start + k - 1 } else { start };
                        let ne = if idx < end { end + k - 1 } else { end };
                        canonicalize_focus_slice(&self.nodes, pid, ns, ne)
                    }
                    other => Some(other),
                });

                let cur_presel = self.workspaces.get(ws_id).and_then(|ws| ws.preselect);
                let new_presel = cur_presel.and_then(|(pt, presel)| {
                    let mapped = match pt {
                        PreselectTarget::Node(id) if id == child_split_id => {
                            canonicalize_preselect_slice(&self.nodes, pid, idx, idx + k)
                        }
                        PreselectTarget::Slice { parent, start, end }
                            if parent == child_split_id =>
                        {
                            canonicalize_preselect_slice(&self.nodes, pid, idx + start, idx + end)
                        }
                        PreselectTarget::Slice { parent, start, end } if parent == pid => {
                            let ns = if idx < start { start + k - 1 } else { start };
                            let ne = if idx < end { end + k - 1 } else { end };
                            canonicalize_preselect_slice(&self.nodes, pid, ns, ne)
                        }
                        other => Some(other),
                    };
                    mapped.map(|t| (t, presel))
                });

                if let Some(mark) = self.mark
                    && mark.workspace_id == ws_id
                {
                    let mapped = match mark.target {
                        PreselectTarget::Node(id) if id == child_split_id => {
                            canonicalize_preselect_slice(&self.nodes, pid, idx, idx + k)
                        }
                        PreselectTarget::Slice { parent, start, end }
                            if parent == child_split_id =>
                        {
                            canonicalize_preselect_slice(&self.nodes, pid, idx + start, idx + end)
                        }
                        PreselectTarget::Slice { parent, start, end } if parent == pid => {
                            let ns = if idx < start { start + k - 1 } else { start };
                            let ne = if idx < end { end + k - 1 } else { end };
                            canonicalize_preselect_slice(&self.nodes, pid, ns, ne)
                        }
                        other => Some(other),
                    };
                    self.mark = mapped.map(|target| Mark {
                        workspace_id: ws_id,
                        target,
                    });
                }

                if let Some(ws) = self.workspaces.get_mut(ws_id) {
                    ws.focused_target = new_focus;
                    ws.preselect = new_presel;
                    if ws
                        .visual_anchor
                        .is_some_and(|va| va.parent == child_split_id || va.parent == pid)
                    {
                        ws.visual_anchor = None;
                    }
                }
                return true;
            }
        }

        // Pass 3: Stabilize weights on all Split nodes.
        for &nid in &all_nodes {
            if let Some(Node {
                kind: NodeKind::Split { children, .. },
                ..
            }) = self.nodes.get_mut(nid)
            {
                stabilize_weights(children);
            }
        }

        false
    }

    /// Wrap `target_id` with a new binary `Split` containing `new_node_id` according to
    /// `direction` and `ratio`, then run `normalize_workspace`.
    pub(crate) fn wrap_node_with_split(
        &mut self,
        ws_id: WorkspaceId,
        target_id: NodeId,
        new_node_id: NodeId,
        direction: Direction,
        ratio: f32,
    ) {
        let parent_opt = self.nodes.get(target_id).and_then(|n| n.parent);
        let axis = direction.split_axis();
        let clamped = clamp_ratio(ratio);
        let children = if direction.is_first_child() {
            vec![
                SplitChild {
                    node: new_node_id,
                    weight: clamped,
                },
                SplitChild {
                    node: target_id,
                    weight: 1.0 - clamped,
                },
            ]
        } else {
            vec![
                SplitChild {
                    node: target_id,
                    weight: clamped,
                },
                SplitChild {
                    node: new_node_id,
                    weight: 1.0 - clamped,
                },
            ]
        };

        let split_id = self.nodes.insert(Node {
            parent: parent_opt,
            kind: NodeKind::Split { axis, children },
        });

        if let Some(t) = self.nodes.get_mut(target_id) {
            t.parent = Some(split_id);
        }
        if let Some(nl) = self.nodes.get_mut(new_node_id) {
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

        self.normalize_workspace(ws_id);
    }

    /// Canonical N-ary insertion of `new_node_id` relative to `target` in `direction` with
    /// optional `ratio` (`None` => auto-equalize).
    pub(crate) fn insert_node_at_target(
        &mut self,
        ws_id: WorkspaceId,
        target: PreselectTarget,
        new_node_id: NodeId,
        direction: Direction,
        ratio: Option<f32>,
    ) {
        let axis = direction.split_axis();
        let before = direction.is_first_child();

        match target {
            PreselectTarget::Node(target_id) => {
                // If target's parent is already a Split with the same axis and no explicit ratio,
                // insert directly into parent.children with average sibling weight (auto-equalize).
                let same_axis_parent = if ratio.is_none() {
                    self.nodes
                        .get(target_id)
                        .and_then(|n| n.parent)
                        .and_then(|pid| {
                            let Node {
                                kind: NodeKind::Split { axis: p_axis, .. },
                                ..
                            } = self.nodes.get(pid)?
                            else {
                                return None;
                            };
                            if *p_axis == axis {
                                let idx = child_index_in_parent(&self.nodes, pid, target_id)?;
                                Some((pid, idx))
                            } else {
                                None
                            }
                        })
                } else {
                    None
                };

                if let Some((parent_id, idx)) = same_axis_parent {
                    let insert_idx = if before { idx } else { idx + 1 };
                    if let Some(Node {
                        kind: NodeKind::Split { children, .. },
                        ..
                    }) = self.nodes.get_mut(parent_id)
                    {
                        let avg_w = average_child_weight(children);
                        children.insert(
                            insert_idx,
                            SplitChild {
                                node: new_node_id,
                                weight: avg_w,
                            },
                        );
                    }
                    if let Some(nl) = self.nodes.get_mut(new_node_id) {
                        nl.parent = Some(parent_id);
                    }
                    self.shift_targets_for_insertion(ws_id, parent_id, insert_idx);
                    self.normalize_workspace(ws_id);
                } else {
                    self.wrap_node_with_split(
                        ws_id,
                        target_id,
                        new_node_id,
                        direction,
                        ratio.unwrap_or(0.5),
                    );
                }
            }
            PreselectTarget::Slice { parent, start, end } => {
                let Some(parent_axis) = self.nodes.get(parent).and_then(|n| match n.kind {
                    NodeKind::Split { axis, .. } => Some(axis),
                    NodeKind::Leaf(_) => None,
                }) else {
                    return;
                };

                if parent_axis == axis && ratio.is_none() {
                    // Same-axis slice insertion: insert into parent at `start` (before) or `end` (after).
                    let insert_idx = if before { start } else { end };
                    if let Some(Node {
                        kind: NodeKind::Split { children, .. },
                        ..
                    }) = self.nodes.get_mut(parent)
                    {
                        let avg_w = average_child_weight(children);
                        children.insert(
                            insert_idx,
                            SplitChild {
                                node: new_node_id,
                                weight: avg_w,
                            },
                        );
                    }
                    if let Some(nl) = self.nodes.get_mut(new_node_id) {
                        nl.parent = Some(parent);
                    }
                    self.shift_targets_for_insertion(ws_id, parent, insert_idx);
                    self.normalize_workspace(ws_id);
                } else {
                    // Orthogonal axis (or explicit ratio on same-axis slice):
                    // wrap parent.children[start..end] into an inner Split(parent_axis),
                    // pair it with new_node_id inside outer Split(axis), and place outer
                    // Split in parent.children[start] with combined weight W_slice.
                    let slice_children: Vec<SplitChild> = match self.nodes.get_mut(parent) {
                        Some(Node {
                            kind: NodeKind::Split { children, .. },
                            ..
                        }) if start < end && end <= children.len() => {
                            children.drain(start..end).collect()
                        }
                        _ => return,
                    };
                    let w_slice: f32 = slice_children
                        .iter()
                        .map(|ch| ch.weight)
                        .sum::<f32>()
                        .max(1e-4);

                    let inner_split = self.nodes.insert(Node {
                        parent: None,
                        kind: NodeKind::Split {
                            axis: parent_axis,
                            children: slice_children,
                        },
                    });
                    // Reparent slice children to inner_split.
                    if let Some(Node {
                        kind: NodeKind::Split { children, .. },
                        ..
                    }) = self.nodes.get(inner_split)
                    {
                        let child_ids: Vec<NodeId> = children.iter().map(|ch| ch.node).collect();
                        for cid in child_ids {
                            if let Some(cn) = self.nodes.get_mut(cid) {
                                cn.parent = Some(inner_split);
                            }
                        }
                    }

                    let r = clamp_ratio(ratio.unwrap_or(0.5));
                    let outer_children = if before {
                        vec![
                            SplitChild {
                                node: new_node_id,
                                weight: r,
                            },
                            SplitChild {
                                node: inner_split,
                                weight: 1.0 - r,
                            },
                        ]
                    } else {
                        vec![
                            SplitChild {
                                node: inner_split,
                                weight: r,
                            },
                            SplitChild {
                                node: new_node_id,
                                weight: 1.0 - r,
                            },
                        ]
                    };

                    let outer_split = self.nodes.insert(Node {
                        parent: Some(parent),
                        kind: NodeKind::Split {
                            axis,
                            children: outer_children,
                        },
                    });
                    if let Some(n) = self.nodes.get_mut(inner_split) {
                        n.parent = Some(outer_split);
                    }
                    if let Some(n) = self.nodes.get_mut(new_node_id) {
                        n.parent = Some(outer_split);
                    }

                    if let Some(Node {
                        kind: NodeKind::Split { children, .. },
                        ..
                    }) = self.nodes.get_mut(parent)
                    {
                        children.insert(
                            start,
                            SplitChild {
                                node: outer_split,
                                weight: w_slice,
                            },
                        );
                    }

                    // Repair focused_target and mark if they referenced a slice on `parent`.
                    let cur_focus = self.workspaces.get(ws_id).and_then(|ws| ws.focused_target);
                    if let Some(FocusTarget::TiledSlice {
                        parent: fp,
                        start: fs,
                        end: fe,
                    }) = cur_focus
                        && fp == parent
                    {
                        let repaired = if fs == start && fe == end {
                            Some(FocusTarget::TiledNode(inner_split))
                        } else {
                            Some(FocusTarget::TiledNode(parent))
                        };
                        if let Some(ws) = self.workspaces.get_mut(ws_id) {
                            ws.focused_target = repaired;
                        }
                    }

                    if let Some(mark) = self.mark
                        && mark.workspace_id == ws_id
                        && let PreselectTarget::Slice {
                            parent: mp,
                            start: ms,
                            end: me,
                        } = mark.target
                        && mp == parent
                    {
                        self.mark = Some(Mark {
                            workspace_id: ws_id,
                            target: if ms == start && me == end {
                                PreselectTarget::Node(inner_split)
                            } else {
                                PreselectTarget::Node(parent)
                            },
                        });
                    }

                    if let Some(ws) = self.workspaces.get_mut(ws_id)
                        && ws.visual_anchor.is_some_and(|va| va.parent == parent)
                    {
                        ws.visual_anchor = None;
                    }

                    self.normalize_workspace(ws_id);
                }
            }
        }
    }

    /// Shift any `TiledSlice` in `ws.focused_target`, `ws.preselect`, or `self.mark` referencing
    /// `parent_id` after inserting a single child at `insert_idx`.
    fn shift_targets_for_insertion(
        &mut self,
        ws_id: WorkspaceId,
        parent_id: NodeId,
        insert_idx: usize,
    ) {
        let cur_focus = self.workspaces.get(ws_id).and_then(|ws| ws.focused_target);
        if let Some(FocusTarget::TiledSlice { parent, start, end }) = cur_focus
            && parent == parent_id
        {
            let ns = if insert_idx <= start {
                start + 1
            } else {
                start
            };
            let ne = if insert_idx < end { end + 1 } else { end };
            let repaired = canonicalize_focus_slice(&self.nodes, parent_id, ns, ne);
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.focused_target = repaired;
            }
        }

        let cur_presel = self.workspaces.get(ws_id).and_then(|ws| ws.preselect);
        if let Some((PreselectTarget::Slice { parent, start, end }, presel)) = cur_presel
            && parent == parent_id
        {
            let ns = if insert_idx <= start {
                start + 1
            } else {
                start
            };
            let ne = if insert_idx < end { end + 1 } else { end };
            let repaired =
                canonicalize_preselect_slice(&self.nodes, parent_id, ns, ne).map(|t| (t, presel));
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.preselect = repaired;
            }
        }

        if let Some(mark) = self.mark
            && mark.workspace_id == ws_id
            && let PreselectTarget::Slice { parent, start, end } = mark.target
            && parent == parent_id
        {
            let ns = if insert_idx <= start {
                start + 1
            } else {
                start
            };
            let ne = if insert_idx < end { end + 1 } else { end };
            self.mark =
                canonicalize_preselect_slice(&self.nodes, parent_id, ns, ne).map(|target| Mark {
                    workspace_id: ws_id,
                    target,
                });
        }

        if let Some(ws) = self.workspaces.get_mut(ws_id)
            && ws.visual_anchor.is_some_and(|va| va.parent == parent_id)
        {
            ws.visual_anchor = None;
        }
    }

    /// Compute the automatic split direction for splitting `target` on `ws_id`.
    pub(crate) fn auto_split_direction(
        &self,
        ws_id: WorkspaceId,
        target: PreselectTarget,
    ) -> Direction {
        match self.config.automatic_scheme {
            AutomaticScheme::Spiral => {
                // Orthogonal to the target's parent axis (or Horizontal at root).
                let parent_axis = match target {
                    PreselectTarget::Node(nid) => {
                        self.nodes.get(nid).and_then(|n| n.parent).and_then(|pid| {
                            match self.nodes.get(pid)?.kind {
                                NodeKind::Split { axis, .. } => Some(axis),
                                NodeKind::Leaf(_) => None,
                            }
                        })
                    }
                    PreselectTarget::Slice { parent, .. } => {
                        self.nodes.get(parent).and_then(|n| match n.kind {
                            NodeKind::Split { axis, .. } => Some(axis),
                            NodeKind::Leaf(_) => None,
                        })
                    }
                };
                match parent_axis {
                    Some(SplitAxis::Horizontal) => Direction::South,
                    Some(SplitAxis::Vertical) | None => Direction::East,
                }
            }
            AutomaticScheme::LongestSide => {
                let rect = self.target_raw_rect(ws_id, target);
                match rect {
                    Some(r) if r.height > r.width => Direction::South,
                    _ => Direction::East,
                }
            }
        }
    }

    /// Insert a new tiled window into `ws_id` following the 4-priority insertion rules:
    /// 1. Explicit `target_receptacle` (if it still exists as a receptacle in `ws_id`),
    /// 2. Active `ws.preselect` (node or slice),
    /// 3. Focused receptacle (when `focused_target == Some(TiledNode(nid))` and `nid` is a receptacle),
    /// 4. Automatic insertion (`LongestSide` or `Spiral`) with auto-equalize, or `root` if empty.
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
                && ws
                    .preselect
                    .is_some_and(|(t, _)| t == PreselectTarget::Node(rec_id))
            {
                ws.preselect = None;
            }
            return rec_id;
        }

        // Priority 2: active workspace preselection.
        let active_presel = self.workspaces.get(ws_id).and_then(|ws| ws.preselect);
        if let Some((target, presel)) = active_presel
            && self.target_belongs_to_workspace(ws_id, target)
        {
            let new_leaf = self.nodes.insert(Node {
                parent: None,
                kind: NodeKind::Leaf(LeafContent::Window(win_id)),
            });
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.preselect = None;
            }
            self.insert_node_at_target(ws_id, target, new_leaf, presel.direction, presel.ratio);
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
            Some(FocusTarget::TiledNode(nid)) if self.node_belongs_to_workspace(ws_id, nid) => {
                PreselectTarget::Node(nid)
            }
            Some(FocusTarget::TiledSlice { parent, start, end })
                if self.target_belongs_to_workspace(
                    ws_id,
                    PreselectTarget::Slice { parent, start, end },
                ) =>
            {
                PreselectTarget::Slice { parent, start, end }
            }
            _ => PreselectTarget::Node(root_id),
        };
        let direction = self.auto_split_direction(ws_id, split_target);
        self.insert_node_at_target(ws_id, split_target, new_leaf, direction, None);
        new_leaf
    }

    /// Insert a new empty `Receptacle` leaf into `ws_id` using active preselection or auto-split.
    pub(crate) fn insert_receptacle_in_workspace(&mut self, ws_id: WorkspaceId) -> NodeId {
        let new_leaf = self.nodes.insert(Node {
            parent: None,
            kind: NodeKind::Leaf(LeafContent::Receptacle),
        });

        let active_presel = self.workspaces.get(ws_id).and_then(|ws| ws.preselect);
        if let Some((target, presel)) = active_presel
            && self.target_belongs_to_workspace(ws_id, target)
        {
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.preselect = None;
            }
            self.insert_node_at_target(ws_id, target, new_leaf, presel.direction, presel.ratio);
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
            Some(FocusTarget::TiledNode(nid)) if self.node_belongs_to_workspace(ws_id, nid) => {
                PreselectTarget::Node(nid)
            }
            Some(FocusTarget::TiledSlice { parent, start, end })
                if self.target_belongs_to_workspace(
                    ws_id,
                    PreselectTarget::Slice { parent, start, end },
                ) =>
            {
                PreselectTarget::Slice { parent, start, end }
            }
            _ => PreselectTarget::Node(root_id),
        };
        let direction = self.auto_split_direction(ws_id, split_target);
        self.insert_node_at_target(ws_id, split_target, new_leaf, direction, None);
        new_leaf
    }

    /// Open a new empty `Receptacle` on the `direction` (`West`/`East`/`North`/`South`) side of
    /// the current selection (`Leaf`, `Split`, or `TiledSlice`), focusing the new receptacle.
    pub(crate) fn open_receptacle_in_workspace(
        &mut self,
        ws_id: WorkspaceId,
        direction: Direction,
    ) -> NodeId {
        let new_leaf = self.nodes.insert(Node {
            parent: None,
            kind: NodeKind::Leaf(LeafContent::Receptacle),
        });

        let root_opt = self.workspaces.get(ws_id).and_then(|ws| ws.root);
        let Some(root_id) = root_opt else {
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.root = Some(new_leaf);
                ws.focused_target = Some(FocusTarget::TiledNode(new_leaf));
                ws.navigation_depth = None;
                ws.visual_anchor = None;
                ws.resize_edge = None;
            }
            return new_leaf;
        };

        let focused_target = self.workspaces.get(ws_id).and_then(|ws| ws.focused_target);
        let split_target = match focused_target {
            Some(FocusTarget::TiledNode(nid)) if self.node_belongs_to_workspace(ws_id, nid) => {
                PreselectTarget::Node(nid)
            }
            Some(FocusTarget::TiledSlice { parent, start, end })
                if self.target_belongs_to_workspace(
                    ws_id,
                    PreselectTarget::Slice { parent, start, end },
                ) =>
            {
                PreselectTarget::Slice { parent, start, end }
            }
            _ => PreselectTarget::Node(root_id),
        };

        self.insert_node_at_target(ws_id, split_target, new_leaf, direction, None);
        if let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.focused_target = Some(FocusTarget::TiledNode(new_leaf));
            ws.navigation_depth = None;
            ws.visual_anchor = None;
            ws.resize_edge = None;
        }
        new_leaf
    }

    /// Remove a leaf node from `ws_id`'s tree with full N-ary collapse, slice repair,
    /// normalization, and focus repair.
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
                    ws.preselect = None;
                    ws.visual_anchor = None;
                    ws.navigation_depth = None;
                }
                if self.mark.is_some_and(|m| m.workspace_id == ws_id) {
                    self.mark = None;
                }
            }
            Some(parent_id) => {
                let removed_idx = if let Some(Node {
                    kind: NodeKind::Split { children, .. },
                    ..
                }) = self.nodes.get_mut(parent_id)
                {
                    if let Some(idx) = children.iter().position(|ch| ch.node == leaf_id) {
                        children.remove(idx);
                        surviving_sibling = children
                            .get(idx)
                            .or_else(|| children.last())
                            .map(|ch| ch.node);
                        Some(idx)
                    } else {
                        None
                    }
                } else {
                    None
                };

                if let Some(idx) = removed_idx {
                    self.repair_targets_for_child_removal(ws_id, parent_id, idx, leaf_id);
                }

                self.normalize_workspace(ws_id);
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

        // Repair ws.focused_target if it pointed to the removed leaf or became None/invalid.
        let needs_focus_repair = self.workspaces.get(ws_id).is_some_and(|ws| {
            let non_empty = ws.root.is_some() || !ws.floating.is_empty();
            match ws.focused_target {
                None => non_empty,
                Some(FocusTarget::TiledNode(nid)) => {
                    nid == leaf_id || !self.node_belongs_to_workspace(ws_id, nid)
                }
                Some(FocusTarget::TiledSlice { parent, start, end }) => !self
                    .target_belongs_to_workspace(
                        ws_id,
                        PreselectTarget::Slice { parent, start, end },
                    ),
                Some(FocusTarget::Floating(_)) => false,
            }
        });
        if needs_focus_repair {
            self.repair_workspace_focus(ws_id, surviving_sibling);
        }

        self.validate_or_clear_mark();
        Some(content)
    }

    /// Repair `ws.focused_target`, `ws.preselect`, and `self.mark` after removing child `removed_node`
    /// at index `idx` from `parent_id` (before `normalize_workspace` collapses 1-child splits).
    pub(crate) fn repair_targets_for_child_removal(
        &mut self,
        ws_id: WorkspaceId,
        parent_id: NodeId,
        idx: usize,
        removed_node: NodeId,
    ) {
        let cur_focus = self.workspaces.get(ws_id).and_then(|ws| ws.focused_target);
        let new_focus = match cur_focus {
            Some(FocusTarget::TiledNode(nid)) if nid == removed_node => None,
            Some(FocusTarget::TiledSlice { parent, start, end }) if parent == parent_id => {
                let ns = if idx < start { start - 1 } else { start };
                let ne = if idx < end { end - 1 } else { end };
                if ns >= ne {
                    None
                } else {
                    canonicalize_focus_slice(&self.nodes, parent_id, ns, ne)
                }
            }
            other => other,
        };

        let cur_presel = self.workspaces.get(ws_id).and_then(|ws| ws.preselect);
        let new_presel = cur_presel.and_then(|(pt, presel)| match pt {
            PreselectTarget::Node(nid) if nid == removed_node => None,
            PreselectTarget::Slice { parent, start, end } if parent == parent_id => {
                let ns = if idx < start { start - 1 } else { start };
                let ne = if idx < end { end - 1 } else { end };
                if ns >= ne {
                    None
                } else {
                    canonicalize_preselect_slice(&self.nodes, parent_id, ns, ne)
                        .map(|t| (t, presel))
                }
            }
            other => Some((other, presel)),
        });

        if let Some(mark) = self.mark
            && mark.workspace_id == ws_id
        {
            let new_mark_target = match mark.target {
                PreselectTarget::Node(nid) if nid == removed_node => None,
                PreselectTarget::Slice { parent, start, end } if parent == parent_id => {
                    let ns = if idx < start { start - 1 } else { start };
                    let ne = if idx < end { end - 1 } else { end };
                    if ns >= ne {
                        None
                    } else {
                        canonicalize_preselect_slice(&self.nodes, parent_id, ns, ne)
                    }
                }
                other => Some(other),
            };
            self.mark = new_mark_target.map(|target| Mark {
                workspace_id: ws_id,
                target,
            });
        }

        if let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.focused_target = new_focus;
            ws.preselect = new_presel;
            if ws.visual_anchor.is_some_and(|va| va.parent == parent_id) {
                ws.visual_anchor = None;
            }
        }
    }

    /// Clear `self.mark` if its workspace or target is no longer valid.
    pub(crate) fn validate_or_clear_mark(&mut self) {
        if let Some(mark) = self.mark
            && (!self.workspaces.contains_key(mark.workspace_id)
                || !self.target_belongs_to_workspace(mark.workspace_id, mark.target))
        {
            self.mark = None;
        }
    }

    /// Clear `ws.visual_anchor` on `ws_id` if its parent is no longer a valid `Split` in `ws_id`
    /// or either index is out of bounds.
    pub(crate) fn validate_or_clear_visual_anchor(&mut self, ws_id: WorkspaceId) {
        let Some(va) = self.workspaces.get(ws_id).and_then(|ws| ws.visual_anchor) else {
            return;
        };
        let valid = self.node_belongs_to_workspace(ws_id, va.parent)
            && matches!(
                self.nodes.get(va.parent),
                Some(Node {
                    kind: NodeKind::Split { children, .. },
                    ..
                }) if va.anchor_index < children.len() && va.head_index < children.len()
            );
        if !valid && let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.visual_anchor = None;
        }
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

    /// Check whether a [`PreselectTarget`] (node or canonical slice) is valid and reachable
    /// from `ws_id.root`.
    #[must_use]
    pub fn target_belongs_to_workspace(&self, ws_id: WorkspaceId, target: PreselectTarget) -> bool {
        match target {
            PreselectTarget::Node(nid) => self.node_belongs_to_workspace(ws_id, nid),
            PreselectTarget::Slice { parent, start, end } => {
                self.node_belongs_to_workspace(ws_id, parent)
                    && is_valid_canonical_slice(&self.nodes, parent, start, end)
            }
        }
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

    /// Compute the raw (zero-gap) bounding rectangle of a [`PreselectTarget`] on `ws_id`.
    #[must_use]
    pub fn target_raw_rect(&self, ws_id: WorkspaceId, target: PreselectTarget) -> Option<Rect> {
        let root = self.workspaces.get(ws_id)?.root?;
        let workarea = self
            .monitor_for_workspace(ws_id)
            .and_then(|mid| self.monitors.get(mid))
            .map(|m| m.workarea)?;
        target_rect_in_tree(&self.nodes, root, workarea, target)
    }
}

/// Partition `area` across `children` of an N-ary `Split` along `axis`.
#[must_use]
pub fn partition_split_children(area: Rect, axis: SplitAxis, children: &[SplitChild]) -> Vec<Rect> {
    let weights: Vec<f32> = children.iter().map(|ch| ch.weight).collect();
    match axis {
        SplitAxis::Horizontal => area.partition_horizontal(&weights),
        SplitAxis::Vertical => area.partition_vertical(&weights),
    }
}

/// Recursively compute the raw bounding rectangle of `target` within `current` starting from `area`.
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
        kind: NodeKind::Split { axis, children },
        ..
    } = nodes.get(current)?
    else {
        return None;
    };
    let rects = partition_split_children(area, *axis, children);
    for (ch, r) in children.iter().zip(rects) {
        if let Some(found) = node_rect_in_tree(nodes, ch.node, r, target) {
            return Some(found);
        }
    }
    None
}

/// Compute the raw bounding rectangle of a contiguous slice `parent.children[start..end]`.
#[must_use]
pub fn slice_rect_in_tree(
    nodes: &SlotMap<NodeId, Node>,
    root: NodeId,
    workarea: Rect,
    parent: NodeId,
    start: usize,
    end: usize,
) -> Option<Rect> {
    let parent_rect = node_rect_in_tree(nodes, root, workarea, parent)?;
    let Node {
        kind: NodeKind::Split { axis, children },
        ..
    } = nodes.get(parent)?
    else {
        return None;
    };
    if start >= end || end > children.len() {
        return None;
    }
    let rects = partition_split_children(parent_rect, *axis, children);
    let mut acc = rects[start];
    for &r in &rects[(start + 1)..end] {
        acc = acc.union(r);
    }
    Some(acc)
}

/// Compute the raw bounding rectangle of a [`PreselectTarget`] (node or slice).
#[must_use]
pub fn target_rect_in_tree(
    nodes: &SlotMap<NodeId, Node>,
    root: NodeId,
    workarea: Rect,
    target: PreselectTarget,
) -> Option<Rect> {
    match target {
        PreselectTarget::Node(nid) => node_rect_in_tree(nodes, root, workarea, nid),
        PreselectTarget::Slice { parent, start, end } => {
            slice_rect_in_tree(nodes, root, workarea, parent, start, end)
        }
    }
}
