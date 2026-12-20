//! Unit and integration tests for XWayland metadata extraction, X11 KDL window rules,
//! `ManagedWindow` dispatch, and automated rootless `XWayland` bring-up.

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use leaf::handlers::xwayland::{
    X11MetaInput, build_x11_window_meta, map_x11_window_type,
    x11_configure_request_to_local_floating_rect,
};
use leaf::{HeadlessCompositor, ManagedWindow, PointerFocusTarget};
use leaf_config::parse_and_validate;
use leaf_core::{CoreAction, CoreEvent, NodeSelector, Rect, State, WindowType, compute_layout};
use smithay::wayland::compositor::CompositorHandler;
use smithay::xwayland::xwm::WmWindowType;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

#[test]
fn x11_window_meta_extraction_and_type_mapping() {
    let normal = build_x11_window_meta(&X11MetaInput {
        class: Some("steam"),
        instance: Some("steamwebhelper"),
        title: Some("Steam"),
        role: Some("main"),
        wm_window_type: Some(WmWindowType::Normal),
        is_modal: false,
        transient_for: None,
        is_fixed_size: false,
    });
    assert_eq!(normal.app_id.as_deref(), Some("steam"));
    assert_eq!(normal.instance.as_deref(), Some("steamwebhelper"));
    assert_eq!(normal.title.as_deref(), Some("Steam"));
    assert_eq!(normal.role.as_deref(), Some("main"));
    assert_eq!(normal.window_type, WindowType::Normal);
    assert!(normal.is_xwayland);

    // Empty strings normalize to `None`.
    let empty = build_x11_window_meta(&X11MetaInput {
        class: Some(""),
        instance: Some(""),
        title: Some(""),
        role: Some(""),
        wm_window_type: None,
        is_modal: false,
        transient_for: None,
        is_fixed_size: false,
    });
    assert!(empty.app_id.is_none());
    assert!(empty.instance.is_none());
    assert!(empty.title.is_none());
    assert!(empty.role.is_none());
    assert_eq!(empty.window_type, WindowType::Normal);
    assert!(empty.is_xwayland);

    // `_NET_WM_WINDOW_TYPE` variants map cleanly to protocol-agnostic `WindowType`.
    assert_eq!(
        map_x11_window_type(Some(WmWindowType::Dialog), false, false, false),
        WindowType::Dialog
    );
    assert_eq!(
        map_x11_window_type(Some(WmWindowType::Utility), false, false, false),
        WindowType::Utility
    );
    assert_eq!(
        map_x11_window_type(Some(WmWindowType::DropdownMenu), false, false, false),
        WindowType::Popup
    );
    assert_eq!(
        map_x11_window_type(Some(WmWindowType::PopupMenu), false, false, false),
        WindowType::Popup
    );
    assert_eq!(
        map_x11_window_type(Some(WmWindowType::Tooltip), false, false, false),
        WindowType::Popup
    );
    assert_eq!(
        map_x11_window_type(Some(WmWindowType::Splash), false, false, false),
        WindowType::Splash
    );
    assert_eq!(
        map_x11_window_type(Some(WmWindowType::Toolbar), false, false, false),
        WindowType::Toolbar
    );

    // Modal, transient, or fixed-size normal windows synthesize `WindowType::Dialog`.
    assert_eq!(
        map_x11_window_type(Some(WmWindowType::Normal), true, false, false),
        WindowType::Dialog
    );
    assert_eq!(
        map_x11_window_type(None, false, true, false),
        WindowType::Dialog
    );
    assert_eq!(
        map_x11_window_type(Some(WmWindowType::Normal), false, false, true),
        WindowType::Dialog
    );
}

#[test]
fn x11_window_rules_match_instance_role_and_is_xwayland() {
    let kdl = r#"
        window-rule {
            match instance="^feh$" is-xwayland=#true
            floating #true
        }
        window-rule {
            match role="^dialog$" is-xwayland=#true
            floating #true
            workspace "2"
        }
        window-rule {
            match class="^steam$" is-xwayland=#true
            workspace "5"
        }
    "#;

    let config =
        parse_and_validate("test.kdl", kdl).expect("KDL window-rules must parse and validate");
    let mut core = State::new(config.to_core_config());
    core.set_static_rules(config.static_window_rules());
    let _ = core.on_monitor_added(
        "DP-1".into(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );

    let feh_meta = build_x11_window_meta(&X11MetaInput {
        class: Some("feh"),
        instance: Some("feh"),
        title: Some("photo.png"),
        role: None,
        wm_window_type: Some(WmWindowType::Normal),
        is_modal: false,
        transient_for: None,
        is_fixed_size: false,
    });
    let (feh_id, _) = core.on_window_pending(feh_meta);
    assert!(
        core.windows[feh_id].floating,
        "instance=\"feh\" + is-xwayland=#true rule must float the X11 window"
    );

    let dialog_meta = build_x11_window_meta(&X11MetaInput {
        class: Some("Farge"),
        instance: Some("farge"),
        title: Some("Color Picker"),
        role: Some("dialog"),
        wm_window_type: Some(WmWindowType::Normal),
        is_modal: false,
        transient_for: None,
        is_fixed_size: false,
    });
    let (dialog_id, _) = core.on_window_pending(dialog_meta);
    assert!(core.windows[dialog_id].floating);
    let dialog_ws = core.windows[dialog_id].workspace.unwrap();
    assert_eq!(core.workspaces[dialog_ws].name, "2");

    let steam_meta = build_x11_window_meta(&X11MetaInput {
        class: Some("steam"),
        instance: Some("steam"),
        title: Some("Steam"),
        role: None,
        wm_window_type: Some(WmWindowType::Normal),
        is_modal: false,
        transient_for: None,
        is_fixed_size: false,
    });
    let (steam_id, _) = core.on_window_pending(steam_meta);
    assert!(!core.windows[steam_id].floating);
    let steam_ws = core.windows[steam_id].workspace.unwrap();
    assert_eq!(core.workspaces[steam_ws].name, "5");
}

#[derive(Default)]
struct MinimalWaylandClient {
    compositor: Option<WlCompositor>,
    wm_base: Option<XdgWmBase>,
    close_received: bool,
}

impl Dispatch<WlRegistry, ()> for MinimalWaylandClient {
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
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                _ => {}
            }
        }
    }
}

delegate_noop!(MinimalWaylandClient: ignore WlCompositor);
delegate_noop!(MinimalWaylandClient: ignore WlSurface);

impl Dispatch<XdgWmBase, ()> for MinimalWaylandClient {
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

impl Dispatch<XdgSurface, ()> for MinimalWaylandClient {
    fn event(
        _: &mut Self,
        xdg_surface: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surface.ack_configure(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for MinimalWaylandClient {
    fn event(
        state: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, xdg_toplevel::Event::Close) {
            state.close_received = true;
        }
    }
}

#[test]
fn managed_window_wayland_dispatch_and_close() {
    let mut compositor = HeadlessCompositor::new(leaf_config::Config::default());
    compositor.add_output("HEADLESS-1", (1920, 1080), 1.0, (0, 0));

    let client_stream = compositor.connect_client().expect("connect client");
    let conn = Connection::from_socket(client_stream).expect("from_socket");
    let mut eq = conn.new_event_queue::<MinimalWaylandClient>();
    let qh = eq.handle();
    let mut client = MinimalWaylandClient::default();

    let _registry = conn.display().get_registry(&qh, ());
    conn.flush().unwrap();
    for _ in 0..4 {
        compositor.dispatch();
        let _ = eq.dispatch_pending(&mut client);
        if let Some(guard) = conn.prepare_read() {
            let _ = guard.read();
        }
        let _ = eq.dispatch_pending(&mut client);
    }

    let surface = client
        .compositor
        .as_ref()
        .expect("wl_compositor bound")
        .create_surface(&qh, ());
    let xdg_surface = client
        .wm_base
        .as_ref()
        .expect("xdg_wm_base bound")
        .get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();
    conn.flush().unwrap();

    for _ in 0..5 {
        compositor.dispatch();
        if let Some(guard) = conn.prepare_read() {
            let _ = guard.read();
        }
        let _ = eq.dispatch_pending(&mut client);
    }

    assert_eq!(compositor.state().mapped_windows.len(), 1);
    let (&win_id, managed) = compositor.state().mapped_windows.iter().next().unwrap();
    assert!(matches!(managed, ManagedWindow::Wayland(_)));
    assert!(!managed.is_x11());
    assert!(managed.toplevel().is_some());
    assert!(managed.x11_surface().is_none());
    assert!(managed.wl_surface().is_some());
    assert!(managed.alive());

    compositor
        .state_mut()
        .apply_core_action(CoreAction::Close {
            target: Some(NodeSelector::Window(win_id)),
        })
        .expect("close action succeeds");

    for _ in 0..5 {
        compositor.dispatch();
        if let Some(guard) = conn.prepare_read() {
            let _ = guard.read();
        }
        let _ = eq.dispatch_pending(&mut client);
    }
    assert!(
        client.close_received,
        "ManagedWindow::send_close must deliver xdg_toplevel.close"
    );
}

#[test]
fn xwayland_bringup_smoke_test() {
    if !Path::new("/usr/bin/Xwayland").exists() {
        eprintln!("skipping xwayland_bringup_smoke_test: /usr/bin/Xwayland not found");
        return;
    }

    let mut compositor = HeadlessCompositor::new(leaf_config::Config::default());
    compositor.add_output("HEADLESS-1", (3840, 2160), 1.5, (0, 0));

    let display_num = compositor
        .state_mut()
        .start_xwayland()
        .expect("XWayland::spawn must succeed when /usr/bin/Xwayland is installed");
    assert_eq!(compositor.state().xwayland_display, Some(display_num));

    let deadline = Instant::now() + Duration::from_secs(5);
    while compositor.state().xwm.is_none() && Instant::now() < deadline {
        compositor.dispatch();
        std::thread::sleep(Duration::from_millis(20));
    }

    assert!(
        compositor.state().xwm.is_some(),
        "X11Wm must become ready after XWayland::spawn on DISPLAY=:{display_num}"
    );
    let client = compositor
        .state()
        .xwayland_client
        .as_ref()
        .expect("xwayland_client must be tracked");
    let client_scale = compositor
        .state()
        .client_compositor_state(client)
        .client_scale();
    assert!(
        (client_scale - 1.5).abs() < f64::EPSILON,
        "XWayland Auto client_scale on 1.5x output must be 1.5 (got {client_scale})"
    );

    // Off-main-thread RESOURCE_MANAGER updater must write Xft.dpi: 144 without blocking.
    let dpi_deadline = Instant::now() + Duration::from_secs(5);
    let mut observed_rm = String::new();
    while Instant::now() < dpi_deadline {
        compositor.dispatch();
        if let Some(rm) = read_x11_resource_manager(display_num) {
            observed_rm = rm;
            if observed_rm.contains("Xft.dpi:\t144") {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        observed_rm.contains("Xft.dpi:\t144"),
        "expected Xft.dpi:\\t144 in RESOURCE_MANAGER, got {observed_rm:?}"
    );

    // Disable respawn before teardown so dropping compositor cleanly shuts down XWayland.
    compositor.state_mut().xwayland_enabled = false;
}

fn read_x11_resource_manager(display_num: u32) -> Option<String> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
    use x11rb::rust_connection::RustConnection;

    let (conn, screen_num) = RustConnection::connect(Some(&format!(":{display_num}"))).ok()?;
    let root = conn.setup().roots[screen_num].root;
    let reply = conn
        .get_property(
            false,
            root,
            AtomEnum::RESOURCE_MANAGER,
            AtomEnum::STRING,
            0,
            u32::MAX / 4,
        )
        .ok()?
        .reply()
        .ok()?;
    Some(String::from_utf8_lossy(&reply.value).into_owned())
}

#[test]
fn floating_x11_configure_request_roundtrip_stability() {
    let mut cfg = leaf_config::Config::default().to_core_config();
    cfg.border_width = 2;
    let mut core = State::new(cfg);

    let mon_geom = Rect::new(1920, 0, 1920, 1080);
    let workarea = Rect::new(1920, 32, 1920, 1048);
    let (mid, _) = core.on_monitor_added("DP-2".into(), mon_geom, workarea);

    let meta = build_x11_window_meta(&X11MetaInput {
        class: Some("feh"),
        instance: Some("feh"),
        title: Some("preview"),
        role: None,
        wm_window_type: Some(WmWindowType::Dialog),
        is_modal: false,
        transient_for: None,
        is_fixed_size: false,
    });
    let (wid, _) = core.on_window_pending(meta);
    let _ = core.apply_event(CoreEvent::WindowActivated { window_id: wid });
    assert!(core.windows[wid].floating);

    // Place window at a known workspace-local frame rect and compute its global content rect.
    let initial_local = Rect::new(100, 80, 604, 404);
    core.apply(CoreAction::SetFloatingRect {
        window_id: wid,
        rect: initial_local,
    })
    .unwrap();
    let layout_before = compute_layout(&core, mid).unwrap();
    let fl_before = layout_before
        .floating
        .iter()
        .find(|f| f.window_id == wid)
        .unwrap();
    assert_eq!(fl_before.frame_rect, Rect::new(2020, 112, 604, 404));
    assert_eq!(fl_before.content_rect, Rect::new(2022, 114, 600, 400));

    // Simulate X11 client echoing back its own global content rect in a ConfigureRequest:
    // roundtrip must produce the exact same local frame rect (zero drift, zero border shrink).
    let roundtrip_local = x11_configure_request_to_local_floating_rect(
        core.windows[wid].floating_rect,
        workarea,
        core.config.border_width,
        Some(fl_before.content_rect.x),
        Some(fl_before.content_rect.y),
        Some(fl_before.content_rect.width as u32),
        Some(fl_before.content_rect.height as u32),
    );
    assert_eq!(roundtrip_local, initial_local);

    // Simulate X11 client requesting a partial resize (width/height only, x/y = None).
    let resized_local = x11_configure_request_to_local_floating_rect(
        roundtrip_local,
        workarea,
        core.config.border_width,
        None,
        None,
        Some(800),
        Some(500),
    );
    assert_eq!(resized_local, Rect::new(100, 80, 804, 504));
    core.apply(CoreAction::SetFloatingRect {
        window_id: wid,
        rect: resized_local,
    })
    .unwrap();
    let layout_after = compute_layout(&core, mid).unwrap();
    let fl_after = layout_after
        .floating
        .iter()
        .find(|f| f.window_id == wid)
        .unwrap();
    assert_eq!(fl_after.content_rect, Rect::new(2022, 114, 800, 500));
}

#[test]
fn xwayland_override_redirect_position_and_hit_test() {
    use leaf::input::pointer;
    use leaf::render::{self, LeafRenderElement};
    use smithay::backend::renderer::element::Element;
    use smithay::utils::{Point, Scale};
    use x11rb::COPY_DEPTH_FROM_PARENT;
    use x11rb::connection::Connection as X11Connection;
    use x11rb::protocol::xproto::{
        ConfigureWindowAux, ConnectionExt as _, CreateGCAux, CreateWindowAux, Rectangle as X11Rect,
        WindowClass,
    };
    use x11rb::rust_connection::RustConnection;

    if !Path::new("/usr/bin/Xwayland").exists() {
        eprintln!(
            "skipping xwayland_override_redirect_position_and_hit_test: /usr/bin/Xwayland not found"
        );
        return;
    }

    let mut compositor = HeadlessCompositor::new(leaf_config::Config::default());
    let mid = compositor.add_output("HEADLESS-1", (3840, 2160), 1.5, (100, 50));

    let display_num = compositor
        .state_mut()
        .start_xwayland()
        .expect("XWayland::spawn must succeed");

    let deadline = Instant::now() + Duration::from_secs(5);
    while compositor.state().xwm.is_none() && Instant::now() < deadline {
        compositor.dispatch();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        compositor.state().xwm.is_some(),
        "X11Wm must become ready on DISPLAY=:{display_num}"
    );

    let (x11_conn, screen_num) = RustConnection::connect(Some(&format!(":{display_num}")))
        .expect("connect X11 client to XWayland");
    let screen = &x11_conn.setup().roots[screen_num];

    // Output is at 1.5x scale with Auto policy, so XWayland runs at client_scale = 1.5.
    // X11 coordinates (780, 345) size (300, 240) correspond to logical (520, 230) size (200, 160).
    let xid = x11_conn.generate_id().expect("allocate X11 window ID");
    let gc = x11_conn.generate_id().expect("allocate X11 GC ID");
    x11_conn
        .create_window(
            COPY_DEPTH_FROM_PARENT,
            xid,
            screen.root,
            780,
            345,
            300,
            240,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new()
                .background_pixel(screen.white_pixel)
                .override_redirect(1),
        )
        .expect("create override-redirect window");
    x11_conn
        .create_gc(gc, xid, &CreateGCAux::new().foreground(screen.black_pixel))
        .expect("create GC");
    x11_conn.map_window(xid).expect("map OR window");
    x11_conn
        .poly_fill_rectangle(
            xid,
            gc,
            &[X11Rect {
                x: 0,
                y: 0,
                width: 300,
                height: 240,
            }],
        )
        .expect("draw into OR window");
    x11_conn.flush().expect("flush X11 requests");

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        compositor.dispatch();
        let ready = compositor
            .state()
            .override_redirect_windows
            .iter()
            .any(|w| w.window_id() == xid && w.is_mapped() && w.wl_surface().is_some());
        if ready {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    let or_win = compositor
        .state()
        .override_redirect_windows
        .iter()
        .find(|w| w.window_id() == xid)
        .cloned()
        .expect("override-redirect window must be tracked");
    assert!(or_win.is_mapped());
    assert!(
        or_win.wl_surface().is_some(),
        "override-redirect window must have an associated wl_surface"
    );

    let cfg_geo = or_win.last_configure();
    assert_eq!(cfg_geo.loc, Point::from((520, 230)));
    assert_eq!(cfg_geo.size, (200, 160).into());

    // Hit-testing at the popup's global logical coordinates must hit it; monitor top-left must NOT.
    let hit_inside = pointer::hit_test(compositor.state(), Point::from((530.0, 240.0)))
        .expect("hit_test inside OR popup");
    assert!(hit_inside.is_popup);
    assert_eq!(
        hit_inside.surface.expect("OR hit surface").1,
        Point::from((520.0, 230.0))
    );

    let hit_top_left = pointer::hit_test(compositor.state(), Point::from((110.0, 60.0)));
    assert!(
        hit_top_left.is_none_or(|h| !h.is_popup),
        "OR popup must not be hit-tested at monitor top-left"
    );

    // Verify render element placement & native 1:1 physical size at 1.5x scale:
    // physical origin = ((520 - 100) * 1.5, (230 - 50) * 1.5) = (630, 270), size = (300, 240).
    let mut renderer = common::create_offscreen_renderer();
    let layout = compute_layout(&compositor.state().core, mid).unwrap();
    let elements =
        render::assemble_output_elements(&mut renderer, compositor.state_mut(), mid, Some(&layout));
    let or_elem_geo = elements.iter().find_map(|elem| match elem {
        LeafRenderElement::Surface(surf) => Some(surf.geometry(Scale::from(1.5))),
        _ => None,
    });
    assert_eq!(
        or_elem_geo.map(|g| g.loc),
        Some(Point::from((630, 270))),
        "OR popup must render at output-relative scaled position (630, 270), not top-left (0, 0)"
    );
    assert_eq!(
        or_elem_geo.map(|g| g.size),
        Some((300, 240).into()),
        "OR popup must render at native 1:1 physical size (300, 240) under client_scale=1.5"
    );

    // Reposition the override-redirect popup to X11 (1110, 465) -> logical (740, 310)
    // and verify hit-testing follows the new coordinates.
    x11_conn
        .configure_window(xid, &ConfigureWindowAux::new().x(1110).y(465))
        .expect("move OR window");
    x11_conn.flush().expect("flush X11 configure");

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        compositor.dispatch();
        if or_win.last_configure().loc == Point::from((740, 310)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(or_win.last_configure().loc, Point::from((740, 310)));

    let hit_moved = pointer::hit_test(compositor.state(), Point::from((750.0, 320.0)))
        .expect("hit_test inside moved OR popup");
    assert!(hit_moved.is_popup);
    let (or_target, or_origin) = hit_moved.surface.expect("moved OR hit surface");
    assert!(
        matches!(or_target, PointerFocusTarget::X11(_)),
        "X11 override-redirect hit must resolve to PointerFocusTarget::X11"
    );
    assert_eq!(or_origin, Point::from((740.0, 310.0)));

    let hit_old = pointer::hit_test(compositor.state(), Point::from((530.0, 240.0)));
    assert!(
        hit_old.is_none_or(|h| !h.is_popup),
        "OR popup must no longer be hit at its previous coordinates"
    );

    compositor.state_mut().xwayland_enabled = false;
}

#[test]
fn xwayland_pointer_focus_target_routes_managed_x11_window() {
    use leaf::input::pointer;
    use smithay::backend::input::InputTime;
    use smithay::utils::Point;
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{ConnectionExt as _, CreateWindowAux, WindowClass};
    use x11rb::rust_connection::RustConnection;

    if !Path::new("/usr/bin/Xwayland").exists() {
        eprintln!(
            "skipping xwayland_pointer_focus_target_routes_managed_x11_window: /usr/bin/Xwayland not found"
        );
        return;
    }

    let mut compositor = HeadlessCompositor::new(leaf_config::Config::default());
    compositor.add_output("DP-1", (1280, 720), 1.0, (0, 0));
    let display_num = compositor
        .state_mut()
        .start_xwayland()
        .expect("XWayland spawn failed");

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        compositor.dispatch();
        if compositor.state().xwm.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        compositor.state().xwm.is_some(),
        "X11Wm did not become ready within 5s"
    );

    let display_name = format!(":{display_num}");
    let (x11_conn, screen_num) =
        RustConnection::connect(Some(&display_name)).expect("connect to XWayland display");
    let screen = &x11_conn.setup().roots[screen_num];
    let xid = x11_conn.generate_id().expect("generate X11 window id");
    x11_conn
        .create_window(
            screen.root_depth,
            xid,
            screen.root,
            0,
            0,
            640,
            480,
            0,
            WindowClass::INPUT_OUTPUT,
            screen.root_visual,
            &CreateWindowAux::new(),
        )
        .expect("create managed X11 window");
    x11_conn.map_window(xid).expect("map managed X11 window");
    x11_conn.flush().expect("flush X11 map");

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        compositor.dispatch();
        if let Some(&wid) = compositor.state().x11_window_to_window.get(&xid)
            && compositor
                .state()
                .mapped_windows
                .get(&wid)
                .and_then(ManagedWindow::wl_surface)
                .is_some()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let wid = *compositor
        .state()
        .x11_window_to_window
        .get(&xid)
        .expect("managed X11 window must be registered");

    let hit = pointer::hit_test(compositor.state(), Point::from((320.0, 240.0)))
        .expect("hit_test inside managed X11 window");
    assert_eq!(hit.window_id, Some(wid));
    assert!(
        matches!(hit.surface, Some((PointerFocusTarget::X11(_), _))),
        "managed X11 window hit must resolve to PointerFocusTarget::X11 for DndFocus/XWmDnd"
    );

    pointer::handle_pointer_motion_at(
        compositor.state_mut(),
        Point::from((320.0, 240.0)),
        InputTime::from_millis(10),
    );
    let focus = compositor
        .state()
        .seat
        .get_pointer()
        .and_then(|p| p.current_focus());
    assert!(
        matches!(focus, Some(PointerFocusTarget::X11(ref x11)) if x11.window_id() == xid),
        "seat pointer focus must hold PointerFocusTarget::X11 for managed X11 window"
    );

    compositor.state_mut().xwayland_enabled = false;
}

fn wait_for_resource_manager_dpi(
    compositor: &mut HeadlessCompositor,
    display_num: u32,
    expected_dpi: u32,
) {
    let needle = format!("Xft.dpi:\t{expected_dpi}");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut last = String::new();
    while Instant::now() < deadline {
        compositor.dispatch();
        if let Some(rm) = read_x11_resource_manager(display_num) {
            last = rm;
            if last.contains(&needle) {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for `{needle}` in RESOURCE_MANAGER; last observed: {last:?}");
}

#[test]
fn xwayland_hidpi_scale_updates_on_output_change_and_config_reload() {
    use leaf::config_reload;
    use smithay::utils::Transform;

    if !Path::new("/usr/bin/Xwayland").exists() {
        eprintln!(
            "skipping xwayland_hidpi_scale_updates_on_output_change_and_config_reload: /usr/bin/Xwayland not found"
        );
        return;
    }

    let mut compositor = HeadlessCompositor::new(leaf_config::Config::default());
    let dp1 = compositor.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let display_num = compositor
        .state_mut()
        .start_xwayland()
        .expect("XWayland::spawn must succeed");

    let deadline = Instant::now() + Duration::from_secs(5);
    while compositor.state().xwm.is_none() && Instant::now() < deadline {
        compositor.dispatch();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(compositor.state().xwm.is_some());

    let client_scale = |comp: &HeadlessCompositor| {
        let client = comp.state().xwayland_client.as_ref().unwrap();
        comp.state().client_compositor_state(client).client_scale()
    };

    // Initial 1.0x output with Auto policy -> client_scale = 1.0, Xft.dpi = 96.
    assert!((client_scale(&compositor) - 1.0).abs() < f64::EPSILON);
    wait_for_resource_manager_dpi(&mut compositor, display_num, 96);

    // Updating DP-1 scale to 2.0x -> client_scale = 2.0, Xft.dpi = 192.
    compositor.state_mut().update_output_geometry(
        dp1,
        (3840, 2160),
        60_000,
        2.0,
        (0, 0),
        Transform::Normal,
    );
    assert!((client_scale(&compositor) - 2.0).abs() < f64::EPSILON);
    wait_for_resource_manager_dpi(&mut compositor, display_num, 192);

    // Adding a 1.5x output and removing the 2.0x output -> client_scale = 1.5, Xft.dpi = 144.
    let _edp1 = compositor.add_output("eDP-1", (2256, 1504), 1.5, (1920, 0));
    assert!((client_scale(&compositor) - 2.0).abs() < f64::EPSILON);
    assert!(compositor.state_mut().remove_output(dp1));
    assert!((client_scale(&compositor) - 1.5).abs() < f64::EPSILON);
    wait_for_resource_manager_dpi(&mut compositor, display_num, 144);

    // Live config reload to `xwayland { scale "integer" }` -> ceil(1.5) = 2.0, Xft.dpi = 192.
    let cfg_integer = parse_and_validate("reload-int.kdl", r#"xwayland { scale "integer" }"#)
        .expect("parse integer scale config");
    config_reload::apply_config(compositor.state_mut(), cfg_integer)
        .expect("apply integer scale config");
    assert!((client_scale(&compositor) - 2.0).abs() < f64::EPSILON);
    wait_for_resource_manager_dpi(&mut compositor, display_num, 192);

    // Live config reload to `xwayland { scale "none" }` -> 1.0, Xft.dpi = 96.
    let cfg_none = parse_and_validate("reload-none.kdl", r#"xwayland { scale "none" }"#)
        .expect("parse none scale config");
    config_reload::apply_config(compositor.state_mut(), cfg_none).expect("apply none scale config");
    assert!((client_scale(&compositor) - 1.0).abs() < f64::EPSILON);
    wait_for_resource_manager_dpi(&mut compositor, display_num, 96);

    // Live config reload to `xwayland { scale 1.5 }` -> 1.5, Xft.dpi = 144.
    let cfg_fixed = parse_and_validate("reload-fixed.kdl", "xwayland { scale 1.5 }")
        .expect("parse fixed scale config");
    config_reload::apply_config(compositor.state_mut(), cfg_fixed)
        .expect("apply fixed scale config");
    assert!((client_scale(&compositor) - 1.5).abs() < f64::EPSILON);
    wait_for_resource_manager_dpi(&mut compositor, display_num, 144);

    // Live config reload to `cursor { theme "Adwaita"; size 32 }` at 1.5x -> Xcursor.size = 48.
    let cfg_cursor = parse_and_validate(
        "reload-cursor.kdl",
        "xwayland { scale 1.5 }\ncursor { theme \"Adwaita\"\nsize 32 }",
    )
    .expect("parse cursor reload config");
    config_reload::apply_config(compositor.state_mut(), cfg_cursor)
        .expect("apply cursor reload config");
    let cursor_deadline = Instant::now() + Duration::from_secs(5);
    let mut last_rm = String::new();
    while Instant::now() < cursor_deadline {
        compositor.dispatch();
        if let Some(rm) = read_x11_resource_manager(display_num) {
            last_rm = rm;
            if last_rm.contains("Xcursor.size:\t48") && last_rm.contains("Xcursor.theme:\tAdwaita")
            {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        last_rm.contains("Xcursor.size:\t48") && last_rm.contains("Xcursor.theme:\tAdwaita"),
        "expected Xcursor.size=48 and Xcursor.theme=Adwaita in RESOURCE_MANAGER, got: {last_rm:?}"
    );

    compositor.state_mut().xwayland_enabled = false;
}

#[test]
fn xwayland_hidpi_offscreen_render_pixel_assertion_at_1_5x_and_2x() {
    use leaf::input::pointer;
    use leaf::render;
    use leaf_config::Color;
    use smithay::backend::allocator::Fourcc;
    use smithay::backend::renderer::damage::OutputDamageTracker;
    use smithay::backend::renderer::gles::GlesRenderbuffer;
    use smithay::backend::renderer::{Bind, ExportMem, Offscreen};
    use smithay::utils::{Buffer, Physical, Point, Rectangle, Size, Transform};
    use x11rb::COPY_DEPTH_FROM_PARENT;
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{
        ConnectionExt as _, CreateGCAux, CreateWindowAux, Rectangle as X11Rect, WindowClass,
    };
    use x11rb::rust_connection::RustConnection;

    if !Path::new("/usr/bin/Xwayland").exists() {
        eprintln!(
            "skipping xwayland_hidpi_offscreen_render_pixel_assertion_at_1_5x_and_2x: /usr/bin/Xwayland not found"
        );
        return;
    }

    let mut renderer = common::create_offscreen_renderer();

    for (scale, phys_w, phys_h) in [(1.5_f64, 900_i32, 600_i32), (2.0_f64, 800_i32, 600_i32)] {
        let mut cfg = leaf_config::Config::default();
        cfg.general.smart_borders = false;
        cfg.theme.border_width = 4;
        cfg.theme.focused_border = Color::from_rgba(0x00, 0x00, 0xFF, 0xFF);
        cfg.general.background = Color::from_rgba(0x10, 0x10, 0x10, 0xFF);

        let mut compositor = HeadlessCompositor::new(cfg);
        let mid = compositor.add_output("HEADLESS-1", (phys_w, phys_h), scale, (0, 0));

        let display_num = compositor
            .state_mut()
            .start_xwayland()
            .expect("XWayland::spawn must succeed");

        let deadline = Instant::now() + Duration::from_secs(5);
        while compositor.state().xwm.is_none() && Instant::now() < deadline {
            compositor.dispatch();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(compositor.state().xwm.is_some());

        let (x11_conn, screen_num) =
            RustConnection::connect(Some(&format!(":{display_num}"))).expect("connect X11 client");
        let screen = &x11_conn.setup().roots[screen_num];
        let xid = x11_conn.generate_id().expect("alloc xid");
        let gc = x11_conn.generate_id().expect("alloc gc");
        x11_conn
            .create_window(
                COPY_DEPTH_FROM_PARENT,
                xid,
                screen.root,
                0,
                0,
                phys_w as u16,
                phys_h as u16,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new().background_pixel(screen.white_pixel),
            )
            .expect("create X11 window");
        x11_conn
            .create_gc(gc, xid, &CreateGCAux::new().foreground(screen.white_pixel))
            .expect("create GC");
        x11_conn.map_window(xid).expect("map X11 window");
        x11_conn
            .poly_fill_rectangle(
                xid,
                gc,
                &[X11Rect {
                    x: 0,
                    y: 0,
                    width: phys_w as u16,
                    height: phys_h as u16,
                }],
            )
            .expect("paint X11 window");
        x11_conn.flush().expect("flush X11");

        // Wait until X11 window is mapped, associated with wl_surface, and has committed a buffer.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut ready_wid = None;
        while Instant::now() < deadline {
            compositor.dispatch();
            if let Some(&wid) = compositor.state().x11_window_to_window.get(&xid)
                && let Some(surface) = compositor
                    .state()
                    .mapped_windows
                    .get(&wid)
                    .and_then(ManagedWindow::wl_surface)
            {
                let has_buf = smithay::wayland::compositor::with_states(&surface, |states| {
                    states
                        .data_map
                        .get::<smithay::backend::renderer::utils::RendererSurfaceStateUserData>()
                        .is_some_and(|d| d.lock().unwrap().buffer_size().is_some())
                });
                if has_buf {
                    ready_wid = Some(wid);
                    break;
                }
            }
            // Repaint after configure so Xwayland commits the resized native-resolution buffer.
            let _ = x11_conn.poly_fill_rectangle(
                xid,
                gc,
                &[X11Rect {
                    x: 0,
                    y: 0,
                    width: phys_w as u16,
                    height: phys_h as u16,
                }],
            );
            let _ = x11_conn.flush();
            std::thread::sleep(Duration::from_millis(20));
        }
        let wid = ready_wid.expect("X11 window must commit a buffer");

        // Verify pointer hit-test at logical center hits PointerFocusTarget::X11.
        let logical_w = (f64::from(phys_w) / scale).round();
        let logical_h = (f64::from(phys_h) / scale).round();
        let hit = pointer::hit_test(
            compositor.state(),
            Point::from((logical_w / 2.0, logical_h / 2.0)),
        )
        .expect("hit_test at logical center");
        assert_eq!(hit.window_id, Some(wid));
        assert!(matches!(hit.surface, Some((PointerFocusTarget::X11(_), _))));

        // Render offscreen at physical resolution and assert crisp border + full white content.
        let layout = compute_layout(&compositor.state().core, mid).unwrap();
        let elements = render::assemble_output_elements(
            &mut renderer,
            compositor.state_mut(),
            mid,
            Some(&layout),
        );
        let fb_size: Size<i32, Buffer> = (phys_w, phys_h).into();
        let mut rbo: GlesRenderbuffer = renderer
            .create_buffer(Fourcc::Abgr8888, fb_size)
            .expect("create offscreen renderbuffer");
        let mut target = renderer
            .bind(&mut rbo)
            .expect("bind offscreen renderbuffer");
        let mut tracker = OutputDamageTracker::new(
            Size::<i32, Physical>::from((phys_w, phys_h)),
            scale,
            Transform::Normal,
        );
        tracker
            .render_output(
                &mut renderer,
                &mut target,
                0,
                &elements,
                [0.0, 0.0, 0.0, 1.0],
            )
            .expect("render offscreen XWayland frame");
        let region = Rectangle::from_size(fb_size);
        let mapping = renderer
            .copy_framebuffer(&target, region, Fourcc::Abgr8888)
            .expect("copy framebuffer");
        let pixels = renderer.map_texture(&mapping).expect("map texture");

        let pixel_at = |x: i32, y: i32| -> [u8; 4] {
            let idx = ((y * phys_w + x) * 4) as usize;
            [
                pixels[idx],
                pixels[idx + 1],
                pixels[idx + 2],
                pixels[idx + 3],
            ]
        };

        // Top-left border pixel (1, 1) must be focused border blue (#0000FF).
        let border_px = pixel_at(1, 1);
        assert_eq!(
            border_px,
            [0x00, 0x00, 0xFF, 0xFF],
            "scale={scale}: expected blue border at (1, 1), got {border_px:?}"
        );

        // Center and near-bottom-right interior pixels must be white (0xFF, 0xFF, 0xFF) —
        // proving the X11 buffer rendered at full native HiDPI resolution without 1/scale shrink!
        let center_px = pixel_at(phys_w / 2, phys_h / 2);
        assert_eq!(
            center_px,
            [0xFF, 0xFF, 0xFF, 0xFF],
            "scale={scale}: expected white X11 content at center, got {center_px:?}"
        );
        let border_phys = (4.0 * scale).round() as i32;
        let far_px = pixel_at(phys_w - border_phys - 4, phys_h - border_phys - 4);
        assert_eq!(
            far_px,
            [0xFF, 0xFF, 0xFF, 0xFF],
            "scale={scale}: expected white X11 content near bottom-right corner ({}, {}), got {far_px:?}",
            phys_w - border_phys - 4,
            phys_h - border_phys - 4
        );

        compositor.state_mut().xwayland_enabled = false;
    }
}

#[test]
fn xwayland_fixed_size_floating_windows_match_borders_and_geometry() {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{
        AtomEnum, ConnectionExt as _, CreateWindowAux, PropMode, WindowClass,
    };
    use x11rb::wrapper::ConnectionExt as _;

    if !Path::new("/usr/bin/Xwayland").exists() {
        eprintln!(
            "skipping xwayland_fixed_size_floating_windows_match_borders_and_geometry: /usr/bin/Xwayland not found"
        );
        return;
    }

    let cfg = parse_and_validate(
        "x11-fixed-float.kdl",
        r#"
general {
    default-floating-size width=800 height=600
}
theme {
    border-width 2
}
window-rule {
    match window-type="dialog"
    floating #true
}
"#,
    )
    .expect("parse config");

    let mut compositor = HeadlessCompositor::new(cfg);
    compositor.add_output("DP-1", (2560, 1080), 1.0, (0, 0));
    let display_num = compositor
        .state_mut()
        .start_xwayland()
        .expect("XWayland::spawn must succeed");

    let deadline = Instant::now() + Duration::from_secs(5);
    while compositor.state().xwm.is_none() && Instant::now() < deadline {
        compositor.dispatch();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(compositor.state().xwm.is_some());

    let (conn, screen_num) = x11rb::connect(Some(&format!(":{display_num}")))
        .expect("connect X11 test client to XWayland");
    let root = conn.setup().roots[screen_num].root;

    // Create two fixed-size X11 windows: one smaller than 800x600 (650x375 splash)
    // and one wider than 800x600 (1280x540).
    let spawn_fixed = |w: u16, h: u16, title: &str| -> u32 {
        let xid = conn.generate_id().expect("alloc xid");
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            xid,
            root,
            0,
            0,
            w,
            h,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new(),
        )
        .expect("create_window");
        conn.change_property8(
            PropMode::REPLACE,
            xid,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            title.as_bytes(),
        )
        .expect("set WM_NAME");
        // ICCCM WM_SIZE_HINTS (18 u32s): flags = PMinSize (1<<4) | PMaxSize (1<<5) = 0x30.
        let mut hints = [0u32; 18];
        hints[0] = (1 << 4) | (1 << 5);
        hints[5] = u32::from(w);
        hints[6] = u32::from(h);
        hints[7] = u32::from(w);
        hints[8] = u32::from(h);
        conn.change_property32(
            PropMode::REPLACE,
            xid,
            AtomEnum::WM_NORMAL_HINTS,
            AtomEnum::WM_SIZE_HINTS,
            &hints,
        )
        .expect("set WM_NORMAL_HINTS");
        conn.map_window(xid).expect("map_window");
        conn.flush().expect("flush");
        xid
    };

    let splash_xid = spawn_fixed(650, 375, "SplashScreen");
    let wide_xid = spawn_fixed(1280, 540, "FixedWide");

    let map_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < map_deadline {
        compositor.dispatch();
        let splash_ok = compositor
            .state()
            .x11_window_to_window
            .get(&splash_xid)
            .and_then(|&wid| compositor.state().core.windows.get(wid))
            .is_some_and(|w| w.floating_rect.width == 654 && w.floating_rect.height == 379);
        let wide_ok = compositor
            .state()
            .x11_window_to_window
            .get(&wide_xid)
            .and_then(|&wid| compositor.state().core.windows.get(wid))
            .is_some_and(|w| w.floating_rect.width == 1284 && w.floating_rect.height == 544);
        if splash_ok && wide_ok {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let splash_wid = *compositor
        .state()
        .x11_window_to_window
        .get(&splash_xid)
        .expect("splash window mapped");
    let splash_win = &compositor.state().core.windows[splash_wid];
    assert!(splash_win.floating);
    assert_eq!(splash_win.floating_rect.width, 654);
    assert_eq!(splash_win.floating_rect.height, 379);

    let wide_wid = *compositor
        .state()
        .x11_window_to_window
        .get(&wide_xid)
        .expect("wide window mapped");
    let wide_win = &compositor.state().core.windows[wide_wid];
    assert!(wide_win.floating);
    assert_eq!(wide_win.floating_rect.width, 1284);
    assert_eq!(wide_win.floating_rect.height, 544);

    compositor.state_mut().xwayland_enabled = false;
}

#[test]
fn xwayland_no_input_window_does_not_steal_focus_while_globally_active_does() {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{
        AtomEnum, ConnectionExt as _, CreateWindowAux, PropMode, WindowClass,
    };
    use x11rb::wrapper::ConnectionExt as _;

    if !Path::new("/usr/bin/Xwayland").exists() {
        eprintln!(
            "skipping xwayland_no_input_window_does_not_steal_focus_while_globally_active_does: /usr/bin/Xwayland not found"
        );
        return;
    }

    let mut compositor = HeadlessCompositor::new(leaf_config::Config::default());
    compositor.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let display_num = compositor
        .state_mut()
        .start_xwayland()
        .expect("XWayland::spawn must succeed");

    let deadline = Instant::now() + Duration::from_secs(5);
    while compositor.state().xwm.is_none() && Instant::now() < deadline {
        compositor.dispatch();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(compositor.state().xwm.is_some());

    let (conn, screen_num) = x11rb::connect(Some(&format!(":{display_num}")))
        .expect("connect X11 test client to XWayland");
    let root = conn.setup().roots[screen_num].root;

    let wm_protocols_atom = conn
        .intern_atom(false, b"WM_PROTOCOLS")
        .expect("intern WM_PROTOCOLS")
        .reply()
        .expect("WM_PROTOCOLS reply")
        .atom;
    let wm_take_focus_atom = conn
        .intern_atom(false, b"WM_TAKE_FOCUS")
        .expect("intern WM_TAKE_FOCUS")
        .reply()
        .expect("WM_TAKE_FOCUS reply")
        .atom;

    let spawn_win = |title: &str, input_hint: Option<bool>, take_focus: bool| -> u32 {
        let xid = conn.generate_id().expect("alloc xid");
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            xid,
            root,
            0,
            0,
            400,
            300,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new(),
        )
        .expect("create_window");
        conn.change_property8(
            PropMode::REPLACE,
            xid,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            title.as_bytes(),
        )
        .expect("set WM_NAME");
        if let Some(accepts_input) = input_hint {
            // ICCCM WM_HINTS (9 u32s): flags = InputHint (1<<0), input = 0 or 1.
            let mut wm_hints = [0u32; 9];
            wm_hints[0] = 1;
            wm_hints[1] = u32::from(accepts_input);
            conn.change_property32(
                PropMode::REPLACE,
                xid,
                AtomEnum::WM_HINTS,
                AtomEnum::WM_HINTS,
                &wm_hints,
            )
            .expect("set WM_HINTS");
        }
        if take_focus {
            conn.change_property32(
                PropMode::REPLACE,
                xid,
                wm_protocols_atom,
                AtomEnum::ATOM,
                &[wm_take_focus_atom],
            )
            .expect("set WM_PROTOCOLS");
        }
        conn.map_window(xid).expect("map_window");
        conn.flush().expect("flush");
        xid
    };

    let wait_mapped = |comp: &mut HeadlessCompositor, xid: u32| -> leaf_core::WindowId {
        let dl = Instant::now() + Duration::from_secs(5);
        while Instant::now() < dl {
            comp.dispatch();
            if let Some(&wid) = comp.state().x11_window_to_window.get(&xid) {
                return wid;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("timed out waiting for X11 window {xid:#x} to map");
    };

    // 1. Normal passive window takes initial focus.
    let normal_xid = spawn_win("Normal", None, false);
    let normal_wid = wait_mapped(&mut compositor, normal_xid);
    assert_eq!(
        compositor.state().core.derived_focused_window(),
        Some(normal_wid)
    );

    // 2. ICCCM No-Input window (`input = false`, no `WM_TAKE_FOCUS`) maps without stealing focus.
    let no_input_xid = spawn_win("NoInputStub", Some(false), false);
    let _no_input_wid = wait_mapped(&mut compositor, no_input_xid);
    assert_eq!(
        compositor.state().core.derived_focused_window(),
        Some(normal_wid),
        "ICCCM No-Input X11 window must not steal focus on map"
    );

    // 3. ICCCM Globally Active window (`input = false`, WITH `WM_TAKE_FOCUS`, e.g. Wine) DOES take focus.
    let wine_like_xid = spawn_win("GloballyActive", Some(false), true);
    let wine_like_wid = wait_mapped(&mut compositor, wine_like_xid);
    assert_eq!(
        compositor.state().core.derived_focused_window(),
        Some(wine_like_wid),
        "ICCCM Globally Active X11 window (WM_TAKE_FOCUS) must still receive focus on map"
    );

    compositor.state_mut().xwayland_enabled = false;
}

#[test]
fn xwayland_floating_window_honors_initial_position_and_clamps_to_workarea() {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{
        AtomEnum, ConnectionExt as _, CreateWindowAux, PropMode, WindowClass,
    };
    use x11rb::wrapper::ConnectionExt as _;

    if !Path::new("/usr/bin/Xwayland").exists() {
        eprintln!(
            "skipping xwayland_floating_window_honors_initial_position_and_clamps_to_workarea: /usr/bin/Xwayland not found"
        );
        return;
    }

    let cfg = parse_and_validate(
        "x11-initial-pos.kdl",
        r#"
general {
    default-floating-size width=800 height=600
}
theme {
    border-width 2
}
window-rule {
    match window-type="dialog"
    floating #true
}
"#,
    )
    .expect("parse config");

    let mut compositor = HeadlessCompositor::new(cfg);
    compositor.add_output("DP-1", (2560, 1080), 1.0, (0, 0));
    let display_num = compositor
        .state_mut()
        .start_xwayland()
        .expect("XWayland::spawn must succeed");

    let deadline = Instant::now() + Duration::from_secs(5);
    while compositor.state().xwm.is_none() && Instant::now() < deadline {
        compositor.dispatch();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(compositor.state().xwm.is_some());

    let (conn, screen_num) = x11rb::connect(Some(&format!(":{display_num}")))
        .expect("connect X11 test client to XWayland");
    let root = conn.setup().roots[screen_num].root;

    let spawn_fixed_at = |x: i16, y: i16, w: u16, h: u16, title: &str| -> u32 {
        let xid = conn.generate_id().expect("alloc xid");
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            xid,
            root,
            x,
            y,
            w,
            h,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new(),
        )
        .expect("create_window");
        conn.change_property8(
            PropMode::REPLACE,
            xid,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            title.as_bytes(),
        )
        .expect("set WM_NAME");
        let mut hints = [0u32; 18];
        hints[0] = (1 << 4) | (1 << 5);
        hints[5] = u32::from(w);
        hints[6] = u32::from(h);
        hints[7] = u32::from(w);
        hints[8] = u32::from(h);
        conn.change_property32(
            PropMode::REPLACE,
            xid,
            AtomEnum::WM_NORMAL_HINTS,
            AtomEnum::WM_SIZE_HINTS,
            &hints,
        )
        .expect("set WM_NORMAL_HINTS");
        conn.map_window(xid).expect("map_window");
        conn.flush().expect("flush");
        xid
    };

    let wait_mapped = |comp: &mut HeadlessCompositor, xid: u32| -> leaf_core::WindowId {
        let dl = Instant::now() + Duration::from_secs(5);
        while Instant::now() < dl {
            comp.dispatch();
            if let Some(&wid) = comp.state().x11_window_to_window.get(&xid) {
                return wid;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("timed out waiting for X11 window {xid:#x} to map");
    };

    // 1. Positioned popup menu (e.g. tray menu at (1892, 40), 133x148) honors requested origin.
    let menu_xid = spawn_fixed_at(1892, 40, 133, 148, "TrayMenu");
    let menu_wid = wait_mapped(&mut compositor, menu_xid);
    assert_eq!(
        compositor.state().core.windows[menu_wid].floating_rect,
        Rect::new(1890, 38, 137, 152)
    );

    // 2. Unpositioned (0, 0) dialog remains centered on the 2560x1080 workarea.
    let centered_xid = spawn_fixed_at(0, 0, 650, 375, "CenteredSplash");
    let centered_wid = wait_mapped(&mut compositor, centered_xid);
    let centered = compositor.state().core.windows[centered_wid].floating_rect;
    assert_eq!(centered.width, 654);
    assert_eq!(centered.height, 379);
    assert!((centered.x + centered.width / 2 - 1280).abs() <= 1);
    assert!((centered.y + centered.height / 2 - 540).abs() <= 1);

    // 3. Off-edge positioned window clamps cleanly inside workarea.
    let clamped_xid = spawn_fixed_at(2500, 1000, 133, 148, "EdgeMenu");
    let clamped_wid = wait_mapped(&mut compositor, clamped_xid);
    assert_eq!(
        compositor.state().core.windows[clamped_wid].floating_rect,
        Rect::new(2560 - 137, 1080 - 152, 137, 152)
    );

    compositor.state_mut().xwayland_enabled = false;
}

#[test]
fn xwayland_zero_opacity_override_redirect_is_not_rendered_offscreen() {
    use leaf::input::pointer;
    use leaf::render;
    use leaf_config::Color;
    use smithay::backend::allocator::Fourcc;
    use smithay::backend::renderer::damage::OutputDamageTracker;
    use smithay::backend::renderer::gles::GlesRenderbuffer;
    use smithay::backend::renderer::{Bind, ExportMem, Offscreen};
    use smithay::utils::{Buffer, Physical, Point, Rectangle, Size, Transform};
    use x11rb::COPY_DEPTH_FROM_PARENT;
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{
        AtomEnum, ConnectionExt as _, CreateGCAux, CreateWindowAux, PropMode, Rectangle as X11Rect,
        WindowClass,
    };
    use x11rb::rust_connection::RustConnection;
    use x11rb::wrapper::ConnectionExt as _;

    if !Path::new("/usr/bin/Xwayland").exists() {
        eprintln!(
            "skipping xwayland_zero_opacity_override_redirect_is_not_rendered_offscreen: /usr/bin/Xwayland not found"
        );
        return;
    }

    let mut renderer = common::create_offscreen_renderer();

    let (phys_w, phys_h) = (400_i32, 300_i32);
    let mut cfg = leaf_config::Config::default();
    cfg.general.background = Color::from_rgba(0x10, 0x20, 0x30, 0xFF);

    let mut compositor = HeadlessCompositor::new(cfg);
    let mid = compositor.add_output("HEADLESS-1", (phys_w, phys_h), 1.0, (0, 0));
    let display_num = compositor
        .state_mut()
        .start_xwayland()
        .expect("XWayland::spawn must succeed");

    let deadline = Instant::now() + Duration::from_secs(5);
    while compositor.state().xwm.is_none() && Instant::now() < deadline {
        compositor.dispatch();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(compositor.state().xwm.is_some());

    let (x11_conn, screen_num) =
        RustConnection::connect(Some(&format!(":{display_num}"))).expect("connect X11 client");
    let screen = &x11_conn.setup().roots[screen_num];
    let opacity_atom = x11_conn
        .intern_atom(false, b"_NET_WM_WINDOW_OPACITY")
        .expect("intern _NET_WM_WINDOW_OPACITY")
        .reply()
        .expect("opacity atom reply")
        .atom;

    let xid = x11_conn.generate_id().expect("alloc xid");
    let gc = x11_conn.generate_id().expect("alloc gc");
    x11_conn
        .create_window(
            COPY_DEPTH_FROM_PARENT,
            xid,
            screen.root,
            100,
            50,
            40,
            40,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new()
                .override_redirect(1)
                .background_pixel(screen.white_pixel),
        )
        .expect("create OR window");
    // Set _NET_WM_WINDOW_OPACITY = 0 (like xembedsniproxy's invisible tray container).
    x11_conn
        .change_property32(
            PropMode::REPLACE,
            xid,
            opacity_atom,
            AtomEnum::CARDINAL,
            &[0u32],
        )
        .expect("set 0 opacity");
    x11_conn
        .create_gc(gc, xid, &CreateGCAux::new().foreground(screen.white_pixel))
        .expect("create GC");
    x11_conn.map_window(xid).expect("map OR window");
    x11_conn
        .poly_fill_rectangle(
            xid,
            gc,
            &[X11Rect {
                x: 0,
                y: 0,
                width: 40,
                height: 40,
            }],
        )
        .expect("paint OR window");
    x11_conn.flush().expect("flush");

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        compositor.dispatch();
        let ready = compositor
            .state()
            .override_redirect_windows
            .iter()
            .find(|w| w.window_id() == xid)
            .and_then(|w| w.wl_surface())
            .is_some_and(|surface| {
                smithay::wayland::compositor::with_states(&surface, |states| {
                    states
                        .data_map
                        .get::<smithay::backend::renderer::utils::RendererSurfaceStateUserData>()
                        .is_some_and(|d| d.lock().unwrap().buffer_size().is_some())
                })
            });
        if ready {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let sample_center = |comp: &mut HeadlessCompositor,
                         rend: &mut smithay::backend::renderer::gles::GlesRenderer|
     -> [u8; 4] {
        let layout = compute_layout(&comp.state().core, mid).unwrap();
        let elements = render::assemble_output_elements(rend, comp.state_mut(), mid, Some(&layout));
        let fb_size: Size<i32, Buffer> = (phys_w, phys_h).into();
        let mut rbo: GlesRenderbuffer = rend
            .create_buffer(Fourcc::Abgr8888, fb_size)
            .expect("create offscreen renderbuffer");
        let mut target = rend.bind(&mut rbo).expect("bind offscreen renderbuffer");
        let mut tracker = OutputDamageTracker::new(
            Size::<i32, Physical>::from((phys_w, phys_h)),
            1.0,
            Transform::Normal,
        );
        tracker
            .render_output(
                rend,
                &mut target,
                0,
                &elements,
                [
                    0x10 as f32 / 255.0,
                    0x20 as f32 / 255.0,
                    0x30 as f32 / 255.0,
                    1.0,
                ],
            )
            .expect("render offscreen frame");
        let mapping = rend
            .copy_framebuffer(&target, Rectangle::from_size(fb_size), Fourcc::Abgr8888)
            .expect("copy framebuffer");
        let pixels = rend.map_texture(&mapping).expect("map texture");
        let idx = ((70 * phys_w + 120) * 4) as usize;
        [
            pixels[idx],
            pixels[idx + 1],
            pixels[idx + 2],
            pixels[idx + 3],
        ]
    };

    // With _NET_WM_WINDOW_OPACITY = 0, the OR window must be completely invisible (background shows through)
    // and must not intercept pointer hit-testing (e.g. xembedsniproxy's invisible container over Waybar).
    let hit_zero = pointer::hit_test(compositor.state(), Point::from((120.0, 70.0)));
    assert!(
        hit_zero.as_ref().is_none_or(|h| h.surface.is_none()),
        "0-opacity OR window must not intercept pointer hit-testing, got {hit_zero:?}"
    );
    let px_zero = sample_center(&mut compositor, &mut renderer);
    assert_eq!(
        px_zero,
        [0x10, 0x20, 0x30, 0xFF],
        "0-opacity OR window must not render over background, got {px_zero:?}"
    );

    // Updating _NET_WM_WINDOW_OPACITY to u32::MAX makes the OR window render solid white.
    x11_conn
        .change_property32(
            PropMode::REPLACE,
            xid,
            opacity_atom,
            AtomEnum::CARDINAL,
            &[u32::MAX],
        )
        .expect("set full opacity");
    x11_conn.flush().expect("flush");
    let op_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < op_deadline {
        compositor.dispatch();
        let opaque = compositor
            .state()
            .override_redirect_windows
            .iter()
            .find(|w| w.window_id() == xid)
            .is_some_and(|w| w.opacity() == Some(u32::MAX));
        if opaque {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let hit_opaque = pointer::hit_test(compositor.state(), Point::from((120.0, 70.0)))
        .expect("full-opacity OR window must be hit-testable");
    assert!(
        matches!(hit_opaque.surface, Some((PointerFocusTarget::X11(ref s), _)) if s.window_id() == xid),
        "full-opacity OR window hit-test must target X11 OR surface"
    );
    let px_full = sample_center(&mut compositor, &mut renderer);
    assert_eq!(
        px_full,
        [0xFF, 0xFF, 0xFF, 0xFF],
        "full-opacity OR window must render solid white, got {px_full:?}"
    );

    compositor.state_mut().xwayland_enabled = false;
}

#[test]
fn xwayland_xshape_empty_input_region_or_window_is_click_through() {
    use leaf::input::pointer;
    use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
    use smithay::utils::Point;
    use smithay::wayland::compositor::{self, RegionAttributes, SurfaceAttributes};
    use x11rb::COPY_DEPTH_FROM_PARENT;
    use x11rb::connection::Connection as _;
    use x11rb::protocol::shape::{self, ConnectionExt as _, SK, SO};
    use x11rb::protocol::xproto::{
        ClipOrdering, ConnectionExt as _, CreateGCAux, CreateWindowAux, Rectangle as X11Rect,
        WindowClass,
    };
    use x11rb::rust_connection::RustConnection;

    if !Path::new("/usr/bin/Xwayland").exists() {
        eprintln!(
            "skipping xwayland_xshape_empty_input_region_or_window_is_click_through: /usr/bin/Xwayland not found"
        );
        return;
    }

    let mut compositor = HeadlessCompositor::new(leaf_config::Config::default());
    compositor.add_output("HEADLESS-1", (800, 600), 1.0, (0, 0));
    let display_num = compositor
        .state_mut()
        .start_xwayland()
        .expect("XWayland::spawn must succeed");

    let deadline = Instant::now() + Duration::from_secs(5);
    while compositor.state().xwm.is_none() && Instant::now() < deadline {
        compositor.dispatch();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(compositor.state().xwm.is_some());

    let (x11_conn, screen_num) =
        RustConnection::connect(Some(&format!(":{display_num}"))).expect("connect X11 client");
    let screen = &x11_conn.setup().roots[screen_num];
    let _ = shape::query_version(&x11_conn)
        .expect("query SHAPE version")
        .reply()
        .expect("SHAPE extension must be supported by Xwayland");

    // 1. Map a managed X11 window underneath that tiles to fill the 800x600 output.
    let under_xid = x11_conn.generate_id().expect("alloc under xid");
    let under_gc = x11_conn.generate_id().expect("alloc under gc");
    x11_conn
        .create_window(
            COPY_DEPTH_FROM_PARENT,
            under_xid,
            screen.root,
            0,
            0,
            400,
            300,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().background_pixel(screen.black_pixel),
        )
        .expect("create underlying window");
    x11_conn
        .create_gc(
            under_gc,
            under_xid,
            &CreateGCAux::new().foreground(screen.black_pixel),
        )
        .expect("create under GC");
    x11_conn.map_window(under_xid).expect("map under window");
    x11_conn.flush().expect("flush");

    let mut under_wid = None;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        compositor.dispatch();
        if let Some(&wid) = compositor.state().x11_window_to_window.get(&under_xid) {
            under_wid = Some(wid);
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let under_wid = under_wid.expect("underlying X11 window must map");

    // 2. Map an override-redirect overlay at (100, 100) 100x100 with a painted buffer.
    let or_xid = x11_conn.generate_id().expect("alloc OR xid");
    let or_gc = x11_conn.generate_id().expect("alloc OR gc");
    x11_conn
        .create_window(
            COPY_DEPTH_FROM_PARENT,
            or_xid,
            screen.root,
            100,
            100,
            100,
            100,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new()
                .override_redirect(1)
                .background_pixel(screen.white_pixel),
        )
        .expect("create OR window");
    x11_conn
        .create_gc(
            or_gc,
            or_xid,
            &CreateGCAux::new().foreground(screen.white_pixel),
        )
        .expect("create OR GC");
    x11_conn.map_window(or_xid).expect("map OR window");
    x11_conn
        .poly_fill_rectangle(
            or_xid,
            or_gc,
            &[X11Rect {
                x: 0,
                y: 0,
                width: 100,
                height: 100,
            }],
        )
        .expect("paint OR window");
    x11_conn.flush().expect("flush");

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        compositor.dispatch();
        let ready = compositor
            .state()
            .override_redirect_windows
            .iter()
            .find(|w| w.window_id() == or_xid)
            .and_then(|w| w.wl_surface())
            .is_some_and(|surface| {
                compositor::with_states(&surface, |states| {
                    states
                        .data_map
                        .get::<RendererSurfaceStateUserData>()
                        .is_some_and(|d| d.lock().unwrap().buffer_size().is_some())
                })
            });
        if ready {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    // With a normal input region, the OR overlay receives pointer hits at (150, 150).
    let hit_normal = pointer::hit_test(compositor.state(), Point::from((150.0, 150.0)))
        .expect("OR overlay with normal input region must be hit");
    assert!(hit_normal.is_popup);
    assert!(
        matches!(hit_normal.surface, Some((PointerFocusTarget::X11(ref s), _)) if s.window_id() == or_xid),
        "expected OR surface hit before empty XShapeInput, got {hit_normal:?}"
    );

    let or_surface = compositor
        .state()
        .override_redirect_windows
        .iter()
        .find(|w| w.window_id() == or_xid)
        .and_then(|w| w.wl_surface())
        .expect("OR window must have a wl_surface");

    // 3. Verify `hit_test_override_redirect` directly with an empty `wl_surface` input region
    //    (always runs, including on older Xwayland < 24.1.0 such as Ubuntu 24.04's 23.2.6).
    compositor::with_states(&or_surface, |states| {
        states
            .cached_state
            .get::<SurfaceAttributes>()
            .current()
            .input_region = Some(RegionAttributes { rects: vec![] });
    });
    let hit_through = pointer::hit_test(compositor.state(), Point::from((150.0, 150.0)))
        .expect("click-through must hit underlying window");
    assert_eq!(
        hit_through.window_id,
        Some(under_wid),
        "OR window with empty input_region must be click-through to the window underneath, got {hit_through:?}"
    );
    assert!(!hit_through.is_popup);

    // Restore the default input region and verify the OR window is hit-testable again.
    compositor::with_states(&or_surface, |states| {
        states
            .cached_state
            .get::<SurfaceAttributes>()
            .current()
            .input_region = None;
    });
    let hit_restored = pointer::hit_test(compositor.state(), Point::from((150.0, 150.0)))
        .expect("OR window with restored input_region must be hit");
    assert!(hit_restored.is_popup);
    assert!(
        matches!(hit_restored.surface, Some((PointerFocusTarget::X11(ref s), _)) if s.window_id() == or_xid),
        "OR window with restored input_region must receive pointer hits again, got {hit_restored:?}"
    );

    // 4. End-to-end X11 `XShapeInput` -> Xwayland -> `wl_surface.set_input_region` check.
    //    Xwayland 24.1.0 (X.Org vendor release `12401000`) added forwarding of X11 `XShapeInput`
    //    regions to `wl_surface.set_input_region`; older releases advertise SHAPE but never send
    //    `set_input_region` to the Wayland compositor.
    const XWAYLAND_INPUT_SHAPE_RELEASE: u32 = 12_401_000;
    if x11_conn.setup().release_number >= XWAYLAND_INPUT_SHAPE_RELEASE {
        // Apply an empty XShapeInput region (click-through overlay).
        x11_conn
            .shape_rectangles(
                SO::SET,
                SK::INPUT,
                ClipOrdering::UNSORTED,
                or_xid,
                0,
                0,
                &[],
            )
            .expect("set empty XShapeInput");
        x11_conn.flush().expect("flush");

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut passed_through = false;
        while Instant::now() < deadline {
            compositor.dispatch();
            if let Some(hit) = pointer::hit_test(compositor.state(), Point::from((150.0, 150.0)))
                && hit.window_id == Some(under_wid)
                && !hit.is_popup
            {
                passed_through = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            passed_through,
            "OR window with empty XShapeInput must be click-through to the window underneath"
        );

        // Restoring a non-empty XShapeInput region makes the OR window hit-testable again.
        x11_conn
            .shape_rectangles(
                SO::SET,
                SK::INPUT,
                ClipOrdering::UNSORTED,
                or_xid,
                0,
                0,
                &[X11Rect {
                    x: 0,
                    y: 0,
                    width: 100,
                    height: 100,
                }],
            )
            .expect("restore XShapeInput");
        x11_conn.flush().expect("flush");

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut restored_hit = false;
        while Instant::now() < deadline {
            compositor.dispatch();
            if let Some(hit) = pointer::hit_test(compositor.state(), Point::from((150.0, 150.0)))
                && hit.is_popup
                && matches!(hit.surface, Some((PointerFocusTarget::X11(ref s), _)) if s.window_id() == or_xid)
            {
                restored_hit = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            restored_hit,
            "OR window with restored XShapeInput must receive pointer hits again"
        );
    } else {
        eprintln!(
            "skipping end-to-end XShapeInput check: Xwayland release_number {} < {XWAYLAND_INPUT_SHAPE_RELEASE} (24.1.0)",
            x11_conn.setup().release_number
        );
    }

    compositor.state_mut().xwayland_enabled = false;
}

#[test]
fn xwayland_floating_and_fullscreen_configure_request_sends_configure_notify() {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::Event as X11Event;
    use x11rb::protocol::xproto::{
        AtomEnum, ConfigureNotifyEvent, ConfigureWindowAux, ConnectionExt as _, CreateWindowAux,
        EventMask, PropMode, StackMode, WindowClass,
    };
    use x11rb::wrapper::ConnectionExt as _;

    if !Path::new("/usr/bin/Xwayland").exists() {
        eprintln!(
            "skipping xwayland_floating_and_fullscreen_configure_request_sends_configure_notify: /usr/bin/Xwayland not found"
        );
        return;
    }

    let cfg = parse_and_validate(
        "x11-configure-notify.kdl",
        r#"
theme {
    border-width 2
}
window-rule {
    match window-type="dialog"
    floating #true
}
"#,
    )
    .expect("parse config");

    let mut compositor = HeadlessCompositor::new(cfg);
    compositor.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let display_num = compositor
        .state_mut()
        .start_xwayland()
        .expect("XWayland::spawn must succeed");

    let deadline = Instant::now() + Duration::from_secs(5);
    while compositor.state().xwm.is_none() && Instant::now() < deadline {
        compositor.dispatch();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(compositor.state().xwm.is_some());

    let (conn, screen_num) = x11rb::connect(Some(&format!(":{display_num}")))
        .expect("connect X11 test client to XWayland");
    let root = conn.setup().roots[screen_num].root;

    let xid = conn.generate_id().expect("alloc xid");
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        xid,
        root,
        200,
        150,
        400,
        300,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new().event_mask(EventMask::STRUCTURE_NOTIFY),
    )
    .expect("create floating X11 window");
    let mut hints = [0u32; 18];
    hints[0] = (1 << 4) | (1 << 5);
    hints[5] = 400;
    hints[6] = 300;
    hints[7] = 400;
    hints[8] = 300;
    conn.change_property32(
        PropMode::REPLACE,
        xid,
        AtomEnum::WM_NORMAL_HINTS,
        AtomEnum::WM_SIZE_HINTS,
        &hints,
    )
    .expect("set fixed WM_NORMAL_HINTS");
    conn.map_window(xid).expect("map_window");
    conn.flush().expect("flush");

    let mut wid = None;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        compositor.dispatch();
        if let Some(&id) = compositor.state().x11_window_to_window.get(&xid) {
            wid = Some(id);
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let wid = wid.expect("floating X11 window must map");
    assert!(compositor.state().core.windows[wid].floating);

    let drain_x11_events = |comp: &mut HeadlessCompositor| {
        for _ in 0..5 {
            comp.dispatch();
            if let Ok(cookie) = conn.get_input_focus() {
                let _ = cookie.reply();
            }
            while let Ok(Some(_)) = conn.poll_for_event() {}
            std::thread::sleep(Duration::from_millis(10));
        }
    };

    let wait_configure_notify_matching = |comp: &mut HeadlessCompositor,
                                          pred: fn(&ConfigureNotifyEvent) -> bool|
     -> Option<ConfigureNotifyEvent> {
        let dl = Instant::now() + Duration::from_secs(3);
        while Instant::now() < dl {
            comp.dispatch();
            while let Ok(Some(ev)) = conn.poll_for_event() {
                if let X11Event::ConfigureNotify(cfg_ev) = ev
                    && cfg_ev.window == xid
                    && pred(&cfg_ev)
                {
                    return Some(cfg_ev);
                }
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        None
    };

    // Wait for initial map ConfigureNotify to settle, then drain any trailing events.
    let _ =
        wait_configure_notify_matching(&mut compositor, |ev| ev.width == 400 && ev.height == 300);
    drain_x11_events(&mut compositor);

    // 1. Reorder-only ConfigureRequest on a floating window must receive synthetic ConfigureNotify.
    conn.configure_window(xid, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))
        .expect("send reorder-only ConfigureRequest");
    conn.flush().expect("flush");
    let reorder_notify = wait_configure_notify_matching(&mut compositor, |_| true)
        .expect("reorder-only ConfigureRequest must produce synthetic ConfigureNotify");
    assert_eq!(reorder_notify.width, 400);
    assert_eq!(reorder_notify.height, 300);
    drain_x11_events(&mut compositor);

    // 2. No-op geometry ConfigureRequest (same rect) must also receive synthetic ConfigureNotify.
    let cur_rect = compositor.state().core.windows[wid].floating_rect;
    let border = compositor.state().core.effective_floating_border_width(wid);
    conn.configure_window(
        xid,
        &ConfigureWindowAux::new()
            .x(cur_rect.x + border)
            .y(cur_rect.y + border)
            .width(u32::try_from(cur_rect.width - 2 * border).unwrap())
            .height(u32::try_from(cur_rect.height - 2 * border).unwrap()),
    )
    .expect("send no-op geometry ConfigureRequest");
    conn.flush().expect("flush");
    let noop_notify = wait_configure_notify_matching(&mut compositor, |_| true)
        .expect("no-op ConfigureRequest must produce synthetic ConfigureNotify");
    assert_eq!(noop_notify.width, 400);
    assert_eq!(noop_notify.height, 300);
    drain_x11_events(&mut compositor);

    // 3. Fullscreen floating window ConfigureRequest must not mutate floating_rect and must
    //    re-assert the fullscreen slot rect via ConfigureNotify.
    let saved_floating_rect = compositor.state().core.windows[wid].floating_rect;
    compositor
        .state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen {
            target: Some(NodeSelector::Window(wid)),
        })
        .expect("enter fullscreen");
    let fs_enter_notify =
        wait_configure_notify_matching(&mut compositor, |ev| ev.width == 1920 && ev.height == 1080)
            .expect("entering fullscreen must send 1920x1080 ConfigureNotify");
    assert_eq!(fs_enter_notify.width, 1920);
    assert_eq!(fs_enter_notify.height, 1080);
    drain_x11_events(&mut compositor);

    conn.configure_window(
        xid,
        &ConfigureWindowAux::new().x(50).y(60).width(320).height(240),
    )
    .expect("send ConfigureRequest while fullscreen");
    conn.flush().expect("flush");
    let fs_reassert = wait_configure_notify_matching(&mut compositor, |_| true)
        .expect("fullscreen ConfigureRequest must re-assert fullscreen slot via ConfigureNotify");
    assert_eq!(fs_reassert.x, 0);
    assert_eq!(fs_reassert.y, 0);
    assert_eq!(fs_reassert.width, 1920);
    assert_eq!(fs_reassert.height, 1080);
    assert_eq!(
        compositor.state().core.windows[wid].floating_rect,
        saved_floating_rect,
        "ConfigureRequest while fullscreen must not mutate floating_rect"
    );

    compositor.state_mut().xwayland_enabled = false;
}

#[test]
fn xwayland_post_map_wm_hints_and_protocols_update_focus_on_activate() {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{
        AtomEnum, ConnectionExt as _, CreateWindowAux, PropMode, WindowClass,
    };
    use x11rb::wrapper::ConnectionExt as _;

    if !Path::new("/usr/bin/Xwayland").exists() {
        eprintln!(
            "skipping xwayland_post_map_wm_hints_and_protocols_update_focus_on_activate: /usr/bin/Xwayland not found"
        );
        return;
    }

    let mut compositor = HeadlessCompositor::new(leaf_config::Config::default());
    compositor.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let display_num = compositor
        .state_mut()
        .start_xwayland()
        .expect("XWayland::spawn must succeed");

    let deadline = Instant::now() + Duration::from_secs(5);
    while compositor.state().xwm.is_none() && Instant::now() < deadline {
        compositor.dispatch();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(compositor.state().xwm.is_some());

    let (conn, screen_num) = x11rb::connect(Some(&format!(":{display_num}")))
        .expect("connect X11 test client to XWayland");
    let root = conn.setup().roots[screen_num].root;

    let wm_protocols_atom = conn
        .intern_atom(false, b"WM_PROTOCOLS")
        .expect("intern WM_PROTOCOLS")
        .reply()
        .expect("WM_PROTOCOLS reply")
        .atom;
    let wm_take_focus_atom = conn
        .intern_atom(false, b"WM_TAKE_FOCUS")
        .expect("intern WM_TAKE_FOCUS")
        .reply()
        .expect("WM_TAKE_FOCUS reply")
        .atom;

    let xid = conn.generate_id().expect("alloc xid");
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        xid,
        root,
        0,
        0,
        400,
        300,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new(),
    )
    .expect("create_window");
    conn.map_window(xid).expect("map_window");
    conn.flush().expect("flush");

    let mut wid = None;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        compositor.dispatch();
        if let Some(&id) = compositor.state().x11_window_to_window.get(&xid) {
            wid = Some(id);
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let wid = wid.expect("X11 window must map");
    assert!(
        compositor.state().core.windows[wid].focus_on_activate,
        "default Passive X11 window starts with focus_on_activate = true"
    );

    let wait_focus_on_activate = |comp: &mut HeadlessCompositor, expected: bool| {
        let dl = Instant::now() + Duration::from_secs(3);
        while Instant::now() < dl {
            comp.dispatch();
            if comp.state().core.windows[wid].focus_on_activate == expected {
                return;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(
            comp.state().core.windows[wid].focus_on_activate,
            expected,
            "timed out waiting for focus_on_activate == {expected}"
        );
    };

    // 1. Setting WM_HINTS.input = false without WM_TAKE_FOCUS switches to WmInputModel::None.
    let mut wm_hints = [0u32; 9];
    wm_hints[0] = 1; // InputHint
    wm_hints[1] = 0; // input = false
    conn.change_property32(
        PropMode::REPLACE,
        xid,
        AtomEnum::WM_HINTS,
        AtomEnum::WM_HINTS,
        &wm_hints,
    )
    .expect("set WM_HINTS.input = false");
    conn.flush().expect("flush");
    wait_focus_on_activate(&mut compositor, false);

    // 2. Adding WM_TAKE_FOCUS to WM_PROTOCOLS switches to WmInputModel::GloballyActive.
    conn.change_property32(
        PropMode::REPLACE,
        xid,
        wm_protocols_atom,
        AtomEnum::ATOM,
        &[wm_take_focus_atom],
    )
    .expect("add WM_TAKE_FOCUS to WM_PROTOCOLS");
    conn.flush().expect("flush");
    wait_focus_on_activate(&mut compositor, true);

    // 3. Removing WM_TAKE_FOCUS from WM_PROTOCOLS returns to WmInputModel::None.
    conn.change_property32(
        PropMode::REPLACE,
        xid,
        wm_protocols_atom,
        AtomEnum::ATOM,
        &[],
    )
    .expect("clear WM_PROTOCOLS");
    conn.flush().expect("flush");
    wait_focus_on_activate(&mut compositor, false);

    // 4. Setting WM_HINTS.input = true returns to WmInputModel::Passive.
    wm_hints[1] = 1;
    conn.change_property32(
        PropMode::REPLACE,
        xid,
        AtomEnum::WM_HINTS,
        AtomEnum::WM_HINTS,
        &wm_hints,
    )
    .expect("set WM_HINTS.input = true");
    conn.flush().expect("flush");
    wait_focus_on_activate(&mut compositor, true);

    compositor.state_mut().xwayland_enabled = false;
}

#[test]
fn xwayland_or_popup_keyboard_focus_and_restore() {
    use leaf::KeyboardFocusTarget;
    use leaf::input::pointer;
    use leaf::state::SessionLockState;
    use smithay::backend::input::{ButtonState, InputTime};
    use smithay::utils::Point;
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{
        AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, WindowClass,
    };
    use x11rb::wrapper::ConnectionExt as _;

    if !Path::new("/usr/bin/Xwayland").exists() {
        eprintln!(
            "skipping xwayland_or_popup_keyboard_focus_and_restore: /usr/bin/Xwayland not found"
        );
        return;
    }

    let mut compositor = HeadlessCompositor::new(leaf_config::Config::default());
    compositor.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let display_num = compositor
        .state_mut()
        .start_xwayland()
        .expect("XWayland::spawn must succeed");

    let deadline = Instant::now() + Duration::from_secs(5);
    while compositor.state().xwm.is_none() && Instant::now() < deadline {
        compositor.dispatch();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(compositor.state().xwm.is_some());

    // 1. Map a native Wayland toplevel that holds tiling & keyboard focus.
    let mut wl_client = common::SimpleTestClient::connect(&mut compositor);
    let _wl_win = wl_client.spawn_mapped_window(&mut compositor, "wayland-app", "Wayland Main");
    let wl_wid = compositor
        .state()
        .core
        .derived_focused_window()
        .expect("Wayland toplevel must be focused in leaf-core");
    let wl_surface = compositor
        .state()
        .mapped_windows
        .get(&wl_wid)
        .and_then(ManagedWindow::wl_surface)
        .expect("Wayland toplevel wl_surface");
    let current_kbd_focus = |comp: &HeadlessCompositor| {
        comp.state()
            .seat
            .get_keyboard()
            .and_then(|kbd| kbd.current_focus())
    };
    assert_eq!(
        current_kbd_focus(&compositor),
        Some(KeyboardFocusTarget::Wayland(wl_surface.clone())),
        "Wayland toplevel must initially hold keyboard focus"
    );

    let (conn, screen_num) = x11rb::connect(Some(&format!(":{display_num}")))
        .expect("connect X11 test client to XWayland");
    let root = conn.setup().roots[screen_num].root;

    let wm_window_type_atom = conn
        .intern_atom(false, b"_NET_WM_WINDOW_TYPE")
        .expect("intern _NET_WM_WINDOW_TYPE")
        .reply()
        .expect("reply")
        .atom;
    let tooltip_atom = conn
        .intern_atom(false, b"_NET_WM_WINDOW_TYPE_TOOLTIP")
        .expect("intern _NET_WM_WINDOW_TYPE_TOOLTIP")
        .reply()
        .expect("reply")
        .atom;
    let popup_menu_atom = conn
        .intern_atom(false, b"_NET_WM_WINDOW_TYPE_POPUP_MENU")
        .expect("intern _NET_WM_WINDOW_TYPE_POPUP_MENU")
        .reply()
        .expect("reply")
        .atom;

    let wait_or_mapped = |comp: &mut HeadlessCompositor, target_xid: u32| {
        let dl = Instant::now() + Duration::from_secs(5);
        while Instant::now() < dl {
            comp.dispatch();
            if comp
                .state()
                .override_redirect_windows
                .iter()
                .any(|w| w.window_id() == target_xid && w.is_mapped())
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        panic!("timed out waiting for OR window {target_xid} to map");
    };

    // 2. Non-focusable OR Tooltip must NOT steal keyboard focus from the Wayland toplevel.
    let tooltip_xid = conn.generate_id().expect("alloc tooltip xid");
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        tooltip_xid,
        root,
        100,
        100,
        200,
        60,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new().override_redirect(1),
    )
    .expect("create OR tooltip");
    conn.change_property32(
        PropMode::REPLACE,
        tooltip_xid,
        wm_window_type_atom,
        AtomEnum::ATOM,
        &[tooltip_atom],
    )
    .expect("set tooltip type");
    conn.map_window(tooltip_xid).expect("map tooltip");
    conn.flush().expect("flush");
    wait_or_mapped(&mut compositor, tooltip_xid);
    assert!(
        compositor
            .state()
            .focus_arbiter
            .or_keyboard_focus_stack
            .is_empty(),
        "OR tooltip must not enter or_keyboard_focus_stack"
    );
    assert_eq!(
        current_kbd_focus(&compositor),
        Some(KeyboardFocusTarget::Wayland(wl_surface.clone())),
        "OR tooltip must not steal keyboard focus"
    );

    // 3. OR window with `WmInputModel::None` must NOT steal keyboard focus.
    let no_input_xid = conn.generate_id().expect("alloc no_input xid");
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        no_input_xid,
        root,
        120,
        180,
        200,
        60,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new().override_redirect(1),
    )
    .expect("create no-input OR window");
    let mut wm_hints = [0u32; 9];
    wm_hints[0] = 1; // InputHint
    wm_hints[1] = 0; // input = false
    conn.change_property32(
        PropMode::REPLACE,
        no_input_xid,
        AtomEnum::WM_HINTS,
        AtomEnum::WM_HINTS,
        &wm_hints,
    )
    .expect("set WM_HINTS.input = false");
    conn.map_window(no_input_xid).expect("map no-input OR");
    conn.flush().expect("flush");
    wait_or_mapped(&mut compositor, no_input_xid);
    assert!(
        compositor
            .state()
            .focus_arbiter
            .or_keyboard_focus_stack
            .is_empty(),
        "WmInputModel::None OR window must not enter or_keyboard_focus_stack"
    );
    assert_eq!(
        current_kbd_focus(&compositor),
        Some(KeyboardFocusTarget::Wayland(wl_surface.clone()))
    );

    // 3.5. OR popup menu (`_NET_WM_WINDOW_TYPE_POPUP_MENU`, e.g. Chrome `<select>` under X11
    //      Ozone) must NOT steal keyboard focus from the parent window (otherwise toolkits
    //      interpret `FocusOut` on the parent as deactivation and immediately close the menu).
    let popup_menu_xid = conn.generate_id().expect("alloc popup_menu xid");
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        popup_menu_xid,
        root,
        160,
        240,
        200,
        120,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new().override_redirect(1),
    )
    .expect("create OR popup_menu");
    conn.change_property32(
        PropMode::REPLACE,
        popup_menu_xid,
        wm_window_type_atom,
        AtomEnum::ATOM,
        &[popup_menu_atom],
    )
    .expect("set popup_menu type");
    conn.map_window(popup_menu_xid).expect("map OR popup_menu");
    conn.flush().expect("flush");
    wait_or_mapped(&mut compositor, popup_menu_xid);
    assert!(
        compositor
            .state()
            .focus_arbiter
            .or_keyboard_focus_stack
            .is_empty(),
        "OR popup_menu must not enter or_keyboard_focus_stack"
    );
    assert_eq!(
        current_kbd_focus(&compositor),
        Some(KeyboardFocusTarget::Wayland(wl_surface.clone())),
        "OR popup_menu must not steal keyboard focus from parent"
    );
    conn.unmap_window(popup_menu_xid)
        .expect("unmap OR popup_menu");
    conn.flush().expect("flush");

    // 4. Focusable untyped OR window (e.g. `dmenu`/launcher) acquires keyboard focus once its
    //    `wl_surface` is associated, without changing `leaf-core`'s focused tiling window.
    let menu_xid = conn.generate_id().expect("alloc focusable OR xid");
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        menu_xid,
        root,
        300,
        200,
        240,
        180,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new()
            .override_redirect(1)
            .event_mask(EventMask::KEY_PRESS | EventMask::FOCUS_CHANGE),
    )
    .expect("create focusable OR window");
    conn.map_window(menu_xid).expect("map focusable OR window");
    conn.flush().expect("flush");
    wait_or_mapped(&mut compositor, menu_xid);

    // Wait for XWayland `surface_associated` so `wl_surface()` is present before keyboard focus
    // is entered (preventing a dropped `wl_keyboard.enter`).
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        compositor.dispatch();
        if compositor
            .state()
            .override_redirect_windows
            .iter()
            .any(|w| w.window_id() == menu_xid && w.wl_surface().is_some())
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    assert_eq!(
        compositor.state().core.derived_focused_window(),
        Some(wl_wid),
        "mapping an OR popup must not change leaf-core's focused tiling window"
    );
    assert!(
        matches!(
            current_kbd_focus(&compositor),
            Some(KeyboardFocusTarget::X11(ref x11))
                if x11.window_id() == menu_xid && x11.wl_surface().is_some()
        ),
        "focusable OR popup must hold Wayland/X11 keyboard focus with an associated wl_surface, got {:?}",
        current_kbd_focus(&compositor)
    );

    // 5. Clicking on the Wayland window clears `or_keyboard_focus_stack` and restores focus,
    //    and clicking back on the OR menu re-pushes it.
    compositor.state_mut().pointer.location = Point::from((50.0, 50.0));
    pointer::handle_pointer_button_raw(
        compositor.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(100),
    );
    pointer::handle_pointer_button_raw(
        compositor.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(110),
    );
    assert!(
        compositor
            .state()
            .focus_arbiter
            .or_keyboard_focus_stack
            .is_empty(),
        "clicking a non-OR window must clear or_keyboard_focus_stack"
    );
    assert_eq!(
        current_kbd_focus(&compositor),
        Some(KeyboardFocusTarget::Wayland(wl_surface.clone()))
    );

    compositor.state_mut().pointer.location = Point::from((350.0, 250.0));
    pointer::handle_pointer_button_raw(
        compositor.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Pressed,
        InputTime::from_millis(120),
    );
    pointer::handle_pointer_button_raw(
        compositor.state_mut(),
        pointer::BTN_LEFT,
        ButtonState::Released,
        InputTime::from_millis(130),
    );
    assert!(
        matches!(
            current_kbd_focus(&compositor),
            Some(KeyboardFocusTarget::X11(ref x11)) if x11.window_id() == menu_xid
        ),
        "clicking a focusable OR popup must re-push it onto or_keyboard_focus_stack"
    );

    // 6. Unmapping the OR popup restores keyboard focus to the Wayland toplevel.
    conn.unmap_window(menu_xid).expect("unmap OR menu");
    conn.flush().expect("flush");
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        compositor.dispatch();
        if compositor
            .state()
            .focus_arbiter
            .or_keyboard_focus_stack
            .is_empty()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        compositor
            .state()
            .focus_arbiter
            .or_keyboard_focus_stack
            .is_empty()
    );
    assert_eq!(
        current_kbd_focus(&compositor),
        Some(KeyboardFocusTarget::Wayland(wl_surface.clone())),
        "unmapping OR popup must restore keyboard focus to the Wayland toplevel"
    );

    // 7. While session-locked, mapping a focusable OR popup must never acquire keyboard focus.
    compositor.state_mut().session_lock = SessionLockState::LockedClientDied;
    compositor.state_mut().reevaluate_focus();
    assert_eq!(current_kbd_focus(&compositor), None);

    conn.map_window(menu_xid)
        .expect("remap OR menu while locked");
    conn.flush().expect("flush");
    wait_or_mapped(&mut compositor, menu_xid);
    assert!(
        compositor
            .state()
            .focus_arbiter
            .or_keyboard_focus_stack
            .is_empty(),
        "OR popup mapped while session-locked must not enter or_keyboard_focus_stack"
    );
    assert_eq!(
        current_kbd_focus(&compositor),
        None,
        "OR popup must never acquire keyboard focus while session-locked"
    );

    compositor.state_mut().xwayland_enabled = false;
}

#[test]
fn xwayland_internal_stacking_order_sync() {
    use leaf_core::LayoutSelection;
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{
        AtomEnum, ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, PropMode, StackMode,
        WindowClass,
    };
    use x11rb::wrapper::ConnectionExt as _;

    if !Path::new("/usr/bin/Xwayland").exists() {
        eprintln!("skipping xwayland_internal_stacking_order_sync: /usr/bin/Xwayland not found");
        return;
    }

    let mut compositor = HeadlessCompositor::new(leaf_config::Config::default());
    compositor.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let display_num = compositor
        .state_mut()
        .start_xwayland()
        .expect("XWayland::spawn must succeed");

    let deadline = Instant::now() + Duration::from_secs(5);
    while compositor.state().xwm.is_none() && Instant::now() < deadline {
        compositor.dispatch();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(compositor.state().xwm.is_some());

    // Map a native Wayland window so we can keep focus on a Wayland client while
    // verifying X11 stacking synchronization.
    let mut wl_client = common::SimpleTestClient::connect(&mut compositor);
    let _wl_win = wl_client.spawn_mapped_window(&mut compositor, "wayland-focus", "Wayland Focus");
    let wl_wid = compositor
        .state()
        .core
        .derived_focused_window()
        .expect("Wayland toplevel must map");

    let (conn, screen_num) = x11rb::connect(Some(&format!(":{display_num}")))
        .expect("connect X11 test client to XWayland");
    let root = conn.setup().roots[screen_num].root;
    let stacking_atom = conn
        .intern_atom(false, b"_NET_CLIENT_LIST_STACKING")
        .expect("intern _NET_CLIENT_LIST_STACKING")
        .reply()
        .expect("reply")
        .atom;

    let read_stacking = || -> Vec<u32> {
        let reply = conn
            .get_property(false, root, stacking_atom, AtomEnum::WINDOW, 0, 64)
            .expect("get _NET_CLIENT_LIST_STACKING")
            .reply()
            .expect("reply");
        reply.value32().map(Iterator::collect).unwrap_or_default()
    };

    let wait_stacking =
        |comp: &mut HeadlessCompositor, pred: &dyn Fn(&[u32]) -> bool, desc: &str| {
            let dl = Instant::now() + Duration::from_secs(5);
            while Instant::now() < dl {
                comp.dispatch();
                let list = read_stacking();
                if pred(&list) {
                    return list;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            let final_list = read_stacking();
            panic!("timed out waiting for _NET_CLIENT_LIST_STACKING ({desc}); got {final_list:?}");
        };

    let spawn_x11 = |comp: &mut HeadlessCompositor, floating: bool| -> (u32, leaf_core::WindowId) {
        let xid = conn.generate_id().expect("alloc xid");
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            xid,
            root,
            100,
            100,
            300,
            200,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new(),
        )
        .expect("create_window");
        if floating {
            let mut hints = [0u32; 18];
            hints[0] = (1 << 4) | (1 << 5); // PMinSize | PMaxSize
            hints[5] = 300;
            hints[6] = 200;
            hints[7] = 300;
            hints[8] = 200;
            conn.change_property32(
                PropMode::REPLACE,
                xid,
                AtomEnum::WM_NORMAL_HINTS,
                AtomEnum::WM_SIZE_HINTS,
                &hints,
            )
            .expect("set fixed WM_NORMAL_HINTS");
        }
        conn.map_window(xid).expect("map_window");
        conn.flush().expect("flush");

        let dl = Instant::now() + Duration::from_secs(5);
        while Instant::now() < dl {
            comp.dispatch();
            if let Some(&wid) = comp.state().x11_window_to_window.get(&xid) {
                return (xid, wid);
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        panic!("timed out waiting for X11 window {xid} to map");
    };

    let (t1_xid, t1_wid) = spawn_x11(&mut compositor, false);
    let (t2_xid, t2_wid) = spawn_x11(&mut compositor, false);
    let (f1_xid, _f1_wid) = spawn_x11(&mut compositor, true);
    let (f2_xid, f2_wid) = spawn_x11(&mut compositor, true);

    // Focus the native Wayland window so X11 stacking sync is exercised without X11 focus.
    compositor
        .state_mut()
        .apply_core_event(CoreEvent::PointerFocusWindow { window_id: wl_wid });
    assert_eq!(
        compositor.state().core.derived_focused_window(),
        Some(wl_wid)
    );

    let pos_of = |list: &[u32], xid: u32| list.iter().position(|&id| id == xid);

    // Initial order: tiled windows below floating windows, and f1 below f2.
    wait_stacking(
        &mut compositor,
        &|list| {
            matches!(
                (
                    pos_of(list, t1_xid),
                    pos_of(list, t2_xid),
                    pos_of(list, f1_xid),
                    pos_of(list, f2_xid),
                ),
                (Some(pt1), Some(pt2), Some(pf1), Some(pf2))
                    if pt1 < pf1 && pt2 < pf1 && pf1 < pf2
            )
        },
        "tiled below floating and f1 below f2",
    );

    // 1. FloatingReorder::Bottom via X11 ConfigureRequest (while Wayland window stays focused):
    //    move f2 below f1.
    conn.configure_window(
        f2_xid,
        &ConfigureWindowAux::new().stack_mode(StackMode::BELOW),
    )
    .expect("reorder f2 to bottom");
    conn.flush().expect("flush");
    wait_stacking(
        &mut compositor,
        &|list| {
            matches!(
                (pos_of(list, f2_xid), pos_of(list, f1_xid)),
                (Some(pf2), Some(pf1)) if pf2 < pf1
            )
        },
        "f2 below f1 after ConfigureRequest BELOW",
    );
    assert_eq!(
        compositor.state().core.derived_focused_window(),
        Some(wl_wid)
    );

    // 2. `_NET_WM_STATE_ABOVE` on f2 raises f2 above normal floating f1.
    compositor
        .state_mut()
        .apply_core_event(CoreEvent::WindowAboveChanged {
            window_id: f2_wid,
            above: true,
        });
    wait_stacking(
        &mut compositor,
        &|list| {
            matches!(
                (pos_of(list, f1_xid), pos_of(list, f2_xid)),
                (Some(pf1), Some(pf2)) if pf1 < pf2
            )
        },
        "always-above f2 above normal floating f1",
    );

    // 3. Monocle occlusion: active monocle tiled window must sit above non-active monocle window.
    compositor
        .state_mut()
        .apply_core_event(CoreEvent::PointerFocusWindow { window_id: t1_wid });
    compositor
        .state_mut()
        .apply_core_action(CoreAction::SetLayout {
            selection: LayoutSelection::Monocle,
        })
        .expect("enter monocle");
    wait_stacking(
        &mut compositor,
        &|list| {
            matches!(
                (pos_of(list, t2_xid), pos_of(list, t1_xid)),
                (Some(pt2), Some(pt1)) if pt2 < pt1
            )
        },
        "non-active monocle t2 below active monocle t1",
    );

    compositor
        .state_mut()
        .apply_core_event(CoreEvent::PointerFocusWindow { window_id: t2_wid });
    wait_stacking(
        &mut compositor,
        &|list| {
            matches!(
                (pos_of(list, t1_xid), pos_of(list, t2_xid)),
                (Some(pt1), Some(pt2)) if pt1 < pt2
            )
        },
        "non-active monocle t1 below active monocle t2",
    );

    // 4. Fullscreen occlusion: fullscreen t1 must sit above all normal & always-above floating X11 windows.
    compositor
        .state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen {
            target: Some(NodeSelector::Window(t1_wid)),
        })
        .expect("fullscreen t1");
    wait_stacking(
        &mut compositor,
        &|list| {
            matches!(
                (
                    pos_of(list, f1_xid),
                    pos_of(list, f2_xid),
                    pos_of(list, t1_xid),
                ),
                (Some(pf1), Some(pf2), Some(pt1)) if pf1 < pt1 && pf2 < pt1
            )
        },
        "fullscreen t1 above floating f1 and always-above f2",
    );

    compositor.state_mut().xwayland_enabled = false;
}

#[test]
fn xwayland_gtk_frame_extents_configure_and_update() {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{
        AtomEnum, ConnectionExt as _, CreateWindowAux, PropMode, WindowClass,
    };
    use x11rb::wrapper::ConnectionExt as _;

    if !Path::new("/usr/bin/Xwayland").exists() {
        eprintln!(
            "skipping xwayland_gtk_frame_extents_configure_and_update: /usr/bin/Xwayland not found"
        );
        return;
    }

    let mut compositor = HeadlessCompositor::new(leaf_config::Config::default());
    compositor.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let display_num = compositor
        .state_mut()
        .start_xwayland()
        .expect("XWayland::spawn must succeed");

    let deadline = Instant::now() + Duration::from_secs(5);
    while compositor.state().xwm.is_none() && Instant::now() < deadline {
        compositor.dispatch();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(compositor.state().xwm.is_some());

    let (conn, screen_num) = x11rb::connect(Some(&format!(":{display_num}")))
        .expect("connect X11 test client to XWayland");
    let root = conn.setup().roots[screen_num].root;
    let frame_extents_atom = conn
        .intern_atom(false, b"_GTK_FRAME_EXTENTS")
        .expect("intern _GTK_FRAME_EXTENTS")
        .reply()
        .expect("reply")
        .atom;

    let xid = conn.generate_id().expect("alloc xid");
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        xid,
        root,
        100,
        100,
        600,
        400,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new(),
    )
    .expect("create_window");
    // Set Electron-style `_GTK_FRAME_EXTENTS = [left=24, right=24, top=15, bottom=48]` before map.
    conn.change_property32(
        PropMode::REPLACE,
        xid,
        frame_extents_atom,
        AtomEnum::CARDINAL,
        &[24, 24, 15, 48],
    )
    .expect("set initial _GTK_FRAME_EXTENTS");
    conn.map_window(xid).expect("map_window");
    conn.flush().expect("flush");

    let dl = Instant::now() + Duration::from_secs(5);
    let wid = loop {
        compositor.dispatch();
        if let Some(&wid) = compositor.state().x11_window_to_window.get(&xid) {
            break wid;
        }
        assert!(Instant::now() < dl, "timed out waiting for X11 window map");
        std::thread::sleep(Duration::from_millis(15));
    };

    let (_, slot) = compositor
        .state()
        .window_content_rect(wid)
        .expect("mapped tiled X11 window must have content rect");

    let wait_configure = |comp: &mut HeadlessCompositor,
                          expected_loc: (i32, i32),
                          expected_size: (i32, i32),
                          expected_geo_loc: (i32, i32),
                          desc: &str| {
        let dl = Instant::now() + Duration::from_secs(5);
        while Instant::now() < dl {
            comp.dispatch();
            if let Some(ManagedWindow::X11(x11)) = comp.state().mapped_windows.get(&wid) {
                let cfg = x11.last_configure();
                let geo_loc = comp.state().mapped_windows[&wid].geometry_loc();
                if (cfg.loc.x, cfg.loc.y) == expected_loc
                    && (cfg.size.w, cfg.size.h) == expected_size
                    && (geo_loc.x, geo_loc.y) == expected_geo_loc
                {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        let managed = &comp.state().mapped_windows[&wid];
        let cfg = managed.x11_surface().unwrap().last_configure();
        panic!(
            "timed out waiting for {desc}: expected loc={expected_loc:?} size={expected_size:?} geo_loc={expected_geo_loc:?}, got cfg={cfg:?} geo_loc={:?}",
            managed.geometry_loc()
        );
    };

    // 1. Initial tiled configure expands outward by [24, 24, 15, 48].
    wait_configure(
        &mut compositor,
        (slot.x - 24, slot.y - 15),
        (slot.width + 48, slot.height + 63),
        (24, 15),
        "initial _GTK_FRAME_EXTENTS [24, 24, 15, 48]",
    );

    // 2. Dynamic `_GTK_FRAME_EXTENTS` update re-configures immediately.
    conn.change_property32(
        PropMode::REPLACE,
        xid,
        frame_extents_atom,
        AtomEnum::CARDINAL,
        &[16, 16, 10, 32],
    )
    .expect("update _GTK_FRAME_EXTENTS");
    conn.flush().expect("flush");
    wait_configure(
        &mut compositor,
        (slot.x - 16, slot.y - 10),
        (slot.width + 32, slot.height + 42),
        (16, 10),
        "updated _GTK_FRAME_EXTENTS [16, 16, 10, 32]",
    );

    // 3. Clearing `_GTK_FRAME_EXTENTS` to [0, 0, 0, 0] restores exact slot rect.
    conn.change_property32(
        PropMode::REPLACE,
        xid,
        frame_extents_atom,
        AtomEnum::CARDINAL,
        &[0, 0, 0, 0],
    )
    .expect("clear _GTK_FRAME_EXTENTS");
    conn.flush().expect("flush");
    wait_configure(
        &mut compositor,
        (slot.x, slot.y),
        (slot.width, slot.height),
        (0, 0),
        "cleared _GTK_FRAME_EXTENTS [0, 0, 0, 0]",
    );

    // 4. Floating window with non-zero `_GTK_FRAME_EXTENTS` must not grow on ConfigureNotify.
    conn.change_property32(
        PropMode::REPLACE,
        xid,
        frame_extents_atom,
        AtomEnum::CARDINAL,
        &[16, 16, 10, 32],
    )
    .expect("restore _GTK_FRAME_EXTENTS before floating");
    conn.flush().expect("flush");
    wait_configure(
        &mut compositor,
        (slot.x - 16, slot.y - 10),
        (slot.width + 32, slot.height + 42),
        (16, 10),
        "restored _GTK_FRAME_EXTENTS before floating",
    );

    compositor
        .state_mut()
        .apply_core_action(CoreAction::ToggleFloating {
            target: Some(NodeSelector::Window(wid)),
        })
        .expect("float X11 window");
    let expected_floating = compositor.state().core.windows[wid].floating_rect;
    for _ in 0..20 {
        compositor.dispatch();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        compositor.state().core.windows[wid].floating_rect,
        expected_floating,
        "floating_rect must remain stable across ConfigureNotify when _GTK_FRAME_EXTENTS is non-zero"
    );

    compositor.state_mut().xwayland_enabled = false;
}
