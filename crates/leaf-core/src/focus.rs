//! Focus derivation, MRU focus history, directional/hierarchical/layer navigation,
//! contiguous slice selection (`select-extend` / `select-shrink`), and fullscreen auto-exit.

use crate::geometry::Rect;
use crate::id::{NodeId, WindowId, WorkspaceId};
use crate::state::State;
use crate::tree::{
    LeafContent, Node, NodeKind, PreselectTarget, canonicalize_focus_slice, child_index_in_parent,
    collect_leaves, collect_window_leaves, find_window_node, is_ancestor, is_node_in_target,
    leftmost_window_leaf, node_rect_in_tree, target_rect_in_tree,
};
use crate::types::{Direction, FocusDirection, FocusTarget, LayoutMode};

impl State {
    /// Derive the active concrete window for Wayland keyboard focus from
    /// `focused_monitor -> active_workspace -> focused_target`.
    /// Returns `None` if no monitor is focused, the workspace is empty, a receptacle is focused,
    /// or the derived window is still `Pending` (has not yet committed its first buffer).
    #[must_use]
    pub fn derived_focused_window(&self) -> Option<WindowId> {
        let mon_id = self.focused_monitor?;
        let ws_id = self.monitors.get(mon_id)?.active_workspace;
        self.derived_focused_window_in_workspace(ws_id)
    }

    /// Derive the active concrete window for `ws_id`.
    #[must_use]
    pub fn derived_focused_window_in_workspace(&self, ws_id: WorkspaceId) -> Option<WindowId> {
        let ws = self.workspaces.get(ws_id)?;
        match ws.focused_target? {
            FocusTarget::Floating(wid) => self.active_window_or_none(wid),
            FocusTarget::TiledNode(nid) => self.derived_window_for_node(ws_id, nid),
            FocusTarget::TiledSlice { parent, start, end } => {
                self.derived_window_for_slice(ws_id, parent, start, end)
            }
        }
    }

    /// Derive the active concrete window for a specific tiling node (leaf or internal `Split`).
    #[must_use]
    pub fn derived_window_for_node(&self, ws_id: WorkspaceId, nid: NodeId) -> Option<WindowId> {
        let node = self.nodes.get(nid)?;
        match node.kind {
            NodeKind::Leaf(LeafContent::Window(wid)) => self.active_window_or_none(wid),
            NodeKind::Leaf(LeafContent::Receptacle) => None,
            NodeKind::Split { .. } => {
                let ws = self.workspaces.get(ws_id)?;
                // Most recent active window in focus_history that is a descendant of nid.
                for &wid in ws.focus_history.iter().rev() {
                    if !self.is_window_active(wid) {
                        continue;
                    }
                    if let Some(wnid) = find_window_node(&self.nodes, Some(nid), wid)
                        && is_ancestor(&self.nodes, nid, wnid)
                    {
                        return Some(wid);
                    }
                }
                // Fallback: leftmost active window leaf in the subtree.
                collect_window_leaves(&self.nodes, nid)
                    .into_iter()
                    .find_map(|(_, wid)| self.active_window_or_none(wid))
            }
        }
    }

    /// Derive the active concrete window for a contiguous slice `parent.children[start..end]`.
    #[must_use]
    pub fn derived_window_for_slice(
        &self,
        ws_id: WorkspaceId,
        parent: NodeId,
        start: usize,
        end: usize,
    ) -> Option<WindowId> {
        let ws = self.workspaces.get(ws_id)?;
        let Node {
            kind: NodeKind::Split { children, .. },
            ..
        } = self.nodes.get(parent)?
        else {
            return None;
        };
        let slice = children.get(start..end)?;

        // Most recent active window in focus_history that is a descendant of any child in the slice.
        for &wid in ws.focus_history.iter().rev() {
            if !self.is_window_active(wid) {
                continue;
            }
            if let Some(wnid) = find_window_node(&self.nodes, Some(parent), wid)
                && slice
                    .iter()
                    .any(|ch| is_ancestor(&self.nodes, ch.node, wnid))
            {
                return Some(wid);
            }
        }

        // Fallback: leftmost active window leaf in the slice.
        for ch in slice {
            if let Some(wid) = collect_window_leaves(&self.nodes, ch.node)
                .into_iter()
                .find_map(|(_, wid)| self.active_window_or_none(wid))
            {
                return Some(wid);
            }
        }
        None
    }

    /// Derive which tiled window should be shown in `Monocle` mode on `ws_id`.
    #[must_use]
    pub fn derived_monocle_window(&self, ws_id: WorkspaceId) -> Option<WindowId> {
        let ws = self.workspaces.get(ws_id)?;
        let root = ws.root?;
        match ws.focused_target {
            Some(FocusTarget::TiledNode(nid)) => {
                if let Some(wid) = self.derived_window_for_node(ws_id, nid) {
                    return Some(wid);
                }
            }
            Some(FocusTarget::TiledSlice { parent, start, end }) => {
                if let Some(wid) = self.derived_window_for_slice(ws_id, parent, start, end) {
                    return Some(wid);
                }
            }
            _ => {}
        }
        // Fallback to most recent tiled window in focus_history.
        for &wid in ws.focus_history.iter().rev() {
            if let Some(win) = self.windows.get(wid)
                && !win.floating
                && win.is_active()
            {
                return Some(wid);
            }
        }
        leftmost_window_leaf(&self.nodes, root).and_then(|wid| self.active_window_or_none(wid))
    }

    fn is_window_active(&self, wid: WindowId) -> bool {
        self.windows.get(wid).is_some_and(|w| w.is_active())
    }

    fn active_window_or_none(&self, wid: WindowId) -> Option<WindowId> {
        self.is_window_active(wid).then_some(wid)
    }

    /// Push `wid` to the end (most-recent position) of `ws.focus_history`, deduplicating.
    pub(crate) fn push_focus_history(&mut self, ws_id: WorkspaceId, wid: WindowId) {
        if let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.focus_history.retain(|&id| id != wid);
            ws.focus_history.push(wid);
        }
    }

    /// Exit fullscreen on `ws_id` if focusing `target_wid` violates the fullscreen focus-change policy
    /// (focusing any other non-transient window on the same workspace exits fullscreen).
    pub(crate) fn maybe_exit_fullscreen_for_focus(
        &mut self,
        ws_id: WorkspaceId,
        target_wid: WindowId,
    ) {
        let Some(fs_wid) = self.workspaces.get(ws_id).and_then(|ws| ws.fullscreen) else {
            return;
        };
        if fs_wid == target_wid {
            return;
        }
        let is_transient_of_fs = self
            .windows
            .get(target_wid)
            .is_some_and(|w| w.meta.transient_for == Some(fs_wid));
        if !is_transient_of_fs && let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.fullscreen = None;
        }
    }

    /// Set focus on `ws_id` to a concrete window (tiled or floating), updating `focus_history`,
    /// raising floating z-order if floating, and enforcing fullscreen auto-exit.
    pub(crate) fn focus_window_in_workspace(&mut self, ws_id: WorkspaceId, wid: WindowId) -> bool {
        let Some(win) = self.windows.get(wid) else {
            return false;
        };
        if win.workspace != ws_id {
            return false;
        }
        let is_floating = win.floating;
        let is_active = win.is_active();

        let new_target = if is_floating {
            // Raise floating window to top of z-order.
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.floating.retain(|&id| id != wid);
                ws.floating.push(wid);
            }
            FocusTarget::Floating(wid)
        } else {
            let Some(nid) = find_window_node(
                &self.nodes,
                self.workspaces.get(ws_id).and_then(|w| w.root),
                wid,
            ) else {
                return false;
            };
            FocusTarget::TiledNode(nid)
        };

        if is_active {
            self.maybe_exit_fullscreen_for_focus(ws_id, wid);
            self.push_focus_history(ws_id, wid);
        }
        if let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.focused_target = Some(new_target);
        }
        true
    }

    /// Set focus on `ws_id` to a specific `FocusTarget`, updating `focus_history` and fullscreen
    /// policy if the target resolves to a concrete window.
    pub(crate) fn set_focus_target(&mut self, ws_id: WorkspaceId, target: FocusTarget) -> bool {
        match target {
            FocusTarget::Floating(wid) => self.focus_window_in_workspace(ws_id, wid),
            FocusTarget::TiledNode(nid) => {
                if !self.node_belongs_to_workspace(ws_id, nid) {
                    return false;
                }
                if let Some(wid) = self.nodes.get(nid).and_then(Node::window_id) {
                    if self.is_window_active(wid) {
                        self.maybe_exit_fullscreen_for_focus(ws_id, wid);
                        self.push_focus_history(ws_id, wid);
                    }
                } else if let Some(wid) = self.derived_window_for_node(ws_id, nid) {
                    self.maybe_exit_fullscreen_for_focus(ws_id, wid);
                }
                if let Some(ws) = self.workspaces.get_mut(ws_id) {
                    ws.focused_target = Some(FocusTarget::TiledNode(nid));
                }
                true
            }
            FocusTarget::TiledSlice { parent, start, end } => {
                if !self.target_belongs_to_workspace(
                    ws_id,
                    PreselectTarget::Slice { parent, start, end },
                ) {
                    return false;
                }
                if let Some(wid) = self.derived_window_for_slice(ws_id, parent, start, end) {
                    self.maybe_exit_fullscreen_for_focus(ws_id, wid);
                }
                if let Some(ws) = self.workspaces.get_mut(ws_id) {
                    ws.focused_target = Some(FocusTarget::TiledSlice { parent, start, end });
                }
                true
            }
        }
    }

    /// Repair `ws.focused_target` after a focused node or floating window was removed.
    /// Upholds Invariant 5: `focused_target` is `Some` iff `root.is_some() || !floating.is_empty()`.
    pub(crate) fn repair_workspace_focus(
        &mut self,
        ws_id: WorkspaceId,
        fallback_node: Option<NodeId>,
    ) {
        let Some(ws) = self.workspaces.get(ws_id) else {
            return;
        };

        // 1. Most recent remaining window in focus_history.
        let mut chosen: Option<FocusTarget> = None;
        for &wid in ws.focus_history.iter().rev() {
            if let Some(win) = self.windows.get(wid)
                && win.workspace == ws_id
            {
                if win.floating {
                    if ws.floating.contains(&wid) {
                        chosen = Some(FocusTarget::Floating(wid));
                        break;
                    }
                } else if let Some(nid) = find_window_node(&self.nodes, ws.root, wid) {
                    chosen = Some(FocusTarget::TiledNode(nid));
                    break;
                }
            }
        }

        // 2. Surviving sibling / tree root (e.g. receptacle-only or pending-only).
        if chosen.is_none() {
            if let Some(sib) = fallback_node
                && self.node_belongs_to_workspace(ws_id, sib)
            {
                chosen = Some(FocusTarget::TiledNode(sib));
            } else if let Some(root) = ws.root {
                chosen = Some(FocusTarget::TiledNode(root));
            } else if let Some(&top_float) = ws.floating.last() {
                chosen = Some(FocusTarget::Floating(top_float));
            }
        }

        if let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.focused_target = chosen;
        }
    }

    /// Execute a `node focus <dir>` command on `ws_id`. Returns `true` if focus changed.
    pub(crate) fn navigate_focus(&mut self, ws_id: WorkspaceId, dir: FocusDirection) -> bool {
        let Some(ws) = self.workspaces.get(ws_id) else {
            return false;
        };
        let current = ws.focused_target;

        match dir {
            FocusDirection::North => self.focus_cardinal(ws_id, Direction::North),
            FocusDirection::South => self.focus_cardinal(ws_id, Direction::South),
            FocusDirection::East => self.focus_cardinal(ws_id, Direction::East),
            FocusDirection::West => self.focus_cardinal(ws_id, Direction::West),
            FocusDirection::Parent => match current {
                Some(FocusTarget::TiledNode(nid)) => {
                    let Some(parent_id) = self.nodes.get(nid).and_then(|n| n.parent) else {
                        return false;
                    };
                    self.set_focus_target(ws_id, FocusTarget::TiledNode(parent_id))
                }
                Some(FocusTarget::TiledSlice { parent, .. }) => {
                    self.set_focus_target(ws_id, FocusTarget::TiledNode(parent))
                }
                Some(FocusTarget::Floating(_)) | None => false,
            },
            FocusDirection::Child => match current {
                Some(FocusTarget::TiledNode(nid)) => {
                    let Some(Node {
                        kind: NodeKind::Split { children, .. },
                        ..
                    }) = self.nodes.get(nid)
                    else {
                        return false;
                    };
                    let child_ids: Vec<NodeId> = children.iter().map(|ch| ch.node).collect();
                    if child_ids.is_empty() {
                        return false;
                    }
                    let chosen = self
                        .mru_child_in_slice(ws_id, nid, &child_ids)
                        .unwrap_or(child_ids[0]);
                    self.set_focus_target(ws_id, FocusTarget::TiledNode(chosen))
                }
                Some(FocusTarget::TiledSlice { parent, start, end }) => {
                    let Some(Node {
                        kind: NodeKind::Split { children, .. },
                        ..
                    }) = self.nodes.get(parent)
                    else {
                        return false;
                    };
                    let Some(slice) = children.get(start..end) else {
                        return false;
                    };
                    let child_ids: Vec<NodeId> = slice.iter().map(|ch| ch.node).collect();
                    if child_ids.is_empty() {
                        return false;
                    }
                    let chosen = self
                        .mru_child_in_slice(ws_id, parent, &child_ids)
                        .unwrap_or(child_ids[0]);
                    self.set_focus_target(ws_id, FocusTarget::TiledNode(chosen))
                }
                Some(FocusTarget::Floating(_)) | None => false,
            },
            FocusDirection::Tiled => self.focus_tiled_layer(ws_id),
            FocusDirection::Floating => self.focus_floating_layer(ws_id),
            FocusDirection::ToggleLayer => match current {
                Some(FocusTarget::Floating(_)) => self.focus_tiled_layer(ws_id),
                Some(FocusTarget::TiledNode(_) | FocusTarget::TiledSlice { .. }) => {
                    self.focus_floating_layer(ws_id)
                }
                None => false,
            },
            FocusDirection::Next => self.focus_cycle(ws_id, true),
            FocusDirection::Prev => self.focus_cycle(ws_id, false),
        }
    }

    /// Extend the current selection along its parent `Split`'s axis in `dir`, producing a
    /// canonical `TiledSlice` (or `TiledNode(parent)` when the slice covers all siblings).
    pub(crate) fn select_extend(&mut self, ws_id: WorkspaceId, dir: Direction) -> bool {
        let Some(current) = self.workspaces.get(ws_id).and_then(|ws| ws.focused_target) else {
            return false;
        };
        let desired_axis = dir.split_axis();
        let toward_start = dir.is_first_child();

        let next_target = match current {
            FocusTarget::TiledNode(nid) => {
                let Some(parent_id) = self.nodes.get(nid).and_then(|n| n.parent) else {
                    return false;
                };
                let Some(Node {
                    kind: NodeKind::Split { axis, children },
                    ..
                }) = self.nodes.get(parent_id)
                else {
                    return false;
                };
                if *axis != desired_axis {
                    return false;
                }
                let Some(idx) = child_index_in_parent(&self.nodes, parent_id, nid) else {
                    return false;
                };
                let (ns, ne) = if toward_start {
                    if idx == 0 {
                        return false;
                    }
                    (idx - 1, idx + 1)
                } else {
                    if idx + 1 >= children.len() {
                        return false;
                    }
                    (idx, idx + 2)
                };
                canonicalize_focus_slice(&self.nodes, parent_id, ns, ne)
            }
            FocusTarget::TiledSlice { parent, start, end } => {
                let Some(Node {
                    kind: NodeKind::Split { axis, children },
                    ..
                }) = self.nodes.get(parent)
                else {
                    return false;
                };
                if *axis != desired_axis {
                    return false;
                }
                let (ns, ne) = if toward_start {
                    if start == 0 {
                        return false;
                    }
                    (start - 1, end)
                } else {
                    if end >= children.len() {
                        return false;
                    }
                    (start, end + 1)
                };
                canonicalize_focus_slice(&self.nodes, parent, ns, ne)
            }
            FocusTarget::Floating(_) => return false,
        };

        let Some(target) = next_target else {
            return false;
        };
        self.set_focus_target(ws_id, target)
    }

    /// Shrink the current selection:
    /// - On an internal `Split`: behaves like `focus child`.
    /// - On a `TiledSlice`: shrinks by 1 from the end away from the MRU child (canonicalizing
    ///   length `1` to `TiledNode`).
    /// - On a leaf or floating window: no-op.
    pub(crate) fn select_shrink(&mut self, ws_id: WorkspaceId) -> bool {
        let Some(current) = self.workspaces.get(ws_id).and_then(|ws| ws.focused_target) else {
            return false;
        };
        match current {
            FocusTarget::TiledNode(nid) if self.nodes.get(nid).is_some_and(Node::is_split) => {
                self.navigate_focus(ws_id, FocusDirection::Child)
            }
            FocusTarget::TiledSlice { parent, start, end } => {
                let Some(Node {
                    kind: NodeKind::Split { children, .. },
                    ..
                }) = self.nodes.get(parent)
                else {
                    return false;
                };
                let Some(slice) = children.get(start..end) else {
                    return false;
                };
                if slice.len() < 2 {
                    return false;
                }
                let child_ids: Vec<NodeId> = slice.iter().map(|ch| ch.node).collect();
                let mru_offset = self
                    .mru_child_in_slice(ws_id, parent, &child_ids)
                    .and_then(|cid| child_ids.iter().position(|&id| id == cid))
                    .unwrap_or(0);
                let dist_to_start = mru_offset;
                let dist_to_end = (child_ids.len() - 1) - mru_offset;
                let (ns, ne) = if dist_to_start <= dist_to_end {
                    (start, end - 1)
                } else {
                    (start + 1, end)
                };
                let Some(target) = canonicalize_focus_slice(&self.nodes, parent, ns, ne) else {
                    return false;
                };
                self.set_focus_target(ws_id, target)
            }
            _ => false,
        }
    }

    /// Return the child in `child_ids` (children of `parent_id`) containing the most recent
    /// window in `ws.focus_history`.
    fn mru_child_in_slice(
        &self,
        ws_id: WorkspaceId,
        parent_id: NodeId,
        child_ids: &[NodeId],
    ) -> Option<NodeId> {
        let ws = self.workspaces.get(ws_id)?;
        for &wid in ws.focus_history.iter().rev() {
            if let Some(wnid) = find_window_node(&self.nodes, Some(parent_id), wid) {
                for &cid in child_ids {
                    if is_ancestor(&self.nodes, cid, wnid) {
                        return Some(cid);
                    }
                }
            }
        }
        None
    }

    fn focus_tiled_layer(&mut self, ws_id: WorkspaceId) -> bool {
        let Some(ws) = self.workspaces.get(ws_id) else {
            return false;
        };
        let Some(root) = ws.root else {
            return false;
        };
        // Pick most-recent tiled window in focus_history, else root.
        for &wid in ws.focus_history.iter().rev() {
            if let Some(nid) = find_window_node(&self.nodes, Some(root), wid) {
                return self.set_focus_target(ws_id, FocusTarget::TiledNode(nid));
            }
        }
        self.set_focus_target(ws_id, FocusTarget::TiledNode(root))
    }

    fn focus_floating_layer(&mut self, ws_id: WorkspaceId) -> bool {
        let Some(&top_float) = self.workspaces.get(ws_id).and_then(|ws| ws.floating.last()) else {
            return false;
        };
        self.focus_window_in_workspace(ws_id, top_float)
    }

    fn focus_cycle(&mut self, ws_id: WorkspaceId, forward: bool) -> bool {
        let Some(ws) = self.workspaces.get(ws_id) else {
            return false;
        };
        match ws.focused_target {
            Some(FocusTarget::Floating(cur_wid)) => {
                let len = ws.floating.len();
                if len <= 1 {
                    return false;
                }
                let pos = ws
                    .floating
                    .iter()
                    .position(|&id| id == cur_wid)
                    .unwrap_or(0);
                let next_pos = if forward {
                    (pos + 1) % len
                } else {
                    (pos + len - 1) % len
                };
                let next_wid = ws.floating[next_pos];
                self.focus_window_in_workspace(ws_id, next_wid)
            }
            Some(FocusTarget::TiledNode(cur_nid)) => {
                self.focus_cycle_tiled(ws_id, Some(cur_nid), forward)
            }
            Some(FocusTarget::TiledSlice { parent, start, end }) => {
                let anchor = self
                    .derived_window_for_slice(ws_id, parent, start, end)
                    .and_then(|wid| find_window_node(&self.nodes, ws.root, wid));
                self.focus_cycle_tiled(ws_id, anchor, forward)
            }
            None => false,
        }
    }

    fn focus_cycle_tiled(
        &mut self,
        ws_id: WorkspaceId,
        cur_nid: Option<NodeId>,
        forward: bool,
    ) -> bool {
        let Some(ws) = self.workspaces.get(ws_id) else {
            return false;
        };
        let Some(root) = ws.root else {
            return false;
        };
        // In monocle mode, cycle through tiled windows only (skipping receptacles).
        let candidates: Vec<NodeId> = if ws.layout == LayoutMode::Monocle {
            collect_window_leaves(&self.nodes, root)
                .into_iter()
                .map(|(nid, _)| nid)
                .collect()
        } else {
            collect_leaves(&self.nodes, root)
        };
        if candidates.len() <= 1 {
            return false;
        }
        let pos = cur_nid
            .and_then(|cid| candidates.iter().position(|&nid| nid == cid))
            .unwrap_or(0);
        let next_pos = if forward {
            (pos + 1) % candidates.len()
        } else {
            (pos + candidates.len() - 1) % candidates.len()
        };
        let next_nid = candidates[next_pos];
        self.set_focus_target(ws_id, FocusTarget::TiledNode(next_nid))
    }

    fn focus_cardinal(&mut self, ws_id: WorkspaceId, dir: Direction) -> bool {
        let Some(ws) = self.workspaces.get(ws_id) else {
            return false;
        };
        match ws.focused_target {
            Some(FocusTarget::TiledNode(cur_nid)) => {
                let Some(target_nid) =
                    self.find_tiled_neighbor_for_target(ws_id, PreselectTarget::Node(cur_nid), dir)
                else {
                    return false;
                };
                self.set_focus_target(ws_id, FocusTarget::TiledNode(target_nid))
            }
            Some(FocusTarget::TiledSlice { parent, start, end }) => {
                let Some(target_nid) = self.find_tiled_neighbor_for_target(
                    ws_id,
                    PreselectTarget::Slice { parent, start, end },
                    dir,
                ) else {
                    return false;
                };
                self.set_focus_target(ws_id, FocusTarget::TiledNode(target_nid))
            }
            Some(FocusTarget::Floating(cur_wid)) => {
                let Some(target_wid) = self.find_floating_neighbor(ws_id, cur_wid, dir) else {
                    return false;
                };
                self.focus_window_in_workspace(ws_id, target_wid)
            }
            None => false,
        }
    }

    /// Find the nearest tiled leaf in `dir` from `source_nid` (searching strictly outside
    /// `source_nid`'s subtree when `source_nid` is an internal `Split`).
    /// Tie-breaks by `ws.focus_history` recency.
    #[must_use]
    pub fn find_tiled_neighbor(
        &self,
        ws_id: WorkspaceId,
        source_nid: NodeId,
        dir: Direction,
    ) -> Option<NodeId> {
        self.find_tiled_neighbor_for_target(ws_id, PreselectTarget::Node(source_nid), dir)
    }

    /// Find the nearest tiled leaf in `dir` strictly outside `source` (node or slice).
    #[must_use]
    pub fn find_tiled_neighbor_for_target(
        &self,
        ws_id: WorkspaceId,
        source: PreselectTarget,
        dir: Direction,
    ) -> Option<NodeId> {
        let ws = self.workspaces.get(ws_id)?;
        let root = ws.root?;
        let workarea = self
            .monitor_for_workspace(ws_id)
            .and_then(|mid| self.monitors.get(mid))
            .map_or(Rect::new(0, 0, 1920, 1080), |m| m.workarea);

        let src_rect = target_rect_in_tree(&self.nodes, root, workarea, source)?;
        let leaves = collect_leaves(&self.nodes, root);

        let mut best: Option<(i64, usize, NodeId)> = None;
        for cand_nid in leaves {
            // Exclude any leaf inside source's subtree / slice.
            if is_node_in_target(&self.nodes, source, cand_nid) {
                continue;
            }
            let Some(cand_rect) = node_rect_in_tree(&self.nodes, root, workarea, cand_nid) else {
                continue;
            };
            let Some(dist_score) = directional_distance(src_rect, cand_rect, dir) else {
                continue;
            };
            // Lower recency_rank means more recently focused in ws.focus_history.
            let recency_rank = self
                .nodes
                .get(cand_nid)
                .and_then(Node::window_id)
                .and_then(|wid| ws.focus_history.iter().rev().position(|&id| id == wid))
                .unwrap_or(usize::MAX);

            let key = (dist_score, recency_rank, cand_nid);
            if best.is_none_or(|b| (key.0, key.1) < (b.0, b.1)) {
                best = Some(key);
            }
        }

        best.map(|(_, _, nid)| nid)
    }

    fn find_floating_neighbor(
        &self,
        ws_id: WorkspaceId,
        source_wid: WindowId,
        dir: Direction,
    ) -> Option<WindowId> {
        let ws = self.workspaces.get(ws_id)?;
        let src_rect = self.windows.get(source_wid)?.floating_rect;
        let mut best: Option<(i64, usize, WindowId)> = None;
        for &cand_wid in &ws.floating {
            if cand_wid == source_wid {
                continue;
            }
            let Some(cand_rect) = self.windows.get(cand_wid).map(|w| w.floating_rect) else {
                continue;
            };
            let Some(dist_score) = directional_distance(src_rect, cand_rect, dir) else {
                continue;
            };
            let recency_rank = ws
                .focus_history
                .iter()
                .rev()
                .position(|&id| id == cand_wid)
                .unwrap_or(usize::MAX);
            let key = (dist_score, recency_rank, cand_wid);
            if best.is_none_or(|b| (key.0, key.1) < (b.0, b.1)) {
                best = Some(key);
            }
        }
        best.map(|(_, _, wid)| wid)
    }
}

/// Compute a directional distance score from `src` to `cand` along `dir`.
/// Returns `None` if `cand` is not strictly in `dir` from `src`.
fn directional_distance(src: Rect, cand: Rect, dir: Direction) -> Option<i64> {
    let sc = src.center();
    let cc = cand.center();

    let (primary_gap, perp_overlap, perp_dist) = match dir {
        Direction::East => {
            if cc.x <= sc.x {
                return None;
            }
            let gap = (cand.x - src.right()).max(0) as i64;
            let overlap = (src.bottom().min(cand.bottom()) - src.y.max(cand.y)).max(0) as i64;
            let perp = (cc.y - sc.y).abs() as i64;
            (gap, overlap, perp)
        }
        Direction::West => {
            if cc.x >= sc.x {
                return None;
            }
            let gap = (src.x - cand.right()).max(0) as i64;
            let overlap = (src.bottom().min(cand.bottom()) - src.y.max(cand.y)).max(0) as i64;
            let perp = (cc.y - sc.y).abs() as i64;
            (gap, overlap, perp)
        }
        Direction::South => {
            if cc.y <= sc.y {
                return None;
            }
            let gap = (cand.y - src.bottom()).max(0) as i64;
            let overlap = (src.right().min(cand.right()) - src.x.max(cand.x)).max(0) as i64;
            let perp = (cc.x - sc.x).abs() as i64;
            (gap, overlap, perp)
        }
        Direction::North => {
            if cc.y >= sc.y {
                return None;
            }
            let gap = (src.y - cand.bottom()).max(0) as i64;
            let overlap = (src.right().min(cand.right()) - src.x.max(cand.x)).max(0) as i64;
            let perp = (cc.x - sc.x).abs() as i64;
            (gap, overlap, perp)
        }
    };

    // Strongly prefer candidates that share a perpendicular span (adjacent tiles) and have minimal gap.
    let no_overlap_penalty = if perp_overlap > 0 { 0 } else { 100_000 };
    Some(no_overlap_penalty + primary_gap * 100 + perp_dist)
}
