//! Shell-level and core-level actions shared between keybindings, switches, and IPC.

use leaf_core::CoreAction;
use serde::{Deserialize, Serialize};

/// Unified action dispatched by keybindings, hardware switches, and IPC requests.
///
/// Wraps [`CoreAction`] (handled synchronously by `leaf-core`) alongside shell-level
/// actions handled by the compositor process (spawning commands, reloading config,
/// mode switching, output power/enablement, exiting).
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
}

impl From<CoreAction> for ShellAction {
    fn from(action: CoreAction) -> Self {
        Self::Core(action)
    }
}
