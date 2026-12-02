//! Headless `wayland-client` integration tests for `leaf` Phase 1 Batch 1.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::fd::AsFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{env, process};

use leaf::HeadlessCompositor;
use leaf::input::pointer;
use leaf::render::cursor;
use leaf_config::Config;
use leaf_core::{CoreAction, MonitorTarget, WindowLifecycle, WindowType, compute_layout};
use smithay::backend::input::InputTime;
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::utils::Point;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_data_device_manager::WlDataDeviceManager;
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{
    self, WpCursorShapeDeviceV1,
};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1::{
    self, WpFractionalScaleV1,
};
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_decoration_manager_v1::ZxdgDecorationManagerV1;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::{
    self, ZxdgToplevelDecorationV1,
};
use wayland_protocols::xdg::shell::client::xdg_popup::{self, XdgPopup};
use wayland_protocols::xdg::shell::client::xdg_positioner::{
    Anchor, ConstraintAdjustment, Gravity, XdgPositioner,
};
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

static SHM_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Default)]
struct ToplevelConfigure {
    width: i32,
    height: i32,
    states: Vec<xdg_toplevel::State>,
    bounds: Option<(i32, i32)>,
    decoration_mode: Option<zxdg_toplevel_decoration_v1::Mode>,
    serial: Option<u32>,
}

#[derive(Debug, Clone, Default)]
struct PopupConfigure {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    serial: Option<u32>,
}

#[derive(Default)]
struct ClientData {
    globals: HashSet<String>,
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    wm_base: Option<XdgWmBase>,
    decoration_manager: Option<ZxdgDecorationManagerV1>,
    fractional_scale_manager: Option<WpFractionalScaleManagerV1>,
    viewporter: Option<WpViewporter>,
    cursor_shape_manager: Option<WpCursorShapeManagerV1>,
    data_device_manager: Option<WlDataDeviceManager>,
    outputs: Vec<WlOutput>,

    // Recorded protocol events
    last_toplevel_configure: ToplevelConfigure,
    toplevel_configures: Vec<ToplevelConfigure>,
    last_popup_configure: PopupConfigure,
    popup_configures: Vec<PopupConfigure>,
    preferred_scales: Vec<u32>,
    keyboard_focus: Option<WlSurface>,
    pointer_enter_serial: Option<u32>,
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
            state.globals.insert(interface.clone());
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
                "wl_output" => {
                    state
                        .outputs
                        .push(registry.bind(name, version.min(4), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "zxdg_decoration_manager_v1" => {
                    state.decoration_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_fractional_scale_manager_v1" => {
                    state.fractional_scale_manager =
                        Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_viewporter" => {
                    state.viewporter = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_cursor_shape_manager_v1" => {
                    state.cursor_shape_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_data_device_manager" => {
                    state.data_device_manager = Some(registry.bind(name, version.min(3), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for ClientData {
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
        {
            if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                state.keyboard = Some(seat.get_keyboard(qh, ()));
            }
            if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                state.pointer = Some(seat.get_pointer(qh, ()));
            }
        }
    }
}

impl Dispatch<WlPointer, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Enter { serial, .. } = event {
            state.pointer_enter_serial = Some(serial);
        }
    }
}

impl Dispatch<WlKeyboard, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { surface, .. } => {
                state.keyboard_focus = Some(surface);
            }
            wl_keyboard::Event::Leave { .. } => {
                state.keyboard_focus = None;
            }
            _ => {}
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

impl Dispatch<XdgSurface, bool> for ClientData {
    fn event(
        state: &mut Self,
        xdg_surface: &XdgSurface,
        event: xdg_surface::Event,
        is_popup: &bool,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surface.ack_configure(serial);
            if *is_popup {
                state.last_popup_configure.serial = Some(serial);
                state
                    .popup_configures
                    .push(state.last_popup_configure.clone());
            } else {
                state.last_toplevel_configure.serial = Some(serial);
                state
                    .toplevel_configures
                    .push(state.last_toplevel_configure.clone());
            }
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
        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                let parsed: Vec<xdg_toplevel::State> = states
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter_map(|&chunk| {
                        let raw = u32::from_ne_bytes(chunk);
                        xdg_toplevel::State::try_from(raw).ok()
                    })
                    .collect();
                state.last_toplevel_configure.width = width;
                state.last_toplevel_configure.height = height;
                state.last_toplevel_configure.states = parsed;
            }
            xdg_toplevel::Event::ConfigureBounds { width, height } => {
                state.last_toplevel_configure.bounds = Some((width, height));
            }
            _ => {}
        }
    }
}

impl Dispatch<ZxdgToplevelDecorationV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &ZxdgToplevelDecorationV1,
        event: zxdg_toplevel_decoration_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_toplevel_decoration_v1::Event::Configure {
            mode: WEnum::Value(mode),
        } = event
        {
            state.last_toplevel_configure.decoration_mode = Some(mode);
        }
    }
}

impl Dispatch<XdgPopup, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &XdgPopup,
        event: xdg_popup::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_popup::Event::Configure {
            x,
            y,
            width,
            height,
        } = event
        {
            state.last_popup_configure.x = x;
            state.last_popup_configure.y = y;
            state.last_popup_configure.width = width;
            state.last_popup_configure.height = height;
        }
    }
}

impl Dispatch<WpFractionalScaleV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            state.preferred_scales.push(scale);
        }
    }
}

delegate_noop!(ClientData: ignore WlCompositor);
delegate_noop!(ClientData: ignore WlSurface);
delegate_noop!(ClientData: ignore WlShm);
delegate_noop!(ClientData: ignore WlShmPool);
delegate_noop!(ClientData: ignore WlBuffer);
delegate_noop!(ClientData: ignore WlOutput);
delegate_noop!(ClientData: ignore ZxdgDecorationManagerV1);
delegate_noop!(ClientData: ignore WpFractionalScaleManagerV1);
delegate_noop!(ClientData: ignore WpViewporter);
delegate_noop!(ClientData: ignore WpCursorShapeManagerV1);
delegate_noop!(ClientData: ignore WpCursorShapeDeviceV1);
delegate_noop!(ClientData: ignore WlDataDeviceManager);
delegate_noop!(ClientData: ignore XdgPositioner);

struct TestClient {
    conn: Connection,
    queue: EventQueue<ClientData>,
    data: ClientData,
}

impl TestClient {
    fn connect(compositor: &mut HeadlessCompositor) -> Self {
        let stream = compositor
            .connect_client()
            .expect("failed to connect headless Wayland client");
        let conn = Connection::from_socket(stream).expect("failed to wrap UnixStream");
        let queue = conn.new_event_queue();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = Self {
            conn,
            queue,
            data: ClientData::default(),
        };
        client.roundtrip(compositor);
        client.roundtrip(compositor);
        client
    }

    fn qh(&self) -> QueueHandle<ClientData> {
        self.queue.handle()
    }

    /// Drive bidirectional client <-> server message exchange until quiescent.
    fn roundtrip(&mut self, compositor: &mut HeadlessCompositor) {
        for _ in 0..4 {
            let _ = self.conn.flush();
            compositor.dispatch();
            if let Some(guard) = self.conn.prepare_read() {
                let _ = guard.read();
            }
            self.queue
                .dispatch_pending(&mut self.data)
                .expect("client event queue dispatch failed");
        }
    }

    /// Allocate a tiny `wl_shm` ARGB8888 buffer backed by an unlinked temporary file.
    fn create_shm_buffer(&self, width: i32, height: i32) -> (WlShmPool, WlBuffer) {
        let stride = width * 4;
        let size = (stride * height) as usize;
        let id = SHM_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!("leaf-test-shm-{}-{id}", process::id()));
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .expect("failed to create shm temp file");
        let _ = fs::remove_file(&path);
        file.write_all(&vec![0xFFu8; size])
            .expect("failed to fill shm file");

        let shm = self.data.shm.as_ref().expect("wl_shm not bound");
        let qh = self.qh();
        let pool = shm.create_pool(file.as_fd(), size as i32, &qh, ());
        let buffer =
            pool.create_buffer(0, width, height, stride, wl_shm::Format::Argb8888, &qh, ());
        (pool, buffer)
    }

    /// Create and map a full `xdg_toplevel` (initial empty commit -> wait configure -> attach buffer -> commit).
    fn create_mapped_toplevel(
        &mut self,
        compositor: &mut HeadlessCompositor,
        app_id: &str,
        title: &str,
    ) -> (
        WlSurface,
        XdgSurface,
        XdgToplevel,
        ZxdgToplevelDecorationV1,
        WpFractionalScaleV1,
        WlShmPool,
        WlBuffer,
    ) {
        let qh = self.qh();
        let wl_surface = self
            .data
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&qh, ());
        let xdg_surface =
            self.data
                .wm_base
                .as_ref()
                .unwrap()
                .get_xdg_surface(&wl_surface, &qh, false);
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.to_string());
        toplevel.set_title(title.to_string());

        let decoration = self
            .data
            .decoration_manager
            .as_ref()
            .unwrap()
            .get_toplevel_decoration(&toplevel, &qh, ());
        let frac_scale = self
            .data
            .fractional_scale_manager
            .as_ref()
            .unwrap()
            .get_fractional_scale(&wl_surface, &qh, ());

        // Stage 1: initial empty commit
        wl_surface.commit();
        self.roundtrip(compositor);

        let w = self.data.last_toplevel_configure.width.max(1);
        let h = self.data.last_toplevel_configure.height.max(1);
        let (pool, buffer) = self.create_shm_buffer(w, h);

        // Stage 2: first non-null buffer commit
        wl_surface.attach(Some(&buffer), 0, 0);
        wl_surface.commit();
        self.roundtrip(compositor);

        (
            wl_surface,
            xdg_surface,
            toplevel,
            decoration,
            frac_scale,
            pool,
            buffer,
        )
    }
}

#[test]
fn protocol_globals_and_two_stage_initial_configure() {
    let mut cfg = Config::default();
    cfg.general.smart_borders = false;
    cfg.theme.border_width = 2;

    let mut comp = HeadlessCompositor::new(cfg);
    // 2256x1504 @ 1.5x -> logical 1504x1003
    let mid = comp.add_output("eDP-1", (2256, 1504), 1.5, (0, 0));

    let mut client = TestClient::connect(&mut comp);

    // Verify all Phase 1 core globals are advertised.
    for required in [
        "wl_compositor",
        "wl_shm",
        "wl_seat",
        "wl_output",
        "xdg_wm_base",
        "zxdg_decoration_manager_v1",
        "wl_data_device_manager",
        "wp_fractional_scale_manager_v1",
        "wp_viewporter",
        "wp_cursor_shape_manager_v1",
    ] {
        assert!(
            client.data.globals.contains(required),
            "missing required Wayland global: {required}"
        );
    }

    let qh = client.qh();
    let wl_surface = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let xdg_surface =
        client
            .data
            .wm_base
            .as_ref()
            .unwrap()
            .get_xdg_surface(&wl_surface, &qh, false);
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_app_id("alacritty".into());
    toplevel.set_title("Terminal".into());
    let _decoration = client
        .data
        .decoration_manager
        .as_ref()
        .unwrap()
        .get_toplevel_decoration(&toplevel, &qh, ());
    let _frac_scale = client
        .data
        .fractional_scale_manager
        .as_ref()
        .unwrap()
        .get_fractional_scale(&wl_surface, &qh, ());

    // Before initial commit: leaf-core has zero windows, shell tracks pending_toplevel.
    client.roundtrip(&mut comp);
    assert!(comp.state().core.windows.is_empty());
    assert_eq!(comp.state().pending_toplevels.len(), 1);

    // Stage 1: initial empty commit.
    wl_surface.commit();
    client.roundtrip(&mut comp);

    assert_eq!(comp.state().core.windows.len(), 1);
    let win = comp.state().core.windows.values().next().unwrap();
    assert_eq!(win.lifecycle, WindowLifecycle::Pending);
    assert_eq!(win.meta.app_id.as_deref(), Some("alacritty"));
    assert_eq!(win.meta.title.as_deref(), Some("Terminal"));
    // Pending window MUST NOT steal Wayland keyboard focus yet.
    assert!(client.data.keyboard_focus.is_none());

    // Initial configure must carry exact target content_rect (1504 - 4, 1003 - 4),
    // all four Tiled* states, ServerSide decoration, bounds, and fractional scale 180 (1.5 * 120).
    let layout = compute_layout(&comp.state().core, mid).unwrap();
    let expected = layout.leaves[0].content_rect;
    assert_eq!(expected.width, 1500);
    assert_eq!(expected.height, 999);

    let cfg_event = client
        .data
        .toplevel_configures
        .last()
        .expect("initial configure not received");
    assert_eq!(cfg_event.width, expected.width);
    assert_eq!(cfg_event.height, expected.height);
    assert_eq!(cfg_event.bounds, Some((1504, 1003)));
    assert_eq!(
        cfg_event.decoration_mode,
        Some(zxdg_toplevel_decoration_v1::Mode::ServerSide)
    );
    for tiled_state in [
        xdg_toplevel::State::TiledLeft,
        xdg_toplevel::State::TiledRight,
        xdg_toplevel::State::TiledTop,
        xdg_toplevel::State::TiledBottom,
    ] {
        assert!(
            cfg_event.states.contains(&tiled_state),
            "initial configure missing {tiled_state:?}"
        );
    }
    assert!(
        client.data.preferred_scales.contains(&180),
        "expected wp_fractional_scale_v1 scale 180 (1.5 * 120), got {:?}",
        client.data.preferred_scales
    );

    // Stage 2: attach buffer and commit -> promotes to Active & receives keyboard focus.
    let (_pool, buffer) = client.create_shm_buffer(expected.width, expected.height);
    wl_surface.attach(Some(&buffer), 0, 0);
    wl_surface.commit();
    client.roundtrip(&mut comp);

    let win = comp.state().core.windows.values().next().unwrap();
    assert_eq!(win.lifecycle, WindowLifecycle::Active);
    assert!(comp.state().pending_toplevels.is_empty());
    assert_eq!(client.data.keyboard_focus.as_ref(), Some(&wl_surface));
    assert!(
        client
            .data
            .last_toplevel_configure
            .states
            .contains(&xdg_toplevel::State::Activated)
    );
}

#[test]
fn pending_toplevel_destroyed_before_buffer_leaves_zero_ghost_nodes() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let qh = client.qh();

    // Case A: destroyed BEFORE initial empty commit.
    let s1 = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let x1 = client
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&s1, &qh, false);
    let t1 = x1.get_toplevel(&qh, ());
    client.roundtrip(&mut comp);
    assert_eq!(comp.state().pending_toplevels.len(), 1);

    t1.destroy();
    x1.destroy();
    s1.destroy();
    client.roundtrip(&mut comp);

    assert!(comp.state().pending_toplevels.is_empty());
    assert!(comp.state().core.windows.is_empty());
    assert!(comp.state().core.nodes.is_empty());
    assert!(comp.state().core.check_invariants().is_ok());

    // Case B: destroyed AFTER initial empty commit (initial configure sent) but BEFORE buffer commit.
    let s2 = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let x2 = client
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&s2, &qh, false);
    let t2 = x2.get_toplevel(&qh, ());
    s2.commit();
    client.roundtrip(&mut comp);

    assert_eq!(comp.state().pending_toplevels.len(), 1);
    assert_eq!(comp.state().core.windows.len(), 1);
    assert_eq!(comp.state().core.nodes.len(), 1);

    t2.destroy();
    x2.destroy();
    s2.destroy();
    client.roundtrip(&mut comp);

    assert!(comp.state().pending_toplevels.is_empty());
    assert!(comp.state().mapped_windows.is_empty());
    assert!(comp.state().surface_to_window.is_empty());
    assert!(comp.state().core.windows.is_empty());
    assert!(comp.state().core.nodes.is_empty());
    assert!(comp.state().core.check_invariants().is_ok());
}

#[test]
fn dialog_window_type_synthesized_for_parent_or_fixed_size() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    let (_s_parent, _x_parent, t_parent, _d, _fs, _p, _b) =
        client.create_mapped_toplevel(&mut comp, "app", "Main");
    let parent_wid = comp.state().core.windows.keys().next().unwrap();

    // 1) Transient child (`set_parent`) -> WindowType::Dialog + floating + transient_for.
    let qh = client.qh();
    let s_child = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let x_child = client
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&s_child, &qh, false);
    let t_child = x_child.get_toplevel(&qh, ());
    t_child.set_parent(Some(&t_parent));
    s_child.commit();
    client.roundtrip(&mut comp);

    let child_win = comp
        .state()
        .core
        .windows
        .values()
        .find(|w| w.id != parent_wid)
        .expect("child window registered");
    assert_eq!(child_win.meta.window_type, WindowType::Dialog);
    assert_eq!(child_win.meta.transient_for, Some(parent_wid));
    assert!(child_win.floating);

    // 2) Fixed-size (`min_size == max_size > 0`) without parent -> WindowType::Dialog + floating.
    let s_fixed = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let x_fixed = client
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&s_fixed, &qh, false);
    let t_fixed = x_fixed.get_toplevel(&qh, ());
    t_fixed.set_app_id("fixed-dialog".into());
    t_fixed.set_min_size(400, 300);
    t_fixed.set_max_size(400, 300);
    s_fixed.commit();
    client.roundtrip(&mut comp);

    let fixed_win = comp
        .state()
        .core
        .windows
        .values()
        .find(|w| w.meta.app_id.as_deref() == Some("fixed-dialog"))
        .expect("fixed-size dialog registered");
    assert_eq!(fixed_win.meta.window_type, WindowType::Dialog);
    assert!(fixed_win.floating);
}

#[test]
fn xdg_popup_constrained_against_full_monitor_geometry_not_parent_slot() {
    let mut cfg = Config::default();
    cfg.general.smart_borders = true;
    cfg.general.smart_gaps = true;
    cfg.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(cfg);
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let mut client = TestClient::connect(&mut comp);
    // Tile two windows side-by-side: left = [0..960], right = [960..1920].
    let (s_left, x_left, _t_left, _d1, _fs1, _p1, _b1) =
        client.create_mapped_toplevel(&mut comp, "left", "Left");
    let (_s_right, x_right, _t_right, _d2, _fs2, _p2, _b2) =
        client.create_mapped_toplevel(&mut comp, "right", "Right");

    // 1) Popup anchored near the right edge of the LEFT window (x = 850, width = 300).
    // Its right edge is 1150 > 960 (parent tiled slot), but 1150 < 1920 (full monitor geometry).
    // It MUST NOT be slid/flipped back inside the 960-wide parent slot!
    let qh = client.qh();
    let positioner = client
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .create_positioner(&qh, ());
    positioner.set_size(300, 200);
    positioner.set_anchor_rect(850, 100, 10, 10);
    positioner.set_anchor(Anchor::TopLeft);
    positioner.set_gravity(Gravity::BottomRight);
    positioner
        .set_constraint_adjustment(ConstraintAdjustment::SlideX | ConstraintAdjustment::FlipX);

    let s_popup = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let x_popup = client
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&s_popup, &qh, true);
    let popup = x_popup.get_popup(Some(&x_left), &positioner, &qh, ());
    if let Some(seat) = client.data.seat.as_ref() {
        popup.grab(seat, 1);
    }
    s_popup.commit();
    client.roundtrip(&mut comp);

    let popup_cfg = client
        .data
        .popup_configures
        .last()
        .expect("popup configure not received");
    assert_eq!(
        popup_cfg.x, 850,
        "popup should extend past parent 960px slot"
    );
    assert_eq!(popup_cfg.y, 100);
    assert_eq!(popup_cfg.width, 300);
    assert_eq!(popup_cfg.height, 200);

    // Grabbing popup must take keyboard focus via ShellFocusArbiter, then return focus on destroy.
    assert_eq!(client.data.keyboard_focus.as_ref(), Some(&s_popup));
    popup.destroy();
    x_popup.destroy();
    s_popup.destroy();
    client.roundtrip(&mut comp);
    assert_ne!(client.data.keyboard_focus.as_ref(), Some(&s_popup));

    // 2) Popup near the RIGHT monitor edge (x = 840 relative to right window at x = 960,
    // so global x = 1800, width = 300 -> 2100 > 1920) MUST be constrained inside the monitor.
    let edge_pos = client
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .create_positioner(&qh, ());
    edge_pos.set_size(300, 200);
    edge_pos.set_anchor_rect(840, 100, 10, 10);
    edge_pos.set_anchor(Anchor::TopLeft);
    edge_pos.set_gravity(Gravity::BottomRight);
    edge_pos.set_constraint_adjustment(ConstraintAdjustment::SlideX);

    let s_edge = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let x_edge = client
        .data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&s_edge, &qh, true);
    let _edge_popup = x_edge.get_popup(Some(&x_right), &edge_pos, &qh, ());
    s_edge.commit();
    client.roundtrip(&mut comp);

    let edge_cfg = client
        .data
        .popup_configures
        .last()
        .expect("edge popup configure not received");
    assert!(
        960 + edge_cfg.x + edge_cfg.width <= 1920,
        "popup overflowing monitor right edge should be constrained inside 1920px monitor, got x={} w={}",
        edge_cfg.x,
        edge_cfg.width
    );
    let _ = s_left;
}

#[test]
fn multi_output_and_live_hotplug_preserves_bijection_and_reconfigures() {
    let mut cfg = Config::default();
    cfg.general.smart_borders = true;
    cfg.general.smart_gaps = true;
    cfg.theme.border_width = 2;

    let mut comp = HeadlessCompositor::new(cfg);
    // Output 1: 4K @ 2.0x -> logical 1920x1080
    let dp1 = comp.add_output("DP-1", (3840, 2160), 2.0, (0, 0));
    // Output 2: HiDPI laptop @ 1.5x -> logical 1504x1003
    let edp1 = comp.add_output("eDP-1", (2256, 1504), 1.5, (1920, 0));

    let mut client1 = TestClient::connect(&mut comp);
    let mut client2 = TestClient::connect(&mut comp);

    assert_eq!(client1.data.outputs.len(), 2);

    // Map window 1 on focused output DP-1 (1920x1080).
    let _w1 = client1.create_mapped_toplevel(&mut comp, "term-1", "DP-1 Term");
    assert_eq!(client1.data.last_toplevel_configure.width, 1920);
    assert_eq!(client1.data.last_toplevel_configure.height, 1080);

    // Focus eDP-1 and map window 2 (1504x1003).
    comp.state_mut()
        .apply_core_action(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("eDP-1".into()),
        })
        .unwrap();
    let _w2 = client2.create_mapped_toplevel(&mut comp, "term-2", "eDP-1 Term");
    assert_eq!(client2.data.last_toplevel_configure.width, 1504);
    assert_eq!(client2.data.last_toplevel_configure.height, 1003);
    assert!(comp.state().core.check_invariants().is_ok());

    let edp_ws_name = comp.state().core.workspaces
        [comp.state().core.monitors[edp1].active_workspace]
        .name
        .clone();

    // Hot-unplug eDP-1: bijection must hold and workspace remains in global pool.
    assert!(comp.remove_output(edp1));
    assert_eq!(comp.state().core.monitors.len(), 1);
    assert_eq!(comp.state().core.focused_monitor, Some(dp1));
    assert!(comp.state().core.check_invariants().is_ok());

    // Switch DP-1 to eDP-1's former workspace -> window 2 must re-configure to DP-1's 1920x1080!
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace { name: edp_ws_name })
        .unwrap();
    client2.roundtrip(&mut comp);
    assert_eq!(client2.data.last_toplevel_configure.width, 1920);
    assert_eq!(client2.data.last_toplevel_configure.height, 1080);

    // Hot-reattach eDP-1 -> bijection holds across both outputs.
    let edp1_reattached = comp.add_output("eDP-1", (2256, 1504), 1.5, (1920, 0));
    assert_eq!(comp.state().core.monitors.len(), 2);
    assert_ne!(
        comp.state().core.monitors[dp1].active_workspace,
        comp.state().core.monitors[edp1_reattached].active_workspace
    );
    assert!(comp.state().core.check_invariants().is_ok());
}

#[test]
fn cursor_shape_and_surface_transitions_schedule_redraws() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let edp1 = comp.add_output("eDP-1", (2256, 1504), 1.5, (1920, 0));

    let mut client = TestClient::connect(&mut comp);
    let _win = client.create_mapped_toplevel(&mut comp, "cursor-app", "Cursor App");

    // Move pointer into the mapped window on DP-1 so client receives `wl_pointer.enter`.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((200.0, 200.0)),
        InputTime::from_millis(1),
    );
    comp.flush();
    client.roundtrip(&mut comp);

    let enter_serial = client
        .data
        .pointer_enter_serial
        .expect("client must receive wl_pointer.enter serial");
    let wl_pointer = client
        .data
        .pointer
        .as_ref()
        .expect("wl_pointer not bound")
        .clone();
    let shape_mgr = client
        .data
        .cursor_shape_manager
        .as_ref()
        .expect("wp_cursor_shape_manager_v1 not bound")
        .clone();

    // 1. `wp_cursor_shape_manager_v1` sets a named cursor shape -> updates status + schedules redraw.
    comp.state_mut().redraw_requested.clear();
    let qh = client.queue.handle();
    let shape_device = shape_mgr.get_pointer(&wl_pointer, &qh, ());
    shape_device.set_shape(enter_serial, wp_cursor_shape_device_v1::Shape::Text);
    client.roundtrip(&mut comp);

    assert!(matches!(
        comp.state().cursor_status,
        CursorImageStatus::Named(CursorIcon::Text)
    ));
    assert!(
        comp.state().redraw_requested.contains(&dp1),
        "wp_cursor_shape set_shape must schedule redraw on cursor monitor"
    );

    // 2. `wl_pointer.set_cursor` with a client surface + hotspot -> updates status + schedules redraw.
    comp.state_mut().redraw_requested.clear();
    let cursor_surface = client
        .data
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let (_pool, cursor_buf) = client.create_shm_buffer(16, 16);
    cursor_surface.attach(Some(&cursor_buf), 0, 0);
    cursor_surface.damage_buffer(0, 0, 16, 16);
    cursor_surface.commit();
    wl_pointer.set_cursor(enter_serial, Some(&cursor_surface), 5, 7);
    client.roundtrip(&mut comp);

    match &comp.state().cursor_status {
        CursorImageStatus::Surface(surf) => {
            assert_eq!(cursor::surface_cursor_hotspot(surf), Point::from((5, 7)));
        }
        other => panic!("expected CursorImageStatus::Surface, got {other:?}"),
    }
    assert!(
        comp.state().redraw_requested.contains(&dp1),
        "wl_pointer.set_cursor(surface) must schedule redraw on cursor monitor"
    );

    // 3. `wl_pointer.set_cursor(None)` hides cursor -> updates status + schedules redraw.
    comp.state_mut().redraw_requested.clear();
    wl_pointer.set_cursor(enter_serial, None, 0, 0);
    client.roundtrip(&mut comp);

    assert!(matches!(
        comp.state().cursor_status,
        CursorImageStatus::Hidden
    ));
    assert!(
        comp.state().redraw_requested.contains(&dp1),
        "wl_pointer.set_cursor(None) must schedule redraw on cursor monitor"
    );

    // 4. Moving pointer across monitor boundary (DP-1 -> eDP-1) schedules redraw on BOTH
    // outputs so the old output clears the cursor (no ghost cursor) and the new output paints it.
    comp.state_mut().redraw_requested.clear();
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((2000.0, 200.0)),
        InputTime::from_millis(2),
    );
    assert!(
        comp.state().redraw_requested.contains(&dp1),
        "cross-monitor pointer motion must schedule redraw on previous monitor to clear cursor"
    );
    assert!(
        comp.state().redraw_requested.contains(&edp1),
        "cross-monitor pointer motion must schedule redraw on destination monitor"
    );
}
