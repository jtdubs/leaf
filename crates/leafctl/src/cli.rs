//! Command-line interface definitions and conversions into `leaf-ipc` requests.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use leaf_config::OutputMode;
use leaf_core::{
    CoreAction, Direction, FlipAxis, FocusDirection, InhibitIdleRule, LayoutSelection,
    MonitorTarget, NodeId, NodeSelector, Point, Rect, RotationAngle, RuleAction, RuleMatcher, Size,
    SwapTarget, WindowBorder, WindowId, WindowRule, WindowType,
};
use leaf_ipc::{EventKind, OutputModeSpec, Query, Request, ShellAction, XkbLayoutTarget};

/// `leafctl` — IPC client and offline config validator for the `leaf` Wayland compositor.
#[derive(Debug, Parser)]
#[command(name = "leafctl", version = leaf_ipc::VERSION_STRING, about)]
pub struct Cli {
    /// Override the compositor IPC Unix socket path (defaults to $LEAF_SOCKET or
    /// $XDG_RUNTIME_DIR/leaf-$WAYLAND_DISPLAY.sock).
    #[arg(long, global = true, value_name = "PATH")]
    pub socket: Option<PathBuf>,

    /// Output machine-readable JSON instead of human-readable text.
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Interrogate live compositor state without mutating it.
    Query(QueryArgs),
    /// Manipulate tiling tree nodes and windows.
    Node(NodeArgs),
    /// Manage workspaces and layouts.
    Workspace(WorkspaceArgs),
    /// Manage the global Ring overlay.
    Ring(RingArgs),
    /// Manage the monitor-anchored HUD overlay.
    Hud(HudArgs),
    /// Manage monitor focus.
    Monitor(MonitorArgs),
    /// Manage outputs (enable/disable/toggle, mirroring/cloning, and virtual outputs).
    Output(OutputArgs),
    /// Manage input devices and XKB keyboard layouts.
    Input(InputArgs),
    /// Manage ephemeral runtime window rules.
    Rule(RuleArgs),
    /// Save and restore workspace layouts.
    Layout(LayoutArgs),
    /// Launch a command through the compositor's session environment.
    Spawn(SpawnArgs),
    /// Atomically reload the declarative KDL configuration file.
    Reload,
    /// Gracefully exit the compositor session.
    Exit,
    /// Subscribe to a live stream of compositor events.
    Subscribe(SubscribeArgs),
    /// Stream Waybar custom-module JSON for keybinding mode and monocle layout status.
    Waybar,
    /// Validate a KDL configuration file offline (no running compositor needed).
    Validate(ValidateArgs),
    /// Print `leafctl` and running `leaf` compositor versions.
    Version,
    /// Generate shell completion scripts for bash, zsh, or fish.
    Completions(CompletionsArgs),
    /// Generate the `leafctl(1)` man page into an output directory.
    Man(ManArgs),
}

#[derive(Debug, Args)]
pub struct SpawnArgs {
    /// Command and arguments to execute (flags after `<COMMAND>` are forwarded verbatim).
    #[arg(
        trailing_var_arg = true,
        allow_hyphen_values = true,
        required = true,
        value_name = "COMMAND"
    )]
    pub argv: Vec<String>,
}

#[derive(Debug, Args)]
pub struct QueryArgs {
    #[command(subcommand)]
    pub target: QueryCommand,
}

#[derive(Debug, Subcommand)]
pub enum QueryCommand {
    /// List connected monitors and their active workspaces.
    Monitors,
    /// List workspaces in the global pool.
    Workspaces,
    /// List managed windows.
    Windows {
        /// Restrict results to a single workspace by name.
        #[arg(long, value_name = "NAME")]
        workspace: Option<String>,
        /// Only include floating windows.
        #[arg(long)]
        floating: bool,
        /// Only include windows currently in the global Ring.
        #[arg(long)]
        ring: bool,
        /// Only include windows currently pinned in the HUD.
        #[arg(long)]
        hud: bool,
    },
    /// Show HUD visibility, focus, and pinned windows.
    Hud,
    /// Inspect the tiling tree of a workspace (defaults to the active workspace).
    Tree {
        /// Workspace name to inspect.
        #[arg(long, value_name = "NAME")]
        workspace: Option<String>,
    },
    /// Show the currently focused monitor, workspace, target, and window.
    Focused,
    /// Show active input device / keyboard XKB layout state.
    Inputs,
    /// Show the running compositor's version and build commit.
    Version,
    /// List live configured keybindings grouped by mode.
    Keybinds {
        /// Restrict results to a single keybinding mode by name.
        #[arg(long, value_name = "NAME")]
        mode: Option<String>,
    },
    /// Show rolling compositor frame-pacing and latency telemetry.
    Perf,
}

/// Optional explicit target override (`--node <id>` or `--window <id>`).
#[derive(Debug, Clone, Copy, Default, Args)]
pub struct TargetOverride {
    /// Target a specific tiling tree node by its opaque u64 ID.
    #[arg(long, global = true, value_name = "ID", conflicts_with = "window")]
    pub node: Option<u64>,

    /// Target a specific window by its opaque u64 ID.
    #[arg(long, global = true, value_name = "ID", conflicts_with = "node")]
    pub window: Option<u64>,
}

impl TargetOverride {
    #[must_use]
    pub fn to_selector(self) -> Option<NodeSelector> {
        if let Some(id) = self.node {
            Some(NodeSelector::Node(NodeId::from_ffi(id)))
        } else {
            self.window
                .map(|id| NodeSelector::Window(WindowId::from_ffi(id)))
        }
    }
}

#[derive(Debug, Args)]
pub struct NodeArgs {
    #[command(flatten)]
    pub target: TargetOverride,

    #[command(subcommand)]
    pub command: NodeCommand,
}

#[derive(Debug, Subcommand)]
pub enum NodeCommand {
    /// Move focus spatially, hierarchically, or between tiled/floating layers.
    Focus { direction: FocusDirectionArg },
    /// Extend the current selection along its parent split axis to form a contiguous slice.
    SelectExtend { direction: DirectionArg },
    /// Shrink the current slice or split selection toward the most recently used child.
    SelectShrink,
    /// Insert an empty receptacle at the focused target.
    InsertReceptacle,
    /// Open a new focused empty receptacle on the given side of the current selection.
    OpenReceptacle { direction: DirectionArg },
    /// Remove all empty receptacles on the active workspace.
    KillReceptacles,
    /// Toggle persistent mark on the focused selection (or clear any mark with `--clear`).
    Mark {
        /// Clear any active mark unconditionally.
        #[arg(long)]
        clear: bool,
    },
    /// Swap the target node with another node (or with the persistent mark via `--mark`).
    Swap {
        /// Swap target (`west|south|north|east|biggest|last`). Required unless `--mark` is passed.
        #[arg(conflicts_with = "mark", required_unless_present = "mark")]
        target: Option<SwapTargetArg>,
        /// Swap the focused selection with the persistent mark (consuming the mark).
        #[arg(long)]
        mark: bool,
    },
    /// Move the target node in a cardinal direction (or move the persistent mark into the focused receptacle via `--mark`).
    Move {
        /// Direction to move (`west|south|north|east`). Required unless `--mark` is passed.
        #[arg(conflicts_with = "mark", required_unless_present = "mark")]
        direction: Option<DirectionArg>,
        /// Move the persistent mark into the focused receptacle (consuming the mark).
        #[arg(long)]
        mark: bool,
    },
    /// Jump to the most recently focused other window in focus history.
    FocusMru,
    /// Jump to the most recently urgent active window across workspaces and monitors.
    FocusUrgent,
    /// Collapse an elevated split/slice selection back to its MRU leaf (preserving mark).
    Collapse,
    /// Rotate the target subtree clockwise by 90, 180, or 270 degrees.
    Rotate { angle: RotationAngleArg },
    /// Mirror the target subtree horizontally or vertically.
    Flip { axis: FlipAxisArg },
    /// Balance split ratios proportionally to subtree leaf counts.
    Balance,
    /// Reset split ratios to 0.5 across the target subtree.
    Equalize,
    /// Resize the target node's edge in logical pixels (positive or negative).
    Resize {
        direction: DirectionArg,
        #[arg(allow_hyphen_values = true, value_name = "DELTA_PX")]
        delta_px: i32,
    },
    /// Close the target window or receptacle.
    Close,
    /// Toggle floating state for the target window.
    ToggleFloating,
    /// Toggle fullscreen state for the target window.
    ToggleFullscreen,
}

#[derive(Debug, Args)]
pub struct WorkspaceArgs {
    #[command(subcommand)]
    pub command: WorkspaceCommand,
}

#[derive(Debug, Subcommand)]
pub enum WorkspaceCommand {
    /// Focus (or create) a named workspace on the focused monitor.
    Focus { name: String },
    /// Cycle focus to the next workspace in workspace order.
    Next,
    /// Cycle focus to the previous workspace in workspace order.
    Prev,
    /// Move the active workspace to another monitor (`west|south|north|east|next|prev|<name>`).
    MoveToOutput { target: String },
    /// Move the focused (or explicitly targeted) window to a named workspace.
    SendWindow {
        name: String,
        #[command(flatten)]
        target: TargetOverride,
    },
    /// Set or toggle the active workspace's layout mode.
    Layout { mode: LayoutSelectionArg },
}

#[derive(Debug, Args)]
pub struct RingArgs {
    #[command(subcommand)]
    pub command: RingCommand,
}

#[derive(Debug, Subcommand)]
pub enum RingCommand {
    /// Toggle the global Ring overlay (hide if visible on the focused monitor, or show/summon it here).
    Toggle,
    /// Toggle the focused (or explicitly targeted) window's membership in the Ring.
    ToggleWindow {
        #[command(flatten)]
        target: TargetOverride,
    },
    /// Rotate backward through the Ring and ensure it is visible and focused.
    Prev,
    /// Rotate forward through the Ring and ensure it is visible and focused.
    Next,
}

#[derive(Debug, Args)]
pub struct HudArgs {
    #[command(subcommand)]
    pub command: HudCommand,
}

#[derive(Debug, Subcommand)]
pub enum HudCommand {
    /// Toggle visibility of the monitor-anchored HUD overlay without stealing focus.
    Toggle,
    /// Pin or unpin the focused (or explicitly targeted) window in the HUD.
    ToggleWindow {
        #[command(flatten)]
        target: TargetOverride,
    },
}

#[derive(Debug, Args)]
pub struct MonitorArgs {
    #[command(subcommand)]
    pub command: MonitorCommand,
}

#[derive(Debug, Subcommand)]
pub enum MonitorCommand {
    /// Focus a monitor by direction (`west|south|north|east`), cycle (`next|prev`), or output name.
    Focus { target: String },
}

#[derive(Debug, Args)]
pub struct OutputArgs {
    #[command(subcommand)]
    pub command: OutputCommand,
}

#[derive(Debug, Subcommand)]
pub enum OutputCommand {
    /// Enable a named output (connector name, `output-device` friendly name, or virtual output).
    Enable {
        /// Output name to enable (e.g. `DP-1`, `desk-4k`, or `VIRTUAL-1`).
        name: String,
    },
    /// Disable a named output (detaching its viewport while keeping its workspace in the pool).
    Disable {
        /// Output name to disable (e.g. `DP-1`, `desk-4k`, or `VIRTUAL-1`).
        name: String,
    },
    /// Toggle a named output between enabled and disabled.
    Toggle {
        /// Output name to toggle (e.g. `DP-1`, `desk-4k`, or `VIRTUAL-1`).
        name: String,
    },
    /// Mirror `output` from `source`, or stop mirroring with `off` / `--off`.
    Mirror {
        /// Output connector name to configure as a mirror (e.g. `HDMI-A-1`).
        output: String,
        /// Source output connector name to mirror (e.g. `eDP-1`), or `off` to stop mirroring.
        #[arg(conflicts_with = "off", required_unless_present = "off")]
        source: Option<String>,
        /// Stop mirroring and restore `output` as an independent monitor.
        #[arg(long)]
        off: bool,
    },
    /// Create a runtime virtual output (auto-named `VIRTUAL-N` if `--name` is omitted).
    Create {
        /// Explicit virtual output name (defaults to `VIRTUAL-1`, `VIRTUAL-2`, ...).
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// Display mode as `<width>x<height>[@<hz>]` (e.g. `1920x1080@60` or `2560x1440`).
        #[arg(long, value_name = "WxH[@Hz]", value_parser = parse_output_mode_spec)]
        mode: Option<OutputModeSpec>,
        /// Output scale factor (e.g. `1.0`, `1.5`, `2.0`).
        #[arg(long, value_name = "FACTOR", value_parser = parse_positive_scale)]
        scale: Option<f64>,
        /// Logical output position as `<x>,<y>` (supports negative coordinates, e.g. `-1920,0`).
        #[arg(long, value_name = "X,Y", allow_hyphen_values = true, value_parser = parse_point)]
        pos: Option<Point>,
    },
    /// Destroy a runtime virtual output by name.
    Destroy {
        /// Name of the virtual output to destroy (e.g. `VIRTUAL-1`).
        name: String,
    },
}

#[derive(Debug, Args)]
pub struct InputArgs {
    #[command(subcommand)]
    pub command: InputCommand,
}

#[derive(Debug, Subcommand)]
pub enum InputCommand {
    /// Switch the active XKB keyboard layout (`next`, `prev`, or 0-based layout index).
    SwitchLayout {
        /// Target layout (`next`, `prev`, or a 0-based layout index like `0`, `1`).
        target: String,
    },
}

#[derive(Debug, Args)]
pub struct RuleArgs {
    #[command(subcommand)]
    pub command: RuleCommand,
}

#[derive(Debug, Subcommand)]
pub enum RuleCommand {
    /// Add an ephemeral one-shot window rule evaluated on the next matching window.
    Add(Box<RuleAddArgs>),
    /// List configured static rules and active ephemeral one-shot rules.
    List,
    /// Clear all pending ephemeral one-shot window rules.
    Clear,
}

#[derive(Debug, Args)]
pub struct RuleAddArgs {
    /// Mark the rule as one-shot (all runtime IPC rules are one-shot).
    #[arg(long)]
    pub one_shot: bool,
    /// Match window `app_id` against a regular expression.
    #[arg(long, value_name = "REGEX")]
    pub app_id: Option<String>,
    /// Match window `title` against a regular expression.
    #[arg(long, value_name = "REGEX")]
    pub title: Option<String>,
    /// Match window `class` (XWayland / `app_id`) against a regular expression.
    #[arg(long, value_name = "REGEX")]
    pub class: Option<String>,
    /// Match window `instance` against a regular expression.
    #[arg(long, value_name = "REGEX")]
    pub instance: Option<String>,
    /// Match window `role` against a regular expression.
    #[arg(long, value_name = "REGEX")]
    pub role: Option<String>,
    /// Match window `tag` (`xdg_toplevel_tag_v1`) against a regular expression.
    #[arg(long, value_name = "REGEX")]
    pub tag: Option<String>,
    /// Match normalized window type.
    #[arg(long, value_name = "TYPE")]
    pub window_type: Option<WindowTypeArg>,
    /// Match XWayland status (`true` or `false`).
    #[arg(long, value_name = "BOOL")]
    pub xwayland: Option<bool>,
    /// Float the matched window.
    #[arg(long)]
    pub floating: bool,
    /// Fullscreen the matched window.
    #[arg(long)]
    pub fullscreen: bool,
    /// Start the matched window directly in the global Ring.
    #[arg(long, conflicts_with = "hud")]
    pub ring: bool,
    /// Start the matched window directly in the monitor-anchored HUD.
    #[arg(long, conflicts_with = "ring")]
    pub hud: bool,
    /// Control whether the matched window receives focus (`true` or `false`).
    #[arg(long, value_name = "BOOL")]
    pub focus: Option<bool>,
    /// Initial floating size as `<width>x<height>` (e.g. `800x600`).
    #[arg(long, value_name = "WxH", value_parser = parse_size)]
    pub size: Option<Size>,
    /// Initial floating rectangle as `<x>,<y>,<width>x<height>` (e.g. `100,50,800x600`).
    #[arg(long, value_name = "X,Y,WxH", allow_hyphen_values = true, value_parser = parse_floating_rect)]
    pub floating_rect: Option<Rect>,
    /// Per-window border override (`none` or a non-negative integer pixel width).
    #[arg(long, value_name = "NONE|PX", value_parser = parse_window_border)]
    pub border: Option<WindowBorder>,
    /// Per-window idle-inhibition policy (`none`, `visible`, `focus`, `fullscreen`, or `open`).
    #[arg(long, value_name = "MODE")]
    pub inhibit_idle: Option<InhibitIdleArg>,
    /// Place the matched window on the named workspace.
    #[arg(long, value_name = "NAME")]
    pub workspace: Option<String>,
    /// Place the matched window into a specific receptacle node ID.
    #[arg(long, value_name = "ID")]
    pub receptacle: Option<u64>,
}

#[derive(Debug, Args)]
pub struct LayoutArgs {
    #[command(subcommand)]
    pub command: LayoutCommand,
}

#[derive(Debug, Subcommand)]
pub enum LayoutCommand {
    /// Export workspace layout(s) as pretty JSON to stdout.
    Save {
        /// Export a specific workspace by name (defaults to the active workspace).
        #[arg(long, value_name = "NAME", conflicts_with = "all")]
        workspace: Option<String>,
        /// Export all workspaces in the session.
        #[arg(long, conflicts_with = "workspace")]
        all: bool,
        /// Record each window's process cmdline and working directory for `--spawn` restore.
        #[arg(long)]
        with_apps: bool,
    },
    /// Restore a saved layout JSON template from `--file` or stdin.
    Restore {
        /// Override the target workspace name (only valid for single-workspace templates).
        #[arg(long, value_name = "NAME")]
        workspace: Option<String>,
        /// Path to a saved layout JSON file (reads from stdin if omitted).
        #[arg(long, value_name = "PATH")]
        file: Option<PathBuf>,
        /// Spawn recorded applications from the template.
        #[arg(long)]
        spawn: bool,
        /// Replace existing contents of non-empty target workspace(s).
        #[arg(long)]
        replace: bool,
    },
}

#[derive(Debug, Args)]
pub struct SubscribeArgs {
    /// Event categories to subscribe to (`monitor`, `workspace`, `focus`, `window`, `mode`, or `all`).
    #[arg(required = true, num_args = 1..)]
    pub events: Vec<EventKindArg>,
}

#[derive(Debug, Args)]
pub struct ValidateArgs {
    /// Path to the KDL configuration file (defaults to $XDG_CONFIG_HOME/leaf/config.kdl
    /// or ~/.config/leaf/config.kdl).
    #[arg(long, value_name = "PATH")]
    pub config: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct CompletionsArgs {
    /// Target shell to generate completions for.
    #[arg(value_enum)]
    pub shell: CompletionShell,
}

#[derive(Debug, Args)]
pub struct ManArgs {
    /// Output directory where generated man pages will be written.
    #[arg(value_name = "OUT_DIR")]
    pub out_dir: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CompletionShell {
    Bash,
    Zsh,
    Fish,
}

impl From<CompletionShell> for Shell {
    fn from(shell: CompletionShell) -> Self {
        match shell {
            CompletionShell::Bash => Self::Bash,
            CompletionShell::Zsh => Self::Zsh,
            CompletionShell::Fish => Self::Fish,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum DirectionArg {
    #[value(alias = "left")]
    West,
    #[value(alias = "down")]
    South,
    #[value(alias = "up")]
    North,
    #[value(alias = "right")]
    East,
}

impl From<DirectionArg> for Direction {
    fn from(arg: DirectionArg) -> Self {
        match arg {
            DirectionArg::West => Self::West,
            DirectionArg::South => Self::South,
            DirectionArg::North => Self::North,
            DirectionArg::East => Self::East,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum FocusDirectionArg {
    #[value(alias = "left")]
    West,
    #[value(alias = "down")]
    South,
    #[value(alias = "up")]
    North,
    #[value(alias = "right")]
    East,
    Next,
    Prev,
    Parent,
    Child,
    Tiled,
    Floating,
    ToggleLayer,
}

impl From<FocusDirectionArg> for FocusDirection {
    fn from(arg: FocusDirectionArg) -> Self {
        match arg {
            FocusDirectionArg::West => Self::West,
            FocusDirectionArg::South => Self::South,
            FocusDirectionArg::North => Self::North,
            FocusDirectionArg::East => Self::East,
            FocusDirectionArg::Next => Self::Next,
            FocusDirectionArg::Prev => Self::Prev,
            FocusDirectionArg::Parent => Self::Parent,
            FocusDirectionArg::Child => Self::Child,
            FocusDirectionArg::Tiled => Self::Tiled,
            FocusDirectionArg::Floating => Self::Floating,
            FocusDirectionArg::ToggleLayer => Self::ToggleLayer,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum SwapTargetArg {
    #[value(alias = "left")]
    West,
    #[value(alias = "down")]
    South,
    #[value(alias = "up")]
    North,
    #[value(alias = "right")]
    East,
    Biggest,
    Last,
}

impl From<SwapTargetArg> for SwapTarget {
    fn from(arg: SwapTargetArg) -> Self {
        match arg {
            SwapTargetArg::West => Self::Direction(Direction::West),
            SwapTargetArg::South => Self::Direction(Direction::South),
            SwapTargetArg::North => Self::Direction(Direction::North),
            SwapTargetArg::East => Self::Direction(Direction::East),
            SwapTargetArg::Biggest => Self::Biggest,
            SwapTargetArg::Last => Self::Last,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum RotationAngleArg {
    #[value(name = "90")]
    Deg90,
    #[value(name = "180")]
    Deg180,
    #[value(name = "270")]
    Deg270,
}

impl From<RotationAngleArg> for RotationAngle {
    fn from(arg: RotationAngleArg) -> Self {
        match arg {
            RotationAngleArg::Deg90 => Self::Deg90,
            RotationAngleArg::Deg180 => Self::Deg180,
            RotationAngleArg::Deg270 => Self::Deg270,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum FlipAxisArg {
    Horizontal,
    Vertical,
}

impl From<FlipAxisArg> for FlipAxis {
    fn from(arg: FlipAxisArg) -> Self {
        match arg {
            FlipAxisArg::Horizontal => Self::Horizontal,
            FlipAxisArg::Vertical => Self::Vertical,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum LayoutSelectionArg {
    Tiled,
    Monocle,
    Toggle,
}

impl From<LayoutSelectionArg> for LayoutSelection {
    fn from(arg: LayoutSelectionArg) -> Self {
        match arg {
            LayoutSelectionArg::Tiled => Self::Tiled,
            LayoutSelectionArg::Monocle => Self::Monocle,
            LayoutSelectionArg::Toggle => Self::Toggle,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum WindowTypeArg {
    Normal,
    Dialog,
    Utility,
    Popup,
    Splash,
    Toolbar,
}

impl From<WindowTypeArg> for WindowType {
    fn from(arg: WindowTypeArg) -> Self {
        match arg {
            WindowTypeArg::Normal => Self::Normal,
            WindowTypeArg::Dialog => Self::Dialog,
            WindowTypeArg::Utility => Self::Utility,
            WindowTypeArg::Popup => Self::Popup,
            WindowTypeArg::Splash => Self::Splash,
            WindowTypeArg::Toolbar => Self::Toolbar,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum InhibitIdleArg {
    None,
    Visible,
    Focus,
    Fullscreen,
    Open,
}

impl From<InhibitIdleArg> for InhibitIdleRule {
    fn from(arg: InhibitIdleArg) -> Self {
        match arg {
            InhibitIdleArg::None => Self::None,
            InhibitIdleArg::Visible => Self::Visible,
            InhibitIdleArg::Focus => Self::Focus,
            InhibitIdleArg::Fullscreen => Self::Fullscreen,
            InhibitIdleArg::Open => Self::Open,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum EventKindArg {
    Monitor,
    Workspace,
    Focus,
    Window,
    Mode,
    All,
}

/// Expand CLI event kinds (including `all`) into a deduplicated list of [`EventKind`].
#[must_use]
pub fn expand_event_kinds(args: &[EventKindArg]) -> Vec<EventKind> {
    let mut out = Vec::new();
    let mut push_unique = |kind: EventKind| {
        if !out.contains(&kind) {
            out.push(kind);
        }
    };

    for &arg in args {
        match arg {
            EventKindArg::Monitor => push_unique(EventKind::Monitor),
            EventKindArg::Workspace => push_unique(EventKind::Workspace),
            EventKindArg::Focus => push_unique(EventKind::Focus),
            EventKindArg::Window => push_unique(EventKind::Window),
            EventKindArg::Mode => push_unique(EventKind::Mode),
            EventKindArg::All => {
                for kind in [
                    EventKind::Monitor,
                    EventKind::Workspace,
                    EventKind::Focus,
                    EventKind::Window,
                    EventKind::Mode,
                ] {
                    push_unique(kind);
                }
            }
        }
    }
    out
}

/// Parse a `monitor focus` target string into a [`MonitorTarget`].
#[must_use]
pub fn parse_monitor_target(raw: &str) -> MonitorTarget {
    match raw {
        "west" | "left" => MonitorTarget::Direction(Direction::West),
        "south" | "down" => MonitorTarget::Direction(Direction::South),
        "north" | "up" => MonitorTarget::Direction(Direction::North),
        "east" | "right" => MonitorTarget::Direction(Direction::East),
        "next" => MonitorTarget::Next,
        "prev" => MonitorTarget::Prev,
        other => MonitorTarget::Name(other.to_string()),
    }
}

/// Convert a [`QueryCommand`] into a wire [`Query`].
#[must_use]
pub fn query_from_command(cmd: QueryCommand) -> Query {
    match cmd {
        QueryCommand::Monitors => Query::Monitors,
        QueryCommand::Workspaces => Query::Workspaces,
        QueryCommand::Windows {
            workspace,
            floating,
            ring,
            hud,
        } => Query::Windows {
            workspace,
            floating_only: floating,
            ring_only: ring,
            hud_only: hud,
        },
        QueryCommand::Hud => Query::Hud,
        QueryCommand::Tree { workspace } => Query::Tree { workspace },
        QueryCommand::Focused => Query::Focused,
        QueryCommand::Inputs => Query::Inputs,
        QueryCommand::Version => Query::Version,
        QueryCommand::Keybinds { mode } => Query::Keybinds { mode },
        QueryCommand::Perf => Query::Perf,
    }
}

/// Convert a [`NodeArgs`] command into a wire [`Request`].
pub fn request_from_node(args: NodeArgs) -> Result<Request, String> {
    let selector = args.target.to_selector();
    let reject_selector = |subcmd: &str| -> Result<(), String> {
        if selector.is_some() {
            return Err(format!(
                "--node/--window cannot be used with 'node {subcmd}'"
            ));
        }
        Ok(())
    };

    let core = match args.command {
        NodeCommand::Focus { direction } => {
            reject_selector("focus")?;
            CoreAction::Focus {
                direction: direction.into(),
            }
        }
        NodeCommand::SelectExtend { direction } => {
            reject_selector("select-extend")?;
            CoreAction::SelectExtend {
                direction: direction.into(),
            }
        }
        NodeCommand::SelectShrink => {
            reject_selector("select-shrink")?;
            CoreAction::SelectShrink
        }
        NodeCommand::InsertReceptacle => {
            reject_selector("insert-receptacle")?;
            CoreAction::InsertReceptacle
        }
        NodeCommand::OpenReceptacle { direction } => {
            reject_selector("open-receptacle")?;
            CoreAction::OpenReceptacle {
                direction: direction.into(),
            }
        }
        NodeCommand::KillReceptacles => {
            reject_selector("kill-receptacles")?;
            CoreAction::KillReceptacles
        }
        NodeCommand::Mark { clear } => {
            reject_selector("mark")?;
            if clear {
                CoreAction::ClearMark
            } else {
                CoreAction::ToggleMark
            }
        }
        NodeCommand::Swap { target, mark } => {
            if mark {
                reject_selector("swap --mark")?;
                CoreAction::SwapWithMark
            } else {
                let target = target
                    .ok_or_else(|| "swap requires a target direction or --mark".to_string())?;
                CoreAction::Swap {
                    target: target.into(),
                    source: selector,
                }
            }
        }
        NodeCommand::Move { direction, mark } => {
            if mark {
                reject_selector("move --mark")?;
                CoreAction::MoveMarkToFocused
            } else {
                let direction =
                    direction.ok_or_else(|| "move requires a direction or --mark".to_string())?;
                CoreAction::Move {
                    direction: direction.into(),
                    target: selector,
                }
            }
        }
        NodeCommand::FocusMru => {
            reject_selector("focus-mru")?;
            CoreAction::FocusMru
        }
        NodeCommand::FocusUrgent => {
            reject_selector("focus-urgent")?;
            CoreAction::FocusUrgent
        }
        NodeCommand::Collapse => {
            reject_selector("collapse")?;
            CoreAction::CollapseToLeaf
        }
        NodeCommand::Rotate { angle } => CoreAction::Rotate {
            angle: angle.into(),
            target: selector,
        },
        NodeCommand::Flip { axis } => CoreAction::Flip {
            axis: axis.into(),
            target: selector,
        },
        NodeCommand::Balance => CoreAction::Balance { target: selector },
        NodeCommand::Equalize => CoreAction::Equalize { target: selector },
        NodeCommand::Resize {
            direction,
            delta_px,
        } => CoreAction::Resize {
            direction: direction.into(),
            delta_px,
            target: selector,
        },
        NodeCommand::Close => CoreAction::Close { target: selector },
        NodeCommand::ToggleFloating => CoreAction::ToggleFloating { target: selector },
        NodeCommand::ToggleFullscreen => CoreAction::ToggleFullscreen { target: selector },
    };
    Ok(Request::Action(ShellAction::Core(core)))
}

/// Convert a [`WorkspaceCommand`] into a wire [`Request`].
#[must_use]
pub fn request_from_workspace(cmd: WorkspaceCommand) -> Request {
    let core = match cmd {
        WorkspaceCommand::Focus { name } => CoreAction::FocusWorkspace { name },
        WorkspaceCommand::Next => CoreAction::FocusWorkspaceNext,
        WorkspaceCommand::Prev => CoreAction::FocusWorkspacePrev,
        WorkspaceCommand::MoveToOutput { target } => CoreAction::MoveWorkspaceToOutput {
            target: parse_monitor_target(&target),
        },
        WorkspaceCommand::SendWindow { name, target } => CoreAction::MoveToWorkspace {
            name,
            target: target.to_selector(),
        },
        WorkspaceCommand::Layout { mode } => CoreAction::SetLayout {
            selection: mode.into(),
        },
    };
    Request::Action(ShellAction::Core(core))
}

/// Convert a [`RingCommand`] into a wire [`Request`].
#[must_use]
pub fn request_from_ring(cmd: RingCommand) -> Request {
    let core = match cmd {
        RingCommand::Toggle => CoreAction::RingToggle,
        RingCommand::ToggleWindow { target } => CoreAction::RingToggleWindow {
            target: target.to_selector(),
        },
        RingCommand::Prev => CoreAction::RingPrev,
        RingCommand::Next => CoreAction::RingNext,
    };
    Request::Action(ShellAction::Core(core))
}

/// Convert a [`HudCommand`] into a wire [`Request`].
#[must_use]
pub fn request_from_hud(cmd: HudCommand) -> Request {
    let core = match cmd {
        HudCommand::Toggle => CoreAction::HudToggle,
        HudCommand::ToggleWindow { target } => CoreAction::HudToggleWindow {
            target: target.to_selector(),
        },
    };
    Request::Action(ShellAction::Core(core))
}

/// Convert a [`MonitorCommand`] into a wire [`Request`].
#[must_use]
pub fn request_from_monitor(cmd: MonitorCommand) -> Request {
    let core = match cmd {
        MonitorCommand::Focus { target } => CoreAction::FocusMonitor {
            target: parse_monitor_target(&target),
        },
    };
    Request::Action(ShellAction::Core(core))
}

/// Convert an [`OutputCommand`] into a wire [`Request`].
#[must_use]
pub fn request_from_output(cmd: OutputCommand) -> Request {
    match cmd {
        OutputCommand::Enable { name } => Request::Action(ShellAction::OutputEnable { name }),
        OutputCommand::Disable { name } => Request::Action(ShellAction::OutputDisable { name }),
        OutputCommand::Toggle { name } => Request::Action(ShellAction::OutputToggle { name }),
        OutputCommand::Mirror {
            output,
            source,
            off,
        } => {
            let source = if off || source.as_deref() == Some("off") {
                None
            } else {
                source
            };
            Request::Action(ShellAction::OutputMirror { output, source })
        }
        OutputCommand::Create {
            name,
            mode,
            scale,
            pos,
        } => Request::OutputCreate {
            name,
            mode,
            scale,
            position: pos,
        },
        OutputCommand::Destroy { name } => Request::OutputDestroy { name },
    }
}

fn parse_output_mode_spec(raw: &str) -> Result<OutputModeSpec, String> {
    if raw.eq_ignore_ascii_case("preferred") {
        return Err(
            "mode 'preferred' is not valid for `output create`: specify an explicit <width>x<height>[@<refresh_hz>] mode"
                .to_string(),
        );
    }
    let mode = OutputMode::parse(raw).map_err(|err| err.to_string())?;
    let refresh_mhz = match mode.refresh_hz {
        Some(hz) => {
            let mhz = (hz * 1000.0).round();
            if !mhz.is_finite() || mhz < 1.0 || mhz > f64::from(u32::MAX) {
                return Err(format!("invalid refresh rate in output mode '{raw}'"));
            }
            Some(mhz as u32)
        }
        None => None,
    };
    Ok(OutputModeSpec {
        width: mode.width,
        height: mode.height,
        refresh_mhz,
    })
}

fn parse_positive_scale(raw: &str) -> Result<f64, String> {
    let scale: f64 = raw
        .parse()
        .map_err(|_| format!("invalid scale '{raw}': expected a positive number"))?;
    if !scale.is_finite() || scale <= 0.0 {
        return Err(format!(
            "scale must be a positive finite number (got {raw})"
        ));
    }
    Ok(scale)
}

fn parse_point(raw: &str) -> Result<Point, String> {
    let (x_str, y_str) = raw.split_once(',').ok_or_else(|| {
        format!("invalid position '{raw}': expected <x>,<y> (e.g. 1920,0 or -1920,0)")
    })?;
    let x: i32 = x_str
        .trim()
        .parse()
        .map_err(|_| format!("invalid x coordinate in position '{raw}'"))?;
    let y: i32 = y_str
        .trim()
        .parse()
        .map_err(|_| format!("invalid y coordinate in position '{raw}'"))?;
    Ok(Point::new(x, y))
}

/// Parse an `input switch-layout` target string (`next`, `prev`, or 0-based index).
pub fn parse_xkb_layout_target(raw: &str) -> Result<XkbLayoutTarget, String> {
    match raw {
        "next" => Ok(XkbLayoutTarget::Next),
        "prev" => Ok(XkbLayoutTarget::Prev),
        other => other.parse::<u32>().map(XkbLayoutTarget::Index).map_err(|_| {
            format!(
                "invalid XKB layout target '{other}': expected 'next', 'prev', or a non-negative layout index"
            )
        }),
    }
}

/// Convert an [`InputCommand`] into a wire [`Request`].
pub fn request_from_input(cmd: InputCommand) -> Result<Request, String> {
    match cmd {
        InputCommand::SwitchLayout { target } => {
            Ok(Request::Action(ShellAction::SwitchXkbLayout {
                target: parse_xkb_layout_target(&target)?,
            }))
        }
    }
}

/// Convert a [`RuleAddArgs`] into a validated [`WindowRule`].
pub fn rule_from_add_args(args: RuleAddArgs) -> Result<WindowRule, String> {
    let _ = args.one_shot; // Runtime IPC rules are always ephemeral one-shot rules.
    if args.ring && args.hud {
        return Err("rule cannot set both --ring and --hud".to_string());
    }
    let matcher = RuleMatcher {
        app_id: args.app_id,
        title: args.title,
        class: args.class,
        instance: args.instance,
        role: args.role,
        tag: args.tag,
        window_type: args.window_type.map(Into::into),
        is_xwayland: args.xwayland,
    };
    matcher.validate()?;
    if let Some(ref ws) = args.workspace
        && ws.trim().is_empty()
    {
        return Err("rule workspace name cannot be empty".to_string());
    }
    Ok(WindowRule {
        matcher,
        action: RuleAction {
            floating: args.floating.then_some(true),
            workspace: args.workspace,
            focus: args.focus,
            fullscreen: args.fullscreen.then_some(true),
            ring: args.ring.then_some(true),
            hud: args.hud.then_some(true),
            size: args.size,
            floating_rect: args.floating_rect,
            target_receptacle: args.receptacle.map(NodeId::from_ffi),
            border: args.border,
            inhibit_idle: args.inhibit_idle.map(Into::into),
        },
        one_shot: true,
    })
}

fn parse_size(raw: &str) -> Result<Size, String> {
    let Some((w_str, h_str)) = raw.split_once(['x', 'X']) else {
        return Err(format!(
            "invalid size '{raw}': expected <width>x<height> (e.g. 800x600)"
        ));
    };
    let width: i32 = w_str
        .parse()
        .map_err(|_| format!("invalid width '{w_str}' in size '{raw}'"))?;
    let height: i32 = h_str
        .parse()
        .map_err(|_| format!("invalid height '{h_str}' in size '{raw}'"))?;
    if width <= 0 || height <= 0 {
        return Err(format!("size '{raw}' must have positive width and height"));
    }
    Ok(Size::new(width, height))
}

fn parse_floating_rect(raw: &str) -> Result<Rect, String> {
    let parts: Vec<&str> = raw.split(',').collect();
    if parts.len() != 3 {
        return Err(format!(
            "invalid floating-rect '{raw}': expected <x>,<y>,<width>x<height> (e.g. 100,50,800x600)"
        ));
    }
    let x: i32 = parts[0]
        .parse()
        .map_err(|_| format!("invalid x '{}' in floating-rect '{raw}'", parts[0]))?;
    let y: i32 = parts[1]
        .parse()
        .map_err(|_| format!("invalid y '{}' in floating-rect '{raw}'", parts[1]))?;
    let size = parse_size(parts[2])?;
    Ok(Rect::new(x, y, size.width, size.height))
}

fn parse_window_border(raw: &str) -> Result<WindowBorder, String> {
    if raw.eq_ignore_ascii_case("none") {
        return Ok(WindowBorder::None);
    }
    let width: i32 = raw.parse().map_err(|_| {
        format!("invalid border '{raw}': expected 'none' or a non-negative integer pixel width")
    })?;
    if width < 0 {
        return Err(format!("border width must be non-negative (got {width})"));
    }
    Ok(WindowBorder::Pixel(width))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_node_commands_with_selectors_and_negative_resize() {
        let cli =
            Cli::try_parse_from(["leafctl", "node", "resize", "east", "-40", "--window", "9"])
                .expect("parse resize");
        let Command::Node(args) = cli.command else {
            panic!("expected node command");
        };
        let req = request_from_node(args).unwrap();
        assert_eq!(
            req,
            Request::Action(ShellAction::Core(CoreAction::Resize {
                direction: Direction::East,
                delta_px: -40,
                target: Some(NodeSelector::Window(WindowId::from_ffi(9))),
            }))
        );

        let cli = Cli::try_parse_from(["leafctl", "node", "rotate", "270", "--node", "42"])
            .expect("parse rotate");
        let Command::Node(args) = cli.command else {
            panic!("expected node command");
        };
        let req = request_from_node(args).unwrap();
        assert_eq!(
            req,
            Request::Action(ShellAction::Core(CoreAction::Rotate {
                angle: RotationAngle::Deg270,
                target: Some(NodeSelector::Node(NodeId::from_ffi(42))),
            }))
        );
    }

    #[test]
    fn targetless_node_subcommands_reject_selector() {
        for argv in [
            vec!["leafctl", "node", "focus", "west", "--node", "1"],
            vec!["leafctl", "node", "insert-receptacle", "--node", "3"],
            vec!["leafctl", "node", "kill-receptacles", "--window", "4"],
        ] {
            let cli = Cli::try_parse_from(argv).expect("parse targetless node cmd");
            let Command::Node(args) = cli.command else {
                panic!("expected node command");
            };
            assert!(request_from_node(args).is_err());
        }
    }

    #[test]
    fn parse_rule_add_and_size() {
        let cli = Cli::try_parse_from([
            "leafctl",
            "rule",
            "add",
            "--one-shot",
            "--app-id",
            "^pavucontrol$",
            "--floating",
            "--focus",
            "false",
            "--size",
            "640x480",
            "--workspace",
            "2",
            "--receptacle",
            "7",
        ])
        .expect("parse rule add");
        let Command::Rule(RuleArgs {
            command: RuleCommand::Add(add),
        }) = cli.command
        else {
            panic!("expected rule add");
        };
        let rule = rule_from_add_args(*add).expect("valid rule");
        assert!(rule.one_shot);
        assert_eq!(rule.matcher.app_id.as_deref(), Some("^pavucontrol$"));
        assert_eq!(rule.action.floating, Some(true));
        assert_eq!(rule.action.focus, Some(false));
        assert_eq!(rule.action.size, Some(Size::new(640, 480)));
        assert_eq!(rule.action.workspace.as_deref(), Some("2"));
        assert_eq!(rule.action.target_receptacle, Some(NodeId::from_ffi(7)));

        let bad_cli = Cli::try_parse_from(["leafctl", "rule", "add", "--app-id", "[unclosed"])
            .expect("parse invalid regex rule add");
        let Command::Rule(RuleArgs {
            command: RuleCommand::Add(bad_add),
        }) = bad_cli.command
        else {
            panic!("expected rule add");
        };
        assert!(rule_from_add_args(*bad_add).is_err());
    }

    #[test]
    fn monitor_target_parses_directions_cycle_and_name() {
        assert_eq!(
            parse_monitor_target("west"),
            MonitorTarget::Direction(Direction::West)
        );
        assert_eq!(parse_monitor_target("next"), MonitorTarget::Next);
        assert_eq!(parse_monitor_target("prev"), MonitorTarget::Prev);
        assert_eq!(
            parse_monitor_target("DP-1"),
            MonitorTarget::Name("DP-1".to_string())
        );
    }

    #[test]
    fn expand_event_kinds_deduplicates_and_expands_all() {
        let kinds =
            expand_event_kinds(&[EventKindArg::Focus, EventKindArg::Focus, EventKindArg::Mode]);
        assert_eq!(kinds, vec![EventKind::Focus, EventKind::Mode]);

        let all = expand_event_kinds(&[EventKindArg::All]);
        assert_eq!(all.len(), 5);
    }

    #[test]
    fn parse_layout_save_and_restore_flags() {
        use std::path::Path;

        let save = Cli::try_parse_from(["leafctl", "layout", "save", "--all", "--with-apps"])
            .expect("parse layout save");
        assert!(matches!(
            save.command,
            Command::Layout(LayoutArgs {
                command: LayoutCommand::Save {
                    workspace: None,
                    all: true,
                    with_apps: true,
                }
            })
        ));

        // --workspace and --all conflict.
        assert!(
            Cli::try_parse_from(["leafctl", "layout", "save", "--workspace", "1", "--all"])
                .is_err()
        );

        let restore = Cli::try_parse_from([
            "leafctl",
            "layout",
            "restore",
            "--workspace",
            "3",
            "--file",
            "/tmp/layout.json",
            "--spawn",
            "--replace",
        ])
        .expect("parse layout restore");
        assert!(matches!(
            restore.command,
            Command::Layout(LayoutArgs {
                command: LayoutCommand::Restore {
                    workspace: Some(ref w),
                    file: Some(ref p),
                    spawn: true,
                    replace: true,
                }
            }) if w == "3" && p == Path::new("/tmp/layout.json")
        ));
    }

    #[test]
    fn parse_interaction_model_node_commands() {
        let cases: &[(&[&str], CoreAction)] = &[
            (&["leafctl", "node", "mark"], CoreAction::ToggleMark),
            (
                &["leafctl", "node", "mark", "--clear"],
                CoreAction::ClearMark,
            ),
            (
                &["leafctl", "node", "open-receptacle", "north"],
                CoreAction::OpenReceptacle {
                    direction: Direction::North,
                },
            ),
            (
                &["leafctl", "node", "swap", "--mark"],
                CoreAction::SwapWithMark,
            ),
            (
                &["leafctl", "node", "move", "--mark"],
                CoreAction::MoveMarkToFocused,
            ),
            (&["leafctl", "node", "focus-mru"], CoreAction::FocusMru),
            (&["leafctl", "node", "collapse"], CoreAction::CollapseToLeaf),
        ];

        for (argv, expected) in cases {
            let cli = Cli::try_parse_from(*argv).expect("parse interaction command");
            let Command::Node(args) = cli.command else {
                panic!("expected node command for {argv:?}");
            };
            assert_eq!(
                request_from_node(args).unwrap(),
                Request::Action(ShellAction::Core(expected.clone()))
            );
        }

        // Passing both direction and --mark, or neither, should be rejected by clap.
        assert!(Cli::try_parse_from(["leafctl", "node", "swap", "west", "--mark"]).is_err());
        assert!(Cli::try_parse_from(["leafctl", "node", "move", "east", "--mark"]).is_err());
        assert!(Cli::try_parse_from(["leafctl", "node", "swap"]).is_err());
        assert!(Cli::try_parse_from(["leafctl", "node", "move"]).is_err());
    }

    #[test]
    fn direction_aliases_match_cardinal_directions() {
        let pairs = [
            ("north", "up"),
            ("south", "down"),
            ("west", "left"),
            ("east", "right"),
        ];

        let parse_node = |argv: &[&str]| -> Request {
            let cli = Cli::try_parse_from(argv).expect("parse node command");
            let Command::Node(args) = cli.command else {
                panic!("expected node command for {argv:?}");
            };
            request_from_node(args).expect("request_from_node")
        };

        for (cardinal, alias) in pairs {
            // FocusDirectionArg
            assert_eq!(
                parse_node(&["leafctl", "node", "focus", cardinal]),
                parse_node(&["leafctl", "node", "focus", alias]),
            );
            // DirectionArg (move, resize, select-extend, open-receptacle)
            assert_eq!(
                parse_node(&["leafctl", "node", "move", cardinal]),
                parse_node(&["leafctl", "node", "move", alias]),
            );
            assert_eq!(
                parse_node(&["leafctl", "node", "resize", cardinal, "20"]),
                parse_node(&["leafctl", "node", "resize", alias, "20"]),
            );
            assert_eq!(
                parse_node(&["leafctl", "node", "select-extend", cardinal]),
                parse_node(&["leafctl", "node", "select-extend", alias]),
            );
            assert_eq!(
                parse_node(&["leafctl", "node", "open-receptacle", cardinal]),
                parse_node(&["leafctl", "node", "open-receptacle", alias]),
            );
            // SwapTargetArg
            assert_eq!(
                parse_node(&["leafctl", "node", "swap", cardinal]),
                parse_node(&["leafctl", "node", "swap", alias]),
            );
            // MonitorTarget
            assert_eq!(parse_monitor_target(cardinal), parse_monitor_target(alias));
        }
    }

    #[test]
    fn parse_input_switch_layout_and_query_inputs() {
        for (arg, expected) in [
            ("next", XkbLayoutTarget::Next),
            ("prev", XkbLayoutTarget::Prev),
            ("0", XkbLayoutTarget::Index(0)),
            ("2", XkbLayoutTarget::Index(2)),
        ] {
            let cli = Cli::try_parse_from(["leafctl", "input", "switch-layout", arg])
                .expect("parse input switch-layout");
            let Command::Input(args) = cli.command else {
                panic!("expected input command");
            };
            assert_eq!(
                request_from_input(args.command).unwrap(),
                Request::Action(ShellAction::SwitchXkbLayout { target: expected })
            );
        }

        let bad = Cli::try_parse_from(["leafctl", "input", "switch-layout", "invalid"])
            .expect("clap parses string");
        let Command::Input(args) = bad.command else {
            panic!("expected input command");
        };
        assert!(request_from_input(args.command).is_err());

        let q = Cli::try_parse_from(["leafctl", "query", "inputs", "--json"])
            .expect("parse query inputs");
        assert!(q.json);
        let Command::Query(args) = q.command else {
            panic!("expected query command");
        };
        assert_eq!(query_from_command(args.target), Query::Inputs);
    }

    #[test]
    fn parse_output_mirror_commands() {
        let on = Cli::try_parse_from(["leafctl", "output", "mirror", "HDMI-A-1", "eDP-1"])
            .expect("parse output mirror source");
        let Command::Output(args) = on.command else {
            panic!("expected output command");
        };
        assert_eq!(
            request_from_output(args.command),
            Request::Action(ShellAction::OutputMirror {
                output: "HDMI-A-1".to_string(),
                source: Some("eDP-1".to_string()),
            })
        );

        let off_pos = Cli::try_parse_from(["leafctl", "output", "mirror", "HDMI-A-1", "off"])
            .expect("parse output mirror off");
        let Command::Output(args) = off_pos.command else {
            panic!("expected output command");
        };
        assert_eq!(
            request_from_output(args.command),
            Request::Action(ShellAction::OutputMirror {
                output: "HDMI-A-1".to_string(),
                source: None,
            })
        );

        let off_flag = Cli::try_parse_from(["leafctl", "output", "mirror", "HDMI-A-1", "--off"])
            .expect("parse output mirror --off");
        let Command::Output(args) = off_flag.command else {
            panic!("expected output command");
        };
        assert_eq!(
            request_from_output(args.command),
            Request::Action(ShellAction::OutputMirror {
                output: "HDMI-A-1".to_string(),
                source: None,
            })
        );
    }

    #[test]
    fn parse_output_enable_disable_toggle_commands() {
        let enable = Cli::try_parse_from(["leafctl", "output", "enable", "DP-1"])
            .expect("parse output enable");
        let Command::Output(args) = enable.command else {
            panic!("expected output command");
        };
        assert_eq!(
            request_from_output(args.command),
            Request::Action(ShellAction::OutputEnable {
                name: "DP-1".to_string(),
            })
        );

        let disable = Cli::try_parse_from(["leafctl", "output", "disable", "desk-4k"])
            .expect("parse output disable");
        let Command::Output(args) = disable.command else {
            panic!("expected output command");
        };
        assert_eq!(
            request_from_output(args.command),
            Request::Action(ShellAction::OutputDisable {
                name: "desk-4k".to_string(),
            })
        );

        let toggle = Cli::try_parse_from(["leafctl", "output", "toggle", "DP-1"])
            .expect("parse output toggle");
        let Command::Output(args) = toggle.command else {
            panic!("expected output command");
        };
        assert_eq!(
            request_from_output(args.command),
            Request::Action(ShellAction::OutputToggle {
                name: "DP-1".to_string(),
            })
        );
    }

    #[test]
    fn parse_focus_urgent_move_to_output_and_expanded_rule_flags() {
        // node focus-urgent
        let cli = Cli::try_parse_from(["leafctl", "node", "focus-urgent"]).unwrap();
        let Command::Node(args) = cli.command else {
            panic!("expected node command");
        };
        assert_eq!(
            request_from_node(args).unwrap(),
            Request::Action(ShellAction::Core(CoreAction::FocusUrgent))
        );

        // node focus-urgent rejects --window
        let cli_bad =
            Cli::try_parse_from(["leafctl", "node", "focus-urgent", "--window", "1"]).unwrap();
        let Command::Node(bad_args) = cli_bad.command else {
            panic!("expected node command");
        };
        assert!(request_from_node(bad_args).is_err());

        // workspace move-to-output
        for (raw, expected) in [
            ("east", MonitorTarget::Direction(Direction::East)),
            ("next", MonitorTarget::Next),
            ("DP-2", MonitorTarget::Name("DP-2".into())),
        ] {
            let cli = Cli::try_parse_from(["leafctl", "workspace", "move-to-output", raw]).unwrap();
            let Command::Workspace(ws_args) = cli.command else {
                panic!("expected workspace command");
            };
            assert_eq!(
                request_from_workspace(ws_args.command),
                Request::Action(ShellAction::Core(CoreAction::MoveWorkspaceToOutput {
                    target: expected,
                }))
            );
        }

        // rule add --floating-rect --border --inhibit-idle
        let cli = Cli::try_parse_from([
            "leafctl",
            "rule",
            "add",
            "--app-id",
            "^mpv$",
            "--floating",
            "--floating-rect",
            "-10,20,640x480",
            "--border",
            "none",
            "--inhibit-idle",
            "fullscreen",
        ])
        .unwrap();
        let Command::Rule(RuleArgs {
            command: RuleCommand::Add(add_args),
        }) = cli.command
        else {
            panic!("expected rule add");
        };
        let rule = rule_from_add_args(*add_args).unwrap();
        assert_eq!(
            rule.action.floating_rect,
            Some(Rect::new(-10, 20, 640, 480))
        );
        assert_eq!(rule.action.border, Some(WindowBorder::None));
        assert_eq!(rule.action.inhibit_idle, Some(InhibitIdleRule::Fullscreen));

        // Numeric border width and invalid negative border rejection
        assert_eq!(parse_window_border("4"), Ok(WindowBorder::Pixel(4)));
        assert_eq!(parse_window_border("0"), Ok(WindowBorder::Pixel(0)));
        assert!(parse_window_border("-1").is_err());
        assert!(parse_floating_rect("10,20,0x100").is_err());
        assert!(parse_floating_rect("bad").is_err());
    }

    #[test]
    fn cli_debug_assert_and_spawn_and_global_json_parsing() {
        use clap::CommandFactory;

        // Ensure no duplicate global/subcommand flags or conflicting clap definitions exist.
        Cli::command().debug_assert();

        // Flags appearing after `<command>` are forwarded verbatim to the spawned process.
        let spawn = Cli::try_parse_from(["leafctl", "spawn", "cmd", "--json", "-e", "arg"])
            .expect("parse spawn with trailing flags");
        assert!(
            !spawn.json,
            "--json after spawn <command> must be forwarded, not consumed by leafctl"
        );
        let Command::Spawn(spawn_args) = spawn.command else {
            panic!("expected spawn command");
        };
        assert_eq!(spawn_args.argv, vec!["cmd", "--json", "-e", "arg"]);

        // `--` separator also forwards leading hyphenated tokens verbatim.
        let spawn_dash =
            Cli::try_parse_from(["leafctl", "spawn", "--", "--json", "-e", "arg"]).unwrap();
        assert!(!spawn_dash.json);
        let Command::Spawn(dash_args) = spawn_dash.command else {
            panic!("expected spawn command");
        };
        assert_eq!(dash_args.argv, vec!["--json", "-e", "arg"]);

        // `--json` before `spawn` enables JSON output on leafctl while forwarding flags after cmd.
        let spawn_json =
            Cli::try_parse_from(["leafctl", "--json", "spawn", "alacritty", "-e", "htop"]).unwrap();
        assert!(spawn_json.json);
        let Command::Spawn(json_args) = spawn_json.command else {
            panic!("expected spawn command");
        };
        assert_eq!(json_args.argv, vec!["alacritty", "-e", "htop"]);

        // Empty `leafctl spawn` without a command is rejected.
        assert!(Cli::try_parse_from(["leafctl", "spawn"]).is_err());

        // Global `--json` works before action subcommands and after query/rule/subscribe subcommands.
        let action_json = Cli::try_parse_from(["leafctl", "--json", "node", "focus", "west"])
            .expect("parse global --json with action");
        assert!(action_json.json);
        assert!(matches!(action_json.command, Command::Node(_)));

        let rule_list_json = Cli::try_parse_from(["leafctl", "rule", "list", "--json"]).unwrap();
        assert!(rule_list_json.json);
        assert!(matches!(
            rule_list_json.command,
            Command::Rule(RuleArgs {
                command: RuleCommand::List
            })
        ));

        let sub_json = Cli::try_parse_from(["leafctl", "subscribe", "focus", "--json"]).unwrap();
        assert!(sub_json.json);
        assert!(matches!(sub_json.command, Command::Subscribe(_)));

        // Version and keybinds queries parse cleanly (with optional --mode / --json).
        let ver_cmd = Cli::try_parse_from(["leafctl", "version", "--json"]).unwrap();
        assert!(ver_cmd.json);
        assert!(matches!(ver_cmd.command, Command::Version));

        let q_ver = Cli::try_parse_from(["leafctl", "query", "version"]).unwrap();
        let Command::Query(q_ver_args) = q_ver.command else {
            panic!("expected query command");
        };
        assert_eq!(query_from_command(q_ver_args.target), Query::Version);

        let q_perf = Cli::try_parse_from(["leafctl", "query", "perf"]).unwrap();
        let Command::Query(q_perf_args) = q_perf.command else {
            panic!("expected query command");
        };
        assert_eq!(query_from_command(q_perf_args.target), Query::Perf);

        let q_kb =
            Cli::try_parse_from(["leafctl", "query", "keybinds", "--mode", "layout"]).unwrap();
        let Command::Query(q_kb_args) = q_kb.command else {
            panic!("expected query command");
        };
        assert_eq!(
            query_from_command(q_kb_args.target),
            Query::Keybinds {
                mode: Some("layout".to_string()),
            }
        );
    }

    #[test]
    fn parses_rule_add_tag_flag_and_validates_regex() {
        let cli = Cli::try_parse_from([
            "leafctl",
            "rule",
            "add",
            "--app-id",
            "^org\\.mozilla\\.Thunderbird$",
            "--tag",
            "^e-mail composer$",
            "--floating",
        ])
        .expect("parse rule add --tag");
        let Command::Rule(RuleArgs {
            command: RuleCommand::Add(args),
        }) = cli.command
        else {
            panic!("expected rule add command");
        };
        let rule = rule_from_add_args(*args).expect("valid tag regex");
        assert_eq!(
            rule.matcher.app_id.as_deref(),
            Some("^org\\.mozilla\\.Thunderbird$")
        );
        assert_eq!(rule.matcher.tag.as_deref(), Some("^e-mail composer$"));
        assert_eq!(rule.action.floating, Some(true));

        let bad_cli =
            Cli::try_parse_from(["leafctl", "rule", "add", "--tag", "[unclosed", "--floating"])
                .expect("clap parses raw string");
        let Command::Rule(RuleArgs {
            command: RuleCommand::Add(bad_args),
        }) = bad_cli.command
        else {
            panic!("expected rule add command");
        };
        let err = rule_from_add_args(*bad_args).expect_err("invalid tag regex must fail");
        assert!(err.contains("tag"), "unexpected error: {err}");
    }

    #[test]
    fn output_create_and_destroy_cli_parsing() {
        // Minimal `output create` with no flags.
        let cli = Cli::try_parse_from(["leafctl", "output", "create"]).expect("parse minimal");
        let Command::Output(args) = cli.command else {
            panic!("expected output command");
        };
        assert_eq!(
            request_from_output(args.command),
            Request::OutputCreate {
                name: None,
                mode: None,
                scale: None,
                position: None,
            }
        );

        // Full `output create` with negative `--pos` (verifying `allow_hyphen_values = true`).
        let cli = Cli::try_parse_from([
            "leafctl",
            "output",
            "create",
            "--name",
            "stream",
            "--mode",
            "2560x1440@120",
            "--scale",
            "1.5",
            "--pos",
            "-2560,-100",
        ])
        .expect("parse full output create with negative pos");
        let Command::Output(args) = cli.command else {
            panic!("expected output command");
        };
        assert_eq!(
            request_from_output(args.command),
            Request::OutputCreate {
                name: Some("stream".to_string()),
                mode: Some(OutputModeSpec {
                    width: 2560,
                    height: 1440,
                    refresh_mhz: Some(120_000),
                }),
                scale: Some(1.5),
                position: Some(Point::new(-2560, -100)),
            }
        );

        // Mode without refresh rate.
        let cli = Cli::try_parse_from(["leafctl", "output", "create", "--mode", "1920x1080"])
            .expect("parse mode without refresh");
        let Command::Output(args) = cli.command else {
            panic!("expected output command");
        };
        assert_eq!(
            request_from_output(args.command),
            Request::OutputCreate {
                name: None,
                mode: Some(OutputModeSpec {
                    width: 1920,
                    height: 1080,
                    refresh_mhz: None,
                }),
                scale: None,
                position: None,
            }
        );

        // Reject `"preferred"` mode and non-positive scales.
        let preferred_err =
            Cli::try_parse_from(["leafctl", "output", "create", "--mode", "preferred"])
                .expect_err("preferred mode must be rejected");
        assert!(
            preferred_err.to_string().contains("preferred"),
            "unexpected error: {preferred_err}"
        );
        assert!(Cli::try_parse_from(["leafctl", "output", "create", "--scale", "0"]).is_err());
        assert!(Cli::try_parse_from(["leafctl", "output", "create", "--scale", "-1.5"]).is_err());
        assert!(Cli::try_parse_from(["leafctl", "output", "create", "--pos", "1920"]).is_err());

        // `output destroy <name>`.
        let cli = Cli::try_parse_from(["leafctl", "output", "destroy", "VIRTUAL-1"])
            .expect("parse output destroy");
        let Command::Output(args) = cli.command else {
            panic!("expected output command");
        };
        assert_eq!(
            request_from_output(args.command),
            Request::OutputDestroy {
                name: "VIRTUAL-1".to_string(),
            }
        );
    }
}
