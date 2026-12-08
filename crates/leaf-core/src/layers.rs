//! Floating layer management and per-workspace fullscreen toggling.

use crate::geometry::{self, Rect};
use crate::id::{WindowId, WorkspaceId};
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
            // Save floating rect, detach from floating list, insert into BSP tree.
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
            // Detach from BSP tree, restore or center floating rect, push onto floating stack.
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

    /// Resize a floating window's edge (`dir`) by `delta_px` logical pixels, clamping against
    /// client `min_size`/`max_size` content bounds plus `2 * effective_border_width`.
    /// Returns `false` if the window is not floating or the clamped `floating_rect` is unchanged.
    pub(crate) fn resize_floating_edge(
        &mut self,
        wid: WindowId,
        dir: Direction,
        delta_px: i32,
    ) -> bool {
        let border2 = self.effective_floating_border_width(wid).saturating_mul(2);
        let Some(win) = self.windows.get_mut(wid) else {
            return false;
        };
        if !win.floating {
            return false;
        }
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

    /// Compute a workspace-local floating rect for a scratchpad window shown onto `ws_id`:
    /// preserves the window's saved floating size (when valid) while clamping and centering
    /// within the hosting monitor's `workarea`.
    #[must_use]
    pub(crate) fn centered_scratchpad_rect_for_workspace(
        &self,
        ws_id: WorkspaceId,
        wid: WindowId,
    ) -> Rect {
        let workarea = self
            .monitor_for_workspace(ws_id)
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
