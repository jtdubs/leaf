//! Unified input pipeline: mode-capable keybinding engine, interactive pointer
//! hit-testing/move/resize/reposition, and `ShellAction` dispatcher.

pub mod keybinds;
pub mod pointer;

use std::process::Command;

use leaf_core::MonitorId;
use leaf_ipc::ShellAction;
use smithay::backend::input::{InputBackend, InputEvent};
use tracing::{info, warn};

use crate::state::LeafState;

/// Dispatch a unified [`ShellAction`] against live [`LeafState`].
pub fn dispatch_shell_action(state: &mut LeafState, action: ShellAction) -> Result<(), String> {
    match action {
        ShellAction::Core(core_action) => state
            .apply_core_action(core_action)
            .map_err(|err| err.to_string()),
        ShellAction::Spawn { argv } => spawn_command(state, &argv),
        ShellAction::EnterMode { name } => {
            if name != keybinds::DEFAULT_MODE && !state.config.modes.contains_key(&name) {
                return Err(format!("unknown keybinding mode '{name}'"));
            }
            state.set_keybind_mode(name);
            Ok(())
        }
        ShellAction::Exit => {
            info!("exit action dispatched; stopping compositor");
            state.running = false;
            Ok(())
        }
        ShellAction::OutputEnable { name } => {
            info!("output-enable requested for '{name}'");
            state.output_enabled_overrides.insert(name, true);
            Ok(())
        }
        ShellAction::OutputDisable { name } => {
            info!("output-disable requested for '{name}'");
            state.output_enabled_overrides.insert(name, false);
            Ok(())
        }
        ShellAction::ReloadConfig => {
            info!("reload-config requested");
            state.reload_requested = true;
            Ok(())
        }
    }
}

/// Spawn a child process inheriting the compositor's `WAYLAND_DISPLAY` and `LEAF_SOCKET`.
fn spawn_command(state: &LeafState, argv: &[String]) -> Result<(), String> {
    let Some((program, args)) = argv.split_first() else {
        return Err("spawn command requires a non-empty argv".to_string());
    };

    let mut cmd = Command::new(program);
    cmd.args(args);
    if let Some(ref wayland_display) = state.wayland_display {
        cmd.env("WAYLAND_DISPLAY", wayland_display);
    }
    if let Some(ref leaf_socket) = state.leaf_socket {
        cmd.env("LEAF_SOCKET", leaf_socket);
    }

    match cmd.spawn() {
        Ok(mut child) => {
            info!("spawned '{program}' (pid {})", child.id());
            let _ = std::thread::Builder::new()
                .name("leaf-reaper".into())
                .spawn(move || {
                    let _ = child.wait();
                });
            Ok(())
        }
        Err(err) => {
            warn!("failed to spawn '{program}': {err}");
            Err(format!("failed to spawn '{program}': {err}"))
        }
    }
}

/// Dispatch any Smithay backend [`InputEvent`] into the unified keyboard & pointer pipeline.
pub fn handle_input_event<B: InputBackend>(
    state: &mut LeafState,
    event: InputEvent<B>,
    output_monitor: Option<MonitorId>,
) {
    match event {
        InputEvent::Keyboard { event } => keybinds::handle_keyboard_event::<B>(state, event),
        InputEvent::PointerMotion { event } => pointer::handle_pointer_motion::<B>(state, event),
        InputEvent::PointerMotionAbsolute { event } => {
            pointer::handle_pointer_motion_absolute::<B>(state, event, output_monitor);
        }
        InputEvent::PointerButton { event } => pointer::handle_pointer_button::<B>(state, event),
        InputEvent::PointerAxis { event } => pointer::handle_pointer_axis::<B>(state, event),
        _ => {}
    }
}
