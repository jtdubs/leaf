//! Native Waybar `custom/leaf` JSON status stream (`leafctl waybar`).
//!
//! Emits compact newline-delimited JSON objects compatible with Waybar's `return-type: "json"`
//! custom modules:
//! - Emits empty `text` (`""`) during normal tiled operation in `default` mode so Waybar keeps
//!   the module hidden (matching `sway/mode`).
//! - Displays a concise badge when the focused workspace is in `monocle` layout and/or a
//!   non-default keybinding mode (`layout`, `visual`, `resize`) is active.

use std::io::{self, Write};
use std::path::Path;

use leaf_core::LayoutMode;
use leaf_ipc::{EventKind, IpcEvent, Query, Request, ResponseData, WorkspaceSnapshot};
use serde_json::json;

use crate::client::{self, ClientError};

const DEFAULT_MODE: &str = "default";

/// Query live workspace state, emit the initial Waybar JSON status line, and stream updates on
/// every `workspace`, `focus`, or `mode` IPC event until the compositor closes or stdout breaks.
pub fn run(socket_override: Option<&Path>) -> Result<(), ClientError> {
    let socket_path = client::resolve_socket_path(socket_override)?;
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    stream_to_writer(&socket_path, &mut handle)
}

fn stream_to_writer<W: Write>(socket_path: &Path, writer: &mut W) -> Result<(), ClientError> {
    let mut current_mode = DEFAULT_MODE.to_string();
    let mut last_line: Option<String> = None;

    if let Err(err) = emit_current_status(socket_path, &current_mode, &mut last_line, writer) {
        if matches!(&err, ClientError::Io(io_err) if io_err.kind() == io::ErrorKind::BrokenPipe) {
            return Ok(());
        }
        return Err(err);
    }

    let kinds = vec![EventKind::Workspace, EventKind::Focus, EventKind::Mode];
    client::subscribe(socket_path, kinds, |event| {
        if let IpcEvent::ModeChanged { mode } = event {
            current_mode = if mode.is_empty() {
                DEFAULT_MODE.to_string()
            } else {
                mode
            };
        }

        match emit_current_status(socket_path, &current_mode, &mut last_line, writer) {
            Ok(()) => Ok(()),
            Err(ClientError::Io(io_err)) => Err(io_err),
            // Ignore transient query errors; if the compositor exited, `subscribe` will hit EOF.
            Err(_) => Ok(()),
        }
    })
}

fn emit_current_status<W: Write>(
    socket_path: &Path,
    current_mode: &str,
    last_line: &mut Option<String>,
    writer: &mut W,
) -> Result<(), ClientError> {
    let resp = client::send_request(socket_path, &Request::Query(Query::Workspaces))?;
    if !resp.is_ok() {
        return Err(ClientError::Remote(resp.error.unwrap_or_else(|| {
            "compositor returned an unspecified error".to_string()
        })));
    }
    let workspaces = match resp.data {
        Some(ResponseData::Workspaces(ws)) => ws,
        _ => {
            return Err(ClientError::Remote(
                "compositor returned unexpected response to workspaces query".to_string(),
            ));
        }
    };

    let line = format_waybar_status(&workspaces, current_mode);
    if last_line.as_deref() == Some(line.as_str()) {
        return Ok(());
    }
    writeln!(writer, "{line}")?;
    writer.flush()?;
    *last_line = Some(line);
    Ok(())
}

/// Format a Waybar `return-type: "json"` payload from the current workspace list and mode name.
#[must_use]
pub fn format_waybar_status(workspaces: &[WorkspaceSnapshot], current_mode: &str) -> String {
    let focused = workspaces.iter().find(|ws| ws.focused);
    let workspace_name = focused.map_or("-", |ws| ws.name.as_str());
    let layout = match focused.map(|ws| ws.layout) {
        Some(LayoutMode::Monocle) => "monocle",
        _ => "tiled",
    };

    let mode = if current_mode.is_empty() {
        DEFAULT_MODE
    } else {
        current_mode
    };

    let mut badges: Vec<&str> = Vec::with_capacity(2);
    if layout == "monocle" {
        badges.push("monocle");
    }
    if mode != DEFAULT_MODE {
        badges.push(mode);
    }

    let mut classes: Vec<String> = Vec::with_capacity(3);
    classes.push("leaf".to_string());
    classes.push(layout.to_string());
    if mode != DEFAULT_MODE {
        classes.push(format!("mode-{mode}"));
    }

    let payload = json!({
        "text": badges.join(" · "),
        "tooltip": format!("Workspace: {workspace_name}\nLayout: {layout}\nMode: {mode}"),
        "class": classes,
    });
    payload.to_string()
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;
    use std::time::{SystemTime, UNIX_EPOCH};
    use std::{env, fs, process, thread};

    use leaf_core::WorkspaceId;
    use leaf_ipc::Response;
    use serde_json::Value;

    use super::*;

    fn ws_snapshot(name: &str, focused: bool, layout: LayoutMode) -> WorkspaceSnapshot {
        WorkspaceSnapshot {
            id: WorkspaceId::from_ffi(1),
            name: name.to_string(),
            persistent: false,
            preferred_output: None,
            layout,
            monitor_id: None,
            monitor_name: None,
            focused,
            window_count: 1,
            tiled_count: 1,
            floating_count: 0,
            fullscreen: None,
            urgent: false,
            navigation_depth: None,
            resize_edge: None,
            visual_active: false,
        }
    }

    #[test]
    fn format_hidden_in_default_tiled() {
        let workspaces = vec![ws_snapshot("1", true, LayoutMode::Tiled)];
        let parsed: Value =
            serde_json::from_str(&format_waybar_status(&workspaces, "default")).unwrap();
        assert_eq!(parsed["text"], "");
        assert_eq!(
            parsed["tooltip"],
            "Workspace: 1\nLayout: tiled\nMode: default"
        );
        assert_eq!(parsed["class"], json!(["leaf", "tiled"]));
    }

    #[test]
    fn format_monocle_and_modes() {
        let monocle = vec![ws_snapshot("2", true, LayoutMode::Monocle)];
        let parsed: Value =
            serde_json::from_str(&format_waybar_status(&monocle, "default")).unwrap();
        assert_eq!(parsed["text"], "monocle");
        assert_eq!(parsed["class"], json!(["leaf", "monocle"]));

        let tiled = vec![ws_snapshot("3", true, LayoutMode::Tiled)];
        let parsed: Value = serde_json::from_str(&format_waybar_status(&tiled, "resize")).unwrap();
        assert_eq!(parsed["text"], "resize");
        assert_eq!(parsed["class"], json!(["leaf", "tiled", "mode-resize"]));

        let parsed: Value =
            serde_json::from_str(&format_waybar_status(&monocle, "visual")).unwrap();
        assert_eq!(parsed["text"], "monocle · visual");
        assert_eq!(
            parsed["tooltip"],
            "Workspace: 2\nLayout: monocle\nMode: visual"
        );
        assert_eq!(parsed["class"], json!(["leaf", "monocle", "mode-visual"]));
    }

    #[test]
    fn format_handles_no_focused_workspace() {
        let parsed: Value = serde_json::from_str(&format_waybar_status(&[], "")).unwrap();
        assert_eq!(parsed["text"], "");
        assert_eq!(
            parsed["tooltip"],
            "Workspace: -\nLayout: tiled\nMode: default"
        );
        assert_eq!(parsed["class"], json!(["leaf", "tiled"]));
    }

    #[test]
    fn stream_emits_initial_and_event_updates_with_dedup() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sock_path = env::temp_dir().join(format!(
            "leafctl-waybar-test-{}-{nanos}.sock",
            process::id()
        ));
        let _ = fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();

        let server = thread::spawn(move || {
            // 1. Initial Query::Workspaces (tiled)
            let (mut s1, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&s1).read_line(&mut line).unwrap();
            let resp = Response::ok(ResponseData::Workspaces(vec![ws_snapshot(
                "1",
                true,
                LayoutMode::Tiled,
            )]));
            s1.write_all(leaf_ipc::encode_line(&resp).unwrap().as_bytes())
                .unwrap();

            // 2. Subscribe connection
            let (mut sub, _) = listener.accept().unwrap();
            line.clear();
            BufReader::new(&sub).read_line(&mut line).unwrap();
            sub.write_all(
                leaf_ipc::encode_line(&Response::ok_empty())
                    .unwrap()
                    .as_bytes(),
            )
            .unwrap();
            sub.flush().unwrap();

            // Event 1: ModeChanged -> "resize"
            sub.write_all(
                leaf_ipc::encode_line(&IpcEvent::ModeChanged {
                    mode: "resize".to_string(),
                })
                .unwrap()
                .as_bytes(),
            )
            .unwrap();
            sub.flush().unwrap();

            let (mut s2, _) = listener.accept().unwrap();
            line.clear();
            BufReader::new(&s2).read_line(&mut line).unwrap();
            s2.write_all(leaf_ipc::encode_line(&resp).unwrap().as_bytes())
                .unwrap();

            // Event 2: FocusChanged with unchanged workspace/layout/mode (should be deduplicated)
            sub.write_all(
                leaf_ipc::encode_line(&IpcEvent::FocusChanged {
                    monitor_id: None,
                    workspace_id: Some(WorkspaceId::from_ffi(1)),
                    window_id: None,
                })
                .unwrap()
                .as_bytes(),
            )
            .unwrap();
            sub.flush().unwrap();

            let (mut s3, _) = listener.accept().unwrap();
            line.clear();
            BufReader::new(&s3).read_line(&mut line).unwrap();
            s3.write_all(leaf_ipc::encode_line(&resp).unwrap().as_bytes())
                .unwrap();

            // Event 3: WorkspaceChanged -> monocle
            sub.write_all(
                leaf_ipc::encode_line(&IpcEvent::WorkspaceChanged {
                    workspace_id: WorkspaceId::from_ffi(1),
                })
                .unwrap()
                .as_bytes(),
            )
            .unwrap();
            sub.flush().unwrap();

            let (mut s4, _) = listener.accept().unwrap();
            line.clear();
            BufReader::new(&s4).read_line(&mut line).unwrap();
            let monocle_resp = Response::ok(ResponseData::Workspaces(vec![ws_snapshot(
                "1",
                true,
                LayoutMode::Monocle,
            )]));
            s4.write_all(leaf_ipc::encode_line(&monocle_resp).unwrap().as_bytes())
                .unwrap();
            // Drop `sub` to send EOF and end stream cleanly.
        });

        let mut output = Vec::new();
        stream_to_writer(&sock_path, &mut output).unwrap();
        server.join().unwrap();
        let _ = fs::remove_file(&sock_path);

        let text = String::from_utf8(output).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 3, "unchanged event must be deduplicated");
        assert_eq!(lines[0]["text"], "");
        assert_eq!(lines[1]["text"], "resize");
        assert_eq!(lines[2]["text"], "monocle · resize");
    }
}
