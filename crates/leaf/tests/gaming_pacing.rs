//! Headless Wayland protocol integration tests for gaming & frame pacing:
//! `wp_tearing_control_v1`, `wp_fifo_v1`, and `wp_commit_timing_v1`.

mod common;

use std::cell::RefCell;
use std::collections::HashSet;
use std::time::Duration;

use common::{create_shm_buffer, roundtrip_client};
use leaf::backend::udev::surface::OutputScanoutState;
use leaf::handlers::tearing::{self, TearingHint};
use leaf::render;
use leaf::state::DndIcon;
use leaf::{HeadlessCompositor, SessionLockState};
use leaf_config::Config;
use leaf_core::{CoreAction, WindowId};
use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
use smithay::desktop::{self, PopupManager};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface as ServerWlSurface;
use smithay::utils::{Monotonic, Time};
use smithay::wayland::commit_timing::Timestamp;
use smithay::wayland::compositor::{self, TraversalAction};
use wayland_client::backend::WaylandError;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::protocol::wl_shm::WlShm;
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_subcompositor::WlSubcompositor;
use wayland_client::protocol::wl_subsurface::WlSubsurface;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::{
    self, ExtSessionLockV1,
};
use wayland_protocols::wp::commit_timing::v1::client::wp_commit_timer_v1::WpCommitTimerV1;
use wayland_protocols::wp::commit_timing::v1::client::wp_commit_timing_manager_v1::WpCommitTimingManagerV1;
use wayland_protocols::wp::fifo::v1::client::wp_fifo_manager_v1::WpFifoManagerV1;
use wayland_protocols::wp::fifo::v1::client::wp_fifo_v1::WpFifoV1;
use wayland_protocols::wp::tearing_control::v1::client::wp_tearing_control_manager_v1::WpTearingControlManagerV1;
use wayland_protocols::wp::tearing_control::v1::client::wp_tearing_control_v1::{
    PresentationHint, WpTearingControlV1,
};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_manager_v3::ZwpTextInputManagerV3;
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ZwpTextInputV3;
use wayland_protocols::xdg::shell::client::xdg_popup::{self, XdgPopup};
use wayland_protocols::xdg::shell::client::xdg_positioner::{Anchor, Gravity, XdgPositioner};
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};
use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_manager_v2::ZwpInputMethodManagerV2;
use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_v2::ZwpInputMethodV2;
use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_popup_surface_v2::ZwpInputPopupSurfaceV2;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{
    Layer as ClientLayer, ZwlrLayerShellV1,
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    self, Anchor as LayerAnchor, ZwlrLayerSurfaceV1,
};

#[derive(Default)]
struct PacingClientData {
    compositor: Option<WlCompositor>,
    subcompositor: Option<WlSubcompositor>,
    shm: Option<WlShm>,
    seat: Option<WlSeat>,
    wm_base: Option<XdgWmBase>,
    layer_shell: Option<ZwlrLayerShellV1>,
    text_input_manager: Option<ZwpTextInputManagerV3>,
    input_method_manager: Option<ZwpInputMethodManagerV2>,
    outputs: Vec<WlOutput>,
    session_lock_manager: Option<ExtSessionLockManagerV1>,
    tearing_manager: Option<WpTearingControlManagerV1>,
    fifo_manager: Option<WpFifoManagerV1>,
    commit_timing_manager: Option<WpCommitTimingManagerV1>,
    configure_serial: Option<u32>,
    lock_locked: bool,
}

delegate_noop!(PacingClientData: ignore WlCompositor);
delegate_noop!(PacingClientData: ignore WlSubcompositor);
delegate_noop!(PacingClientData: ignore WlSubsurface);
delegate_noop!(PacingClientData: ignore WlSurface);
delegate_noop!(PacingClientData: ignore WlShm);
delegate_noop!(PacingClientData: ignore WlShmPool);
delegate_noop!(PacingClientData: ignore WlBuffer);
delegate_noop!(PacingClientData: ignore WlOutput);
delegate_noop!(PacingClientData: ignore WlSeat);
delegate_noop!(PacingClientData: ignore ExtSessionLockManagerV1);
delegate_noop!(PacingClientData: ignore WpTearingControlManagerV1);
delegate_noop!(PacingClientData: ignore WpTearingControlV1);
delegate_noop!(PacingClientData: ignore WpFifoManagerV1);
delegate_noop!(PacingClientData: ignore WpFifoV1);
delegate_noop!(PacingClientData: ignore WpCommitTimingManagerV1);
delegate_noop!(PacingClientData: ignore WpCommitTimerV1);
delegate_noop!(PacingClientData: ignore ZwlrLayerShellV1);
delegate_noop!(PacingClientData: ignore XdgPositioner);
delegate_noop!(PacingClientData: ignore ZwpTextInputManagerV3);
delegate_noop!(PacingClientData: ignore ZwpTextInputV3);
delegate_noop!(PacingClientData: ignore ZwpInputMethodManagerV2);
delegate_noop!(PacingClientData: ignore ZwpInputMethodV2);
delegate_noop!(PacingClientData: ignore ZwpInputPopupSurfaceV2);

impl Dispatch<WlRegistry, ()> for PacingClientData {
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
                "wl_subcompositor" => {
                    state.subcompositor = Some(registry.bind(name, version.min(1), qh, ()));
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
                "zwlr_layer_shell_v1" => {
                    state.layer_shell = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "zwp_text_input_manager_v3" => {
                    state.text_input_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwp_input_method_manager_v2" => {
                    state.input_method_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_output" => {
                    state
                        .outputs
                        .push(registry.bind(name, version.min(4), qh, ()));
                }
                "ext_session_lock_manager_v1" => {
                    state.session_lock_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_tearing_control_manager_v1" => {
                    state.tearing_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_fifo_manager_v1" => {
                    state.fifo_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_commit_timing_manager_v1" => {
                    state.commit_timing_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<XdgWmBase, ()> for PacingClientData {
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

impl Dispatch<XdgSurface, ()> for PacingClientData {
    fn event(
        state: &mut Self,
        surface: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.configure_serial = Some(serial);
            surface.ack_configure(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for PacingClientData {
    fn event(
        _: &mut Self,
        _: &XdgToplevel,
        _: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgPopup, ()> for PacingClientData {
    fn event(
        _: &mut Self,
        _: &XdgPopup,
        _: xdg_popup::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for PacingClientData {
    fn event(
        _: &mut Self,
        layer_surface: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_layer_surface_v1::Event::Configure { serial, .. } = event {
            layer_surface.ack_configure(serial);
        }
    }
}

impl Dispatch<ExtSessionLockV1, ()> for PacingClientData {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_v1::Event::Locked = event {
            state.lock_locked = true;
        }
    }
}

fn pump(
    comp: &mut HeadlessCompositor,
    conn: &Connection,
    queue: &mut EventQueue<PacingClientData>,
    data: &mut PacingClientData,
) {
    roundtrip_client(conn, queue, data, comp, 8);
}

fn connect_pacing_client(
    compositor: &mut HeadlessCompositor,
) -> (Connection, EventQueue<PacingClientData>, PacingClientData) {
    let stream = compositor.connect_client().expect("connect client");
    let conn = Connection::from_socket(stream).expect("connection from socket");
    let mut queue = conn.new_event_queue::<PacingClientData>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut data = PacingClientData::default();
    pump(compositor, &conn, &mut queue, &mut data);
    (conn, queue, data)
}

fn map_toplevel(
    compositor: &mut HeadlessCompositor,
    conn: &Connection,
    queue: &mut EventQueue<PacingClientData>,
    data: &mut PacingClientData,
    width: i32,
    height: i32,
) -> (
    WlSurface,
    XdgSurface,
    XdgToplevel,
    WlShmPool,
    WlBuffer,
    WindowId,
) {
    let qh = queue.handle();
    let surface = data
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&qh, ());
    let xdg_surface =
        data.wm_base
            .as_ref()
            .expect("xdg_wm_base")
            .get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();
    pump(compositor, conn, queue, data);

    let (pool, buffer) = create_shm_buffer(data.shm.as_ref().expect("wl_shm"), &qh, width, height);
    surface.attach(Some(&buffer), 0, 0);
    surface.commit();
    pump(compositor, conn, queue, data);

    let wid = *compositor
        .state()
        .mapped_windows
        .keys()
        .next()
        .expect("mapped window");
    (surface, xdg_surface, toplevel, pool, buffer, wid)
}

fn committed_buffer_size(surface: &ServerWlSurface) -> Option<(i32, i32)> {
    compositor::with_states(surface, |states| {
        states
            .data_map
            .get::<RendererSurfaceStateUserData>()
            .and_then(|s| s.lock().ok())
            .and_then(|s| s.buffer_size())
            .map(|sz| (sz.w, sz.h))
    })
}

fn first_child_subsurface(root: &ServerWlSurface) -> Option<ServerWlSurface> {
    let child = RefCell::new(None);
    compositor::with_surface_tree_downward(
        root,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |surface, _, _| {
            let mut slot = child.borrow_mut();
            if surface != root && slot.is_none() {
                *slot = Some(surface.clone());
            }
        },
        |_, _, _| child.borrow().is_none(),
    );
    child.into_inner()
}

#[test]
fn tearing_control_protocol_semantics_and_duplicate_error() {
    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let (conn, mut queue, mut data) = connect_pacing_client(&mut comp);
    let qh = queue.handle();
    let tearing_mgr = data
        .tearing_manager
        .clone()
        .expect("wp_tearing_control_manager_v1 global must be advertised");

    let (surface, _xdg_surface, _toplevel, _pool, _buf, wid) =
        map_toplevel(&mut comp, &conn, &mut queue, &mut data, 100, 100);
    let server_surface = comp
        .state()
        .mapped_windows
        .get(&wid)
        .and_then(|w| w.wl_surface())
        .expect("server wl_surface");

    // Default presentation hint is Vsync.
    assert_eq!(
        tearing::surface_presentation_hint(&server_surface),
        TearingHint::Vsync
    );
    assert!(!tearing::surface_requests_async_flip(&server_surface));

    // Double-buffered: `set_presentation_hint(Async)` does not apply until `wl_surface.commit`.
    let tc = tearing_mgr.get_tearing_control(&surface, &qh, ());
    tc.set_presentation_hint(PresentationHint::Async);
    pump(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(
        tearing::surface_presentation_hint(&server_surface),
        TearingHint::Vsync
    );

    surface.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(
        tearing::surface_presentation_hint(&server_surface),
        TearingHint::Async
    );
    assert!(tearing::surface_requests_async_flip(&server_surface));

    // Destroying `wp_tearing_control_v1` reverts the hint to Vsync on the next commit and
    // permits binding a new control object on the same surface.
    tc.destroy();
    pump(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(
        tearing::surface_presentation_hint(&server_surface),
        TearingHint::Async
    );
    surface.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(
        tearing::surface_presentation_hint(&server_surface),
        TearingHint::Vsync
    );

    // Re-attaching after destroy succeeds.
    let tc2 = tearing_mgr.get_tearing_control(&surface, &qh, ());
    tc2.set_presentation_hint(PresentationHint::Async);
    surface.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(
        tearing::surface_presentation_hint(&server_surface),
        TearingHint::Async
    );

    // Creating a second `wp_tearing_control_v1` on a surface that already has one MUST raise
    // `wp_tearing_control_manager_v1::Error::TearingControlExists` (protocol error code 0).
    let _duplicate = tearing_mgr.get_tearing_control(&surface, &qh, ());
    pump(&mut comp, &conn, &mut queue, &mut data);
    let err = conn
        .protocol_error()
        .expect("duplicate get_tearing_control must raise a protocol error");
    assert_eq!(
        err.code, 0,
        "expected tearing_control_exists (0), got {err:?}"
    );
    assert_eq!(err.object_interface, "wp_tearing_control_manager_v1");
    assert!(matches!(conn.flush(), Err(WaylandError::Protocol(_))));
}

#[test]
fn tearing_eligibility_gates_on_opt_in_fullscreen_and_session_lock() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let mid = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let (conn, mut queue, mut data) = connect_pacing_client(&mut comp);
    let qh = queue.handle();
    let tearing_mgr = data
        .tearing_manager
        .clone()
        .expect("wp_tearing_control_manager_v1");

    let (surface, _xdg_surface, _toplevel, _pool, _buf, _wid) =
        map_toplevel(&mut comp, &conn, &mut queue, &mut data, 1920, 1080);

    let tc = tearing_mgr.get_tearing_control(&surface, &qh, ());
    tc.set_presentation_hint(PresentationHint::Async);
    surface.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    // Tiled (non-fullscreen) window requesting Async is NOT tearing-eligible even with opt-in.
    let scanout = OutputScanoutState::from_leaf_state(comp.state(), mid);
    assert!(!scanout.has_fullscreen_window);
    assert!(!scanout.tearing_allowed(true));

    // Enter fullscreen on the focused window.
    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen { target: None })
        .expect("toggle fullscreen");
    pump(&mut comp, &conn, &mut queue, &mut data);

    let scanout_fs = OutputScanoutState::from_leaf_state(comp.state(), mid);
    assert!(scanout_fs.is_unoccluded_fullscreen());
    assert!(scanout_fs.fullscreen_requests_async_flip);
    // Opt-in config gating: false by default, true only when output enables `allow-tearing`.
    assert!(!scanout_fs.tearing_allowed(false));
    assert!(scanout_fs.tearing_allowed(true));

    // Locking the session MUST immediately forbid tearing.
    let lock_mgr = data
        .session_lock_manager
        .clone()
        .expect("ext_session_lock_manager_v1");
    let lock = lock_mgr.lock(&qh, ());
    pump(&mut comp, &conn, &mut queue, &mut data);
    assert!(data.lock_locked);

    let scanout_locked = OutputScanoutState::from_leaf_state(comp.state(), mid);
    assert!(scanout_locked.session_locked);
    assert!(!scanout_locked.tearing_allowed(true));

    // Unlocking restores tearing eligibility.
    lock.unlock_and_destroy();
    pump(&mut comp, &conn, &mut queue, &mut data);
    let scanout_unlocked = OutputScanoutState::from_leaf_state(comp.state(), mid);
    assert!(scanout_unlocked.tearing_allowed(true));
}

#[test]
fn fifo_v1_blocks_and_releases_on_vblank_and_fallback_including_subsurfaces() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let mid = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let (conn, mut queue, mut data) = connect_pacing_client(&mut comp);
    let qh = queue.handle();
    let fifo_mgr = data
        .fifo_manager
        .clone()
        .expect("wp_fifo_manager_v1 global must be advertised");
    let subcompositor = data.subcompositor.clone().expect("wl_subcompositor global");

    let (surface, _xdg_surface, _toplevel, _pool1, _buf1, wid) =
        map_toplevel(&mut comp, &conn, &mut queue, &mut data, 64, 64);
    let server_surface = comp
        .state()
        .mapped_windows
        .get(&wid)
        .and_then(|w| w.wl_surface())
        .expect("server wl_surface");
    assert_eq!(committed_buffer_size(&server_surface), Some((64, 64)));

    // 1. Toplevel FIFO barrier: commit 1 sets barrier, commit 2 waits on barrier.
    let fifo = fifo_mgr.get_fifo(&surface, &qh, ());
    let (_pool2, buf2) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 96, 96);
    fifo.set_barrier();
    surface.attach(Some(&buf2), 0, 0);
    surface.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(committed_buffer_size(&server_surface), Some((96, 96)));

    let (_pool3, buf3) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 128, 128);
    fifo.wait_barrier();
    fifo.set_barrier();
    surface.attach(Some(&buf3), 0, 0);
    surface.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);
    // Commit 2 MUST remain blocked until vblank clears the barrier.
    assert_eq!(committed_buffer_size(&server_surface), Some((96, 96)));

    // Simulate vblank signaling output commit barriers -> unblocks Commit 2 via `blocker_cleared`.
    let layout = comp.state().cached_layout(mid);
    let now: Timestamp = comp.state().clock.now().into();
    let notified =
        render::signal_output_commit_barriers(comp.state_mut(), mid, layout.as_deref(), now);
    assert_eq!(notified, 1);
    assert_eq!(committed_buffer_size(&server_surface), Some((128, 128)));

    // 2. Desync subsurface FIFO barrier: verify `with_surface_tree_downward` unblocks children.
    let sub_surface = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let subsurface = subcompositor.get_subsurface(&sub_surface, &surface, &qh, ());
    subsurface.set_desync();
    let (_sub_pool1, sub_buf1) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 32, 32);
    let sub_fifo = fifo_mgr.get_fifo(&sub_surface, &qh, ());
    sub_fifo.set_barrier();
    sub_surface.attach(Some(&sub_buf1), 0, 0);
    sub_surface.commit();
    surface.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    let server_sub = first_child_subsurface(&server_surface).expect("child subsurface");
    assert_eq!(committed_buffer_size(&server_sub), Some((32, 32)));

    let (_sub_pool2, sub_buf2) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 48, 48);
    sub_fifo.wait_barrier();
    sub_surface.attach(Some(&sub_buf2), 0, 0);
    sub_surface.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);
    // Blocked on subsurface FIFO barrier!
    assert_eq!(committed_buffer_size(&server_sub), Some((32, 32)));

    let layout = comp.state().cached_layout(mid);
    let now: Timestamp = comp.state().clock.now().into();
    let notified =
        render::signal_output_commit_barriers(comp.state_mut(), mid, layout.as_deref(), now);
    assert_eq!(notified, 1);
    assert_eq!(committed_buffer_size(&server_sub), Some((48, 48)));

    // 3. Unviewed workspace / fallback timer: hidden windows MUST NOT deadlock on FIFO.
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .expect("focus workspace 2");
    pump(&mut comp, &conn, &mut queue, &mut data);

    // Commit a fresh barrier while hidden on workspace "1", then commit a frame waiting on it.
    fifo.set_barrier();
    surface.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    let (_pool4, buf4) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 160, 160);
    fifo.wait_barrier();
    surface.attach(Some(&buf4), 0, 0);
    surface.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(committed_buffer_size(&server_surface), Some((128, 128)));

    // Output vblank for workspace "2" does NOT touch hidden workspace "1".
    let layout = comp.state().cached_layout(mid);
    let now: Timestamp = comp.state().clock.now().into();
    assert_eq!(
        render::signal_output_commit_barriers(comp.state_mut(), mid, layout.as_deref(), now),
        0
    );
    assert_eq!(committed_buffer_size(&server_surface), Some((128, 128)));

    // Fallback tick clears hidden window's FIFO barrier so it never deadlocks.
    let active_monitors = HashSet::from([mid]);
    let notified = render::signal_fallback_commit_barriers(comp.state_mut(), &active_monitors, now);
    assert_eq!(notified, 1);
    assert_eq!(committed_buffer_size(&server_surface), Some((160, 160)));
}

#[test]
fn commit_timing_v1_holds_until_target_timestamp_including_subsurfaces() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let mid = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let (conn, mut queue, mut data) = connect_pacing_client(&mut comp);
    let qh = queue.handle();
    let timing_mgr = data
        .commit_timing_manager
        .clone()
        .expect("wp_commit_timing_manager_v1 global must be advertised");
    let subcompositor = data.subcompositor.clone().expect("wl_subcompositor global");

    let (surface, _xdg_surface, _toplevel, _pool1, _buf1, wid) =
        map_toplevel(&mut comp, &conn, &mut queue, &mut data, 64, 64);
    let server_surface = comp
        .state()
        .mapped_windows
        .get(&wid)
        .and_then(|w| w.wl_surface())
        .expect("server wl_surface");
    assert_eq!(committed_buffer_size(&server_surface), Some((64, 64)));
    assert!(render::next_commit_timer_deadline(comp.state()).is_none());

    // Schedule a commit 5 seconds in the future relative to the compositor's monotonic clock.
    let base: Duration = comp.state().clock.now().into();
    let target = base + Duration::from_secs(5);
    let secs = target.as_secs();
    let tv_sec_hi = (secs >> 32) as u32;
    let tv_sec_lo = (secs & 0xFFFF_FFFF) as u32;
    let tv_nsec = target.subsec_nanos();

    let timer = timing_mgr.get_timer(&surface, &qh, ());
    let (_pool2, buf2) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 128, 128);
    timer.set_timestamp(tv_sec_hi, tv_sec_lo, tv_nsec);
    surface.attach(Some(&buf2), 0, 0);
    surface.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    // Commit MUST be held before the target timestamp.
    assert_eq!(committed_buffer_size(&server_surface), Some((64, 64)));
    assert!(render::next_commit_timer_deadline(comp.state()).is_some());
    assert!(render::commit_timer_timeout(comp.state()).is_some_and(|wait| wait > Duration::ZERO));

    // Signaling before the target timestamp MUST NOT release the commit.
    let before_target: Timestamp = Time::<Monotonic>::from(target - Duration::from_secs(1)).into();
    let layout = comp.state().cached_layout(mid);
    assert_eq!(
        render::signal_output_commit_barriers(
            comp.state_mut(),
            mid,
            layout.as_deref(),
            before_target,
        ),
        0
    );
    assert_eq!(committed_buffer_size(&server_surface), Some((64, 64)));

    // Signaling at or past the target timestamp MUST unblock the commit immediately.
    let at_target: Timestamp = Time::<Monotonic>::from(target).into();
    assert_eq!(
        render::signal_output_commit_barriers(comp.state_mut(), mid, layout.as_deref(), at_target),
        1
    );
    assert_eq!(committed_buffer_size(&server_surface), Some((128, 128)));
    assert!(render::next_commit_timer_deadline(comp.state()).is_none());

    // Subsurface commit-timing: verify `with_surface_tree_downward` unblocks timed subsurfaces.
    let sub_surface = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let subsurface = subcompositor.get_subsurface(&sub_surface, &surface, &qh, ());
    subsurface.set_desync();
    let (_sub_pool1, sub_buf1) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 24, 24);
    sub_surface.attach(Some(&sub_buf1), 0, 0);
    sub_surface.commit();
    surface.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    let server_sub = first_child_subsurface(&server_surface).expect("child subsurface");
    assert_eq!(committed_buffer_size(&server_sub), Some((24, 24)));

    let sub_target = base + Duration::from_secs(10);
    let sub_secs = sub_target.as_secs();
    let sub_timer = timing_mgr.get_timer(&sub_surface, &qh, ());
    let (_sub_pool2, sub_buf2) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 48, 48);
    sub_timer.set_timestamp(
        (sub_secs >> 32) as u32,
        (sub_secs & 0xFFFF_FFFF) as u32,
        sub_target.subsec_nanos(),
    );
    sub_surface.attach(Some(&sub_buf2), 0, 0);
    sub_surface.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    assert_eq!(committed_buffer_size(&server_sub), Some((24, 24)));
    assert!(render::next_commit_timer_deadline(comp.state()).is_some());

    let at_sub_target: Timestamp = Time::<Monotonic>::from(sub_target).into();
    assert_eq!(
        render::signal_expired_commit_timers(comp.state_mut(), at_sub_target),
        1
    );
    assert_eq!(committed_buffer_size(&server_sub), Some((48, 48)));
    assert!(render::next_commit_timer_deadline(comp.state()).is_none());
}

#[test]
fn expired_commit_timers_and_fallback_preserve_active_visible_fifo_barriers() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let mid = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let (conn, mut queue, mut data) = connect_pacing_client(&mut comp);
    let qh = queue.handle();
    let fifo_mgr = data.fifo_manager.clone().expect("wp_fifo_manager_v1");
    let timing_mgr = data
        .commit_timing_manager
        .clone()
        .expect("wp_commit_timing_manager_v1");

    // Map Window A on workspace "1" (hidden once we switch to workspace "2").
    let (surf_a, _xdg_a, _top_a, _pool_a1, _buf_a1, wid_a) =
        map_toplevel(&mut comp, &conn, &mut queue, &mut data, 40, 40);
    let server_a = comp
        .state()
        .mapped_windows
        .get(&wid_a)
        .and_then(|w| w.wl_surface())
        .expect("server surface A");

    // Switch to workspace "2" and map Window B (visible on active monitor `mid`).
    comp.state_mut()
        .apply_core_action(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .expect("focus workspace 2");
    pump(&mut comp, &conn, &mut queue, &mut data);

    let surf_b = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let xdg_b = data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&surf_b, &qh, ());
    let _top_b = xdg_b.get_toplevel(&qh, ());
    surf_b.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);
    let (_pool_b1, buf_b1) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 60, 60);
    surf_b.attach(Some(&buf_b1), 0, 0);
    surf_b.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    let wid_b = comp
        .state()
        .mapped_windows
        .keys()
        .copied()
        .find(|&id| id != wid_a)
        .expect("mapped window B");
    let server_b = comp
        .state()
        .mapped_windows
        .get(&wid_b)
        .and_then(|w| w.wl_surface())
        .expect("server surface B");

    // Set active FIFO barriers + waiting commits on both hidden Window A and visible Window B.
    let fifo_a = fifo_mgr.get_fifo(&surf_a, &qh, ());
    fifo_a.set_barrier();
    surf_a.commit();
    let fifo_b = fifo_mgr.get_fifo(&surf_b, &qh, ());
    fifo_b.set_barrier();
    surf_b.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    let (_pool_a2, buf_a2) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 44, 44);
    fifo_a.wait_barrier();
    surf_a.attach(Some(&buf_a2), 0, 0);
    surf_a.commit();

    let (_pool_b2, buf_b2) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 66, 66);
    fifo_b.wait_barrier();
    surf_b.attach(Some(&buf_b2), 0, 0);
    surf_b.commit();

    // Also map a third timed commit on Window C (visible on workspace "2") using wp_commit_timing_v1.
    let surf_c = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let xdg_c = data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&surf_c, &qh, ());
    let _top_c = xdg_c.get_toplevel(&qh, ());
    surf_c.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);
    let (_pool_c1, buf_c1) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 80, 80);
    surf_c.attach(Some(&buf_c1), 0, 0);
    surf_c.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    let wid_c = comp
        .state()
        .mapped_windows
        .keys()
        .copied()
        .find(|&id| id != wid_a && id != wid_b)
        .expect("mapped window C");
    let server_c = comp
        .state()
        .mapped_windows
        .get(&wid_c)
        .and_then(|w| w.wl_surface())
        .expect("server surface C");

    let base: Duration = comp.state().clock.now().into();
    let target = base + Duration::from_secs(3);
    let secs = target.as_secs();
    let timer_c = timing_mgr.get_timer(&surf_c, &qh, ());
    let (_pool_c2, buf_c2) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 88, 88);
    timer_c.set_timestamp(
        (secs >> 32) as u32,
        (secs & 0xFFFF_FFFF) as u32,
        target.subsec_nanos(),
    );
    surf_c.attach(Some(&buf_c2), 0, 0);
    surf_c.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    assert_eq!(committed_buffer_size(&server_a), Some((40, 40)));
    assert_eq!(committed_buffer_size(&server_b), Some((60, 60)));
    assert_eq!(committed_buffer_size(&server_c), Some((80, 80)));

    // 1. `signal_expired_commit_timers` MUST unblock timed Window C WITHOUT clearing FIFO
    //    barriers on either hidden Window A or visible Window B.
    let at_target: Timestamp = Time::<Monotonic>::from(target).into();
    assert_eq!(
        render::signal_expired_commit_timers(comp.state_mut(), at_target),
        1
    );
    assert_eq!(committed_buffer_size(&server_c), Some((88, 88)));
    assert_eq!(committed_buffer_size(&server_a), Some((40, 40)));
    assert_eq!(committed_buffer_size(&server_b), Some((60, 60)));

    // 2. `signal_fallback_commit_barriers` with `mid` active MUST clear hidden Window A's FIFO
    //    barrier while preserving visible Window B's FIFO barrier for vblank.
    let active_monitors = HashSet::from([mid]);
    assert_eq!(
        render::signal_fallback_commit_barriers(comp.state_mut(), &active_monitors, at_target),
        1
    );
    assert_eq!(committed_buffer_size(&server_a), Some((44, 44)));
    assert_eq!(committed_buffer_size(&server_b), Some((60, 60)));

    // 3. Output vblank on `mid` finally clears visible Window B's FIFO barrier.
    let layout = comp.state().cached_layout(mid);
    assert_eq!(
        render::signal_output_commit_barriers(comp.state_mut(), mid, layout.as_deref(), at_target),
        1
    );
    assert_eq!(committed_buffer_size(&server_b), Some((66, 66)));
}

#[test]
fn has_occluded_or_unviewed_windows_returns_true_when_session_locked_with_mapped_windows() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let mid = comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    let (conn, mut queue, mut data) = connect_pacing_client(&mut comp);
    let qh = queue.handle();

    // No mapped windows -> false even when locked.
    assert!(!render::has_occluded_or_unviewed_windows(
        comp.state(),
        |_| { true }
    ));
    let lock_mgr = data
        .session_lock_manager
        .clone()
        .expect("ext_session_lock_manager_v1");
    let lock = lock_mgr.lock(&qh, ());
    pump(&mut comp, &conn, &mut queue, &mut data);
    assert!(data.lock_locked);
    assert!(!render::has_occluded_or_unviewed_windows(
        comp.state(),
        |_| { true }
    ));

    lock.unlock_and_destroy();
    pump(&mut comp, &conn, &mut queue, &mut data);
    assert!(!comp.state().is_session_locked());

    // Map a single visible window on active monitor `mid`.
    let (_surf, _xdg, _top, _pool, _buf, _wid) =
        map_toplevel(&mut comp, &conn, &mut queue, &mut data, 400, 300);

    // Unlocked + visible on active monitor -> false.
    assert!(!render::has_occluded_or_unviewed_windows(
        comp.state(),
        |m| m == mid
    ));

    // Locked with mapped window -> true (all desktop windows are occluded by session lock).
    let lock2 = lock_mgr.lock(&qh, ());
    pump(&mut comp, &conn, &mut queue, &mut data);
    assert!(comp.state().is_session_locked());
    assert!(render::has_occluded_or_unviewed_windows(
        comp.state(),
        |m| { m == mid }
    ));

    // LockedClientDied with mapped window -> still true.
    comp.state_mut().session_lock = SessionLockState::LockedClientDied;
    assert!(render::has_occluded_or_unviewed_windows(
        comp.state(),
        |m| { m == mid }
    ));

    // Unlocking returns to false.
    comp.state_mut().session_lock = SessionLockState::Unlocked;
    let _ = lock2;
    assert!(!render::has_occluded_or_unviewed_windows(
        comp.state(),
        |m| m == mid
    ));
}

#[test]
fn output_scanout_state_rejects_ime_popup_and_dnd_icon_occlusion() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let mid = comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    let (conn, mut queue, mut data) = connect_pacing_client(&mut comp);
    let qh = queue.handle();

    let (_surf, _xdg, _top, _pool, _buf, wid) =
        map_toplevel(&mut comp, &conn, &mut queue, &mut data, 1280, 720);

    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen { target: None })
        .expect("toggle fullscreen");
    pump(&mut comp, &conn, &mut queue, &mut data);

    let baseline = OutputScanoutState::from_leaf_state(comp.state(), mid);
    assert!(baseline.is_unoccluded_fullscreen());
    assert!(!baseline.has_ime_popup);
    assert!(!baseline.has_dnd_icon);

    // 1. Active DnD icon with pointer inside monitor `mid` occludes fullscreen direct scanout.
    let dnd_server_surf = comp
        .state()
        .mapped_windows
        .get(&wid)
        .and_then(|w| w.wl_surface())
        .expect("window wl_surface");
    comp.state_mut().pointer.location = (200.0, 200.0).into();
    comp.state_mut().dnd_icon = Some(DndIcon {
        surface: dnd_server_surf,
        offset: (0, 0).into(),
    });
    let with_dnd = OutputScanoutState::from_leaf_state(comp.state(), mid);
    assert!(with_dnd.has_dnd_icon);
    assert!(!with_dnd.is_unoccluded_fullscreen());

    // Moving pointer outside monitor `mid` means DnD icon does not occlude `mid`.
    comp.state_mut().pointer.location = (2000.0, 200.0).into();
    let dnd_other_mon = OutputScanoutState::from_leaf_state(comp.state(), mid);
    assert!(!dnd_other_mon.has_dnd_icon);
    assert!(dnd_other_mon.is_unoccluded_fullscreen());

    comp.state_mut().dnd_icon = None;

    // 2. Active IME popup anchored to the focused fullscreen window occludes direct scanout.
    let seat = data.seat.clone().expect("wl_seat");
    let ti = data
        .text_input_manager
        .as_ref()
        .expect("zwp_text_input_manager_v3")
        .get_text_input(&seat, &qh, ());
    ti.enable();
    ti.set_cursor_rectangle(40, 40, 10, 20);
    ti.commit();

    let im = data
        .input_method_manager
        .as_ref()
        .expect("zwp_input_method_manager_v2")
        .get_input_method(&seat, &qh, ());
    let ime_surf = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let _ime_popup = im.get_input_popup_surface(&ime_surf, &qh, ());
    let (_ime_pool, ime_buf) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 120, 40);
    ime_surf.attach(Some(&ime_buf), 0, 0);
    ime_surf.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    let with_ime = OutputScanoutState::from_leaf_state(comp.state(), mid);
    assert!(with_ime.has_ime_popup);
    assert!(!with_ime.is_unoccluded_fullscreen());
}

#[test]
fn commit_timer_fast_path_flag_arms_on_pre_commit_and_clears_when_drained() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let _mid = comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    let (conn, mut queue, mut data) = connect_pacing_client(&mut comp);
    let qh = queue.handle();
    let timing_mgr = data
        .commit_timing_manager
        .clone()
        .expect("wp_commit_timing_manager_v1");

    // Fast-path flag starts false.
    assert!(!comp.state().has_pending_commit_timers.get());
    assert!(render::next_commit_timer_deadline(comp.state()).is_none());

    let (surf, _xdg, _top, _pool1, _buf1, wid) =
        map_toplevel(&mut comp, &conn, &mut queue, &mut data, 100, 100);
    let server_surf = comp
        .state()
        .mapped_windows
        .get(&wid)
        .and_then(|w| w.wl_surface())
        .expect("server surface");

    // Normal commits without wp_commit_timing_v1 never arm the flag.
    assert!(!comp.state().has_pending_commit_timers.get());

    // Setting a commit timestamp arms `has_pending_commit_timers` in the pre-commit hook
    // even while Smithay blocks `CompositorHandler::commit`.
    let base: Duration = comp.state().clock.now().into();
    let target = base + Duration::from_secs(5);
    let secs = target.as_secs();
    let timer = timing_mgr.get_timer(&surf, &qh, ());
    let (_pool2, buf2) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 150, 150);
    timer.set_timestamp(
        (secs >> 32) as u32,
        (secs & 0xFFFF_FFFF) as u32,
        target.subsec_nanos(),
    );
    surf.attach(Some(&buf2), 0, 0);
    surf.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    assert!(comp.state().has_pending_commit_timers.get());
    assert_eq!(committed_buffer_size(&server_surf), Some((100, 100)));
    assert!(render::next_commit_timer_deadline(comp.state()).is_some());

    // Signaling expired timers unblocks the commit; the next deadline query finds none and
    // clears `has_pending_commit_timers` back to false.
    let at_target: Timestamp = Time::<Monotonic>::from(target).into();
    assert_eq!(
        render::signal_expired_commit_timers(comp.state_mut(), at_target),
        1
    );
    assert_eq!(committed_buffer_size(&server_surf), Some((150, 150)));
    assert!(render::next_commit_timer_deadline(comp.state()).is_none());
    assert!(!comp.state().has_pending_commit_timers.get());
}

#[test]
fn layer_popup_fifo_and_commit_timing_barriers_are_signaled() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let mid = comp.add_output("DP-1", (1280, 720), 1.0, (0, 0));

    let (conn, mut queue, mut data) = connect_pacing_client(&mut comp);
    let qh = queue.handle();
    let fifo_mgr = data.fifo_manager.clone().expect("wp_fifo_manager_v1");
    let timing_mgr = data
        .commit_timing_manager
        .clone()
        .expect("wp_commit_timing_manager_v1");

    // Create and map a Top-layer surface.
    let layer_wl = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let layer_surf = data
        .layer_shell
        .as_ref()
        .expect("zwlr_layer_shell_v1")
        .get_layer_surface(
            &layer_wl,
            Some(&data.outputs[0]),
            ClientLayer::Top,
            "panel".to_string(),
            &qh,
            (),
        );
    layer_surf.set_size(1280, 32);
    layer_surf.set_anchor(LayerAnchor::Top | LayerAnchor::Left | LayerAnchor::Right);
    layer_wl.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    let (_lpool, lbuf) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 1280, 32);
    layer_wl.attach(Some(&lbuf), 0, 0);
    layer_wl.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    // Attach an xdg_popup to the layer surface.
    let popup_wl = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let popup_xdg = data
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&popup_wl, &qh, ());
    let pos = data.wm_base.as_ref().unwrap().create_positioner(&qh, ());
    pos.set_size(100, 80);
    pos.set_anchor_rect(10, 0, 20, 32);
    pos.set_anchor(Anchor::BottomLeft);
    pos.set_gravity(Gravity::BottomRight);
    let xdg_popup = popup_xdg.get_popup(None, &pos, &qh, ());
    layer_surf.get_popup(&xdg_popup);
    popup_wl.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    let (_ppool1, pbuf1) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 100, 80);
    popup_wl.attach(Some(&pbuf1), 0, 0);
    popup_wl.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    let output = comp.state().outputs.get(&mid).cloned().expect("output");
    let server_popup = {
        let map = desktop::layer_map_for_output(&output);
        let layer = map.layers().next().expect("mapped layer");
        PopupManager::popups_for_surface(layer.wl_surface())
            .next()
            .expect("mapped layer popup")
            .0
            .wl_surface()
            .clone()
    };
    assert_eq!(committed_buffer_size(&server_popup), Some((100, 80)));

    // 1. wp_commit_timing_v1 on layer popup: deadline discovered and expired timer signaled.
    let base: Duration = comp.state().clock.now().into();
    let target = base + Duration::from_secs(4);
    let secs = target.as_secs();
    let popup_timer = timing_mgr.get_timer(&popup_wl, &qh, ());
    let (_ppool2, pbuf2) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 110, 80);
    popup_timer.set_timestamp(
        (secs >> 32) as u32,
        (secs & 0xFFFF_FFFF) as u32,
        target.subsec_nanos(),
    );
    popup_wl.attach(Some(&pbuf2), 0, 0);
    popup_wl.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    assert_eq!(committed_buffer_size(&server_popup), Some((100, 80)));
    assert!(render::next_commit_timer_deadline(comp.state()).is_some());

    let at_target: Timestamp = Time::<Monotonic>::from(target).into();
    assert_eq!(
        render::signal_expired_commit_timers(comp.state_mut(), at_target),
        1
    );
    assert_eq!(committed_buffer_size(&server_popup), Some((110, 80)));
    assert!(render::next_commit_timer_deadline(comp.state()).is_none());

    // 2. wp_fifo_v1 on layer popup: signaled by signal_output_commit_barriers.
    let popup_fifo = fifo_mgr.get_fifo(&popup_wl, &qh, ());
    popup_fifo.set_barrier();
    popup_wl.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    let (_ppool3, pbuf3) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 120, 80);
    popup_fifo.wait_barrier();
    popup_wl.attach(Some(&pbuf3), 0, 0);
    popup_wl.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(committed_buffer_size(&server_popup), Some((110, 80)));

    let layout = comp.state().cached_layout(mid);
    assert_eq!(
        render::signal_output_commit_barriers(comp.state_mut(), mid, layout.as_deref(), at_target),
        1
    );
    assert_eq!(committed_buffer_size(&server_popup), Some((120, 80)));

    // 3. wp_fifo_v1 on layer popup when output is inactive (DPMS-off / fallback): signaled by
    //    signal_fallback_commit_barriers.
    popup_fifo.set_barrier();
    popup_wl.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    let (_ppool4, pbuf4) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 130, 80);
    popup_fifo.wait_barrier();
    popup_wl.attach(Some(&pbuf4), 0, 0);
    popup_wl.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);
    assert_eq!(committed_buffer_size(&server_popup), Some((120, 80)));

    let no_active_monitors = HashSet::new();
    assert_eq!(
        render::signal_fallback_commit_barriers(comp.state_mut(), &no_active_monitors, at_target),
        1
    );
    assert_eq!(committed_buffer_size(&server_popup), Some((130, 80)));
}

#[test]
fn tearing_control_subsurface_async_hint_enables_fullscreen_tearing() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let mid = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let (conn, mut queue, mut data) = connect_pacing_client(&mut comp);
    let qh = queue.handle();
    let tearing_mgr = data
        .tearing_manager
        .clone()
        .expect("wp_tearing_control_manager_v1");
    let subcompositor = data.subcompositor.clone().expect("wl_subcompositor");

    let (surface, _xdg_surface, _toplevel, _pool, _buf, wid) =
        map_toplevel(&mut comp, &conn, &mut queue, &mut data, 1920, 1080);
    let server_surface = comp
        .state()
        .mapped_windows
        .get(&wid)
        .and_then(|w| w.wl_surface())
        .expect("server wl_surface");

    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen { target: None })
        .expect("toggle fullscreen");
    pump(&mut comp, &conn, &mut queue, &mut data);

    // Baseline: root surface has default Vsync hint -> tearing not allowed.
    assert!(!tearing::surface_requests_async_flip(&server_surface));
    let baseline = OutputScanoutState::from_leaf_state(comp.state(), mid);
    assert!(baseline.is_unoccluded_fullscreen());
    assert!(!baseline.fullscreen_requests_async_flip);
    assert!(!baseline.tearing_allowed(true));

    // Attach a child wl_subsurface that requests `PresentationHint::Async`.
    let sub_wl = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let _subsurface = subcompositor.get_subsurface(&sub_wl, &surface, &qh, ());
    let (_sub_pool, sub_buf) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 640, 480);
    let sub_tc = tearing_mgr.get_tearing_control(&sub_wl, &qh, ());
    sub_tc.set_presentation_hint(PresentationHint::Async);
    sub_wl.attach(Some(&sub_buf), 0, 0);
    sub_wl.commit();
    surface.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    assert!(!tearing::surface_requests_async_flip(&server_surface));
    assert!(tearing::surface_tree_requests_async_flip(&server_surface));
    let scanout = OutputScanoutState::from_leaf_state(comp.state(), mid);
    assert!(scanout.is_unoccluded_fullscreen());
    assert!(scanout.fullscreen_requests_async_flip);
    assert!(!scanout.tearing_allowed(false));
    assert!(scanout.tearing_allowed(true));
}

#[test]
fn overlay_layer_surface_occludes_fullscreen_and_forbids_tearing() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let mid = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

    let (conn, mut queue, mut data) = connect_pacing_client(&mut comp);
    let qh = queue.handle();
    let tearing_mgr = data
        .tearing_manager
        .clone()
        .expect("wp_tearing_control_manager_v1");

    let (surface, _xdg_surface, _toplevel, _pool, _buf, _wid) =
        map_toplevel(&mut comp, &conn, &mut queue, &mut data, 1920, 1080);
    let tc = tearing_mgr.get_tearing_control(&surface, &qh, ());
    tc.set_presentation_hint(PresentationHint::Async);
    surface.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    comp.state_mut()
        .apply_core_action(CoreAction::ToggleFullscreen { target: None })
        .expect("toggle fullscreen");
    pump(&mut comp, &conn, &mut queue, &mut data);

    // Baseline: unoccluded fullscreen with Async hint allows tearing when opted in.
    let baseline = OutputScanoutState::from_leaf_state(comp.state(), mid);
    assert!(baseline.is_unoccluded_fullscreen());
    assert!(baseline.tearing_allowed(true));

    // Map an Overlay-layer surface (e.g. notification / launcher) on DP-1.
    let layer_wl = data.compositor.as_ref().unwrap().create_surface(&qh, ());
    let layer_surf = data
        .layer_shell
        .as_ref()
        .expect("zwlr_layer_shell_v1")
        .get_layer_surface(
            &layer_wl,
            Some(&data.outputs[0]),
            ClientLayer::Overlay,
            "osd".to_string(),
            &qh,
            (),
        );
    layer_surf.set_size(300, 60);
    layer_surf.set_anchor(LayerAnchor::Top | LayerAnchor::Right);
    layer_wl.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    let (_lpool, lbuf) = create_shm_buffer(data.shm.as_ref().unwrap(), &qh, 300, 60);
    layer_wl.attach(Some(&lbuf), 0, 0);
    layer_wl.commit();
    pump(&mut comp, &conn, &mut queue, &mut data);

    let occluded = OutputScanoutState::from_leaf_state(comp.state(), mid);
    assert!(occluded.has_overlay_layer);
    assert!(!occluded.is_unoccluded_fullscreen());
    assert!(!occluded.tearing_allowed(true));
}
