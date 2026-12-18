//! Atomic configuration reload, live-state reconciliation, and initial `spawn-at-startup`
//! execution.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use std::{env, thread};

use leaf_config::{Config, ConfigError, load_from_path};
use leaf_core::{CoreEvent, MonitorId};
use tracing::{debug, info, warn};

use crate::handlers::xwayland;
use crate::input::{self, keybinds};
use crate::render::cursor;
use crate::state::LeafState;

/// System-wide fallback configuration path checked when no user config exists.
pub const SYSTEM_CONFIG_PATH: &str = "/etc/leaf/config.kdl";

/// Optional `systemd --user` target started after session environment export and stopped on clean
/// compositor exit.
pub const SESSION_TARGET: &str = "leaf-session.target";

/// Standard `systemd --user` graphical session target bound to [`SESSION_TARGET`] and explicitly
/// stopped on clean compositor exit so `PartOf=graphical-session.target` services tear down
/// cleanly rather than relying on `StopWhenUnneeded=yes`.
pub const GRAPHICAL_SESSION_TARGET: &str = "graphical-session.target";

/// Tracks whether [`export_session_environment`] started systemd user session services so
/// [`stop_session_target`] is a no-op on early startup failures before session export ran.
static SESSION_SERVICES_STARTED: AtomicBool = AtomicBool::new(false);

/// How `leaf` resolves its configuration file on startup and `leafctl reload`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigSource {
    /// Explicit `--config <path>` provided on the CLI (or configured in tests).
    Explicit(PathBuf),
    /// Default lookup chain when `--config` is omitted:
    /// user config (`$XDG_CONFIG_HOME/leaf/config.kdl` or `~/.config/leaf/config.kdl`)
    /// → system config (`/etc/leaf/config.kdl`)
    /// → built-in [`Config::fallback_default()`].
    DefaultLookup {
        user_path: Option<PathBuf>,
        system_path: PathBuf,
    },
}

impl ConfigSource {
    /// Build the standard default lookup chain from the current process environment.
    #[must_use]
    pub fn default_lookup() -> Self {
        Self::DefaultLookup {
            user_path: default_user_config_path(),
            system_path: PathBuf::from(SYSTEM_CONFIG_PATH),
        }
    }

    /// Resolve the active configuration file path on disk, if any exists.
    #[must_use]
    pub fn resolve_existing_path(&self) -> Option<PathBuf> {
        match self {
            Self::Explicit(path) => Some(path.clone()),
            Self::DefaultLookup {
                user_path,
                system_path,
            } => {
                if let Some(path) = user_path
                    && path.exists()
                {
                    return Some(path.clone());
                }
                if system_path.exists() {
                    return Some(system_path.clone());
                }
                None
            }
        }
    }
}

/// Resolve the user's default configuration path (`$XDG_CONFIG_HOME/leaf/config.kdl` or
/// `$HOME/.config/leaf/config.kdl`).
#[must_use]
pub fn default_user_config_path() -> Option<PathBuf> {
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join("leaf").join("config.kdl"));
    }
    env::var("HOME").ok().filter(|h| !h.is_empty()).map(|home| {
        PathBuf::from(home)
            .join(".config")
            .join("leaf")
            .join("config.kdl")
    })
}

/// Load the startup configuration from a [`ConfigSource`].
///
/// For [`ConfigSource::DefaultLookup`], falls back to [`Config::fallback_default()`] when neither
/// the user config nor the system config exists on disk.
pub fn load_startup_config(source: &ConfigSource) -> Result<Config, ConfigError> {
    match source {
        ConfigSource::Explicit(path) => {
            info!("loading config from {}", path.display());
            load_from_path(path)
        }
        ConfigSource::DefaultLookup { .. } => {
            if let Some(path) = source.resolve_existing_path() {
                info!("loading config from {}", path.display());
                load_from_path(&path)
            } else {
                info!(
                    "no config file found at user or system default paths; \
                     using built-in Config::fallback_default()"
                );
                Ok(Config::fallback_default())
            }
        }
    }
}

/// Atomically reload configuration from `state.config_source`.
///
/// When started without `--config`, re-evaluates the default lookup chain
/// (`$XDG_CONFIG_HOME/leaf/config.kdl` / `~/.config/leaf/config.kdl` → `/etc/leaf/config.kdl`)
/// so creating a user config and reloading picks it up immediately.
///
/// Parses and semantically validates the entire KDL configuration (root + all `include`d files)
/// before mutating any live state. On failure, live state is left completely untouched and a
/// diagnostic error string identifying the offending file is returned.
pub fn reload_config(state: &mut LeafState) -> Result<(), String> {
    let Some(source) = state.config_source.clone() else {
        let msg = "no configuration file path configured".to_string();
        warn!("config reload failed: {msg}");
        return Err(msg);
    };

    let Some(path) = source.resolve_existing_path() else {
        let msg = format!(
            "no configuration file found at default paths (~/.config/leaf/config.kdl or {SYSTEM_CONFIG_PATH})"
        );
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
    run_reload_commands(state);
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
    // 0a. Compile keybindings before mutating any live state (including XKB keymap) so an
    //     invalid keysym fails reload atomically.
    let compiled_keymap = keybinds::CompiledKeymap::try_compile(&new_config.modes)?;

    // 0b. Validate and apply live keyboard XKB keymap before mutating any state so an invalid
    //     XKB config fails atomically without desyncing `wl_keyboard` and `state.config`.
    //     Only reload the XKB keymap when XKB layout/variant/model/options actually changed.
    let old_kb = &state.config.input.keyboard;
    let new_kb = &new_config.input.keyboard;
    let old_effective_kb = keybinds::effective_keyboard_config(old_kb, state.locale1_xkb.as_ref());
    let new_effective_kb = keybinds::effective_keyboard_config(new_kb, state.locale1_xkb.as_ref());
    let xkb_changed = !keybinds::xkb_fields_equal(&old_effective_kb, &new_effective_kb);
    let repeat_changed =
        old_kb.repeat_rate != new_kb.repeat_rate || old_kb.repeat_delay != new_kb.repeat_delay;
    let numlock_changed = old_kb.numlock != new_kb.numlock;
    let cursor_theme_changed = state.config.cursor.theme != new_config.cursor.theme
        || state.config.cursor.size != new_config.cursor.size;
    let old_hide_when_typing = state.config.cursor.hide_when_typing;
    let old_inactive_ms = state.config.cursor.hide_after_inactive_ms;
    let old_environment = state.config.environment.clone();
    let old_xwayland_enabled = state.config.xwayland.enabled;

    if (xkb_changed || repeat_changed || numlock_changed)
        && let Some(keyboard) = state.seat.get_keyboard()
    {
        if xkb_changed {
            let xkb_cfg = keybinds::xkb_config_from_keyboard(&new_effective_kb);
            if let Err(err) = keyboard.set_xkb_config(state, xkb_cfg) {
                let msg = format!("failed to apply reloaded XKB keymap: {err}");
                warn!("{msg}");
                return Err(msg);
            }
            state.virtual_keyboard.on_seat_keymap_reloaded();
        }
        if repeat_changed || xkb_changed {
            keyboard.change_repeat_info(new_kb.repeat_rate, new_kb.repeat_delay);
        }
        if numlock_changed || xkb_changed {
            keybinds::apply_numlock_state(&keyboard, new_kb.numlock);
        }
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

    // 3. Commit the new validated config (`general`, `theme`, `cursor`, `input`, `outputs`, `xwayland`, `environment`, `switches`, `modes`).
    state.cancel_keybind_repeat();
    state.config = new_config;
    state.sync_output_device_names();
    state.keybinds.set_keymap(compiled_keymap);
    if old_xwayland_enabled != state.config.xwayland.enabled {
        info!(
            "xwayland.enabled changed on reload ({} -> {}); full XWayland startup/teardown takes effect on next session restart",
            old_xwayland_enabled, state.config.xwayland.enabled
        );
    }
    xwayland::sync_xwayland_scale_and_dpi(state, cursor_theme_changed);

    // 4. Reconcile output mirror overrides and mark backend output, input, and cursor
    //    reconciliation dirty so DRM/libinput/winit backends apply updated connector,
    //    touchpad, and cursor theme settings on the next tick.
    state.output_mirror_overrides.clear();
    state.output_config_dirty = true;
    state.pointer.device_scroll_factors.clear();
    state.touch_output_map.clear();
    state.input_config_dirty = true;
    if cursor_theme_changed {
        state.cursor_config_dirty = true;
        export_cursor_activation_environment(state);
    }
    if old_environment != state.config.environment {
        export_reloaded_environment(state, &old_environment);
    }
    state.reconcile_cursor_auto_hide(old_hide_when_typing, old_inactive_ms);

    // 5. Reset active keybinding mode to `"default"` and clear suppressed keys/gestures.
    state.keybinds.clear_suppressed();
    state.gestures.reset();
    state.reset_interaction_mode();

    // 6. Request redraw on all outputs so theme/background changes take effect immediately.
    let monitor_ids: Vec<MonitorId> = state.outputs.keys().copied().collect();
    for mid in monitor_ids {
        state.redraw_requested.insert(mid);
    }

    Ok(())
}

/// Returns `true` for compositor-managed environment variables that must remain authoritative
/// even if a user specifies them in `environment { ... }`.
#[must_use]
fn is_compositor_managed_env(key: &str) -> bool {
    matches!(
        key,
        "WAYLAND_DISPLAY" | "LEAF_SOCKET" | "XDG_ACTIVATION_TOKEN" | "DESKTOP_STARTUP_ID"
    )
}

/// Environment variables unset from `systemd --user` on clean compositor exit.
const SESSION_EXIT_UNSET_VARS: &[&str] = &[
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_TYPE",
    "XDG_SESSION_ID",
    "LEAF_SOCKET",
];

#[derive(Debug, Default)]
struct SessionEnvExport {
    vars: Vec<String>,
    env: BTreeMap<String, String>,
    unset_vars: Vec<String>,
}

fn build_session_env_export(
    state: &LeafState,
    wayland_display: &str,
    process_display_set: bool,
    xdg_session_id: Option<&str>,
) -> SessionEnvExport {
    let x11_display = state.xwayland_display.map(|n| format!(":{n}"));
    let leaf_socket = state.leaf_socket.as_deref();
    let clear_stale_display = x11_display.is_none()
        && !process_display_set
        && !matches!(state.config.environment.get("DISPLAY"), Some(Some(_)));
    let (cursor_theme, cursor_size) = cursor::effective_cursor_env(&state.config.cursor);
    let xdg_session_id = xdg_session_id.filter(|v| !v.is_empty());

    let mut vars: Vec<String> = vec![
        "WAYLAND_DISPLAY".to_string(),
        "XDG_CURRENT_DESKTOP".to_string(),
        "XDG_SESSION_TYPE".to_string(),
        "XCURSOR_SIZE".to_string(),
    ];
    let mut env_map = BTreeMap::new();
    env_map.insert("XDG_CURRENT_DESKTOP".to_string(), "leaf".to_string());
    env_map.insert("XDG_SESSION_TYPE".to_string(), "wayland".to_string());
    env_map.insert("XCURSOR_SIZE".to_string(), cursor_size.to_string());

    if let Some(session_id) = xdg_session_id {
        vars.push("XDG_SESSION_ID".to_string());
        env_map.insert("XDG_SESSION_ID".to_string(), session_id.to_string());
    }
    if let Some(theme) = cursor_theme {
        vars.push("XCURSOR_THEME".to_string());
        env_map.insert("XCURSOR_THEME".to_string(), theme);
    }
    if let Some(display) = x11_display {
        vars.push("DISPLAY".to_string());
        env_map.insert("DISPLAY".to_string(), display);
    }
    if leaf_socket.is_some() {
        vars.push("LEAF_SOCKET".to_string());
    }

    let mut unset_vars: Vec<String> = Vec::new();
    if clear_stale_display {
        unset_vars.push("DISPLAY".to_string());
    }

    for (key, value) in &state.config.environment {
        if is_compositor_managed_env(key) {
            continue;
        }
        match value {
            Some(val) => {
                if !vars.iter().any(|v| v == key) {
                    vars.push(key.clone());
                }
                env_map.insert(key.clone(), val.clone());
            }
            None => {
                vars.retain(|v| v != key);
                env_map.remove(key);
                if !unset_vars.iter().any(|v| v == key) {
                    unset_vars.push(key.clone());
                }
            }
        }
    }

    // Keep compositor-managed `WAYLAND_DISPLAY` and `LEAF_SOCKET` authoritative.
    env_map.insert("WAYLAND_DISPLAY".to_string(), wayland_display.to_string());
    if let Some(socket) = leaf_socket {
        env_map.insert("LEAF_SOCKET".to_string(), socket.to_string());
    }

    SessionEnvExport {
        vars,
        env: env_map,
        unset_vars,
    }
}

/// Export `WAYLAND_DISPLAY`, `LEAF_SOCKET`, `XDG_CURRENT_DESKTOP=leaf`,
/// `XDG_SESSION_TYPE=wayland`, `XDG_SESSION_ID` (when set in the compositor's environment),
/// `XCURSOR_THEME`/`XCURSOR_SIZE`, (when XWayland is active) `DISPLAY=:<n>`, and user-configured
/// `environment { ... }` variables to the D-Bus and systemd user activation environments on
/// bare-metal (`udev`) startup (best-effort, non-blocking) so companion services like
/// `polkit-soteria`, `hyprpolkitagent`, `waybar`, and `xdg-desktop-portal-*` connect cleanly.
///
/// Also unsets any `environment { KEY #null }` variables (and stale `DISPLAY` when XWayland is
/// inactive and `DISPLAY` is unset in `leaf`'s own environment) via
/// `systemctl --user unset-environment` and refreshes `xdg-desktop-portal.service`.
///
/// No-op in nested (`winit`) and headless instances (`!state.manages_user_session`) so they
/// never clobber the host session's D-Bus/systemd environment or lifecycle targets.
pub fn export_session_environment(state: &LeafState) {
    if !state.manages_user_session {
        return;
    }
    let Some(ref wayland_display) = state.wayland_display else {
        return;
    };

    let xdg_session_id = env::var("XDG_SESSION_ID").ok().filter(|v| !v.is_empty());
    let export = build_session_env_export(
        state,
        wayland_display,
        env::var_os("DISPLAY").is_some(),
        xdg_session_id.as_deref(),
    );
    let unset_vars = export.unset_vars;

    let mut cmd = Command::new("dbus-update-activation-environment");
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (key, val) in &export.env {
        cmd.env(key, val);
    }
    cmd.arg("--systemd").args(&export.vars);
    crate::state::reset_child_signals(&mut cmd);

    match cmd.spawn() {
        Ok(mut child) => {
            let leaf_socket = state.leaf_socket.as_deref();
            let x11_display = export.env.get("DISPLAY");
            let cursor_theme = export.env.get("XCURSOR_THEME");
            let cursor_size = export.env.get("XCURSOR_SIZE");
            info!(
                "exported session environment via dbus-update-activation-environment \
                 (WAYLAND_DISPLAY={wayland_display}, LEAF_SOCKET={leaf_socket:?}, \
                 XDG_CURRENT_DESKTOP=leaf, XDG_SESSION_TYPE=wayland, \
                 XDG_SESSION_ID={xdg_session_id:?}, DISPLAY={x11_display:?}, \
                 XCURSOR_THEME={cursor_theme:?}, XCURSOR_SIZE={cursor_size:?})"
            );
            let should_start_session_services =
                !SESSION_SERVICES_STARTED.swap(true, Ordering::AcqRel);
            let _ = thread::Builder::new()
                .name("leaf-env-sync".into())
                .spawn(move || {
                    let _ = child.wait();
                    if !unset_vars.is_empty() {
                        let mut unset_cmd = Command::new("systemctl");
                        unset_cmd
                            .args(["--user", "unset-environment"])
                            .args(&unset_vars)
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null());
                        crate::state::reset_child_signals(&mut unset_cmd);
                        let _ = unset_cmd.status();
                    }
                    if should_start_session_services {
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

                        start_session_target();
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

/// Best-effort export of updated `environment { ... }` variables (and `systemctl --user
/// unset-environment` for keys set to `#null` or removed from the previous config) after reload.
fn export_reloaded_environment(state: &mut LeafState, old_env: &BTreeMap<String, Option<String>>) {
    if !state.manages_user_session || state.wayland_display.is_none() {
        return;
    }

    let mut set_vars: Vec<(String, String)> = Vec::new();
    let mut unset_vars: Vec<String> = Vec::new();

    for (key, value) in &state.config.environment {
        if is_compositor_managed_env(key) {
            continue;
        }
        match value {
            Some(val) => {
                if old_env.get(key) != Some(&Some(val.clone())) {
                    set_vars.push((key.clone(), val.clone()));
                }
            }
            None => {
                if old_env.get(key) != Some(&None) {
                    unset_vars.push(key.clone());
                }
            }
        }
    }

    for key in old_env.keys() {
        if is_compositor_managed_env(key) {
            continue;
        }
        if !state.config.environment.contains_key(key) {
            unset_vars.push(key.clone());
        }
    }

    if !set_vars.is_empty() {
        let mut cmd = Command::new("dbus-update-activation-environment");
        cmd.arg("--systemd");
        for (key, val) in &set_vars {
            cmd.arg(key);
            cmd.env(key, val);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        crate::state::reset_child_signals(&mut cmd);
        match cmd.spawn() {
            Ok(child) => state.track_spawned_child(child),
            Err(err) => warn!("best-effort reloaded environment export failed: {err}"),
        }
    }

    if !unset_vars.is_empty() {
        let mut cmd = Command::new("systemctl");
        cmd.args(["--user", "unset-environment"])
            .args(&unset_vars)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        crate::state::reset_child_signals(&mut cmd);
        match cmd.spawn() {
            Ok(child) => state.track_spawned_child(child),
            Err(err) => warn!("best-effort reloaded environment unset failed: {err}"),
        }
    }
}

/// Maximum time [`stop_session_target`] waits for `systemctl --user stop` to finish stopping
/// `PartOf=graphical-session.target` services before closing the Wayland display socket.
const SESSION_STOP_TIMEOUT: Duration = Duration::from_secs(2);

/// Best-effort, non-blocking activation of `leaf-session.target` via `systemctl --user`.
///
/// Silently ignored on non-systemd systems or when the unit is not installed.
fn start_session_target() {
    run_systemctl_targets("start", &[SESSION_TARGET], None);
}

/// Best-effort deactivation of `leaf-session.target` and `graphical-session.target` via
/// `systemctl --user` on compositor exit.
///
/// Called before dropping the Wayland display socket and waited on with a bounded timeout
/// ([`SESSION_STOP_TIMEOUT`]) so `PartOf=graphical-session.target` services (e.g. `waybar`,
/// `mako`, `swayidle`) receive `SIGTERM` from systemd while the socket is still alive rather than
/// hitting `Broken pipe`, crash-looping via `Restart=on-failure`, and tripping `StartLimitBurst`
/// on a fast re-login.
///
/// Never hangs teardown or fails exit on non-systemd systems, and is a no-op if
/// [`export_session_environment`] never started session services (e.g., early startup failure)
/// or if already called during backend shutdown.
pub fn stop_session_target() {
    if !SESSION_SERVICES_STARTED.swap(false, Ordering::AcqRel) {
        return;
    }
    run_systemctl_targets(
        "stop",
        &[SESSION_TARGET, GRAPHICAL_SESSION_TARGET],
        Some(SESSION_STOP_TIMEOUT),
    );
    let mut unset_cmd = Command::new("systemctl");
    unset_cmd
        .args(["--user", "unset-environment"])
        .args(SESSION_EXIT_UNSET_VARS)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    crate::state::reset_child_signals(&mut unset_cmd);
    match unset_cmd.status() {
        Ok(status) if status.success() => {
            debug!("systemctl --user unset-environment succeeded on exit");
        }
        Ok(status) => {
            debug!("best-effort systemctl --user unset-environment exited with {status}");
        }
        Err(err) => {
            debug!("best-effort systemctl --user unset-environment skipped: {err}");
        }
    }
}

fn run_systemctl_targets(verb: &str, targets: &[&str], wait_timeout: Option<Duration>) {
    let mut cmd = Command::new("systemctl");
    cmd.args(["--user", verb]);
    if wait_timeout.is_none() {
        cmd.arg("--no-block");
    }
    cmd.args(targets)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    crate::state::reset_child_signals(&mut cmd);
    let target_list = targets.join(" ");

    match wait_timeout {
        None => match cmd.status() {
            Ok(status) if status.success() => {
                debug!("systemctl --user {verb} --no-block {target_list} succeeded");
            }
            Ok(status) => {
                debug!(
                    "best-effort systemctl --user {verb} --no-block {target_list} exited with {status}"
                );
            }
            Err(err) => {
                debug!(
                    "best-effort systemctl --user {verb} --no-block {target_list} skipped: {err}"
                );
            }
        },
        Some(timeout) => match cmd.spawn() {
            Ok(mut child) => {
                let deadline = Instant::now() + timeout;
                loop {
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            if status.success() {
                                debug!("systemctl --user {verb} {target_list} succeeded");
                            } else {
                                debug!(
                                    "best-effort systemctl --user {verb} {target_list} exited with {status}"
                                );
                            }
                            break;
                        }
                        Ok(None) => {
                            if Instant::now() >= deadline {
                                debug!(
                                    "best-effort systemctl --user {verb} {target_list} timed out after {timeout:?}; detaching"
                                );
                                let _ = child.kill();
                                let _ = child.wait();
                                break;
                            }
                            thread::sleep(Duration::from_millis(20));
                        }
                        Err(err) => {
                            debug!(
                                "best-effort systemctl --user {verb} {target_list} wait failed: {err}"
                            );
                            break;
                        }
                    }
                }
            }
            Err(err) => {
                debug!("best-effort systemctl --user {verb} {target_list} skipped: {err}");
            }
        },
    }
}

/// Best-effort export of updated `XCURSOR_THEME` and `XCURSOR_SIZE` to D-Bus/systemd after
/// `leafctl reload` when `cursor` config changes.
fn export_cursor_activation_environment(state: &mut LeafState) {
    if !state.manages_user_session || state.wayland_display.is_none() {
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

/// Execute `spawn-at-startup` commands followed by `spawn-on-reload` commands once at compositor
/// startup after both the Wayland listening socket (`WAYLAND_DISPLAY`) and IPC socket
/// (`LEAF_SOCKET`) are bound.
pub fn run_startup_commands(state: &mut LeafState) {
    let commands = state.config.spawn_at_startup.clone();
    for argv in &commands {
        if let Err(err) = input::spawn_command(state, argv) {
            warn!("spawn-at-startup command failed: {err}");
        }
    }
    run_reload_commands(state);
}

/// Execute `spawn-on-reload` commands (invoked at startup after `spawn-at-startup` and after
/// every successful `reload_config()`).
pub fn run_reload_commands(state: &mut LeafState) {
    let commands = state.config.spawn_on_reload.clone();
    for argv in &commands {
        if let Err(err) = input::spawn_command(state, argv) {
            warn!("spawn-on-reload command failed: {err}");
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
        ConfigError::Syntax { file, errors } => {
            if errors.is_empty() {
                format!("KDL syntax error in '{file}'")
            } else {
                let details: Vec<String> = errors
                    .iter()
                    .map(|diag| {
                        let (line, col) = offset_to_line_col(diag.src.inner(), diag.span.offset());
                        format!("line {line}, col {col}: {}", diag.message)
                    })
                    .collect();
                format!("KDL syntax error in '{file}': {}", details.join("; "))
            }
        }
        ConfigError::Validation { count, errors } => {
            let details: Vec<String> = errors
                .iter()
                .map(|e| format!("{}: {}", e.src.name(), e.message))
                .collect();
            format!(
                "configuration validation failed ({count} error(s)): {}",
                details.join("; ")
            )
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::reexports::calloop::EventLoop;
    use smithay::reexports::wayland_server::Display;

    #[test]
    fn nested_session_does_not_export_systemd_environment_or_start_targets() {
        let event_loop: EventLoop<'static, LeafState> = EventLoop::try_new().unwrap();
        let display: Display<LeafState> = Display::new().unwrap();
        let mut state = LeafState::new(display.handle(), event_loop.handle(), Config::default())
            .expect("LeafState::new should succeed");

        assert!(
            !state.manages_user_session,
            "LeafState::new must default manages_user_session to false"
        );
        state.wayland_display = Some("wayland-nested-test".to_string());
        state
            .config
            .environment
            .insert("LEAF_NESTED_TEST".to_string(), Some("1".to_string()));

        export_session_environment(&state);
        assert!(
            !SESSION_SERVICES_STARTED.load(Ordering::Acquire),
            "nested session must not mark systemd user session services started"
        );

        let old_env = BTreeMap::new();
        export_reloaded_environment(&mut state, &old_env);
        export_cursor_activation_environment(&mut state);
        assert!(
            state.pending_children.is_empty(),
            "nested session must not spawn dbus-update-activation-environment or systemctl"
        );
    }

    #[test]
    fn session_env_export_forwards_xdg_session_id_when_set() {
        let event_loop: EventLoop<'static, LeafState> = EventLoop::try_new().unwrap();
        let display: Display<LeafState> = Display::new().unwrap();
        let mut state = LeafState::new(display.handle(), event_loop.handle(), Config::default())
            .expect("LeafState::new should succeed");
        state.leaf_socket = Some("/run/user/1000/leaf.sock".to_string());

        let with_id = build_session_env_export(&state, "wayland-1", false, Some("42"));
        assert!(with_id.vars.iter().any(|v| v == "XDG_SESSION_ID"));
        assert_eq!(
            with_id.env.get("XDG_SESSION_ID").map(String::as_str),
            Some("42")
        );
        assert_eq!(
            with_id.env.get("WAYLAND_DISPLAY").map(String::as_str),
            Some("wayland-1")
        );
        assert_eq!(
            with_id.env.get("LEAF_SOCKET").map(String::as_str),
            Some("/run/user/1000/leaf.sock")
        );

        let without_id = build_session_env_export(&state, "wayland-1", false, None);
        assert!(!without_id.vars.iter().any(|v| v == "XDG_SESSION_ID"));
        assert!(!without_id.env.contains_key("XDG_SESSION_ID"));

        let empty_id = build_session_env_export(&state, "wayland-1", false, Some(""));
        assert!(!empty_id.vars.iter().any(|v| v == "XDG_SESSION_ID"));
        assert!(!empty_id.env.contains_key("XDG_SESSION_ID"));

        state
            .config
            .environment
            .insert("XDG_SESSION_ID".to_string(), None);
        let unset_by_config = build_session_env_export(&state, "wayland-1", false, Some("42"));
        assert!(!unset_by_config.vars.iter().any(|v| v == "XDG_SESSION_ID"));
        assert!(!unset_by_config.env.contains_key("XDG_SESSION_ID"));
        assert!(
            unset_by_config
                .unset_vars
                .iter()
                .any(|v| v == "XDG_SESSION_ID")
        );
    }

    #[test]
    fn session_exit_unset_vars_includes_xdg_session_id() {
        for var in [
            "WAYLAND_DISPLAY",
            "DISPLAY",
            "XDG_CURRENT_DESKTOP",
            "XDG_SESSION_TYPE",
            "XDG_SESSION_ID",
            "LEAF_SOCKET",
        ] {
            assert!(
                SESSION_EXIT_UNSET_VARS.contains(&var),
                "SESSION_EXIT_UNSET_VARS must include {var}"
            );
        }
    }
}
