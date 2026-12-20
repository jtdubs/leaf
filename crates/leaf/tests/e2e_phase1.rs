//! End-to-end integration tests combining real `wayland-client` connections,
//! Unix domain socket NDJSON IPC requests & subscriptions, synthetic input, multi-output
//! hotplug, slow-subscriber eviction, session-lock IPC gating, startup commands, and atomic
//! config reload.

mod common;

use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use common::{SimpleTestClient as TestClient, ipc_request, poll_until, unique_temp_path};
use leaf::HeadlessCompositor;
use leaf::config_reload::{self, ConfigSource};
use leaf::input::keybinds::handle_key_event;
use leaf_config::{Color, Config, KeyChord, Keybind, ModeConfig};
use leaf_core::{
    CoreAction, Direction, FocusDirection, LayoutMode, LayoutSelection, MonitorTarget, NodeKind,
    RuleAction, RuleMatcher, SwapTarget, WindowRule, compute_layout,
};
use leaf_ipc::{
    EventKind, IpcEvent, Query, Request, Response, ResponseData, ShellAction, TreeNodeKindSnapshot,
};
use smithay::backend::input::{InputTime, KeyState};
use smithay::input::keyboard::Keycode;
use wayland_protocols::xdg::shell::client::xdg_toplevel;

// XKB keycodes (evdev + 8) for standard US QWERTY layout.
const KEY_P: u32 = 25 + 8;
const KEY_LEFTMETA: u32 = 125 + 8;

fn ts(ms: u32) -> InputTime {
    InputTime::from_millis(ms)
}

/// Open a non-blocking IPC event subscriber, verifying the initial `{ "ok": true }` ack line.
struct TestSubscriber {
    stream: UnixStream,
    buf: Vec<u8>,
}

impl TestSubscriber {
    fn connect(comp: &mut HeadlessCompositor, socket_path: &Path, kinds: Vec<EventKind>) -> Self {
        let mut stream = UnixStream::connect(socket_path).expect("connect IPC subscriber");
        stream.set_nonblocking(true).expect("set_nonblocking");
        let encoded = leaf_ipc::encode_line(&Request::Subscribe(kinds)).expect("encode subscribe");
        stream
            .write_all(encoded.as_bytes())
            .expect("write subscribe request");

        let mut sub = Self {
            stream,
            buf: Vec::new(),
        };
        let ack_line = sub
            .read_line_pumping(comp)
            .expect("subscriber must receive initial ack");
        let ack: Response = leaf_ipc::decode_line(&ack_line).expect("decode subscribe ack");
        assert!(ack.is_ok(), "subscribe ack must succeed: {ack:?}");
        sub
    }

    fn read_line_pumping(&mut self, comp: &mut HeadlessCompositor) -> Option<String> {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let raw: Vec<u8> = self.buf.drain(..=pos).collect();
                return Some(String::from_utf8(raw).expect("UTF-8 line"));
            }
            comp.dispatch();
            let mut tmp = [0u8; 4096];
            match self.stream.read(&mut tmp) {
                Ok(0) => return None,
                Ok(n) => self.buf.extend_from_slice(&tmp[..n]),
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(1));
                }
                Err(err) => panic!("subscriber read error: {err}"),
            }
        }
        None
    }

    fn drain_events(&mut self, comp: &mut HeadlessCompositor) -> Vec<IpcEvent> {
        comp.dispatch();
        let mut tmp = [0u8; 4096];
        loop {
            match self.stream.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => self.buf.extend_from_slice(&tmp[..n]),
                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                Err(err) => panic!("subscriber drain error: {err}"),
            }
        }
        let mut events = Vec::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let raw: Vec<u8> = self.buf.drain(..=pos).collect();
            let line = String::from_utf8(raw).expect("UTF-8 event line");
            if !line.trim().is_empty() {
                events.push(leaf_ipc::decode_line::<IpcEvent>(&line).expect("decode IPC event"));
            }
        }
        events
    }
}

#[test]
fn e2e_tile_receptacle_split_swap_ipc_hotplug_and_atomic_reload() {
    let mut cfg = Config::default();
    cfg.modes.insert(
        "resize".to_string(),
        ModeConfig {
            name: "resize".to_string(),
            one_shot: false,
            binds: vec![],
        },
    );
    cfg.modes.get_mut("default").unwrap().binds.push(Keybind {
        chord: KeyChord::parse("Mod4+p").unwrap(),
        action: ShellAction::EnterMode {
            name: "resize".to_string(),
        },
        allow_when_locked: false,
        allow_when_inhibited: false,
        repeat: false,
    });

    let config_path = unique_temp_path("config", "kdl");
    let socket_path = unique_temp_path("ipc", "sock");
    let startup_sentinel = unique_temp_path("startup-sentinel", "txt");

    let mut comp = HeadlessCompositor::new(cfg);
    comp.state_mut().config_source = Some(ConfigSource::Explicit(config_path.clone()));
    comp.start_ipc(socket_path.clone())
        .expect("start IPC server");
    assert!(socket_path.exists());

    // Add 2 outputs (desktop 1080p + HiDPI 1.5x laptop).
    let mon1 = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let mon2 = comp.add_output("eDP-1", (2256, 1504), 1.5, (1920, 0));

    // Focus DP-1 so initial windows land there deterministically.
    let resp = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::Core(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("DP-1".to_string()),
        })),
    );
    assert!(resp.is_ok());

    // Subscribe to all 5 event categories.
    let mut sub = TestSubscriber::connect(
        &mut comp,
        &socket_path,
        vec![
            EventKind::Monitor,
            EventKind::Workspace,
            EventKind::Focus,
            EventKind::Window,
            EventKind::Mode,
        ],
    );

    // 1. Connect real Wayland client & map Window 1; verify initial configure has Tiled* states.
    let mut c1 = TestClient::connect(&mut comp);
    let _w1 = c1.spawn_mapped_window(&mut comp, "org.test.term", "Term 1");
    let w1_cfg = &c1.data.configures[0];
    assert!(w1_cfg.states.contains(&xdg_toplevel::State::TiledLeft));
    assert!(w1_cfg.states.contains(&xdg_toplevel::State::TiledRight));
    assert!(w1_cfg.states.contains(&xdg_toplevel::State::TiledTop));
    assert!(w1_cfg.states.contains(&xdg_toplevel::State::TiledBottom));
    assert!(w1_cfg.width > 0 && w1_cfg.height > 0);

    let evs = sub.drain_events(&mut comp);
    assert!(
        evs.iter()
            .any(|e| matches!(e, IpcEvent::WindowChanged { .. })),
        "subscriber should receive WindowChanged on map: {evs:?}"
    );
    assert!(
        evs.iter()
            .any(|e| matches!(e, IpcEvent::FocusChanged { .. })),
        "subscriber should receive FocusChanged on map: {evs:?}"
    );

    // 2. Open a receptacle south via IPC, then map Window 2 -> vertical split!
    let resp = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::Core(CoreAction::OpenReceptacle {
            direction: Direction::South,
        })),
    );
    assert!(resp.is_ok());

    let mut c2 = TestClient::connect(&mut comp);
    let _w2 = c2.spawn_mapped_window(&mut comp, "org.test.editor", "Editor");

    let layout = compute_layout(&comp.state().core, mon1).unwrap();
    assert_eq!(layout.leaves.len(), 2);
    // Window 2 should be placed south (higher y) of Window 1.
    let min_y = layout.leaves.iter().map(|l| l.frame_rect.y).min().unwrap();
    let max_y = layout.leaves.iter().map(|l| l.frame_rect.y).max().unwrap();
    assert!(
        max_y > min_y,
        "open-receptacle south must produce vertical split"
    );

    // 3. Swap via IPC (`node swap north`) and verify query endpoints.
    let resp = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::Core(CoreAction::Swap {
            target: SwapTarget::Direction(Direction::North),
            source: None,
        })),
    );
    assert!(resp.is_ok());

    // Query monitors, workspaces, windows, tree, focused via IPC.
    let q_mon = ipc_request(&mut comp, &socket_path, &Request::Query(Query::Monitors));
    match q_mon.data {
        Some(ResponseData::Monitors(mons)) => assert_eq!(mons.len(), 2),
        other => panic!("expected Monitors data, got {other:?}"),
    }

    let q_ws = ipc_request(&mut comp, &socket_path, &Request::Query(Query::Workspaces));
    match q_ws.data {
        Some(ResponseData::Workspaces(workspaces)) => assert!(workspaces.len() >= 2),
        other => panic!("expected Workspaces data, got {other:?}"),
    }

    let q_win = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Query(Query::Windows {
            workspace: None,
            floating_only: false,
            ring_only: false,
            hud_only: false,
        }),
    );
    match q_win.data {
        Some(ResponseData::Windows(wins)) => assert_eq!(wins.len(), 2),
        other => panic!("expected Windows data, got {other:?}"),
    }

    let q_tree = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Query(Query::Tree { workspace: None }),
    );
    match q_tree.data {
        Some(ResponseData::Tree(tree)) => {
            assert!(tree.root.is_some());
            let root = tree.root.unwrap();
            assert!(matches!(root.kind, TreeNodeKindSnapshot::Split { .. }));
        }
        other => panic!("expected Tree data, got {other:?}"),
    }

    let q_focused = ipc_request(&mut comp, &socket_path, &Request::Query(Query::Focused));
    match q_focused.data {
        Some(ResponseData::Focused(f)) => {
            assert_eq!(f.monitor_id, Some(mon1));
            assert!(f.window_id.is_some());
        }
        other => panic!("expected Focused data, got {other:?}"),
    }

    // 4. Test ephemeral one-shot rules via IPC (`rule add`, `rule list`, `rule clear`).
    let rule = WindowRule {
        one_shot: true,
        matcher: RuleMatcher {
            app_id: Some("org.test.float".to_string()),
            ..RuleMatcher::default()
        },
        action: RuleAction {
            floating: Some(true),
            ..RuleAction::default()
        },
    };
    assert!(
        ipc_request(
            &mut comp,
            &socket_path,
            &Request::Action(ShellAction::Core(CoreAction::AddOneShotRule { rule })),
        )
        .is_ok()
    );
    let q_rules = ipc_request(&mut comp, &socket_path, &Request::Query(Query::Rules));
    match q_rules.data {
        Some(ResponseData::Rules(r)) => assert_eq!(r.one_shot_rules.len(), 1),
        other => panic!("expected Rules data, got {other:?}"),
    }
    assert!(
        ipc_request(
            &mut comp,
            &socket_path,
            &Request::Action(ShellAction::Core(CoreAction::ClearOneShotRules)),
        )
        .is_ok()
    );

    // 5. Workspace layout toggle to monocle and back to tiled via IPC.
    assert!(
        ipc_request(
            &mut comp,
            &socket_path,
            &Request::Action(ShellAction::Core(CoreAction::SetLayout {
                selection: LayoutSelection::Monocle,
            })),
        )
        .is_ok()
    );
    let active_ws = comp.state().core.monitors[mon1].active_workspace;
    assert_eq!(
        comp.state().core.workspaces[active_ws].layout,
        LayoutMode::Monocle
    );
    assert!(
        ipc_request(
            &mut comp,
            &socket_path,
            &Request::Action(ShellAction::Core(CoreAction::SetLayout {
                selection: LayoutSelection::Tiled,
            })),
        )
        .is_ok()
    );

    // 6. Synthetic keyboard input entering `"resize"` mode -> subscriber receives `ModeChanged`.
    let _ = sub.drain_events(&mut comp);
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Pressed,
        ts(10),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_P),
        KeyState::Pressed,
        ts(11),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_P),
        KeyState::Released,
        ts(12),
    );
    handle_key_event(
        comp.state_mut(),
        Keycode::new(KEY_LEFTMETA),
        KeyState::Released,
        ts(13),
    );
    assert_eq!(comp.state().keybinds.current_mode(), "resize");
    let mode_evs = sub.drain_events(&mut comp);
    assert!(
        mode_evs.contains(&IpcEvent::ModeChanged {
            mode: "resize".to_string()
        }),
        "expected ModeChanged('resize'), got {mode_evs:?}"
    );

    // 7. Output hotplug (remove eDP-1, verify MonitorChanged, re-attach eDP-1).
    let _ = sub.drain_events(&mut comp);
    assert!(comp.remove_output(mon2));
    let hotplug_evs = sub.drain_events(&mut comp);
    assert!(
        hotplug_evs
            .iter()
            .any(|e| matches!(e, IpcEvent::MonitorChanged { .. })),
        "expected MonitorChanged on hot-unplug: {hotplug_evs:?}"
    );
    assert_eq!(comp.state().core.monitors.len(), 1);

    let _mon2_reattached = comp.add_output("eDP-1", (2256, 1504), 1.5, (1920, 0));
    let reattach_evs = sub.drain_events(&mut comp);
    assert!(
        reattach_evs
            .iter()
            .any(|e| matches!(e, IpcEvent::MonitorChanged { .. })),
        "expected MonitorChanged on hot-reattach: {reattach_evs:?}"
    );
    assert_eq!(comp.state().core.monitors.len(), 2);

    // 8. Atomic config reload — INVALID config must leave live state completely untouched.
    fs::write(
        &config_path,
        r##"
        general {
            inner-gap -10
            background "not-a-color"
        }
        "##,
    )
    .expect("write invalid config");

    let bad_reload = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::ReloadConfig),
    );
    assert!(!bad_reload.is_ok(), "invalid config reload must fail");
    assert!(
        bad_reload
            .error
            .as_deref()
            .is_some_and(|e| e.contains("inner-gap")),
        "reload error should include validation details: {bad_reload:?}"
    );
    // Live state untouched: still in `"resize"` mode, inner_gap still 0.
    assert_eq!(comp.state().keybinds.current_mode(), "resize");
    assert_eq!(comp.state().core.config.inner_gap, 0);

    // 9. Atomic config reload — VALID config reconciles state, resets mode to `"default"`,
    //    and NEVER re-runs `spawn-at-startup`.
    let valid_kdl = format!(
        r##"
        general {{
            inner-gap 12
            outer-gap 8
            smart-gaps #false
            smart-borders #false
        }}
        theme {{
            border-width 4
            focused-border "#AA5500"
        }}
        workspace "1" output="DP-1"
        workspace "9" output="eDP-1"
        spawn-at-startup "sh" "-c" "echo ran > {}"
        window-rule {{
            match app-id="org.test.dialog"
            floating #true
        }}
        binds {{
            Mod4+h {{ focus-direction "west" }}
        }}
        "##,
        startup_sentinel.display()
    );
    fs::write(&config_path, valid_kdl).expect("write valid config");

    let _ = sub.drain_events(&mut comp);
    let ok_reload = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::ReloadConfig),
    );
    assert!(
        ok_reload.is_ok(),
        "valid config reload must succeed: {ok_reload:?}"
    );

    assert_eq!(comp.state().core.config.inner_gap, 12);
    assert_eq!(comp.state().core.config.outer_gap, 8);
    assert_eq!(comp.state().core.config.border_width, 4);
    assert_eq!(
        comp.state().config.theme.focused_border,
        Color::from_rgba(0xAA, 0x55, 0x00, 0xFF)
    );
    assert_eq!(comp.state().core.static_rules().len(), 1);
    assert_eq!(
        comp.state()
            .core
            .workspace_by_name("9")
            .and_then(|id| comp.state().core.workspaces.get(id))
            .and_then(|ws| ws.preferred_output.as_deref()),
        Some("eDP-1")
    );
    assert_eq!(comp.state().keybinds.current_mode(), "default");

    let reload_evs = sub.drain_events(&mut comp);
    assert!(
        reload_evs.contains(&IpcEvent::ModeChanged {
            mode: "default".to_string()
        }),
        "reload must emit ModeChanged('default'): {reload_evs:?}"
    );

    // Ensure `spawn-at-startup` was NOT executed on reload.
    thread::sleep(Duration::from_millis(50));
    assert!(
        !startup_sentinel.exists(),
        "spawn-at-startup must never re-run on config reload"
    );

    // Verify new keybind works after reload (`Focus` via IPC/keybind).
    assert!(
        comp.state()
            .config
            .default_mode()
            .unwrap()
            .binds
            .iter()
            .any(|b| b.action
                == ShellAction::Core(CoreAction::Focus {
                    direction: FocusDirection::West
                }))
    );

    // Verify tiling tree node still valid.
    let active_ws = comp.state().core.monitors[mon1].active_workspace;
    let root = comp.state().core.workspaces[active_ws].root.unwrap();
    assert!(matches!(
        comp.state().core.nodes[root].kind,
        NodeKind::Split { .. }
    ));

    // 10. `exit` over IPC stops the compositor cleanly.
    assert!(comp.state().running);
    let exit_resp = ipc_request(&mut comp, &socket_path, &Request::Action(ShellAction::Exit));
    assert!(exit_resp.is_ok());
    assert!(!comp.state().running);

    let _ = fs::remove_file(&config_path);
    let _ = fs::remove_file(&startup_sentinel);
}

#[test]
fn e2e_slow_subscriber_evicted_without_stalling_compositor() {
    let socket_path = unique_temp_path("slow-sub", "sock");
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.start_ipc(socket_path.clone())
        .expect("start IPC server");
    let _mon = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    // Tight queue cap so backpressure triggers deterministically once the kernel socket buffer fills.
    {
        let server = comp.state_mut().ipc_server.as_mut().unwrap();
        server.max_subscriber_queue_bytes = 2048;
        server.max_subscriber_queue_items = 16;
    }

    // Wedged subscriber: subscribes, reads ack, then NEVER reads again.
    let wedged = TestSubscriber::connect(&mut comp, &socket_path, vec![EventKind::Mode]);
    // Healthy subscriber: subscribes and continuously drains events.
    let mut healthy = TestSubscriber::connect(&mut comp, &socket_path, vec![EventKind::Mode]);

    assert_eq!(
        comp.state().ipc_server.as_ref().unwrap().subscriber_count(),
        2
    );

    let start = Instant::now();
    let mut healthy_received = 0usize;

    // Emit enough ModeChanged events to fill the wedged subscriber's kernel Unix socket buffer
    // plus its bounded user-space queue, forcing clean eviction.
    for i in 0..20_000 {
        let mode_name = format!("mode-payload-{i:06}-{}", "x".repeat(64));
        comp.state_mut().set_keybind_mode(mode_name);
        comp.state_mut().flush_ipc_events();

        if i % 64 == 0 {
            healthy_received += healthy.drain_events(&mut comp).len();
            if comp.state().ipc_server.as_ref().unwrap().subscriber_count() == 1 {
                break;
            }
        }
    }

    assert!(
        start.elapsed() < Duration::from_secs(5),
        "slow subscriber must never stall the compositor"
    );
    assert_eq!(
        comp.state().ipc_server.as_ref().unwrap().subscriber_count(),
        1,
        "wedged subscriber must be evicted while healthy subscriber remains connected"
    );

    // Healthy subscriber continues receiving new events cleanly.
    comp.state_mut()
        .set_keybind_mode("after-eviction".to_string());
    let tail = healthy.drain_events(&mut comp);
    healthy_received += tail.len();
    assert!(healthy_received > 0);
    assert!(
        tail.contains(&IpcEvent::ModeChanged {
            mode: "after-eviction".to_string()
        }),
        "healthy subscriber must still receive events after wedged peer is evicted"
    );

    // Regular IPC queries still respond immediately.
    let q = ipc_request(&mut comp, &socket_path, &Request::Query(Query::Focused));
    assert!(q.is_ok());

    // Draining the wedged subscriber's socket eventually reaches EOF because the server closed it.
    let mut reader = BufReader::new(wedged.stream);
    let _ = reader.get_ref().set_nonblocking(false);
    let mut line = String::new();
    let mut saw_eof = false;
    for _ in 0..50_000 {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => {
                saw_eof = true;
                break;
            }
            Ok(_) => continue,
            Err(_) => {
                saw_eof = true;
                break;
            }
        }
    }
    assert!(saw_eof, "evicted subscriber stream must reach EOF");
}

#[test]
fn e2e_session_lock_rejects_mutating_requests_allows_queries_and_subscribe() {
    let socket_path = unique_temp_path("lock-policy", "sock");
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.start_ipc(socket_path.clone())
        .expect("start IPC server");
    let _mon = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    // Enter locked state (`LockedClientDied`) to verify IPC lock policy enforcement.
    comp.state_mut().session_lock = leaf::SessionLockState::LockedClientDied;
    assert!(comp.state().is_session_locked());

    // Read-only Query is allowed while locked.
    let q_resp = ipc_request(&mut comp, &socket_path, &Request::Query(Query::Monitors));
    assert!(q_resp.is_ok(), "Query must be allowed while locked");

    // Subscribe is allowed while locked.
    let _sub = TestSubscriber::connect(&mut comp, &socket_path, vec![EventKind::Focus]);

    // Mutating actions (Core, ReloadConfig, Exit) must be rejected while locked.
    for action in [
        ShellAction::Core(CoreAction::Close { target: None }),
        ShellAction::ReloadConfig,
        ShellAction::Exit,
    ] {
        let resp = ipc_request(&mut comp, &socket_path, &Request::Action(action));
        assert!(
            !resp.is_ok(),
            "mutating IPC action must be rejected while locked"
        );
        assert!(
            resp.error.as_deref().is_some_and(|e| e.contains("locked")),
            "expected lock error, got {resp:?}"
        );
    }
    assert!(
        comp.state().running,
        "Exit over IPC must not stop a locked session"
    );
}

#[test]
fn e2e_startup_commands_inherit_env_and_socket_cleaned_up_on_drop() {
    let socket_path = unique_temp_path("cleanup", "sock");
    let out_path = unique_temp_path("startup-env", "txt");

    let mut cfg = Config::default();
    cfg.spawn_at_startup.push(vec![
        "sh".to_string(),
        "-c".to_string(),
        format!(
            "printf '%s|%s' \"$WAYLAND_DISPLAY\" \"$LEAF_SOCKET\" > '{0}.tmp' && mv '{0}.tmp' '{0}'",
            out_path.display()
        ),
    ]);

    {
        let mut comp = HeadlessCompositor::new(cfg);
        comp.state_mut().wayland_display = Some("wayland-leaf-test".to_string());
        comp.start_ipc(socket_path.clone())
            .expect("start IPC server");
        assert!(socket_path.exists());

        config_reload::run_startup_commands(comp.state_mut());

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok(contents) = fs::read_to_string(&out_path)
                && !contents.is_empty()
            {
                assert_eq!(
                    contents,
                    format!("wayland-leaf-test|{}", socket_path.display())
                );
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            out_path.exists(),
            "spawn-at-startup command should have written env output"
        );
    }

    // Dropping HeadlessCompositor must clean up the Unix domain socket file.
    assert!(
        !socket_path.exists(),
        "IPC socket file must be removed when compositor exits/drops"
    );
    let _ = fs::remove_file(&out_path);
}

#[test]
fn e2e_subscriber_recovers_from_transient_backpressure() {
    let socket_path = unique_temp_path("backpressure-recovery", "sock");
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.start_ipc(socket_path.clone())
        .expect("start IPC server");
    let _mon = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    // Allow generous queue capacity so transient `WouldBlock` buffers without evicting.
    {
        let server = comp.state_mut().ipc_server.as_mut().unwrap();
        server.max_subscriber_queue_bytes = 256 * 1024;
        server.max_subscriber_queue_items = 2048;
    }

    let mut sub = TestSubscriber::connect(&mut comp, &socket_path, vec![EventKind::Mode]);
    assert_eq!(
        comp.state().ipc_server.as_ref().unwrap().subscriber_count(),
        1
    );

    // Emit events without reading until the OS socket buffer fills and `WouldBlock` causes
    // frames to queue in user space (activating `Interest::BOTH`).
    let mut emitted = 0usize;
    for i in 0..20_000 {
        let mode_name = format!("burst-{i:06}-{}", "y".repeat(64));
        comp.state_mut().set_keybind_mode(mode_name);
        comp.state_mut().flush_ipc_events();
        emitted += 1;
        if comp
            .state()
            .ipc_server
            .as_ref()
            .unwrap()
            .total_queued_bytes()
            > 0
        {
            break;
        }
    }

    assert!(
        comp.state()
            .ipc_server
            .as_ref()
            .unwrap()
            .total_queued_bytes()
            > 0,
        "test must trigger WouldBlock backpressure into user-space write_queue"
    );
    assert_eq!(
        comp.state().ipc_server.as_ref().unwrap().subscriber_count(),
        1,
        "subscriber must remain connected while under transient backpressure"
    );

    // Now resume reading and pump `comp.dispatch()` so `calloop` fires `writable`,
    // drains `write_queue`, and reregisters `Interest::READ` in-place via `EPOLL_CTL_MOD`.
    let mut received = 0usize;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        received += sub.drain_events(&mut comp).len();
        if comp
            .state()
            .ipc_server
            .as_ref()
            .unwrap()
            .total_queued_bytes()
            == 0
            && received >= emitted
        {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }

    assert_eq!(
        comp.state()
            .ipc_server
            .as_ref()
            .unwrap()
            .total_queued_bytes(),
        0,
        "queued frames must drain cleanly once subscriber resumes reading"
    );
    assert_eq!(
        comp.state().ipc_server.as_ref().unwrap().subscriber_count(),
        1,
        "healthy subscriber must NOT be disconnected when toggling back to Interest::READ"
    );

    // Emit a follow-up event and verify the recovered subscriber still receives it.
    comp.state_mut()
        .set_keybind_mode("recovered-after-backpressure".to_string());
    let tail = sub.drain_events(&mut comp);
    assert!(
        tail.contains(&IpcEvent::ModeChanged {
            mode: "recovered-after-backpressure".to_string()
        }),
        "recovered subscriber must continue receiving new events: {tail:?}"
    );
}

#[test]
fn e2e_ipc_socket_permissions_and_framing_hardening() {
    use std::os::unix::fs::PermissionsExt;

    let socket_path = unique_temp_path("framing-hardening", "sock");
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.start_ipc(socket_path.clone())
        .expect("start IPC server");
    let _mon = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    // 1. Socket file permissions must be 0o600.
    let mode = fs::metadata(&socket_path)
        .expect("stat socket")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "IPC socket must have 0o600 permissions");

    // 2. >1 MiB read buffer overflow disconnects the client cleanly.
    {
        let mut stream = UnixStream::connect(&socket_path).expect("connect overflow client");
        stream
            .set_nonblocking(true)
            .expect("nonblocking overflow client");
        let chunk = vec![b'a'; 64 * 1024];
        let mut total_sent = 0usize;
        let deadline = Instant::now() + Duration::from_secs(3);
        while total_sent <= 1024 * 1024 + 65536 && Instant::now() < deadline {
            match stream.write(&chunk) {
                Ok(n) => total_sent += n,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(_) => break,
            }
            comp.dispatch();
        }
        // Pump until server drops the overflowing client.
        let drop_deadline = Instant::now() + Duration::from_secs(2);
        while comp.state().ipc_server.as_ref().unwrap().client_count() > 0
            && Instant::now() < drop_deadline
        {
            comp.dispatch();
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            comp.state().ipc_server.as_ref().unwrap().client_count(),
            0,
            "client exceeding 1 MiB read buffer must be disconnected"
        );
    }

    // 3. Invalid UTF-8 frame returns an error response and closes the connection.
    {
        let mut stream = UnixStream::connect(&socket_path).expect("connect invalid utf8 client");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("set read timeout");
        stream
            .write_all(&[0xFF, 0xFE, b'\n'])
            .expect("write invalid utf8");
        stream.flush().expect("flush invalid utf8");
        for _ in 0..10 {
            comp.dispatch();
        }
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let n = reader.read_line(&mut line).expect("read error response");
        assert!(n > 0, "expected error response for invalid UTF-8");
        let resp: Response = leaf_ipc::decode_line(&line).expect("decode error response");
        assert!(!resp.is_ok());
        assert!(
            resp.error
                .as_deref()
                .is_some_and(|e| e.contains("invalid UTF-8")),
            "expected invalid UTF-8 error, got {resp:?}"
        );
        // Subsequent read must hit EOF because server sets close_after_flush.
        line.clear();
        assert_eq!(
            reader.read_line(&mut line).expect("read eof"),
            0,
            "connection must close after invalid UTF-8 error response"
        );
    }

    // 4. Malformed JSON followed by a pipelined valid request stops after the error.
    {
        let mut stream = UnixStream::connect(&socket_path).expect("connect malformed json client");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("set read timeout");
        let valid = leaf_ipc::encode_line(&Request::Query(Query::Monitors)).unwrap();
        let payload = format!("{{not valid json}}\n{valid}");
        stream
            .write_all(payload.as_bytes())
            .expect("write malformed + pipelined");
        stream.flush().expect("flush");
        for _ in 0..10 {
            comp.dispatch();
        }
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let n = reader.read_line(&mut line).expect("read malformed resp");
        assert!(n > 0);
        let resp: Response = leaf_ipc::decode_line(&line).expect("decode malformed resp");
        assert!(!resp.is_ok(), "malformed JSON must return error response");
        // Second pipelined request must NOT be processed; connection closes.
        line.clear();
        assert_eq!(
            reader.read_line(&mut line).expect("read eof"),
            0,
            "pipelined frames after malformed JSON must not be processed"
        );
    }

    // 5. Pipelined burst exceeding MAX_REQUESTS_PER_TICK (40 queries) completes across ticks.
    {
        let mut stream = UnixStream::connect(&socket_path).expect("connect pipelined client");
        let req_line = leaf_ipc::encode_line(&Request::Query(Query::Monitors)).unwrap();
        let mut burst = String::new();
        for _ in 0..40 {
            burst.push_str(&req_line);
        }
        stream.write_all(burst.as_bytes()).expect("write burst");
        stream
            .shutdown(std::net::Shutdown::Write)
            .expect("shutdown write");
        stream
            .set_nonblocking(true)
            .expect("set nonblocking for pipelined read");

        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            comp.dispatch();
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => raw.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(1));
                }
                Err(e) => panic!("unexpected read error: {e}"),
            }
        }
        let text = String::from_utf8(raw).expect("valid utf8 responses");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines.len(),
            40,
            "all 40 pipelined requests should complete across ticks"
        );
        for line in lines {
            let resp: Response = leaf_ipc::decode_line(line).expect("decode resp");
            assert!(resp.is_ok());
        }
    }
}

#[test]
fn e2e_ipc_subscriber_half_close_continues_receiving_events() {
    let socket_path = unique_temp_path("sub-half-close", "sock");
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.start_ipc(socket_path.clone())
        .expect("start IPC server");
    let _mon = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut stream = UnixStream::connect(&socket_path).expect("connect subscriber");
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set read timeout");
    let sub_line = leaf_ipc::encode_line(&Request::Subscribe(vec![EventKind::Mode])).unwrap();
    stream
        .write_all(sub_line.as_bytes())
        .expect("write subscribe");
    stream.flush().expect("flush subscribe");
    // Half-close the write side immediately, as many CLI/scripted clients do.
    stream
        .shutdown(std::net::Shutdown::Write)
        .expect("shutdown write half");

    for _ in 0..10 {
        comp.dispatch();
    }

    let mut reader = BufReader::new(stream);
    let mut ack_line = String::new();
    let n = reader.read_line(&mut ack_line).expect("read subscribe ack");
    assert!(n > 0, "subscriber must receive ack even after SHUT_WR");
    let ack: Response = leaf_ipc::decode_line(&ack_line).expect("decode ack");
    assert!(ack.is_ok());

    assert_eq!(
        comp.state().ipc_server.as_ref().unwrap().subscriber_count(),
        1,
        "half-closed subscriber must remain registered"
    );

    // Emit a mode event and verify the half-closed subscriber receives it.
    comp.state_mut()
        .set_keybind_mode("half-close-ok".to_string());
    comp.state_mut().flush_ipc_events();
    comp.dispatch();

    let mut event_line = String::new();
    let n = reader.read_line(&mut event_line).expect("read mode event");
    assert!(
        n > 0,
        "half-closed subscriber must continue receiving events"
    );
    let event: IpcEvent = leaf_ipc::decode_line(&event_line).expect("decode mode event");
    assert_eq!(
        event,
        IpcEvent::ModeChanged {
            mode: "half-close-ok".to_string()
        }
    );
}

#[test]
fn e2e_config_reload_preserves_kdl_syntax_diagnostics_and_rejects_invalid_rule_regex() {
    let socket_path = unique_temp_path("reload-syntax-rule", "sock");
    let cfg_path = unique_temp_path("reload-syntax", "kdl");

    let valid_cfg = r#"
        general {
            inner-gap 8
        }
    "#;
    fs::write(&cfg_path, valid_cfg).expect("write initial valid config");

    let initial = leaf_config::load_from_path(&cfg_path).expect("load initial config");
    let mut comp = HeadlessCompositor::new(initial);
    comp.state_mut().config_source = Some(ConfigSource::Explicit(cfg_path.clone()));
    comp.start_ipc(socket_path.clone())
        .expect("start IPC server");
    let _mon = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    // 1. Write a config with a KDL syntax error on line 2 and reload via IPC.
    fs::write(&cfg_path, "general {\n    inner-gap 10\n").expect("write broken kdl");
    let reload_resp = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::ReloadConfig),
    );
    assert!(!reload_resp.is_ok(), "broken KDL reload must fail");
    let err_msg = reload_resp.error.as_deref().unwrap_or("");
    assert!(
        err_msg.contains("line ") && err_msg.contains("col "),
        "KDL syntax error diagnostic should preserve line/col details, got: {err_msg}"
    );
    assert_eq!(
        comp.state().config.general.inner_gap,
        8,
        "failed reload must leave live config untouched"
    );

    // 2. Invalid XKB keymap in apply_config fails atomically without mutating state.config.
    let mut bad_xkb_cfg = comp.state().config.clone();
    bad_xkb_cfg.general.inner_gap = 42;
    bad_xkb_cfg.input.keyboard.xkb_layout = Some("definitely_nonexistent_xkb_layout_xyz".into());
    let xkb_err = config_reload::apply_config(comp.state_mut(), bad_xkb_cfg);
    assert!(
        xkb_err.is_err(),
        "invalid XKB layout must fail apply_config"
    );
    assert_eq!(
        comp.state().config.general.inner_gap,
        8,
        "failed XKB reload must not mutate state.config"
    );
    assert_eq!(
        comp.state().core.config.inner_gap,
        8,
        "failed XKB reload must not mutate state.core.config"
    );

    // 3. Invalid regex in CoreAction::AddOneShotRule is rejected over IPC.
    let bad_rule = WindowRule {
        matcher: RuleMatcher {
            app_id: Some("[unclosed".to_string()),
            ..Default::default()
        },
        action: RuleAction {
            floating: Some(true),
            ..Default::default()
        },
        one_shot: true,
    };
    let rule_resp = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::Core(CoreAction::AddOneShotRule {
            rule: bad_rule,
        })),
    );
    assert!(
        !rule_resp.is_ok(),
        "AddOneShotRule with invalid regex must be rejected over IPC"
    );
    assert!(
        rule_resp
            .error
            .as_deref()
            .is_some_and(|e| e.contains("invalid regex")),
        "expected invalid regex error, got {rule_resp:?}"
    );
    assert!(
        comp.state().core.one_shot_rules().is_empty(),
        "rejected rule must not be inserted into one_shot_rules"
    );

    let _ = fs::remove_file(&cfg_path);
}

#[test]
fn config_reload_edge_cases_none_missing_and_removed_ws_hints() {
    let cfg = Config {
        workspaces: vec![
            leaf_config::WorkspaceConfig {
                name: "1".to_string(),
                output: Some("DP-1".to_string()),
            },
            leaf_config::WorkspaceConfig {
                name: "2".to_string(),
                output: Some("DP-2".to_string()),
            },
        ],
        ..Config::default()
    };
    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    // 1. `config_source == None` returns an error without mutating state.
    comp.state_mut().config_source = None;
    let err = config_reload::reload_config(comp.state_mut()).unwrap_err();
    assert!(
        err.contains("no configuration file path configured"),
        "unexpected error: {err}"
    );

    // 2. Missing/unreadable config path returns an IO error without mutating state.
    let missing_path = unique_temp_path("missing-reload", "kdl");
    let _ = fs::remove_file(&missing_path);
    comp.state_mut().config_source = Some(ConfigSource::Explicit(missing_path.clone()));
    let err = config_reload::reload_config(comp.state_mut()).unwrap_err();
    assert!(
        err.contains("failed to read config file"),
        "unexpected missing-file error: {err}"
    );

    // 3. Reloading a config that removes workspace "2"'s `output` hint clears `preferred_output`.
    let ws2_id = comp
        .state()
        .core
        .workspace_by_name("2")
        .expect("workspace 2 created");
    assert_eq!(
        comp.state().core.workspaces[ws2_id]
            .preferred_output
            .as_deref(),
        Some("DP-2")
    );

    let cfg_path = unique_temp_path("ws-hints-reload", "kdl");
    fs::write(
        &cfg_path,
        r#"
            workspace "1" output="DP-1"
        "#,
    )
    .expect("write reload config");
    comp.state_mut().config_source = Some(ConfigSource::Explicit(cfg_path.clone()));
    config_reload::reload_config(comp.state_mut()).expect("reload should succeed");

    assert_eq!(
        comp.state().core.workspaces[ws2_id].preferred_output,
        None,
        "removed workspace output hint must be cleared on reload"
    );
    let _ = fs::remove_file(&cfg_path);
}

#[test]
fn startup_fallback_and_reload_default_lookup_chain_with_includes() {
    let dir = unique_temp_path("lookup-chain", "dir");
    fs::create_dir_all(&dir).expect("create temp dir");
    let user_cfg = dir.join("user-config.kdl");
    let sys_cfg = dir.join("sys-config.kdl");
    let extra_inc = dir.join("extra.kdl");

    let source = ConfigSource::DefaultLookup {
        user_path: Some(user_cfg.clone()),
        system_path: sys_cfg.clone(),
    };

    // 1. Neither user nor system config exists -> falls back to Config::fallback_default().
    let initial = config_reload::load_startup_config(&source).expect("fallback startup config");
    assert_eq!(
        initial.general.quasi_modifier,
        Some(leaf_config::Modifier::Super)
    );
    assert!(initial.modes.contains_key("layout"));

    let mut comp = HeadlessCompositor::new(initial);
    comp.state_mut().config_source = Some(source.clone());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    // Reloading while no file exists on disk returns an error and leaves live state untouched.
    let err = config_reload::reload_config(comp.state_mut()).unwrap_err();
    assert!(err.contains("no configuration file found"), "got: {err}");

    // 2. Creating system config -> reload picks it up.
    fs::write(&sys_cfg, "general { inner-gap 4 }").expect("write sys config");
    config_reload::reload_config(comp.state_mut()).expect("reload from system config");
    assert_eq!(comp.state().config.general.inner_gap, 4);

    // 3. Creating user config (with an include) -> reload picks up user config over system config.
    fs::write(&extra_inc, "general { inner-gap 12 }").expect("write extra include");
    fs::write(
        &user_cfg,
        r#"
        general { inner-gap 6 }
        include "extra.kdl"
        "#,
    )
    .expect("write user config");
    config_reload::reload_config(comp.state_mut()).expect("reload from user config + include");
    assert_eq!(comp.state().config.general.inner_gap, 12);

    // 4. Syntax error in included file -> reload fails naming extra.kdl and leaves live state untouched.
    fs::write(&extra_inc, "general {\n    inner-gap 99\n").expect("write broken include");
    let err = config_reload::reload_config(comp.state_mut()).unwrap_err();
    assert!(
        err.contains("extra.kdl"),
        "expected error to identify offending included file, got: {err}"
    );
    assert_eq!(
        comp.state().config.general.inner_gap,
        12,
        "live state must remain untouched after syntax error in included file"
    );

    // 5. Semantic error in included file -> reload fails naming extra.kdl and leaves live state untouched.
    fs::write(&extra_inc, "general { inner-gap -9 }").expect("write invalid include");
    let err = config_reload::reload_config(comp.state_mut()).unwrap_err();
    assert!(
        err.contains("extra.kdl") && err.contains("inner-gap"),
        "expected error to identify offending included file and issue, got: {err}"
    );
    assert_eq!(
        comp.state().config.general.inner_gap,
        12,
        "live state must remain untouched after validation error in included file"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ipc_output_mirror_action_validation_and_monitor_snapshot_mirrors() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("eDP-1", (2256, 1504), 1.5, (0, 0));
    let socket_path = unique_temp_path("mirror-ipc", "sock");
    comp.start_ipc(socket_path.clone())
        .expect("start IPC server");

    // 1. Mirror HDMI-A-1 from eDP-1 -> ok, MonitorSnapshot.mirrors includes HDMI-A-1,
    //    and leaf-core's Monitor table still has exactly 1 monitor (bijection preserved).
    let resp = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::OutputMirror {
            output: "HDMI-A-1".to_string(),
            source: Some("eDP-1".to_string()),
        }),
    );
    assert!(resp.is_ok(), "mirror action should succeed: {resp:?}");
    assert_eq!(comp.state().core.monitors.len(), 1);

    let q_resp = ipc_request(&mut comp, &socket_path, &Request::Query(Query::Monitors));
    assert!(q_resp.is_ok());
    let Some(ResponseData::Monitors(monitors)) = q_resp.data else {
        panic!("expected ResponseData::Monitors");
    };
    assert_eq!(monitors.len(), 1);
    assert_eq!(monitors[0].output_name, "eDP-1");
    assert_eq!(monitors[0].mirrors, vec!["HDMI-A-1".to_string()]);

    // 2. Self-mirror, cycle, and chain are rejected over IPC.
    let self_resp = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::OutputMirror {
            output: "eDP-1".to_string(),
            source: Some("eDP-1".to_string()),
        }),
    );
    assert!(!self_resp.is_ok());
    assert!(
        self_resp
            .error
            .as_deref()
            .is_some_and(|e| e.contains("cannot mirror itself"))
    );

    let cycle_resp = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::OutputMirror {
            output: "eDP-1".to_string(),
            source: Some("HDMI-A-1".to_string()),
        }),
    );
    assert!(!cycle_resp.is_ok());
    assert!(
        cycle_resp
            .error
            .as_deref()
            .is_some_and(|e| e.contains("mirror cycle"))
    );

    let chain_resp = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::OutputMirror {
            output: "DP-2".to_string(),
            source: Some("HDMI-A-1".to_string()),
        }),
    );
    assert!(!chain_resp.is_ok());
    assert!(
        chain_resp
            .error
            .as_deref()
            .is_some_and(|e| e.contains("chained mirror"))
    );

    // 3. Disable mirroring (`source: None`) -> MonitorSnapshot.mirrors is empty again.
    let off_resp = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::OutputMirror {
            output: "HDMI-A-1".to_string(),
            source: None,
        }),
    );
    assert!(off_resp.is_ok());
    let q_after = ipc_request(&mut comp, &socket_path, &Request::Query(Query::Monitors));
    let Some(ResponseData::Monitors(monitors_after)) = q_after.data else {
        panic!("expected ResponseData::Monitors");
    };
    assert!(monitors_after[0].mirrors.is_empty());
}

#[test]
fn e2e_ipc_closed_subscriber_cleaned_up_without_spinning_while_half_close_stays_alive() {
    let socket_path = unique_temp_path("sub-epollhup", "sock");
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.start_ipc(socket_path.clone())
        .expect("start IPC server");
    let _mon = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let sub_line = leaf_ipc::encode_line(&Request::Subscribe(vec![EventKind::Mode])).unwrap();

    // Subscriber A: half-closes write half (`SHUT_WR`) and stays connected to read events.
    let mut sub_a = UnixStream::connect(&socket_path).expect("connect sub A");
    sub_a
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set read timeout A");
    sub_a.write_all(sub_line.as_bytes()).expect("write sub A");
    sub_a.flush().expect("flush sub A");
    sub_a
        .shutdown(std::net::Shutdown::Write)
        .expect("SHUT_WR sub A");

    // Subscriber B: half-closes write half (`SHUT_WR`), reads ack, then closes completely.
    let mut sub_b = UnixStream::connect(&socket_path).expect("connect sub B");
    sub_b
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set read timeout B");
    sub_b.write_all(sub_line.as_bytes()).expect("write sub B");
    sub_b.flush().expect("flush sub B");
    sub_b
        .shutdown(std::net::Shutdown::Write)
        .expect("SHUT_WR sub B");

    for _ in 0..10 {
        comp.dispatch();
    }

    let mut reader_a = BufReader::new(sub_a);
    let mut ack_a = String::new();
    assert!(reader_a.read_line(&mut ack_a).expect("read ack A") > 0);
    assert!(leaf_ipc::decode_line::<Response>(&ack_a).unwrap().is_ok());

    let mut reader_b = BufReader::new(sub_b);
    let mut ack_b = String::new();
    assert!(reader_b.read_line(&mut ack_b).expect("read ack B") > 0);
    assert!(leaf_ipc::decode_line::<Response>(&ack_b).unwrap().is_ok());

    assert_eq!(
        comp.state().ipc_server.as_ref().unwrap().subscriber_count(),
        2
    );
    assert_eq!(comp.state().ipc_server.as_ref().unwrap().client_count(), 2);

    // Fully close Subscriber B (triggers EPOLLHUP on the server's Interest::EMPTY fd).
    drop(reader_b);

    // Poll until calloop observes EPOLLHUP and reclaims Subscriber B's slot.
    assert!(
        poll_until(Duration::from_secs(2), Duration::from_millis(5), || {
            comp.dispatch();
            let srv = comp.state().ipc_server.as_ref().unwrap();
            srv.subscriber_count() == 1 && srv.client_count() == 1
        }),
        "fully closed subscriber must be removed on EPOLLHUP (subscribers={}, clients={})",
        comp.state().ipc_server.as_ref().unwrap().subscriber_count(),
        comp.state().ipc_server.as_ref().unwrap().client_count(),
    );

    // Half-closed Subscriber A must still receive broadcast events.
    comp.state_mut()
        .set_keybind_mode("after-hup-cleanup".to_string());
    comp.state_mut().flush_ipc_events();
    comp.dispatch();

    let mut event_line = String::new();
    let n = reader_a
        .read_line(&mut event_line)
        .expect("read mode event on sub A");
    assert!(n > 0);
    let event: IpcEvent = leaf_ipc::decode_line(&event_line).expect("decode mode event");
    assert_eq!(
        event,
        IpcEvent::ModeChanged {
            mode: "after-hup-cleanup".to_string()
        }
    );
}

#[test]
fn e2e_ipc_fire_and_forget_command_processed_before_immediate_close() {
    let socket_path = unique_temp_path("fire-and-forget", "sock");
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.start_ipc(socket_path.clone())
        .expect("start IPC server");
    let _mon = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    // Write a mutating command and immediately close the socket completely (`POLLIN | POLLHUP`)
    // before the server dispatches the connection.
    {
        let mut stream = UnixStream::connect(&socket_path).expect("connect fire-and-forget client");
        let cmd_line = leaf_ipc::encode_line(&Request::Action(ShellAction::Core(
            CoreAction::FocusWorkspace {
                name: "fire-and-forget-ws".to_string(),
            },
        )))
        .unwrap();
        stream
            .write_all(cmd_line.as_bytes())
            .expect("write fire-and-forget command");
        stream.flush().expect("flush fire-and-forget command");
        // Drop `stream` immediately to trigger full close (`EPOLLHUP`) alongside buffered data.
    }

    for _ in 0..10 {
        comp.dispatch();
    }

    assert!(
        comp.state()
            .core
            .workspace_by_name("fire-and-forget-ws")
            .is_some(),
        "fire-and-forget IPC command must be processed even when client closes immediately"
    );
    assert_eq!(
        comp.state().ipc_server.as_ref().unwrap().client_count(),
        0,
        "fire-and-forget client must be cleaned up after processing"
    );
}

#[test]
fn e2e_config_reload_atomic_invalid_keysym_mirror_overrides_and_non_xkb_keyboard() {
    let mut initial = Config::default();
    initial.input.keyboard.xkb_layout = Some("us,de".to_string());
    initial.input.keyboard.repeat_rate = 35;
    initial.input.keyboard.repeat_delay = 250;
    initial.input.keyboard.numlock = false;

    let mut comp = HeadlessCompositor::new(initial);
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    // Switch active XKB layout to index 1 (`de`).
    leaf::input::keybinds::switch_xkb_layout(comp.state_mut(), leaf_ipc::XkbLayoutTarget::Index(1))
        .expect("switch to second XKB layout");
    assert_eq!(
        leaf::input::keybinds::snapshot_inputs(comp.state_mut())
            .keyboard
            .active_layout_index,
        1
    );

    // 1. Invalid keysym in reload must fail BEFORE step 0 (`set_xkb_config`), leaving live
    //    XKB layout and config completely untouched.
    let mut bad_keysym_cfg = comp.state().config.clone();
    bad_keysym_cfg.input.keyboard.xkb_layout = Some("us".to_string());
    bad_keysym_cfg.modes.insert(
        "default".to_string(),
        ModeConfig {
            name: "default".to_string(),
            one_shot: false,
            binds: vec![Keybind {
                chord: KeyChord::parse("Mod4+DefinitelyNotAnXkbKeysym123").unwrap(),
                action: ShellAction::Exit,
                allow_when_locked: false,
                allow_when_inhibited: false,
                repeat: false,
            }],
        },
    );
    let err = config_reload::apply_config(comp.state_mut(), bad_keysym_cfg)
        .expect_err("invalid keysym must fail apply_config atomically");
    assert!(
        err.contains("unknown keysym"),
        "expected unknown keysym error, got: {err}"
    );
    assert_eq!(
        comp.state().config.input.keyboard.xkb_layout.as_deref(),
        Some("us,de"),
        "failed keysym reload must not mutate state.config"
    );
    let snap_after_fail = leaf::input::keybinds::snapshot_inputs(comp.state_mut());
    assert_eq!(
        snap_after_fail.keyboard.layouts.len(),
        2,
        "failed keysym reload must not have mutated live XKB keymap"
    );
    assert_eq!(
        snap_after_fail.keyboard.active_layout_index, 1,
        "failed keysym reload must preserve active XKB layout index"
    );

    // 2. Non-XKB keyboard edit (repeat_rate/repeat_delay only) must NOT call
    //    `set_xkb_config` (preserving active XKB layout index 1) and must clear
    //    `output_mirror_overrides` + set `output_config_dirty`.
    comp.state_mut()
        .output_mirror_overrides
        .insert("HDMI-A-1".to_string(), Some("DP-1".to_string()));
    comp.state_mut().output_config_dirty = false;

    let mut repeat_only_cfg = comp.state().config.clone();
    repeat_only_cfg.input.keyboard.repeat_rate = 50;
    repeat_only_cfg.input.keyboard.repeat_delay = 200;

    config_reload::apply_config(comp.state_mut(), repeat_only_cfg)
        .expect("repeat-only keyboard reload should succeed");

    assert!(
        comp.state().output_mirror_overrides.is_empty(),
        "reload must clear runtime output_mirror_overrides"
    );
    assert!(
        comp.state().output_config_dirty,
        "reload must mark output_config_dirty"
    );
    assert_eq!(
        leaf::input::keybinds::snapshot_inputs(comp.state_mut())
            .keyboard
            .active_layout_index,
        1,
        "repeat-only reload must not reset live XKB layout group"
    );

    // 3. Numlock-only reload applies numlock without calling `set_xkb_config`.
    let mut numlock_cfg = comp.state().config.clone();
    numlock_cfg.input.keyboard.numlock = true;
    config_reload::apply_config(comp.state_mut(), numlock_cfg)
        .expect("numlock-only keyboard reload should succeed");
    assert!(
        comp.state()
            .seat
            .get_keyboard()
            .unwrap()
            .modifier_state()
            .num_lock,
        "numlock change must be applied on reload"
    );
}

#[test]
fn environment_block_propagates_and_unsets_while_preserving_compositor_vars() {
    let out_path = unique_temp_path("env-propagate", "txt");
    let _ = fs::remove_file(&out_path);

    let cfg = leaf_config::parse_and_validate(
        "<test>",
        r#"
        environment {
            LEAF_TEST_CUSTOM "hello_leaf"
            HOME #null
            WAYLAND_DISPLAY "bogus-override"
            LEAF_SOCKET #null
            XDG_ACTIVATION_TOKEN "bogus-token"
        }
        "#,
    )
    .expect("environment config should parse");

    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));
    comp.state_mut().wayland_display = Some("wayland-test-99".to_string());
    comp.state_mut().leaf_socket = Some("/tmp/leaf-test-99.sock".to_string());

    let script = format!(
        "printf 'CUSTOM=%s\\nHOME=%s\\nWAYLAND=%s\\nSOCKET=%s\\nTOKEN=%s\\n' \
         \"${{LEAF_TEST_CUSTOM:-<unset>}}\" \
         \"${{HOME:-<unset>}}\" \
         \"${{WAYLAND_DISPLAY:-<unset>}}\" \
         \"${{LEAF_SOCKET:-<unset>}}\" \
         \"${{XDG_ACTIVATION_TOKEN:-<unset>}}\" > '{0}.tmp' && mv '{0}.tmp' '{0}'",
        out_path.display()
    );
    let argv = vec!["sh".to_string(), "-c".to_string(), script];
    leaf::input::spawn_command_in_dir(comp.state_mut(), &argv, None)
        .expect("spawn_command_in_dir should succeed");

    let deadline = Instant::now() + Duration::from_secs(3);
    while !out_path.exists() && Instant::now() < deadline {
        comp.dispatch();
        thread::sleep(Duration::from_millis(10));
    }
    let contents = fs::read_to_string(&out_path).expect("child should write env dump");
    let _ = fs::remove_file(&out_path);

    assert!(
        contents.contains("CUSTOM=hello_leaf\n"),
        "expected custom env var, got:\n{contents}"
    );
    assert!(
        contents.contains("HOME=<unset>\n"),
        "expected HOME to be unset by #null, got:\n{contents}"
    );
    assert!(
        contents.contains("WAYLAND=wayland-test-99\n"),
        "WAYLAND_DISPLAY must remain authoritative, got:\n{contents}"
    );
    assert!(
        contents.contains("SOCKET=/tmp/leaf-test-99.sock\n"),
        "LEAF_SOCKET must remain authoritative, got:\n{contents}"
    );
    assert!(
        !contents.contains("TOKEN=bogus-token\n") && !contents.contains("TOKEN=<unset>\n"),
        "XDG_ACTIVATION_TOKEN must remain compositor-minted and authoritative, got:\n{contents}"
    );
}

#[test]
fn spawn_on_reload_runs_on_startup_and_valid_reload_only() {
    let config_path = unique_temp_path("spawn-on-reload", "kdl");
    let counter_path = unique_temp_path("spawn-on-reload-count", "txt");
    let _ = fs::remove_file(&counter_path);

    let make_valid_kdl = |tag: &str| {
        format!(
            r#"
            spawn-on-reload "sh" "-c" "echo {tag} >> '{}'"
            "#,
            counter_path.display()
        )
    };

    fs::write(&config_path, make_valid_kdl("initial")).expect("write initial config");
    let cfg = leaf_config::load_from_path(&config_path).expect("load initial config");
    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));
    comp.state_mut().config_source = Some(ConfigSource::Explicit(config_path.clone()));

    let wait_for_lines = |comp: &mut HeadlessCompositor, expected: usize| -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            comp.dispatch();
            if let Ok(text) = fs::read_to_string(&counter_path) {
                let lines: Vec<String> = text.lines().map(str::to_string).collect();
                if lines.len() >= expected {
                    return lines;
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        fs::read_to_string(&counter_path)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    };

    // 1. Startup runs `spawn-on-reload`.
    config_reload::run_startup_commands(comp.state_mut());
    assert_eq!(wait_for_lines(&mut comp, 1), vec!["initial"]);

    // 2. Valid reload runs updated `spawn-on-reload`.
    fs::write(&config_path, make_valid_kdl("reloaded")).expect("write reloaded config");
    config_reload::reload_config(comp.state_mut()).expect("valid reload should succeed");
    assert_eq!(wait_for_lines(&mut comp, 2), vec!["initial", "reloaded"]);

    // 3. Invalid reload fails atomically and must NOT run `spawn-on-reload`.
    fs::write(
        &config_path,
        format!(
            r#"
            general {{ inner-gap -5 }}
            spawn-on-reload "sh" "-c" "echo should-not-run >> '{}'"
            "#,
            counter_path.display()
        ),
    )
    .expect("write invalid config");
    config_reload::reload_config(comp.state_mut()).expect_err("invalid reload must fail");
    thread::sleep(Duration::from_millis(100));
    comp.dispatch();
    let final_lines: Vec<String> = fs::read_to_string(&counter_path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        final_lines,
        vec!["initial", "reloaded"],
        "invalid reload must never execute spawn-on-reload"
    );

    let _ = fs::remove_file(&config_path);
    let _ = fs::remove_file(&counter_path);
}

#[test]
fn xwayland_disabled_skips_startup_and_does_not_fabricate_display() {
    let cfg = leaf_config::parse_and_validate(
        "<test>",
        r#"
        xwayland {
            enabled #false
        }
        "#,
    )
    .expect("xwayland disabled config should parse");

    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    let err = comp
        .state_mut()
        .start_xwayland()
        .expect_err("start_xwayland must refuse when xwayland.enabled is false");
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(
        comp.state().xwayland_status,
        leaf::handlers::xwayland::XWaylandStatus::Stopped
    );
    assert_eq!(comp.state().xwayland_display, None);
    assert!(!comp.state().xwayland_enabled);
}

#[test]
fn e2e_ipc_action_changed_and_spawn_session_lock_enforcement() {
    let socket_path = unique_temp_path("ipc-changed-spawn", "sock");
    let out_file = unique_temp_path("ipc-spawn-out", "txt");
    let _ = fs::remove_file(&out_file);

    let cfg = leaf_config::parse_and_validate(
        "<test>",
        r#"
        environment {
            LEAF_SPAWN_IPC_TEST "from-session-env"
        }
        "#,
    )
    .expect("parse config with environment block");

    let mut comp = HeadlessCompositor::new(cfg);
    comp.state_mut().wayland_display = Some("wayland-ipc-spawn-test".to_string());
    comp.start_ipc(socket_path.clone())
        .expect("start IPC server");
    let _mon = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    // 1. AddOneShotRule (0 effects, mutates state) -> {"ok": true, "changed": true}
    let add_rule_resp = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::Core(CoreAction::AddOneShotRule {
            rule: leaf_core::WindowRule {
                matcher: leaf_core::RuleMatcher {
                    app_id: Some("^test-app$".to_string()),
                    ..leaf_core::RuleMatcher::default()
                },
                action: leaf_core::RuleAction {
                    floating: Some(true),
                    ..leaf_core::RuleAction::default()
                },
                one_shot: true,
            },
        })),
    );
    assert_eq!(add_rule_resp, Response::ok_action(true));

    // 2. ClearOneShotRules when non-empty -> changed: true; when empty -> changed: false
    let clear_nonempty = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::Core(CoreAction::ClearOneShotRules)),
    );
    assert_eq!(clear_nonempty, Response::ok_action(true));

    let clear_empty = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::Core(CoreAction::ClearOneShotRules)),
    );
    assert_eq!(clear_empty, Response::ok_action(false));

    // 3. Non-fatal boundary no-ops: FocusUrgent with none urgent, Focus at edge, EnterMode default
    let focus_urgent_noop = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::Core(CoreAction::FocusUrgent)),
    );
    assert_eq!(focus_urgent_noop, Response::ok_action(false));

    let focus_edge_noop = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::Core(CoreAction::Focus {
            direction: leaf_core::FocusDirection::West,
        })),
    );
    assert_eq!(focus_edge_noop, Response::ok_action(false));

    let mode_noop = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::EnterMode {
            name: "default".to_string(),
        }),
    );
    assert_eq!(mode_noop, Response::ok_action(false));

    // 4. Mutating workspace switch -> changed: true, then repeating same workspace -> changed: false
    let ws_switch = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::Core(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })),
    );
    assert_eq!(ws_switch, Response::ok_action(true));

    let ws_same = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::Core(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })),
    );
    assert_eq!(ws_same, Response::ok_action(false));

    // 5. Query responses omit `changed`.
    let query_resp = ipc_request(&mut comp, &socket_path, &Request::Query(Query::Focused));
    assert!(query_resp.is_ok());
    assert_eq!(query_resp.changed, None);

    // 6. ShellAction::Spawn over IPC executes child with session environment and returns changed: true.
    let spawn_resp = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::Spawn {
            argv: vec![
                "sh".to_string(),
                "-c".to_string(),
                format!(
                    "printf '%s|%s|%s|%s' \"$LEAF_SPAWN_IPC_TEST\" \"$WAYLAND_DISPLAY\" \"$LEAF_SOCKET\" \"$XDG_ACTIVATION_TOKEN\" > '{0}.tmp' && mv '{0}.tmp' '{0}'",
                    out_file.display()
                ),
            ],
        }),
    );
    assert_eq!(spawn_resp, Response::ok_action(true));

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if fs::metadata(&out_file).is_ok_and(|m| m.len() > 0) {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let captured = fs::read_to_string(&out_file).expect("spawned IPC child should write env file");
    let parts: Vec<&str> = captured.split('|').collect();
    assert_eq!(parts.len(), 4, "unexpected captured output: {captured:?}");
    assert_eq!(parts[0], "from-session-env");
    assert_eq!(parts[1], "wayland-ipc-spawn-test");
    assert_eq!(parts[2], socket_path.to_string_lossy());
    assert!(!parts[3].is_empty(), "XDG_ACTIVATION_TOKEN must be set");

    // 7. While session-locked, ShellAction::Spawn is rejected with ok: false and changed: None.
    comp.state_mut().session_lock = leaf::SessionLockState::LockedClientDied;
    let locked_resp = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::Spawn {
            argv: vec!["true".to_string()],
        }),
    );
    assert!(!locked_resp.is_ok());
    assert_eq!(locked_resp.changed, None);
    assert!(
        locked_resp
            .error
            .as_deref()
            .is_some_and(|e| e.contains("locked")),
        "expected session-lock error, got: {locked_resp:?}"
    );

    let _ = fs::remove_file(&out_file);
}

#[test]
fn floating_committed_size_snaps_border_flush_without_configure_loop() {
    let mut cfg = Config::default();
    cfg.theme.border_width = 2;
    let mut comp = HeadlessCompositor::new(cfg);
    let mid = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    // One-shot floating rule requesting an 800x500 outer frame (796x496 content with 2px border).
    comp.state_mut()
        .apply_core_action(CoreAction::AddOneShotRule {
            rule: WindowRule {
                matcher: RuleMatcher {
                    app_id: Some("foot".into()),
                    ..Default::default()
                },
                action: RuleAction {
                    floating: Some(true),
                    floating_rect: Some(leaf_core::Rect::new(100, 100, 800, 500)),
                    ..Default::default()
                },
                one_shot: true,
            },
        })
        .expect("add one-shot floating rule");

    let mut client = TestClient::connect(&mut comp);
    let qh = client.queue.handle();
    let compositor = client.data.compositor.clone().expect("wl_compositor");
    let wm_base = client.data.wm_base.clone().expect("xdg_wm_base");
    let shm = client.data.shm.clone().expect("wl_shm");

    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_app_id("foot".into());
    toplevel.set_title("foot-float".into());
    surface.commit();
    client.roundtrip(&mut comp);

    let initial_cfg = client
        .data
        .configures
        .last()
        .cloned()
        .expect("initial configure must arrive");
    assert_eq!((initial_cfg.width, initial_cfg.height), (796, 496));
    let configures_before_commit = client.data.configures.len();

    // Simulate a terminal rounding down to character-cell boundaries (792x494) on first buffer commit.
    let (_pool1, buf1) = common::create_shm_buffer(&shm, &qh, 792, 494);
    xdg_surface.set_window_geometry(0, 0, 792, 494);
    surface.attach(Some(&buf1), 0, 0);
    surface.damage_buffer(0, 0, 792, 494);
    surface.commit();
    client.roundtrip(&mut comp);

    // Border/frame must snap flush to 796x498 (792x494 + 2px border) immediately on map,
    // and the Stage 2 `activated=true` configure must carry the client's snapped 792x494 size.
    let activated_cfg = client
        .data
        .configures
        .last()
        .cloned()
        .expect("activated configure must arrive");
    assert_eq!((activated_cfg.width, activated_cfg.height), (792, 494));
    let configures_after_map = client.data.configures.len();
    assert_eq!(configures_after_map, configures_before_commit + 1);
    let layout = compute_layout(&comp.state().core, mid).expect("layout");
    assert_eq!(layout.floating.len(), 1);
    let fl = &layout.floating[0];
    assert_eq!((fl.frame_rect.width, fl.frame_rect.height), (796, 498));
    assert_eq!((fl.content_rect.width, fl.content_rect.height), (792, 494));

    // A subsequent client-initiated resize (e.g. font size change) snaps flush with zero configures.
    let (_pool2, buf2) = common::create_shm_buffer(&shm, &qh, 640, 400);
    xdg_surface.set_window_geometry(0, 0, 640, 400);
    surface.attach(Some(&buf2), 0, 0);
    surface.damage_buffer(0, 0, 640, 400);
    surface.commit();
    client.roundtrip(&mut comp);

    let layout2 = compute_layout(&comp.state().core, mid).expect("layout2");
    let fl2 = &layout2.floating[0];
    assert_eq!((fl2.frame_rect.width, fl2.frame_rect.height), (644, 404));
    assert_eq!(
        (fl2.content_rect.width, fl2.content_rect.height),
        (640, 400)
    );
    assert_eq!(
        client.data.configures.len(),
        configures_after_map,
        "syncing committed floating size must not trigger a configure loop"
    );

    toplevel.destroy();
    xdg_surface.destroy();
    surface.destroy();
}

#[test]
fn e2e_output_device_edid_ipc_and_reload() {
    use leaf_config::parse_and_validate;
    use leaf_core::{CoreAction, MonitorTarget};
    use smithay::output::{PhysicalProperties, Subpixel};
    use smithay::utils::Transform;

    let socket_path = unique_temp_path("output-device-ipc", "sock");
    let cfg = parse_and_validate(
        "test.kdl",
        r#"
        output-device "desk-oled" {
            match make="GSM" model="LG TV SSCR2" serial="0x01010101"
            scale 1.0
            vrr "on-demand"
        }
        output-port "eDP-1" {
            scale 1.5
        }
        workspace "1" output="eDP-1"
        workspace "2" output="desk-oled"
        "#,
    )
    .expect("valid config");

    let mut comp = HeadlessCompositor::new(cfg);
    comp.start_ipc(socket_path.clone())
        .expect("start IPC server");

    let _edp = comp.add_output("eDP-1", (2256, 1504), 1.5, (0, 0));
    let _oled = comp.state_mut().add_output(
        "DP-3".to_string(),
        (3840, 2160),
        120_000,
        1.0,
        (1504, 0),
        Transform::Normal,
        PhysicalProperties {
            size: (930, 520).into(),
            subpixel: Subpixel::Unknown,
            make: "GSM".to_string(),
            model: "LG TV SSCR2".to_string(),
            serial_number: "0x01010101".to_string(),
        },
    );

    // Query::Monitors surfaces device_name + EDID make/model/serial and honors workspace affinity.
    let q = ipc_request(&mut comp, &socket_path, &Request::Query(Query::Monitors));
    let Some(ResponseData::Monitors(monitors)) = q.data else {
        panic!("expected ResponseData::Monitors");
    };
    assert_eq!(monitors.len(), 2);
    let oled_snap = monitors
        .iter()
        .find(|m| m.output_name == "DP-3")
        .expect("DP-3 snapshot");
    assert_eq!(oled_snap.device_name.as_deref(), Some("desk-oled"));
    assert_eq!(oled_snap.make.as_deref(), Some("GSM"));
    assert_eq!(oled_snap.model.as_deref(), Some("LG TV SSCR2"));
    assert_eq!(oled_snap.serial.as_deref(), Some("0x01010101"));
    assert_eq!(oled_snap.active_workspace_name, "2");

    // FocusMonitor and OutputMirror resolve by device name.
    let focus_resp = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::Core(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("desk-oled".to_string()),
        })),
    );
    assert!(focus_resp.is_ok());
    assert_eq!(comp.state().core.focused_monitor, Some(oled_snap.id));

    let mirror_resp = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::OutputMirror {
            output: "HDMI-A-1".to_string(),
            source: Some("desk-oled".to_string()),
        }),
    );
    assert!(mirror_resp.is_ok());
    let q_mirrored = ipc_request(&mut comp, &socket_path, &Request::Query(Query::Monitors));
    let Some(ResponseData::Monitors(monitors_mirrored)) = q_mirrored.data else {
        panic!("expected ResponseData::Monitors");
    };
    let oled_mirrored = monitors_mirrored
        .iter()
        .find(|m| m.output_name == "DP-3")
        .expect("DP-3 snapshot");
    assert_eq!(oled_mirrored.mirrors, vec!["HDMI-A-1".to_string()]);

    // Live config reload updates Monitor.device_name on connected outputs.
    let reloaded = parse_and_validate(
        "reloaded.kdl",
        r#"
        output-device "living-room-tv" {
            match make="GSM" model="LG TV SSCR2"
            scale 1.0
        }
        "#,
    )
    .expect("valid reloaded config");
    leaf::config_reload::apply_config(comp.state_mut(), reloaded).expect("reload should succeed");
    let q_reloaded = ipc_request(&mut comp, &socket_path, &Request::Query(Query::Monitors));
    let Some(ResponseData::Monitors(monitors_reloaded)) = q_reloaded.data else {
        panic!("expected ResponseData::Monitors");
    };
    let tv_snap = monitors_reloaded
        .iter()
        .find(|m| m.output_name == "DP-3")
        .expect("DP-3 snapshot after reload");
    assert_eq!(tv_snap.device_name.as_deref(), Some("living-room-tv"));

    // Regression: device-name override followed by connector-name override (and wlr clear)
    // must never leave a stale device-name alias shadowing the connector override.
    // 1. Seed a disconnected device-name override, then override by connector name.
    comp.state_mut()
        .output_enabled_overrides
        .insert("living-room-tv".to_string(), false);
    let enable_by_port = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::OutputEnable {
            name: "DP-3".to_string(),
        }),
    );
    assert!(enable_by_port.is_ok());
    assert!(
        !comp
            .state()
            .output_enabled_overrides
            .contains_key("living-room-tv"),
        "connector enable must clear stale device-name alias"
    );
    assert_eq!(
        comp.state().output_enabled_overrides.get("DP-3"),
        Some(&true)
    );

    // 2. Disable by device name -> resolves to connector key, and wlr clear removes it cleanly.
    let disable_by_dev = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::OutputDisable {
            name: "living-room-tv".to_string(),
        }),
    );
    assert!(disable_by_dev.is_ok());
    assert_eq!(
        comp.state().output_enabled_overrides.get("DP-3"),
        Some(&false)
    );
    assert!(
        !comp
            .state()
            .output_enabled_overrides
            .contains_key("living-room-tv")
    );
    // Toggle by device name while disabled -> enables DP-3; toggle by connector -> disables DP-3.
    let toggle_on = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::OutputToggle {
            name: "living-room-tv".to_string(),
        }),
    );
    assert!(toggle_on.is_ok());
    assert_eq!(
        comp.state().output_enabled_overrides.get("DP-3"),
        Some(&true)
    );
    let toggle_off = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::OutputToggle {
            name: "DP-3".to_string(),
        }),
    );
    assert!(toggle_off.is_ok());
    assert_eq!(
        comp.state().output_enabled_overrides.get("DP-3"),
        Some(&false)
    );
    // Also verify clear_output_enabled_override clears both connector and any offline device alias.
    comp.state_mut()
        .output_enabled_overrides
        .insert("living-room-tv".to_string(), false);
    comp.state_mut().clear_output_enabled_override("DP-3");
    assert!(!comp.state().output_enabled_overrides.contains_key("DP-3"));
    assert!(
        !comp
            .state()
            .output_enabled_overrides
            .contains_key("living-room-tv")
    );

    // 3. Disconnected mirror override under device name is cleared when disabling mirror by port.
    comp.state_mut()
        .output_mirror_overrides
        .insert("living-room-tv".to_string(), Some("eDP-1".to_string()));
    let mirror_off_by_port = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::OutputMirror {
            output: "DP-3".to_string(),
            source: None,
        }),
    );
    assert!(mirror_off_by_port.is_ok());
    assert!(
        !comp
            .state()
            .output_mirror_overrides
            .contains_key("living-room-tv"),
        "connector mirror-off must clear stale device-name alias"
    );
    assert_eq!(
        comp.state().output_mirror_overrides.get("DP-3"),
        Some(&None)
    );
}
