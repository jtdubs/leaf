//! Unified input pipeline: mode-capable keybinding engine, interactive pointer
//! hit-testing/move/resize/reposition, and `ShellAction` dispatcher.

pub mod gestures;
pub mod keybinds;
pub mod pointer;
pub mod tablet;
pub mod touch;

use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};

use leaf_config::WarpCursorMode;
use leaf_core::{CoreAction, LeafContent, MonitorId, Rect};
use leaf_ipc::ShellAction;
use smithay::backend::input::{InputBackend, InputEvent, Switch, SwitchState, SwitchToggleEvent};
use smithay::utils::{Logical, Point};
use tracing::{info, warn};

use crate::config_reload;
use crate::handlers::{desktop_protocols, pointer_constraints};
use crate::input::pointer::PointerLeafTarget;
use crate::render::cursor;
use crate::state::LeafState;

/// Dispatch a unified [`ShellAction`] against live [`LeafState`], returning `Ok(true)` if
/// compositor state mutated (or an external side effect was triggered) and `Ok(false)` for
/// non-fatal boundary no-ops.
pub fn dispatch_shell_action(state: &mut LeafState, action: ShellAction) -> Result<bool, String> {
    match action {
        ShellAction::Core(core_action) => {
            let prev_focus = (
                state.core.focused_monitor,
                pointer::current_focus_leaf_target(state),
            );
            let prev_constrained = pointer_constraints::has_active_constraint(state);
            let res = state
                .apply_core_action(core_action)
                .map_err(|err| err.to_string());
            if res.is_ok() && !prev_constrained {
                maybe_warp_cursor_after_focus_change(state, prev_focus);
            }
            res
        }
        ShellAction::Spawn { argv } => spawn_command(state, &argv).map(|()| true),
        ShellAction::EnterMode { name } => {
            if name != keybinds::DEFAULT_MODE && !state.config.modes.contains_key(&name) {
                return Err(format!("unknown keybinding mode '{name}'"));
            }
            if name == keybinds::DEFAULT_MODE {
                return Ok(state.reset_interaction_mode());
            }
            let prev = state.keybinds.current_mode.clone();
            let was_quasi = state.keybinds.quasi_active;
            let mut submode_changed = false;
            if prev == "visual" && name != "visual" {
                submode_changed |= state
                    .apply_core_action(CoreAction::VisualExit)
                    .unwrap_or(false);
            }
            if prev == "resize" && name != "resize" {
                submode_changed |= state
                    .apply_core_action(CoreAction::ResizeExit)
                    .unwrap_or(false);
            }
            // Entering a named mode (e.g. `visual` or `resize` via `Mod4+v` / `Mod4+z`)
            // auto-latches so releasing the quasi-modifier keeps the submode active until `Esc`.
            state.keybinds.quasi_active = false;
            state.set_keybind_mode(name.clone());
            if name == "visual" {
                submode_changed |= state
                    .apply_core_action(CoreAction::VisualStart)
                    .unwrap_or(false);
            } else if name == "resize" {
                submode_changed |= state
                    .apply_core_action(CoreAction::ResizeAutoEdge)
                    .unwrap_or(false);
            }
            Ok(prev != name || was_quasi || submode_changed)
        }
        ShellAction::LatchNormal => {
            let prev_mode = state.keybinds.current_mode.clone();
            let was_quasi = state.keybinds.quasi_active;
            state.keybinds.quasi_active = false;
            if state.keybinds.current_mode == keybinds::DEFAULT_MODE {
                let normal = state.config.general.quasi_mode.clone();
                if normal == keybinds::DEFAULT_MODE || state.config.modes.contains_key(&normal) {
                    state.set_keybind_mode(normal);
                }
            }
            Ok(was_quasi || state.keybinds.current_mode != prev_mode)
        }
        ShellAction::StepBackMode => {
            if state.keybinds.quasi_active {
                // Escape while holding Mod4 latches the current mode (Normal/Visual/Resize),
                // preserving selection, navigation_depth, submode, and mark.
                state.keybinds.quasi_active = false;
                return Ok(true);
            }
            let cur = state.keybinds.current_mode.clone();
            let normal = state.config.general.quasi_mode.clone();
            let normal_exists =
                normal != keybinds::DEFAULT_MODE && state.config.modes.contains_key(&normal);
            if cur == "visual" {
                let _ = state.apply_core_action(CoreAction::VisualExit);
                state.set_keybind_mode(if normal_exists {
                    normal
                } else {
                    keybinds::DEFAULT_MODE.to_string()
                });
                Ok(true)
            } else if cur == "resize" {
                let _ = state.apply_core_action(CoreAction::ResizeExit);
                state.set_keybind_mode(if normal_exists {
                    normal
                } else {
                    keybinds::DEFAULT_MODE.to_string()
                });
                Ok(true)
            } else {
                Ok(state.reset_interaction_mode())
            }
        }
        ShellAction::Exit => {
            info!("exit action dispatched; stopping compositor");
            state.running = false;
            Ok(true)
        }
        ShellAction::OutputEnable { name } => {
            info!("output-enable requested for '{name}'");
            state.set_output_enabled_override(&name, true);
            Ok(true)
        }
        ShellAction::OutputDisable { name } => {
            info!("output-disable requested for '{name}'");
            state.set_output_enabled_override(&name, false);
            Ok(true)
        }
        ShellAction::OutputToggle { name } => {
            let next = state.toggle_output_enabled_override(&name);
            info!("output-toggle requested for '{name}' -> enabled={next}");
            Ok(true)
        }
        ShellAction::OutputMirror { output, source } => {
            handle_output_mirror(state, output, source).map(|()| true)
        }
        ShellAction::SwitchXkbLayout { target } => {
            keybinds::switch_xkb_layout(state, target).map(|()| true)
        }
        ShellAction::ReloadConfig => config_reload::reload_config(state).map(|()| true),
    }
}

/// Warp the pointer after a keyboard/IPC `CoreAction` focus transition according to
/// `general.warp_cursor` (`Monitor` or `Window`), suppressing warping during session lock,
/// active compositor or Wayland seat pointer grabs, or active pointer constraints.
fn maybe_warp_cursor_after_focus_change(
    state: &mut LeafState,
    prev_focus: (Option<MonitorId>, Option<PointerLeafTarget>),
) {
    let mode = state.config.general.warp_cursor;
    if mode == WarpCursorMode::None {
        return;
    }
    if state.is_session_locked()
        || state.pointer.grab.is_some()
        || state
            .seat
            .get_pointer()
            .is_some_and(|pointer| pointer.is_grabbed())
        || pointer_constraints::has_active_constraint(state)
    {
        return;
    }

    let (prev_monitor, prev_target) = prev_focus;
    let new_monitor = state.core.focused_monitor;
    let new_target = pointer::current_focus_leaf_target(state);

    let should_warp = match mode {
        WarpCursorMode::None => false,
        WarpCursorMode::Monitor => new_monitor != prev_monitor,
        WarpCursorMode::Window => new_monitor != prev_monitor || new_target != prev_target,
    };
    if !should_warp {
        return;
    }
    let Some(target_monitor) = new_monitor else {
        return;
    };
    let Some(target_rect) = warp_target_rect(state, target_monitor, new_target) else {
        return;
    };

    let center = Point::<f64, Logical>::from((
        f64::from(target_rect.x) + f64::from(target_rect.width) / 2.0,
        f64::from(target_rect.y) + f64::from(target_rect.height) / 2.0,
    ));
    pointer::warp_pointer_to(state, center);
}

/// Resolve the target rectangle for cursor warping: the focused window's or receptacle's
/// `content_rect` on `monitor_id` if present, otherwise `monitor_id`'s workarea (falling back
/// to full geometry).
fn warp_target_rect(
    state: &LeafState,
    monitor_id: MonitorId,
    focused_target: Option<PointerLeafTarget>,
) -> Option<Rect> {
    if let Some(target) = focused_target
        && let Some(layout) = state.cached_layout(monitor_id)
    {
        match target {
            PointerLeafTarget::Window(wid) => {
                if let Some((fs_wid, fs_rect)) = layout.fullscreen
                    && fs_wid == wid
                {
                    return Some(fs_rect);
                }
                if let Some(monocle) = layout.monocle_window
                    && monocle.window_id == wid
                {
                    return Some(monocle.content_rect);
                }
                if let Some(floating) = layout.floating.iter().find(|f| f.window_id == wid) {
                    return Some(floating.content_rect);
                }
                if let Some(leaf) = layout
                    .leaves
                    .iter()
                    .find(|l| matches!(l.content, LeafContent::Window(w) if w == wid))
                {
                    return Some(leaf.content_rect);
                }
            }
            PointerLeafTarget::Receptacle(nid) => {
                if let Some(leaf) = layout
                    .leaves
                    .iter()
                    .find(|l| l.node_id == nid && l.content == LeafContent::Receptacle)
                {
                    return Some(leaf.content_rect);
                }
            }
        }
    }

    let monitor = state.core.monitors.get(monitor_id)?;
    let rect = if monitor.workarea.width > 0 && monitor.workarea.height > 0 {
        monitor.workarea
    } else {
        monitor.geometry
    };
    Some(rect)
}

fn handle_output_mirror(
    state: &mut LeafState,
    output: String,
    source: Option<String>,
) -> Result<(), String> {
    if output.trim().is_empty() {
        return Err("output name cannot be empty".to_string());
    }
    let resolved_output = state
        .resolve_output_connector(&output)
        .unwrap_or_else(|| output.clone());
    if let Some(ref src) = source {
        if src.trim().is_empty() {
            return Err("mirror source output name cannot be empty".to_string());
        }
        let resolved_src = state
            .resolve_output_connector(src)
            .unwrap_or_else(|| src.clone());
        if resolved_src == resolved_output {
            return Err(format!("output '{output}' cannot mirror itself"));
        }

        // Build effective mirror map (config + existing runtime overrides) to reject chains/cycles.
        let mut effective: HashMap<String, String> = state
            .config
            .outputs
            .iter()
            .filter_map(|o| {
                let target = o.mirror.as_deref()?.trim();
                if target.is_empty() {
                    return None;
                }
                let k = state
                    .resolve_output_connector(&o.name)
                    .unwrap_or_else(|| o.name.clone());
                let v = state
                    .resolve_output_connector(target)
                    .unwrap_or_else(|| target.to_string());
                Some((k, v))
            })
            .collect();
        for (out_name, over) in &state.output_mirror_overrides {
            let k = state
                .resolve_output_connector(out_name)
                .unwrap_or_else(|| out_name.clone());
            match over {
                Some(target) => {
                    let v = state
                        .resolve_output_connector(target)
                        .unwrap_or_else(|| target.clone());
                    effective.insert(k, v);
                }
                None => {
                    effective.remove(&k);
                }
            }
        }
        effective.remove(&resolved_output);

        if let Some(src_parent) = effective.get(&resolved_src) {
            if src_parent == &resolved_output {
                return Err(format!(
                    "mirror cycle detected: '{src}' already mirrors '{output}'"
                ));
            }
            return Err(format!(
                "chained mirror not allowed: '{src}' is already mirroring '{src_parent}'"
            ));
        }
        if let Some((dependent, _)) = effective
            .iter()
            .find(|(_, target)| *target == &resolved_output)
        {
            return Err(format!(
                "chained mirror not allowed: '{dependent}' is already mirroring '{output}'"
            ));
        }

        info!("output-mirror requested: '{output}' -> '{src}'");
        if let Some(dev) = state.matched_device_name_for_connector(&resolved_output) {
            state.output_mirror_overrides.remove(&dev);
        }
        state.output_mirror_overrides.remove(&output);
        state
            .output_mirror_overrides
            .insert(resolved_output.clone(), Some(resolved_src.clone()));
        if !state.udev_backend_active {
            // In non-udev (headless/nested) sessions where there is no DRM reconciliation pass,
            // keep `active_mirrors` synchronized directly when the source monitor exists.
            if state.monitor_id_by_name(&resolved_src).is_some() {
                state.active_mirrors.insert(resolved_output, resolved_src);
            }
        }
    } else {
        info!("output-mirror disabled for '{output}'");
        if let Some(dev) = state.matched_device_name_for_connector(&resolved_output) {
            state.output_mirror_overrides.remove(&dev);
        }
        state.output_mirror_overrides.remove(&output);
        state
            .output_mirror_overrides
            .insert(resolved_output.clone(), None);
        if !state.udev_backend_active {
            state.active_mirrors.remove(&resolved_output);
        }
    }
    state.output_config_dirty = true;
    Ok(())
}

/// Spawn a child process inheriting the compositor's `WAYLAND_DISPLAY` and `LEAF_SOCKET`.
pub fn spawn_command(state: &mut LeafState, argv: &[String]) -> Result<(), String> {
    spawn_command_in_dir(state, argv, None)
}

/// Spawn a child process in an optional working directory, inheriting `WAYLAND_DISPLAY`
/// and `LEAF_SOCKET`.
pub fn spawn_command_in_dir(
    state: &mut LeafState,
    argv: &[String],
    cwd: Option<&str>,
) -> Result<(), String> {
    let Some((program, args)) = argv.split_first() else {
        return Err("spawn command requires a non-empty argv".to_string());
    };

    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("NOTIFY_SOCKET");
    crate::state::reset_child_signals(&mut cmd);
    if let Some(dir) = cwd.filter(|d| !d.is_empty()) {
        let path = Path::new(dir);
        if path.is_dir() {
            cmd.current_dir(path);
        } else {
            warn!("ignoring non-existent working directory '{dir}' when spawning '{program}'");
        }
    }
    if state.wayland_display.is_some() {
        cmd.env("XDG_CURRENT_DESKTOP", "leaf");
    }
    if let Some(xwayland_display) = state.xwayland_display {
        cmd.env("DISPLAY", format!(":{xwayland_display}"));
    }
    let (cursor_theme, cursor_size) = cursor::effective_cursor_env(&state.config.cursor);
    if let Some(theme) = cursor_theme {
        cmd.env("XCURSOR_THEME", theme);
    }
    cmd.env("XCURSOR_SIZE", cursor_size.to_string());

    for (key, value) in &state.config.environment {
        match value {
            Some(val) => {
                cmd.env(key, val);
            }
            None => {
                cmd.env_remove(key);
            }
        }
    }

    // Keep compositor-managed vars authoritative over user `environment { ... }` entries.
    if let Some(ref wayland_display) = state.wayland_display {
        cmd.env("WAYLAND_DISPLAY", wayland_display);
    }
    if let Some(ref leaf_socket) = state.leaf_socket {
        cmd.env("LEAF_SOCKET", leaf_socket);
    }

    let startup_token = desktop_protocols::mint_startup_activation_token(state);
    if let Some(ref token) = startup_token {
        cmd.env("XDG_ACTIVATION_TOKEN", token.as_str());
        cmd.env("DESKTOP_STARTUP_ID", token.as_str());
    } else {
        cmd.env_remove("XDG_ACTIVATION_TOKEN");
        cmd.env_remove("DESKTOP_STARTUP_ID");
    }

    match cmd.spawn() {
        Ok(child) => {
            let pid = child.id();
            info!("spawned '{program}' (pid {pid})");
            if let Some(ref dbus) = state.dbus {
                dbus.start_transient_scope(pid, program);
            }
            state.track_spawned_child(child);
            Ok(())
        }
        Err(err) => {
            if let Some(ref token) = startup_token {
                desktop_protocols::revoke_startup_activation_token(state, token);
            }
            warn!("failed to spawn '{program}': {err}");
            Err(format!("failed to spawn '{program}': {err}"))
        }
    }
}

/// Dispatch the configured `switches.lid_close` (`closed == true`) or `switches.lid_open`
/// (`closed == false`) action through [`dispatch_shell_action`].
pub fn dispatch_lid_binding(state: &mut LeafState, closed: bool, source: &str) {
    let action = if closed {
        state.config.switches.lid_close.clone()
    } else {
        state.config.switches.lid_open.clone()
    };

    if let Some(action) = action {
        let label = if closed { "closed" } else { "open" };
        info!("lid switch {label} ({source}): dispatching {action:?}");
        if let Err(err) = dispatch_shell_action(state, action) {
            warn!("lid switch action failed: {err}");
        }
    }
}

/// Handle a hardware switch toggle (e.g. laptop lid close/open) by recording live lid state
/// and dispatching configured `switches` actions through [`dispatch_lid_binding`].
pub fn handle_switch_toggle(state: &mut LeafState, switch: Switch, switch_state: SwitchState) {
    state.notify_idle_activity();
    if switch != Switch::Lid {
        return;
    }

    let closed = matches!(switch_state, SwitchState::On);
    state.last_known_lid_closed = Some(closed);
    dispatch_lid_binding(state, closed, "libinput");
}

/// Dispatch any Smithay backend [`InputEvent`] into the unified keyboard, pointer, & switch pipeline.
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
        InputEvent::TouchDown { event } => {
            touch::handle_touch_down::<B>(state, event, output_monitor);
        }
        InputEvent::TouchMotion { event } => {
            touch::handle_touch_motion::<B>(state, event, output_monitor);
        }
        InputEvent::TouchUp { event } => {
            touch::handle_touch_up::<B>(state, event);
        }
        InputEvent::TouchCancel { .. } => {
            touch::handle_touch_cancel(state);
        }
        InputEvent::TouchFrame { .. } => {
            touch::handle_touch_frame(state);
        }
        InputEvent::GestureSwipeBegin { event } => {
            gestures::handle_gesture_swipe_begin::<B>(state, event);
        }
        InputEvent::GestureSwipeUpdate { event } => {
            gestures::handle_gesture_swipe_update::<B>(state, event);
        }
        InputEvent::GestureSwipeEnd { event } => {
            gestures::handle_gesture_swipe_end::<B>(state, event);
        }
        InputEvent::GesturePinchBegin { event } => {
            gestures::handle_gesture_pinch_begin::<B>(state, event);
        }
        InputEvent::GesturePinchUpdate { event } => {
            gestures::handle_gesture_pinch_update::<B>(state, event);
        }
        InputEvent::GesturePinchEnd { event } => {
            gestures::handle_gesture_pinch_end::<B>(state, event);
        }
        InputEvent::GestureHoldBegin { event } => {
            gestures::handle_gesture_hold_begin::<B>(state, event);
        }
        InputEvent::GestureHoldEnd { event } => {
            gestures::handle_gesture_hold_end::<B>(state, event);
        }
        InputEvent::TabletToolProximity { event } => {
            tablet::handle_tablet_tool_proximity::<B>(state, event, output_monitor);
        }
        InputEvent::TabletToolAxis { event } => {
            tablet::handle_tablet_tool_axis::<B>(state, event, output_monitor);
        }
        InputEvent::TabletToolTip { event } => {
            tablet::handle_tablet_tool_tip::<B>(state, event, output_monitor);
        }
        InputEvent::TabletToolButton { event } => {
            tablet::handle_tablet_tool_button::<B>(state, event);
        }
        InputEvent::SwitchToggle { event } => {
            if let Some(switch) = event.switch() {
                handle_switch_toggle(state, switch, event.state());
            }
        }
        _ => {}
    }
}
