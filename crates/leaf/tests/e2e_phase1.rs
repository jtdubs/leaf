//! Full Phase 1 end-to-end integration tests combining real `wayland-client` connections,
//! Unix domain socket NDJSON IPC requests & subscriptions, synthetic input, multi-output
//! hotplug, slow-subscriber eviction, session-lock IPC gating, startup commands, and atomic
//! config reload.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::mem;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use std::{env, process, thread};

use leaf::HeadlessCompositor;
use leaf::config_reload;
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
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

static UNIQUE_COUNTER: AtomicU64 = AtomicU64::new(0);

// XKB keycodes (evdev + 8) for standard US QWERTY layout.
const KEY_P: u32 = 25 + 8;
const KEY_LEFTMETA: u32 = 125 + 8;

fn unique_temp_path(prefix: &str, ext: &str) -> PathBuf {
    let n = UNIQUE_COUNTER.fetch_add(1, Ordering::Relaxed);
    env::temp_dir().join(format!("leaf-e2e-{prefix}-{}-{n}.{ext}", process::id()))
}

fn ts(ms: u32) -> InputTime {
    InputTime::from_millis(ms)
}

#[derive(Debug, Clone, Default)]
struct ToplevelConfigure {
    width: i32,
    height: i32,
    states: Vec<xdg_toplevel::State>,
}

#[derive(Default)]
struct E2eClientData {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    wm_base: Option<XdgWmBase>,
    pending_width: i32,
    pending_height: i32,
    pending_states: Vec<xdg_toplevel::State>,
    configures: Vec<ToplevelConfigure>,
}

impl Dispatch<WlRegistry, ()> for E2eClientData {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_seat" => {
                    state.seat = Some(registry.bind(name, version.min(9), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for E2eClientData {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
            && caps.contains(wl_seat::Capability::Keyboard)
            && state.keyboard.is_none()
        {
            state.keyboard = Some(seat.get_keyboard(qh, ()));
        }
    }
}

impl Dispatch<WlKeyboard, ()> for E2eClientData {
    fn event(
        _: &mut Self,
        _: &WlKeyboard,
        _: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgWmBase, ()> for E2eClientData {
    fn event(
        _: &mut Self,
        wm_base: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for E2eClientData {
    fn event(
        state: &mut Self,
        xdg_surface: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.configures.push(ToplevelConfigure {
                width: state.pending_width,
                height: state.pending_height,
                states: mem::take(&mut state.pending_states),
            });
            xdg_surface.ack_configure(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for E2eClientData {
    fn event(
        state: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure {
            width,
            height,
            states,
        } = event
        {
            state.pending_width = width;
            state.pending_height = height;
            state.pending_states = states
                .as_chunks::<4>()
                .0
                .iter()
                .filter_map(|&c| xdg_toplevel::State::try_from(u32::from_ne_bytes(c)).ok())
                .collect();
        }
    }
}

delegate_noop!(E2eClientData: ignore WlCompositor);
delegate_noop!(E2eClientData: ignore WlSurface);
delegate_noop!(E2eClientData: ignore WlShm);
delegate_noop!(E2eClientData: ignore WlShmPool);
delegate_noop!(E2eClientData: ignore WlBuffer);

struct TestClient {
    conn: Connection,
    queue: EventQueue<E2eClientData>,
    data: E2eClientData,
}

struct MappedWindow {
    _surface: WlSurface,
    _xdg_surface: XdgSurface,
    _toplevel: XdgToplevel,
    _pool: WlShmPool,
    _buffer: WlBuffer,
}

impl TestClient {
    fn connect(comp: &mut HeadlessCompositor) -> Self {
        let stream = comp.connect_client().expect("connect headless client");
        let conn = Connection::from_socket(stream).expect("Connection::from_socket");
        let queue = conn.new_event_queue::<E2eClientData>();
        let qh = queue.handle();
        let display = conn.display();
        let _registry = display.get_registry(&qh, ());
        let mut client = Self {
            conn,
            queue,
            data: E2eClientData::default(),
        };
        client.roundtrip(comp);
        client.roundtrip(comp);
        client
    }

    fn roundtrip(&mut self, comp: &mut HeadlessCompositor) {
        let _ = self.conn.flush();
        comp.dispatch();
        let _ = self.queue.dispatch_pending(&mut self.data);
        if let Some(guard) = self.conn.prepare_read() {
            let _ = guard.read();
        }
        let _ = self.queue.dispatch_pending(&mut self.data);
        let _ = self.conn.flush();
        comp.dispatch();
    }

    fn spawn_mapped_window(
        &mut self,
        comp: &mut HeadlessCompositor,
        app_id: &str,
        title: &str,
    ) -> MappedWindow {
        let qh = self.queue.handle();
        let compositor = self.data.compositor.as_ref().expect("wl_compositor");
        let wm_base = self.data.wm_base.as_ref().expect("xdg_wm_base");
        let shm = self.data.shm.clone().expect("wl_shm");

        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.to_string());
        toplevel.set_title(title.to_string());
        surface.commit();

        self.roundtrip(comp);

        let cfg = self
            .data
            .configures
            .last()
            .cloned()
            .expect("initial configure must be sent before buffer commit");
        let w = cfg.width.max(1);
        let h = cfg.height.max(1);

        let stride = w * 4;
        let size = (stride * h) as usize;
        let path = unique_temp_path("shm", "bin");
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .expect("create shm file");
        file.write_all(&vec![0xFFu8; size]).expect("write shm");
        let _ = fs::remove_file(&path);

        let pool = shm.create_pool(file.as_fd(), size as i32, &qh, ());
        let buffer = pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, &qh, ());

        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        self.roundtrip(comp);

        MappedWindow {
            _surface: surface,
            _xdg_surface: xdg_surface,
            _toplevel: toplevel,
            _pool: pool,
            _buffer: buffer,
        }
    }
}

/// Send one NDJSON IPC request over the Unix socket while pumping `comp.dispatch()` in-process.
fn ipc_request(comp: &mut HeadlessCompositor, socket_path: &Path, req: &Request) -> Response {
    let mut stream = UnixStream::connect(socket_path).expect("connect IPC socket");
    stream.set_nonblocking(true).expect("set_nonblocking");
    let encoded = leaf_ipc::encode_line(req).expect("encode request");
    stream
        .write_all(encoded.as_bytes())
        .expect("write IPC request");

    let mut raw = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        comp.dispatch();
        let mut buf = [0u8; 4096];
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.contains(&b'\n') {
                    break;
                }
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(err) => panic!("IPC read error: {err}"),
        }
    }

    let line = String::from_utf8(raw).expect("valid UTF-8 IPC response");
    leaf_ipc::decode_line::<Response>(&line).expect("decode IPC response")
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
fn e2e_tile_preselect_split_swap_ipc_hotplug_and_atomic_reload() {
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
    });

    let config_path = unique_temp_path("config", "kdl");
    let socket_path = unique_temp_path("ipc", "sock");
    let startup_sentinel = unique_temp_path("startup-sentinel", "txt");

    let mut comp = HeadlessCompositor::new(cfg);
    comp.state_mut().config_path = Some(config_path.clone());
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

    // 2. Preselect south via IPC, then map Window 2 -> vertical split!
    let resp = ipc_request(
        &mut comp,
        &socket_path,
        &Request::Action(ShellAction::Core(CoreAction::Preselect {
            direction: Direction::South,
            ratio: Some(0.4),
            target: None,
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
    assert!(max_y > min_y, "preselect south must produce vertical split");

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
    assert_eq!(comp.state().core.static_rules.len(), 1);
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

    // Verify BSP tree node still valid.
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
            "printf '%s|%s' \"$WAYLAND_DISPLAY\" \"$LEAF_SOCKET\" > {}",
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
    comp.state_mut().config_path = Some(cfg_path.clone());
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
        comp.state().core.one_shot_rules.is_empty(),
        "rejected rule must not be inserted into one_shot_rules"
    );

    let _ = fs::remove_file(&cfg_path);
}
