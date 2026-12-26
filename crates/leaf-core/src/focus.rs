//! Focus derivation, MRU focus history, directional/hierarchical/layer navigation,
//! contiguous slice selection (`select-extend` / `select-shrink`), and fullscreen auto-exit.

use crate::geometry::Rect;
use crate::id::{MonitorId, NodeId, WindowId, WorkspaceId};
use crate::layout::{WorkspaceLayout, compute_layout};
use crate::state::State;
use crate::tree::{
    LeafContent, Node, NodeKind, TiledTarget, canonicalize_focus_slice, child_index_in_parent,
    collect_leaf_rects, collect_leaves, collect_window_leaves, is_ancestor, is_node_in_target,
    target_rect_in_tree,
};
use crate::types::{Direction, FocusDirection, FocusTarget, LayoutMode, VisualAnchor};

impl State {
    /// Derive the active concrete window for Wayland keyboard focus from the Ring
    /// (when `ring_focused` on `focused_monitor`), the HUD (when `hud_visible` and `hud_focused`
    /// on `focused_monitor`), or `focused_monitor -> active_workspace -> focused_target`.
    /// Returns `None` if no monitor is focused, the workspace is empty, a receptacle is focused,
    /// or the derived window is still `Pending` (has not yet committed its first buffer).
    #[must_use]
    pub fn derived_focused_window(&self) -> Option<WindowId> {
        let mon_id = self.focused_monitor?;
        if self.ring_focused
            && self.ring_monitor == Some(mon_id)
            && let Some(ring_wid) = self.active_ring_window()
        {
            return self.active_window_or_none(ring_wid);
        }
        if self.hud_visible
            && let Some(hud_wid) = self.hud_focused
            && self.is_hud_window(hud_wid)
            && self.effective_hud_monitor(hud_wid) == Some(mon_id)
        {
            return self.active_window_or_none(hud_wid);
        }
        let ws_id = self.monitors.get(mon_id)?.active_workspace;
        self.derived_focused_window_in_workspace(ws_id)
    }

    /// Return the currently focused [`Receptacle`](LeafContent::Receptacle) node on the
    /// focused monitor's active workspace, or `None` if the Ring/HUD has focus or the active
    /// workspace's `focused_target` is not a receptacle leaf.
    #[must_use]
    pub fn focused_receptacle(&self) -> Option<NodeId> {
        let mon_id = self.focused_monitor?;
        if self.ring_focused && self.ring_monitor == Some(mon_id) {
            return None;
        }
        if self.hud_visible
            && let Some(hud_wid) = self.hud_focused
            && self.is_hud_window(hud_wid)
            && self.effective_hud_monitor(hud_wid) == Some(mon_id)
        {
            return None;
        }
        let ws_id = self.monitors.get(mon_id)?.active_workspace;
        let FocusTarget::TiledNode(nid) = self.workspaces.get(ws_id)?.focused_target? else {
            return None;
        };
        self.nodes
            .get(nid)
            .is_some_and(Node::is_receptacle)
            .then_some(nid)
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
                    if let Some(wnid) = self.window_node(wid)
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
            if let Some(wnid) = self.window_node(wid)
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
        collect_window_leaves(&self.nodes, root)
            .into_iter()
            .find_map(|(_, wid)| self.active_window_or_none(wid))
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
    /// raising floating z-order if floating, clearing stale modal state, and enforcing fullscreen
    /// auto-exit. Returns `false` if focus, z-order, fullscreen, history, and modal state are
    /// already unchanged.
    pub(crate) fn focus_window_in_workspace(&mut self, ws_id: WorkspaceId, wid: WindowId) -> bool {
        let Some(win) = self.windows.get(wid) else {
            return false;
        };
        if win.workspace != Some(ws_id) {
            return false;
        }
        let is_floating = win.floating;
        let is_active = win.is_active();

        let new_target = if is_floating {
            FocusTarget::Floating(wid)
        } else {
            let Some(nid) = self.window_node(wid) else {
                return false;
            };
            FocusTarget::TiledNode(nid)
        };

        let Some(ws) = self.workspaces.get(ws_id) else {
            return false;
        };
        let target_changed = ws.focused_target != Some(new_target);
        let z_order_changed = is_floating && {
            let is_above = self.windows.get(wid).is_some_and(|w| w.always_above);
            let top_of_partition = ws
                .floating
                .iter()
                .rev()
                .find(|&&id| {
                    self.windows
                        .get(id)
                        .is_some_and(|w| w.always_above == is_above)
                })
                .copied();
            top_of_partition != Some(wid)
        };
        let history_changed = is_active && ws.focus_history.last().copied() != Some(wid);
        let modal_changed =
            ws.navigation_depth.is_some() || ws.visual_anchor.is_some() || ws.resize_edge.is_some();
        let fullscreen_before = ws.fullscreen;

        if z_order_changed && let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.floating.retain(|&id| id != wid);
            ws.floating.push(wid);
        }
        if z_order_changed {
            self.partition_floating_by_above(ws_id);
        }

        if is_active {
            self.maybe_exit_fullscreen_for_focus(ws_id, wid);
            if history_changed {
                self.push_focus_history(ws_id, wid);
            }
        }

        let fullscreen_changed =
            self.workspaces.get(ws_id).and_then(|ws| ws.fullscreen) != fullscreen_before;

        if target_changed
            || modal_changed
            || z_order_changed
            || history_changed
            || fullscreen_changed
        {
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.focused_target = Some(new_target);
                ws.navigation_depth = None;
                ws.visual_anchor = None;
                ws.resize_edge = None;
            }
            true
        } else {
            false
        }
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
                if !self
                    .target_belongs_to_workspace(ws_id, TiledTarget::Slice { parent, start, end })
                {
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

    /// Returns `true` if `ws_id`'s `focused_target` is missing on a non-empty workspace
    /// or no longer validly belongs to `ws_id`.
    pub(crate) fn needs_focus_repair(&self, ws_id: WorkspaceId) -> bool {
        self.workspaces.get(ws_id).is_some_and(|ws| {
            let non_empty = ws.root.is_some() || !ws.floating.is_empty();
            match ws.focused_target {
                None => non_empty,
                Some(FocusTarget::TiledNode(nid)) => !self.node_belongs_to_workspace(ws_id, nid),
                Some(FocusTarget::TiledSlice { parent, start, end }) => !self
                    .target_belongs_to_workspace(ws_id, TiledTarget::Slice { parent, start, end }),
                Some(FocusTarget::Floating(wid)) => !ws.floating.contains(&wid),
            }
        })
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
                && win.workspace == Some(ws_id)
            {
                if win.floating {
                    if ws.floating.contains(&wid) {
                        chosen = Some(FocusTarget::Floating(wid));
                        break;
                    }
                } else if let Some(nid) = self.window_node(wid)
                    && ws.root.is_some_and(|r| is_ancestor(&self.nodes, r, nid))
                {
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
            if matches!(chosen, None | Some(FocusTarget::Floating(_))) {
                ws.navigation_depth = None;
                ws.visual_anchor = None;
            }
            if chosen.is_none() {
                ws.resize_edge = None;
            }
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
                    let depth = self.node_depth(parent_id);
                    if self.set_focus_target(ws_id, FocusTarget::TiledNode(parent_id)) {
                        if let Some(ws) = self.workspaces.get_mut(ws_id) {
                            ws.navigation_depth = Some(depth);
                            ws.visual_anchor = None;
                        }
                        true
                    } else {
                        false
                    }
                }
                Some(FocusTarget::TiledSlice { parent, .. }) => {
                    let depth = self.node_depth(parent);
                    if self.set_focus_target(ws_id, FocusTarget::TiledNode(parent)) {
                        if let Some(ws) = self.workspaces.get_mut(ws_id) {
                            ws.navigation_depth = Some(depth);
                            ws.visual_anchor = None;
                        }
                        true
                    } else {
                        false
                    }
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
                    let next_depth = self
                        .nodes
                        .get(chosen)
                        .is_some_and(Node::is_split)
                        .then(|| self.node_depth(chosen));
                    if self.set_focus_target(ws_id, FocusTarget::TiledNode(chosen)) {
                        if let Some(ws) = self.workspaces.get_mut(ws_id) {
                            ws.navigation_depth = next_depth;
                            ws.visual_anchor = None;
                        }
                        true
                    } else {
                        false
                    }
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
                    let next_depth = self
                        .nodes
                        .get(chosen)
                        .is_some_and(Node::is_split)
                        .then(|| self.node_depth(chosen));
                    if self.set_focus_target(ws_id, FocusTarget::TiledNode(chosen)) {
                        if let Some(ws) = self.workspaces.get_mut(ws_id) {
                            ws.navigation_depth = next_depth;
                            ws.visual_anchor = None;
                        }
                        true
                    } else {
                        false
                    }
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
        _parent_id: NodeId,
        child_ids: &[NodeId],
    ) -> Option<NodeId> {
        let ws = self.workspaces.get(ws_id)?;
        for &wid in ws.focus_history.iter().rev() {
            if let Some(wnid) = self.window_node(wid) {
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
        let target_nid = ws
            .focus_history
            .iter()
            .rev()
            .find_map(|&wid| {
                self.window_node(wid)
                    .filter(|&nid| is_ancestor(&self.nodes, root, nid))
            })
            .unwrap_or(root);
        if self.set_focus_target(ws_id, FocusTarget::TiledNode(target_nid)) {
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.navigation_depth = None;
                ws.visual_anchor = None;
                ws.resize_edge = None;
            }
            true
        } else {
            false
        }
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
                let anchor = if self.nodes.get(cur_nid).is_some_and(Node::is_split) {
                    self.derived_window_for_node(ws_id, cur_nid)
                        .and_then(|wid| self.window_node(wid))
                } else {
                    Some(cur_nid)
                };
                self.focus_cycle_tiled(ws_id, anchor, forward)
            }
            Some(FocusTarget::TiledSlice { parent, start, end }) => {
                let anchor = self
                    .derived_window_for_slice(ws_id, parent, start, end)
                    .and_then(|wid| self.window_node(wid));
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
        if self.set_focus_target(ws_id, FocusTarget::TiledNode(next_nid)) {
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.navigation_depth = None;
                ws.visual_anchor = None;
                ws.resize_edge = None;
            }
            true
        } else {
            false
        }
    }

    /// Depth of `nid` from its workspace root (`root` has depth `0`).
    #[must_use]
    pub fn node_depth(&self, nid: NodeId) -> usize {
        let mut depth = 0;
        let mut cur = self.nodes.get(nid).and_then(|n| n.parent);
        while let Some(pid) = cur {
            depth += 1;
            cur = self.nodes.get(pid).and_then(|n| n.parent);
        }
        depth
    }

    fn focus_cardinal(&mut self, ws_id: WorkspaceId, dir: Direction) -> bool {
        let Some(ws) = self.workspaces.get(ws_id) else {
            return false;
        };
        let is_monocle = ws.layout == LayoutMode::Monocle;
        let target_depth = ws.navigation_depth;
        let focused = ws.focused_target;

        if is_monocle
            && matches!(
                focused,
                Some(FocusTarget::TiledNode(_) | FocusTarget::TiledSlice { .. })
            )
        {
            return self
                .config
                .monocle_cycle_axis
                .cycle_forward(dir)
                .is_some_and(|forward| self.focus_cycle(ws_id, forward));
        }

        if let Some(depth) = target_depth
            && let Some(target @ (FocusTarget::TiledNode(_) | FocusTarget::TiledSlice { .. })) =
                focused
        {
            return self.focus_cardinal_elevated(ws_id, target, dir, depth);
        }

        match focused {
            Some(FocusTarget::TiledNode(cur_nid)) => {
                let Some(target_nid) =
                    self.find_tiled_neighbor_for_target(ws_id, TiledTarget::Node(cur_nid), dir)
                else {
                    return false;
                };
                self.set_focus_target(ws_id, FocusTarget::TiledNode(target_nid))
            }
            Some(FocusTarget::TiledSlice { parent, start, end }) => {
                let Some(target_nid) = self.find_tiled_neighbor_for_target(
                    ws_id,
                    TiledTarget::Slice { parent, start, end },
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

    /// Symmetric elevated tree navigation preserving `target_depth`.
    /// Steps to the adjacent sibling along `dir.split_axis()` (walking up to the nearest
    /// matching-axis ancestor if needed), then descends via MRU `focus_history` to
    /// `min(target_depth, leaf_depth)`.
    fn focus_cardinal_elevated(
        &mut self,
        ws_id: WorkspaceId,
        current: FocusTarget,
        dir: Direction,
        target_depth: usize,
    ) -> bool {
        let desired_axis = dir.split_axis();
        let toward_start = dir.is_first_child();

        let mut sibling: Option<NodeId> = None;
        let mut child: NodeId;
        let mut cur_parent: Option<NodeId>;

        match current {
            FocusTarget::TiledSlice { parent, start, end } => {
                if let Some(Node {
                    kind: NodeKind::Split { axis, children },
                    ..
                }) = self.nodes.get(parent)
                    && *axis == desired_axis
                {
                    if toward_start && start > 0 {
                        sibling = Some(children[start - 1].node);
                    } else if !toward_start && end < children.len() {
                        sibling = Some(children[end].node);
                    }
                }
                child = parent;
                cur_parent = self.nodes.get(parent).and_then(|n| n.parent);
            }
            FocusTarget::TiledNode(nid) => {
                child = nid;
                cur_parent = self.nodes.get(nid).and_then(|n| n.parent);
            }
            FocusTarget::Floating(_) => return false,
        }

        if sibling.is_none() {
            while let Some(pid) = cur_parent {
                if let Some(Node {
                    parent,
                    kind: NodeKind::Split { axis, children },
                }) = self.nodes.get(pid)
                {
                    if *axis == desired_axis
                        && let Some(idx) = child_index_in_parent(&self.nodes, pid, child)
                    {
                        if toward_start && idx > 0 {
                            sibling = Some(children[idx - 1].node);
                            break;
                        }
                        if !toward_start && idx + 1 < children.len() {
                            sibling = Some(children[idx + 1].node);
                            break;
                        }
                    }
                    child = pid;
                    cur_parent = *parent;
                } else {
                    break;
                }
            }
        }

        let Some(mut next_nid) = sibling else {
            return false;
        };

        // Descend toward target_depth along MRU history (stopping at leaves).
        while self.node_depth(next_nid) < target_depth {
            let Some(Node {
                kind: NodeKind::Split { children, .. },
                ..
            }) = self.nodes.get(next_nid)
            else {
                break;
            };
            let child_ids: Vec<NodeId> = children.iter().map(|ch| ch.node).collect();
            if child_ids.is_empty() {
                break;
            }
            next_nid = self
                .mru_child_in_slice(ws_id, next_nid, &child_ids)
                .unwrap_or(child_ids[0]);
        }

        if self.set_focus_target(ws_id, FocusTarget::TiledNode(next_nid)) {
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.navigation_depth = Some(target_depth);
                ws.visual_anchor = None;
            }
            true
        } else {
            false
        }
    }

    /// Collapse an elevated `Split` or `TiledSlice` selection back to its MRU leaf window
    /// (or leftmost leaf if receptacle-only), clearing `navigation_depth`, `visual_anchor`,
    /// and `resize_edge`. Preserves `self.mark`.
    pub(crate) fn collapse_to_leaf(&mut self, ws_id: WorkspaceId) -> bool {
        let Some(ws) = self.workspaces.get(ws_id) else {
            return false;
        };
        let had_mode_state =
            ws.navigation_depth.is_some() || ws.visual_anchor.is_some() || ws.resize_edge.is_some();
        let current = ws.focused_target;

        if let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.navigation_depth = None;
            ws.visual_anchor = None;
            ws.resize_edge = None;
        }

        let collapsed_leaf = match current {
            Some(FocusTarget::TiledNode(nid))
                if self.nodes.get(nid).is_some_and(Node::is_split) =>
            {
                self.derived_window_for_node(ws_id, nid)
                    .and_then(|wid| self.window_node(wid))
                    .or_else(|| collect_leaves(&self.nodes, nid).into_iter().next())
            }
            Some(FocusTarget::TiledSlice { parent, start, end }) => self
                .derived_window_for_slice(ws_id, parent, start, end)
                .and_then(|wid| self.window_node(wid))
                .or_else(|| {
                    let Node {
                        kind: NodeKind::Split { children, .. },
                        ..
                    } = self.nodes.get(parent)?
                    else {
                        return None;
                    };
                    let first = children.get(start)?.node;
                    collect_leaves(&self.nodes, first).into_iter().next()
                }),
            _ => None,
        };

        if let Some(leaf_nid) = collapsed_leaf {
            self.set_focus_target(ws_id, FocusTarget::TiledNode(leaf_nid));
            true
        } else {
            had_mode_state
        }
    }

    /// Jump to the most recently focused *other* window in `ws.focus_history` (`Tab`).
    pub(crate) fn focus_mru(&mut self, ws_id: WorkspaceId) -> bool {
        let cur_wid = self.derived_focused_window_in_workspace(ws_id);
        let candidate = self.workspaces.get(ws_id).and_then(|ws| {
            ws.focus_history
                .iter()
                .rev()
                .copied()
                .find(|&wid| Some(wid) != cur_wid && self.windows.contains_key(wid))
        });
        let Some(target_wid) = candidate else {
            return false;
        };
        if self.focus_window_in_workspace(ws_id, target_wid) {
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.navigation_depth = None;
                ws.visual_anchor = None;
            }
            true
        } else {
            false
        }
    }

    /// Anchor Visual slice selection at the current tiled selection (`v`).
    pub(crate) fn visual_start(&mut self, ws_id: WorkspaceId) -> bool {
        let current = self.workspaces.get(ws_id).and_then(|ws| ws.focused_target);
        let anchor = match current {
            Some(FocusTarget::TiledNode(nid)) => {
                let Some(parent) = self.nodes.get(nid).and_then(|n| n.parent) else {
                    return false;
                };
                let Some(idx) = child_index_in_parent(&self.nodes, parent, nid) else {
                    return false;
                };
                VisualAnchor {
                    parent,
                    anchor_index: idx,
                    head_index: idx,
                }
            }
            Some(FocusTarget::TiledSlice { parent, start, end }) if start < end => VisualAnchor {
                parent,
                anchor_index: start,
                head_index: end - 1,
            },
            _ => return false,
        };
        if let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.visual_anchor = Some(anchor);
            return true;
        }
        false
    }

    /// Extend or contract Visual slice selection strictly along `parent.axis`.
    /// Moving orthogonal to `parent.axis` is a clean no-op so every state is representable.
    pub(crate) fn visual_move(&mut self, ws_id: WorkspaceId, dir: Direction) -> bool {
        let Some(anchor) = self.workspaces.get(ws_id).and_then(|ws| ws.visual_anchor) else {
            return false;
        };
        let Some(Node {
            kind: NodeKind::Split { axis, children },
            ..
        }) = self.nodes.get(anchor.parent)
        else {
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.visual_anchor = None;
            }
            return false;
        };
        if *axis != dir.split_axis() {
            return false;
        }
        let next_head = if dir.is_first_child() {
            let Some(h) = anchor.head_index.checked_sub(1) else {
                return false;
            };
            h
        } else {
            if anchor.head_index + 1 >= children.len() {
                return false;
            }
            anchor.head_index + 1
        };
        let start = anchor.anchor_index.min(next_head);
        let end = anchor.anchor_index.max(next_head) + 1;
        let Some(target) = canonicalize_focus_slice(&self.nodes, anchor.parent, start, end) else {
            return false;
        };
        if let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.visual_anchor = Some(VisualAnchor {
                parent: anchor.parent,
                anchor_index: anchor.anchor_index,
                head_index: next_head,
            });
        }
        self.set_focus_target(ws_id, target)
    }

    /// Exit Visual slice mode (clears anchor while preserving current selection).
    pub(crate) fn visual_exit(&mut self, ws_id: WorkspaceId) -> bool {
        if let Some(ws) = self.workspaces.get_mut(ws_id)
            && ws.visual_anchor.is_some()
        {
            ws.visual_anchor = None;
            return true;
        }
        false
    }

    /// Compute the minimal covering `FocusTarget` (`TiledNode` or canonical `TiledSlice`)
    /// for all tiled leaves on `monitor_id` whose `raw_rect` intersects `rect`.
    #[must_use]
    pub fn select_marquee(&self, monitor_id: MonitorId, rect: Rect) -> Option<FocusTarget> {
        let layout = compute_layout(self, monitor_id)?;
        self.select_marquee_in_layout(&layout, rect)
    }

    /// Compute the minimal covering `FocusTarget` (`TiledNode` or canonical `TiledSlice`)
    /// for all tiled leaves in a precomputed `layout` whose `raw_rect` intersects `rect`.
    #[must_use]
    pub fn select_marquee_in_layout(
        &self,
        layout: &WorkspaceLayout,
        rect: Rect,
    ) -> Option<FocusTarget> {
        let hit_leaves: Vec<NodeId> = layout
            .leaves
            .iter()
            .filter(|leaf| leaf.raw_rect.intersects(rect))
            .map(|leaf| leaf.node_id)
            .collect();

        if hit_leaves.is_empty() {
            return None;
        }
        if hit_leaves.len() == 1 {
            return Some(FocusTarget::TiledNode(hit_leaves[0]));
        }

        // Build root-to-leaf ancestor paths for every intersected leaf.
        let paths: Vec<Vec<NodeId>> = hit_leaves
            .iter()
            .map(|&leaf| {
                let mut p = Vec::new();
                let mut cur = Some(leaf);
                while let Some(nid) = cur {
                    p.push(nid);
                    cur = self.nodes.get(nid).and_then(|n| n.parent);
                }
                p.reverse();
                p
            })
            .collect();

        let min_len = paths.iter().map(Vec::len).min().unwrap_or(0);
        if min_len == 0 {
            return None;
        }

        // Longest common prefix gives the lowest common ancestor (LCA).
        let mut lca_idx = 0;
        while lca_idx + 1 < min_len {
            let candidate = paths[0][lca_idx + 1];
            if paths.iter().all(|p| p[lca_idx + 1] == candidate) {
                lca_idx += 1;
            } else {
                break;
            }
        }
        let lca = paths[0][lca_idx];

        // Collect child indices of each leaf's branch directly under `lca`.
        let mut min_child = usize::MAX;
        let mut max_child = 0usize;
        for path in &paths {
            let Some(&branch_child) = path.get(lca_idx + 1) else {
                return Some(FocusTarget::TiledNode(lca));
            };
            let idx = child_index_in_parent(&self.nodes, lca, branch_child)?;
            min_child = min_child.min(idx);
            max_child = max_child.max(idx);
        }

        canonicalize_focus_slice(&self.nodes, lca, min_child, max_child + 1)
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
        self.find_tiled_neighbor_for_target(ws_id, TiledTarget::Node(source_nid), dir)
    }

    /// Find the nearest tiled leaf in `dir` strictly outside `source` (node or slice).
    #[must_use]
    pub fn find_tiled_neighbor_for_target(
        &self,
        ws_id: WorkspaceId,
        source: TiledTarget,
        dir: Direction,
    ) -> Option<NodeId> {
        let ws = self.workspaces.get(ws_id)?;
        let root = ws.root?;
        let workarea = self
            .monitor_for_workspace(ws_id)
            .and_then(|mid| self.monitors.get(mid))
            .map_or(Rect::new(0, 0, 1920, 1080), |m| m.workarea);

        let src_rect = target_rect_in_tree(&self.nodes, root, workarea, source)?;
        let leaf_rects = collect_leaf_rects(&self.nodes, root, workarea);

        let mut best: Option<((bool, i64, i64), usize, NodeId)> = None;
        for (cand_nid, cand_rect) in leaf_rects {
            // Exclude any leaf inside source's subtree / slice.
            if is_node_in_target(&self.nodes, source, cand_nid) {
                continue;
            }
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
        let mut best: Option<((bool, i64, i64), usize, WindowId)> = None;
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
///
/// The returned tuple `(no_perp_overlap, primary_gap, perp_dist)` is compared
/// lexicographically so candidates sharing a perpendicular span strictly outrank
/// non-overlapping candidates at any resolution (including 4K+ monitors).
fn directional_distance(src: Rect, cand: Rect, dir: Direction) -> Option<(bool, i64, i64)> {
    let sc = src.center();
    let cc = cand.center();
    let sx = i64::from(src.x);
    let sy = i64::from(src.y);
    let sr = i64::from(src.right());
    let sb = i64::from(src.bottom());
    let cx = i64::from(cand.x);
    let cy = i64::from(cand.y);
    let cr = i64::from(cand.right());
    let cb = i64::from(cand.bottom());
    let scx = i64::from(sc.x);
    let scy = i64::from(sc.y);
    let ccx = i64::from(cc.x);
    let ccy = i64::from(cc.y);

    let (primary_gap, perp_overlap, perp_dist) = match dir {
        Direction::East => {
            if ccx <= scx {
                return None;
            }
            let gap = (cx - sr).max(0);
            let overlap = (sb.min(cb) - sy.max(cy)).max(0);
            let perp = (ccy - scy).abs();
            (gap, overlap, perp)
        }
        Direction::West => {
            if ccx >= scx {
                return None;
            }
            let gap = (sx - cr).max(0);
            let overlap = (sb.min(cb) - sy.max(cy)).max(0);
            let perp = (ccy - scy).abs();
            (gap, overlap, perp)
        }
        Direction::South => {
            if ccy <= scy {
                return None;
            }
            let gap = (cy - sb).max(0);
            let overlap = (sr.min(cr) - sx.max(cx)).max(0);
            let perp = (ccx - scx).abs();
            (gap, overlap, perp)
        }
        Direction::North => {
            if ccy >= scy {
                return None;
            }
            let gap = (sy - cb).max(0);
            let overlap = (sr.min(cr) - sx.max(cx)).max(0);
            let perp = (ccx - scx).abs();
            (gap, overlap, perp)
        }
    };

    Some((perp_overlap == 0, primary_gap, perp_dist))
}
