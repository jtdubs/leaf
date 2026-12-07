//! Headless Wayland protocol integration tests for gaming & frame pacing:
//! `wp_tearing_control_v1`, `wp_fifo_v1`, and `wp_commit_timing_v1`.

mod common;

use std::cell::RefCell;
use std::collections::HashSet;
use std::time::Duration;

use common::{create_shm_buffer, roundtrip_client};
use leaf::HeadlessCompositor;
use leaf::backend::udev::surface::OutputScanoutState;
use leaf::handlers::tearing::{self, TearingHint};
use leaf::render;
use leaf_config::Config;
use leaf_core::{CoreAction, WindowId};
use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface as ServerWlSurface;
use smithay::utils::{Monotonic, Time};
use smithay::wayland::commit_timing::Timestamp;
use smithay::wayland::compositor::{self, TraversalAction};
use wayland_client::backend::WaylandError;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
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
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

#[derive(Default)]
struct PacingClientData {
    compositor: Option<WlCompositor>,
    subcompositor: Option<WlSubcompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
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
delegate_noop!(PacingClientData: ignore ExtSessionLockManagerV1);
delegate_noop!(PacingClientData: ignore WpTearingControlManagerV1);
delegate_noop!(PacingClientData: ignore WpTearingControlV1);
delegate_noop!(PacingClientData: ignore WpFifoManagerV1);
delegate_noop!(PacingClientData: ignore WpFifoV1);
delegate_noop!(PacingClientData: ignore WpCommitTimingManagerV1);
delegate_noop!(PacingClientData: ignore WpCommitTimerV1);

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
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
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
