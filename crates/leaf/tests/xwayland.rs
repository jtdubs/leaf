//! Unit and integration tests for XWayland metadata extraction, X11 KDL window rules,
//! `ManagedWindow` dispatch, and automated rootless `XWayland` bring-up.

use std::path::Path;
use std::time::{Duration, Instant};

use leaf::handlers::xwayland::{
    X11MetaInput, build_x11_window_meta, map_x11_window_type,
    x11_configure_request_to_local_floating_rect,
};
use leaf::{HeadlessCompositor, ManagedWindow};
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
    let dialog_ws = core.windows[dialog_id].workspace;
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
    let steam_ws = core.windows[steam_id].workspace;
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
        (client_scale - 1.0).abs() < f64::EPSILON,
        "XWayland client_scale must be 1.0 logical space (got {client_scale})"
    );

    // Disable respawn before teardown so dropping compositor cleanly shuts down XWayland.
    compositor.state_mut().xwayland_enabled = false;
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
