//! Headless `wayland-client` integration tests for KDE server decoration protocol and
//! real-world Wayland client compatibility quirks:
//! - `org_kde_kwin_server_decoration_manager` (`KdeDecorationState`)
//! - `zxdg_decoration_manager_v1` SDL2 hidden-window bug & spec-required `configure`
//! - Cursor surface `wl_surface.offset` (`buffer_delta`) hotspot adjustment
//! - Reactive `xdg_popup` (`positioner.reactive`) including after `reposition`
//! - GTK fixed-size dialogs (`min_size == max_size` between Stage-1 and Stage-2)
//! - GTK DnD `xdg_toplevel.move` rejection (`GNOME/gtk#7113`)

mod common;

use common::create_shm_buffer;
use leaf::HeadlessCompositor;
use leaf::input::pointer::{self, ActivePointerGrab, BTN_LEFT, PointerGrab};
use leaf::input::touch::{handle_touch_down_raw, handle_touch_frame, handle_touch_up_raw};
use leaf::render::cursor::surface_cursor_hotspot;
use leaf_config::Config;
use leaf_core::{CoreAction, NodeSelector, Rect, RuleAction, RuleMatcher, WindowRule, WindowType};
use smithay::backend::input::{ButtonState, InputTime, TouchSlot};
use smithay::input::pointer::CursorImageStatus;
use smithay::utils::Point;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_data_device::WlDataDevice;
use wayland_client::protocol::wl_data_device_manager::WlDataDeviceManager;
use wayland_client::protocol::wl_data_offer::WlDataOffer;
use wayland_client::protocol::wl_data_source::{self, WlDataSource};
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_shm::WlShm;
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::protocol::wl_touch::{self, WlTouch};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_locked_pointer_v1::{
    self, ZwpLockedPointerV1,
};
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::{
    Lifetime, ZwpPointerConstraintsV1,
};
use wayland_protocols::xdg::decoration::zv1::client::zxdg_decoration_manager_v1::ZxdgDecorationManagerV1;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::{
    self, Mode as XdgDecorationMode, ZxdgToplevelDecorationV1,
};
use wayland_protocols::xdg::shell::client::xdg_popup::{self, XdgPopup};
use wayland_protocols::xdg::shell::client::xdg_positioner::{
    Anchor, ConstraintAdjustment, Gravity, XdgPositioner,
};
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};
use wayland_protocols_misc::server_decoration::client::org_kde_kwin_server_decoration::{
    self, Mode as KdeDecorationMode, OrgKdeKwinServerDecoration,
};
use wayland_protocols_misc::server_decoration::client::org_kde_kwin_server_decoration_manager::{
    self, Mode as KdeManagerMode, OrgKdeKwinServerDecorationManager,
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{
    Layer as WlrLayer, ZwlrLayerShellV1,
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    self, Anchor as LayerAnchor, ZwlrLayerSurfaceV1,
};

#[derive(Default)]
struct QuirkClientData {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    seat: Option<WlSeat>,
    wm_base: Option<XdgWmBase>,
    xdg_decoration_manager: Option<ZxdgDecorationManagerV1>,
    kde_decoration_manager: Option<OrgKdeKwinServerDecorationManager>,
    data_device_manager: Option<WlDataDeviceManager>,
    pointer_constraints: Option<ZwpPointerConstraintsV1>,
    layer_shell: Option<ZwlrLayerShellV1>,
    outputs: Vec<(WlOutput, Option<String>)>,
    pointer: Option<WlPointer>,
    touch: Option<WlTouch>,

    kde_default_modes: Vec<KdeManagerMode>,
    kde_decoration_modes: Vec<KdeDecorationMode>,
    xdg_decoration_modes: Vec<XdgDecorationMode>,

    toplevel_configure_count: usize,
    toplevel_sizes: Vec<(i32, i32)>,
    toplevel_states: Vec<Vec<u32>>,
    last_surface_configure_serial: Option<u32>,
    surface_configure_count: usize,

    popup_configures: Vec<(i32, i32, i32, i32)>,
    popup_repositioned_tokens: Vec<u32>,
    popup_done_count: usize,
    popup_surface_configure_serial: Option<u32>,

    layer_configures: Vec<(u32, u32)>,

    data_source_cancelled_count: usize,
    pointer_locked_count: usize,
    pointer_unlocked_count: usize,

    last_pointer_enter_serial: Option<u32>,
    last_pointer_button_serial: Option<u32>,
    last_touch_down_serial: Option<u32>,
}

impl Dispatch<WlRegistry, ()> for QuirkClientData {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _conn: &Connection,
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
                    state.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(6), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                }
                "wl_seat" => {
                    state.seat = Some(registry.bind::<WlSeat, _, _>(name, version.min(7), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base =
                        Some(registry.bind::<XdgWmBase, _, _>(name, version.min(6), qh, ()));
                }
                "zxdg_decoration_manager_v1" => {
                    state.xdg_decoration_manager =
                        Some(registry.bind::<ZxdgDecorationManagerV1, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ));
                }
                "org_kde_kwin_server_decoration_manager" => {
                    state.kde_decoration_manager =
                        Some(registry.bind::<OrgKdeKwinServerDecorationManager, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ));
                }
                "wl_data_device_manager" => {
                    state.data_device_manager = Some(registry.bind::<WlDataDeviceManager, _, _>(
                        name,
                        version.min(3),
                        qh,
                        (),
                    ));
                }
                "zwp_pointer_constraints_v1" => {
                    state.pointer_constraints =
                        Some(registry.bind::<ZwpPointerConstraintsV1, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ));
                }
                "zwlr_layer_shell_v1" => {
                    state.layer_shell =
                        Some(registry.bind::<ZwlrLayerShellV1, _, _>(name, version.min(4), qh, ()));
                }
                "wl_output" => {
                    let idx = state.outputs.len();
                    let out = registry.bind::<WlOutput, _, _>(name, version.min(4), qh, idx);
                    state.outputs.push((out, None));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for QuirkClientData {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        (): &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                state.pointer = Some(seat.get_pointer(qh, ()));
            }
            if caps.contains(wl_seat::Capability::Touch) && state.touch.is_none() {
                state.touch = Some(seat.get_touch(qh, ()));
            }
        }
    }
}

impl Dispatch<WlPointer, ()> for QuirkClientData {
    fn event(
        state: &mut Self,
        _proxy: &WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter { serial, .. } => {
                state.last_pointer_enter_serial = Some(serial);
            }
            wl_pointer::Event::Button { serial, .. } => {
                state.last_pointer_button_serial = Some(serial);
            }
            _ => {}
        }
    }
}

impl Dispatch<XdgWmBase, ()> for QuirkClientData {
    fn event(
        _state: &mut Self,
        wm_base: &XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

/// Tag differentiating toplevel vs popup `XdgSurface` dispatches.
#[derive(Clone, Copy)]
enum SurfaceRole {
    Toplevel,
    Popup,
}

impl Dispatch<XdgSurface, SurfaceRole> for QuirkClientData {
    fn event(
        state: &mut Self,
        xdg_surface: &XdgSurface,
        event: xdg_surface::Event,
        role: &SurfaceRole,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surface.ack_configure(serial);
            match role {
                SurfaceRole::Toplevel => {
                    state.last_surface_configure_serial = Some(serial);
                    state.surface_configure_count += 1;
                }
                SurfaceRole::Popup => {
                    state.popup_surface_configure_serial = Some(serial);
                }
            }
        }
    }
}

impl Dispatch<XdgToplevel, ()> for QuirkClientData {
    fn event(
        state: &mut Self,
        _proxy: &XdgToplevel,
        event: xdg_toplevel::Event,
        (): &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure {
            width,
            height,
            states,
        } = event
        {
            state.toplevel_configure_count += 1;
            state.toplevel_sizes.push((width, height));
            let parsed: Vec<u32> = states
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| u32::from_ne_bytes(*c))
                .collect();
            state.toplevel_states.push(parsed);
        }
    }
}

impl Dispatch<XdgPopup, ()> for QuirkClientData {
    fn event(
        state: &mut Self,
        _proxy: &XdgPopup,
        event: xdg_popup::Event,
        (): &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            xdg_popup::Event::Configure {
                x,
                y,
                width,
                height,
            } => {
                state.popup_configures.push((x, y, width, height));
            }
            xdg_popup::Event::Repositioned { token } => {
                state.popup_repositioned_tokens.push(token);
            }
            xdg_popup::Event::PopupDone => {
                state.popup_done_count += 1;
            }
            _ => {}
        }
    }
}

impl Dispatch<ZxdgToplevelDecorationV1, ()> for QuirkClientData {
    fn event(
        state: &mut Self,
        _proxy: &ZxdgToplevelDecorationV1,
        event: zxdg_toplevel_decoration_v1::Event,
        (): &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let zxdg_toplevel_decoration_v1::Event::Configure {
            mode: WEnum::Value(mode),
        } = event
        {
            state.xdg_decoration_modes.push(mode);
        }
    }
}

impl Dispatch<OrgKdeKwinServerDecorationManager, ()> for QuirkClientData {
    fn event(
        state: &mut Self,
        _proxy: &OrgKdeKwinServerDecorationManager,
        event: org_kde_kwin_server_decoration_manager::Event,
        (): &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let org_kde_kwin_server_decoration_manager::Event::DefaultMode {
            mode: WEnum::Value(parsed),
        } = event
        {
            state.kde_default_modes.push(parsed);
        }
    }
}

impl Dispatch<OrgKdeKwinServerDecoration, ()> for QuirkClientData {
    fn event(
        state: &mut Self,
        _proxy: &OrgKdeKwinServerDecoration,
        event: org_kde_kwin_server_decoration::Event,
        (): &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let org_kde_kwin_server_decoration::Event::Mode {
            mode: WEnum::Value(parsed),
        } = event
        {
            state.kde_decoration_modes.push(parsed);
        }
    }
}

impl Dispatch<WlOutput, usize> for QuirkClientData {
    fn event(
        state: &mut Self,
        _proxy: &WlOutput,
        event: wl_output::Event,
        &idx: &usize,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some((_, slot)) = state.outputs.get_mut(idx)
        {
            *slot = Some(name);
        }
    }
}

impl Dispatch<WlTouch, ()> for QuirkClientData {
    fn event(
        state: &mut Self,
        _proxy: &WlTouch,
        event: wl_touch::Event,
        (): &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_touch::Event::Down { serial, .. } = event {
            state.last_touch_down_serial = Some(serial);
        }
    }
}

impl Dispatch<WlDataSource, ()> for QuirkClientData {
    fn event(
        state: &mut Self,
        _proxy: &WlDataSource,
        event: wl_data_source::Event,
        (): &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_data_source::Event::Cancelled) {
            state.data_source_cancelled_count += 1;
        }
    }
}

impl Dispatch<ZwpLockedPointerV1, ()> for QuirkClientData {
    fn event(
        state: &mut Self,
        _proxy: &ZwpLockedPointerV1,
        event: zwp_locked_pointer_v1::Event,
        (): &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwp_locked_pointer_v1::Event::Locked => state.pointer_locked_count += 1,
            zwp_locked_pointer_v1::Event::Unlocked => state.pointer_unlocked_count += 1,
            _ => {}
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for QuirkClientData {
    fn event(
        state: &mut Self,
        layer_surface: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        (): &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let zwlr_layer_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            layer_surface.ack_configure(serial);
            state.layer_configures.push((width, height));
        }
    }
}

delegate_noop!(QuirkClientData: ignore WlCompositor);
delegate_noop!(QuirkClientData: ignore WlSurface);
delegate_noop!(QuirkClientData: ignore WlShm);
delegate_noop!(QuirkClientData: ignore WlShmPool);
delegate_noop!(QuirkClientData: ignore WlBuffer);
delegate_noop!(QuirkClientData: ignore WlDataDeviceManager);
delegate_noop!(QuirkClientData: ignore WlDataDevice);
delegate_noop!(QuirkClientData: ignore WlDataOffer);
delegate_noop!(QuirkClientData: ignore XdgPositioner);
delegate_noop!(QuirkClientData: ignore ZxdgDecorationManagerV1);
delegate_noop!(QuirkClientData: ignore ZwpPointerConstraintsV1);
delegate_noop!(QuirkClientData: ignore ZwlrLayerShellV1);

fn roundtrip(
    comp: &mut HeadlessCompositor,
    conn: &Connection,
    queue: &mut EventQueue<QuirkClientData>,
    data: &mut QuirkClientData,
) {
    common::roundtrip_client(conn, queue, data, comp, 8);
}

fn connect_client(
    comp: &mut HeadlessCompositor,
) -> (
    Connection,
    EventQueue<QuirkClientData>,
    QueueHandle<QuirkClientData>,
    QuirkClientData,
) {
    let stream = comp.connect_client().expect("connect headless client");
    let conn = Connection::from_socket(stream).expect("Connection::from_socket");
    let mut queue: EventQueue<QuirkClientData> = conn.new_event_queue();
    let qh = queue.handle();
    let mut data = QuirkClientData::default();
    let _registry = conn.display().get_registry(&qh, ());
    roundtrip(comp, &conn, &mut queue, &mut data);
    (conn, queue, qh, data)
}

fn map_toplevel(
    comp: &mut HeadlessCompositor,
    conn: &Connection,
    queue: &mut EventQueue<QuirkClientData>,
    qh: &QueueHandle<QuirkClientData>,
    data: &mut QuirkClientData,
    width: i32,
    height: i32,
) -> (WlSurface, XdgSurface, XdgToplevel, WlShmPool, WlBuffer) {
    let surface = data.compositor.as_ref().unwrap().create_surface(qh, ());
    let xdg_surface =
        data.wm_base
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, qh, SurfaceRole::Toplevel);
    let toplevel = xdg_surface.get_toplevel(qh, ());
    surface.commit();
    roundtrip(comp, conn, queue, data);

    let (pool, buffer) = create_shm_buffer(data.shm.as_ref().unwrap(), qh, width, height);
    surface.attach(Some(&buffer), 0, 0);
    surface.commit();
    roundtrip(comp, conn, queue, data);

    (surface, xdg_surface, toplevel, pool, buffer)
}

#[test]
fn kde_server_decoration_manager_advertises_server_mode_and_handles_requests() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("HEADLESS-1", (1920, 1080), 1.0, (0, 0));

    let (conn, mut queue, qh, mut data) = connect_client(&mut comp);
    assert!(
        data.kde_decoration_manager.is_some(),
        "org_kde_kwin_server_decoration_manager must be advertised"
    );
    assert_eq!(
        data.kde_default_modes,
        vec![KdeManagerMode::Server],
        "KDE server decoration manager must advertise Mode::Server by default"
    );

    let surface = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let decoration = data
        .kde_decoration_manager
        .as_ref()
        .unwrap()
        .create(&surface, &qh, ());
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(
        data.kde_decoration_modes,
        vec![KdeDecorationMode::Server],
        "new_decoration must send Mode::Server"
    );

    decoration.request_mode(KdeDecorationMode::Client);
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(
        data.kde_decoration_modes.last().copied(),
        Some(KdeDecorationMode::Client),
        "request_mode(Client) must be acknowledged cleanly"
    );

    decoration.request_mode(KdeDecorationMode::Server);
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(
        data.kde_decoration_modes.last().copied(),
        Some(KdeDecorationMode::Server),
        "request_mode(Server) must be acknowledged cleanly"
    );
}

#[test]
fn xdg_decoration_honors_client_side_and_always_emits_configure() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("HEADLESS-1", (1920, 1080), 1.0, (0, 0));

    let (conn, mut queue, qh, mut data) = connect_client(&mut comp);
    let surface = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let xdg_surface =
        data.wm_base
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &qh, SurfaceRole::Toplevel);
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    let decoration = data
        .xdg_decoration_manager
        .as_ref()
        .unwrap()
        .get_toplevel_decoration(&toplevel, &qh, ());

    // Stage 1: initial empty commit -> default ServerSide configure.
    surface.commit();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(
        data.xdg_decoration_modes.last().copied(),
        Some(XdgDecorationMode::ServerSide),
        "initial xdg_decoration mode must default to ServerSide"
    );

    // Stage 2: attach buffer to map.
    let (_pool, buffer) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 400, 300);
    surface.attach(Some(&buffer), 0, 0);
    surface.commit();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    // Request ClientSide -> must honor ClientSide and emit a configure (SDL2 #8173).
    let before = data.surface_configure_count;
    decoration.set_mode(XdgDecorationMode::ClientSide);
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    assert!(
        data.surface_configure_count > before,
        "set_mode(ClientSide) after initial configure must emit a configure event"
    );
    assert_eq!(
        data.xdg_decoration_modes.last().copied(),
        Some(XdgDecorationMode::ClientSide),
        "set_mode(ClientSide) must be honored"
    );

    // Repeat set_mode(ClientSide) with no mode change -> spec still requires a configure event.
    let before_repeat = data.surface_configure_count;
    decoration.set_mode(XdgDecorationMode::ClientSide);
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    assert!(
        data.surface_configure_count > before_repeat,
        "repeated set_mode after initial configure must still emit a configure event"
    );

    // unset_mode -> returns to ServerSide and emits a configure event.
    let before_unset = data.surface_configure_count;
    decoration.unset_mode();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    assert!(
        data.surface_configure_count > before_unset,
        "unset_mode after initial configure must emit a configure event"
    );
    assert_eq!(
        data.xdg_decoration_modes.last().copied(),
        Some(XdgDecorationMode::ServerSide),
        "unset_mode must revert decoration mode to ServerSide"
    );

    // Repeat unset_mode when already ServerSide -> spec still requires a configure event.
    let before_unset_repeat = data.surface_configure_count;
    decoration.unset_mode();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    assert!(
        data.surface_configure_count > before_unset_repeat,
        "repeated unset_mode after initial configure must still emit a configure event"
    );
}

#[test]
fn cursor_surface_offset_updates_hotspot() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("HEADLESS-1", (1920, 1080), 1.0, (0, 0));

    let (conn, mut queue, qh, mut data) = connect_client(&mut comp);
    let (_surface, _xdg_surface, _toplevel, _pool, _buf) =
        map_toplevel(&mut comp, &conn, &mut queue, &qh, &mut data, 800, 600);

    // Move pointer into the mapped window so the client receives wl_pointer.enter.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((200.0, 200.0)),
        InputTime::from_millis(10),
    );
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    let enter_serial = data
        .last_pointer_enter_serial
        .expect("client must receive wl_pointer.enter serial");

    // Set a client cursor surface with initial hotspot (10, 12).
    let cursor_surface = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let (_cpool, cbuf) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 24, 24);
    cursor_surface.attach(Some(&cbuf), 0, 0);
    cursor_surface.commit();
    data.pointer
        .as_ref()
        .unwrap()
        .set_cursor(enter_serial, Some(&cursor_surface), 10, 12);
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    let server_cursor_surface = match &comp.state().cursor_status {
        CursorImageStatus::Surface(s) => s.clone(),
        other => panic!("expected CursorImageStatus::Surface, got {other:?}"),
    };
    assert_eq!(
        surface_cursor_hotspot(&server_cursor_surface),
        Point::from((10, 12)),
        "initial cursor hotspot must match set_cursor arguments"
    );

    // Commit wl_surface.offset(3, -4) -> hotspot must shift by (-3, +4) to (7, 16).
    cursor_surface.offset(3, -4);
    cursor_surface.commit();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    assert_eq!(
        surface_cursor_hotspot(&server_cursor_surface),
        Point::from((7, 16)),
        "cursor surface wl_surface.offset must subtract buffer_delta from hotspot"
    );
}

#[test]
fn reactive_xdg_popup_reconfigures_on_parent_resize_and_reposition() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("HEADLESS-1", (1920, 1080), 1.0, (0, 0));

    let (conn, mut queue, qh, mut data) = connect_client(&mut comp);
    let (_surface, xdg_surface, _toplevel, _pool, _buf) =
        map_toplevel(&mut comp, &conn, &mut queue, &qh, &mut data, 1920, 1080);
    let win_id = comp.state().core.windows.keys().next().unwrap();

    // Create a reactive popup anchored inside the full-width toplevel.
    let pos1 = data.wm_base.as_ref().unwrap().create_positioner(&qh, ());
    pos1.set_size(200, 100);
    pos1.set_anchor_rect(100, 100, 10, 10);
    pos1.set_anchor(Anchor::BottomRight);
    pos1.set_gravity(Gravity::BottomRight);
    pos1.set_constraint_adjustment(ConstraintAdjustment::SlideX | ConstraintAdjustment::SlideY);
    pos1.set_reactive();

    let popup_wl = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let popup_xdg =
        data.wm_base
            .as_ref()
            .unwrap()
            .get_xdg_surface(&popup_wl, &qh, SurfaceRole::Popup);
    let popup = popup_xdg.get_popup(Some(&xdg_surface), &pos1, &qh, ());
    popup_wl.commit();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    assert_eq!(data.popup_configures.len(), 1);
    let (_ppool, pbuf) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 200, 100);
    popup_wl.attach(Some(&pbuf), 0, 0);
    popup_wl.commit();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    // Reposition with a new reactive positioner anchored at x=900 (width 200).
    // While parent is at x=0, 900 + 200 = 1100 <= 1920, so no clamping occurs yet.
    let pos2 = data.wm_base.as_ref().unwrap().create_positioner(&qh, ());
    pos2.set_size(200, 100);
    pos2.set_anchor_rect(900, 100, 1, 1);
    pos2.set_anchor(Anchor::TopLeft);
    pos2.set_gravity(Gravity::BottomRight);
    pos2.set_constraint_adjustment(ConstraintAdjustment::SlideX);
    pos2.set_reactive();
    popup.reposition(&pos2, 42);
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    assert_eq!(data.popup_repositioned_tokens, vec![42]);
    let after_reposition_count = data.popup_configures.len();
    let after_reposition_geo = *data.popup_configures.last().unwrap();
    assert_eq!(after_reposition_geo.0, 900);

    // Toggle parent to floating and move/resize it to x=1000 so the reactive popup at
    // local x=900 (global 1900..2100) overflows the 1920px monitor right edge and must slide.
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFloating {
            target: Some(NodeSelector::Window(win_id)),
        })
        .expect("ToggleFloating");
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: win_id,
            rect: Rect::new(1000, 100, 920, 600),
        })
        .expect("SetFloatingRect");
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    assert!(
        data.popup_configures.len() > after_reposition_count,
        "reactive xdg_popup must receive a new configure when parent toplevel resizes/moves"
    );
    let slid_geo = *data.popup_configures.last().unwrap();
    assert!(
        slid_geo.0 < 900,
        "reactive popup must slide left after reposition + parent resize/move, got {slid_geo:?}"
    );
}

#[test]
fn fixed_size_toplevel_between_stage1_and_stage2_maps_floating_respecting_rule() {
    let forced_tiled_rule = WindowRule {
        matcher: RuleMatcher {
            app_id: Some("^forced-tiled-dialog$".to_string()),
            ..Default::default()
        },
        action: RuleAction {
            floating: Some(false),
            ..Default::default()
        },
        one_shot: false,
    };

    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("HEADLESS-1", (1920, 1080), 1.0, (0, 0));
    comp.state_mut()
        .core
        .set_static_rules(vec![forced_tiled_rule]);

    let (conn, mut queue, qh, mut data) = connect_client(&mut comp);

    // Case 1: Fixed-size dialog with no rule overriding floating.
    // Stage 1: empty commit BEFORE setting min_size == max_size.
    let s1 = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let x1 = data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&s1, &qh, SurfaceRole::Toplevel);
    let t1 = x1.get_toplevel(&qh, ());
    t1.set_app_id("gtk-fixed-dialog".to_string());
    s1.commit();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    let win1_id = comp.state().core.windows.keys().next().unwrap();
    assert!(
        !comp.state().core.windows[win1_id].floating,
        "window starts tiled at Stage 1 before fixed-size hints are set"
    );

    // Between Stage 1 and Stage 2: client sets min_size == max_size and attaches first buffer.
    t1.set_min_size(400, 300);
    t1.set_max_size(400, 300);
    let (_p1, b1) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 400, 300);
    s1.attach(Some(&b1), 0, 0);
    s1.commit();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    let win1 = &comp.state().core.windows[win1_id];
    assert!(
        win1.floating,
        "fixed-size toplevel setting min_size == max_size before Stage 2 must map as floating"
    );
    assert_eq!(win1.meta.window_type, WindowType::Dialog);
    let last_states = data
        .toplevel_states
        .last()
        .expect("must have received floating configure");
    assert!(
        !last_states.contains(&(xdg_toplevel::State::TiledLeft as u32)),
        "floating configure must not include TiledLeft state"
    );

    // Case 2: Fixed-size dialog matched by explicit `floating #false` static window rule.
    let s2 = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let x2 = data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&s2, &qh, SurfaceRole::Toplevel);
    let t2 = x2.get_toplevel(&qh, ());
    t2.set_app_id("forced-tiled-dialog".to_string());
    s2.commit();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    let win2_id = comp
        .state()
        .core
        .windows
        .keys()
        .find(|&id| id != win1_id)
        .unwrap();
    t2.set_min_size(400, 300);
    t2.set_max_size(400, 300);
    let (_p2, b2) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 400, 300);
    s2.attach(Some(&b2), 0, 0);
    s2.commit();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    let win2 = &comp.state().core.windows[win2_id];
    assert!(
        !win2.floating,
        "explicit `floating #false` window rule must keep fixed-size dialog tiled"
    );
}

#[test]
fn floating_move_rejected_while_dnd_grab_active() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("HEADLESS-1", (1920, 1080), 1.0, (0, 0));

    let (conn, mut queue, qh, mut data) = connect_client(&mut comp);
    let (_surface, _xdg_surface, toplevel, _pool, _buf) =
        map_toplevel(&mut comp, &conn, &mut queue, &qh, &mut data, 500, 400);
    let win_id = comp.state().core.windows.keys().next().unwrap();

    // Make the window floating at a known position.
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFloating {
            target: Some(NodeSelector::Window(win_id)),
        })
        .expect("ToggleFloating");
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: win_id,
            rect: Rect::new(200, 200, 500, 400),
        })
        .expect("SetFloatingRect");
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    // Move pointer into the floating window and press left button to obtain a valid serial.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((300.0, 300.0)),
        InputTime::from_millis(10),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(20),
    );
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    let serial = data
        .last_pointer_button_serial
        .expect("client must receive wl_pointer.button serial");

    // While a DnD grab is active, `xdg_toplevel.move` must be rejected (GTK #7113).
    comp.state_mut().dnd_grab_active = true;
    toplevel._move(data.seat.as_ref().unwrap(), serial);
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    assert!(
        comp.state().pointer.grab.is_none(),
        "xdg_toplevel.move must be rejected while dnd_grab_active is true"
    );

    // Once DnD grab ends, the same move request succeeds.
    comp.state_mut().dnd_grab_active = false;
    toplevel._move(data.seat.as_ref().unwrap(), serial);
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    assert!(
        matches!(
            comp.state().pointer.grab,
            Some(ActivePointerGrab {
                kind: PointerGrab::MoveFloating { window_id, .. },
                ..
            }) if window_id == win_id
        ),
        "xdg_toplevel.move must succeed once dnd_grab_active is false"
    );
}

#[test]
fn pre_initial_commit_maximize_and_unmaximize_do_not_send_early_configure() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("HEADLESS-1", (1920, 1080), 1.0, (0, 0));

    let (conn, mut queue, qh, mut data) = connect_client(&mut comp);
    let surface = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let xdg_surface =
        data.wm_base
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &qh, SurfaceRole::Toplevel);
    let toplevel = xdg_surface.get_toplevel(&qh, ());

    // Calling set_maximized / unset_maximized before the initial empty wl_surface.commit
    // must NOT emit premature configures (WL-1).
    toplevel.set_maximized();
    toplevel.unset_maximized();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(
        data.surface_configure_count, 0,
        "pre-initial-commit maximize/unmaximize must not send an early xdg_surface.configure"
    );
    assert_eq!(
        data.toplevel_configure_count, 0,
        "pre-initial-commit maximize/unmaximize must not send an early xdg_toplevel.configure"
    );
    assert!(comp.state().core.windows.is_empty());

    // Stage 1 initial empty commit must send a single proper tiled initial configure (not 0x0).
    surface.commit();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(data.surface_configure_count, 1);
    assert_eq!(data.toplevel_configure_count, 1);
    let (w, h) = *data.toplevel_sizes.last().expect("initial configure size");
    assert!(
        w > 0 && h > 0,
        "initial configure must carry tiled size, got {w}x{h}"
    );

    // Stage 2 buffer commit maps the window.
    let (_pool, buf) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, w, h);
    surface.attach(Some(&buf), 0, 0);
    surface.commit();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    // Post-map maximize/unmaximize requests must still reply with send_configure().
    let before = data.surface_configure_count;
    toplevel.set_maximized();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(
        data.surface_configure_count,
        before + 1,
        "post-map set_maximized must emit a configure"
    );

    toplevel.unset_maximized();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(
        data.surface_configure_count,
        before + 2,
        "post-map unset_maximized must emit a configure"
    );
}

#[test]
fn floating_move_and_resize_rejected_while_fullscreen() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("HEADLESS-1", (1920, 1080), 1.0, (0, 0));

    let (conn, mut queue, qh, mut data) = connect_client(&mut comp);
    let (_surface, _xdg_surface, toplevel, _pool, _buf) =
        map_toplevel(&mut comp, &conn, &mut queue, &qh, &mut data, 500, 400);
    let win_id = comp.state().core.windows.keys().next().unwrap();

    let initial_rect = Rect::new(200, 200, 500, 400);
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFloating {
            target: Some(NodeSelector::Window(win_id)),
        })
        .expect("ToggleFloating");
    comp.state_mut()
        .apply_core_action(CoreAction::SetFloatingRect {
            window_id: win_id,
            rect: initial_rect,
        })
        .expect("SetFloatingRect");
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen {
            target: Some(NodeSelector::Window(win_id)),
        })
        .expect("ToggleFullscreen");
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    // Move pointer inside window and press left button for a valid input serial.
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((300.0, 300.0)),
        InputTime::from_millis(10),
    );
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(20),
    );
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    let serial = data
        .last_pointer_button_serial
        .expect("client must receive wl_pointer.button serial");

    // Both interactive move and resize must be rejected while fullscreen (WL-2).
    toplevel._move(data.seat.as_ref().unwrap(), serial);
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    assert!(
        comp.state().pointer.grab.is_none(),
        "xdg_toplevel.move must be rejected while floating window is fullscreen"
    );

    toplevel.resize(
        data.seat.as_ref().unwrap(),
        serial,
        xdg_toplevel::ResizeEdge::BottomRight,
    );
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    assert!(
        comp.state().pointer.grab.is_none(),
        "xdg_toplevel.resize must be rejected while floating window is fullscreen"
    );
    assert_eq!(
        comp.state().core.windows[win_id].floating_rect,
        initial_rect
    );

    // After exiting fullscreen, interactive move succeeds again.
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen {
            target: Some(NodeSelector::Window(win_id)),
        })
        .expect("unfullscreen");
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    toplevel._move(data.seat.as_ref().unwrap(), serial);
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    assert!(
        matches!(
            comp.state().pointer.grab,
            Some(ActivePointerGrab {
                kind: PointerGrab::MoveFloating { window_id, .. },
                ..
            }) if window_id == win_id
        ),
        "xdg_toplevel.move must succeed once window exits fullscreen"
    );
}

#[test]
fn start_drag_rejects_during_pointer_grab_and_cleans_up_popups_constraints_and_touch() {
    // 1. Reject start_drag while an interactive compositor pointer grab is active.
    {
        let mut comp = HeadlessCompositor::new(Config::default());
        comp.add_output("HEADLESS-1", (1920, 1080), 1.0, (0, 0));

        let (conn, mut queue, qh, mut data) = connect_client(&mut comp);
        let (surface, _xdg_surface, toplevel, _pool, _buf) =
            map_toplevel(&mut comp, &conn, &mut queue, &qh, &mut data, 500, 400);
        let win_id = comp.state().core.windows.keys().next().unwrap();

        comp.state_mut()
            .apply_core_action(CoreAction::ToggleFloating {
                target: Some(NodeSelector::Window(win_id)),
            })
            .expect("ToggleFloating");
        comp.state_mut()
            .apply_core_action(CoreAction::SetFloatingRect {
                window_id: win_id,
                rect: Rect::new(100, 100, 500, 400),
            })
            .expect("SetFloatingRect");
        roundtrip(&mut comp, &conn, &mut queue, &mut data);

        let data_mgr = data.data_device_manager.as_ref().unwrap().clone();
        let seat = data.seat.as_ref().unwrap().clone();
        let data_device = data_mgr.get_data_device(&seat, &qh, ());
        roundtrip(&mut comp, &conn, &mut queue, &mut data);

        pointer::handle_pointer_motion_at(
            comp.state_mut(),
            Point::from((250.0, 250.0)),
            InputTime::from_millis(10),
        );
        pointer::handle_pointer_button_raw(
            comp.state_mut(),
            BTN_LEFT,
            ButtonState::Pressed,
            InputTime::from_millis(20),
        );
        roundtrip(&mut comp, &conn, &mut queue, &mut data);
        let serial = data
            .last_pointer_button_serial
            .expect("pointer button serial");

        toplevel._move(&seat, serial);
        roundtrip(&mut comp, &conn, &mut queue, &mut data);
        assert!(comp.state().pointer.grab.is_some());

        let rejected_src = data_mgr.create_data_source(&qh, ());
        rejected_src.offer("text/plain".to_string());
        data_device.start_drag(Some(&rejected_src), &surface, None, serial);
        roundtrip(&mut comp, &conn, &mut queue, &mut data);
        assert_eq!(
            data.data_source_cancelled_count, 1,
            "start_drag during compositor pointer grab must cancel the data source"
        );
        assert!(!comp.state().dnd_grab_active);
    }

    // 2. Accepted pointer drag dismisses active popup grabs, deactivates pointer constraints,
    //    sets dnd_grab_active = true, and clears it on drop; accepted touch drag also sets
    //    dnd_grab_active = true and clears it on touch up.
    {
        let mut comp = HeadlessCompositor::new(Config::default());
        comp.add_output("HEADLESS-1", (1920, 1080), 1.0, (0, 0));

        let (conn, mut queue, qh, mut data) = connect_client(&mut comp);
        let (surface, xdg_surface, _toplevel, _pool, _buf) =
            map_toplevel(&mut comp, &conn, &mut queue, &qh, &mut data, 1920, 1080);

        let data_mgr = data.data_device_manager.as_ref().unwrap().clone();
        let seat = data.seat.as_ref().unwrap().clone();
        let data_device = data_mgr.get_data_device(&seat, &qh, ());
        roundtrip(&mut comp, &conn, &mut queue, &mut data);

        // 2a. Pointer drag deactivates active pointer constraint.
        pointer::handle_pointer_motion_at(
            comp.state_mut(),
            Point::from((300.0, 300.0)),
            InputTime::from_millis(10),
        );
        roundtrip(&mut comp, &conn, &mut queue, &mut data);

        let locked = data.pointer_constraints.as_ref().unwrap().lock_pointer(
            &surface,
            data.pointer.as_ref().unwrap(),
            None,
            Lifetime::Persistent,
            &qh,
            (),
        );
        roundtrip(&mut comp, &conn, &mut queue, &mut data);
        assert_eq!(
            data.pointer_locked_count, 1,
            "pointer constraint should activate before drag"
        );

        pointer::handle_pointer_button_raw(
            comp.state_mut(),
            BTN_LEFT,
            ButtonState::Pressed,
            InputTime::from_millis(20),
        );
        roundtrip(&mut comp, &conn, &mut queue, &mut data);
        let drag_serial_1 = data
            .last_pointer_button_serial
            .expect("pointer button serial");

        let ptr_src_1 = data_mgr.create_data_source(&qh, ());
        ptr_src_1.offer("text/plain".to_string());
        data_device.start_drag(Some(&ptr_src_1), &surface, None, drag_serial_1);
        roundtrip(&mut comp, &conn, &mut queue, &mut data);
        assert!(comp.state().dnd_grab_active);
        assert!(
            data.pointer_unlocked_count >= 1,
            "accepted pointer start_drag must deactivate active pointer constraints"
        );

        pointer::handle_pointer_button_raw(
            comp.state_mut(),
            BTN_LEFT,
            ButtonState::Released,
            InputTime::from_millis(30),
        );
        roundtrip(&mut comp, &conn, &mut queue, &mut data);
        assert!(!comp.state().dnd_grab_active);
        locked.destroy();
        roundtrip(&mut comp, &conn, &mut queue, &mut data);

        // 2b. Pointer drag dismisses active popup grabs.
        pointer::handle_pointer_button_raw(
            comp.state_mut(),
            BTN_LEFT,
            ButtonState::Pressed,
            InputTime::from_millis(40),
        );
        roundtrip(&mut comp, &conn, &mut queue, &mut data);
        let drag_serial_2 = data
            .last_pointer_button_serial
            .expect("fresh pointer button serial");

        let pos = data.wm_base.as_ref().unwrap().create_positioner(&qh, ());
        pos.set_size(120, 80);
        pos.set_anchor_rect(10, 10, 20, 20);
        let popup_surf = data.compositor.as_ref().unwrap().create_surface(&qh, ());
        let popup_xdg =
            data.wm_base
                .as_ref()
                .unwrap()
                .get_xdg_surface(&popup_surf, &qh, SurfaceRole::Popup);
        let popup = popup_xdg.get_popup(Some(&xdg_surface), &pos, &qh, ());
        popup.grab(&seat, drag_serial_2);
        popup_surf.commit();
        roundtrip(&mut comp, &conn, &mut queue, &mut data);
        assert!(
            !comp.state().focus_arbiter.popup_grab_stack.is_empty(),
            "popup grab should be active before start_drag"
        );

        let ptr_src_2 = data_mgr.create_data_source(&qh, ());
        ptr_src_2.offer("text/plain".to_string());
        data_device.start_drag(Some(&ptr_src_2), &surface, None, drag_serial_2);
        roundtrip(&mut comp, &conn, &mut queue, &mut data);
        assert!(comp.state().dnd_grab_active);
        assert!(
            comp.state().focus_arbiter.popup_grab_stack.is_empty(),
            "accepted pointer start_drag must dismiss active popup grabs"
        );
        assert!(
            data.popup_done_count >= 1,
            "dismissed popup must receive popup_done"
        );

        pointer::handle_pointer_button_raw(
            comp.state_mut(),
            BTN_LEFT,
            ButtonState::Released,
            InputTime::from_millis(50),
        );
        roundtrip(&mut comp, &conn, &mut queue, &mut data);
        assert!(!comp.state().dnd_grab_active);
        popup.destroy();
        popup_xdg.destroy();
        popup_surf.destroy();
        roundtrip(&mut comp, &conn, &mut queue, &mut data);

        // 2c. Accepted touch drag sets dnd_grab_active = true and clears it on touch up.
        let slot = TouchSlot::from(Some(0));
        handle_touch_down_raw(
            comp.state_mut(),
            slot,
            Point::from((250.0, 250.0)),
            InputTime::from_millis(60),
        );
        handle_touch_frame(comp.state_mut());
        roundtrip(&mut comp, &conn, &mut queue, &mut data);
        let touch_serial = data
            .last_touch_down_serial
            .expect("client must receive wl_touch.down serial");

        let touch_src = data_mgr.create_data_source(&qh, ());
        touch_src.offer("text/plain".to_string());
        data_device.start_drag(Some(&touch_src), &surface, None, touch_serial);
        roundtrip(&mut comp, &conn, &mut queue, &mut data);
        assert!(
            comp.state().dnd_grab_active,
            "accepted touch start_drag must set dnd_grab_active = true"
        );

        handle_touch_up_raw(comp.state_mut(), slot, InputTime::from_millis(70));
        handle_touch_frame(comp.state_mut());
        roundtrip(&mut comp, &conn, &mut queue, &mut data);
        assert!(
            !comp.state().dnd_grab_active,
            "dnd_grab_active must clear when touch drag ends"
        );
    }
}

#[test]
fn layer_shell_geometry_change_reconfigures_reactive_popup() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("HEADLESS-1", (1920, 1080), 1.0, (0, 0));

    let (conn, mut queue, qh, mut data) = connect_client(&mut comp);
    let layer_surf = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let layer = data.layer_shell.as_ref().unwrap().get_layer_surface(
        &layer_surf,
        None,
        WlrLayer::Top,
        "bar".to_string(),
        &qh,
        (),
    );
    layer.set_anchor(LayerAnchor::Top | LayerAnchor::Left | LayerAnchor::Right);
    layer.set_size(0, 32);
    layer.set_exclusive_zone(32);
    layer_surf.commit();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(data.layer_configures.last(), Some(&(1920, 32)));

    let (_bar_pool, bar_buf) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 1920, 32);
    layer_surf.attach(Some(&bar_buf), 0, 0);
    layer_surf.commit();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    // Attach a reactive xdg_popup to the layer surface and map it with a buffer.
    let pos = data.wm_base.as_ref().unwrap().create_positioner(&qh, ());
    pos.set_size(200, 100);
    pos.set_anchor_rect(100, 0, 40, 32);
    pos.set_anchor(Anchor::Bottom);
    pos.set_gravity(Gravity::Bottom);
    pos.set_reactive();
    pos.set_constraint_adjustment(
        ConstraintAdjustment::FlipY | ConstraintAdjustment::SlideX | ConstraintAdjustment::SlideY,
    );

    let popup_surf = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let popup_xdg =
        data.wm_base
            .as_ref()
            .unwrap()
            .get_xdg_surface(&popup_surf, &qh, SurfaceRole::Popup);
    let popup = popup_xdg.get_popup(None, &pos, &qh, ());
    layer.get_popup(&popup);
    popup_surf.commit();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    let initial_popup_configures = data.popup_configures.len();
    assert_eq!(initial_popup_configures, 1);

    let (_ppool, pbuf) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 200, 100);
    popup_surf.attach(Some(&pbuf), 0, 0);
    popup_surf.commit();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    // Reposition/resize the layer surface so `prev_geo != new_geo` (WL-4).
    layer.set_anchor(LayerAnchor::Bottom | LayerAnchor::Left | LayerAnchor::Right);
    layer.set_size(0, 64);
    layer.set_exclusive_zone(64);
    let (_bar_pool2, bar_buf2) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 1920, 64);
    layer_surf.attach(Some(&bar_buf2), 0, 0);
    layer_surf.commit();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    assert!(
        data.popup_configures.len() > initial_popup_configures,
        "layer-shell geometry change must reconfigure reactive child xdg_popup (got {} configures)",
        data.popup_configures.len()
    );
}

#[test]
fn fullscreen_request_honors_target_output_pre_map_and_post_map() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let mid1 = comp.add_output("HEADLESS-1", (1920, 1080), 1.0, (0, 0));
    let mid2 = comp.add_output("HEADLESS-2", (2560, 1440), 1.0, (1920, 0));

    let (conn, mut queue, qh, mut data) = connect_client(&mut comp);
    let out1 = data
        .outputs
        .iter()
        .find_map(|(o, name)| (name.as_deref() == Some("HEADLESS-1")).then(|| o.clone()))
        .expect("HEADLESS-1 wl_output");
    let out2 = data
        .outputs
        .iter()
        .find_map(|(o, name)| (name.as_deref() == Some("HEADLESS-2")).then(|| o.clone()))
        .expect("HEADLESS-2 wl_output");

    let ws1 = comp.state().core.monitors[mid1].active_workspace;
    let ws2 = comp.state().core.monitors[mid2].active_workspace;
    assert_eq!(comp.state().core.focused_monitor, Some(mid1));

    // Case 1: Pre-map set_fullscreen(Some(out2)) while focused monitor is HEADLESS-1.
    let s1 = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let x1 = data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&s1, &qh, SurfaceRole::Toplevel);
    let t1 = x1.get_toplevel(&qh, ());
    t1.set_fullscreen(Some(&out2));
    s1.commit();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    let win1 = comp.state().core.windows.keys().next().unwrap();
    assert_eq!(
        comp.state().core.windows[win1].workspace,
        Some(ws2),
        "pre-map set_fullscreen(Some(out2)) must place window on out2's active workspace"
    );
    assert_eq!(comp.state().core.workspaces[ws2].fullscreen, Some(win1));
    assert_eq!(
        data.toplevel_sizes.last(),
        Some(&(2560, 1440)),
        "pre-map fullscreen configure must use out2's dimensions"
    );

    let (_p1, b1) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 2560, 1440);
    s1.attach(Some(&b1), 0, 0);
    s1.commit();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    // Case 2: Post-map tiled window on HEADLESS-1 requests set_fullscreen(Some(out2)).
    let (_s2, _x2, t2, _p2, _b2) =
        map_toplevel(&mut comp, &conn, &mut queue, &qh, &mut data, 800, 600);
    let win2 = comp
        .state()
        .core
        .windows
        .keys()
        .find(|&id| id != win1)
        .unwrap();
    assert_eq!(comp.state().core.windows[win2].workspace, Some(ws1));

    t2.set_fullscreen(Some(&out2));
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(
        comp.state().core.windows[win2].workspace,
        Some(ws2),
        "post-map set_fullscreen(Some(out2)) must move window to out2's active workspace"
    );
    assert_eq!(comp.state().core.workspaces[ws2].fullscreen, Some(win2));

    // Case 3: Already-fullscreen window on out2 calls set_fullscreen(Some(out1)).
    t2.set_fullscreen(Some(&out1));
    roundtrip(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(
        comp.state().core.windows[win2].workspace,
        Some(ws1),
        "already-fullscreen window calling set_fullscreen(Some(out1)) must move to out1"
    );
    assert_eq!(comp.state().core.workspaces[ws1].fullscreen, Some(win2));
    assert_ne!(comp.state().core.workspaces[ws2].fullscreen, Some(win2));
    assert_eq!(
        data.toplevel_sizes.last(),
        Some(&(1920, 1080)),
        "re-fullscreened configure on out1 must use out1's dimensions"
    );
}

#[test]
fn nested_popup_extreme_coordinates_do_not_overflow() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("HEADLESS-1", (1920, 1080), 1.0, (0, 0));

    let (conn, mut queue, qh, mut data) = connect_client(&mut comp);
    let (_surface, xdg_surface, _toplevel, _pool, _buf) =
        map_toplevel(&mut comp, &conn, &mut queue, &qh, &mut data, 800, 600);

    // First popup at an extreme offset near i32::MAX / 2.
    let pos1 = data.wm_base.as_ref().unwrap().create_positioner(&qh, ());
    pos1.set_size(100, 100);
    pos1.set_anchor_rect(0, 0, 10, 10);
    pos1.set_offset(i32::MAX / 2, i32::MAX / 2);
    let p1_surf = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let p1_xdg = data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&p1_surf, &qh, SurfaceRole::Popup);
    let _p1 = p1_xdg.get_popup(Some(&xdg_surface), &pos1, &qh, ());
    p1_surf.commit();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    // Nested child popup at another extreme offset so parent_popup_offset would overflow unchecked +.
    let pos2 = data.wm_base.as_ref().unwrap().create_positioner(&qh, ());
    pos2.set_size(100, 100);
    pos2.set_anchor_rect(0, 0, 10, 10);
    pos2.set_offset(i32::MAX / 2, i32::MAX / 2);
    let p2_surf = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let p2_xdg = data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&p2_surf, &qh, SurfaceRole::Popup);
    let _p2 = p2_xdg.get_popup(Some(&p1_xdg), &pos2, &qh, ());
    p2_surf.commit();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    // Third-level popup with i32::MIN-side offset so compute_popup_geometry saturates subtraction.
    let pos3 = data.wm_base.as_ref().unwrap().create_positioner(&qh, ());
    pos3.set_size(100, 100);
    pos3.set_anchor_rect(0, 0, 10, 10);
    pos3.set_offset(i32::MIN / 2, i32::MIN / 2);
    let p3_surf = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let p3_xdg = data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&p3_surf, &qh, SurfaceRole::Popup);
    let _p3 = p3_xdg.get_popup(Some(&p2_xdg), &pos3, &qh, ());
    p3_surf.commit();
    roundtrip(&mut comp, &conn, &mut queue, &mut data);

    assert_eq!(
        data.popup_configures.len(),
        3,
        "all three extreme-offset nested popups must configure cleanly without panicking"
    );
}
