//! Headless `wayland-client` integration tests for Phase 10 Batch 1 protocols:
//! - `xdg_toplevel_drag_v1`
//! - `wp_pointer_warp_v1`
//! - `wp_content_type_v1`

mod common;

use std::collections::HashSet;
use std::os::unix::net::UnixStream;

use common::create_shm_buffer;
use leaf::HeadlessCompositor;
use leaf::backend::udev::surface::{OutputScanoutState, desired_vrr_enabled};
use leaf::input::pointer::{self, ActivePointerGrab, BTN_LEFT, PointerGrab};
use leaf_config::{Config, VrrMode};
use leaf_core::{CoreAction, NodeSelector};
use smithay::backend::drm::VrrSupport;
use smithay::backend::input::{ButtonState, InputTime};
use smithay::reexports::wayland_protocols::wp::content_type::v1::server::wp_content_type_v1 as server_content_type;
use smithay::utils::Point;
use smithay::wayland::compositor as server_compositor;
use smithay::wayland::content_type::ContentTypeSurfaceCachedState;
use smithay::wayland::security_context::SecurityContext;
use wayland_client::backend::WaylandError;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_data_source::{self, WlDataSource};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_shm::WlShm;
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_subcompositor::WlSubcompositor;
use wayland_client::protocol::wl_subsurface::WlSubsurface;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::content_type::v1::client::wp_content_type_manager_v1::WpContentTypeManagerV1;
use wayland_protocols::wp::content_type::v1::client::wp_content_type_v1::{
    Type as ClientContentType, WpContentTypeV1,
};
use wayland_protocols::wp::pointer_warp::v1::client::wp_pointer_warp_v1::WpPointerWarpV1;
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};
use wayland_protocols::xdg::toplevel_drag::v1::client::xdg_toplevel_drag_manager_v1::XdgToplevelDragManagerV1;
use wayland_protocols::xdg::toplevel_drag::v1::client::xdg_toplevel_drag_v1::XdgToplevelDragV1;

#[derive(Default)]
struct ProtoClientData {
    globals: HashSet<String>,
    compositor: Option<WlCompositor>,
    subcompositor: Option<WlSubcompositor>,
    shm: Option<WlShm>,
    seat: Option<WlSeat>,
    wm_base: Option<XdgWmBase>,
    data_device_manager: Option<WlDataDeviceManager>,
    toplevel_drag_manager: Option<XdgToplevelDragManagerV1>,
    pointer_warp: Option<WpPointerWarpV1>,
    content_type_manager: Option<WpContentTypeManagerV1>,
    pointer: Option<WlPointer>,
    data_device: Option<WlDataDevice>,
    configure_serial: Option<u32>,
    last_pointer_enter_serial: Option<u32>,
    last_pointer_button_serial: Option<u32>,
    pointer_motions: Vec<(f64, f64)>,
    dnd_entered_surfaces: Vec<WlSurface>,
    dnd_motion_count: usize,
    dnd_dropped: bool,
    dnd_source_cancelled: bool,
    dnd_source_drop_performed: bool,
    active_offer: Option<WlDataOffer>,
}

impl Dispatch<WlRegistry, ()> for ProtoClientData {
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
            state.globals.insert(interface.clone());
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(6), qh, ()));
                }
                "wl_subcompositor" => {
                    state.subcompositor =
                        Some(registry.bind::<WlSubcompositor, _, _>(name, version.min(1), qh, ()));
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
                "wl_data_device_manager" => {
                    state.data_device_manager = Some(registry.bind::<WlDataDeviceManager, _, _>(
                        name,
                        version.min(3),
                        qh,
                        (),
                    ));
                }
                "xdg_toplevel_drag_manager_v1" => {
                    state.toplevel_drag_manager =
                        Some(registry.bind::<XdgToplevelDragManagerV1, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ));
                }
                "wp_pointer_warp_v1" => {
                    state.pointer_warp =
                        Some(registry.bind::<WpPointerWarpV1, _, _>(name, version.min(1), qh, ()));
                }
                "wp_content_type_manager_v1" => {
                    state.content_type_manager = Some(
                        registry.bind::<WpContentTypeManagerV1, _, _>(name, version.min(1), qh, ()),
                    );
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<XdgWmBase, ()> for ProtoClientData {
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

impl Dispatch<XdgSurface, ()> for ProtoClientData {
    fn event(
        state: &mut Self,
        xdg_surface: &XdgSurface,
        event: xdg_surface::Event,
        (): &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.configure_serial = Some(serial);
            xdg_surface.ack_configure(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for ProtoClientData {
    fn event(
        _state: &mut Self,
        _proxy: &XdgToplevel,
        _event: xdg_toplevel::Event,
        (): &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSeat, ()> for ProtoClientData {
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
            && caps.contains(wl_seat::Capability::Pointer)
            && state.pointer.is_none()
        {
            state.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

impl Dispatch<WlPointer, ()> for ProtoClientData {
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
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_motions.push((surface_x, surface_y));
            }
            wl_pointer::Event::Button { serial, .. } => {
                state.last_pointer_button_serial = Some(serial);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlDataDevice, ()> for ProtoClientData {
    fn event(
        state: &mut Self,
        _proxy: &WlDataDevice,
        event: wl_data_device::Event,
        (): &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::Enter {
                serial,
                surface,
                id,
                ..
            } => {
                state.dnd_entered_surfaces.push(surface);
                if let Some(offer) = id {
                    offer.accept(serial, Some("text/plain".into()));
                    offer.set_actions(DndAction::Move, DndAction::Move);
                    state.active_offer = Some(offer);
                }
            }
            wl_data_device::Event::Motion { .. } => {
                state.dnd_motion_count += 1;
            }
            wl_data_device::Event::Drop => {
                state.dnd_dropped = true;
                if let Some(offer) = state.active_offer.take() {
                    offer.finish();
                }
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(ProtoClientData, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

impl Dispatch<WlDataSource, ()> for ProtoClientData {
    fn event(
        state: &mut Self,
        _proxy: &WlDataSource,
        event: wl_data_source::Event,
        (): &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Cancelled => {
                state.dnd_source_cancelled = true;
            }
            wl_data_source::Event::DndDropPerformed => {
                state.dnd_source_drop_performed = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<WlDataOffer, ()> for ProtoClientData {
    fn event(
        _state: &mut Self,
        _proxy: &WlDataOffer,
        _event: wl_data_offer::Event,
        (): &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(ProtoClientData: ignore WlCompositor);
delegate_noop!(ProtoClientData: ignore WlSubcompositor);
delegate_noop!(ProtoClientData: ignore WlSubsurface);
delegate_noop!(ProtoClientData: ignore WlShm);
delegate_noop!(ProtoClientData: ignore WlShmPool);
delegate_noop!(ProtoClientData: ignore WlBuffer);
delegate_noop!(ProtoClientData: ignore WlSurface);
delegate_noop!(ProtoClientData: ignore WlDataDeviceManager);
delegate_noop!(ProtoClientData: ignore XdgToplevelDragManagerV1);
delegate_noop!(ProtoClientData: ignore XdgToplevelDragV1);
delegate_noop!(ProtoClientData: ignore WpPointerWarpV1);
delegate_noop!(ProtoClientData: ignore WpContentTypeManagerV1);
delegate_noop!(ProtoClientData: ignore WpContentTypeV1);

fn roundtrip_client(
    comp: &mut HeadlessCompositor,
    conn: &Connection,
    queue: &mut EventQueue<ProtoClientData>,
    data: &mut ProtoClientData,
) {
    common::roundtrip_client(conn, queue, data, comp, 8);
}

fn connect_client(
    comp: &mut HeadlessCompositor,
) -> (
    Connection,
    EventQueue<ProtoClientData>,
    QueueHandle<ProtoClientData>,
    ProtoClientData,
) {
    let stream = comp.connect_client().expect("connect headless client");
    let conn = Connection::from_socket(stream).expect("connect wayland client");
    let mut queue = conn.new_event_queue::<ProtoClientData>();
    let qh = queue.handle();
    let mut data = ProtoClientData::default();
    let _registry = conn.display().get_registry(&qh, ());
    roundtrip_client(comp, &conn, &mut queue, &mut data);
    if let (Some(ddm), Some(seat)) = (data.data_device_manager.as_ref(), data.seat.as_ref()) {
        data.data_device = Some(ddm.get_data_device(seat, &qh, ()));
    }
    roundtrip_client(comp, &conn, &mut queue, &mut data);
    (conn, queue, qh, data)
}

fn map_toplevel(
    comp: &mut HeadlessCompositor,
    conn: &Connection,
    queue: &mut EventQueue<ProtoClientData>,
    qh: &QueueHandle<ProtoClientData>,
    data: &mut ProtoClientData,
    width: i32,
    height: i32,
) -> (WlSurface, XdgSurface, XdgToplevel, WlShmPool, WlBuffer) {
    let surface = data
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(qh, ());
    let xdg_surface = data
        .wm_base
        .as_ref()
        .expect("xdg_wm_base")
        .get_xdg_surface(&surface, qh, ());
    let toplevel = xdg_surface.get_toplevel(qh, ());
    surface.commit();
    roundtrip_client(comp, conn, queue, data);

    let (pool, buffer) = create_shm_buffer(data.shm.as_ref().expect("wl_shm"), qh, width, height);
    surface.attach(Some(&buffer), 0, 0);
    surface.commit();
    roundtrip_client(comp, conn, queue, data);

    (surface, xdg_surface, toplevel, pool, buffer)
}

fn expect_protocol_error(
    comp: &mut HeadlessCompositor,
    conn: &Connection,
    queue: &mut EventQueue<ProtoClientData>,
    data: &mut ProtoClientData,
    expected_code: u32,
) {
    let _ = conn.flush();
    for _ in 0..8 {
        comp.dispatch();
        let _ = queue.dispatch_pending(data);
        if let Some(guard) = conn.prepare_read() {
            let _ = guard.read();
        }
        let _ = queue.dispatch_pending(data);
        if let Some(WaylandError::Protocol(err)) = conn.protocol_error().map(WaylandError::Protocol)
        {
            assert_eq!(
                err.code, expected_code,
                "expected protocol error code {expected_code}, got {err:?}"
            );
            return;
        }
    }
    panic!("expected protocol error code {expected_code}, but client remained connected");
}

#[test]
fn sandboxed_clients_can_bind_toplevel_drag_pointer_warp_and_content_type() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    // Connect a sandboxed client tagged with `wp_security_context_v1`.
    let (creator_server, _creator_client) = UnixStream::pair().expect("creator socket pair");
    let creator = comp
        .state_mut()
        .display_handle
        .insert_client(
            creator_server,
            std::sync::Arc::new(leaf::state::ClientState::default()),
        )
        .expect("insert creator client");
    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    comp.state_mut()
        .display_handle
        .insert_client(
            server_sock,
            std::sync::Arc::new(leaf::state::ClientState::with_security_context(
                SecurityContext {
                    sandbox_engine: Some("flatpak".into()),
                    app_id: Some("org.example.App".into()),
                    instance_id: Some("inst-1".into()),
                    creator_client_id: creator.id(),
                },
            )),
        )
        .expect("insert sandboxed client");

    let conn = Connection::from_socket(client_sock).expect("connect sandboxed client");
    let mut queue = conn.new_event_queue::<ProtoClientData>();
    let qh = queue.handle();
    let mut data = ProtoClientData::default();
    let _registry = conn.display().get_registry(&qh, ());
    roundtrip_client(&mut comp, &conn, &mut queue, &mut data);

    assert!(data.globals.contains("xdg_toplevel_drag_manager_v1"));
    assert!(data.globals.contains("wp_pointer_warp_v1"));
    assert!(data.globals.contains("wp_content_type_manager_v1"));
    assert!(data.toplevel_drag_manager.is_some());
    assert!(data.pointer_warp.is_some());
    assert!(data.content_type_manager.is_some());
}

#[test]
fn wp_content_type_v1_updates_cached_state_scanout_and_vrr_heuristics() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let mon = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let (conn, mut queue, qh, mut data) = connect_client(&mut comp);
    let (surface, _xdg_surf, _toplevel, _pool, _buf) =
        map_toplevel(&mut comp, &conn, &mut queue, &qh, &mut data, 800, 600);

    let ctm = data
        .content_type_manager
        .as_ref()
        .expect("wp_content_type_manager_v1")
        .clone();
    let ct = ctm.get_surface_content_type(&surface, &qh, ());

    // Default content type is None -> windowed VRR OnDemand stays off.
    let scanout = OutputScanoutState::from_leaf_state(comp.state(), mon);
    assert_eq!(scanout.content_type, server_content_type::Type::None);
    assert!(!desired_vrr_enabled(
        VrrMode::OnDemand,
        VrrSupport::Supported,
        scanout
    ));

    // Set Game on the root surface and commit.
    ct.set_content_type(ClientContentType::Game);
    surface.commit();
    roundtrip_client(&mut comp, &conn, &mut queue, &mut data);

    let win_id = *comp.state().mapped_windows.keys().next().expect("window");
    let server_surface = comp
        .state()
        .mapped_windows
        .get(&win_id)
        .and_then(leaf::state::ManagedWindow::wl_surface)
        .expect("server wl_surface");
    let cached = server_compositor::with_states(&server_surface, |states| {
        *states
            .cached_state
            .get::<ContentTypeSurfaceCachedState>()
            .current()
            .content_type()
    });
    assert_eq!(cached, server_content_type::Type::Game);

    let scanout = OutputScanoutState::from_leaf_state(comp.state(), mon);
    assert_eq!(scanout.content_type, server_content_type::Type::Game);
    assert!(desired_vrr_enabled(
        VrrMode::OnDemand,
        VrrSupport::Supported,
        scanout
    ));

    // Switch root to Photo and enter fullscreen -> VRR OnDemand suppressed for static fullscreen Photo.
    ct.set_content_type(ClientContentType::Photo);
    surface.commit();
    roundtrip_client(&mut comp, &conn, &mut queue, &mut data);

    let _ = comp
        .state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen {
            target: Some(NodeSelector::Window(win_id)),
        });
    let scanout = OutputScanoutState::from_leaf_state(comp.state(), mon);
    assert!(scanout.is_unoccluded_fullscreen());
    assert_eq!(scanout.content_type, server_content_type::Type::Photo);
    assert!(!desired_vrr_enabled(
        VrrMode::OnDemand,
        VrrSupport::Supported,
        scanout
    ));

    // Attach a subsurface advertising Video -> subsurface precedence beats Photo (Video > Photo).
    let sub_surface = data
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&qh, ());
    let _sub = data
        .subcompositor
        .as_ref()
        .expect("wl_subcompositor")
        .get_subsurface(&sub_surface, &surface, &qh, ());
    let sub_ct = ctm.get_surface_content_type(&sub_surface, &qh, ());
    sub_ct.set_content_type(ClientContentType::Video);
    let (_sub_pool, sub_buf) = create_shm_buffer(data.shm.as_ref().expect("wl_shm"), &qh, 200, 200);
    sub_surface.attach(Some(&sub_buf), 0, 0);
    sub_surface.commit();
    surface.commit();
    roundtrip_client(&mut comp, &conn, &mut queue, &mut data);

    let scanout = OutputScanoutState::from_leaf_state(comp.state(), mon);
    assert_eq!(scanout.content_type, server_content_type::Type::Video);
    assert!(desired_vrr_enabled(
        VrrMode::OnDemand,
        VrrSupport::Supported,
        scanout
    ));
}

#[test]
fn wp_pointer_warp_v1_validates_serial_focus_bounds_grabs_and_allows_click_grab() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    // Client A and Client B tiled side-by-side.
    let (conn_a, mut queue_a, qh_a, mut data_a) = connect_client(&mut comp);
    let (surf_a, _xdg_a, _top_a, _pool_a, _buf_a) = map_toplevel(
        &mut comp,
        &conn_a,
        &mut queue_a,
        &qh_a,
        &mut data_a,
        900,
        1000,
    );

    let (conn_b, mut queue_b, qh_b, mut data_b) = connect_client(&mut comp);
    let (surf_b, _xdg_b, _top_b, _pool_b, _buf_b) = map_toplevel(
        &mut comp,
        &conn_b,
        &mut queue_b,
        &qh_b,
        &mut data_b,
        900,
        1000,
    );

    // Move pointer into Client A (left half of 1920x1080).
    pointer::handle_pointer_motion_at(
        comp.state_mut(),
        Point::from((200.0, 200.0)),
        InputTime::from_millis(10),
    );
    roundtrip_client(&mut comp, &conn_a, &mut queue_a, &mut data_a);
    roundtrip_client(&mut comp, &conn_b, &mut queue_b, &mut data_b);

    let enter_serial_a = data_a
        .last_pointer_enter_serial
        .expect("Client A must receive wl_pointer.enter");
    let warp_a = data_a
        .pointer_warp
        .as_ref()
        .expect("wp_pointer_warp_v1")
        .clone();
    let ptr_a = data_a.pointer.as_ref().expect("wl_pointer").clone();

    // 1. Valid warp within Client A updates pointer location and delivers wl_pointer.motion.
    data_a.pointer_motions.clear();
    warp_a.warp_pointer(&surf_a, &ptr_a, 320.0, 410.0, enter_serial_a);
    roundtrip_client(&mut comp, &conn_a, &mut queue_a, &mut data_a);
    let after_valid = comp.state().pointer.location;
    assert!(
        (after_valid.x - 320.0).abs() < 20.0 && (after_valid.y - 410.0).abs() < 20.0,
        "valid warp must move pointer near (320, 410), got {after_valid:?}"
    );
    assert!(
        !data_a.pointer_motions.is_empty(),
        "valid warp must emit wl_pointer.motion"
    );

    // 2. Bad enter serial is rejected.
    let loc_before = comp.state().pointer.location;
    warp_a.warp_pointer(
        &surf_a,
        &ptr_a,
        100.0,
        100.0,
        enter_serial_a.wrapping_add(99),
    );
    roundtrip_client(&mut comp, &conn_a, &mut queue_a, &mut data_a);
    assert_eq!(comp.state().pointer.location, loc_before);

    // 3. Out-of-bounds coordinates are rejected.
    warp_a.warp_pointer(&surf_a, &ptr_a, -5.0, 100.0, enter_serial_a);
    warp_a.warp_pointer(&surf_a, &ptr_a, 5000.0, 100.0, enter_serial_a);
    roundtrip_client(&mut comp, &conn_a, &mut queue_a, &mut data_a);
    assert_eq!(comp.state().pointer.location, loc_before);

    // 4. Unfocused Client B is rejected even if it guesses Client A's enter serial.
    let warp_b = data_b
        .pointer_warp
        .as_ref()
        .expect("wp_pointer_warp_v1")
        .clone();
    let ptr_b = data_b.pointer.as_ref().expect("wl_pointer").clone();
    warp_b.warp_pointer(&surf_b, &ptr_b, 150.0, 150.0, enter_serial_a);
    roundtrip_client(&mut comp, &conn_b, &mut queue_b, &mut data_b);
    assert_eq!(comp.state().pointer.location, loc_before);

    // 5. Client implicit `ClickGrab` (BTN_LEFT held -> pointer.is_grabbed() == true) MUST succeed.
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(20),
    );
    roundtrip_client(&mut comp, &conn_a, &mut queue_a, &mut data_a);
    assert!(
        comp.state()
            .seat
            .get_pointer()
            .is_some_and(|p| p.is_grabbed()),
        "holding BTN_LEFT must establish Smithay implicit ClickGrab"
    );
    warp_a.warp_pointer(&surf_a, &ptr_a, 180.0, 260.0, enter_serial_a);
    roundtrip_client(&mut comp, &conn_a, &mut queue_a, &mut data_a);
    let after_click_grab = comp.state().pointer.location;
    assert!(
        (after_click_grab.x - 180.0).abs() < 20.0 && (after_click_grab.y - 260.0).abs() < 20.0,
        "warp during client implicit ClickGrab must succeed, got {after_click_grab:?}"
    );

    // Release BTN_LEFT.
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(30),
    );
    roundtrip_client(&mut comp, &conn_a, &mut queue_a, &mut data_a);

    // 6. Active compositor interactive grab rejects warp.
    let win_a = *comp.state().mapped_windows.keys().next().expect("win_a");
    comp.state_mut().pointer.grab = Some(ActivePointerGrab {
        button: BTN_LEFT,
        kind: PointerGrab::MoveFloating {
            window_id: win_a,
            start_pos: after_click_grab,
            last_applied_dx: 0,
            last_applied_dy: 0,
        },
    });
    warp_a.warp_pointer(&surf_a, &ptr_a, 450.0, 450.0, enter_serial_a);
    roundtrip_client(&mut comp, &conn_a, &mut queue_a, &mut data_a);
    assert_eq!(comp.state().pointer.location, after_click_grab);
    comp.state_mut().pointer.grab = None;

    // 7. Active DnD grab rejects warp.
    comp.state_mut().dnd_grab_active = true;
    warp_a.warp_pointer(&surf_a, &ptr_a, 450.0, 450.0, enter_serial_a);
    roundtrip_client(&mut comp, &conn_a, &mut queue_a, &mut data_a);
    assert_eq!(comp.state().pointer.location, after_click_grab);
    comp.state_mut().dnd_grab_active = false;

    // 8. Session lock rejects warp.
    comp.state_mut().session_lock = leaf::SessionLockState::LockedClientDied;
    warp_a.warp_pointer(&surf_a, &ptr_a, 450.0, 450.0, enter_serial_a);
    roundtrip_client(&mut comp, &conn_a, &mut queue_a, &mut data_a);
    assert_eq!(comp.state().pointer.location, after_click_grab);
}

#[test]
fn xdg_toplevel_drag_v1_moves_across_outputs_excludes_from_hit_test_and_auto_detaches_on_unmap() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let mon1 = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let mon2 = comp.add_output("DP-2", (1920, 1080), 1.0, (1920, 0));

    // Client A: origin + torn-off dragged window on DP-1.
    let (conn_a, mut queue_a, qh_a, mut data_a) = connect_client(&mut comp);
    let (origin_surf, _xdg_origin, _top_origin, _pool_origin, _buf_origin) = map_toplevel(
        &mut comp,
        &conn_a,
        &mut queue_a,
        &qh_a,
        &mut data_a,
        800,
        600,
    );

    // Focus DP-2 and map a target window (Client B) there so we can test cross-output move +
    // hit-test exclusion delivering DnD enter/drop to Client B underneath the dragged toplevel.
    let _ = comp
        .state_mut()
        .apply_core_action(CoreAction::FocusMonitor {
            target: leaf_core::MonitorTarget::Name("DP-2".into()),
        });
    let (conn_b, mut queue_b, qh_b, mut data_b) = connect_client(&mut comp);
    let (_target_surf, _xdg_target, _top_target, _pool_target, _buf_target) = map_toplevel(
        &mut comp,
        &conn_b,
        &mut queue_b,
        &qh_b,
        &mut data_b,
        800,
        600,
    );

    // Move pointer onto Client A's origin window on DP-1 and press BTN_LEFT to start DnD.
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
    roundtrip_client(&mut comp, &conn_a, &mut queue_a, &mut data_a);
    let press_serial = data_a
        .last_pointer_button_serial
        .expect("Client A must receive pointer button press serial");

    // 1. Create wl_data_source and call get_xdg_toplevel_drag BEFORE start_drag.
    let ddm = data_a
        .data_device_manager
        .as_ref()
        .expect("wl_data_device_manager")
        .clone();
    let dd = data_a.data_device.as_ref().expect("wl_data_device").clone();
    let drag_mgr = data_a
        .toplevel_drag_manager
        .as_ref()
        .expect("xdg_toplevel_drag_manager_v1")
        .clone();

    let source = ddm.create_data_source(&qh_a, ());
    source.offer("text/plain".into());
    source.set_actions(DndAction::Move);
    let toplevel_drag = drag_mgr.get_xdg_toplevel_drag(&source, &qh_a, ());

    // Start pointer DnD drag.
    dd.start_drag(Some(&source), &origin_surf, None, press_serial);
    roundtrip_client(&mut comp, &conn_a, &mut queue_a, &mut data_a);
    assert!(comp.state().dnd_grab_active);

    // 2. Attach a newly created toplevel AFTER start_drag (before its first buffer commit).
    let drag_surf = data_a
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&qh_a, ());
    let drag_xdg = data_a
        .wm_base
        .as_ref()
        .expect("xdg_wm_base")
        .get_xdg_surface(&drag_surf, &qh_a, ());
    let drag_top = drag_xdg.get_toplevel(&qh_a, ());
    toplevel_drag.attach(&drag_top, 40, 20);
    drag_surf.commit();
    roundtrip_client(&mut comp, &conn_a, &mut queue_a, &mut data_a);

    let (_drag_pool, drag_buf) =
        create_shm_buffer(data_a.shm.as_ref().expect("wl_shm"), &qh_a, 400, 300);
    drag_surf.attach(Some(&drag_buf), 0, 0);
    drag_surf.commit();
    roundtrip_client(&mut comp, &conn_a, &mut queue_a, &mut data_a);

    let dragged_wid = comp
        .state()
        .toplevel_drag_state
        .active_dragged_toplevel_window(comp.state())
        .expect("attached and mapped toplevel must be tracked as active dragged window");
    assert!(
        comp.state()
            .core
            .windows
            .get(dragged_wid)
            .is_some_and(|w| w.floating),
        "dragged toplevel must automatically float"
    );

    // 3. Move pointer onto DP-2 (over Client B's window): dragged toplevel moves to DP-2's
    //    workspace and tracks (pointer - offset), while hit-test exclusion lets DnDGrab hit Client B!
    let target_pos = Point::from((2300.0, 400.0));
    pointer::handle_pointer_motion_at(comp.state_mut(), target_pos, InputTime::from_millis(30));
    roundtrip_client(&mut comp, &conn_a, &mut queue_a, &mut data_a);
    roundtrip_client(&mut comp, &conn_b, &mut queue_b, &mut data_b);

    let mon2_ws = comp
        .state()
        .core
        .monitors
        .get(mon2)
        .expect("mon2")
        .active_workspace;
    let dragged_win = comp
        .state()
        .core
        .windows
        .get(dragged_wid)
        .expect("dragged_win");
    assert_eq!(
        dragged_win.workspace,
        Some(mon2_ws),
        "dragged toplevel must follow pointer across outputs onto DP-2's workspace"
    );
    let mon2_workarea = comp.state().core.monitors.get(mon2).expect("mon2").workarea;
    let border = comp
        .state()
        .core
        .effective_floating_border_width(dragged_wid);
    assert_eq!(
        mon2_workarea.x + dragged_win.floating_rect.x + border,
        2300 - 40
    );
    assert_eq!(
        mon2_workarea.y + dragged_win.floating_rect.y + border,
        400 - 20
    );

    assert!(
        !data_b.dnd_entered_surfaces.is_empty(),
        "underlying window on DP-2 must receive wl_data_device.enter despite dragged toplevel above it"
    );

    // 4. Unmap attached toplevel (null buffer commit) -> auto-detaches without protocol error,
    //    allowing another toplevel to be attached to the same ongoing drag.
    drag_surf.attach(None, 0, 0);
    drag_surf.commit();
    roundtrip_client(&mut comp, &conn_a, &mut queue_a, &mut data_a);
    assert!(
        comp.state()
            .toplevel_drag_state
            .active_dragged_toplevel_window(comp.state())
            .is_none(),
        "unmapping attached toplevel must auto-detach it from the drag"
    );

    // Re-attach a second toplevel during the same drag (must NOT raise toplevel_attached).
    let (drag_surf2, _xdg2, drag_top2, _pool2, _buf2) = map_toplevel(
        &mut comp,
        &conn_a,
        &mut queue_a,
        &qh_a,
        &mut data_a,
        300,
        200,
    );
    toplevel_drag.attach(&drag_top2, 10, 10);
    roundtrip_client(&mut comp, &conn_a, &mut queue_a, &mut data_a);
    assert!(
        conn_a.protocol_error().is_none(),
        "attaching after unmap auto-detach must not raise protocol error"
    );
    let _ = drag_surf2;
    let _ = mon1;

    // 5. Release BTN_LEFT to drop onto Client B -> drag ends cleanly and destroy succeeds.
    pointer::handle_pointer_button_raw(
        comp.state_mut(),
        BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(40),
    );
    roundtrip_client(&mut comp, &conn_a, &mut queue_a, &mut data_a);
    roundtrip_client(&mut comp, &conn_b, &mut queue_b, &mut data_b);

    assert!(
        data_b.dnd_dropped,
        "underlying target must receive DnD drop"
    );
    assert!(!comp.state().dnd_grab_active);
    toplevel_drag.destroy();
    roundtrip_client(&mut comp, &conn_a, &mut queue_a, &mut data_a);
    assert!(
        conn_a.protocol_error().is_none(),
        "destroying xdg_toplevel_drag_v1 after drag end must succeed cleanly"
    );
}

#[test]
fn xdg_toplevel_drag_v1_enforces_protocol_errors_invalid_source_toplevel_attached_and_ongoing_drag()
{
    // Error 1: `invalid_source` (0) when calling get_xdg_toplevel_drag twice on the same source.
    {
        let mut comp = HeadlessCompositor::new(Config::default());
        comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
        let (conn, mut queue, qh, mut data) = connect_client(&mut comp);
        let ddm = data
            .data_device_manager
            .as_ref()
            .expect("wl_data_device_manager")
            .clone();
        let drag_mgr = data
            .toplevel_drag_manager
            .as_ref()
            .expect("xdg_toplevel_drag_manager_v1")
            .clone();
        let source = ddm.create_data_source(&qh, ());
        let _drag1 = drag_mgr.get_xdg_toplevel_drag(&source, &qh, ());
        let _drag2 = drag_mgr.get_xdg_toplevel_drag(&source, &qh, ());
        expect_protocol_error(&mut comp, &conn, &mut queue, &mut data, 0);
    }

    // Error 2: `toplevel_attached` (0) when calling attach twice while a toplevel is already attached.
    {
        let mut comp = HeadlessCompositor::new(Config::default());
        comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
        let (conn, mut queue, qh, mut data) = connect_client(&mut comp);
        let (_s1, _x1, top1, _p1, _b1) =
            map_toplevel(&mut comp, &conn, &mut queue, &qh, &mut data, 400, 300);
        let (_s2, _x2, top2, _p2, _b2) =
            map_toplevel(&mut comp, &conn, &mut queue, &qh, &mut data, 400, 300);
        let ddm = data
            .data_device_manager
            .as_ref()
            .expect("wl_data_device_manager")
            .clone();
        let drag_mgr = data
            .toplevel_drag_manager
            .as_ref()
            .expect("xdg_toplevel_drag_manager_v1")
            .clone();
        let source = ddm.create_data_source(&qh, ());
        let drag = drag_mgr.get_xdg_toplevel_drag(&source, &qh, ());
        drag.attach(&top1, 0, 0);
        drag.attach(&top2, 0, 0);
        expect_protocol_error(&mut comp, &conn, &mut queue, &mut data, 0);
    }

    // Error 3: `ongoing_drag` (1) when calling xdg_toplevel_drag_v1.destroy during an active drag.
    {
        let mut comp = HeadlessCompositor::new(Config::default());
        comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
        let (conn, mut queue, qh, mut data) = connect_client(&mut comp);
        let (origin_surf, _x1, _top1, _p1, _b1) =
            map_toplevel(&mut comp, &conn, &mut queue, &qh, &mut data, 800, 600);

        pointer::handle_pointer_motion_at(
            comp.state_mut(),
            Point::from((200.0, 200.0)),
            InputTime::from_millis(10),
        );
        pointer::handle_pointer_button_raw(
            comp.state_mut(),
            BTN_LEFT,
            ButtonState::Pressed,
            InputTime::from_millis(20),
        );
        roundtrip_client(&mut comp, &conn, &mut queue, &mut data);
        let press_serial = data
            .last_pointer_button_serial
            .expect("button press serial");

        let ddm = data
            .data_device_manager
            .as_ref()
            .expect("wl_data_device_manager")
            .clone();
        let dd = data.data_device.as_ref().expect("wl_data_device").clone();
        let drag_mgr = data
            .toplevel_drag_manager
            .as_ref()
            .expect("xdg_toplevel_drag_manager_v1")
            .clone();
        let source = ddm.create_data_source(&qh, ());
        let drag = drag_mgr.get_xdg_toplevel_drag(&source, &qh, ());
        dd.start_drag(Some(&source), &origin_surf, None, press_serial);
        roundtrip_client(&mut comp, &conn, &mut queue, &mut data);

        drag.destroy();
        expect_protocol_error(&mut comp, &conn, &mut queue, &mut data, 1);
    }
}
