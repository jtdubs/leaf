//! Headless `wayland-client` + IPC integration tests for `LayoutSave` and `LayoutRestore`.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use std::{env, mem, process, thread};

use leaf::HeadlessCompositor;
use leaf_config::Config;
use leaf_core::{
    CoreAction, Direction, LeafContent, MonitorId, NodeSelector, Rect, TreeNodeTemplate,
    compute_layout,
};
use leaf_ipc::{Request, Response, ResponseData};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

static UNIQUE_COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_temp_path(prefix: &str, ext: &str) -> PathBuf {
    let n = UNIQUE_COUNTER.fetch_add(1, Ordering::Relaxed);
    env::temp_dir().join(format!(
        "leaf-layout-test-{prefix}-{}-{n}.{ext}",
        process::id()
    ))
}

#[derive(Debug, Clone, Default)]
struct ToplevelConfigure {
    width: i32,
    height: i32,
}

#[derive(Default)]
struct ClientData {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    pending_width: i32,
    pending_height: i32,
    configures: Vec<ToplevelConfigure>,
}

impl Dispatch<WlRegistry, ()> for ClientData {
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
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<XdgWmBase, ()> for ClientData {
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

impl Dispatch<XdgSurface, ()> for ClientData {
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
                width: mem::take(&mut state.pending_width),
                height: mem::take(&mut state.pending_height),
            });
            xdg_surface.ack_configure(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            state.pending_width = width;
            state.pending_height = height;
        }
    }
}

delegate_noop!(ClientData: ignore WlCompositor);
delegate_noop!(ClientData: ignore WlSurface);
delegate_noop!(ClientData: ignore WlShm);
delegate_noop!(ClientData: ignore WlShmPool);
delegate_noop!(ClientData: ignore WlBuffer);

struct TestClient {
    conn: Connection,
    queue: EventQueue<ClientData>,
    data: ClientData,
}

struct MappedWindow {
    surface: WlSurface,
    xdg_surface: XdgSurface,
    toplevel: XdgToplevel,
    pool: WlShmPool,
    buffer: WlBuffer,
}

impl MappedWindow {
    fn destroy(self) {
        self.toplevel.destroy();
        self.xdg_surface.destroy();
        self.surface.destroy();
        self.buffer.destroy();
        self.pool.destroy();
    }
}

impl TestClient {
    fn connect(comp: &mut HeadlessCompositor) -> Self {
        let stream = comp.connect_client().expect("connect headless client");
        let conn = Connection::from_socket(stream).expect("Connection::from_socket");
        let queue = conn.new_event_queue::<ClientData>();
        let qh = queue.handle();
        let display = conn.display();
        let _registry = display.get_registry(&qh, ());
        let mut client = Self {
            conn,
            queue,
            data: ClientData::default(),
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
            surface,
            xdg_surface,
            toplevel,
            pool,
            buffer,
        }
    }
}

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

fn window_rects_by_app_id(
    comp: &HeadlessCompositor,
    monitor_id: MonitorId,
) -> HashMap<String, Rect> {
    let layout = compute_layout(&comp.state().core, monitor_id).expect("monitor layout");
    let mut rects = HashMap::new();
    for leaf in &layout.leaves {
        if let LeafContent::Window(wid) = leaf.content
            && let Some(app_id) = comp.state().core.windows[wid].meta.app_id.clone()
        {
            rects.insert(app_id, leaf.content_rect);
        }
    }
    for fl in &layout.floating {
        if let Some(app_id) = comp.state().core.windows[fl.window_id].meta.app_id.clone() {
            rects.insert(app_id, fl.content_rect);
        }
    }
    rects
}

#[test]
fn headless_wayland_layout_save_restore_roundtrip() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let monitor_id = comp
        .state_mut()
        .add_output("DP-1".into(), (1920, 1080), 1.0, (0, 0));
    let sock_path = unique_temp_path("ipc", "sock");
    comp.state_mut()
        .start_ipc(sock_path.clone())
        .expect("start IPC");

    // 1. Connect 3 tiled clients + 1 floating client in a nested N-ary layout:
    //    Horizontal(editor | Vertical(browser [0.35] / terminal [0.65])) + floating mixer.
    let mut c1 = TestClient::connect(&mut comp);
    let w_editor = c1.spawn_mapped_window(&mut comp, "editor", "main.rs");

    let mut c2 = TestClient::connect(&mut comp);
    let w_browser = c2.spawn_mapped_window(&mut comp, "browser", "Docs");

    comp.state_mut()
        .apply_core_action(CoreAction::Preselect {
            direction: Direction::South,
            ratio: Some(0.35),
            target: None,
        })
        .expect("preselect south");

    let mut c3 = TestClient::connect(&mut comp);
    let w_terminal = c3.spawn_mapped_window(&mut comp, "terminal", "zsh");

    let mut c4 = TestClient::connect(&mut comp);
    let w_mixer = c4.spawn_mapped_window(&mut comp, "mixer", "Audio");
    let mixer_wid = comp
        .state()
        .core
        .windows
        .iter()
        .find_map(|(id, w)| (w.meta.app_id.as_deref() == Some("mixer")).then_some(id))
        .expect("mixer window");
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFloating {
            target: Some(NodeSelector::Window(mixer_wid)),
        })
        .expect("float mixer");
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: mixer_wid,
            rect: Rect::new(200, 150, 500, 360),
        })
        .expect("set mixer rect");

    let original_rects = window_rects_by_app_id(&comp, monitor_id);
    assert_eq!(original_rects.len(), 4);

    // 2. Save layout via IPC with `--with-apps`.
    let save_resp = ipc_request(
        &mut comp,
        &sock_path,
        &Request::LayoutSave {
            workspace: None,
            all: false,
            with_apps: true,
        },
    );
    assert!(save_resp.is_ok(), "save failed: {:?}", save_resp.error);
    let Some(ResponseData::Layout(template)) = save_resp.data else {
        panic!("expected ResponseData::Layout");
    };
    assert_eq!(template.workspaces.len(), 1);
    assert_eq!(template.workspaces[0].floating.len(), 1);
    // Verify `/proc/<pid>` enrichment populated spawn & cwd on the test process.
    assert!(template.workspaces[0].floating[0].spawn.is_some());
    assert!(template.workspaces[0].floating[0].cwd.is_some());
    assert!(matches!(
        template.workspaces[0].root,
        Some(TreeNodeTemplate::Split { .. })
    ));

    // 3. Restoring onto a non-empty workspace without `replace: true` must fail.
    let reject_resp = ipc_request(
        &mut comp,
        &sock_path,
        &Request::LayoutRestore {
            template: template.clone(),
            workspace: None,
            spawn: false,
            replace: false,
        },
    );
    assert!(!reject_resp.is_ok());

    // 4. Close all 4 original windows.
    w_editor.destroy();
    c1.roundtrip(&mut comp);
    w_browser.destroy();
    c2.roundtrip(&mut comp);
    w_terminal.destroy();
    c3.roundtrip(&mut comp);
    w_mixer.destroy();
    c4.roundtrip(&mut comp);
    assert!(comp.state().core.windows.is_empty());

    // 5. Restore layout via IPC.
    let restore_resp = ipc_request(
        &mut comp,
        &sock_path,
        &Request::LayoutRestore {
            template,
            workspace: None,
            spawn: false,
            replace: false,
        },
    );
    assert!(
        restore_resp.is_ok(),
        "restore failed: {:?}",
        restore_resp.error
    );
    assert!(comp.state().core.check_invariants().is_ok());

    // 6. Connect fresh clients in a *different* order than originally spawned!
    let mut f1 = TestClient::connect(&mut comp);
    let _nw_terminal = f1.spawn_mapped_window(&mut comp, "terminal", "new-zsh");

    let mut f2 = TestClient::connect(&mut comp);
    let _nw_mixer = f2.spawn_mapped_window(&mut comp, "mixer", "Audio 2");

    let mut f3 = TestClient::connect(&mut comp);
    let _nw_editor = f3.spawn_mapped_window(&mut comp, "editor", "lib.rs");

    let mut f4 = TestClient::connect(&mut comp);
    let _nw_browser = f4.spawn_mapped_window(&mut comp, "browser", "New Tab");

    assert!(comp.state().core.check_invariants().is_ok());
    assert!(comp.state().core.one_shot_rules.is_empty());

    // 7. Assert every single window landed in its exact restored receptacle / floating rect.
    let restored_rects = window_rects_by_app_id(&comp, monitor_id);
    assert_eq!(restored_rects, original_rects);
}
