//! Monitor viewports, hotplug workspace assignment, and monitor focus navigation.

use std::iter;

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
    /// Optional matched `output-device` friendly name (e.g. `"desk-oled"`), set by the shell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    /// Whether this monitor is a runtime virtual output (`output-virtual` / `leafctl output create`).
    #[serde(default)]
    pub is_virtual: bool,
    /// Full logical output rectangle.
    pub geometry: Rect,
    /// Usable rectangle after subtracting layer-shell exclusive zones (e.g. `waybar`).
    pub workarea: Rect,
    pub active_workspace: WorkspaceId,
}

impl Monitor {
    /// Construct a physical monitor viewport (`is_virtual = false`).
    #[must_use]
    pub fn new(
        id: MonitorId,
        output_name: String,
        device_name: Option<String>,
        geometry: Rect,
        workarea: Rect,
        active_workspace: WorkspaceId,
    ) -> Self {
        Self {
            id,
            output_name,
            device_name,
            is_virtual: false,
            geometry,
            workarea,
            active_workspace,
        }
    }

    /// Construct a runtime virtual monitor viewport (`is_virtual = true`, `device_name = None`).
    #[must_use]
    pub fn new_virtual(
        id: MonitorId,
        output_name: String,
        geometry: Rect,
        workarea: Rect,
        active_workspace: WorkspaceId,
    ) -> Self {
        Self {
            id,
            output_name,
            device_name: None,
            is_virtual: true,
            geometry,
            workarea,
            active_workspace,
        }
    }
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

    /// Resolve a connected monitor by `output-device` friendly name first, falling back to
    /// connector `output_name`.
    #[must_use]
    pub fn monitor_by_name(&self, name: &str) -> Option<MonitorId> {
        self.monitors
            .iter()
            .find_map(|(mid, m)| (m.device_name.as_deref() == Some(name)).then_some(mid))
            .or_else(|| {
                self.monitors
                    .iter()
                    .find_map(|(mid, m)| (m.output_name == name).then_some(mid))
            })
    }

    /// Update the matched `output-device` friendly name for a connected monitor (e.g. after live
    /// config reload). Returns `true` if the monitor existed and its device name changed.
    pub fn set_monitor_device_name(
        &mut self,
        monitor_id: MonitorId,
        device_name: Option<String>,
    ) -> bool {
        let Some(monitor) = self.monitors.get_mut(monitor_id) else {
            return false;
        };
        if monitor.device_name == device_name {
            return false;
        }
        monitor.device_name = device_name;
        true
    }

    /// Connect a new monitor, assigning an unviewed workspace in 3-tier priority order:
    /// 1. `last_workspace_by_output` (`device_name` first, then `output_name`),
    /// 2. First unviewed workspace whose `preferred_output` matches (`device_name` first, then
    ///    `output_name`),
    /// 3. Lowest-numbered unviewed workspace (auto-creating the next integer workspace if needed).
    pub(crate) fn add_monitor(
        &mut self,
        output_name: String,
        device_name: Option<String>,
        is_virtual: bool,
        geometry: Rect,
        workarea: Rect,
    ) -> MonitorId {
        debug_assert!(
            !is_virtual || device_name.is_none(),
            "virtual monitors cannot have an output-device friendly name"
        );
        let ws_id = self.select_workspace_for_new_monitor(&output_name, device_name.as_deref());
        let mid = self.monitors.insert_with_key(|id| {
            if is_virtual {
                Monitor::new_virtual(id, output_name, geometry, workarea, ws_id)
            } else {
                Monitor::new(id, output_name, device_name, geometry, workarea, ws_id)
            }
        });
        if self.focused_monitor.is_none() {
            self.focused_monitor = Some(mid);
        }
        mid
    }

    fn select_workspace_for_new_monitor(
        &mut self,
        output_name: &str,
        device_name: Option<&str>,
    ) -> WorkspaceId {
        // Priority 1: last workspace viewed on this output (device name takes precedence over port).
        for key in device_name.into_iter().chain(iter::once(output_name)) {
            if let Some(&last_ws) = self.last_workspace_by_output.get(key)
                && self.workspaces.contains_key(last_ws)
                && !self.is_workspace_viewed(last_ws)
            {
                return last_ws;
            }
        }

        // Priority 2: first unviewed workspace with matching preferred_output (device name first,
        // then connector name).
        for key in device_name.into_iter().chain(iter::once(output_name)) {
            for &ws_id in &self.workspace_order {
                if let Some(ws) = self.workspaces.get(ws_id)
                    && ws.preferred_output.as_deref() == Some(key)
                    && !self.is_workspace_viewed(ws_id)
                {
                    return ws_id;
                }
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
        if let Some(ref device_name) = monitor.device_name {
            self.last_workspace_by_output
                .insert(device_name.clone(), monitor.active_workspace);
        }
        self.last_workspace_by_output
            .insert(monitor.output_name.clone(), monitor.active_workspace);

        if self.focused_monitor == Some(monitor_id) {
            self.focused_monitor = self.monitors.keys().next();
        }
        if self.ring_monitor == Some(monitor_id) {
            self.ring_monitor = None;
            self.ring_focused = false;
        } else if self.focused_monitor != self.ring_monitor {
            self.ring_focused = false;
        }
        if let Some(hwid) = self.hud_focused
            && (self.focused_monitor.is_none()
                || self.effective_hud_monitor(hwid) != self.focused_monitor)
        {
            self.hud_focused = None;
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

    /// Resolve `target` relative to `current` into a destination [`MonitorId`].
    fn resolve_monitor_target(
        &self,
        current: MonitorId,
        target: &MonitorTarget,
    ) -> Option<MonitorId> {
        match target {
            MonitorTarget::Name(name) => self.monitor_by_name(name),
            MonitorTarget::Next | MonitorTarget::Prev => {
                let mut ordered: Vec<(i32, i32, MonitorId)> = self
                    .monitors
                    .iter()
                    .map(|(mid, m)| (m.geometry.x, m.geometry.y, mid))
                    .collect();
                ordered.sort_by_key(|&(x, y, mid)| (x, y, mid.to_ffi()));
                let pos = ordered.iter().position(|&(_, _, mid)| mid == current)?;
                let len = ordered.len();
                if len <= 1 {
                    return None;
                }
                let next_pos = match target {
                    MonitorTarget::Next => (pos + 1) % len,
                    MonitorTarget::Prev => (pos + len - 1) % len,
                    _ => unreachable!(),
                };
                Some(ordered[next_pos].2)
            }
            MonitorTarget::Direction(dir) => self.find_monitor_in_direction(current, *dir),
        }
    }

    /// Move `focused_monitor` according to `target`. Returns `true` if focus changed.
    pub(crate) fn focus_monitor(&mut self, target: &MonitorTarget) -> bool {
        let Some(current) = self.focused_monitor else {
            return false;
        };
        if let Some(target_mid) = self.resolve_monitor_target(current, target)
            && target_mid != current
        {
            self.focused_monitor = Some(target_mid);
            if self.ring_monitor != Some(target_mid) {
                self.ring_focused = false;
            }
            return true;
        }
        false
    }

    /// Move the active workspace on `focused_monitor` to the resolved target monitor,
    /// swapping active workspaces to preserve monitor↔workspace bijection and following the
    /// moved workspace with `focused_monitor`.
    ///
    /// Returns `Some((src_mid, dst_mid, moved_ws, swapped_ws))` on success, or `None` if no
    /// monitor is focused or `target` resolves to the same or a non-existent monitor.
    pub(crate) fn move_workspace_to_output(
        &mut self,
        target: &MonitorTarget,
    ) -> Option<(MonitorId, MonitorId, WorkspaceId, WorkspaceId)> {
        let src_mid = self.focused_monitor?;
        let dst_mid = self.resolve_monitor_target(src_mid, target)?;
        if dst_mid == src_mid {
            return None;
        }
        let src_ws = self.monitors.get(src_mid)?.active_workspace;
        let dst_ws = self.monitors.get(dst_mid)?.active_workspace;
        if let Some(dst) = self.monitors.get_mut(dst_mid) {
            dst.active_workspace = src_ws;
        }
        if let Some(src) = self.monitors.get_mut(src_mid) {
            src.active_workspace = dst_ws;
        }
        self.focused_monitor = Some(dst_mid);
        Some((src_mid, dst_mid, src_ws, dst_ws))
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
