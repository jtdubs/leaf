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
use leaf::render::cursor::surface_cursor_hotspot;
use leaf_config::Config;
use leaf_core::{CoreAction, NodeSelector, Rect, RuleAction, RuleMatcher, WindowRule, WindowType};
use smithay::backend::input::{ButtonState, InputTime};
use smithay::input::pointer::CursorImageStatus;
use smithay::utils::Point;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_shm::WlShm;
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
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

#[derive(Default)]
struct QuirkClientData {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    seat: Option<WlSeat>,
    wm_base: Option<XdgWmBase>,
    xdg_decoration_manager: Option<ZxdgDecorationManagerV1>,
    kde_decoration_manager: Option<OrgKdeKwinServerDecorationManager>,
    pointer: Option<WlPointer>,

    kde_default_modes: Vec<KdeManagerMode>,
    kde_decoration_modes: Vec<KdeDecorationMode>,
    xdg_decoration_modes: Vec<XdgDecorationMode>,

    toplevel_configure_count: usize,
    toplevel_states: Vec<Vec<u32>>,
    last_surface_configure_serial: Option<u32>,
    surface_configure_count: usize,

    popup_configures: Vec<(i32, i32, i32, i32)>,
    popup_repositioned_tokens: Vec<u32>,
    popup_surface_configure_serial: Option<u32>,

    last_pointer_enter_serial: Option<u32>,
    last_pointer_button_serial: Option<u32>,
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
            && caps.contains(wl_seat::Capability::Pointer)
            && state.pointer.is_none()
        {
            state.pointer = Some(seat.get_pointer(qh, ()));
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
        if let xdg_toplevel::Event::Configure { states, .. } = event {
            state.toplevel_configure_count += 1;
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

delegate_noop!(QuirkClientData: ignore WlCompositor);
delegate_noop!(QuirkClientData: ignore WlSurface);
delegate_noop!(QuirkClientData: ignore WlShm);
delegate_noop!(QuirkClientData: ignore WlShmPool);
delegate_noop!(QuirkClientData: ignore WlBuffer);
delegate_noop!(QuirkClientData: ignore XdgPositioner);
delegate_noop!(QuirkClientData: ignore ZxdgDecorationManagerV1);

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
