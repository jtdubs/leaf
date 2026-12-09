//! Core invariant verification for `State`.
//!
//! Verifies all 7 core invariants from `docs/tiling-model.md#6-core-invariants-property-tested`.

use std::collections::{HashMap, HashSet};

use crate::id::{NodeId, WindowId, WorkspaceId};
use crate::layout::compute_layout;
use crate::state::State;
use crate::tree::{LeafContent, Node, NodeKind, is_ancestor, is_valid_canonical_slice};
use crate::types::{FocusTarget, SplitAxis};
use crate::window::Window;

impl State {
    /// Verify all 7 core invariants from `docs/tiling-model.md#6-core-invariants-property-tested`.
    pub fn check_invariants(&self) -> Result<(), String> {
        // Invariant 7: Monitor focus.
        match self.focused_monitor {
            Some(mid) => {
                if !self.monitors.contains_key(mid) {
                    return Err(format!(
                        "Invariant 7 violated: focused_monitor {mid:?} not in monitors"
                    ));
                }
            }
            None => {
                if !self.monitors.is_empty() {
                    return Err(
                        "Invariant 7 violated: focused_monitor is None with non-empty monitors"
                            .to_string(),
                    );
                }
            }
        }

        // Invariant 5: Viewport bijection, workspace_order bijection, and last_workspace_by_output validity.
        let mut viewed_workspaces = HashSet::new();
        for (mid, mon) in &self.monitors {
            if !self.workspaces.contains_key(mon.active_workspace) {
                return Err(format!(
                    "Invariant 5 violated: monitor {mid:?} references unknown workspace {:?}",
                    mon.active_workspace
                ));
            }
            if !viewed_workspaces.insert(mon.active_workspace) {
                return Err(format!(
                    "Invariant 5 violated: workspace {:?} displayed on multiple monitors",
                    mon.active_workspace
                ));
            }
        }

        let mut order_set = HashSet::with_capacity(self.workspace_order.len());
        for &ws_id in &self.workspace_order {
            if !self.workspaces.contains_key(ws_id) {
                return Err(format!(
                    "Invariant 5 violated: workspace_order contains unknown workspace {ws_id:?}"
                ));
            }
            if !order_set.insert(ws_id) {
                return Err(format!(
                    "Invariant 5 violated: duplicate workspace {ws_id:?} in workspace_order"
                ));
            }
        }
        if order_set.len() != self.workspaces.len() {
            return Err(format!(
                "Invariant 5 violated: workspace_order len ({}) != workspaces len ({})",
                order_set.len(),
                self.workspaces.len()
            ));
        }

        for (output_name, &ws_id) in &self.last_workspace_by_output {
            if !self.workspaces.contains_key(ws_id) {
                return Err(format!(
                    "Invariant 5 violated: last_workspace_by_output[{output_name:?}] references unknown workspace {ws_id:?}"
                ));
            }
        }

        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum WindowLocation {
            Workspace { ws_id: WorkspaceId, floating: bool },
            Ring,
            Hud,
        }

        // Invariant 1 & 2: Canonical N-ary tree validity and window exclusivity.
        let mut visited_nodes = HashSet::new();
        let mut window_locations: HashMap<WindowId, WindowLocation> = HashMap::new();
        let mut tiled_window_nodes: HashMap<WindowId, NodeId> = HashMap::new();

        for &wid in &self.ring {
            if !self.windows.contains_key(wid) {
                return Err(format!(
                    "Invariant 2 violated: ring references unknown window {wid:?}"
                ));
            }
            if window_locations.insert(wid, WindowLocation::Ring).is_some() {
                return Err(format!(
                    "Invariant 2 violated: duplicate window {wid:?} in ring"
                ));
            }
        }
        if self.ring.is_empty() {
            if self.ring_index != 0 {
                return Err(format!(
                    "Ring invariant violated: ring_index {} non-zero on empty ring",
                    self.ring_index
                ));
            }
            if self.ring_monitor.is_some() {
                return Err(format!(
                    "Ring invariant violated: ring_monitor {:?} set on empty ring",
                    self.ring_monitor
                ));
            }
            if self.ring_focused {
                return Err("Ring invariant violated: ring_focused set on empty ring".to_string());
            }
        } else if self.ring_index >= self.ring.len() {
            return Err(format!(
                "Ring invariant violated: ring_index {} out of bounds (len={})",
                self.ring_index,
                self.ring.len()
            ));
        }
        if let Some(rmid) = self.ring_monitor
            && !self.monitors.contains_key(rmid)
        {
            return Err(format!(
                "Ring invariant violated: ring_monitor {rmid:?} does not exist"
            ));
        }
        if self.ring_focused
            && (self.ring_monitor.is_none() || self.ring_monitor != self.focused_monitor)
        {
            return Err(format!(
                "Ring invariant violated: ring_focused true with ring_monitor={:?}, focused_monitor={:?}",
                self.ring_monitor, self.focused_monitor
            ));
        }

        // HUD membership and integrity invariants.
        for &wid in &self.hud {
            if !self.windows.contains_key(wid) {
                return Err(format!(
                    "Invariant 2 violated: hud references unknown window {wid:?}"
                ));
            }
            if window_locations.insert(wid, WindowLocation::Hud).is_some() {
                return Err(format!(
                    "Invariant 2 violated: window {wid:?} appears in hud and another collection (or duplicate in hud)"
                ));
            }
        }
        if self.hud.is_empty() {
            if self.hud_visible {
                return Err("HUD invariant violated: hud_visible true on empty hud".to_string());
            }
            if self.hud_focused.is_some() {
                return Err(format!(
                    "HUD invariant violated: hud_focused {:?} set on empty hud",
                    self.hud_focused
                ));
            }
        }
        if self.ring_focused && self.hud_focused.is_some() {
            return Err(format!(
                "HUD invariant violated: both ring_focused and hud_focused ({:?}) are set",
                self.hud_focused
            ));
        }
        if let Some(hwid) = self.hud_focused {
            if !self.hud_visible {
                return Err(format!(
                    "HUD invariant violated: hud_focused {hwid:?} set while hud_visible is false"
                ));
            }
            if !self.hud.contains(&hwid) {
                return Err(format!(
                    "HUD invariant violated: hud_focused {hwid:?} is not in hud"
                ));
            }
            if self.focused_monitor.is_none()
                || self.effective_hud_monitor(hwid) != self.focused_monitor
            {
                return Err(format!(
                    "HUD invariant violated: hud_focused {hwid:?} effective_hud_monitor={:?} != focused_monitor={:?}",
                    self.effective_hud_monitor(hwid),
                    self.focused_monitor
                ));
            }
        }

        for (ws_id, ws) in &self.workspaces {
            if let Some(root) = ws.root {
                let mut stack: Vec<(NodeId, Option<NodeId>, Option<SplitAxis>)> =
                    vec![(root, None, None)];
                while let Some((nid, expected_parent, parent_axis)) = stack.pop() {
                    if !visited_nodes.insert(nid) {
                        return Err(format!(
                            "Invariant 1 violated: cycle or shared node {nid:?} in workspace {ws_id:?}"
                        ));
                    }
                    let node = self.nodes.get(nid).ok_or_else(|| {
                        format!(
                            "Invariant 1 violated: dangling node {nid:?} in workspace {ws_id:?}"
                        )
                    })?;
                    if node.parent != expected_parent {
                        return Err(format!(
                            "Invariant 1 violated: node {nid:?} parent {:?} != expected {expected_parent:?}",
                            node.parent
                        ));
                    }
                    match &node.kind {
                        NodeKind::Split { axis, children } => {
                            if children.len() < 2 {
                                return Err(format!(
                                    "Invariant 1 violated: split {nid:?} has {} children (must be >= 2)",
                                    children.len()
                                ));
                            }
                            if parent_axis == Some(*axis) {
                                return Err(format!(
                                    "Invariant 1 violated: split {nid:?} has same axis {axis:?} as parent {expected_parent:?}"
                                ));
                            }
                            for ch in children {
                                if !ch.weight.is_finite() || ch.weight <= 0.0 {
                                    return Err(format!(
                                        "Invariant 1 violated: split {nid:?} child {:?} has invalid weight {}",
                                        ch.node, ch.weight
                                    ));
                                }
                                stack.push((ch.node, Some(nid), Some(*axis)));
                            }
                        }
                        NodeKind::Leaf(LeafContent::Window(wid)) => {
                            if !self.windows.contains_key(*wid) {
                                return Err(format!(
                                    "Invariant 2 violated: leaf {nid:?} references unknown window {wid:?}"
                                ));
                            }
                            if window_locations
                                .insert(
                                    *wid,
                                    WindowLocation::Workspace {
                                        ws_id,
                                        floating: false,
                                    },
                                )
                                .is_some()
                            {
                                return Err(format!(
                                    "Invariant 2 violated: window {wid:?} appears more than once"
                                ));
                            }
                            tiled_window_nodes.insert(*wid, nid);
                        }
                        NodeKind::Leaf(LeafContent::Receptacle) => {}
                    }
                }
            }

            // Floating windows in workspace.
            let mut seen_ws_always_above = false;
            for &wid in &ws.floating {
                let Some(win) = self.windows.get(wid) else {
                    return Err(format!(
                        "Invariant 2 violated: floating list on {ws_id:?} references unknown window {wid:?}"
                    ));
                };
                if win.always_above {
                    seen_ws_always_above = true;
                } else if seen_ws_always_above {
                    return Err(format!(
                        "Invariant 2 violated: ws.floating on {ws_id:?} places non-always_above window {wid:?} after an always_above window"
                    ));
                }
                if window_locations
                    .insert(
                        wid,
                        WindowLocation::Workspace {
                            ws_id,
                            floating: true,
                        },
                    )
                    .is_some()
                {
                    return Err(format!(
                        "Invariant 2 violated: window {wid:?} appears more than once"
                    ));
                }
            }

            // Invariant 5: Referential workspace integrity.
            let non_empty = ws.root.is_some() || !ws.floating.is_empty();
            match ws.focused_target {
                None if non_empty => {
                    return Err(format!(
                        "Invariant 5 violated: workspace {ws_id:?} is non-empty but focused_target is None"
                    ));
                }
                Some(_) if !non_empty => {
                    return Err(format!(
                        "Invariant 5 violated: workspace {ws_id:?} is empty but focused_target is Some"
                    ));
                }
                Some(FocusTarget::TiledNode(nid)) => {
                    let root = ws.root.ok_or_else(|| {
                        format!("Invariant 5 violated: TiledNode focused on {ws_id:?} with no root")
                    })?;
                    if !is_ancestor(&self.nodes, root, nid) {
                        return Err(format!(
                            "Invariant 5 violated: focused TiledNode {nid:?} not reachable from root {root:?}"
                        ));
                    }
                }
                Some(FocusTarget::TiledSlice { parent, start, end }) => {
                    let root = ws.root.ok_or_else(|| {
                        format!(
                            "Invariant 5 violated: TiledSlice focused on {ws_id:?} with no root"
                        )
                    })?;
                    if !is_ancestor(&self.nodes, root, parent)
                        || !is_valid_canonical_slice(&self.nodes, parent, start, end)
                    {
                        return Err(format!(
                            "Invariant 5 violated: focused TiledSlice ({parent:?}, {start}..{end}) invalid on {ws_id:?}"
                        ));
                    }
                }
                Some(FocusTarget::Floating(wid)) if !ws.floating.contains(&wid) => {
                    return Err(format!(
                        "Invariant 5 violated: focused Floating({wid:?}) not in ws.floating"
                    ));
                }
                Some(FocusTarget::Floating(_)) | None => {}
            }

            if let Some(va) = ws.visual_anchor {
                let root = ws.root.ok_or_else(|| {
                    format!("Invariant 5 violated: visual_anchor set on {ws_id:?} with no root")
                })?;
                if !is_ancestor(&self.nodes, root, va.parent) {
                    return Err(format!(
                        "Invariant 5 violated: visual_anchor parent {:?} not reachable from root {root:?}",
                        va.parent
                    ));
                }
                match self.nodes.get(va.parent) {
                    Some(Node {
                        kind: NodeKind::Split { children, .. },
                        ..
                    }) if va.anchor_index < children.len() && va.head_index < children.len() => {}
                    _ => {
                        return Err(format!(
                            "Invariant 5 violated: visual_anchor {va:?} out of bounds on {ws_id:?}"
                        ));
                    }
                }
            }

            if ws.navigation_depth.is_some()
                && (ws.root.is_none()
                    || matches!(ws.focused_target, None | Some(FocusTarget::Floating(_))))
            {
                return Err(format!(
                    "Invariant 5 violated: navigation_depth {:?} set on {ws_id:?} with root={:?}, focused_target={:?}",
                    ws.navigation_depth, ws.root, ws.focused_target
                ));
            }

            if ws.resize_edge.is_some() && ws.focused_target.is_none() {
                return Err(format!(
                    "Invariant 5 violated: resize_edge {:?} set on {ws_id:?} with focused_target None",
                    ws.resize_edge
                ));
            }

            if let Some(fs_wid) = ws.fullscreen {
                match window_locations.get(&fs_wid) {
                    Some(&WindowLocation::Workspace { ws_id: w_ws, .. }) if w_ws == ws_id => {}
                    _ => {
                        return Err(format!(
                            "Invariant 6 violated: fullscreen window {fs_wid:?} does not belong to {ws_id:?}"
                        ));
                    }
                }
            }

            let mut seen_hist = HashSet::new();
            for &wid in &ws.focus_history {
                if !seen_hist.insert(wid) {
                    return Err(format!(
                        "Invariant 6 violated: duplicate window {wid:?} in focus_history of {ws_id:?}"
                    ));
                }
                match window_locations.get(&wid) {
                    Some(&WindowLocation::Workspace { ws_id: w_ws, .. }) if w_ws == ws_id => {}
                    _ => {
                        return Err(format!(
                            "Invariant 6 violated: focus_history window {wid:?} does not belong to {ws_id:?}"
                        ));
                    }
                }
                if !self.windows.get(wid).is_some_and(Window::is_active) {
                    return Err(format!(
                        "Invariant 6 violated: focus_history window {wid:?} on {ws_id:?} is not Active"
                    ));
                }
            }
        }

        // Check persistent mark referential integrity.
        if let Some(mark) = self.mark {
            if !self.workspaces.contains_key(mark.workspace_id) {
                return Err(format!(
                    "Invariant 5 violated: mark references unknown workspace {:?}",
                    mark.workspace_id
                ));
            }
            if !self.target_belongs_to_workspace(mark.workspace_id, mark.target) {
                return Err(format!(
                    "Invariant 5 violated: mark target {:?} invalid on workspace {:?}",
                    mark.target, mark.workspace_id
                ));
            }
        }

        // Check no orphan nodes remain in self.nodes.
        if visited_nodes.len() != self.nodes.len() {
            return Err(format!(
                "Invariant 1 violated: {} orphan node(s) in arena ({} reachable vs {} total)",
                self.nodes.len() - visited_nodes.len(),
                visited_nodes.len(),
                self.nodes.len()
            ));
        }

        // Check every window in self.windows appears in window_locations with matching metadata.
        if window_locations.len() != self.windows.len() {
            return Err(format!(
                "Invariant 2 violated: {} unplaced window(s) in windows map",
                self.windows.len() - window_locations.len()
            ));
        }
        for (wid, win) in &self.windows {
            let loc = *window_locations
                .get(&wid)
                .ok_or_else(|| format!("Invariant 2 violated: window {wid:?} unplaced"))?;
            let in_ring = self.ring.contains(&wid);
            let in_hud = self.hud.contains(&wid);
            if win.workspace.is_none() != (in_ring || in_hud) {
                return Err(format!(
                    "Invariant 2 violated: window {wid:?} workspace.is_none() ({}) != (in_ring={in_ring} || in_hud={in_hud})",
                    win.workspace.is_none()
                ));
            }
            match loc {
                WindowLocation::Workspace {
                    ws_id: loc_ws,
                    floating: loc_float,
                } => {
                    if win.workspace != Some(loc_ws) || win.floating != loc_float {
                        return Err(format!(
                            "Invariant 2 violated: window {wid:?} metadata (ws={:?}, floating={}) disagrees with placement (ws={loc_ws:?}, floating={loc_float})",
                            win.workspace, win.floating
                        ));
                    }
                    if win.hud_output.is_some() {
                        return Err(format!(
                            "Invariant 2 violated: workspace window {wid:?} has non-None hud_output {:?}",
                            win.hud_output
                        ));
                    }
                }
                WindowLocation::Ring => {
                    if win.workspace.is_some() {
                        return Err(format!(
                            "Invariant 2 violated: ring window {wid:?} has non-None workspace {:?}",
                            win.workspace
                        ));
                    }
                    if win.hud_output.is_some() {
                        return Err(format!(
                            "Invariant 2 violated: ring window {wid:?} has non-None hud_output {:?}",
                            win.hud_output
                        ));
                    }
                }
                WindowLocation::Hud => {
                    if win.workspace.is_some() || !win.floating {
                        return Err(format!(
                            "Invariant 2 violated: hud window {wid:?} must have workspace=None and floating=true (got ws={:?}, floating={})",
                            win.workspace, win.floating
                        ));
                    }
                }
            }
        }

        // Urgency invariant: the derived focused window must never be marked urgent.
        if let Some(focused_wid) = self.derived_focused_window()
            && self.windows.get(focused_wid).is_some_and(|w| w.urgent)
        {
            return Err(format!(
                "Urgency invariant violated: derived focused window {focused_wid:?} is marked urgent"
            ));
        }

        // Check O(1) window_nodes reverse index matches every tiled window leaf.
        if self.window_nodes.len() != tiled_window_nodes.len() {
            return Err(format!(
                "Invariant 2 violated: window_nodes len ({}) != tiled window leaves ({})",
                self.window_nodes.len(),
                tiled_window_nodes.len()
            ));
        }
        for (wid, expected_nid) in tiled_window_nodes {
            if self.window_nodes.get(wid).copied() != Some(expected_nid) {
                return Err(format!(
                    "Invariant 2 violated: window_nodes[{wid:?}] = {:?} != expected {expected_nid:?}",
                    self.window_nodes.get(wid).copied()
                ));
            }
        }

        // Invariant 4: Exact partition on every monitored workspace.
        for (mid, mon) in &self.monitors {
            let Some(layout) = compute_layout(self, mid) else {
                continue;
            };
            let workarea = mon.workarea.clamp_min_one();
            if !layout.leaves.is_empty() {
                let mut total_area: i64 = 0;
                for (i, leaf) in layout.leaves.iter().enumerate() {
                    if leaf.content_rect.width < 1 || leaf.content_rect.height < 1 {
                        return Err(format!(
                            "Invariant 4 violated: leaf {:?} has non-positive content_rect {:?}",
                            leaf.node_id, leaf.content_rect
                        ));
                    }
                    // Every raw_rect must be inside workarea.
                    if leaf.raw_rect.x < workarea.x
                        || leaf.raw_rect.y < workarea.y
                        || leaf.raw_rect.right() > workarea.right()
                        || leaf.raw_rect.bottom() > workarea.bottom()
                    {
                        return Err(format!(
                            "Invariant 4 violated: leaf {:?} raw_rect {:?} outside workarea {workarea:?}",
                            leaf.node_id, leaf.raw_rect
                        ));
                    }
                    // Zero pairwise overlap.
                    for other in &layout.leaves[i + 1..] {
                        if leaf.raw_rect.intersects(other.raw_rect) {
                            return Err(format!(
                                "Invariant 4 violated: overlapping raw rects {:?} and {:?}",
                                leaf.raw_rect, other.raw_rect
                            ));
                        }
                    }
                    total_area += leaf.raw_rect.area();
                }
                if total_area != workarea.area() {
                    return Err(format!(
                        "Invariant 4 violated: sum of leaf raw areas ({total_area}) != workarea area ({})",
                        workarea.area()
                    ));
                }
            }
            let mut seen_always_above = false;
            for fl in &layout.floating {
                if fl.content_rect.width < 1 || fl.content_rect.height < 1 {
                    return Err(format!(
                        "Invariant 4 violated: floating window {:?} has non-positive content_rect {:?}",
                        fl.window_id, fl.content_rect
                    ));
                }
                if self.is_in_ring(fl.window_id) || self.is_hud_window(fl.window_id) {
                    continue;
                }
                let is_above = self
                    .windows
                    .get(fl.window_id)
                    .is_some_and(|w| w.always_above);
                if is_above {
                    seen_always_above = true;
                } else if seen_always_above {
                    return Err(format!(
                        "Invariant 4 violated: non-always_above floating window {:?} ordered after always_above window",
                        fl.window_id
                    ));
                }
            }
        }

        Ok(())
    }
}
