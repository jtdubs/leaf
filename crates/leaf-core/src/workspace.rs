//! Global workspace pool, viewport switching/swapping, ad-hoc GC, and cross-workspace moves.

use serde::{Deserialize, Serialize};

use crate::id::{MonitorId, NodeId, WindowId, WorkspaceId};
use crate::state::State;
use crate::tree::{Preselect, PreselectTarget};
use crate::types::{Direction, FocusTarget, LayoutMode, LayoutSelection, VisualAnchor};

/// A workspace in the global pool, independent of any specific monitor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: WorkspaceId,
    pub name: String,
    /// Numbered or explicitly configured workspaces persist even when empty and unviewed.
    /// Ad-hoc named workspaces are pruned when switched away while empty.
    pub persistent: bool,
    pub preferred_output: Option<String>,
    pub root: Option<NodeId>,
    /// Z-ordered floating windows (top-most last).
    pub floating: Vec<WindowId>,
    pub layout: LayoutMode,
    pub fullscreen: Option<WindowId>,
    pub preselect: Option<(PreselectTarget, Preselect)>,
    pub focused_target: Option<FocusTarget>,
    /// Sticky target depth for symmetric elevated tree navigation (`None` at leaf level).
    pub navigation_depth: Option<usize>,
    /// Active visual-mode anchor constraining slice extension to `parent.axis`.
    pub visual_anchor: Option<VisualAnchor>,
    /// Active edge grabbed while in Resize mode.
    pub resize_edge: Option<Direction>,
    /// Workspace-scoped MRU list of concrete windows (most recent last, deduplicated).
    pub focus_history: Vec<WindowId>,
}

impl Workspace {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.root.is_none() && self.floating.is_empty()
    }
}

impl State {
    /// Look up a workspace by name.
    #[must_use]
    pub fn workspace_by_name(&self, name: &str) -> Option<WorkspaceId> {
        self.workspaces
            .iter()
            .find_map(|(id, ws)| (ws.name == name).then_some(id))
    }

    /// Create a new workspace in the global pool.
    pub(crate) fn create_workspace(
        &mut self,
        name: String,
        persistent: bool,
        preferred_output: Option<String>,
    ) -> WorkspaceId {
        let is_numbered = name.parse::<u32>().is_ok();
        let ws_id = self.workspaces.insert_with_key(|id| Workspace {
            id,
            name,
            persistent: persistent || is_numbered,
            preferred_output,
            root: None,
            floating: Vec::new(),
            layout: LayoutMode::Tiled,
            fullscreen: None,
            preselect: None,
            focused_target: None,
            navigation_depth: None,
            visual_anchor: None,
            resize_edge: None,
            focus_history: Vec::new(),
        });
        self.workspace_order.push(ws_id);
        ws_id
    }

    /// Look up a workspace by name, creating it on demand if it does not yet exist.
    pub(crate) fn get_or_create_workspace(&mut self, name: &str) -> WorkspaceId {
        if let Some(id) = self.workspace_by_name(name) {
            return id;
        }
        self.create_workspace(name.to_string(), false, None)
    }

    /// Returns the active workspace of `focused_monitor`, or the fallback lowest-numbered
    /// workspace when no monitors are connected.
    #[must_use]
    pub fn active_or_fallback_workspace(&self) -> WorkspaceId {
        if let Some(mid) = self.focused_monitor
            && let Some(mon) = self.monitors.get(mid)
        {
            return mon.active_workspace;
        }

        // 0-monitor fallback: lowest-numbered workspace, else first workspace in order.
        let mut numbered: Vec<(u32, WorkspaceId)> = self
            .workspaces
            .iter()
            .filter_map(|(id, ws)| ws.name.parse::<u32>().ok().map(|n| (n, id)))
            .collect();
        numbered.sort_by_key(|&(n, _)| n);
        if let Some((_, id)) = numbered.first() {
            return *id;
        }
        self.workspace_order
            .first()
            .copied()
            .expect("at least one workspace always exists")
    }

    /// Switch `focused_monitor` to display workspace `name`, swapping if another monitor
    /// currently displays it (maintaining viewport bijection), and pruning empty unviewed
    /// ad-hoc workspaces on switch-away.
    pub(crate) fn focus_workspace_by_name(
        &mut self,
        name: &str,
    ) -> Option<(WorkspaceId, bool, Option<MonitorId>)> {
        let _ = self.focused_monitor?;
        let target_ws = self.get_or_create_workspace(name);
        self.focus_workspace_by_id(target_ws)
    }

    /// Cycle `focused_monitor` to the next (`forward = true`) or previous (`forward = false`)
    /// workspace in `workspace_order`, wrapping around at the ends.
    pub(crate) fn focus_workspace_cycle(
        &mut self,
        forward: bool,
    ) -> Option<(WorkspaceId, bool, Option<MonitorId>)> {
        let mon_id = self.focused_monitor?;
        let len = self.workspace_order.len();
        if len <= 1 {
            return None;
        }
        let cur_ws = self.monitors.get(mon_id)?.active_workspace;
        let idx = self.workspace_order.iter().position(|&id| id == cur_ws)?;
        let next_idx = if forward {
            (idx + 1) % len
        } else {
            (idx + len - 1) % len
        };
        let target_ws = self.workspace_order[next_idx];
        self.focus_workspace_by_id(target_ws)
    }

    /// Switch `focused_monitor` to display `target_ws`, swapping if another monitor currently
    /// displays it (maintaining viewport bijection), and pruning empty unviewed ad-hoc
    /// workspaces on switch-away.
    ///
    /// Returns `Some((target_ws, changed, swapped_monitor))`.
    pub(crate) fn focus_workspace_by_id(
        &mut self,
        target_ws: WorkspaceId,
    ) -> Option<(WorkspaceId, bool, Option<MonitorId>)> {
        let mon_id = self.focused_monitor?;
        let cur_ws = self.monitors.get(mon_id)?.active_workspace;

        if target_ws == cur_ws {
            return Some((target_ws, false, None));
        }

        if let Some(other_mon) = self.monitor_for_workspace(target_ws) {
            // Swap workspaces between focused_monitor and other_mon.
            if let Some(m) = self.monitors.get_mut(mon_id) {
                m.active_workspace = target_ws;
            }
            if let Some(m) = self.monitors.get_mut(other_mon) {
                m.active_workspace = cur_ws;
            }
            Some((target_ws, true, Some(other_mon)))
        } else {
            if let Some(m) = self.monitors.get_mut(mon_id) {
                m.active_workspace = target_ws;
            }
            self.gc_workspace_if_eligible(cur_ws);
            Some((target_ws, true, None))
        }
    }

    /// Prune an ad-hoc workspace if it is non-persistent, unviewed, and completely empty.
    pub(crate) fn gc_workspace_if_eligible(&mut self, ws_id: WorkspaceId) {
        if self.workspaces.len() <= 1 || self.is_workspace_viewed(ws_id) {
            return;
        }
        let should_remove = self
            .workspaces
            .get(ws_id)
            .is_some_and(|ws| !ws.persistent && ws.is_empty());
        if should_remove {
            self.workspaces.remove(ws_id);
            self.workspace_order.retain(|&id| id != ws_id);
            self.last_workspace_by_output.retain(|_, &mut v| v != ws_id);
            if self.mark.is_some_and(|m| m.workspace_id == ws_id) {
                self.mark = None;
            }
        }
    }

    /// Set or toggle layout mode on `ws_id`. Returns `true` if the mode changed.
    pub(crate) fn set_workspace_layout(
        &mut self,
        ws_id: WorkspaceId,
        selection: LayoutSelection,
    ) -> bool {
        let Some(ws) = self.workspaces.get_mut(ws_id) else {
            return false;
        };
        let next = match selection {
            LayoutSelection::Tiled => LayoutMode::Tiled,
            LayoutSelection::Monocle => LayoutMode::Monocle,
            LayoutSelection::Toggle => match ws.layout {
                LayoutMode::Tiled => LayoutMode::Monocle,
                LayoutMode::Monocle => LayoutMode::Tiled,
            },
        };
        if ws.layout == next {
            return false;
        }
        ws.layout = next;
        true
    }

    /// Move `win_id` from its current workspace to `target_ws_name` (detaching cleanly from
    /// source tree/floating list, clearing source fullscreen if needed, and inserting into target).
    pub(crate) fn move_window_to_workspace(
        &mut self,
        win_id: WindowId,
        target_ws_name: &str,
    ) -> Option<(WorkspaceId, WorkspaceId)> {
        let (src_ws, is_floating, is_active) = {
            let win = self.windows.get(win_id)?;
            (win.workspace?, win.floating, win.is_active())
        };
        let dst_ws = self.get_or_create_workspace(target_ws_name);
        if src_ws == dst_ws {
            return None;
        }

        // Detach from source workspace.
        if is_floating {
            self.detach_floating_window(src_ws, win_id);
        } else if let Some(nid) = self.window_node(win_id) {
            self.remove_tiled_leaf(src_ws, nid);
        }

        // Update window's workspace pointer.
        if let Some(win) = self.windows.get_mut(win_id) {
            win.workspace = Some(dst_ws);
        }

        // Insert into destination workspace.
        if is_floating {
            if let Some(ws) = self.workspaces.get_mut(dst_ws) {
                ws.floating.push(win_id);
                if ws.focused_target.is_none() {
                    ws.focused_target = Some(FocusTarget::Floating(win_id));
                }
            }
            self.partition_floating_by_above(dst_ws);
            if is_active {
                self.push_focus_history(dst_ws, win_id);
            }
        } else {
            let new_nid = self.insert_window_into_tree(dst_ws, win_id, None);
            if let Some(ws) = self.workspaces.get_mut(dst_ws)
                && ws.focused_target.is_none()
            {
                ws.focused_target = Some(FocusTarget::TiledNode(new_nid));
            }
            if is_active {
                self.push_focus_history(dst_ws, win_id);
            }
        }

        self.gc_workspace_if_eligible(src_ws);
        Some((src_ws, dst_ws))
    }

    /// Detach a floating window from `ws_id`, repairing `fullscreen`, `focus_history`, and `focused_target`.
    pub(crate) fn detach_floating_window(&mut self, ws_id: WorkspaceId, win_id: WindowId) -> bool {
        let Some(ws) = self.workspaces.get_mut(ws_id) else {
            return false;
        };
        let before = ws.floating.len();
        ws.floating.retain(|&id| id != win_id);
        if ws.floating.len() == before {
            return false;
        }
        ws.focus_history.retain(|&id| id != win_id);
        if ws.fullscreen == Some(win_id) {
            ws.fullscreen = None;
        }
        let needs_repair = ws.focused_target == Some(FocusTarget::Floating(win_id));
        if needs_repair {
            self.repair_workspace_focus(ws_id, None);
        }
        true
    }
}
