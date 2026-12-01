//! Monitor viewports, hotplug workspace assignment, and monitor focus navigation.

use serde::{Deserialize, Serialize};

use crate::geometry::Rect;
use crate::id::{MonitorId, WorkspaceId};
use crate::state::State;
use crate::types::{Direction, MonitorTarget};

/// A physical or virtual display acting as a viewport onto a single [`Workspace`](crate::workspace::Workspace).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Monitor {
    pub id: MonitorId,
    pub output_name: String,
    /// Full logical output rectangle.
    pub geometry: Rect,
    /// Usable rectangle after subtracting layer-shell exclusive zones (e.g. `waybar`).
    pub workarea: Rect,
    pub active_workspace: WorkspaceId,
}

impl State {
    /// Returns the monitor currently viewing `ws_id`, if any.
    #[must_use]
    pub fn monitor_for_workspace(&self, ws_id: WorkspaceId) -> Option<MonitorId> {
        self.monitors
            .iter()
            .find_map(|(mid, m)| (m.active_workspace == ws_id).then_some(mid))
    }

    /// Returns `true` if `ws_id` is currently displayed on any active monitor.
    #[must_use]
    pub fn is_workspace_viewed(&self, ws_id: WorkspaceId) -> bool {
        self.monitor_for_workspace(ws_id).is_some()
    }

    /// Connect a new monitor, assigning an unviewed workspace in 3-tier priority order:
    /// 1. `last_workspace_by_output[output_name]` (if it still exists and is unviewed),
    /// 2. First unviewed workspace whose `preferred_output == Some(output_name)`,
    /// 3. Lowest-numbered unviewed workspace (auto-creating the next integer workspace if needed).
    pub(crate) fn add_monitor(
        &mut self,
        output_name: String,
        geometry: Rect,
        workarea: Rect,
    ) -> MonitorId {
        let ws_id = self.select_workspace_for_new_monitor(&output_name);
        let mid = self.monitors.insert_with_key(|id| Monitor {
            id,
            output_name,
            geometry,
            workarea,
            active_workspace: ws_id,
        });
        if self.focused_monitor.is_none() {
            self.focused_monitor = Some(mid);
        }
        mid
    }

    fn select_workspace_for_new_monitor(&mut self, output_name: &str) -> WorkspaceId {
        // Priority 1: last workspace viewed on this output.
        if let Some(&last_ws) = self.last_workspace_by_output.get(output_name)
            && self.workspaces.contains_key(last_ws)
            && !self.is_workspace_viewed(last_ws)
        {
            return last_ws;
        }

        // Priority 2: first unviewed workspace with preferred_output == Some(output_name).
        for &ws_id in &self.workspace_order {
            if let Some(ws) = self.workspaces.get(ws_id)
                && ws.preferred_output.as_deref() == Some(output_name)
                && !self.is_workspace_viewed(ws_id)
            {
                return ws_id;
            }
        }

        // Priority 3: lowest-numbered unviewed workspace, auto-creating next integer if all viewed.
        let mut numbered: Vec<(u32, WorkspaceId)> = self
            .workspaces
            .iter()
            .filter(|&(ws_id, _)| !self.is_workspace_viewed(ws_id))
            .filter_map(|(ws_id, ws)| ws.name.parse::<u32>().ok().map(|n| (n, ws_id)))
            .collect();
        numbered.sort_by_key(|&(n, _)| n);
        if let Some((_, ws_id)) = numbered.first() {
            return *ws_id;
        }

        // Find the smallest positive integer workspace name not yet in use.
        let mut candidate = 1u32;
        loop {
            let name = candidate.to_string();
            if self.workspace_by_name(&name).is_none() {
                return self.create_workspace(name, true, None);
            }
            candidate += 1;
        }
    }

    /// Disconnect a monitor, recording `last_workspace_by_output` and preserving its workspace.
    pub(crate) fn remove_monitor(&mut self, monitor_id: MonitorId) -> Option<Monitor> {
        let monitor = self.monitors.remove(monitor_id)?;
        self.last_workspace_by_output
            .insert(monitor.output_name.clone(), monitor.active_workspace);

        if self.focused_monitor == Some(monitor_id) {
            self.focused_monitor = self.monitors.keys().next();
        }

        Some(monitor)
    }

    /// Update a monitor's logical geometry and workarea.
    pub(crate) fn update_monitor_geometry(
        &mut self,
        monitor_id: MonitorId,
        geometry: Rect,
        workarea: Rect,
    ) -> bool {
        let Some(monitor) = self.monitors.get_mut(monitor_id) else {
            return false;
        };
        monitor.geometry = geometry;
        monitor.workarea = workarea;
        true
    }

    /// Move `focused_monitor` according to `target`. Returns `true` if focus changed.
    pub(crate) fn focus_monitor(&mut self, target: &MonitorTarget) -> bool {
        let Some(current) = self.focused_monitor else {
            return false;
        };
        let next = match target {
            MonitorTarget::Name(name) => self
                .monitors
                .iter()
                .find_map(|(mid, m)| (m.output_name == *name).then_some(mid)),
            MonitorTarget::Next | MonitorTarget::Prev => {
                let mut ordered: Vec<(i32, i32, MonitorId)> = self
                    .monitors
                    .iter()
                    .map(|(mid, m)| (m.geometry.x, m.geometry.y, mid))
                    .collect();
                ordered.sort_by_key(|&(x, y, mid)| (x, y, mid.to_ffi()));
                let Some(pos) = ordered.iter().position(|&(_, _, mid)| mid == current) else {
                    return false;
                };
                let len = ordered.len();
                if len <= 1 {
                    return false;
                }
                let next_pos = match target {
                    MonitorTarget::Next => (pos + 1) % len,
                    MonitorTarget::Prev => (pos + len - 1) % len,
                    _ => unreachable!(),
                };
                Some(ordered[next_pos].2)
            }
            MonitorTarget::Direction(dir) => self.find_monitor_in_direction(current, *dir),
        };

        if let Some(target_mid) = next
            && target_mid != current
        {
            self.focused_monitor = Some(target_mid);
            return true;
        }
        false
    }

    fn find_monitor_in_direction(&self, current: MonitorId, dir: Direction) -> Option<MonitorId> {
        let cur_rect = self.monitors.get(current)?.geometry;
        let cur_center = cur_rect.center();

        self.monitors
            .iter()
            .filter(|&(mid, _)| mid != current)
            .filter_map(|(mid, m)| {
                let c = m.geometry.center();
                let dx = c.x - cur_center.x;
                let dy = c.y - cur_center.y;
                let primary = match dir {
                    Direction::East if dx > 0 => dx,
                    Direction::West if dx < 0 => -dx,
                    Direction::South if dy > 0 => dy,
                    Direction::North if dy < 0 => -dy,
                    _ => return None,
                };
                let secondary = match dir {
                    Direction::East | Direction::West => dy.abs(),
                    Direction::North | Direction::South => dx.abs(),
                };
                let score = (primary as i64) * 2 + (secondary as i64);
                Some((score, mid))
            })
            .min_by_key(|&(score, mid)| (score, mid.to_ffi()))
            .map(|(_, mid)| mid)
    }
}
