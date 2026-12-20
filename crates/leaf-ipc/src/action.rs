//! Shell-level and core-level actions shared between keybindings, switches, and IPC.

use leaf_core::{
    CoreAction, Direction, DropPlacement, FlipAxis, FocusDirection, LayoutSelection, MonitorTarget,
    RotationAngle, SwapTarget,
};
use serde::{Deserialize, Serialize};

/// Target XKB keyboard layout selection for [`ShellAction::SwitchXkbLayout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum XkbLayoutTarget {
    /// Cycle forward to the next configured XKB layout.
    Next,
    /// Cycle backward to the previous configured XKB layout.
    Prev,
    /// Select a specific 0-based XKB layout index.
    Index(u32),
}

/// Unified action dispatched by keybindings, hardware switches, and IPC requests.
///
/// Wraps [`CoreAction`] (handled synchronously by `leaf-core`) alongside shell-level
/// actions handled by the compositor process (spawning commands, reloading config,
/// mode switching, output power/enablement, XKB layout switching, exiting).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "payload", rename_all = "kebab-case")]
pub enum ShellAction {
    /// Window-management action forwarded directly to `leaf-core`.
    Core(CoreAction),
    /// Spawn a child process (`argv[0]` is executable, `argv[1..]` are arguments).
    Spawn { argv: Vec<String> },
    /// Atomically reload the declarative KDL configuration file.
    ReloadConfig,
    /// Gracefully exit the compositor session.
    Exit,
    /// Switch the keybinding engine to a named mode (e.g. `"default"`, `"layout"`, `"visual"`, `"resize"`).
    EnterMode { name: String },
    /// Latch Quasi-Normal into hands-free Latched Normal mode, preserving selection, depth, submode, and mark.
    LatchNormal,
    /// Step back one level in the mode stack (`visual`/`resize` -> `normal` -> `default`).
    StepBackMode,
    /// Enable a named output (e.g. `"eDP-1"` on lid open).
    OutputEnable { name: String },
    /// Disable a named output (e.g. `"eDP-1"` on lid close).
    OutputDisable { name: String },
    /// Toggle a named output between enabled and disabled.
    OutputToggle { name: String },
    /// Mirror `output` from `source` (`Some(source_name)`), or stop mirroring (`None`).
    OutputMirror {
        output: String,
        source: Option<String>,
    },
    /// Switch the active XKB keyboard layout (`next`, `prev`, or explicit 0-based index).
    SwitchXkbLayout { target: XkbLayoutTarget },
}

impl From<CoreAction> for ShellAction {
    fn from(action: CoreAction) -> Self {
        Self::Core(action)
    }
}

/// Format a [`ShellAction`] as a concise, human-readable label matching `leaf`'s KDL action names.
#[must_use]
pub fn format_shell_action(action: &ShellAction) -> String {
    match action {
        ShellAction::Core(core) => format_core_action(core),
        ShellAction::Spawn { argv } => {
            if argv.is_empty() {
                "spawn".to_string()
            } else {
                let args: Vec<String> = argv.iter().map(|arg| format_spawn_arg(arg)).collect();
                format!("spawn {}", args.join(" "))
            }
        }
        ShellAction::ReloadConfig => "reload-config".to_string(),
        ShellAction::Exit => "exit".to_string(),
        ShellAction::EnterMode { name } => format!("enter-mode {name}"),
        ShellAction::LatchNormal => "latch-normal".to_string(),
        ShellAction::StepBackMode => "step-back-mode".to_string(),
        ShellAction::OutputEnable { name } => format!("output-enable {name}"),
        ShellAction::OutputDisable { name } => format!("output-disable {name}"),
        ShellAction::OutputToggle { name } => format!("output-toggle {name}"),
        ShellAction::OutputMirror { output, source } => match source {
            Some(src) => format!("output-mirror {output} {src}"),
            None => format!("output-mirror {output} off"),
        },
        ShellAction::SwitchXkbLayout { target } => match target {
            XkbLayoutTarget::Next => "switch-xkb-layout next".to_string(),
            XkbLayoutTarget::Prev => "switch-xkb-layout prev".to_string(),
            XkbLayoutTarget::Index(idx) => format!("switch-xkb-layout {idx}"),
        },
    }
}

fn format_spawn_arg(arg: &str) -> String {
    if arg.is_empty() || arg.chars().any(char::is_whitespace) {
        format!("{arg:?}")
    } else {
        arg.to_string()
    }
}

fn format_direction(dir: Direction) -> &'static str {
    match dir {
        Direction::North => "north",
        Direction::South => "south",
        Direction::East => "east",
        Direction::West => "west",
    }
}

fn format_monitor_target(target: &MonitorTarget) -> String {
    match target {
        MonitorTarget::Direction(dir) => format_direction(*dir).to_string(),
        MonitorTarget::Next => "next".to_string(),
        MonitorTarget::Prev => "prev".to_string(),
        MonitorTarget::Name(name) => name.clone(),
    }
}

fn format_core_action(action: &CoreAction) -> String {
    match action {
        CoreAction::Focus { direction } => match direction {
            FocusDirection::North => "focus-direction north".to_string(),
            FocusDirection::South => "focus-direction south".to_string(),
            FocusDirection::East => "focus-direction east".to_string(),
            FocusDirection::West => "focus-direction west".to_string(),
            FocusDirection::Next => "focus-next".to_string(),
            FocusDirection::Prev => "focus-prev".to_string(),
            FocusDirection::Parent => "focus-parent".to_string(),
            FocusDirection::Child => "focus-child".to_string(),
            FocusDirection::Tiled => "focus-tiled".to_string(),
            FocusDirection::Floating => "focus-floating".to_string(),
            FocusDirection::ToggleLayer => "focus-layer-toggle".to_string(),
        },
        CoreAction::FocusUrgent => "focus-urgent".to_string(),
        CoreAction::SelectExtend { direction } => {
            format!("select-extend {}", format_direction(*direction))
        }
        CoreAction::SelectShrink => "select-shrink".to_string(),
        CoreAction::InsertReceptacle => "insert-receptacle".to_string(),
        CoreAction::KillReceptacles => "kill-receptacles".to_string(),
        CoreAction::Swap { target, .. } => match target {
            SwapTarget::Direction(dir) => format!("swap {}", format_direction(*dir)),
            SwapTarget::Biggest => "swap biggest".to_string(),
            SwapTarget::Last => "swap last".to_string(),
        },
        CoreAction::Move { direction, .. } => format!("move {}", format_direction(*direction)),
        CoreAction::Rotate { angle, .. } => {
            let deg = match angle {
                RotationAngle::Deg90 => 90,
                RotationAngle::Deg180 => 180,
                RotationAngle::Deg270 => 270,
            };
            format!("rotate {deg}")
        }
        CoreAction::Flip { axis, .. } => match axis {
            FlipAxis::Horizontal => "flip horizontal".to_string(),
            FlipAxis::Vertical => "flip vertical".to_string(),
        },
        CoreAction::Balance { .. } => "balance".to_string(),
        CoreAction::Equalize { .. } => "equalize".to_string(),
        CoreAction::Resize {
            direction,
            delta_px,
            ..
        } => format!("resize {} {delta_px}", format_direction(*direction)),
        CoreAction::SetSplitDividers { .. } => "set-split-dividers".to_string(),
        CoreAction::RepositionNode { placement, .. } => match placement {
            DropPlacement::Swap => "reposition-node swap".to_string(),
            DropPlacement::Split(dir) => format!("reposition-node {}", format_direction(*dir)),
        },
        CoreAction::MoveFloating { dx, dy, .. } => format!("move-floating {dx} {dy}"),
        CoreAction::SetFloatingRect { .. } => "set-floating-rect".to_string(),
        CoreAction::Close { .. } => "close-window".to_string(),
        CoreAction::ToggleFloating { .. } => "toggle-floating".to_string(),
        CoreAction::ToggleFullscreen { .. } => "toggle-fullscreen".to_string(),
        CoreAction::FocusWorkspace { name } => format!("workspace {name}"),
        CoreAction::FocusWorkspaceNext => "workspace-next".to_string(),
        CoreAction::FocusWorkspacePrev => "workspace-prev".to_string(),
        CoreAction::MoveWorkspaceToOutput { target } => {
            format!("move-workspace-to-output {}", format_monitor_target(target))
        }
        CoreAction::MoveToWorkspace { name, .. } => format!("move-to-workspace {name}"),
        CoreAction::SetLayout { selection } => match selection {
            LayoutSelection::Tiled => "layout tiled".to_string(),
            LayoutSelection::Monocle => "layout monocle".to_string(),
            LayoutSelection::Toggle => "toggle-monocle".to_string(),
        },
        CoreAction::FocusMonitor { target } => {
            format!("focus-monitor {}", format_monitor_target(target))
        }
        CoreAction::AddOneShotRule { .. } => "add-one-shot-rule".to_string(),
        CoreAction::ClearOneShotRules => "clear-one-shot-rules".to_string(),
        CoreAction::ToggleMark => "toggle-mark".to_string(),
        CoreAction::ClearMark => "clear-mark".to_string(),
        CoreAction::SwapWithMark => "swap-mark".to_string(),
        CoreAction::MoveMarkToFocused => "move-mark".to_string(),
        CoreAction::OpenReceptacle { direction } => {
            format!("open-receptacle {}", format_direction(*direction))
        }
        CoreAction::CollapseToLeaf => "collapse-to-leaf".to_string(),
        CoreAction::FocusMru => "focus-mru".to_string(),
        CoreAction::VisualStart => "visual-start".to_string(),
        CoreAction::VisualMove { direction } => {
            format!("visual-move {}", format_direction(*direction))
        }
        CoreAction::VisualExit => "visual-exit".to_string(),
        CoreAction::ResizeAutoEdge => "resize-auto-edge".to_string(),
        CoreAction::ResizeSelectEdge { direction } => {
            format!("resize-select-edge {}", format_direction(*direction))
        }
        CoreAction::ResizePushEdge {
            direction,
            delta_px,
        } => format!(
            "resize-push-edge {} {delta_px}",
            format_direction(*direction)
        ),
        CoreAction::ResizeExit => "resize-exit".to_string(),
        CoreAction::SetFocusTarget { .. } => "set-focus-target".to_string(),
        CoreAction::RingToggle => "ring-toggle".to_string(),
        CoreAction::RingToggleWindow { .. } => "ring-toggle-window".to_string(),
        CoreAction::RingPrev => "ring-prev".to_string(),
        CoreAction::RingNext => "ring-next".to_string(),
        CoreAction::HudToggle => "hud-toggle".to_string(),
        CoreAction::HudToggleWindow { .. } => "hud-toggle-window".to_string(),
        CoreAction::SetHudOutput { output_name, .. } => format!("set-hud-output {output_name}"),
    }
}
