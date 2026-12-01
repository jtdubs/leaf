//! Side-effect descriptors returned synchronously by `State::apply`.

use serde::{Deserialize, Serialize};

use crate::geometry::Rect;
use crate::id::{MonitorId, WindowId, WorkspaceId};

/// High-level state change notification emitted to IPC subscribers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum CoreIpcEvent {
    MonitorChanged {
        monitor_id: MonitorId,
    },
    WorkspaceChanged {
        workspace_id: WorkspaceId,
    },
    FocusChanged {
        monitor_id: Option<MonitorId>,
        workspace_id: Option<WorkspaceId>,
        window_id: Option<WindowId>,
    },
    WindowChanged {
        window_id: WindowId,
    },
}

/// Imperative side effects for the Smithay shell to execute after a pure `leaf-core` transition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Effect {
    /// Send an `xdg_toplevel.configure` (or XWayland configure) with desired inner geometry and states.
    ConfigureWindow {
        id: WindowId,
        rect: Rect,
        tiled: bool,
        fullscreen: bool,
        activated: bool,
    },
    /// Request the client to close gracefully (`xdg_toplevel.close`).
    CloseWindow { id: WindowId },
    /// Prompt the shell-level focus arbiter to re-evaluate Wayland keyboard focus.
    ReevaluateFocus,
    /// Broadcast a state change event to connected IPC subscribers.
    EmitIpcEvent(CoreIpcEvent),
    /// Schedule a redraw on the given monitor.
    RequestRedraw { monitor_id: MonitorId },
}
