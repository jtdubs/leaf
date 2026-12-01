//! BSP tree manipulation primitives: preselect, swap, move, rotate, flip, balance, equalize,
//! edge resize, direct split ratio, and atomic pointer drag-and-drop reposition.

use std::cmp::Reverse;
use std::mem;

use crate::action::CoreError;
use crate::geometry::{Rect, clamp_ratio};
use crate::id::{NodeId, WindowId, WorkspaceId};
use crate::state::State;
use crate::tree::{
    LeafContent, Node, NodeKind, Preselect, collect_leaves, collect_subtree, collect_window_leaves,
    find_window_node, is_ancestor, node_rect_in_tree, replace_child_link, subtree_leaf_count,
};
use crate::types::{
    Direction, DropPlacement, FlipAxis, FocusTarget, RotationAngle, SplitAxis, SwapTarget,
};

impl State {
    /// Arm workspace preselection on `target_nid` (leaf, receptacle, or internal `Split`).
    pub(crate) fn set_preselect(
        &mut self,
        ws_id: WorkspaceId,
        target_nid: NodeId,
        direction: Direction,
        ratio: f32,
    ) -> bool {
        if !self.node_belongs_to_workspace(ws_id, target_nid) {
            return false;
        }
        if let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.preselect = Some((target_nid, Preselect::new(direction, ratio)));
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
            // Direct siblings under the same Split: just swap first and second.
            if let Some(Node {
                kind: NodeKind::Split { first, second, .. },
                ..
            }) = self.nodes.get_mut(parent_id)
            {
                mem::swap(first, second);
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
                win.workspace = to_ws;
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
            .is_some_and(|(nid, _)| !self.node_belongs_to_workspace(ws_id, nid));
        if needs_presel_clear && let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.preselect = None;
        }

        let needs_focus_repair = self
            .workspaces
            .get(ws_id)
            .and_then(|ws| ws.focused_target)
            .is_some_and(|ft| match ft {
                FocusTarget::TiledNode(nid) => !self.node_belongs_to_workspace(ws_id, nid),
                FocusTarget::Floating(wid) => self
                    .workspaces
                    .get(ws_id)
                    .is_some_and(|ws| !ws.floating.contains(&wid)),
            });
        if needs_focus_repair {
            self.repair_workspace_focus(ws_id, Some(incoming_node));
        }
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

        collect_leaves(&self.nodes, root)
            .into_iter()
            .filter(|&nid| {
                !is_ancestor(&self.nodes, source_nid, nid)
                    && !is_ancestor(&self.nodes, nid, source_nid)
            })
            .filter_map(|nid| {
                let area = node_rect_in_tree(&self.nodes, root, workarea, nid)?.area();
                Some((area, nid))
            })
            .max_by_key(|&(area, nid)| (area, Reverse(nid.to_ffi())))
            .map(|(_, nid)| nid)
    }

    fn find_last_focused_other_node(
        &self,
        ws_id: WorkspaceId,
        source_nid: NodeId,
    ) -> Option<NodeId> {
        let ws = self.workspaces.get(ws_id)?;
        let root = ws.root?;
        for &wid in ws.focus_history.iter().rev() {
            if let Some(nid) = find_window_node(&self.nodes, Some(root), wid)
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
            if self.windows.get(wid).is_some_and(|w| w.is_active()) {
                self.maybe_exit_fullscreen_for_focus(ws_id, wid);
                self.push_focus_history(ws_id, wid);
            }
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.focused_target = Some(FocusTarget::TiledNode(target_nid));
            }
            return true;
        }

        // Otherwise detach and wrap target on side `dir`.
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
            DropPlacement::Swap => self.swap_nodes(source_nid, target_nid),
            DropPlacement::Split(dir) => {
                // Detach source_nid (collapsing its parent Split if any) without deleting source_nid.
                self.detach_subtree_for_reposition(ws_src, source_nid);

                if ws_src != ws_dst {
                    self.migrate_subtree_metadata(source_nid, ws_src, ws_dst);
                }

                // Wrap target_nid on side `dir` with source_nid.
                self.wrap_node_with_split(ws_dst, target_nid, source_nid, dir, 0.5);

                // Focus the repositioned node on destination workspace.
                self.set_focus_target(ws_dst, FocusTarget::TiledNode(source_nid));

                if ws_src != ws_dst {
                    self.gc_workspace_if_eligible(ws_src);
                }

                Ok((ws_src, ws_dst))
            }
        }
    }

    /// Detach `subtree_root` from `ws_id` (collapsing its parent `Split` and promoting its sibling),
    /// leaving `subtree_root` and all its descendants intact in `self.nodes` with `parent = None`.
    fn detach_subtree_for_reposition(&mut self, ws_id: WorkspaceId, subtree_root: NodeId) {
        let parent_opt = self.nodes.get(subtree_root).and_then(|n| n.parent);
        if let Some(node) = self.nodes.get_mut(subtree_root) {
            node.parent = None;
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
            Some(split_id) => {
                if let Some(split_node) = self.nodes.remove(split_id) {
                    let grandparent_opt = split_node.parent;
                    if let NodeKind::Split { first, second, .. } = split_node.kind {
                        let sibling_id = if first == subtree_root { second } else { first };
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
                            if let Some((presel_nid, presel)) = ws.preselect
                                && presel_nid == split_id
                            {
                                ws.preselect = Some((sibling_id, presel));
                            }
                        }
                    }
                }
            }
        }

        // Clear preselect if it pointed into the detached subtree.
        let clear_presel = self
            .workspaces
            .get(ws_id)
            .and_then(|ws| ws.preselect)
            .is_some_and(|(nid, _)| is_ancestor(&self.nodes, subtree_root, nid));
        if clear_presel && let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.preselect = None;
        }

        // Repair focus if it pointed into the detached subtree.
        let repair_focus = self
            .workspaces
            .get(ws_id)
            .and_then(|ws| ws.focused_target)
            .is_some_and(|ft| match ft {
                FocusTarget::TiledNode(nid) => is_ancestor(&self.nodes, subtree_root, nid),
                FocusTarget::Floating(_) => false,
            });
        if repair_focus {
            self.repair_workspace_focus(ws_id, surviving_sibling);
        }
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

    /// Rotate the target `Split` subtree clockwise by `angle`.
    /// Cancels `ws.preselect` if its target lies inside the transformed subtree.
    pub(crate) fn rotate_subtree(
        &mut self,
        ws_id: WorkspaceId,
        target_nid: NodeId,
        angle: RotationAngle,
    ) -> bool {
        let Some(split_root) = self.target_split_for_transform(target_nid) else {
            return false;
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
                    kind:
                        NodeKind::Split {
                            axis,
                            ratio,
                            first,
                            second,
                        },
                    ..
                }) = self.nodes.get_mut(nid)
                {
                    match *axis {
                        SplitAxis::Horizontal => {
                            *axis = SplitAxis::Vertical;
                        }
                        SplitAxis::Vertical => {
                            *axis = SplitAxis::Horizontal;
                            mem::swap(first, second);
                            *ratio = clamp_ratio(1.0 - *ratio);
                        }
                    }
                }
            }
        }
        self.cancel_preselect_in_subtree(ws_id, split_root);
        true
    }

    /// Flip (mirror) the target `Split` subtree across `flip_axis`.
    /// Cancels `ws.preselect` if its target lies inside the transformed subtree.
    pub(crate) fn flip_subtree(
        &mut self,
        ws_id: WorkspaceId,
        target_nid: NodeId,
        flip_axis: FlipAxis,
    ) -> bool {
        let Some(split_root) = self.target_split_for_transform(target_nid) else {
            return false;
        };
        let match_axis = match flip_axis {
            FlipAxis::Horizontal => SplitAxis::Horizontal,
            FlipAxis::Vertical => SplitAxis::Vertical,
        };
        let subtree = collect_subtree(&self.nodes, split_root);
        for &nid in &subtree {
            if let Some(Node {
                kind:
                    NodeKind::Split {
                        axis,
                        ratio,
                        first,
                        second,
                    },
                ..
            }) = self.nodes.get_mut(nid)
                && *axis == match_axis
            {
                mem::swap(first, second);
                *ratio = clamp_ratio(1.0 - *ratio);
            }
        }
        self.cancel_preselect_in_subtree(ws_id, split_root);
        true
    }

    fn cancel_preselect_in_subtree(&mut self, ws_id: WorkspaceId, split_root: NodeId) {
        let in_subtree = self
            .workspaces
            .get(ws_id)
            .and_then(|ws| ws.preselect)
            .is_some_and(|(nid, _)| is_ancestor(&self.nodes, split_root, nid));
        if in_subtree && let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.preselect = None;
        }
    }

    /// Set ratios in the target `Split` subtree proportionally to child leaf counts.
    pub(crate) fn balance_subtree(&mut self, target_nid: NodeId) -> bool {
        let Some(split_root) = self.target_split_for_transform(target_nid) else {
            return false;
        };
        let subtree = collect_subtree(&self.nodes, split_root);
        for nid in subtree {
            let Some((first, second)) = self.nodes.get(nid).and_then(|n| match n.kind {
                NodeKind::Split { first, second, .. } => Some((first, second)),
                NodeKind::Leaf(_) => None,
            }) else {
                continue;
            };
            let c1 = subtree_leaf_count(&self.nodes, first);
            let c2 = subtree_leaf_count(&self.nodes, second);
            let total = c1 + c2;
            if total > 0
                && let Some(Node {
                    kind: NodeKind::Split { ratio, .. },
                    ..
                }) = self.nodes.get_mut(nid)
            {
                *ratio = clamp_ratio((c1 as f32) / (total as f32));
            }
        }
        true
    }

    /// Reset all split ratios in the target `Split` subtree to `0.5`.
    pub(crate) fn equalize_subtree(&mut self, target_nid: NodeId) -> bool {
        let Some(split_root) = self.target_split_for_transform(target_nid) else {
            return false;
        };
        let subtree = collect_subtree(&self.nodes, split_root);
        for nid in subtree {
            if let Some(Node {
                kind: NodeKind::Split { ratio, .. },
                ..
            }) = self.nodes.get_mut(nid)
            {
                *ratio = 0.5;
            }
        }
        true
    }

    /// Resize a tiled node's `dir` edge by `delta_px` logical pixels.
    /// Finds the nearest ancestor `Split` of matching axis where `node_id` is in
    /// `first` (`East`/`South`) or `second` (`West`/`North`).
    pub(crate) fn resize_tiled_edge(
        &mut self,
        ws_id: WorkspaceId,
        node_id: NodeId,
        dir: Direction,
        delta_px: i32,
    ) -> bool {
        let desired_axis = dir.split_axis();
        let want_in_first = matches!(dir, Direction::East | Direction::South);

        let mut child = node_id;
        let mut cur_parent = self.nodes.get(node_id).and_then(|n| n.parent);
        let mut chosen_split = None;

        while let Some(pid) = cur_parent {
            if let Some(Node {
                parent,
                kind:
                    NodeKind::Split {
                        axis,
                        first,
                        second,
                        ..
                    },
            }) = self.nodes.get(pid)
            {
                if *axis == desired_axis {
                    let is_first = *first == child;
                    let is_second = *second == child;
                    if (want_in_first && is_first) || (!want_in_first && is_second) {
                        chosen_split = Some(pid);
                        break;
                    }
                }
                child = pid;
                cur_parent = *parent;
            } else {
                break;
            }
        }

        let Some(split_id) = chosen_split else {
            return false;
        };

        let workarea = self
            .monitor_for_workspace(ws_id)
            .and_then(|mid| self.monitors.get(mid))
            .map_or(Rect::new(0, 0, 1920, 1080), |m| m.workarea);
        let root = match self.workspaces.get(ws_id).and_then(|ws| ws.root) {
            Some(r) => r,
            None => return false,
        };
        let split_rect = node_rect_in_tree(&self.nodes, root, workarea, split_id)
            .unwrap_or(workarea)
            .clamp_min_one();
        let span = match desired_axis {
            SplitAxis::Horizontal => split_rect.width.max(1) as f32,
            SplitAxis::Vertical => split_rect.height.max(1) as f32,
        };
        let delta_ratio = (delta_px as f32) / span;
        let signed_delta = if want_in_first {
            delta_ratio
        } else {
            -delta_ratio
        };

        if let Some(Node {
            kind: NodeKind::Split { ratio, .. },
            ..
        }) = self.nodes.get_mut(split_id)
        {
            *ratio = clamp_ratio(*ratio + signed_delta);
            return true;
        }
        false
    }

    /// Directly set a `Split` node's ratio (clamped to `[MIN_RATIO, MAX_RATIO]`).
    /// Powers pointer `Mod4 + right-drag` and direct split-divider dragging.
    pub(crate) fn set_split_ratio(
        &mut self,
        split_id: NodeId,
        new_ratio: f32,
    ) -> Result<WorkspaceId, CoreError> {
        let ws_id = self
            .workspace_for_node(split_id)
            .ok_or(CoreError::UnknownNode(split_id))?;
        let node = self
            .nodes
            .get_mut(split_id)
            .ok_or(CoreError::UnknownNode(split_id))?;
        match &mut node.kind {
            NodeKind::Split { ratio, .. } => {
                *ratio = clamp_ratio(new_ratio);
                Ok(ws_id)
            }
            NodeKind::Leaf(_) => Err(CoreError::NotASplit(split_id)),
        }
    }
}
