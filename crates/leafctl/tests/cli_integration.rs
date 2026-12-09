//! End-to-end integration tests for the `leafctl` binary against mock Unix socket IPC servers
//! and offline KDL configuration files.

use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Output, Stdio};
use std::str;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use leaf_core::{
    CoreAction, CoreConfig, CoreEvent, Direction, NodeSelector, Rect, Size, State, WindowMeta,
};
use leaf_ipc::{
    EventKind, InputsSnapshot, IpcEvent, KeyboardInputSnapshot, Query, Request, Response,
    ResponseData, ShellAction, XkbLayoutTarget, decode_line, encode_line, execute_query,
};

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

fn temp_dir(prefix: &str) -> PathBuf {
    let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let dir = env::temp_dir().join(format!("leafctl-test-{prefix}-{}-{id}", process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn leafctl_cmd() -> Command {
    Command::new(env!("CARGO_BIN_EXE_leafctl"))
}

fn run_leafctl_with_socket(socket: &Path, args: &[&str]) -> Output {
    leafctl_cmd()
        .env("LEAF_SOCKET", socket)
        .env_remove("XDG_RUNTIME_DIR")
        .env_remove("WAYLAND_DISPLAY")
        .args(args)
        .output()
        .expect("run leafctl")
}

fn populated_state() -> State {
    let mut state = State::new(CoreConfig::default());
    state.on_monitor_added(
        "DP-1".to_string(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 32, 1920, 1048),
    );
    let (w1, _) = state.on_window_pending(WindowMeta {
        app_id: Some("alacritty".to_string()),
        title: Some("term-1".to_string()),
        ..Default::default()
    });
    state
        .apply(CoreEvent::WindowActivated { window_id: w1 })
        .unwrap();

    let (w2, _) = state.on_window_pending(WindowMeta {
        app_id: Some("firefox".to_string()),
        title: Some("Browser".to_string()),
        ..Default::default()
    });
    state
        .apply(CoreEvent::WindowActivated { window_id: w2 })
        .unwrap();

    state
}

/// Spawn a mock IPC server that handles `expected_requests` sequential connections against a live
/// `leaf_core::State`, recording all received requests.
fn spawn_mock_state_server(
    socket_path: &Path,
    state: State,
    expected_requests: usize,
) -> (Arc<Mutex<Vec<Request>>>, thread::JoinHandle<()>) {
    let listener = UnixListener::bind(socket_path).expect("bind mock socket");
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let recorded_clone = Arc::clone(&recorded);

    let handle = thread::spawn(move || {
        let mut state = state;
        for _ in 0..expected_requests {
            let (mut stream, _) = listener.accept().expect("accept client");
            let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
            let mut line = String::new();
            reader.read_line(&mut line).expect("read request");
            let req: Request = decode_line(&line).expect("decode request");
            recorded_clone.lock().unwrap().push(req.clone());

            let resp = match req {
                Request::Query(q) => execute_query(&state, &q),
                Request::Action(ShellAction::Core(core_action)) => {
                    match state.apply_action(core_action) {
                        Ok(outcome) => Response::ok_action(outcome.changed),
                        Err(err) => Response::err(err.to_string()),
                    }
                }
                Request::Action(_) => Response::ok_action(true),
                Request::Subscribe(_) => Response::err("use subscribe mock server"),
                Request::LayoutSave { workspace, all, .. } => {
                    let target = if all {
                        None
                    } else if workspace.is_some() {
                        workspace
                    } else {
                        let active_id = state.active_or_fallback_workspace();
                        state.workspaces.get(active_id).map(|ws| ws.name.clone())
                    };
                    match state.export_layout(target.as_deref()) {
                        Ok(tpl) => Response::ok(ResponseData::Layout(tpl)),
                        Err(err) => Response::err(err.to_string()),
                    }
                }
                Request::LayoutRestore {
                    template,
                    workspace,
                    replace,
                    ..
                } => match state.restore_layout(&template, workspace.as_deref(), replace) {
                    Ok(_) => Response::ok_empty(),
                    Err(err) => Response::err(err.to_string()),
                },
                Request::OutputCreate {
                    name,
                    mode,
                    position,
                    ..
                } => {
                    let out_name = name.unwrap_or_else(|| "VIRTUAL-1".to_string());
                    let (w, h) = mode
                        .map(|m| (m.width as i32, m.height as i32))
                        .unwrap_or((1920, 1080));
                    let (x, y) = position.map(|p| (p.x, p.y)).unwrap_or((1920, 0));
                    let rect = Rect::new(x, y, w, h);
                    let (mid, _) = state.on_virtual_monitor_added(out_name, rect, rect);
                    let snap = leaf_ipc::snapshot_monitors(&state)
                        .into_iter()
                        .find(|m| m.id == mid)
                        .expect("created virtual monitor snapshot");
                    Response::ok(ResponseData::Monitor(snap))
                }
                Request::OutputDestroy { name } => {
                    if let Some(mid) = state.monitor_by_name(&name) {
                        state.apply_event(CoreEvent::MonitorRemoved { monitor_id: mid });
                        Response::ok_action(true)
                    } else {
                        Response::err(format!("unknown virtual output '{name}'"))
                    }
                }
            };

            let encoded = encode_line(&resp).expect("encode response");
            stream
                .write_all(encoded.as_bytes())
                .expect("write response");
            stream.flush().expect("flush response");
        }
    });

    (recorded, handle)
}

#[test]
fn validate_succeeds_on_full_config_fixture() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../leaf-config/tests/fixtures/full-config.kdl");
    let output = leafctl_cmd()
        .args(["validate", "--config", fixture.to_str().unwrap()])
        .output()
        .expect("run leafctl validate");

    assert!(
        output.status.success(),
        "expected success, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Configuration valid:"));
}

#[test]
fn validate_fails_with_miette_diagnostics_on_invalid_kdl() {
    let dir = temp_dir("validate-invalid");
    let _guard = TempDirGuard(dir.clone());
    let bad_path = dir.join("broken.kdl");
    fs::write(
        &bad_path,
        r##"
general {
    inner-gap -4
    background "not-a-color"
}
binds {
    Mod4+p { enter-mode "missing-mode" }
}
"##,
    )
    .expect("write invalid kdl");

    let output = leafctl_cmd()
        .args(["validate", "--config", bad_path.to_str().unwrap()])
        .output()
        .expect("run leafctl validate");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("inner-gap"),
        "expected inner-gap diagnostic in stderr: {stderr}"
    );
    assert!(
        stderr.contains("missing-mode"),
        "expected missing-mode diagnostic in stderr: {stderr}"
    );
    assert!(
        stderr.contains("broken.kdl"),
        "expected source filename in miette report: {stderr}"
    );
}

#[test]
fn validate_supports_include_hierarchy_tilde_expansion_and_optional_missing() {
    let dir = temp_dir("validate-include-ok");
    let _guard = TempDirGuard(dir.clone());
    let home_dir = dir.join("fake-home");
    let sub_dir = dir.join("conf.d");
    fs::create_dir_all(&home_dir).unwrap();
    fs::create_dir_all(&sub_dir).unwrap();

    fs::write(
        dir.join("config.kdl"),
        r##"
        general {
            inner-gap 4
        }
        include "conf.d/theme.kdl"
        include "~/home-extra.kdl"
        include "conf.d/optional-missing.kdl" optional=#true
        "##,
    )
    .unwrap();
    fs::write(
        sub_dir.join("theme.kdl"),
        r##"
        theme {
            border-width 3
        }
        "##,
    )
    .unwrap();
    fs::write(
        home_dir.join("home-extra.kdl"),
        r##"
        binds {
            Mod4+q { exit }
        }
        "##,
    )
    .unwrap();

    let output = leafctl_cmd()
        .env("HOME", &home_dir)
        .args([
            "validate",
            "--config",
            dir.join("config.kdl").to_str().unwrap(),
        ])
        .output()
        .expect("run leafctl validate");
    assert!(
        output.status.success(),
        "expected success, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn validate_reports_included_file_on_syntax_missing_cycle_and_semantic_errors() {
    let dir = temp_dir("validate-include-err");
    let _guard = TempDirGuard(dir.clone());

    // 1. Missing required include.
    let missing_root = dir.join("missing-root.kdl");
    fs::write(&missing_root, r#"include "missing.kdl""#).unwrap();
    let out = leafctl_cmd()
        .args(["validate", "--config", missing_root.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("missing.kdl"), "stderr: {stderr}");
    assert!(stderr.contains("missing-root.kdl"), "stderr: {stderr}");

    // 2. Syntax error in included file.
    let syn_root = dir.join("syn-root.kdl");
    let syn_bad = dir.join("syn-bad.kdl");
    fs::write(&syn_root, r#"include "syn-bad.kdl""#).unwrap();
    fs::write(&syn_bad, "general {\n    inner-gap 5\n").unwrap();
    let out = leafctl_cmd()
        .args(["validate", "--config", syn_root.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("syn-bad.kdl"), "stderr: {stderr}");

    // 3. Semantic error in included file.
    let sem_root = dir.join("sem-root.kdl");
    let sem_bad = dir.join("sem-bad.kdl");
    fs::write(&sem_root, r#"include "sem-bad.kdl""#).unwrap();
    fs::write(&sem_bad, "general { inner-gap -3 }").unwrap();
    let out = leafctl_cmd()
        .args(["validate", "--config", sem_root.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("sem-bad.kdl"), "stderr: {stderr}");
    assert!(stderr.contains("inner-gap"), "stderr: {stderr}");

    // 4. Include cycle.
    let cyc_a = dir.join("cyc-a.kdl");
    let cyc_b = dir.join("cyc-b.kdl");
    fs::write(&cyc_a, r#"include "cyc-b.kdl""#).unwrap();
    fs::write(&cyc_b, r#"include "cyc-a.kdl""#).unwrap();
    let out = leafctl_cmd()
        .args(["validate", "--config", cyc_a.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("include cycle detected"),
        "stderr: {stderr}"
    );
    assert!(stderr.contains("cyc-b.kdl"), "stderr: {stderr}");
}

#[test]
fn query_commands_human_and_json_formats() {
    let dir = temp_dir("query");
    let _guard = TempDirGuard(dir.clone());
    let socket = dir.join("leaf.sock");

    let (_recorded, handle) = spawn_mock_state_server(&socket, populated_state(), 8);

    // Human-readable monitors
    let out = run_leafctl_with_socket(&socket, &["query", "monitors"]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("DP-1"));
    assert!(stdout.contains("workspace=1"));

    // JSON monitors
    let out = run_leafctl_with_socket(&socket, &["query", "monitors", "--json"]);
    assert!(out.status.success());
    let monitors: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("valid JSON monitors");
    assert_eq!(monitors[0]["output_name"], "DP-1");
    assert_eq!(monitors[0]["focused"], true);

    // Human-readable workspaces
    let out = run_leafctl_with_socket(&socket, &["query", "workspaces"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("windows=2"));

    // JSON windows filtered by workspace
    let out = run_leafctl_with_socket(&socket, &["query", "windows", "--workspace", "1", "--json"]);
    assert!(out.status.success());
    let windows: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("valid JSON windows");
    assert_eq!(windows.as_array().unwrap().len(), 2);

    // Human-readable tree
    let out = run_leafctl_with_socket(&socket, &["query", "tree"]);
    assert!(out.status.success());
    let tree_text = String::from_utf8_lossy(&out.stdout);
    assert!(tree_text.contains("Split"));
    assert!(tree_text.contains("alacritty"));
    assert!(tree_text.contains("firefox"));

    // JSON tree
    let out = run_leafctl_with_socket(&socket, &["query", "tree", "--json"]);
    assert!(out.status.success());
    let tree_json: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("valid JSON tree");
    assert_eq!(tree_json["workspace_name"], "1");
    assert_eq!(tree_json["root"]["kind"], "split");

    // Human-readable focused
    let out = run_leafctl_with_socket(&socket, &["query", "focused"]);
    assert!(out.status.success());
    let focused_text = String::from_utf8_lossy(&out.stdout);
    assert!(focused_text.contains("DP-1"));

    // JSON focused
    let out = run_leafctl_with_socket(&socket, &["query", "focused", "--json"]);
    assert!(out.status.success());
    let focused_json: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("valid JSON focused");
    assert_eq!(focused_json["monitor_name"], "DP-1");

    handle.join().expect("server thread finished");
}

#[test]
fn node_and_rule_commands_mutate_state_over_ipc() {
    let dir = temp_dir("node-rule");
    let _guard = TempDirGuard(dir.clone());
    let socket = dir.join("leaf.sock");

    let (recorded, handle) = spawn_mock_state_server(&socket, populated_state(), 5);

    // node resize east -25
    let out = run_leafctl_with_socket(&socket, &["node", "resize", "east", "-25"]);
    assert!(out.status.success());

    // rule add --one-shot ...
    let out = run_leafctl_with_socket(
        &socket,
        &[
            "rule",
            "add",
            "--one-shot",
            "--app-id",
            "^pavucontrol$",
            "--floating",
            "--focus",
            "true",
            "--size",
            "640x480",
        ],
    );
    assert!(out.status.success());

    // rule list (human)
    let out = run_leafctl_with_socket(&socket, &["rule", "list"]);
    assert!(out.status.success());
    let list_text = String::from_utf8_lossy(&out.stdout);
    assert!(list_text.contains("One-shot rules:"));
    assert!(list_text.contains("app-id=^pavucontrol$"));
    assert!(list_text.contains("size=640x480"));

    // rule list --json
    let out = run_leafctl_with_socket(&socket, &["rule", "list", "--json"]);
    assert!(out.status.success());
    let rules_json: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("valid JSON rules");
    assert_eq!(rules_json["one_shot_rules"].as_array().unwrap().len(), 1);

    // rule clear
    let out = run_leafctl_with_socket(&socket, &["rule", "clear"]);
    assert!(out.status.success());

    handle.join().expect("server thread finished");

    let reqs = recorded.lock().unwrap();
    assert_eq!(reqs.len(), 5);
    assert_eq!(
        reqs[0],
        Request::Action(ShellAction::Core(CoreAction::Resize {
            direction: Direction::East,
            delta_px: -25,
            target: None,
        }))
    );
    let Request::Action(ShellAction::Core(CoreAction::AddOneShotRule { rule })) = &reqs[1] else {
        panic!("expected AddOneShotRule");
    };
    assert!(rule.one_shot);
    assert_eq!(rule.action.size, Some(Size::new(640, 480)));
    assert_eq!(
        reqs[4],
        Request::Action(ShellAction::Core(CoreAction::ClearOneShotRules))
    );
}

#[test]
fn subscribe_streams_events_after_initial_ok_ack() {
    let dir = temp_dir("subscribe");
    let _guard = TempDirGuard(dir.clone());
    let socket = dir.join("leaf-wayland-9.sock");

    let listener = UnixListener::bind(&socket).expect("bind subscribe socket");
    let handle = thread::spawn(move || {
        // Handle 2 connections: one human-readable, one --json.
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().expect("accept subscriber");
            let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
            let mut line = String::new();
            reader.read_line(&mut line).expect("read subscribe req");
            let req: Request = decode_line(&line).expect("decode subscribe req");
            assert_eq!(
                req,
                Request::Subscribe(vec![EventKind::Focus, EventKind::Mode])
            );

            // Initial { "ok": true } acknowledgment line.
            let ack = encode_line(&Response::ok_empty()).unwrap();
            stream.write_all(ack.as_bytes()).unwrap();

            // Stream two events and close the socket.
            let ev1 = IpcEvent::FocusChanged {
                monitor_id: None,
                workspace_id: None,
                window_id: None,
            };
            let ev2 = IpcEvent::ModeChanged {
                mode: "resize".to_string(),
            };
            stream
                .write_all(encode_line(&ev1).unwrap().as_bytes())
                .unwrap();
            stream
                .write_all(encode_line(&ev2).unwrap().as_bytes())
                .unwrap();
            stream.flush().unwrap();
        }
    });

    // Test XDG_RUNTIME_DIR + WAYLAND_DISPLAY socket discovery as well.
    let human = leafctl_cmd()
        .env_remove("LEAF_SOCKET")
        .env("XDG_RUNTIME_DIR", &dir)
        .env("WAYLAND_DISPLAY", "wayland-9")
        .args(["subscribe", "focus", "mode"])
        .output()
        .expect("run subscribe human");
    assert!(
        human.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&human.stderr)
    );
    let human_lines: Vec<&str> = str::from_utf8(&human.stdout).unwrap().lines().collect();
    assert_eq!(
        human_lines,
        vec![
            "focus_changed monitor=none workspace=none window=none",
            "mode_changed mode=resize",
        ]
    );

    let json = leafctl_cmd()
        .args([
            "--socket",
            socket.to_str().unwrap(),
            "subscribe",
            "--json",
            "focus",
            "mode",
        ])
        .output()
        .expect("run subscribe json");
    assert!(json.status.success());
    let json_lines: Vec<&str> = str::from_utf8(&json.stdout).unwrap().lines().collect();
    assert_eq!(json_lines.len(), 2);
    let parsed1: serde_json::Value = serde_json::from_str(json_lines[0]).unwrap();
    let parsed2: serde_json::Value = serde_json::from_str(json_lines[1]).unwrap();
    assert_eq!(parsed1["event"], "focus_changed");
    assert_eq!(parsed2["event"], "mode_changed");
    assert_eq!(parsed2["mode"], "resize");

    handle.join().expect("subscribe server finished");
}

#[test]
fn remote_error_response_exits_nonzero() {
    let dir = temp_dir("remote-err");
    let _guard = TempDirGuard(dir.clone());
    let socket = dir.join("leaf.sock");

    let listener = UnixListener::bind(&socket).expect("bind error socket");
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept client");
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let resp = Response::err("session is locked");
        stream
            .write_all(encode_line(&resp).unwrap().as_bytes())
            .unwrap();
        stream.flush().unwrap();
    });

    let out = run_leafctl_with_socket(&socket, &["reload"]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("session is locked"));

    handle.join().expect("error server finished");
}

#[test]
fn layout_save_and_restore_via_file_and_stdin() {
    let dir = temp_dir("layout-cli");
    let _guard = TempDirGuard(dir.clone());
    let socket = dir.join("leaf.sock");
    let layout_file = dir.join("saved.json");

    let (recorded, handle) = spawn_mock_state_server(&socket, populated_state(), 3);

    // 1. Save active workspace layout to stdout as pretty JSON.
    let save_out = run_leafctl_with_socket(&socket, &["layout", "save", "--with-apps"]);
    assert!(
        save_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&save_out.stderr)
    );
    let json = String::from_utf8(save_out.stdout).expect("valid utf8 json");
    fs::write(&layout_file, &json).expect("write layout json");

    // 2. Restore from --file into workspace "2".
    let restore_file_out = run_leafctl_with_socket(
        &socket,
        &[
            "layout",
            "restore",
            "--workspace",
            "2",
            "--file",
            layout_file.to_str().unwrap(),
            "--spawn",
        ],
    );
    assert!(
        restore_file_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&restore_file_out.stderr)
    );

    // 3. Restore from stdin with --replace onto workspace "2".
    let mut child = leafctl_cmd()
        .args([
            "--socket",
            socket.to_str().unwrap(),
            "layout",
            "restore",
            "--workspace",
            "2",
            "--replace",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn leafctl layout restore");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(json.as_bytes())
        .expect("write layout json to stdin");
    let restore_stdin_out = child.wait_with_output().expect("wait leafctl");
    assert!(
        restore_stdin_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&restore_stdin_out.stderr)
    );

    handle.join().expect("mock server finished");
    let reqs = recorded.lock().unwrap();
    assert_eq!(reqs.len(), 3);
    assert!(matches!(
        reqs[0],
        Request::LayoutSave {
            workspace: None,
            all: false,
            with_apps: true
        }
    ));
    assert!(matches!(
        reqs[1],
        Request::LayoutRestore {
            workspace: Some(ref w),
            spawn: true,
            replace: false,
            ..
        } if w == "2"
    ));
    assert!(matches!(
        reqs[2],
        Request::LayoutRestore {
            workspace: Some(ref w),
            spawn: false,
            replace: true,
            ..
        } if w == "2"
    ));
}

#[test]
fn workspace_monitor_and_exit_subcommands() {
    let dir = temp_dir("ws-mon-exit");
    let _guard = TempDirGuard(dir.clone());
    let socket = dir.join("leaf.sock");

    let (recorded, handle) = spawn_mock_state_server(&socket, populated_state(), 7);

    for args in [
        &["workspace", "focus", "2"][..],
        &["workspace", "send-window", "3"][..],
        &["workspace", "layout", "monocle"][..],
        &["workspace", "layout", "toggle"][..],
        &["monitor", "focus", "next"][..],
        &["monitor", "focus", "DP-1"][..],
        &["exit"][..],
    ] {
        let out = run_leafctl_with_socket(&socket, args);
        assert!(
            out.status.success(),
            "args {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    handle.join().expect("mock server finished");
    let reqs = recorded.lock().unwrap();
    assert_eq!(reqs.len(), 7);
    assert!(matches!(
        reqs[0],
        Request::Action(ShellAction::Core(CoreAction::FocusWorkspace { ref name })) if name == "2"
    ));
    assert!(matches!(
        reqs[1],
        Request::Action(ShellAction::Core(CoreAction::MoveToWorkspace { ref name, .. })) if name == "3"
    ));
    assert!(matches!(
        reqs[2],
        Request::Action(ShellAction::Core(CoreAction::SetLayout {
            selection: leaf_core::LayoutSelection::Monocle
        }))
    ));
    assert!(matches!(
        reqs[3],
        Request::Action(ShellAction::Core(CoreAction::SetLayout {
            selection: leaf_core::LayoutSelection::Toggle
        }))
    ));
    assert!(matches!(
        reqs[4],
        Request::Action(ShellAction::Core(CoreAction::FocusMonitor {
            target: leaf_core::MonitorTarget::Next
        }))
    ));
    assert!(matches!(
        reqs[5],
        Request::Action(ShellAction::Core(CoreAction::FocusMonitor {
            target: leaf_core::MonitorTarget::Name(ref n)
        })) if n == "DP-1"
    ));
    assert_eq!(reqs[6], Request::Action(ShellAction::Exit));
}

#[test]
fn subscribe_all_streams_all_event_kinds_human_and_json() {
    let dir = temp_dir("subscribe-all");
    let _guard = TempDirGuard(dir.clone());
    let socket = dir.join("leaf.sock");

    let state = populated_state();
    let mon_id = state.focused_monitor.unwrap();
    let ws_id = state.monitors[mon_id].active_workspace;
    let win_id = state.derived_focused_window().unwrap();

    let listener = UnixListener::bind(&socket).expect("bind mock subscribe socket");
    let server = thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().expect("accept subscriber");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut line = String::new();
            reader.read_line(&mut line).expect("read subscribe req");
            let req: Request = decode_line(&line).expect("decode subscribe req");
            assert_eq!(
                req,
                Request::Subscribe(vec![
                    EventKind::Monitor,
                    EventKind::Workspace,
                    EventKind::Focus,
                    EventKind::Window,
                    EventKind::Mode,
                ])
            );

            stream
                .write_all(encode_line(&Response::ok_empty()).unwrap().as_bytes())
                .unwrap();
            for ev in [
                IpcEvent::MonitorChanged { monitor_id: mon_id },
                IpcEvent::WorkspaceChanged {
                    workspace_id: ws_id,
                },
                IpcEvent::FocusChanged {
                    monitor_id: Some(mon_id),
                    workspace_id: Some(ws_id),
                    window_id: Some(win_id),
                },
                IpcEvent::WindowChanged { window_id: win_id },
                IpcEvent::ModeChanged {
                    mode: "resize".to_string(),
                },
            ] {
                stream
                    .write_all(encode_line(&ev).unwrap().as_bytes())
                    .unwrap();
            }
            stream.flush().unwrap();
        }
    });

    let human = run_leafctl_with_socket(&socket, &["subscribe", "all"]);
    assert!(human.status.success());
    let text = String::from_utf8_lossy(&human.stdout);
    assert!(text.contains("monitor_changed"));
    assert!(text.contains("workspace_changed"));
    assert!(text.contains("focus_changed"));
    assert!(text.contains("window_changed"));
    assert!(text.contains("mode_changed mode=resize"));

    let json = run_leafctl_with_socket(&socket, &["subscribe", "all", "--json"]);
    assert!(json.status.success());
    let json_lines: Vec<&str> = str::from_utf8(&json.stdout).unwrap().lines().collect();
    assert_eq!(json_lines.len(), 5);
    assert!(json_lines[4].contains("\"mode_changed\""));

    server.join().expect("subscribe mock server finished");
}

#[test]
fn format_edge_cases_empty_and_rich_states() {
    let dir = temp_dir("format-edges");
    let _guard = TempDirGuard(dir.clone());
    let empty_socket = dir.join("empty.sock");

    // 1. Empty state (no monitors, default hidden workspace, no windows, no rules).
    let empty_state = State::new(CoreConfig::default());
    let (_rec, handle) = spawn_mock_state_server(&empty_socket, empty_state, 6);

    let out = run_leafctl_with_socket(&empty_socket, &["query", "monitors"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("No monitors connected."));

    let out = run_leafctl_with_socket(&empty_socket, &["query", "workspaces"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("monitor=hidden"));

    let out = run_leafctl_with_socket(&empty_socket, &["query", "tree", "--workspace", "1"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("(empty)"));

    let out = run_leafctl_with_socket(&empty_socket, &["query", "windows"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("No windows."));

    let out = run_leafctl_with_socket(&empty_socket, &["query", "focused"]);
    assert!(out.status.success());
    let focused_empty = String::from_utf8_lossy(&out.stdout);
    assert!(focused_empty.contains("monitor:   none"));

    let out = run_leafctl_with_socket(&empty_socket, &["rule", "list"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("(none)"));
    handle.join().expect("empty mock server finished");

    // 2. Rich state: receptacles, floating layer, mark, depth, resize, visual.
    let rich_socket = dir.join("rich.sock");
    let mut state = populated_state();
    state
        .apply(CoreAction::ToggleFloating { target: None })
        .unwrap();
    state
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::East,
        })
        .unwrap();
    state.apply(CoreAction::ToggleMark).unwrap();
    state.apply(CoreAction::ResizeAutoEdge).unwrap();
    state.apply(CoreAction::VisualStart).unwrap();

    let (_rec, handle) = spawn_mock_state_server(&rich_socket, state, 5);

    let tree_out = run_leafctl_with_socket(&rich_socket, &["query", "tree"]);
    assert!(tree_out.status.success());
    let tree_str = String::from_utf8_lossy(&tree_out.stdout);
    assert!(tree_str.contains("Receptacle"), "tree: {tree_str}");
    assert!(tree_str.contains("Floating:"), "tree: {tree_str}");

    let focused_out = run_leafctl_with_socket(&rich_socket, &["query", "focused"]);
    assert!(focused_out.status.success());
    let focused_str = String::from_utf8_lossy(&focused_out.stdout);
    assert!(focused_str.contains("mark:"), "focused: {focused_str}");
    assert!(focused_str.contains("resize:"), "focused: {focused_str}");
    assert!(focused_str.contains("visual:"), "focused: {focused_str}");

    let up_out = run_leafctl_with_socket(&rich_socket, &["node", "focus", "parent"]);
    assert!(up_out.status.success());
    let focused_parent = run_leafctl_with_socket(&rich_socket, &["query", "focused"]);
    assert!(focused_parent.status.success());
    let focused_parent_str = String::from_utf8_lossy(&focused_parent.stdout);
    assert!(
        focused_parent_str.contains("depth:"),
        "focused_parent: {focused_parent_str}"
    );

    let win_out = run_leafctl_with_socket(&rich_socket, &["query", "windows"]);
    assert!(win_out.status.success());
    let win_str = String::from_utf8_lossy(&win_out.stdout);
    assert!(win_str.contains("[floating]"), "windows: {win_str}");
    assert!(win_str.contains("[tiled]"), "windows: {win_str}");

    handle.join().expect("rich mock server finished");
}

#[test]
fn completions_subcommand_generates_valid_scripts_for_bash_zsh_and_fish() {
    for (shell, expected_marker) in [
        ("bash", "_leafctl()"),
        ("zsh", "#compdef leafctl"),
        ("fish", "complete -c leafctl"),
    ] {
        let output = leafctl_cmd()
            .args(["completions", shell])
            .output()
            .expect("run leafctl completions");
        assert!(
            output.status.success(),
            "leafctl completions {shell} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).expect("valid utf8 completion script");
        assert!(
            !stdout.trim().is_empty(),
            "completion script for {shell} must not be empty"
        );
        assert!(
            stdout.contains(expected_marker),
            "expected '{expected_marker}' in {shell} completion output"
        );
        assert!(
            stdout.contains("validate") && stdout.contains("completions"),
            "expected leafctl subcommands in {shell} completion output"
        );
    }

    let invalid = leafctl_cmd()
        .args(["completions", "powershell"])
        .output()
        .expect("run leafctl completions with unsupported shell");
    assert!(!invalid.status.success());
}

#[test]
fn validate_succeeds_on_contrib_default_config() {
    let config = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../contrib/config.kdl");
    let output = leafctl_cmd()
        .args(["validate", "--config", config.to_str().unwrap()])
        .output()
        .expect("run leafctl validate on contrib/config.kdl");
    assert!(
        output.status.success(),
        "contrib/config.kdl failed validation: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn ring_subcommands_and_urgency_query_formatting() {
    let dir = temp_dir("ring-urgency");
    let _guard = TempDirGuard(dir.clone());
    let socket = dir.join("leaf.sock");

    let mut state = populated_state();
    let all_ids: Vec<_> = state.windows.keys().collect();
    let focused = state.derived_focused_window().unwrap();
    let other = all_ids.into_iter().find(|&id| id != focused).unwrap();
    // Add a 3rd window so `focused` is window 3, `other` stays unfocused & urgent, and window 1 goes to the Ring.
    let (w3, _) = state.on_window_pending(WindowMeta {
        app_id: Some("notes".to_string()),
        title: Some("Notes".to_string()),
        ..Default::default()
    });
    state
        .apply(CoreEvent::WindowActivated { window_id: w3 })
        .unwrap();
    state
        .apply(CoreAction::RingToggleWindow {
            target: Some(NodeSelector::Window(focused)),
        })
        .unwrap();
    state.apply_event(CoreEvent::WindowUrgencyChanged {
        window_id: other,
        urgent: true,
    });

    let (recorded, handle) = spawn_mock_state_server(&socket, state, 7);

    // 1. leafctl query windows --ring (human)
    let out = run_leafctl_with_socket(&socket, &["query", "windows", "--ring"]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("ws=ring"), "stdout: {stdout}");
    assert!(stdout.contains("[ring]"), "stdout: {stdout}");

    // 2. leafctl query windows (shows [urgent] on urgent window)
    let out = run_leafctl_with_socket(&socket, &["query", "windows"]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("[urgent]"), "stdout: {stdout}");

    // 3. leafctl query workspaces (shows [urgent] on workspace with urgent window)
    let out = run_leafctl_with_socket(&socket, &["query", "workspaces"]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("[urgent]"), "stdout: {stdout}");

    // 4. leafctl ring toggle / toggle-window / prev / next
    let out = run_leafctl_with_socket(&socket, &["ring", "toggle"]);
    assert!(out.status.success());
    let out = run_leafctl_with_socket(&socket, &["ring", "toggle-window"]);
    assert!(out.status.success());
    let out = run_leafctl_with_socket(&socket, &["ring", "prev"]);
    assert!(out.status.success());
    let out = run_leafctl_with_socket(&socket, &["ring", "next"]);
    assert!(out.status.success());

    handle.join().expect("mock server finished");
    let reqs = recorded.lock().unwrap();
    assert_eq!(
        reqs[0],
        Request::Query(Query::Windows {
            workspace: None,
            floating_only: false,
            ring_only: true,
            hud_only: false,
        })
    );
    assert_eq!(
        reqs[3],
        Request::Action(ShellAction::Core(CoreAction::RingToggle))
    );
    assert_eq!(
        reqs[4],
        Request::Action(ShellAction::Core(CoreAction::RingToggleWindow {
            target: None
        }))
    );
    assert_eq!(
        reqs[5],
        Request::Action(ShellAction::Core(CoreAction::RingPrev))
    );
    assert_eq!(
        reqs[6],
        Request::Action(ShellAction::Core(CoreAction::RingNext))
    );
}

#[test]
fn workspace_next_and_prev_cli_commands() {
    let dir = temp_dir("ws-cycle");
    let _guard = TempDirGuard(dir.clone());
    let socket = dir.join("leaf.sock");

    let (recorded, handle) = spawn_mock_state_server(&socket, populated_state(), 2);

    let out = run_leafctl_with_socket(&socket, &["workspace", "next"]);
    assert!(out.status.success());
    let out = run_leafctl_with_socket(&socket, &["workspace", "prev"]);
    assert!(out.status.success());

    handle.join().expect("mock server finished");
    let reqs = recorded.lock().unwrap();
    assert_eq!(
        reqs[0],
        Request::Action(ShellAction::Core(CoreAction::FocusWorkspaceNext))
    );
    assert_eq!(
        reqs[1],
        Request::Action(ShellAction::Core(CoreAction::FocusWorkspacePrev))
    );
}

#[test]
fn leafctl_man_generates_valid_roff_in_empty_env() {
    let dir = temp_dir("man-gen");
    let _guard = TempDirGuard(dir.clone());
    let out_dir = dir.join("nested").join("man");

    let output = leafctl_cmd()
        .env_clear()
        .args(["man", out_dir.to_str().expect("utf8 path")])
        .output()
        .expect("failed to execute leafctl man");

    assert!(
        output.status.success(),
        "leafctl man failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );

    let man_path = out_dir.join("leafctl.1");
    let content = fs::read_to_string(&man_path).expect("leafctl.1 should be generated");
    assert!(!content.trim().is_empty(), "leafctl.1 must be non-empty");
    assert!(
        content.contains(".TH leafctl 1"),
        "leafctl.1 must contain valid .TH header; got:\n{}",
        &content[..content.len().min(300)]
    );
    assert!(content.contains(".SH NAME"));
    assert!(content.contains(".SH SYNOPSIS"));
    assert!(content.contains("validate"));
    assert!(content.contains("completions"));
}

#[test]
fn output_mirror_and_input_switch_layout_cli_commands() {
    let dir = temp_dir("output-mirror-input-layout");
    let _guard = TempDirGuard(dir.clone());
    let socket = dir.join("leaf.sock");

    let (recorded, handle) = spawn_mock_state_server(&socket, populated_state(), 6);

    for args in [
        &["output", "mirror", "HDMI-A-1", "eDP-1"][..],
        &["output", "mirror", "HDMI-A-1", "off"][..],
        &["output", "mirror", "HDMI-A-1", "--off"][..],
        &["input", "switch-layout", "next"][..],
        &["input", "switch-layout", "prev"][..],
        &["input", "switch-layout", "1"][..],
    ] {
        let out = run_leafctl_with_socket(&socket, args);
        assert!(
            out.status.success(),
            "leafctl {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // Invalid switch-layout argument fails client-side before contacting the server.
    let bad = run_leafctl_with_socket(&socket, &["input", "switch-layout", "not-a-layout"]);
    assert!(!bad.status.success());

    handle.join().expect("mock server finished");
    let reqs = recorded.lock().unwrap();
    assert_eq!(
        *reqs,
        vec![
            Request::Action(ShellAction::OutputMirror {
                output: "HDMI-A-1".to_string(),
                source: Some("eDP-1".to_string()),
            }),
            Request::Action(ShellAction::OutputMirror {
                output: "HDMI-A-1".to_string(),
                source: None,
            }),
            Request::Action(ShellAction::OutputMirror {
                output: "HDMI-A-1".to_string(),
                source: None,
            }),
            Request::Action(ShellAction::SwitchXkbLayout {
                target: XkbLayoutTarget::Next,
            }),
            Request::Action(ShellAction::SwitchXkbLayout {
                target: XkbLayoutTarget::Prev,
            }),
            Request::Action(ShellAction::SwitchXkbLayout {
                target: XkbLayoutTarget::Index(1),
            }),
        ]
    );
}

#[test]
fn query_inputs_human_and_json_output() {
    let dir = temp_dir("query-inputs");
    let _guard = TempDirGuard(dir.clone());
    let socket = dir.join("leaf.sock");

    let expected = InputsSnapshot {
        keyboard: KeyboardInputSnapshot {
            active_layout_index: 1,
            active_layout_name: "German".to_string(),
            layouts: vec!["English (US)".to_string(), "German".to_string()],
        },
        devices: vec![
            leaf_ipc::InputDeviceSnapshot {
                sysname: "event3".to_string(),
                name: "Logitech G Pro".to_string(),
                kind: "pointer".to_string(),
                capabilities: vec!["pointer".to_string()],
                vendor_id: Some(0x046d),
                product_id: Some(0xc088),
            },
            leaf_ipc::InputDeviceSnapshot {
                sysname: "event5".to_string(),
                name: "Keychron Q1".to_string(),
                kind: "keyboard".to_string(),
                capabilities: vec!["keyboard".to_string()],
                vendor_id: Some(0x3434),
                product_id: Some(0x0100),
            },
        ],
    };
    let server_snapshot = expected.clone();
    let listener = UnixListener::bind(&socket).expect("bind mock socket");
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let recorded_clone = Arc::clone(&recorded);

    let handle = thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().expect("accept client");
            let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
            let mut line = String::new();
            reader.read_line(&mut line).expect("read request");
            let req: Request = decode_line(&line).expect("decode request");
            recorded_clone.lock().unwrap().push(req);

            let resp = Response::ok(ResponseData::Inputs(server_snapshot.clone()));
            let encoded = encode_line(&resp).expect("encode response");
            stream
                .write_all(encoded.as_bytes())
                .expect("write response");
            stream.flush().expect("flush response");
        }
    });

    // 1. Human-readable output.
    let human = run_leafctl_with_socket(&socket, &["query", "inputs"]);
    assert!(
        human.status.success(),
        "leafctl query inputs failed: {}",
        String::from_utf8_lossy(&human.stderr)
    );
    let human_stdout = String::from_utf8_lossy(&human.stdout);
    assert!(
        human_stdout.contains("keyboard:")
            && human_stdout.contains("active-layout: German (1)")
            && human_stdout.contains("English (US)")
            && human_stdout.contains("German")
            && human_stdout.contains("devices:")
            && human_stdout.contains("Logitech G Pro")
            && human_stdout.contains("046d:c088")
            && human_stdout.contains("Keychron Q1"),
        "unexpected human output:\n{human_stdout}"
    );

    // 2. JSON output.
    let json_out = run_leafctl_with_socket(&socket, &["query", "inputs", "--json"]);
    assert!(
        json_out.status.success(),
        "leafctl query inputs --json failed: {}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    let parsed: InputsSnapshot =
        serde_json::from_slice(&json_out.stdout).expect("parse query inputs JSON");
    assert_eq!(parsed, expected);

    handle.join().expect("mock server finished");
    let reqs = recorded.lock().unwrap();
    assert_eq!(
        *reqs,
        vec![Request::Query(Query::Inputs), Request::Query(Query::Inputs)]
    );
}

#[test]
fn spawn_and_global_json_action_responses() {
    let dir = temp_dir("spawn-and-json-actions");
    let socket = dir.join("leaf.sock");
    let state = populated_state();
    let (recorded, handle) = spawn_mock_state_server(&socket, state, 5);

    // 1. Default human mode for `leafctl spawn` with trailing flags (--json, -e) is silent exit 0
    //    and forwards all arguments verbatim.
    let spawn_human =
        run_leafctl_with_socket(&socket, &["spawn", "alacritty", "--json", "-e", "htop"]);
    assert!(
        spawn_human.status.success(),
        "leafctl spawn failed: {}",
        String::from_utf8_lossy(&spawn_human.stderr)
    );
    assert!(
        spawn_human.stdout.is_empty(),
        "default human action output must remain silent, got: {}",
        String::from_utf8_lossy(&spawn_human.stdout)
    );

    // 2. `--json` before `spawn` prints `{"ok":true,"changed":true}` while forwarding trailing args.
    let spawn_json =
        run_leafctl_with_socket(&socket, &["--json", "spawn", "--", "sh", "-c", "true"]);
    assert!(spawn_json.status.success());
    let resp: Response =
        serde_json::from_slice(&spawn_json.stdout).expect("parse spawn --json response");
    assert_eq!(resp, Response::ok_action(true));

    // 3. `leafctl --json node focus west` when moving focus -> `{"ok":true,"changed":true}`.
    let focus_ok = run_leafctl_with_socket(&socket, &["--json", "node", "focus", "west"]);
    assert!(focus_ok.status.success());
    let resp: Response =
        serde_json::from_slice(&focus_ok.stdout).expect("parse focus west --json response");
    assert_eq!(resp, Response::ok_action(true));

    // 4. `leafctl --json node focus west` again at left edge -> `{"ok":true,"changed":false}`.
    let focus_edge = run_leafctl_with_socket(&socket, &["--json", "node", "focus", "west"]);
    assert!(focus_edge.status.success());
    let resp: Response =
        serde_json::from_slice(&focus_edge.stdout).expect("parse focus edge --json response");
    assert_eq!(resp, Response::ok_action(false));

    // 5. `leafctl --json rule clear` when no one-shot rules exist -> `{"ok":true,"changed":false}`.
    let clear_noop = run_leafctl_with_socket(&socket, &["--json", "rule", "clear"]);
    assert!(clear_noop.status.success());
    let resp: Response =
        serde_json::from_slice(&clear_noop.stdout).expect("parse rule clear --json response");
    assert_eq!(resp, Response::ok_action(false));

    handle.join().expect("mock server finished");
    let reqs = recorded.lock().unwrap();
    assert_eq!(
        reqs[0],
        Request::Action(ShellAction::Spawn {
            argv: vec![
                "alacritty".to_string(),
                "--json".to_string(),
                "-e".to_string(),
                "htop".to_string(),
            ],
        })
    );
    assert_eq!(
        reqs[1],
        Request::Action(ShellAction::Spawn {
            argv: vec!["sh".to_string(), "-c".to_string(), "true".to_string()],
        })
    );
}

#[test]
fn hud_cli_commands_query_and_rule_add() {
    let dir = temp_dir("hud-cli");
    let _guard = TempDirGuard(dir.clone());
    let socket = dir.join("leaf.sock");

    let mut state = populated_state();
    let focused = state.derived_focused_window().unwrap();
    state
        .apply(CoreAction::HudToggleWindow { target: None })
        .unwrap();

    let (recorded, handle) = spawn_mock_state_server(&socket, state, 8);

    // 1. leafctl query hud (human)
    let out = run_leafctl_with_socket(&socket, &["query", "hud"]);
    assert!(
        out.status.success(),
        "query hud failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("HUD: visible"), "stdout: {stdout}");
    assert!(stdout.contains("ws=hud"), "stdout: {stdout}");
    assert!(stdout.contains("[hud]"), "stdout: {stdout}");
    assert!(stdout.contains("output=DP-1"), "stdout: {stdout}");

    // 2. leafctl query hud --json
    let out = run_leafctl_with_socket(&socket, &["query", "hud", "--json"]);
    assert!(out.status.success());
    let hud_snap: leaf_ipc::HudSnapshot =
        serde_json::from_slice(&out.stdout).expect("parse query hud JSON");
    assert!(hud_snap.visible);
    assert_eq!(hud_snap.focused_window, Some(focused));
    assert_eq!(hud_snap.windows.len(), 1);
    assert!(hud_snap.windows[0].in_hud);
    assert_eq!(hud_snap.windows[0].hud_output.as_deref(), Some("DP-1"));

    // 3. leafctl query windows --hud (human)
    let out = run_leafctl_with_socket(&socket, &["query", "windows", "--hud"]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("ws=hud"), "stdout: {stdout}");
    assert!(stdout.contains("[hud]"), "stdout: {stdout}");
    assert!(!stdout.contains("ws=ring"), "stdout: {stdout}");

    // 4. leafctl query focused (shows hud: focused)
    let out = run_leafctl_with_socket(&socket, &["query", "focused"]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("hud:       focused"), "stdout: {stdout}");

    // 5. leafctl hud toggle
    let out = run_leafctl_with_socket(&socket, &["hud", "toggle"]);
    assert!(out.status.success());

    // 6. leafctl hud toggle-window
    let out = run_leafctl_with_socket(&socket, &["hud", "toggle-window"]);
    assert!(out.status.success());

    // 7. leafctl hud toggle-window --window <id>
    let win_id_str = focused.to_ffi().to_string();
    let out = run_leafctl_with_socket(&socket, &["hud", "toggle-window", "--window", &win_id_str]);
    assert!(out.status.success());

    // 8. leafctl rule add --title "^PiP$" --hud
    let out = run_leafctl_with_socket(&socket, &["rule", "add", "--title", "^PiP$", "--hud"]);
    assert!(out.status.success());

    // Client-side clap conflict check: --ring and --hud cannot be combined.
    let conflict = run_leafctl_with_socket(
        &socket,
        &["rule", "add", "--app-id", "foo", "--ring", "--hud"],
    );
    assert!(!conflict.status.success());

    handle.join().expect("mock server finished");
    let reqs = recorded.lock().unwrap();
    assert_eq!(reqs[0], Request::Query(Query::Hud));
    assert_eq!(reqs[1], Request::Query(Query::Hud));
    assert_eq!(
        reqs[2],
        Request::Query(Query::Windows {
            workspace: None,
            floating_only: false,
            ring_only: false,
            hud_only: true,
        })
    );
    assert_eq!(reqs[3], Request::Query(Query::Focused));
    assert_eq!(
        reqs[4],
        Request::Action(ShellAction::Core(CoreAction::HudToggle))
    );
    assert_eq!(
        reqs[5],
        Request::Action(ShellAction::Core(CoreAction::HudToggleWindow {
            target: None,
        }))
    );
    assert_eq!(
        reqs[6],
        Request::Action(ShellAction::Core(CoreAction::HudToggleWindow {
            target: Some(leaf_core::NodeSelector::Window(focused)),
        }))
    );
    assert!(matches!(
        &reqs[7],
        Request::Action(ShellAction::Core(CoreAction::AddOneShotRule { rule }))
            if rule.action.hud == Some(true) && rule.action.ring.is_none()
    ));
}

#[test]
fn output_create_destroy_and_virtual_monitors_cli_flow() {
    // Verify `--help` works cleanly for both subcommands.
    let create_help = leafctl_cmd()
        .args(["output", "create", "--help"])
        .output()
        .expect("run leafctl output create --help");
    assert!(create_help.status.success());
    let create_help_stdout = String::from_utf8_lossy(&create_help.stdout);
    assert!(create_help_stdout.contains("--mode"));
    assert!(create_help_stdout.contains("--pos"));

    let destroy_help = leafctl_cmd()
        .args(["output", "destroy", "--help"])
        .output()
        .expect("run leafctl output destroy --help");
    assert!(destroy_help.status.success());

    let dir = TempDirGuard(temp_dir("virtual-output"));
    let sock = dir.0.join("leaf-virtual.sock");
    let state = populated_state();
    let (recorded, handle) = spawn_mock_state_server(&sock, state, 4);

    // 1. Create virtual output with negative `--pos`, `--mode`, and `--scale` (text output).
    let create_out = leafctl_cmd()
        .args([
            "--socket",
            sock.to_str().unwrap(),
            "output",
            "create",
            "--mode",
            "1920x1080@60",
            "--scale",
            "1.5",
            "--pos",
            "-1920,0",
        ])
        .output()
        .expect("run output create");
    assert!(
        create_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&create_out.stderr)
    );
    let create_stdout = String::from_utf8_lossy(&create_out.stdout);
    assert!(
        create_stdout.contains("VIRTUAL-1 [virtual]"),
        "expected VIRTUAL-1 [virtual] in output, got: {create_stdout}"
    );
    assert!(create_stdout.contains("1920x1080+-1920+0"));

    // 2. Query monitors -> renders `[virtual]` for VIRTUAL-1.
    let query_out = leafctl_cmd()
        .args(["--socket", sock.to_str().unwrap(), "query", "monitors"])
        .output()
        .expect("run query monitors");
    assert!(query_out.status.success());
    let query_stdout = String::from_utf8_lossy(&query_out.stdout);
    assert!(
        query_stdout.contains("VIRTUAL-1 [virtual]"),
        "expected [virtual] in query monitors, got: {query_stdout}"
    );

    // 3. Create a second named virtual output with `--json`.
    let create_json = leafctl_cmd()
        .args([
            "--socket",
            sock.to_str().unwrap(),
            "--json",
            "output",
            "create",
            "--name",
            "stream",
            "--mode",
            "2560x1440",
        ])
        .output()
        .expect("run output create --json");
    assert!(create_json.status.success());
    let snap: leaf_ipc::MonitorSnapshot =
        serde_json::from_slice(&create_json.stdout).expect("parse MonitorSnapshot JSON");
    assert_eq!(snap.output_name, "stream");
    assert!(snap.is_virtual);

    // 4. Destroy `VIRTUAL-1`.
    let destroy_out = leafctl_cmd()
        .args([
            "--socket",
            sock.to_str().unwrap(),
            "output",
            "destroy",
            "VIRTUAL-1",
        ])
        .output()
        .expect("run output destroy");
    assert!(destroy_out.status.success());

    handle.join().expect("mock server finished");
    let reqs = recorded.lock().unwrap();
    assert_eq!(
        reqs[0],
        Request::OutputCreate {
            name: None,
            mode: Some(leaf_ipc::OutputModeSpec {
                width: 1920,
                height: 1080,
                refresh_mhz: Some(60_000),
            }),
            scale: Some(1.5),
            position: Some(leaf_core::Point::new(-1920, 0)),
        }
    );
    assert_eq!(reqs[1], Request::Query(Query::Monitors));
    assert_eq!(
        reqs[2],
        Request::OutputCreate {
            name: Some("stream".to_string()),
            mode: Some(leaf_ipc::OutputModeSpec {
                width: 2560,
                height: 1440,
                refresh_mhz: None,
            }),
            scale: None,
            position: None,
        }
    );
    assert_eq!(
        reqs[3],
        Request::OutputDestroy {
            name: "VIRTUAL-1".to_string(),
        }
    );
}
