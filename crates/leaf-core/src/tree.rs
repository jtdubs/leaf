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

/// Count all concrete window leaves in the subtree rooted at `root` with zero heap allocations.
#[must_use]
pub fn count_window_leaves(nodes: &SlotMap<NodeId, Node>, root: NodeId) -> usize {
    let Some(node) = nodes.get(root) else {
        return 0;
    };
    match &node.kind {
        NodeKind::Leaf(LeafContent::Window(_)) => 1,
        NodeKind::Leaf(LeafContent::Receptacle) => 0,
        NodeKind::Split { children, .. } => children
            .iter()
            .map(|ch| count_window_leaves(nodes, ch.node))
            .sum(),
    }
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

/// Structural tree mutation descriptor for unified workspace target repair
/// (`focused_target`, `preselect`, `mark`, and `visual_anchor`).
#[derive(Debug, Clone, Copy)]
pub(crate) enum TargetOp {
    /// A 0-child `Split` node was removed (e.g. from root).
    EmptySplitRemoved { split_id: NodeId },
    /// A 1-child `Split` collapsed to its `sole_child`.
    SplitCollapsed {
        split_id: NodeId,
        sole_child: NodeId,
    },
    /// Child `Split` `child_split_id` (having `child_count` children) was spliced into
    /// `parent_id` at index `idx`.
    SplitSpliced {
        parent_id: NodeId,
        child_split_id: NodeId,
        idx: usize,
        child_count: usize,
    },
    /// A single child was inserted into `parent_id` at `insert_idx`.
    ChildInserted {
        parent_id: NodeId,
        insert_idx: usize,
    },
    /// Child `removed_node` was removed from `parent_id` at `idx`.
    ChildRemoved {
        parent_id: NodeId,
        idx: usize,
        removed_node: NodeId,
    },
    /// Contiguous slice `parent_id.children[start..end]` was wrapped into `replacement`
    /// (with `parent_id.children[start]` now holding a single slot for that wrapped slice).
    SliceWrapped {
        parent_id: NodeId,
        start: usize,
        end: usize,
        replacement: NodeId,
    },
}

fn map_preselect_target(
    nodes: &SlotMap<NodeId, Node>,
    target: PreselectTarget,
    op: TargetOp,
) -> Option<PreselectTarget> {
    match op {
        TargetOp::EmptySplitRemoved { split_id } => match target {
            PreselectTarget::Node(id) if id == split_id => None,
            PreselectTarget::Slice { parent, .. } if parent == split_id => None,
            other => Some(other),
        },
        TargetOp::SplitCollapsed {
            split_id,
            sole_child,
        } => match target {
            PreselectTarget::Node(id) if id == split_id => Some(PreselectTarget::Node(sole_child)),
            PreselectTarget::Slice { parent, .. } if parent == split_id => {
                Some(PreselectTarget::Node(sole_child))
            }
            other => Some(other),
        },
        TargetOp::SplitSpliced {
            parent_id,
            child_split_id,
            idx,
            child_count,
        } => match target {
            PreselectTarget::Node(id) if id == child_split_id => {
                canonicalize_preselect_slice(nodes, parent_id, idx, idx + child_count)
            }
            PreselectTarget::Slice { parent, start, end } if parent == child_split_id => {
                canonicalize_preselect_slice(nodes, parent_id, idx + start, idx + end)
            }
            PreselectTarget::Slice { parent, start, end } if parent == parent_id => {
                let delta = child_count.saturating_sub(1);
                let ns = if idx < start { start + delta } else { start };
                let ne = if idx < end { end + delta } else { end };
                canonicalize_preselect_slice(nodes, parent_id, ns, ne)
            }
            other => Some(other),
        },
        TargetOp::ChildInserted {
            parent_id,
            insert_idx,
        } => match target {
            PreselectTarget::Slice { parent, start, end } if parent == parent_id => {
                let ns = if insert_idx <= start {
                    start + 1
                } else {
                    start
                };
                let ne = if insert_idx < end { end + 1 } else { end };
                canonicalize_preselect_slice(nodes, parent_id, ns, ne)
            }
            other => Some(other),
        },
        TargetOp::ChildRemoved {
            parent_id,
            idx,
            removed_node,
        } => match target {
            PreselectTarget::Node(id) if id == removed_node => None,
            PreselectTarget::Slice { parent, .. } if parent == removed_node => None,
            PreselectTarget::Slice { parent, start, end } if parent == parent_id => {
                let ns = if idx < start { start - 1 } else { start };
                let ne = if idx < end { end - 1 } else { end };
                if ns >= ne {
                    None
                } else {
                    canonicalize_preselect_slice(nodes, parent_id, ns, ne)
                }
            }
            other => Some(other),
        },
        TargetOp::SliceWrapped {
            parent_id,
            start,
            end,
            replacement,
        } => match target {
            PreselectTarget::Slice {
                parent,
                start: s,
                end: e,
            } if parent == parent_id => {
                let delta = (end - start).saturating_sub(1);
                if s == start && e == end {
                    Some(PreselectTarget::Node(replacement))
                } else if e <= start {
                    canonicalize_preselect_slice(nodes, parent_id, s, e)
                } else if s >= end {
                    canonicalize_preselect_slice(nodes, parent_id, s - delta, e - delta)
                } else if start <= s && e <= end {
                    canonicalize_preselect_slice(nodes, replacement, s - start, e - start)
                } else if s <= start && end <= e {
                    canonicalize_preselect_slice(nodes, parent_id, s, e - delta)
                } else {
                    // Partially overlapping slice: fall back to parent Split.
                    Some(PreselectTarget::Node(parent_id))
                }
            }
            other => Some(other),
        },
    }
}

const fn preselect_target_to_focus_target(pt: PreselectTarget) -> FocusTarget {
    match pt {
        PreselectTarget::Node(nid) => FocusTarget::TiledNode(nid),
        PreselectTarget::Slice { parent, start, end } => {
            FocusTarget::TiledSlice { parent, start, end }
        }
    }
}

impl State {
    /// Uniformly repair `ws.focused_target`, `ws.preselect`, `self.mark`, and `ws.visual_anchor`
    /// on `ws_id` after a structural tree mutation described by `op`.
    pub(crate) fn repair_workspace_targets(&mut self, ws_id: WorkspaceId, op: TargetOp) {
        let cur_focus = self.workspaces.get(ws_id).and_then(|ws| ws.focused_target);
        let new_focus = cur_focus.and_then(|ft| match ft {
            FocusTarget::Floating(wid) => Some(FocusTarget::Floating(wid)),
            FocusTarget::TiledNode(nid) => {
                map_preselect_target(&self.nodes, PreselectTarget::Node(nid), op)
                    .map(preselect_target_to_focus_target)
            }
            FocusTarget::TiledSlice { parent, start, end } => map_preselect_target(
                &self.nodes,
                PreselectTarget::Slice { parent, start, end },
                op,
            )
            .map(preselect_target_to_focus_target),
        });

        let cur_presel = self.workspaces.get(ws_id).and_then(|ws| ws.preselect);
        let new_presel = cur_presel.and_then(|(pt, presel)| {
            map_preselect_target(&self.nodes, pt, op).map(|t| (t, presel))
        });

        if let Some(mark) = self.mark
            && mark.workspace_id == ws_id
        {
            self.mark = map_preselect_target(&self.nodes, mark.target, op).map(|target| Mark {
                workspace_id: ws_id,
                target,
            });
        }

        let clear_visual = |va_parent: NodeId| match op {
            TargetOp::EmptySplitRemoved { split_id }
            | TargetOp::SplitCollapsed { split_id, .. } => va_parent == split_id,
            TargetOp::SplitSpliced {
                parent_id,
                child_split_id,
                ..
            } => va_parent == parent_id || va_parent == child_split_id,
            TargetOp::ChildInserted { parent_id, .. }
            | TargetOp::SliceWrapped { parent_id, .. } => va_parent == parent_id,
            TargetOp::ChildRemoved {
                parent_id,
                removed_node,
                ..
            } => va_parent == parent_id || va_parent == removed_node,
        };

        if let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.focused_target = new_focus;
            ws.preselect = new_presel;
            if ws.visual_anchor.is_some_and(|va| clear_visual(va.parent)) {
                ws.visual_anchor = None;
            }
        }
    }

    /// Enforce canonical alternating N-ary tree invariants on `ws_id` until fixed point:
    /// - Removes any 0-child `Split` and collapses any 1-child `Split` to its sole child.
    /// - Splices any child `Split` whose `axis == parent.axis` into `parent.children`
    ///   with proportional weight preservation.
    /// - Repairs `ws.focused_target`, `ws.preselect`, `self.mark`, and `ws.visual_anchor`
    ///   across collapses and splices.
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
            if children.is_empty() {
                let parent_opt = node.parent;
                self.nodes.remove(nid);
                match parent_opt {
                    None => {
                        if let Some(ws) = self.workspaces.get_mut(ws_id)
                            && ws.root == Some(nid)
                        {
                            ws.root = None;
                        }
                        self.repair_workspace_targets(
                            ws_id,
                            TargetOp::EmptySplitRemoved { split_id: nid },
                        );
                    }
                    Some(parent_id) => {
                        let removed_idx = if let Some(Node {
                            kind: NodeKind::Split { children, .. },
                            ..
                        }) = self.nodes.get_mut(parent_id)
                        {
                            if let Some(idx) = children.iter().position(|ch| ch.node == nid) {
                                children.remove(idx);
                                Some(idx)
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Some(idx) = removed_idx {
                            self.repair_workspace_targets(
                                ws_id,
                                TargetOp::ChildRemoved {
                                    parent_id,
                                    idx,
                                    removed_node: nid,
                                },
                            );
                        } else {
                            self.repair_workspace_targets(
                                ws_id,
                                TargetOp::EmptySplitRemoved { split_id: nid },
                            );
                        }
                    }
                }
                return true;
            }
            if children.len() == 1 {
                let sole_child = children[0].node;
                let parent_opt = node.parent;
                self.nodes.remove(nid);

                if let Some(child_node) = self.nodes.get_mut(sole_child) {
                    child_node.parent = parent_opt;
                }
                if let Some(ws) = self.workspaces.get_mut(ws_id) {
                    replace_child_link(&mut self.nodes, &mut ws.root, parent_opt, nid, sole_child);
                }
                self.repair_workspace_targets(
                    ws_id,
                    TargetOp::SplitCollapsed {
                        split_id: nid,
                        sole_child,
                    },
                );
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

                self.repair_workspace_targets(
                    ws_id,
                    TargetOp::SplitSpliced {
                        parent_id: pid,
                        child_split_id,
                        idx,
                        child_count: k,
                    },
                );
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
                    self.repair_workspace_targets(
                        ws_id,
                        TargetOp::ChildInserted {
                            parent_id,
                            insert_idx,
                        },
                    );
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
                    self.repair_workspace_targets(
                        ws_id,
                        TargetOp::ChildInserted {
                            parent_id: parent,
                            insert_idx,
                        },
                    );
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

                    self.repair_workspace_targets(
                        ws_id,
                        TargetOp::SliceWrapped {
                            parent_id: parent,
                            start,
                            end,
                            replacement: inner_split,
                        },
                    );
                    self.normalize_workspace(ws_id);
                }
            }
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
            self.window_nodes.insert(win_id, rec_id);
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
            self.window_nodes.insert(win_id, new_leaf);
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
            self.window_nodes.insert(win_id, nid);
            return nid;
        }

        // Priority 4: automatic insertion or empty root.
        let new_leaf = self.nodes.insert(Node {
            parent: None,
            kind: NodeKind::Leaf(LeafContent::Window(win_id)),
        });
        self.window_nodes.insert(win_id, new_leaf);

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
        if let LeafContent::Window(wid) = content {
            self.window_nodes.remove(wid);
        }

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
                    self.repair_workspace_targets(
                        ws_id,
                        TargetOp::ChildRemoved {
                            parent_id,
                            idx,
                            removed_node: leaf_id,
                        },
                    );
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
        if self.needs_focus_repair(ws_id) {
            self.repair_workspace_focus(ws_id, surviving_sibling);
        }

        self.validate_or_clear_mark();
        Some(content)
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

/// Partition `area` across `children` of an N-ary `Split` along `axis`, invoking
/// `f(index, child, rect)` in order with exact integer cumulative-weight rounding and
/// zero intermediate heap allocations.
pub fn for_each_split_child_rect(
    area: Rect,
    axis: SplitAxis,
    children: &[SplitChild],
    mut f: impl FnMut(usize, &SplitChild, Rect),
) {
    let n = children.len();
    if n == 0 {
        return;
    }
    let span = match axis {
        SplitAxis::Horizontal => area.width.max(0),
        SplitAxis::Vertical => area.height.max(0),
    };
    if n == 1 {
        let rect = match axis {
            SplitAxis::Horizontal => Rect::new(area.x, area.y, span, area.height),
            SplitAxis::Vertical => Rect::new(area.x, area.y, area.width, span),
        };
        f(0, &children[0], rect);
        return;
    }

    let total_w: f64 = children
        .iter()
        .map(|ch| {
            if ch.weight.is_finite() && ch.weight > 0.0 {
                f64::from(ch.weight)
            } else {
                0.0
            }
        })
        .sum();
    let use_uniform = !total_w.is_finite() || total_w <= 0.0;
    let denom = if use_uniform { n as f64 } else { total_w };

    let mut prev_pos: i32 = 0;
    let mut cum_w: f64 = 0.0;

    for (i, ch) in children.iter().enumerate() {
        let next_pos = if i + 1 == n {
            span
        } else {
            cum_w += if use_uniform {
                1.0
            } else if ch.weight.is_finite() && ch.weight > 0.0 {
                f64::from(ch.weight)
            } else {
                0.0
            };
            let raw = (f64::from(span) * (cum_w / denom)).round() as i32;
            if span >= n as i32 {
                let min_pos = prev_pos + 1;
                let max_pos = span - (n - 1 - i) as i32;
                raw.clamp(min_pos, max_pos)
            } else {
                raw.clamp(prev_pos, span)
            }
        };
        let seg = next_pos - prev_pos;
        let rect = match axis {
            SplitAxis::Horizontal => Rect::new(area.x + prev_pos, area.y, seg, area.height),
            SplitAxis::Vertical => Rect::new(area.x, area.y + prev_pos, area.width, seg),
        };
        f(i, ch, rect);
        prev_pos = next_pos;
    }
}

/// Collect all `(NodeId, Rect)` leaf rectangles under `root` in a single O(N) left-to-right traversal.
#[must_use]
pub fn collect_leaf_rects(
    nodes: &SlotMap<NodeId, Node>,
    root: NodeId,
    workarea: Rect,
) -> Vec<(NodeId, Rect)> {
    fn recurse(
        nodes: &SlotMap<NodeId, Node>,
        nid: NodeId,
        area: Rect,
        out: &mut Vec<(NodeId, Rect)>,
    ) {
        let Some(node) = nodes.get(nid) else {
            return;
        };
        match &node.kind {
            NodeKind::Leaf(_) => out.push((nid, area)),
            NodeKind::Split { axis, children } => {
                for_each_split_child_rect(area, *axis, children, |_, ch, rect| {
                    recurse(nodes, ch.node, rect, out);
                });
            }
        }
    }

    let mut out = Vec::new();
    recurse(nodes, root, workarea, &mut out);
    out
}

/// Compute the raw bounding rectangle of `target` within `current` starting from `area`,
/// walking `parent` pointers up from `target` to `current` and partitioning only the
/// O(depth) ancestors along that path.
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
    let mut path = Vec::new();
    let mut cursor = target;
    while cursor != current {
        path.push(cursor);
        cursor = nodes.get(cursor)?.parent?;
    }

    let mut rect = area;
    let mut parent_id = current;
    for child_id in path.into_iter().rev() {
        let Node {
            kind: NodeKind::Split { axis, children },
            ..
        } = nodes.get(parent_id)?
        else {
            return None;
        };
        let mut found = None;
        for_each_split_child_rect(rect, *axis, children, |_, ch, r| {
            if ch.node == child_id {
                found = Some(r);
            }
        });
        rect = found?;
        parent_id = child_id;
    }
    Some(rect)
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
    let mut acc: Option<Rect> = None;
    for_each_split_child_rect(parent_rect, *axis, children, |idx, _, r| {
        if idx >= start && idx < end {
            acc = Some(match acc {
                Some(prev) => prev.union(r),
                None => r,
            });
        }
    });
    acc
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
