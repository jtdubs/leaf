//! Atomic configuration reload, live-state reconciliation, and initial `spawn-at-startup`
//! execution.

use std::collections::HashSet;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{env, thread};

use leaf_config::{Config, ConfigError, load_from_path};
use leaf_core::{CoreEvent, MonitorId};
use tracing::{info, warn};

use crate::input::{self, keybinds};
use crate::render::cursor;
use crate::state::LeafState;

/// Atomically reload configuration from `state.config_path`.
///
/// Parses and semantically validates the entire KDL configuration before mutating any live
/// state. On failure, live state is left completely untouched and a diagnostic error string is
/// returned (logged and surfaced to `leafctl reload`).
pub fn reload_config(state: &mut LeafState) -> Result<(), String> {
    let Some(path) = state.config_path.clone() else {
        let msg = "no configuration file path configured".to_string();
        warn!("config reload failed: {msg}");
        return Err(msg);
    };

    let new_config = match load_from_path(&path) {
        Ok(cfg) => cfg,
        Err(err) => {
            let summary = format_config_error(&err);
            warn!("config reload failed for {}: {summary}", path.display());
            return Err(summary);
        }
    };

    info!("reloading validated configuration from {}", path.display());
    apply_config(state, new_config)?;
    Ok(())
}

/// Apply an already-validated [`Config`] to live [`LeafState`] following `docs/config-and-ipc.md`
/// reconciliation rules:
/// - `input.keyboard` XKB keymap is validated/applied *first* so an invalid XKB configuration fails
///   atomically without desyncing `wl_keyboard` and `state.config`.
/// - `CoreConfig` (`general` + `theme.border_width`) and `static_rules` updated via
///   `CoreEvent::ConfigUpdated` (re-configures active windows and requests redraws).
/// - Workspace `preferred_output` hints updated without forcibly shuffling viewed workspaces.
/// - `general`, `theme`, `input`, `outputs`, `switches`, `binds`/`modes` replaced immediately.
/// - `current_mode` is always reset to `"default"` (emitting `IpcEvent::ModeChanged` if changed)
///   so removing/renaming a mode can never trap the user.
/// - `spawn-at-startup` is **never** re-run on reload.
pub fn apply_config(state: &mut LeafState, new_config: Config) -> Result<(), String> {
    // 0. Validate and apply live keyboard XKB keymap before mutating any state so an invalid
    //    XKB config fails atomically without desyncing `wl_keyboard` and `state.config`.
    let kb_changed = state.config.input.keyboard != new_config.input.keyboard;
    let cursor_changed = state.config.cursor != new_config.cursor;
    if kb_changed && let Some(keyboard) = state.seat.get_keyboard() {
        let new_kb = &new_config.input.keyboard;
        let xkb_cfg = keybinds::xkb_config_from_keyboard(new_kb);
        if let Err(err) = keyboard.set_xkb_config(state, xkb_cfg) {
            let msg = format!("failed to apply reloaded XKB keymap: {err}");
            warn!("{msg}");
            return Err(msg);
        }
        keyboard.change_repeat_info(new_kb.repeat_rate, new_kb.repeat_delay);
        keybinds::apply_numlock_state(&keyboard, new_kb.numlock);
    }

    // 1. Reconcile `CoreConfig` and `static_rules` in pure `leaf-core`.
    state.apply_core_event(CoreEvent::ConfigUpdated {
        config: new_config.to_core_config(),
        static_rules: new_config.static_window_rules(),
    });

    // 2. Reconcile workspace `preferred_output` metadata (never shuffling currently viewed workspaces).
    let new_ws_names: HashSet<String> = new_config
        .workspaces
        .iter()
        .map(|ws| ws.name.clone())
        .collect();
    let removed_ws_hints: Vec<String> = state
        .config
        .workspaces
        .iter()
        .filter(|ws| ws.output.is_some() && !new_ws_names.contains(&ws.name))
        .map(|ws| ws.name.clone())
        .collect();

    for name in removed_ws_hints {
        state.apply_core_event(CoreEvent::WorkspacePreferredOutputUpdated {
            name,
            preferred_output: None,
        });
    }
    for ws in &new_config.workspaces {
        state.apply_core_event(CoreEvent::WorkspacePreferredOutputUpdated {
            name: ws.name.clone(),
            preferred_output: ws.output.clone(),
        });
    }

    // 3. Commit the new validated config (`general`, `theme`, `cursor`, `input`, `outputs`, `switches`, `modes`).
    state.config = new_config;
    state.keybinds.recompile(&state.config.modes);

    // 4. Mark backend output, input, and cursor reconciliation dirty so DRM/libinput/winit
    //    backends apply updated connector, touchpad, and cursor theme settings on the next tick.
    state.output_config_dirty = true;
    state.input_config_dirty = true;
    if cursor_changed {
        state.cursor_config_dirty = true;
        export_cursor_activation_environment(state);
    }

    // 5. Reset active keybinding mode to `"default"` and clear suppressed keys.
    state.keybinds.clear_suppressed();
    state.reset_interaction_mode();

    // 6. Request redraw on all outputs so theme/background changes take effect immediately.
    let monitor_ids: Vec<MonitorId> = state.outputs.keys().copied().collect();
    for mid in monitor_ids {
        state.redraw_requested.insert(mid);
    }

    Ok(())
}

/// Export `WAYLAND_DISPLAY`, `XDG_CURRENT_DESKTOP=leaf`, `XCURSOR_THEME`/`XCURSOR_SIZE`, and
/// (when XWayland is active) `DISPLAY=:<n>` to the D-Bus and systemd user activation environments
/// on non-headless startup (best-effort, non-blocking) so companion services like
/// `hyprpolkitagent` and `xdg-desktop-portal-*` connect cleanly.
///
/// When XWayland is not active, also clears any stale `DISPLAY` left in `systemd --user`
/// from a prior session (when `DISPLAY` is not set in `leaf`'s own environment) and refreshes
/// `xdg-desktop-portal.service` so clients like `waybar` never block on stale portal timeouts.
pub fn export_session_environment(state: &LeafState) {
    let Some(ref wayland_display) = state.wayland_display else {
        return;
    };

    let x11_display = state.xwayland_display.map(|n| format!(":{n}"));
    let clear_stale_display = x11_display.is_none() && env::var_os("DISPLAY").is_none();
    let (cursor_theme, cursor_size) = cursor::effective_cursor_env(&state.config.cursor);

    let mut cmd = Command::new("dbus-update-activation-environment");
    let mut vars = vec![
        "WAYLAND_DISPLAY",
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_TYPE",
        "XCURSOR_SIZE",
    ];
    if cursor_theme.is_some() {
        vars.push("XCURSOR_THEME");
    }
    if x11_display.is_some() {
        vars.push("DISPLAY");
    }
    cmd.arg("--systemd").args(&vars);
    cmd.env("WAYLAND_DISPLAY", wayland_display)
        .env("XDG_CURRENT_DESKTOP", "leaf")
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XCURSOR_SIZE", cursor_size.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(ref theme) = cursor_theme {
        cmd.env("XCURSOR_THEME", theme);
    }
    if let Some(ref display) = x11_display {
        cmd.env("DISPLAY", display);
    }
    crate::state::reset_child_signals(&mut cmd);

    match cmd.spawn() {
        Ok(mut child) => {
            info!(
                "exported session environment via dbus-update-activation-environment \
                 (WAYLAND_DISPLAY={wayland_display}, XDG_CURRENT_DESKTOP=leaf, \
                 XDG_SESSION_TYPE=wayland, DISPLAY={x11_display:?}, \
                 XCURSOR_THEME={cursor_theme:?}, XCURSOR_SIZE={cursor_size})"
            );
            static PORTALS_RESTARTED: AtomicBool = AtomicBool::new(false);
            let should_restart_portals = !PORTALS_RESTARTED.swap(true, Ordering::AcqRel);
            let _ = thread::Builder::new()
                .name("leaf-env-sync".into())
                .spawn(move || {
                    let _ = child.wait();
                    if clear_stale_display {
                        let mut unset_cmd = Command::new("systemctl");
                        unset_cmd
                            .args(["--user", "unset-environment", "DISPLAY"])
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null());
                        crate::state::reset_child_signals(&mut unset_cmd);
                        let _ = unset_cmd.status();
                    }
                    if should_restart_portals {
                        // Clear any `failed` state left by a rapid logout/re-login so `dbus-daemon`
                        // does not stall for 120s waiting on a dead activation of the GTK portal.
                        let mut reset_cmd = Command::new("systemctl");
                        reset_cmd
                            .args([
                                "--user",
                                "reset-failed",
                                "xdg-desktop-portal.service",
                                "xdg-desktop-portal-gtk.service",
                                "xdg-desktop-portal-wlr.service",
                            ])
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null());
                        crate::state::reset_child_signals(&mut reset_cmd);
                        let _ = reset_cmd.status();

                        for unit in [
                            "xdg-desktop-portal-gtk.service",
                            "xdg-desktop-portal.service",
                        ] {
                            let mut restart_cmd = Command::new("systemctl");
                            restart_cmd
                                .args(["--user", "restart", "--no-block", unit])
                                .stdin(Stdio::null())
                                .stdout(Stdio::null())
                                .stderr(Stdio::null());
                            crate::state::reset_child_signals(&mut restart_cmd);
                            let _ = restart_cmd.status();
                        }
                    }
                });
        }
        Err(err) => {
            warn!(
                "best-effort dbus-update-activation-environment failed (continuing startup): {err}"
            );
        }
    }
}

/// Best-effort export of updated `XCURSOR_THEME` and `XCURSOR_SIZE` to D-Bus/systemd after
/// `leafctl reload` when `cursor` config changes.
fn export_cursor_activation_environment(state: &mut LeafState) {
    if state.wayland_display.is_none() {
        return;
    }
    let (cursor_theme, cursor_size) = cursor::effective_cursor_env(&state.config.cursor);
    let mut cmd = Command::new("dbus-update-activation-environment");
    let mut vars = vec!["XCURSOR_SIZE"];
    if cursor_theme.is_some() {
        vars.push("XCURSOR_THEME");
    }
    cmd.arg("--systemd")
        .args(&vars)
        .env("XCURSOR_SIZE", cursor_size.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(ref theme) = cursor_theme {
        cmd.env("XCURSOR_THEME", theme);
    }
    crate::state::reset_child_signals(&mut cmd);
    match cmd.spawn() {
        Ok(child) => {
            state.track_spawned_child(child);
        }
        Err(err) => {
            warn!("best-effort cursor env export failed: {err}");
        }
    }
}

/// Execute `spawn-at-startup` commands once at compositor startup after both the Wayland
/// listening socket (`WAYLAND_DISPLAY`) and IPC socket (`LEAF_SOCKET`) are bound.
pub fn run_startup_commands(state: &mut LeafState) {
    let commands = state.config.spawn_at_startup.clone();
    for argv in &commands {
        if let Err(err) = input::spawn_command(state, argv) {
            warn!("spawn-at-startup command failed: {err}");
        }
    }
}

fn offset_to_line_col(src: &str, offset: usize) -> (usize, usize) {
    let clamped = offset.min(src.len());
    let mut line = 1usize;
    let mut col = 1usize;
    for (idx, ch) in src.char_indices() {
        if idx >= clamped {
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    (line, col)
}

fn format_config_error(err: &ConfigError) -> String {
    match err {
        ConfigError::Syntax(kdl_err) => {
            if kdl_err.diagnostics.is_empty() {
                format!("KDL syntax error in config: {kdl_err}")
            } else {
                let details: Vec<String> = kdl_err
                    .diagnostics
                    .iter()
                    .map(|diag| {
                        let (line, col) = offset_to_line_col(&kdl_err.input, diag.span.offset());
                        let msg = diag
                            .message
                            .as_deref()
                            .or(diag.label.as_deref())
                            .unwrap_or("syntax error");
                        format!("line {line}, col {col}: {msg}")
                    })
                    .collect();
                format!("KDL syntax error in config: {}", details.join("; "))
            }
        }
        ConfigError::Validation { count, errors } => {
            let details: Vec<&str> = errors.iter().map(|e| e.message.as_str()).collect();
            format!(
                "configuration validation failed ({count} error(s)): {}",
                details.join("; ")
            )
        }
        other => other.to_string(),
    }
}
