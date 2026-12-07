//! Shell-level and core-level actions shared between keybindings, switches, and IPC.

use leaf_core::CoreAction;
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
