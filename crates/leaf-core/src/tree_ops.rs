//! N-ary split tree manipulation primitives: preselect, swap, move, rotate, flip,
//! balance, equalize, edge resize, local N-ary split divider set, and atomic drag-and-drop reposition.

use std::cmp::Reverse;

use crate::action::{CoreError, SplitDividerUpdate};
use crate::geometry::{Rect, clamp_ratio};
use crate::id::{NodeId, WindowId, WorkspaceId};
use crate::state::State;
use crate::tree::{
    LeafContent, Node, NodeKind, Preselect, PreselectTarget, SplitChild, TargetOp,
    child_index_in_parent, collect_leaf_rects, collect_subtree, collect_window_leaves, is_ancestor,
    is_node_in_target, replace_child_link, slice_rect_in_tree, stabilize_weights,
};
use crate::types::{
    Direction, DropPlacement, FlipAxis, FocusTarget, Mark, RotationAngle, SplitAxis, SwapTarget,
};

impl State {
    /// Arm workspace preselection on `target` (leaf, receptacle, internal `Split`, or `TiledSlice`).
    pub(crate) fn set_preselect(
        &mut self,
        ws_id: WorkspaceId,
        target: PreselectTarget,
        direction: Direction,
        ratio: Option<f32>,
    ) -> bool {
        if !self.target_belongs_to_workspace(ws_id, target) {
            return false;
        }
        if let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.preselect = Some((target, Preselect::new(direction, ratio)));
            return true;
        }
        false
    }

    /// Clear any active preselection on `ws_id`.
    pub(crate) fn cancel_preselect(&mut self, ws_id: WorkspaceId) -> bool {
        if let Some(ws) = self.workspaces.get_mut(ws_id)
            && ws.preselect.is_some()
        {
            ws.preselect = None;
            return true;
        }
        false
    }

    /// Find which workspace owns `node_id`.
    #[must_use]
    pub fn workspace_for_node(&self, node_id: NodeId) -> Option<WorkspaceId> {
        if !self.nodes.contains_key(node_id) {
            return None;
        }
        // Walk up to root.
        let mut root = node_id;
        while let Some(parent) = self.nodes.get(root).and_then(|n| n.parent) {
            root = parent;
        }
        self.workspaces
            .iter()
            .find_map(|(ws_id, ws)| (ws.root == Some(root)).then_some(ws_id))
    }

    /// Swap two nodes/subtrees in place (within the same workspace or across workspaces).
    /// Returns `Err(CoreError::CycleDetected)` if either node is an ancestor of the other.
    pub(crate) fn swap_nodes(
        &mut self,
        node_a: NodeId,
        node_b: NodeId,
    ) -> Result<(WorkspaceId, WorkspaceId), CoreError> {
        let ws_a = self
            .workspace_for_node(node_a)
            .ok_or(CoreError::UnknownNode(node_a))?;
        let ws_b = self
            .workspace_for_node(node_b)
            .ok_or(CoreError::UnknownNode(node_b))?;

        if node_a == node_b
            || is_ancestor(&self.nodes, node_a, node_b)
            || is_ancestor(&self.nodes, node_b, node_a)
        {
            return Err(CoreError::CycleDetected);
        }

        let parent_a = self.nodes.get(node_a).and_then(|n| n.parent);
        let parent_b = self.nodes.get(node_b).and_then(|n| n.parent);

        if ws_a == ws_b
            && parent_a == parent_b
            && let Some(parent_id) = parent_a
        {
            // Direct siblings under the same Split: swap their node references in place
            // (preserving each slot's weight).
            if let Some(Node {
                kind: NodeKind::Split { children, .. },
                ..
            }) = self.nodes.get_mut(parent_id)
            {
                let idx_a = children.iter().position(|ch| ch.node == node_a);
                let idx_b = children.iter().position(|ch| ch.node == node_b);
                if let (Some(ia), Some(ib)) = (idx_a, idx_b) {
                    let tmp = children[ia].node;
                    children[ia].node = children[ib].node;
                    children[ib].node = tmp;
                }
            }
        } else {
            // General case: update both parents / workspace roots and both parent pointers.
            if let Some(ws) = self.workspaces.get_mut(ws_a) {
                replace_child_link(&mut self.nodes, &mut ws.root, parent_a, node_a, node_b);
            }
            if let Some(ws) = self.workspaces.get_mut(ws_b) {
                replace_child_link(&mut self.nodes, &mut ws.root, parent_b, node_b, node_a);
            }
            if let Some(na) = self.nodes.get_mut(node_a) {
                na.parent = parent_b;
            }
            if let Some(nb) = self.nodes.get_mut(node_b) {
                nb.parent = parent_a;
            }
        }

        if ws_a != ws_b {
            self.migrate_subtree_metadata(node_a, ws_a, ws_b);
            self.migrate_subtree_metadata(node_b, ws_b, ws_a);
            self.repair_workspace_after_subtree_swap(ws_a, node_b);
            self.repair_workspace_after_subtree_swap(ws_b, node_a);
        }

        // Normalize in case a swapped Split now matches its new parent's axis.
        self.normalize_workspace(ws_a);
        if ws_b != ws_a {
            self.normalize_workspace(ws_b);
        }
        self.validate_or_clear_mark();

        Ok((ws_a, ws_b))
    }

    fn migrate_subtree_metadata(
        &mut self,
        subtree_root: NodeId,
        from_ws: WorkspaceId,
        to_ws: WorkspaceId,
    ) {
        let windows: Vec<WindowId> = collect_window_leaves(&self.nodes, subtree_root)
            .into_iter()
            .map(|(_, wid)| wid)
            .collect();

        for wid in windows {
            let is_active = self.windows.get(wid).is_some_and(|w| w.is_active());
            if let Some(win) = self.windows.get_mut(wid) {
                win.workspace = Some(to_ws);
            }
            if let Some(ws) = self.workspaces.get_mut(from_ws) {
                ws.focus_history.retain(|&id| id != wid);
                if ws.fullscreen == Some(wid) {
                    ws.fullscreen = None;
                }
            }
            if is_active {
                self.push_focus_history(to_ws, wid);
            }
        }
    }

    fn repair_workspace_after_subtree_swap(&mut self, ws_id: WorkspaceId, incoming_node: NodeId) {
        let needs_presel_clear = self
            .workspaces
            .get(ws_id)
            .and_then(|ws| ws.preselect)
            .is_some_and(|(target, _)| !self.target_belongs_to_workspace(ws_id, target));
        if needs_presel_clear && let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.preselect = None;
        }

        if self.needs_focus_repair(ws_id) {
            self.repair_workspace_focus(ws_id, Some(incoming_node));
        }
        self.validate_or_clear_visual_anchor(ws_id);
    }

    /// Resolve `SwapTarget` on `ws_id` from `source_nid` and swap.
    pub(crate) fn swap_with_target(
        &mut self,
        ws_id: WorkspaceId,
        source_nid: NodeId,
        target: SwapTarget,
    ) -> Result<bool, CoreError> {
        let target_nid = match target {
            SwapTarget::Direction(dir) => self.find_tiled_neighbor(ws_id, source_nid, dir),
            SwapTarget::Biggest => self.find_biggest_other_leaf(ws_id, source_nid),
            SwapTarget::Last => self.find_last_focused_other_node(ws_id, source_nid),
        };
        let Some(target_nid) = target_nid else {
            return Ok(false);
        };
        self.swap_nodes(source_nid, target_nid)?;
        Ok(true)
    }

    fn find_biggest_other_leaf(&self, ws_id: WorkspaceId, source_nid: NodeId) -> Option<NodeId> {
        let root = self.workspaces.get(ws_id)?.root?;
        let workarea = self
            .monitor_for_workspace(ws_id)
            .and_then(|mid| self.monitors.get(mid))
            .map_or(Rect::new(0, 0, 1920, 1080), |m| m.workarea);

        collect_leaf_rects(&self.nodes, root, workarea)
            .into_iter()
            .filter(|&(nid, _)| {
                !is_ancestor(&self.nodes, source_nid, nid)
                    && !is_ancestor(&self.nodes, nid, source_nid)
            })
            .max_by_key(|&(nid, rect)| (rect.area(), Reverse(nid.to_ffi())))
            .map(|(nid, _)| nid)
    }

    fn find_last_focused_other_node(
        &self,
        ws_id: WorkspaceId,
        source_nid: NodeId,
    ) -> Option<NodeId> {
        let ws = self.workspaces.get(ws_id)?;
        let root = ws.root?;
        for &wid in ws.focus_history.iter().rev() {
            if let Some(nid) = self.window_node(wid)
                && is_ancestor(&self.nodes, root, nid)
                && !is_ancestor(&self.nodes, source_nid, nid)
                && !is_ancestor(&self.nodes, nid, source_nid)
            {
                return Some(nid);
            }
        }
        None
    }

    /// Move a tiled leaf in `dir`: detach it and re-insert next to the adjacent leaf in `dir`
    /// (or into an adjacent receptacle).
    pub(crate) fn move_leaf_in_direction(
        &mut self,
        ws_id: WorkspaceId,
        leaf_id: NodeId,
        dir: Direction,
    ) -> bool {
        if !self.nodes.get(leaf_id).is_some_and(Node::is_leaf) {
            return false;
        }
        let Some(target_nid) = self.find_tiled_neighbor(ws_id, leaf_id, dir) else {
            return false;
        };

        // If target is a receptacle, move leaf's content into the receptacle in place.
        if self.nodes.get(target_nid).is_some_and(Node::is_receptacle) {
            let content = self.nodes.get(leaf_id).and_then(|n| match n.kind {
                NodeKind::Leaf(c) => Some(c),
                NodeKind::Split { .. } => None,
            });
            let Some(LeafContent::Window(wid)) = content else {
                return false;
            };
            self.remove_tiled_leaf(ws_id, leaf_id);
            if let Some(target_node) = self.nodes.get_mut(target_nid) {
                target_node.kind = NodeKind::Leaf(LeafContent::Window(wid));
            }
            self.window_nodes.insert(wid, target_nid);
            if self.windows.get(wid).is_some_and(|w| w.is_active()) {
                self.maybe_exit_fullscreen_for_focus(ws_id, wid);
                self.push_focus_history(ws_id, wid);
            }
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.focused_target = Some(FocusTarget::TiledNode(target_nid));
                ws.navigation_depth = None;
                ws.visual_anchor = None;
                ws.resize_edge = None;
            }
            return true;
        }

        // Otherwise detach and insert next to target on side `dir`.
        self.reposition_node(leaf_id, target_nid, DropPlacement::Split(dir))
            .is_ok()
    }

    /// Atomic pointer drag-and-drop reposition primitive.
    /// Supports `DropPlacement::Swap` and `DropPlacement::Split(Direction)` across
    /// the same or different workspaces, with cycle guards.
    pub(crate) fn reposition_node(
        &mut self,
        source_nid: NodeId,
        target_nid: NodeId,
        placement: DropPlacement,
    ) -> Result<(WorkspaceId, WorkspaceId), CoreError> {
        let ws_src = self
            .workspace_for_node(source_nid)
            .ok_or(CoreError::UnknownNode(source_nid))?;
        let ws_dst = self
            .workspace_for_node(target_nid)
            .ok_or(CoreError::UnknownNode(target_nid))?;

        if source_nid == target_nid
            || is_ancestor(&self.nodes, source_nid, target_nid)
            || is_ancestor(&self.nodes, target_nid, source_nid)
        {
            return Err(CoreError::CycleDetected);
        }

        match placement {
            DropPlacement::Swap => {
                let res = self.swap_nodes(source_nid, target_nid)?;
                for ws_id in [ws_src, ws_dst] {
                    if let Some(ws) = self.workspaces.get_mut(ws_id) {
                        ws.navigation_depth = None;
                        ws.visual_anchor = None;
                        ws.resize_edge = None;
                    }
                }
                Ok(res)
            }
            DropPlacement::Split(dir) => {
                // Detach source_nid (collapsing/normalizing its source workspace) without deleting source_nid.
                self.detach_subtree_for_reposition(ws_src, source_nid);

                if ws_src != ws_dst {
                    self.migrate_subtree_metadata(source_nid, ws_src, ws_dst);
                }

                // Target might have been a Split that collapsed/spliced if ws_src == ws_dst,
                // though target_nid is guaranteed not to be an ancestor of source_nid.
                if self.node_belongs_to_workspace(ws_dst, target_nid) {
                    self.insert_node_at_target(
                        ws_dst,
                        PreselectTarget::Node(target_nid),
                        source_nid,
                        dir,
                        None,
                    );
                } else if let Some(root) = self.workspaces.get(ws_dst).and_then(|ws| ws.root) {
                    self.insert_node_at_target(
                        ws_dst,
                        PreselectTarget::Node(root),
                        source_nid,
                        dir,
                        None,
                    );
                } else if let Some(ws) = self.workspaces.get_mut(ws_dst) {
                    ws.root = Some(source_nid);
                }

                // Focus the repositioned node on destination workspace (if it wasn't spliced).
                if self.node_belongs_to_workspace(ws_dst, source_nid) {
                    self.set_focus_target(ws_dst, FocusTarget::TiledNode(source_nid));
                }

                for ws_id in [ws_src, ws_dst] {
                    if let Some(ws) = self.workspaces.get_mut(ws_id) {
                        ws.navigation_depth = None;
                        ws.visual_anchor = None;
                        ws.resize_edge = None;
                    }
                }

                if ws_src != ws_dst {
                    self.gc_workspace_if_eligible(ws_src);
                }

                Ok((ws_src, ws_dst))
            }
        }
    }

    /// Detach `subtree_root` from `ws_id`, leaving `subtree_root` and all its descendants
    /// intact in `self.nodes` with `parent = None`, and normalize `ws_id`.
    fn detach_subtree_for_reposition(&mut self, ws_id: WorkspaceId, subtree_root: NodeId) {
        let parent_opt = self.nodes.get(subtree_root).and_then(|n| n.parent);
        if let Some(node) = self.nodes.get_mut(subtree_root) {
            node.parent = None;
        }

        // Clear preselect if it pointed into the detached subtree.
        let clear_presel = self
            .workspaces
            .get(ws_id)
            .and_then(|ws| ws.preselect)
            .is_some_and(|(target, _)| match target {
                PreselectTarget::Node(nid) => is_ancestor(&self.nodes, subtree_root, nid),
                PreselectTarget::Slice { parent, .. } => {
                    is_ancestor(&self.nodes, subtree_root, parent)
                }
            });
        if clear_presel && let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.preselect = None;
        }

        // Check if focus pointed into the detached subtree before mutating parent.
        let focus_in_detached = self
            .workspaces
            .get(ws_id)
            .and_then(|ws| ws.focused_target)
            .is_some_and(|ft| match ft {
                FocusTarget::TiledNode(nid) => is_ancestor(&self.nodes, subtree_root, nid),
                FocusTarget::TiledSlice { parent, .. } => {
                    is_ancestor(&self.nodes, subtree_root, parent)
                }
                FocusTarget::Floating(_) => false,
            });
        if focus_in_detached && let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.focused_target = None;
        }

        let mut surviving_sibling = None;
        match parent_opt {
            None => {
                if let Some(ws) = self.workspaces.get_mut(ws_id)
                    && ws.root == Some(subtree_root)
                {
                    ws.root = None;
                }
            }
            Some(parent_id) => {
                let removed_idx = if let Some(Node {
                    kind: NodeKind::Split { children, .. },
                    ..
                }) = self.nodes.get_mut(parent_id)
                {
                    if let Some(idx) = children.iter().position(|ch| ch.node == subtree_root) {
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
                            removed_node: subtree_root,
                        },
                    );
                }
                self.normalize_workspace(ws_id);
            }
        }

        if self.needs_focus_repair(ws_id) {
            self.repair_workspace_focus(ws_id, surviving_sibling);
        }
        self.validate_or_clear_visual_anchor(ws_id);
        self.validate_or_clear_mark();
    }

    /// Resolve the `Split` node to transform for `rotate` / `flip` / `balance` / `equalize`:
    /// for an internal `Split`, returns itself; for a leaf, returns its parent `Split` (if any).
    fn target_split_for_transform(&self, node_id: NodeId) -> Option<NodeId> {
        let node = self.nodes.get(node_id)?;
        match node.kind {
            NodeKind::Split { .. } => Some(node_id),
            NodeKind::Leaf(_) => node.parent,
        }
    }

    /// Wrap a contiguous slice `parent.children[start..end]` into a temporary `Split` node
    /// so structural transforms (`rotate` / `flip`) can operate on it uniformly before `normalize_workspace`.
    fn wrap_slice_into_split(
        &mut self,
        ws_id: WorkspaceId,
        parent: NodeId,
        start: usize,
        end: usize,
    ) -> Option<NodeId> {
        let (parent_axis, slice_children) = match self.nodes.get_mut(parent) {
            Some(Node {
                kind: NodeKind::Split { axis, children },
                ..
            }) if start < end && end <= children.len() && (end - start) >= 2 => {
                (*axis, children.drain(start..end).collect::<Vec<_>>())
            }
            _ => return None,
        };
        let w_slice: f32 = slice_children
            .iter()
            .map(|ch| ch.weight)
            .sum::<f32>()
            .max(1e-4);

        let wrapped = self.nodes.insert(Node {
            parent: Some(parent),
            kind: NodeKind::Split {
                axis: parent_axis,
                children: slice_children,
            },
        });
        if let Some(Node {
            kind: NodeKind::Split { children, .. },
            ..
        }) = self.nodes.get(wrapped)
        {
            let child_ids: Vec<NodeId> = children.iter().map(|ch| ch.node).collect();
            for cid in child_ids {
                if let Some(cn) = self.nodes.get_mut(cid) {
                    cn.parent = Some(wrapped);
                }
            }
        }
        if let Some(Node {
            kind: NodeKind::Split { children, .. },
            ..
        }) = self.nodes.get_mut(parent)
        {
            children.insert(
                start,
                SplitChild {
                    node: wrapped,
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
                replacement: wrapped,
            },
        );
        Some(wrapped)
    }

    /// Rotate the target `Split` (or `TiledSlice`) subtree clockwise by `angle`, then normalize.
    /// Cancels `ws.preselect` if its target lies inside the transformed subtree.
    pub(crate) fn rotate_subtree(
        &mut self,
        ws_id: WorkspaceId,
        target: PreselectTarget,
        angle: RotationAngle,
    ) -> bool {
        let split_root = match target {
            PreselectTarget::Node(nid) => match self.target_split_for_transform(nid) {
                Some(s) => s,
                None => return false,
            },
            PreselectTarget::Slice { parent, start, end } => {
                match self.wrap_slice_into_split(ws_id, parent, start, end) {
                    Some(s) => s,
                    None => return false,
                }
            }
        };

        let steps = match angle {
            RotationAngle::Deg90 => 1,
            RotationAngle::Deg180 => 2,
            RotationAngle::Deg270 => 3,
        };
        let subtree = collect_subtree(&self.nodes, split_root);
        for _ in 0..steps {
            for &nid in &subtree {
                if let Some(Node {
                    kind: NodeKind::Split { axis, children },
                    ..
                }) = self.nodes.get_mut(nid)
                {
                    match *axis {
                        SplitAxis::Horizontal => {
                            *axis = SplitAxis::Vertical;
                        }
                        SplitAxis::Vertical => {
                            *axis = SplitAxis::Horizontal;
                            children.reverse();
                        }
                    }
                }
            }
        }
        self.cancel_preselect_in_subtree(ws_id, split_root);
        if let Some(ws) = self.workspaces.get_mut(ws_id)
            && ws
                .visual_anchor
                .is_some_and(|va| subtree.contains(&va.parent))
        {
            ws.visual_anchor = None;
        }
        self.normalize_workspace(ws_id);
        self.validate_or_clear_mark();
        true
    }

    /// Flip (mirror) the target `Split` (or `TiledSlice`) subtree across `flip_axis`, then normalize.
    /// Cancels `ws.preselect` if its target lies inside the transformed subtree.
    pub(crate) fn flip_subtree(
        &mut self,
        ws_id: WorkspaceId,
        target: PreselectTarget,
        flip_axis: FlipAxis,
    ) -> bool {
        let split_root = match target {
            PreselectTarget::Node(nid) => match self.target_split_for_transform(nid) {
                Some(s) => s,
                None => return false,
            },
            PreselectTarget::Slice { parent, start, end } => {
                match self.wrap_slice_into_split(ws_id, parent, start, end) {
                    Some(s) => s,
                    None => return false,
                }
            }
        };

        let match_axis = match flip_axis {
            FlipAxis::Horizontal => SplitAxis::Horizontal,
            FlipAxis::Vertical => SplitAxis::Vertical,
        };
        let subtree = collect_subtree(&self.nodes, split_root);
        for &nid in &subtree {
            if let Some(Node {
                kind: NodeKind::Split { axis, children },
                ..
            }) = self.nodes.get_mut(nid)
                && *axis == match_axis
            {
                children.reverse();
            }
        }
        self.cancel_preselect_in_subtree(ws_id, split_root);
        if let Some(ws) = self.workspaces.get_mut(ws_id)
            && ws
                .visual_anchor
                .is_some_and(|va| subtree.contains(&va.parent))
        {
            ws.visual_anchor = None;
        }
        self.normalize_workspace(ws_id);
        self.validate_or_clear_mark();
        true
    }

    fn cancel_preselect_in_subtree(&mut self, ws_id: WorkspaceId, split_root: NodeId) {
        let in_subtree = self
            .workspaces
            .get(ws_id)
            .and_then(|ws| ws.preselect)
            .is_some_and(|(target, _)| match target {
                PreselectTarget::Node(nid) => is_ancestor(&self.nodes, split_root, nid),
                PreselectTarget::Slice { parent, .. } => {
                    is_ancestor(&self.nodes, split_root, parent)
                }
            });
        if in_subtree && let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.preselect = None;
        }
    }

    /// Set weights in the target `Split` subtree (or within a `TiledSlice`) proportionally
    /// to child leaf counts.
    pub(crate) fn balance_subtree(&mut self, target: PreselectTarget) -> bool {
        match target {
            PreselectTarget::Node(nid) => {
                let Some(split_root) = self.target_split_for_transform(nid) else {
                    return false;
                };
                self.balance_split_subtree(split_root);
                true
            }
            PreselectTarget::Slice { parent, start, end } => {
                let slice_nodes: Vec<(NodeId, f32)> = match self.nodes.get(parent) {
                    Some(Node {
                        kind: NodeKind::Split { children, .. },
                        ..
                    }) => match children.get(start..end) {
                        Some(s) => s.iter().map(|ch| (ch.node, ch.weight)).collect(),
                        None => return false,
                    },
                    _ => return false,
                };
                let slice_weight_sum: f64 = slice_nodes.iter().map(|&(_, w)| f64::from(w)).sum();
                let leaf_counts: Vec<usize> = slice_nodes
                    .iter()
                    .map(|&(cid, _)| self.balance_split_subtree(cid).max(1))
                    .collect();
                let total_leaves: usize = leaf_counts.iter().sum();
                if total_leaves == 0 {
                    return false;
                }
                if let Some(Node {
                    kind: NodeKind::Split { children, .. },
                    ..
                }) = self.nodes.get_mut(parent)
                {
                    for (offset, &count) in leaf_counts.iter().enumerate() {
                        let w = (slice_weight_sum * (count as f64) / (total_leaves as f64)) as f32;
                        children[start + offset].weight = w.max(1e-4);
                    }
                    stabilize_weights(children);
                }
                true
            }
        }
    }

    fn balance_split_subtree(&mut self, split_root: NodeId) -> usize {
        let child_ids: Vec<NodeId> = match self.nodes.get(split_root) {
            Some(Node {
                kind: NodeKind::Split { children, .. },
                ..
            }) => children.iter().map(|ch| ch.node).collect(),
            Some(Node {
                kind: NodeKind::Leaf(_),
                ..
            }) => return 1,
            None => return 0,
        };

        let mut total = 0usize;
        let mut counts = Vec::with_capacity(child_ids.len());
        for cid in child_ids {
            let count = self.balance_split_subtree(cid).max(1);
            counts.push(count as f32);
            total += count;
        }

        if let Some(Node {
            kind: NodeKind::Split { children, .. },
            ..
        }) = self.nodes.get_mut(split_root)
        {
            for (ch, count) in children.iter_mut().zip(counts) {
                ch.weight = count;
            }
        }
        total
    }

    /// Reset all child weights in the target `Split` subtree to `1.0`, or equalize weights
    /// within a `TiledSlice` (and its nested splits) while preserving the slice's combined weight.
    pub(crate) fn equalize_subtree(&mut self, target: PreselectTarget) -> bool {
        match target {
            PreselectTarget::Node(nid) => {
                let Some(split_root) = self.target_split_for_transform(nid) else {
                    return false;
                };
                self.equalize_split_subtree(split_root);
                true
            }
            PreselectTarget::Slice { parent, start, end } => {
                let slice_ids: Vec<NodeId> = {
                    let Some(Node {
                        kind: NodeKind::Split { children, .. },
                        ..
                    }) = self.nodes.get_mut(parent)
                    else {
                        return false;
                    };
                    let Some(slice) = children.get_mut(start..end) else {
                        return false;
                    };
                    if slice.is_empty() {
                        return false;
                    }
                    let sum: f64 = slice.iter().map(|ch| f64::from(ch.weight)).sum();
                    let avg = (sum / (slice.len() as f64)) as f32;
                    let avg = if avg.is_finite() && avg > 0.0 {
                        avg
                    } else {
                        1.0
                    };
                    for ch in slice.iter_mut() {
                        ch.weight = avg;
                    }
                    let ids = slice.iter().map(|ch| ch.node).collect();
                    stabilize_weights(children);
                    ids
                };
                for cid in slice_ids {
                    if self.nodes.get(cid).is_some_and(Node::is_split) {
                        self.equalize_split_subtree(cid);
                    }
                }
                true
            }
        }
    }

    fn equalize_split_subtree(&mut self, split_root: NodeId) {
        let subtree = collect_subtree(&self.nodes, split_root);
        for snid in subtree {
            if let Some(Node {
                kind: NodeKind::Split { children, .. },
                ..
            }) = self.nodes.get_mut(snid)
            {
                for ch in children.iter_mut() {
                    ch.weight = 1.0;
                }
            }
        }
    }

    /// Find the nearest ancestor `(split_id, divider_index)` on `dir.split_axis()` where
    /// `target` has an adjacent sibling on the `dir` side.
    pub(crate) fn find_resize_divider(
        &self,
        target: PreselectTarget,
        dir: Direction,
    ) -> Option<(NodeId, usize)> {
        let desired_axis = dir.split_axis();
        let want_after = matches!(dir, Direction::East | Direction::South);

        let mut child: NodeId;
        let mut cur_parent: Option<NodeId>;

        match target {
            PreselectTarget::Slice { parent, start, end } => {
                if let Some(Node {
                    kind: NodeKind::Split { axis, children },
                    ..
                }) = self.nodes.get(parent)
                    && *axis == desired_axis
                {
                    if want_after && end < children.len() {
                        return Some((parent, end - 1));
                    } else if !want_after && start > 0 {
                        return Some((parent, start - 1));
                    }
                }
                child = parent;
                cur_parent = self.nodes.get(parent).and_then(|n| n.parent);
            }
            PreselectTarget::Node(nid) => {
                child = nid;
                cur_parent = self.nodes.get(nid).and_then(|n| n.parent);
            }
        }

        while let Some(pid) = cur_parent {
            if let Some(Node {
                parent,
                kind: NodeKind::Split { axis, children },
            }) = self.nodes.get(pid)
            {
                if *axis == desired_axis
                    && let Some(idx) = child_index_in_parent(&self.nodes, pid, child)
                {
                    if want_after && idx + 1 < children.len() {
                        return Some((pid, idx));
                    }
                    if !want_after && idx > 0 {
                        return Some((pid, idx - 1));
                    }
                }
                child = pid;
                cur_parent = *parent;
            } else {
                break;
            }
        }
        None
    }

    /// Resize a tiled target's `dir` edge by `delta_px` logical pixels.
    /// Finds the nearest ancestor `Split` of matching axis where the target has an adjacent
    /// sibling on the `dir` side, and transfers weight strictly between that pair.
    pub(crate) fn resize_tiled_edge(
        &mut self,
        ws_id: WorkspaceId,
        target: PreselectTarget,
        dir: Direction,
        delta_px: i32,
    ) -> bool {
        let desired_axis = dir.split_axis();
        let want_after = matches!(dir, Direction::East | Direction::South);

        let Some((split_id, divider_index)) = self.find_resize_divider(target, dir) else {
            return false;
        };

        let workarea = self
            .monitor_for_workspace(ws_id)
            .and_then(|mid| self.monitors.get(mid))
            .map_or(Rect::new(0, 0, 1920, 1080), |m| m.workarea);
        let Some(root) = self.workspaces.get(ws_id).and_then(|ws| ws.root) else {
            return false;
        };
        let pair_rect = slice_rect_in_tree(
            &self.nodes,
            root,
            workarea,
            split_id,
            divider_index,
            divider_index + 2,
        )
        .unwrap_or(workarea)
        .clamp_min_one();

        let pair_span = match desired_axis {
            SplitAxis::Horizontal => pair_rect.width.max(1) as f32,
            SplitAxis::Vertical => pair_rect.height.max(1) as f32,
        };
        let delta_ratio = (delta_px as f32) / pair_span;
        let signed_delta = if want_after {
            delta_ratio
        } else {
            -delta_ratio
        };

        if let Some(Node {
            kind: NodeKind::Split { children, .. },
            ..
        }) = self.nodes.get_mut(split_id)
            && divider_index + 1 < children.len()
        {
            let w_left = children[divider_index].weight;
            let w_right = children[divider_index + 1].weight;
            let pair_weight = w_left + w_right;
            if !pair_weight.is_finite() || pair_weight <= 0.0 {
                return false;
            }
            let cur_ratio = w_left / pair_weight;
            let new_ratio = clamp_ratio(cur_ratio + signed_delta);
            children[divider_index].weight = pair_weight * new_ratio;
            children[divider_index + 1].weight = pair_weight * (1.0 - new_ratio);
            stabilize_weights(children);
            return true;
        }
        false
    }

    /// Validate a single [`SplitDividerUpdate`] without mutating state, returning its workspace.
    fn validate_split_divider(&self, update: SplitDividerUpdate) -> Result<WorkspaceId, CoreError> {
        let ws_id = self
            .workspace_for_node(update.split_id)
            .ok_or(CoreError::UnknownNode(update.split_id))?;
        let node = self
            .nodes
            .get(update.split_id)
            .ok_or(CoreError::UnknownNode(update.split_id))?;
        match &node.kind {
            NodeKind::Split { children, .. } => {
                if update
                    .divider_index
                    .checked_add(1)
                    .is_none_or(|right_idx| right_idx >= children.len())
                {
                    return Err(CoreError::InvalidDividerIndex(
                        update.split_id,
                        update.divider_index,
                    ));
                }
                Ok(ws_id)
            }
            NodeKind::Leaf(_) => Err(CoreError::NotASplit(update.split_id)),
        }
    }

    fn apply_split_divider_validated(&mut self, update: SplitDividerUpdate) {
        if let Some(Node {
            kind: NodeKind::Split { children, .. },
            ..
        }) = self.nodes.get_mut(update.split_id)
            && let Some(right_idx) = update.divider_index.checked_add(1)
            && right_idx < children.len()
        {
            let pair_weight = children[update.divider_index].weight + children[right_idx].weight;
            let r = clamp_ratio(update.ratio);
            children[update.divider_index].weight = pair_weight * r;
            children[right_idx].weight = pair_weight * (1.0 - r);
            stabilize_weights(children);
        }
    }

    /// Atomically validate and apply one or two N-ary `Split` divider ratio updates, strictly
    /// transferring weight between `children[divider_index]` and `children[divider_index + 1]`
    /// while leaving all other siblings untouched.
    ///
    /// Both updates are validated before any node weights are mutated. Returns
    /// `(primary_ws, secondary_ws_if_distinct)`.
    pub(crate) fn set_split_dividers(
        &mut self,
        primary: SplitDividerUpdate,
        secondary: Option<SplitDividerUpdate>,
    ) -> Result<(WorkspaceId, Option<WorkspaceId>), CoreError> {
        let ws_primary = self.validate_split_divider(primary)?;
        let ws_secondary = match secondary {
            Some(sec) => {
                let ws = self.validate_split_divider(sec)?;
                (ws != ws_primary).then_some(ws)
            }
            None => None,
        };
        self.apply_split_divider_validated(primary);
        if let Some(sec) = secondary {
            self.apply_split_divider_validated(sec);
        }
        Ok((ws_primary, ws_secondary))
    }

    /// Toggle persistent `Mark` on the focused tiled selection of `ws_id`.
    /// Pressing on an already-marked selection clears `self.mark`.
    pub(crate) fn toggle_mark(&mut self, ws_id: WorkspaceId) -> bool {
        let target = match self.workspaces.get(ws_id).and_then(|ws| ws.focused_target) {
            Some(FocusTarget::TiledNode(nid)) => PreselectTarget::Node(nid),
            Some(FocusTarget::TiledSlice { parent, start, end }) => {
                PreselectTarget::Slice { parent, start, end }
            }
            Some(FocusTarget::Floating(_)) | None => return false,
        };
        let candidate = Mark {
            workspace_id: ws_id,
            target,
        };
        if self.mark == Some(candidate) {
            self.mark = None;
        } else {
            self.mark = Some(candidate);
        }
        true
    }

    /// Clear `self.mark` unconditionally. Returns `true` if a mark was cleared.
    pub(crate) fn clear_mark(&mut self) -> bool {
        self.mark.take().is_some()
    }

    /// Returns `true` if two targets in the same workspace overlap or have an ancestor/descendant
    /// relationship (forbidden for swap).
    fn targets_overlap(&self, a: PreselectTarget, b: PreselectTarget) -> bool {
        match (a, b) {
            (PreselectTarget::Node(na), PreselectTarget::Node(nb)) => {
                na == nb || is_ancestor(&self.nodes, na, nb) || is_ancestor(&self.nodes, nb, na)
            }
            (PreselectTarget::Slice { parent, start, end }, PreselectTarget::Node(n))
            | (PreselectTarget::Node(n), PreselectTarget::Slice { parent, start, end }) => {
                if is_ancestor(&self.nodes, n, parent) {
                    return true;
                }
                let Some(Node {
                    kind: NodeKind::Split { children, .. },
                    ..
                }) = self.nodes.get(parent)
                else {
                    return true;
                };
                children.get(start..end).is_none_or(|slice| {
                    slice.iter().any(|ch| {
                        is_ancestor(&self.nodes, ch.node, n) || is_ancestor(&self.nodes, n, ch.node)
                    })
                })
            }
            (
                PreselectTarget::Slice {
                    parent: p1,
                    start: s1,
                    end: e1,
                },
                PreselectTarget::Slice {
                    parent: p2,
                    start: s2,
                    end: e2,
                },
            ) => {
                if p1 == p2 {
                    s1 < e2 && s2 < e1
                } else {
                    is_node_in_target(
                        &self.nodes,
                        PreselectTarget::Slice {
                            parent: p1,
                            start: s1,
                            end: e1,
                        },
                        p2,
                    ) || is_node_in_target(
                        &self.nodes,
                        PreselectTarget::Slice {
                            parent: p2,
                            start: s2,
                            end: e2,
                        },
                        p1,
                    )
                }
            }
        }
    }

    /// Swap the focused tiled selection on `ws_id` with `self.mark` in place, consuming `self.mark`.
    /// Returns `Some((ws_a, ws_b))` if swapped, or `None` if no mark / floating / cycle.
    pub(crate) fn swap_with_mark(
        &mut self,
        ws_id: WorkspaceId,
    ) -> Option<(WorkspaceId, WorkspaceId)> {
        let mark = self.mark?;
        let cur_pt = match self.workspaces.get(ws_id)?.focused_target? {
            FocusTarget::TiledNode(nid) => PreselectTarget::Node(nid),
            FocusTarget::TiledSlice { parent, start, end } => {
                PreselectTarget::Slice { parent, start, end }
            }
            FocusTarget::Floating(_) => return None,
        };

        if !self.target_belongs_to_workspace(mark.workspace_id, mark.target) {
            self.mark = None;
            return None;
        }
        if mark.workspace_id == ws_id && self.targets_overlap(mark.target, cur_pt) {
            return None;
        }

        // Materialize slices to concrete NodeIds. If both are slices on the same parent Split,
        // wrap the higher-index slice first so the lower-index slice's indices remain valid.
        let (node_mark, node_cur) = match (mark.target, cur_pt) {
            (
                PreselectTarget::Slice {
                    parent: pm,
                    start: sm,
                    end: em,
                },
                PreselectTarget::Slice {
                    parent: pc,
                    start: sc,
                    end: ec,
                },
            ) if mark.workspace_id == ws_id && pm == pc => {
                if sm > sc {
                    let nm = self.wrap_slice_into_split(mark.workspace_id, pm, sm, em)?;
                    let nc = self.wrap_slice_into_split(ws_id, pc, sc, ec)?;
                    (nm, nc)
                } else {
                    let nc = self.wrap_slice_into_split(ws_id, pc, sc, ec)?;
                    let nm = self.wrap_slice_into_split(mark.workspace_id, pm, sm, em)?;
                    (nm, nc)
                }
            }
            (mt, ct) => {
                let nm = match mt {
                    PreselectTarget::Node(nid) => nid,
                    PreselectTarget::Slice { parent, start, end } => {
                        self.wrap_slice_into_split(mark.workspace_id, parent, start, end)?
                    }
                };
                let nc = match ct {
                    PreselectTarget::Node(nid) => nid,
                    PreselectTarget::Slice { parent, start, end } => {
                        self.wrap_slice_into_split(ws_id, parent, start, end)?
                    }
                };
                (nm, nc)
            }
        };

        // Consume mark and swap in place.
        self.mark = None;
        self.swap_nodes(node_mark, node_cur).ok()
    }

    /// Move `self.mark` into the focused `Receptacle` on `ws_id`, collapsing the mark's old
    /// position cleanly and consuming `self.mark`.
    /// Returns `Some((src_ws, dst_ws))` if moved, or `None` if no mark / not a receptacle / cycle.
    pub(crate) fn move_mark_to_focused(
        &mut self,
        ws_id: WorkspaceId,
    ) -> Option<(WorkspaceId, WorkspaceId)> {
        let mark = self.mark?;
        let Some(FocusTarget::TiledNode(rec_id)) = self.workspaces.get(ws_id)?.focused_target
        else {
            return None;
        };
        if !self.is_receptacle_in_workspace(ws_id, rec_id) {
            return None;
        }
        if !self.target_belongs_to_workspace(mark.workspace_id, mark.target) {
            self.mark = None;
            return None;
        }
        if mark.workspace_id == ws_id && is_node_in_target(&self.nodes, mark.target, rec_id) {
            return None;
        }

        let src_ws = mark.workspace_id;
        let src_nid = match mark.target {
            PreselectTarget::Node(nid) => nid,
            PreselectTarget::Slice { parent, start, end } => {
                self.wrap_slice_into_split(src_ws, parent, start, end)?
            }
        };

        // Consume mark.
        self.mark = None;

        // 1. Detach `src_nid` from `src_ws`.
        let src_parent = self.nodes.get(src_nid).and_then(|n| n.parent);
        match src_parent {
            None => {
                if let Some(ws) = self.workspaces.get_mut(src_ws) {
                    if ws.root == Some(src_nid) {
                        ws.root = None;
                    }
                    ws.preselect = None;
                    ws.visual_anchor = None;
                    ws.navigation_depth = None;
                }
            }
            Some(pid) => {
                let removed_idx = if let Some(Node {
                    kind: NodeKind::Split { children, .. },
                    ..
                }) = self.nodes.get_mut(pid)
                {
                    if let Some(idx) = children.iter().position(|ch| ch.node == src_nid) {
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
                        src_ws,
                        TargetOp::ChildRemoved {
                            parent_id: pid,
                            idx,
                            removed_node: src_nid,
                        },
                    );
                }
            }
        }

        // 2. Replace `rec_id` in `ws_id` with `src_nid`.
        let rec_parent = self.nodes.get(rec_id).and_then(|n| n.parent);
        self.nodes.remove(rec_id);
        if let Some(ws) = self.workspaces.get_mut(ws_id) {
            replace_child_link(&mut self.nodes, &mut ws.root, rec_parent, rec_id, src_nid);
            if ws
                .preselect
                .is_some_and(|(pt, _)| pt == PreselectTarget::Node(rec_id))
            {
                ws.preselect = None;
            }
            ws.focused_target = Some(FocusTarget::TiledNode(src_nid));
            ws.visual_anchor = None;
            ws.resize_edge = None;
        }
        if let Some(sn) = self.nodes.get_mut(src_nid) {
            sn.parent = rec_parent;
        }

        // 3. Migrate window metadata if cross-workspace.
        if src_ws != ws_id {
            self.migrate_subtree_metadata(src_nid, src_ws, ws_id);
        }

        // 4. Normalize both workspaces (collapsing any 1-child splits & splicing same-axis splits).
        if src_ws != ws_id {
            let needs_presel_clear = self
                .workspaces
                .get(src_ws)
                .and_then(|ws| ws.preselect)
                .is_some_and(|(target, _)| !self.target_belongs_to_workspace(src_ws, target));
            if needs_presel_clear && let Some(ws) = self.workspaces.get_mut(src_ws) {
                ws.preselect = None;
            }
            self.normalize_workspace(src_ws);
            self.validate_or_clear_visual_anchor(src_ws);
            if self.needs_focus_repair(src_ws) {
                self.repair_workspace_focus(src_ws, None);
            }
            self.gc_workspace_if_eligible(src_ws);
        }
        self.normalize_workspace(ws_id);
        self.validate_or_clear_visual_anchor(ws_id);

        // Route resulting focus through set_focus_target to enforce fullscreen auto-exit
        // and focus_history promotion.
        if let Some(target) = self.workspaces.get(ws_id).and_then(|ws| ws.focused_target) {
            self.set_focus_target(ws_id, target);
        }

        // Update navigation_depth based on resulting focused target.
        let new_depth = match self.workspaces.get(ws_id).and_then(|ws| ws.focused_target) {
            Some(FocusTarget::TiledNode(nid))
                if self.nodes.get(nid).is_some_and(Node::is_split) =>
            {
                Some(self.node_depth(nid))
            }
            _ => None,
        };
        if let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.navigation_depth = new_depth;
        }

        Some((src_ws, ws_id))
    }

    /// Returns `true` if `dir` is a movable edge for the currently focused target on `ws_id`.
    #[must_use]
    pub fn can_resize_edge(&self, ws_id: WorkspaceId, dir: Direction) -> bool {
        match self.workspaces.get(ws_id).and_then(|ws| ws.focused_target) {
            Some(FocusTarget::Floating(_)) => true,
            Some(FocusTarget::TiledNode(nid)) => self
                .find_resize_divider(PreselectTarget::Node(nid), dir)
                .is_some(),
            Some(FocusTarget::TiledSlice { parent, start, end }) => self
                .find_resize_divider(PreselectTarget::Slice { parent, start, end }, dir)
                .is_some(),
            None => false,
        }
    }

    /// Auto-select the first movable edge (`East` -> `West` -> `South` -> `North`) on `ws_id`.
    pub(crate) fn resize_auto_edge(&mut self, ws_id: WorkspaceId) -> bool {
        let chosen = [
            Direction::East,
            Direction::West,
            Direction::South,
            Direction::North,
        ]
        .into_iter()
        .find(|&dir| self.can_resize_edge(ws_id, dir));

        if let Some(ws) = self.workspaces.get_mut(ws_id) {
            let changed = ws.resize_edge != chosen;
            ws.resize_edge = chosen;
            return changed;
        }
        false
    }

    /// Select a specific movable edge (`h/j/k/l`) in Resize mode on `ws_id`.
    pub(crate) fn resize_select_edge(&mut self, ws_id: WorkspaceId, dir: Direction) -> bool {
        if !self.can_resize_edge(ws_id, dir) {
            return false;
        }
        if let Some(ws) = self.workspaces.get_mut(ws_id) {
            let changed = ws.resize_edge != Some(dir);
            ws.resize_edge = Some(dir);
            return changed;
        }
        false
    }

    /// Push the currently selected Resize edge in the literal `dir` (`H/J/K/L`) by `delta_px`.
    /// Orthogonal directions are a clean no-op.
    pub(crate) fn resize_push_edge(
        &mut self,
        ws_id: WorkspaceId,
        dir: Direction,
        delta_px: i32,
    ) -> bool {
        let Some(ws) = self.workspaces.get(ws_id) else {
            return false;
        };
        let Some(edge) = ws.resize_edge else {
            return false;
        };
        if dir.split_axis() != edge.split_axis() {
            return false;
        }
        let Some(target) = ws.focused_target else {
            return false;
        };
        let signed_delta = if dir == edge {
            delta_px
        } else {
            delta_px.saturating_neg()
        };
        match target {
            FocusTarget::TiledNode(nid) => {
                self.resize_tiled_edge(ws_id, PreselectTarget::Node(nid), edge, signed_delta)
            }
            FocusTarget::TiledSlice { parent, start, end } => self.resize_tiled_edge(
                ws_id,
                PreselectTarget::Slice { parent, start, end },
                edge,
                signed_delta,
            ),
            FocusTarget::Floating(wid) => self.resize_floating_edge(wid, edge, signed_delta),
        }
    }

    /// Exit Resize mode on `ws_id` (clears `ws.resize_edge`).
    pub(crate) fn resize_exit(&mut self, ws_id: WorkspaceId) -> bool {
        if let Some(ws) = self.workspaces.get_mut(ws_id)
            && ws.resize_edge.is_some()
        {
            ws.resize_edge = None;
            return true;
        }
        false
    }
}
