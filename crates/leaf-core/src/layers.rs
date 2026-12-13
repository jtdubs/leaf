//! Floating layer management and per-workspace fullscreen toggling.

use crate::action::FloatingReorder;
use crate::geometry::{self, Rect};
use crate::id::{MonitorId, WindowId, WorkspaceId};
use crate::state::State;
use crate::types::{Direction, FocusTarget};

impl State {
    /// Toggle a concrete window between tiled and floating layers.
    /// Exits fullscreen first if the window was fullscreen.
    pub(crate) fn toggle_window_floating(&mut self, wid: WindowId) -> bool {
        let Some((Some(ws_id), was_floating, is_active)) = self
            .windows
            .get(wid)
            .map(|w| (w.workspace, w.floating, w.is_active()))
        else {
            return false;
        };

        // Exit fullscreen first if this window is fullscreen.
        if let Some(ws) = self.workspaces.get_mut(ws_id)
            && ws.fullscreen == Some(wid)
        {
            ws.fullscreen = None;
        }

        if was_floating {
            // Save floating rect, detach from floating list, insert into tiling tree.
            if let Some(win) = self.windows.get_mut(wid) {
                win.last_floating_rect = Some(win.floating_rect);
                win.floating = false;
            }
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.floating.retain(|&id| id != wid);
            }
            let nid = self.insert_window_into_tree(ws_id, wid, None);
            if is_active {
                self.maybe_exit_fullscreen_for_focus(ws_id, wid);
                self.push_focus_history(ws_id, wid);
            }
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.focused_target = Some(FocusTarget::TiledNode(nid));
                ws.navigation_depth = None;
                ws.visual_anchor = None;
                ws.resize_edge = None;
            }
        } else {
            // Detach from tiling tree, restore or center floating rect, push onto floating stack.
            if let Some(nid) = self.window_node(wid) {
                self.remove_tiled_leaf(ws_id, nid);
            }
            let default_rect = self.default_floating_rect_for_workspace(ws_id, wid);
            if let Some(win) = self.windows.get_mut(wid) {
                win.floating = true;
                win.floating_rect = win.last_floating_rect.unwrap_or(default_rect);
            }
            if is_active {
                self.maybe_exit_fullscreen_for_focus(ws_id, wid);
                self.push_focus_history(ws_id, wid);
            }
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.floating.push(wid);
                ws.focused_target = Some(FocusTarget::Floating(wid));
                ws.navigation_depth = None;
                ws.visual_anchor = None;
                ws.resize_edge = None;
            }
            self.partition_floating_by_above(ws_id);
        }
        true
    }

    /// Toggle per-workspace fullscreen for a concrete window.
    pub(crate) fn toggle_window_fullscreen(&mut self, wid: WindowId) -> bool {
        let Some(ws_id) = self.windows.get(wid).and_then(|w| w.workspace) else {
            return false;
        };
        let Some(ws) = self.workspaces.get_mut(ws_id) else {
            return false;
        };
        if ws.fullscreen == Some(wid) {
            ws.fullscreen = None;
        } else {
            ws.fullscreen = Some(wid);
        }
        true
    }

    /// Move a floating window by `(dx, dy)` logical pixels in workspace-local space.
    pub(crate) fn move_floating_window(&mut self, wid: WindowId, dx: i32, dy: i32) -> bool {
        let Some(win) = self.windows.get_mut(wid) else {
            return false;
        };
        if !win.floating {
            return false;
        }
        win.floating_rect.x = win.floating_rect.x.saturating_add(dx);
        win.floating_rect.y = win.floating_rect.y.saturating_add(dy);
        true
    }

    /// Set a floating window's workspace-local rect directly (clamping width/height >= 1).
    pub(crate) fn set_floating_rect(&mut self, wid: WindowId, rect: Rect) -> bool {
        let Some(win) = self.windows.get_mut(wid) else {
            return false;
        };
        if !win.floating {
            return false;
        }
        win.floating_rect = rect.clamp_min_one();
        true
    }

    /// Stable-partition `ws.floating` so all non-`always_above` windows precede all
    /// `always_above` windows, preserving relative order within each partition.
    pub(crate) fn partition_floating_by_above(&mut self, ws_id: WorkspaceId) {
        let Some(ws) = self.workspaces.get_mut(ws_id) else {
            return;
        };
        let mut regular = Vec::with_capacity(ws.floating.len());
        let mut above = Vec::new();
        for &wid in &ws.floating {
            if self.windows.get(wid).is_some_and(|w| w.always_above) {
                above.push(wid);
            } else {
                regular.push(wid);
            }
        }
        regular.extend(above);
        ws.floating = regular;
    }

    /// Update a window's `always_above` flag and re-partition its workspace's floating stack
    /// if the window is currently floating. Returns `true` if `always_above` changed.
    pub(crate) fn set_window_always_above(&mut self, wid: WindowId, above: bool) -> bool {
        let Some((ws_opt, is_floating, prev_above)) = self
            .windows
            .get(wid)
            .map(|w| (w.workspace, w.floating, w.always_above))
        else {
            return false;
        };
        if prev_above == above {
            return false;
        }
        if let Some(win) = self.windows.get_mut(wid) {
            win.always_above = above;
        }
        if is_floating && let Some(ws_id) = ws_opt {
            self.partition_floating_by_above(ws_id);
        }
        true
    }

    /// Reorder a floating window within its workspace's floating stack while preserving
    /// uniqueness, membership, and `always_above` partitioning.
    ///
    /// No-op (`false`) for unknown, tiled, fullscreen, Ring, or HUD windows, self-targets,
    /// cross-workspace/non-floating siblings, or when the effective stacking order is unchanged.
    pub(crate) fn reorder_floating_window(
        &mut self,
        wid: WindowId,
        reorder: FloatingReorder,
    ) -> bool {
        let Some((Some(ws_id), true)) = self.windows.get(wid).map(|w| (w.workspace, w.floating))
        else {
            return false;
        };
        let Some(ws) = self.workspaces.get(ws_id) else {
            return false;
        };
        if ws.fullscreen == Some(wid) || !ws.floating.contains(&wid) {
            return false;
        }
        match reorder {
            FloatingReorder::Above(sibling) | FloatingReorder::Below(sibling) => {
                if sibling == wid || !ws.floating.contains(&sibling) {
                    return false;
                }
            }
            FloatingReorder::Top | FloatingReorder::Bottom => {}
        }

        let old_order = ws.floating.clone();
        if let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.floating.retain(|&id| id != wid);
            match reorder {
                FloatingReorder::Top => ws.floating.push(wid),
                FloatingReorder::Bottom => ws.floating.insert(0, wid),
                FloatingReorder::Above(sibling) => {
                    if let Some(pos) = ws.floating.iter().position(|&id| id == sibling) {
                        ws.floating.insert(pos + 1, wid);
                    } else {
                        ws.floating.push(wid);
                    }
                }
                FloatingReorder::Below(sibling) => {
                    if let Some(pos) = ws.floating.iter().position(|&id| id == sibling) {
                        ws.floating.insert(pos, wid);
                    } else {
                        ws.floating.insert(0, wid);
                    }
                }
            }
        }
        self.partition_floating_by_above(ws_id);
        self.workspaces
            .get(ws_id)
            .is_some_and(|ws| ws.floating != old_order)
    }

    /// Compute outer floating frame `(min_w, max_w, min_h, max_h)` bounds from `wid`'s client
    /// content size hints plus its effective floating border (`0` on an axis means unconstrained).
    #[must_use]
    pub(crate) fn floating_size_hint_frame_bounds(&self, wid: WindowId) -> (i32, i32, i32, i32) {
        let border2 = self.effective_floating_border_width(wid).saturating_mul(2);
        let Some(win) = self.windows.get(wid) else {
            return (0, 0, 0, 0);
        };
        let min_content_w = win.min_size.map_or(0, |s| s.width).max(0);
        let max_content_w = win.max_size.map_or(0, |s| s.width).max(0);
        let min_content_h = win.min_size.map_or(0, |s| s.height).max(0);
        let max_content_h = win.max_size.map_or(0, |s| s.height).max(0);

        let min_w = if min_content_w > 0 {
            min_content_w.saturating_add(border2)
        } else {
            0
        };
        let max_w = if max_content_w > 0 {
            max_content_w.saturating_add(border2)
        } else {
            0
        };
        let min_h = if min_content_h > 0 {
            min_content_h.saturating_add(border2)
        } else {
            0
        };
        let max_h = if max_content_h > 0 {
            max_content_h.saturating_add(border2)
        } else {
            0
        };
        (min_w, max_w, min_h, max_h)
    }

    /// Clamp a floating, non-fullscreen window's `floating_rect` to its current client size hints
    /// while preserving its center. Returns `true` if `floating_rect` changed.
    pub(crate) fn clamp_floating_rect_to_size_hints(&mut self, wid: WindowId) -> bool {
        let is_floating_non_fs = self.windows.get(wid).is_some_and(|win| {
            win.floating
                && win.floating_rect.width > 0
                && win.floating_rect.height > 0
                && !win
                    .workspace
                    .and_then(|ws_id| self.workspaces.get(ws_id))
                    .is_some_and(|ws| ws.fullscreen == Some(wid))
        });
        if !is_floating_non_fs {
            return false;
        }
        let (min_w, max_w, min_h, max_h) = self.floating_size_hint_frame_bounds(wid);
        let Some(win) = self.windows.get_mut(wid) else {
            return false;
        };
        let old = win.floating_rect;
        let new_w = geometry::clamp_dim(old.width, min_w, max_w);
        let new_h = geometry::clamp_dim(old.height, min_h, max_h);
        if new_w == old.width && new_h == old.height {
            return false;
        }
        let new_x = old.x.saturating_add((old.width - new_w) / 2);
        let new_y = old.y.saturating_add((old.height - new_h) / 2);
        win.floating_rect = Rect::new(new_x, new_y, new_w, new_h);
        true
    }

    /// Resize a floating window's edge (`dir`) by `delta_px` logical pixels, clamping against
    /// client `min_size`/`max_size` content bounds plus `2 * effective_border_width`.
    /// Returns `false` if the window is not floating or the clamped `floating_rect` is unchanged.
    pub(crate) fn resize_floating_edge(
        &mut self,
        wid: WindowId,
        dir: Direction,
        delta_px: i32,
    ) -> bool {
        let (min_w, max_w, min_h, max_h) = self.floating_size_hint_frame_bounds(wid);
        let Some(win) = self.windows.get_mut(wid) else {
            return false;
        };
        if !win.floating {
            return false;
        }

        let old_rect = win.floating_rect;
        let r = &mut win.floating_rect;
        match dir {
            Direction::East => {
                r.width = geometry::clamp_dim(r.width.saturating_add(delta_px), min_w, max_w);
            }
            Direction::South => {
                r.height = geometry::clamp_dim(r.height.saturating_add(delta_px), min_h, max_h);
            }
            Direction::West => {
                let new_w = geometry::clamp_dim(r.width.saturating_add(delta_px), min_w, max_w);
                let applied = new_w.saturating_sub(r.width);
                r.x = r.x.saturating_sub(applied);
                r.width = new_w;
            }
            Direction::North => {
                let new_h = geometry::clamp_dim(r.height.saturating_add(delta_px), min_h, max_h);
                let applied = new_h.saturating_sub(r.height);
                r.y = r.y.saturating_sub(applied);
                r.height = new_h;
            }
        }
        win.floating_rect != old_rect
    }

    /// Compute a centered default workspace-local floating rect for `wid` on `ws_id`.
    #[must_use]
    pub(crate) fn default_floating_rect_for_workspace(
        &self,
        ws_id: WorkspaceId,
        wid: WindowId,
    ) -> Rect {
        let size = self
            .windows
            .get(wid)
            .and_then(|w| w.requested_size)
            .unwrap_or(self.config.default_floating_size);
        let workarea = self
            .monitor_for_workspace(ws_id)
            .and_then(|mid| self.monitors.get(mid))
            .map_or(Rect::new(0, 0, 1920, 1080), |m| m.workarea);
        let w = size.width.max(1).min(workarea.width.max(1));
        let h = size.height.max(1).min(workarea.height.max(1));
        let x = (workarea.width - w).max(0) / 2;
        let y = (workarea.height - h).max(0) / 2;
        Rect::new(x, y, w, h)
    }

    /// Compute a monitor-workarea-local floating rect for a Ring window:
    /// preserves the window's saved floating size (when valid) while clamping and centering
    /// within the hosting monitor's `workarea`.
    #[must_use]
    pub(crate) fn centered_ring_rect_for_monitor(
        &self,
        monitor_id: Option<MonitorId>,
        wid: WindowId,
    ) -> Rect {
        let workarea = monitor_id
            .and_then(|mid| self.monitors.get(mid))
            .map_or(Rect::new(0, 0, 1920, 1080), |m| m.workarea);
        let (pref_w, pref_h) = self
            .windows
            .get(wid)
            .map(|w| {
                let r = w.last_floating_rect.unwrap_or(w.floating_rect);
                if r.width > 1 && r.height > 1 {
                    (r.width, r.height)
                } else {
                    let s = w
                        .requested_size
                        .unwrap_or(self.config.default_floating_size);
                    (s.width, s.height)
                }
            })
            .unwrap_or((
                self.config.default_floating_size.width,
                self.config.default_floating_size.height,
            ));
        let w = pref_w.max(1).min(workarea.width.max(1));
        let h = pref_h.max(1).min(workarea.height.max(1));
        let x = (workarea.width - w).max(0) / 2;
        let y = (workarea.height - h).max(0) / 2;
        Rect::new(x, y, w, h)
    }
}
