//! Core domain enums, metadata structs, and configuration types.

use serde::{Deserialize, Serialize};

use crate::geometry::Size;
use crate::id::{NodeId, WindowId, WorkspaceId};
use crate::tree::TiledTarget;

/// Cardinal direction in 2D screen space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Direction {
    North,
    South,
    East,
    West,
}

impl Direction {
    #[must_use]
    pub const fn opposite(self) -> Self {
        match self {
            Self::North => Self::South,
            Self::South => Self::North,
            Self::East => Self::West,
            Self::West => Self::East,
        }
    }

    /// The split axis perpendicular to moving along this direction.
    /// `West`/`East` split horizontally (`left | right`); `North`/`South` split vertically (`top / bottom`).
    #[must_use]
    pub const fn split_axis(self) -> SplitAxis {
        match self {
            Self::West | Self::East => SplitAxis::Horizontal,
            Self::North | Self::South => SplitAxis::Vertical,
        }
    }

    /// Whether placing a node on this side puts it in `first` (`West`/`North`) vs `second` (`East`/`South`).
    #[must_use]
    pub const fn is_first_child(self) -> bool {
        matches!(self, Self::West | Self::North)
    }
}

/// Orientation of an internal split node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SplitAxis {
    /// Children arranged left (`first`) and right (`second`).
    Horizontal,
    /// Children arranged top (`first`) and bottom (`second`).
    Vertical,
}

impl SplitAxis {
    #[must_use]
    pub const fn flip(self) -> Self {
        match self {
            Self::Horizontal => Self::Vertical,
            Self::Vertical => Self::Horizontal,
        }
    }
}

/// Workspace tiled layer presentation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LayoutMode {
    #[default]
    Tiled,
    Monocle,
}

/// Strategy for choosing split axis during automatic insertion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AutomaticScheme {
    /// Split horizontally if `rect.width >= rect.height`, otherwise vertically.
    #[default]
    LongestSide,
    /// Alternate split axis with tree depth (`even => Horizontal`, `odd => Vertical`).
    Spiral,
}

/// Which cardinal navigation axes cycle tiled windows in [`LayoutMode::Monocle`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MonocleCycleAxis {
    /// Both horizontal (`west`/`east`) and vertical (`north`/`south`) cycle tiled windows.
    #[default]
    Both,
    /// Only horizontal (`west`/`east`) cycles tiled windows; vertical is a no-op.
    Horizontal,
    /// Only vertical (`north`/`south`) cycles tiled windows; horizontal is a no-op.
    Vertical,
    /// Directional focus is a no-op in monocle mode (use `focus next`/`prev` or `focus-mru`).
    None,
}

impl MonocleCycleAxis {
    /// Map a cardinal [`Direction`] to a monocle cycle step (`Some(true)` = next,
    /// `Some(false)` = prev), or `None` if `dir` does not cycle under this policy.
    #[must_use]
    pub const fn cycle_forward(self, dir: Direction) -> Option<bool> {
        match (self, dir) {
            (Self::Both | Self::Horizontal, Direction::East)
            | (Self::Both | Self::Vertical, Direction::South) => Some(true),
            (Self::Both | Self::Horizontal, Direction::West)
            | (Self::Both | Self::Vertical, Direction::North) => Some(false),
            _ => None,
        }
    }
}

/// Clockwise rotation angle for subtree rotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RotationAngle {
    #[serde(rename = "90")]
    Deg90,
    #[serde(rename = "180")]
    Deg180,
    #[serde(rename = "270")]
    Deg270,
}

/// Mirror axis for subtree flipping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FlipAxis {
    Horizontal,
    Vertical,
}

/// Selected target within a workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "kebab-case")]
pub enum FocusTarget {
    TiledNode(NodeId),
    /// Contiguous slice `start..end` of `parent`'s children.
    /// Canonical invariant: `2 <= end - start < parent.children.len()`.
    TiledSlice {
        parent: NodeId,
        start: usize,
        end: usize,
    },
    Floating(WindowId),
}

/// Persistent secondary selection (single tiled node or canonical `TiledSlice`), tracked across workspaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Mark {
    pub workspace_id: WorkspaceId,
    pub target: TiledTarget,
}

/// Active visual-mode anchor constraining slice extension strictly to `parent.axis`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VisualAnchor {
    pub parent: NodeId,
    pub anchor_index: usize,
    pub head_index: usize,
}

/// Navigation target for `node focus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FocusDirection {
    North,
    South,
    East,
    West,
    Next,
    Prev,
    Parent,
    Child,
    Tiled,
    Floating,
    ToggleLayer,
}

/// Target selector for `monitor focus`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MonitorTarget {
    Direction(Direction),
    Next,
    Prev,
    Name(String),
}

/// Target selector for `node swap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SwapTarget {
    Direction(Direction),
    Biggest,
    Last,
}

/// Layout mode selector for `workspace layout`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LayoutSelection {
    Tiled,
    Monocle,
    Toggle,
}

/// Placement mode for atomic pointer drag-and-drop repositioning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DropPlacement {
    /// Swap `source` and `target` in place.
    Swap,
    /// Detach `source` (with collapse repair) and wrap `target` on the specified side.
    Split(Direction),
}

/// Normalized window type (protocol-agnostic for Wayland and future XWayland).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WindowType {
    #[default]
    Normal,
    Dialog,
    Utility,
    Popup,
    Splash,
    Toolbar,
}

/// Protocol-agnostic window metadata stored in `leaf-core`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WindowMeta {
    pub app_id: Option<String>,
    pub instance: Option<String>,
    pub title: Option<String>,
    pub role: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    pub window_type: WindowType,
    pub transient_for: Option<WindowId>,
    pub is_xwayland: bool,
}

/// Core layout and behavior settings consumed by `leaf-core`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreConfig {
    pub automatic_scheme: AutomaticScheme,
    /// Which cardinal navigation axes cycle tiled windows in [`LayoutMode::Monocle`].
    #[serde(default)]
    pub monocle_cycle_axis: MonocleCycleAxis,
    pub inner_gap: i32,
    pub outer_gap: i32,
    pub border_width: i32,
    pub smart_gaps: bool,
    pub smart_borders: bool,
    pub default_floating_size: Size,
    /// Whether adding a window to a hidden Ring automatically shows the Ring.
    #[serde(default)]
    pub ring_show_on_add: bool,
    /// Whether pinning/adding a window to a hidden HUD automatically shows the HUD.
    #[serde(default = "default_true")]
    pub hud_show_on_add: bool,
}

const fn default_true() -> bool {
    true
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self {
            automatic_scheme: AutomaticScheme::LongestSide,
            monocle_cycle_axis: MonocleCycleAxis::Both,
            inner_gap: 0,
            outer_gap: 0,
            border_width: 2,
            smart_gaps: true,
            smart_borders: true,
            default_floating_size: Size::new(800, 600),
            ring_show_on_add: false,
            hud_show_on_add: true,
        }
    }
}
