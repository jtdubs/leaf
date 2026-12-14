//! Managed window representation and two-stage Wayland lifecycle.

use serde::{Deserialize, Serialize};

use crate::geometry::{Rect, Size};
use crate::id::{WindowId, WorkspaceId};
use crate::rules::{InhibitIdleRule, WindowBorder};
use crate::types::WindowMeta;

/// Two-stage lifecycle matching `xdg_toplevel` initial-configure -> first-buffer-commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WindowLifecycle {
    /// Initial empty commit received: placed in layout for initial `configure`, not yet visible/focused.
    Pending,
    /// First non-null buffer committed: visible, focusable, and interactive.
    Active,
}

/// A managed window in `leaf-core`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    pub id: WindowId,
    pub meta: WindowMeta,
    /// Owning workspace when placed on a workspace, or `None` while in `State.ring` or `State.hud`.
    pub workspace: Option<WorkspaceId>,
    pub lifecycle: WindowLifecycle,
    pub floating: bool,
    /// Preferred physical output name when pinned in `State.hud` (`None` for non-HUD windows,
    /// or for a HUD window pinned in 0-monitor mode until a monitor connects/drags it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hud_output: Option<String>,
    /// True when a `window-rule` explicitly assigned this window to a `workspace` at Stage 1.
    pub explicit_workspace_rule: bool,
    /// Explicit `floating` override from a matched `window-rule` at Stage 1, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explicit_floating_rule: Option<bool>,
    /// True when a `window-rule` explicitly assigned `floating-rect` at Stage 1.
    #[serde(default)]
    pub explicit_floating_rect_rule: bool,
    /// True when the window has an active urgency hint (always `false` on the derived focused window).
    pub urgent: bool,
    /// Monotonic sequence assigned when `urgent` transitions to `true` (cleared when urgency clears).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub urgent_seq: Option<u64>,
    /// True when the window requests staying above regular floating windows (`_NET_WM_STATE_ABOVE`).
    #[serde(default)]
    pub always_above: bool,
    /// Workspace-local floating rect relative to the hosting monitor's `workarea` origin.
    pub floating_rect: Rect,
    /// Saved floating rect when toggled to tiled and back.
    pub last_floating_rect: Option<Rect>,
    /// Optional size requested by a window rule.
    pub requested_size: Option<Size>,
    /// Optional client content minimum size hint (`<= 0` on an axis means unconstrained).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_size: Option<Size>,
    /// Optional client content maximum size hint (`<= 0` on an axis means unconstrained).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_size: Option<Size>,
    /// Optional per-window border override set by a `window-rule`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border: Option<WindowBorder>,
    /// Optional per-window idle-inhibition policy set by a `window-rule`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inhibit_idle: Option<InhibitIdleRule>,
    /// Whether this window should take focus when promoted from `Pending` to `Active`.
    pub focus_on_activate: bool,
    /// Whether this window should enter fullscreen when promoted from `Pending` to `Active`.
    pub fullscreen_on_activate: bool,
}

impl Window {
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.lifecycle == WindowLifecycle::Active
    }
}
