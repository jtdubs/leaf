//! Layout template save/restore handlers and `/proc` client spawn-info helpers.

use std::collections::HashMap;
use std::fs;

use leaf_core::{LayoutTemplate, WindowId};
use smithay::reexports::wayland_server::DisplayHandle;
use tracing::warn;

use crate::input;
use crate::state::{LeafState, ManagedWindow};

impl LeafState {
    /// Export workspace layout(s) as a [`LayoutTemplate`], optionally enriching
    /// each window with its client's `/proc/<pid>/cmdline` and `/proc/<pid>/cwd` via
    /// `SO_PEERCRED` (`Client::get_credentials`).
    pub fn handle_layout_save(
        &self,
        workspace: Option<&str>,
        all: bool,
        with_apps: bool,
    ) -> Result<LayoutTemplate, String> {
        if all && workspace.is_some() {
            return Err("cannot specify both --workspace and --all".to_string());
        }

        let target_ws: Option<String> = if all {
            None
        } else if let Some(name) = workspace {
            Some(name.to_string())
        } else {
            let active_id = self.core.active_or_fallback_workspace();
            self.core
                .workspaces
                .get(active_id)
                .map(|ws| ws.name.clone())
        };

        let mapped = &self.mapped_windows;
        let dh = &self.display_handle;
        self.core
            .export_layout_with(target_ws.as_deref(), |wid| {
                if with_apps {
                    resolve_window_spawn_info(mapped, dh, wid)
                } else {
                    (None, None)
                }
            })
            .map_err(|err| err.to_string())
    }

    /// Restore a [`LayoutTemplate`] into target workspace(s), execute resulting
    /// compositor effects, and optionally spawn recorded applications.
    pub fn handle_layout_restore(
        &mut self,
        template: &LayoutTemplate,
        workspace: Option<&str>,
        spawn: bool,
        replace: bool,
    ) -> Result<(), String> {
        let plan = self
            .core
            .restore_layout(template, workspace, replace)
            .map_err(|err| err.to_string())?;
        self.solid_elements.prune_stale_receptacles(&self.core);
        self.execute_effects(plan.effects);

        if spawn {
            for entry in &plan.spawns {
                if let Err(err) =
                    input::spawn_command_in_dir(self, &entry.cmdline, entry.cwd.as_deref())
                {
                    warn!("layout restore spawn skipped: {err}");
                }
            }
        }

        Ok(())
    }
}

/// Resolve `(cmdline, cwd)` for a mapped Wayland or X11 window via [`ManagedWindow::client_pid`]
/// and `/proc/<pid>/{cmdline,cwd}`, gracefully returning `(None, None)` on any error.
fn resolve_window_spawn_info(
    mapped_windows: &HashMap<WindowId, ManagedWindow>,
    display_handle: &DisplayHandle,
    window_id: WindowId,
) -> (Option<Vec<String>>, Option<String>) {
    let Some(window) = mapped_windows.get(&window_id) else {
        return (None, None);
    };
    let Some(pid) = window.client_pid(display_handle) else {
        return (None, None);
    };
    read_proc_spawn_info(pid)
}

fn read_proc_spawn_info(pid: i32) -> (Option<Vec<String>>, Option<String>) {
    let cmdline = fs::read(format!("/proc/{pid}/cmdline"))
        .ok()
        .and_then(|bytes| parse_proc_cmdline(&bytes));
    let cwd = fs::read_link(format!("/proc/{pid}/cwd"))
        .ok()
        .map(|path| path.to_string_lossy().into_owned());
    (cmdline, cwd)
}

fn parse_proc_cmdline(bytes: &[u8]) -> Option<Vec<String>> {
    if bytes.is_empty() {
        return None;
    }
    let trimmed = bytes.strip_suffix(b"\0").unwrap_or(bytes);
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<String> = trimmed
        .split(|&b| b == 0)
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect();
    if parts.is_empty() || parts[0].is_empty() {
        None
    } else {
        Some(parts)
    }
}
