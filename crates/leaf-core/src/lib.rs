//! `leaf-core`: 100% pure, deterministic tiling window-management state machine.
//!
//! This crate intentionally has zero dependencies on Smithay, Wayland, DRM, input,
//! or async/IO runtimes.

pub mod action;
pub mod effect;
pub mod focus;
pub mod geometry;
pub mod id;
mod invariants;
pub mod layers;
pub mod layout;
pub mod layout_template;
pub mod monitor;
pub mod rules;
pub mod state;
pub mod tree;
pub mod tree_ops;
pub mod types;
pub mod window;
pub mod workspace;

pub use action::{
    CoreAction, CoreError, CoreEvent, CoreMessage, FloatingReorder, NodeSelector,
    SplitDividerUpdate,
};
pub use effect::{CoreIpcEvent, Effect};
pub use geometry::{MAX_RATIO, MIN_RATIO, Point, Rect, Size, clamp_dim, clamp_ratio};
pub use id::{MonitorId, NodeId, WindowId, WorkspaceId};
pub use layout::{
    FloatingLayout, LeafLayout, MonocleLayout, SplitDivider, WorkspaceLayout, compute_layout,
    compute_workspace_layout,
};
pub use layout_template::{
    FloatingTemplate, LAYOUT_TEMPLATE_VERSION, LayoutTemplate, RestorePlan, SpawnEntry,
    SplitChildTemplate, TreeNodeTemplate, WorkspaceTemplate,
};
pub use monitor::Monitor;
pub use rules::{
    CompiledRuleMatcher, InhibitIdleRule, RuleAction, RuleMatcher, WindowBorder, WindowRule,
    evaluate_compiled_rules,
};
pub use state::{ActionOutcome, State};
pub use tree::{LeafContent, Node, NodeKind, SplitChild, TiledTarget};
pub use types::{
    AutomaticScheme, CoreConfig, Direction, DropPlacement, FlipAxis, FocusDirection, FocusTarget,
    LayoutMode, LayoutSelection, Mark, MonitorTarget, MonocleCycleAxis, RotationAngle, SplitAxis,
    SwapTarget, VisualAnchor, WindowMeta, WindowType,
};
pub use window::{Window, WindowLifecycle};
pub use workspace::Workspace;
