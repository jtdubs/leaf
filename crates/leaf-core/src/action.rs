//! Core commands (`CoreAction`), shell lifecycle events (`CoreEvent`), and error types.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::geometry::{Rect, Size};
use crate::id::{MonitorId, NodeId, WindowId};
use crate::rules::WindowRule;
use crate::types::{
    CoreConfig, Direction, DropPlacement, FlipAxis, FocusDirection, FocusTarget, LayoutSelection,
    MonitorTarget, RotationAngle, SwapTarget, WindowMeta,
};

/// Optional explicit target override for node/window commands (`--node <id>` or `--window <id>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "kebab-case")]
pub enum NodeSelector {
    Node(NodeId),
    Window(WindowId),
}

/// Target divider and ratio for [`CoreAction::SetSplitDividers`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SplitDividerUpdate {
    pub split_id: NodeId,
    pub divider_index: usize,
    pub ratio: f32,
}

/// Pure, synchronous user/IPC actions handled by `leaf-core`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum CoreAction {
    Focus {
        direction: FocusDirection,
    },
    /// Jump to the most recently urgent `Active` window across workspaces and monitors.
    FocusUrgent,
    SelectExtend {
        direction: Direction,
    },
    SelectShrink,
    InsertReceptacle,
    KillReceptacles,
    Swap {
        target: SwapTarget,
        source: Option<NodeSelector>,
    },
    Move {
        direction: Direction,
        target: Option<NodeSelector>,
    },
    Rotate {
        angle: RotationAngle,
        target: Option<NodeSelector>,
    },
    Flip {
        axis: FlipAxis,
        target: Option<NodeSelector>,
    },
    Balance {
        target: Option<NodeSelector>,
    },
    Equalize {
        target: Option<NodeSelector>,
    },
    Resize {
        direction: Direction,
        delta_px: i32,
        target: Option<NodeSelector>,
    },
    SetSplitDividers {
        primary: SplitDividerUpdate,
        secondary: Option<SplitDividerUpdate>,
    },
    RepositionNode {
        source: NodeId,
        target: NodeId,
        placement: DropPlacement,
    },
    MoveFloating {
        window_id: WindowId,
        dx: i32,
        dy: i32,
    },
    SetFloatingRect {
        window_id: WindowId,
        rect: Rect,
    },
    Close {
        target: Option<NodeSelector>,
    },
    ToggleFloating {
        target: Option<NodeSelector>,
    },
    ToggleFullscreen {
        target: Option<NodeSelector>,
    },
    FocusWorkspace {
        name: String,
    },
    /// Cycle focus to the next workspace in `workspace_order` (wrapping around).
    FocusWorkspaceNext,
    /// Cycle focus to the previous workspace in `workspace_order` (wrapping around).
    FocusWorkspacePrev,
    /// Move the active workspace on `focused_monitor` to the resolved target monitor (swapping on conflict).
    MoveWorkspaceToOutput {
        target: MonitorTarget,
    },
    MoveToWorkspace {
        name: String,
        target: Option<NodeSelector>,
    },
    SetLayout {
        selection: LayoutSelection,
    },
    FocusMonitor {
        target: MonitorTarget,
    },
    AddOneShotRule {
        rule: WindowRule,
    },
    ClearOneShotRules,
    /// Toggle persistent `Mark` on the focused tiled selection (`Space`; `Space, Space` clears from anywhere).
    ToggleMark,
    /// Unconditionally clear any active `Mark`.
    ClearMark,
    /// Swap focused selection with `Mark` in place (consumes `Mark`; no-op without `Mark`).
    SwapWithMark,
    /// Move `Mark` into the focused `Receptacle` and collapse its old spot (consumes `Mark`).
    MoveMarkToFocused,
    /// Split the focused selection in `direction` (`West`/`East`/`North`/`South`) with a new focused `Receptacle`.
    OpenReceptacle {
        direction: Direction,
    },
    /// Collapse an elevated `Split`/`TiledSlice` cursor back to its MRU leaf and clear sticky depth/submode state (preserving `Mark`).
    CollapseToLeaf,
    /// Jump to the most recently focused other window in `focus_history` (`Tab`).
    FocusMru,
    /// Anchor Visual slice selection at the current selection (`v`).
    VisualStart,
    /// Extend/contract Visual slice strictly along `parent.axis` (no-op off-axis).
    VisualMove {
        direction: Direction,
    },
    /// Exit Visual slice mode (clears anchor while keeping current selection).
    VisualExit,
    /// Auto-select the first movable edge (`East` -> `West` -> `South` -> `North`) on entering Resize mode.
    ResizeAutoEdge,
    /// Select a specific edge of the focused node in Resize mode (`h/j/k/l`).
    ResizeSelectEdge {
        direction: Direction,
    },
    /// Push the currently selected Resize edge in the literal `direction` (`H/J/K/L`).
    ResizePushEdge {
        direction: Direction,
        delta_px: i32,
    },
    /// Exit Resize mode (clears active resize edge).
    ResizeExit,
    /// Directly set `focused_target` on the focused workspace (e.g. pointer click or marquee LCA).
    SetFocusTarget {
        target: FocusTarget,
    },
    /// Toggle visibility of the global Ring overlay on the focused monitor
    /// (or summon it to the focused monitor if currently shown on another monitor).
    RingToggle,
    /// Toggle membership of the target (or focused) window in the global Ring:
    /// adds non-ring windows to the ring, or ejects a ring window back into the
    /// active workspace's tiled tree.
    RingToggleWindow {
        target: Option<NodeSelector>,
    },
    /// Rotate the Ring backward and ensure it is visible on the focused monitor.
    RingPrev,
    /// Rotate the Ring forward and ensure it is visible on the focused monitor.
    RingNext,
    /// Toggle visibility of the global HUD overlay without stealing focus.
    HudToggle,
    /// Toggle membership of the target (or focused) window in the global HUD:
    /// pins workspace or Ring windows into the HUD, or unpins a HUD window back
    /// into its effective monitor's active workspace floating layer.
    HudToggleWindow {
        target: Option<NodeSelector>,
    },
    /// Re-anchor a HUD window to `output_name` with new workarea-relative `rect`
    /// (e.g. during cross-monitor pointer drag).
    SetHudOutput {
        window_id: WindowId,
        output_name: String,
        rect: Rect,
    },
}

/// Protocol-agnostic stacking reorder directive for a floating window within its workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FloatingReorder {
    Top,
    Bottom,
    Above(WindowId),
    Below(WindowId),
}

/// Shell-to-core lifecycle and environment events.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CoreEvent {
    MonitorAdded {
        output_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_name: Option<String>,
        geometry: Rect,
        workarea: Rect,
    },
    MonitorRemoved {
        monitor_id: MonitorId,
    },
    MonitorGeometryChanged {
        monitor_id: MonitorId,
        geometry: Rect,
        workarea: Rect,
    },
    WindowPending {
        meta: WindowMeta,
    },
    WindowActivated {
        window_id: WindowId,
    },
    WindowUnmapped {
        window_id: WindowId,
    },
    WindowMetaUpdated {
        window_id: WindowId,
        meta: WindowMeta,
    },
    WindowUrgencyChanged {
        window_id: WindowId,
        urgent: bool,
    },
    WindowAboveChanged {
        window_id: WindowId,
        above: bool,
    },
    FloatingReorder {
        window_id: WindowId,
        reorder: FloatingReorder,
    },
    WindowSizeHintsChanged {
        window_id: WindowId,
        min_size: Option<Size>,
        max_size: Option<Size>,
    },
    /// A floating window committed a buffer whose logical content size differs from the
    /// requested configure size (e.g., terminal character-cell rounding or natural dialog size).
    /// Updates `floating_rect` to wrap `content_size` cleanly without re-sending a configure.
    FloatingSizeCommitted {
        window_id: WindowId,
        content_size: Size,
    },
    PointerFocusWindow {
        window_id: WindowId,
    },
    PointerFocusReceptacle {
        node_id: NodeId,
    },
    ConfigUpdated {
        config: CoreConfig,
        static_rules: Vec<WindowRule>,
    },
    WorkspacePreferredOutputUpdated {
        name: String,
        preferred_output: Option<String>,
    },
}

/// Unified input message for [`State::apply`](crate::state::State::apply).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CoreMessage {
    Action(CoreAction),
    Event(CoreEvent),
}

impl From<CoreAction> for CoreMessage {
    fn from(action: CoreAction) -> Self {
        Self::Action(action)
    }
}

impl From<CoreEvent> for CoreMessage {
    fn from(event: CoreEvent) -> Self {
        Self::Event(event)
    }
}

/// Errors returned by `leaf-core` when an explicit operation cannot be satisfied.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CoreError {
    #[error("unknown node id {0:?}")]
    UnknownNode(NodeId),
    #[error("unknown window id {0:?}")]
    UnknownWindow(WindowId),
    #[error("unknown monitor id {0:?}")]
    UnknownMonitor(MonitorId),
    #[error("node {0:?} is not an internal split")]
    NotASplit(NodeId),
    #[error("divider index {1} out of bounds for split {0:?}")]
    InvalidDividerIndex(NodeId, usize),
    #[error("operation would create a cycle (ancestor/descendant swap or reposition forbidden)")]
    CycleDetected,
    #[error("unknown workspace '{0}'")]
    UnknownWorkspace(String),
    #[error("workspace '{0}' is not empty (pass --replace to overwrite)")]
    WorkspaceNotEmpty(String),
    #[error("invalid layout template: {0}")]
    InvalidLayout(String),
    #[error("invalid window rule: {0}")]
    InvalidRule(String),
}
