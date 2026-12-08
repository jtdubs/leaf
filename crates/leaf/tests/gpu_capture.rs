//! Headless Wayland protocol and offscreen `GlesRenderer` pixel-assertion tests for
//! GPU-accelerated screen capture (`ext_image_copy_capture_v1` & `zwlr_export_dmabuf_manager_v1`).

mod common;

use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use std::time::Duration;

use common::{
    assert_rgb_near, create_offscreen_renderer, create_shm_buffer_fn, read_shm_bgra_as_rgba,
    roundtrip_client, unique_temp_path,
};

use leaf::handlers::export_dmabuf;
use leaf::handlers::image_capture;
use leaf::render::cursor::CursorThemeCache;
use leaf::{HeadlessCompositor, SessionLockState};
use leaf_config::Config;
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::reexports::wayland_protocols_wlr::export_dmabuf::v1::server::zwlr_export_dmabuf_frame_v1::CancelReason as ServerCancelReason;
use smithay::utils::{Point, Transform};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1::{
    self, ExtForeignToplevelHandleV1,
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_list_v1::{
    self, ExtForeignToplevelListV1,
};
use wayland_protocols::ext::image_capture_source::v1::client::ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1;
use wayland_protocols::ext::image_capture_source::v1::client::ext_image_capture_source_v1::ExtImageCaptureSourceV1;
use wayland_protocols::ext::image_capture_source::v1::client::ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1;
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_frame_v1::{
    self, ExtImageCopyCaptureFrameV1, FailureReason,
};
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_manager_v1::{
    ExtImageCopyCaptureManagerV1, Options as CaptureOptions,
};
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_session_v1::{
    self, ExtImageCopyCaptureSessionV1,
};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::{
    self, ExtSessionLockV1,
};
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};
use wayland_protocols_wlr::export_dmabuf::v1::client::zwlr_export_dmabuf_frame_v1::{
    self, CancelReason as ClientCancelReason, ZwlrExportDmabufFrameV1,
};
use wayland_protocols_wlr::export_dmabuf::v1::client::zwlr_export_dmabuf_manager_v1::ZwlrExportDmabufManagerV1;

#[derive(Debug, Default, Clone)]
struct ConfigureState {
    width: i32,
    height: i32,
    serial: Option<u32>,
}

#[derive(Debug, Default, Clone)]
struct ForeignToplevelRecord {
    handle: Option<ExtForeignToplevelHandleV1>,
    title: String,
    app_id: String,
    closed: bool,
}

#[derive(Debug, Default, Clone)]
struct SessionEvents {
    buffer_size: Option<(u32, u32)>,
    shm_formats: Vec<wl_shm::Format>,
    done_count: usize,
    stopped: bool,
}

#[derive(Debug, Default, Clone)]
struct FrameEvents {
    transform: Option<wl_output::Transform>,
    damage: Vec<(i32, i32, i32, i32)>,
    presentation_time: Option<(u32, u32, u32)>,
    ready: bool,
    failed: Option<FailureReason>,
}

#[derive(Debug, Default, Clone)]
struct ExportDmabufEvents {
    cancelled: Option<ClientCancelReason>,
}

#[derive(Default)]
struct CaptureClientData {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    outputs: Vec<WlOutput>,
    session_lock_manager: Option<ExtSessionLockManagerV1>,
    foreign_toplevel_list: Option<ExtForeignToplevelListV1>,
    output_source_manager: Option<ExtOutputImageCaptureSourceManagerV1>,
    toplevel_source_manager: Option<ExtForeignToplevelImageCaptureSourceManagerV1>,
    copy_capture_manager: Option<ExtImageCopyCaptureManagerV1>,
    export_dmabuf_manager: Option<ZwlrExportDmabufManagerV1>,

    configure: ConfigureState,
    lock_locked: bool,
    lock_finished: bool,
    foreign_toplevels: Vec<ForeignToplevelRecord>,
    sessions: Vec<SessionEvents>,
    frames: Vec<FrameEvents>,
    export_frames: Vec<ExportDmabufEvents>,
}

delegate_noop!(CaptureClientData: ignore WlCompositor);
delegate_noop!(CaptureClientData: ignore WlSurface);
delegate_noop!(CaptureClientData: ignore WlShm);
delegate_noop!(CaptureClientData: ignore WlShmPool);
delegate_noop!(CaptureClientData: ignore WlBuffer);
delegate_noop!(CaptureClientData: ignore WlOutput);
delegate_noop!(CaptureClientData: ignore ExtSessionLockManagerV1);
delegate_noop!(CaptureClientData: ignore ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(CaptureClientData: ignore ExtForeignToplevelImageCaptureSourceManagerV1);
delegate_noop!(CaptureClientData: ignore ExtImageCaptureSourceV1);
delegate_noop!(CaptureClientData: ignore ExtImageCopyCaptureManagerV1);
delegate_noop!(CaptureClientData: ignore ZwlrExportDmabufManagerV1);

impl Dispatch<WlRegistry, ()> for CaptureClientData {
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
                    state.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base =
                        Some(registry.bind::<XdgWmBase, _, _>(name, version.min(5), qh, ()));
                }
                "wl_output" => {
                    let out = registry.bind::<WlOutput, _, _>(name, version.min(4), qh, ());
                    state.outputs.push(out);
                }
                "ext_session_lock_manager_v1" => {
                    state.session_lock_manager =
                        Some(registry.bind::<ExtSessionLockManagerV1, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ));
                }
                "ext_foreign_toplevel_list_v1" => {
                    state.foreign_toplevel_list =
                        Some(registry.bind::<ExtForeignToplevelListV1, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ));
                }
                "ext_output_image_capture_source_manager_v1" => {
                    state.output_source_manager =
                        Some(registry.bind::<ExtOutputImageCaptureSourceManagerV1, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ));
                }
                "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                    state.toplevel_source_manager = Some(
                        registry.bind::<ExtForeignToplevelImageCaptureSourceManagerV1, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ),
                    );
                }
                "ext_image_copy_capture_manager_v1" => {
                    state.copy_capture_manager =
                        Some(registry.bind::<ExtImageCopyCaptureManagerV1, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ));
                }
                "zwlr_export_dmabuf_manager_v1" => {
                    state.export_dmabuf_manager =
                        Some(registry.bind::<ZwlrExportDmabufManagerV1, _, _>(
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

impl Dispatch<XdgWmBase, ()> for CaptureClientData {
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

impl Dispatch<XdgSurface, ()> for CaptureClientData {
    fn event(
        state: &mut Self,
        xdg_surface: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.configure.serial = Some(serial);
            xdg_surface.ack_configure(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for CaptureClientData {
    fn event(
        state: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            state.configure.width = width;
            state.configure.height = height;
        }
    }
}

impl Dispatch<ExtSessionLockV1, ()> for CaptureClientData {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_session_lock_v1::Event::Locked => state.lock_locked = true,
            ext_session_lock_v1::Event::Finished => state.lock_finished = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for CaptureClientData {
    fn event(
        state: &mut Self,
        _: &ExtForeignToplevelListV1,
        event: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
            state.foreign_toplevels.push(ForeignToplevelRecord {
                handle: Some(toplevel),
                ..Default::default()
            });
        }
    }

    wayland_client::event_created_child!(CaptureClientData, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for CaptureClientData {
    fn event(
        state: &mut Self,
        handle: &ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(rec) = state
            .foreign_toplevels
            .iter_mut()
            .find(|r| r.handle.as_ref() == Some(handle))
        {
            match event {
                ext_foreign_toplevel_handle_v1::Event::Title { title } => rec.title = title,
                ext_foreign_toplevel_handle_v1::Event::AppId { app_id } => rec.app_id = app_id,
                ext_foreign_toplevel_handle_v1::Event::Closed => rec.closed = true,
                _ => {}
            }
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, usize> for CaptureClientData {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        &idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(rec) = state.sessions.get_mut(idx) else {
            return;
        };
        match event {
            ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
                rec.buffer_size = Some((width, height));
            }
            ext_image_copy_capture_session_v1::Event::ShmFormat {
                format: WEnum::Value(fmt),
            } => {
                rec.shm_formats.push(fmt);
            }
            ext_image_copy_capture_session_v1::Event::Done => {
                rec.done_count += 1;
            }
            ext_image_copy_capture_session_v1::Event::Stopped => {
                rec.stopped = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, usize> for CaptureClientData {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        &idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(rec) = state.frames.get_mut(idx) else {
            return;
        };
        match event {
            ext_image_copy_capture_frame_v1::Event::Transform {
                transform: WEnum::Value(t),
            } => {
                rec.transform = Some(t);
            }
            ext_image_copy_capture_frame_v1::Event::Damage {
                x,
                y,
                width,
                height,
            } => {
                rec.damage.push((x, y, width, height));
            }
            ext_image_copy_capture_frame_v1::Event::PresentationTime {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => {
                rec.presentation_time = Some((tv_sec_hi, tv_sec_lo, tv_nsec));
            }
            ext_image_copy_capture_frame_v1::Event::Ready => {
                rec.ready = true;
            }
            ext_image_copy_capture_frame_v1::Event::Failed {
                reason: WEnum::Value(r),
            } => {
                rec.failed = Some(r);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrExportDmabufFrameV1, usize> for CaptureClientData {
    fn event(
        state: &mut Self,
        _: &ZwlrExportDmabufFrameV1,
        event: zwlr_export_dmabuf_frame_v1::Event,
        &idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(rec) = state.export_frames.get_mut(idx) else {
            return;
        };
        if let zwlr_export_dmabuf_frame_v1::Event::Cancel {
            reason: WEnum::Value(r),
        } = event
        {
            rec.cancelled = Some(r);
        }
    }
}

struct CaptureTestClient {
    conn: Connection,
    queue: EventQueue<CaptureClientData>,
    qh: QueueHandle<CaptureClientData>,
    data: CaptureClientData,
}

impl CaptureTestClient {
    fn connect(comp: &mut HeadlessCompositor) -> Self {
        let stream = comp.connect_client().expect("connect_client failed");
        let conn = Connection::from_socket(stream).expect("Connection::from_socket failed");
        let mut queue = conn.new_event_queue::<CaptureClientData>();
        let qh = queue.handle();
        let mut data = CaptureClientData::default();
        let _reg = conn.display().get_registry(&qh, ());
        roundtrip_client(&conn, &mut queue, &mut data, comp, 6);
        Self {
            conn,
            queue,
            qh,
            data,
        }
    }

    fn roundtrip(&mut self, comp: &mut HeadlessCompositor) {
        roundtrip_client(&self.conn, &mut self.queue, &mut self.data, comp, 6);
    }

    fn map_solid_window(
        &mut self,
        comp: &mut HeadlessCompositor,
        app_id: &str,
        title: &str,
        rgba: [u8; 4],
    ) -> (WlSurface, XdgSurface, XdgToplevel, WlShmPool, WlBuffer) {
        let compositor = self.data.compositor.clone().unwrap();
        let wm_base = self.data.wm_base.clone().unwrap();
        let shm = self.data.shm.clone().unwrap();

        let surf = compositor.create_surface(&self.qh, ());
        let xdg = wm_base.get_xdg_surface(&surf, &self.qh, ());
        let tl = xdg.get_toplevel(&self.qh, ());
        tl.set_app_id(app_id.to_string());
        tl.set_title(title.to_string());
        surf.commit();
        self.roundtrip(comp);

        let w = self.data.configure.width.max(1);
        let h = self.data.configure.height.max(1);
        let (pool, buf) = create_shm_buffer_fn(&shm, &self.qh, w, h, |_, _| rgba);
        surf.attach(Some(&buf), 0, 0);
        surf.damage_buffer(0, 0, w, h);
        surf.commit();
        self.roundtrip(comp);
        (surf, xdg, tl, pool, buf)
    }

    fn create_session(
        &mut self,
        source: &ExtImageCaptureSourceV1,
        options: CaptureOptions,
    ) -> (usize, ExtImageCopyCaptureSessionV1) {
        let idx = self.data.sessions.len();
        self.data.sessions.push(SessionEvents::default());
        let mgr = self
            .data
            .copy_capture_manager
            .clone()
            .expect("ext_image_copy_capture_manager_v1 must be bound");
        let session = mgr.create_session(source, options, &self.qh, idx);
        (idx, session)
    }

    fn create_frame(
        &mut self,
        session: &ExtImageCopyCaptureSessionV1,
    ) -> (usize, ExtImageCopyCaptureFrameV1) {
        let idx = self.data.frames.len();
        self.data.frames.push(FrameEvents::default());
        let frame = session.create_frame(&self.qh, idx);
        (idx, frame)
    }

    fn capture_export_dmabuf(
        &mut self,
        overlay_cursor: bool,
        output: &WlOutput,
    ) -> (usize, ZwlrExportDmabufFrameV1) {
        let idx = self.data.export_frames.len();
        self.data.export_frames.push(ExportDmabufEvents::default());
        let mgr = self
            .data
            .export_dmabuf_manager
            .clone()
            .expect("zwlr_export_dmabuf_manager_v1 must be bound");
        let frame = mgr.capture_output(i32::from(overlay_cursor), output, &self.qh, idx);
        (idx, frame)
    }
}

fn create_readable_shm_buffer(
    client: &CaptureTestClient,
    width: i32,
    height: i32,
    format: wl_shm::Format,
) -> (File, WlShmPool, WlBuffer) {
    let shm = client.data.shm.clone().unwrap();
    let stride = width * 4;
    let size = (stride * height) as usize;
    let path = unique_temp_path("leaf-capture-shm", "bin");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .expect("failed to create capture shm file");
    let _ = fs::remove_file(&path);
    file.set_len(size as u64)
        .expect("failed to size capture shm file");
    let pool = shm.create_pool(file.as_fd(), size as i32, &client.qh, ());
    let buf = pool.create_buffer(0, width, height, stride, format, &client.qh, ());
    (file, pool, buf)
}

#[test]
fn ext_image_copy_capture_output_and_toplevel_lifecycle_resize_lock_and_teardown() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (800, 600), 1.0, (0, 0));

    let mut app = CaptureTestClient::connect(&mut comp);
    let (_surf, xdg, tl, _pool, _buf) = app.map_solid_window(
        &mut comp,
        "org.example.CapApp",
        "CaptureApp",
        [40, 120, 220, 255],
    );

    let mut capture = CaptureTestClient::connect(&mut comp);
    let out_src_mgr = capture
        .data
        .output_source_manager
        .clone()
        .expect("ext_output_image_capture_source_manager_v1 must be advertised");
    let tl_src_mgr = capture
        .data
        .toplevel_source_manager
        .clone()
        .expect("ext_foreign_toplevel_image_capture_source_manager_v1 must be advertised");
    let wl_out = capture.data.outputs[0].clone();

    // 1. Output capture session receives initial constraints.
    let out_source = out_src_mgr.create_source(&wl_out, &capture.qh, ());
    let (out_sess_idx, out_session) = capture.create_session(&out_source, CaptureOptions::empty());
    capture.roundtrip(&mut comp);

    assert_eq!(
        capture.data.sessions[out_sess_idx].buffer_size,
        Some((800, 600))
    );
    assert!(
        capture.data.sessions[out_sess_idx]
            .shm_formats
            .contains(&wl_shm::Format::Argb8888)
    );
    assert_eq!(capture.data.sessions[out_sess_idx].done_count, 1);
    assert!(!capture.data.sessions[out_sess_idx].stopped);

    // 2. Output mode resize pushes updated buffer_size constraints.
    comp.state_mut().update_output_geometry(
        dp1,
        (1024, 768),
        60_000,
        1.0,
        (0, 0),
        Transform::Normal,
    );
    capture.roundtrip(&mut comp);
    assert_eq!(
        capture.data.sessions[out_sess_idx].buffer_size,
        Some((1024, 768))
    );
    assert!(capture.data.sessions[out_sess_idx].done_count >= 2);

    // 3. Toplevel capture session receives initial constraints.
    let foreign_handle = capture
        .data
        .foreign_toplevels
        .iter()
        .find(|r| r.app_id == "org.example.CapApp" && !r.closed)
        .and_then(|r| r.handle.clone())
        .expect("mapped toplevel must be announced via ext_foreign_toplevel_list_v1");
    let tl_source = tl_src_mgr.create_source(&foreign_handle, &capture.qh, ());
    let (tl_sess_idx, tl_session) = capture.create_session(&tl_source, CaptureOptions::empty());
    capture.roundtrip(&mut comp);

    assert!(capture.data.sessions[tl_sess_idx].buffer_size.is_some());
    assert_eq!(capture.data.sessions[tl_sess_idx].done_count, 1);
    assert!(!capture.data.sessions[tl_sess_idx].stopped);
    assert_eq!(
        comp.state()
            .image_capture_manager_state
            .active_session_count(),
        2
    );

    // 4. Queue a frame, then lock the session -> queued frame fails AND new frames while locked fail.
    let (_f1_file, _f1_pool, f1_buf) =
        create_readable_shm_buffer(&capture, 1024, 768, wl_shm::Format::Argb8888);
    let (f1_idx, f1) = capture.create_frame(&out_session);
    f1.attach_buffer(&f1_buf);
    f1.capture();
    capture.roundtrip(&mut comp);
    assert_eq!(
        comp.state()
            .image_capture_manager_state
            .pending_frame_count(),
        1
    );

    let mut locker = CaptureTestClient::connect(&mut comp);
    let lock_mgr = locker.data.session_lock_manager.clone().unwrap();
    let lock = lock_mgr.lock(&locker.qh, ());
    locker.roundtrip(&mut comp);
    capture.roundtrip(&mut comp);

    assert!(locker.data.lock_locked);
    assert_eq!(
        capture.data.frames[f1_idx].failed,
        Some(FailureReason::Unknown),
        "queued capture frame must fail immediately when session locks"
    );
    assert_eq!(
        comp.state()
            .image_capture_manager_state
            .pending_frame_count(),
        0
    );
    f1.destroy();

    // Requesting a new frame while locked must fail immediately.
    let (f2_idx, f2) = capture.create_frame(&out_session);
    f2.attach_buffer(&f1_buf);
    f2.capture();
    capture.roundtrip(&mut comp);
    assert_eq!(
        capture.data.frames[f2_idx].failed,
        Some(FailureReason::Unknown),
        "capture frame requested while session-locked must fail immediately"
    );
    f2.destroy();

    // Unlock session.
    lock.unlock_and_destroy();
    locker.roundtrip(&mut comp);

    // 5. Unmapping the window stops the toplevel capture session.
    tl.destroy();
    xdg.destroy();
    app.roundtrip(&mut comp);
    capture.roundtrip(&mut comp);
    assert!(
        capture.data.sessions[tl_sess_idx].stopped,
        "toplevel capture session must emit stopped when window unmaps"
    );

    // 6. Removing the output stops the output capture session.
    comp.state_mut().remove_output(dp1);
    capture.roundtrip(&mut comp);
    assert!(
        capture.data.sessions[out_sess_idx].stopped,
        "output capture session must emit stopped when output is removed"
    );
    assert_eq!(
        comp.state()
            .image_capture_manager_state
            .active_session_count(),
        0
    );

    tl_session.destroy();
    out_session.destroy();
    tl_source.destroy();
    out_source.destroy();
}

#[test]
fn zwlr_export_dmabuf_lifecycle_lock_resize_and_teardown() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (640, 480), 1.0, (0, 0));

    let mut client = CaptureTestClient::connect(&mut comp);
    let wl_out = client.data.outputs[0].clone();

    // 1. Requesting capture_output enqueues a pending frame and marks redraw_requested.
    comp.state_mut().redraw_requested.clear();
    let (e1_idx, e1) = client.capture_export_dmabuf(false, &wl_out);
    client.roundtrip(&mut comp);
    assert_eq!(comp.state().pending_export_dmabufs.len(), 1);
    assert!(comp.state().redraw_requested.contains(&dp1));
    assert!(client.data.export_frames[e1_idx].cancelled.is_none());

    // 2. Session lock cancels queued frame with Temporary, and rejects new requests with Temporary.
    let mut locker = CaptureTestClient::connect(&mut comp);
    let lock = locker
        .data
        .session_lock_manager
        .clone()
        .unwrap()
        .lock(&locker.qh, ());
    locker.roundtrip(&mut comp);
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.export_frames[e1_idx].cancelled,
        Some(ClientCancelReason::Temporary)
    );
    assert!(comp.state().pending_export_dmabufs.is_empty());

    let (e2_idx, e2) = client.capture_export_dmabuf(true, &wl_out);
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.export_frames[e2_idx].cancelled,
        Some(ClientCancelReason::Temporary)
    );

    lock.unlock_and_destroy();
    locker.roundtrip(&mut comp);

    // 3. Output resize cancels queued frame with Resizing.
    let (e3_idx, e3) = client.capture_export_dmabuf(false, &wl_out);
    client.roundtrip(&mut comp);
    assert_eq!(comp.state().pending_export_dmabufs.len(), 1);
    comp.state_mut().update_output_geometry(
        dp1,
        (800, 600),
        60_000,
        1.0,
        (0, 0),
        Transform::Normal,
    );
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.export_frames[e3_idx].cancelled,
        Some(ClientCancelReason::Resizing)
    );

    // 4. Explicit frame destroy removes it from pending_export_dmabufs.
    let (_e4_idx, e4) = client.capture_export_dmabuf(false, &wl_out);
    client.roundtrip(&mut comp);
    assert_eq!(comp.state().pending_export_dmabufs.len(), 1);
    e4.destroy();
    client.roundtrip(&mut comp);
    assert!(comp.state().pending_export_dmabufs.is_empty());

    // 5. Non-DRM backend fallback (`cancel_all_pending(..., Permanent)`) cancels cleanly.
    let (e5_idx, e5) = client.capture_export_dmabuf(false, &wl_out);
    client.roundtrip(&mut comp);
    export_dmabuf::cancel_all_pending(comp.state_mut(), ServerCancelReason::Permanent);
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.export_frames[e5_idx].cancelled,
        Some(ClientCancelReason::Permanent)
    );

    // 6. Output removal cancels queued frame with Permanent.
    let (e6_idx, e6) = client.capture_export_dmabuf(false, &wl_out);
    client.roundtrip(&mut comp);
    comp.state_mut().remove_output(dp1);
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.export_frames[e6_idx].cancelled,
        Some(ClientCancelReason::Permanent)
    );

    e1.destroy();
    e2.destroy();
    e3.destroy();
    e5.destroy();
    e6.destroy();
}

#[test]
fn offscreen_ext_image_copy_capture_output_cursor_toplevel_and_lock_pixel_assertions() {
    let mut cfg = Config::default();
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.general.smart_gaps = false;
    cfg.general.smart_borders = false;
    cfg.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(cfg);
    let dp1 = comp.add_output("DP-1", (200, 100), 1.0, (0, 0));

    // Left half (0..100): red [220, 20, 20]; right half (100..200): blue [20, 40, 220].
    let mut app_left = CaptureTestClient::connect(&mut comp);
    let _left = app_left.map_solid_window(&mut comp, "org.example.Red", "Red", [220, 20, 20, 255]);
    let mut app_right = CaptureTestClient::connect(&mut comp);
    let _right =
        app_right.map_solid_window(&mut comp, "org.example.Blue", "Blue", [20, 40, 220, 255]);

    let mut renderer = create_offscreen_renderer();
    let mut cursor_cache = CursorThemeCache::with_fallback_only(16);

    let mut capture = CaptureTestClient::connect(&mut comp);
    let out_src_mgr = capture.data.output_source_manager.clone().unwrap();
    let tl_src_mgr = capture.data.toplevel_source_manager.clone().unwrap();
    let wl_out = capture.data.outputs[0].clone();

    // 1. Output capture without cursor overlay.
    let out_source = out_src_mgr.create_source(&wl_out, &capture.qh, ());
    let (out_sess_idx, out_session) = capture.create_session(&out_source, CaptureOptions::empty());
    capture.roundtrip(&mut comp);
    assert_eq!(
        capture.data.sessions[out_sess_idx].buffer_size,
        Some((200, 100))
    );

    let (mut out_file, _out_pool, out_buf) =
        create_readable_shm_buffer(&capture, 200, 100, wl_shm::Format::Argb8888);
    let (f_out_idx, f_out) = capture.create_frame(&out_session);
    f_out.attach_buffer(&out_buf);
    f_out.capture();
    capture.roundtrip(&mut comp);

    image_capture::process_pending_image_captures(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        Some(dp1),
        false,
        Duration::from_millis(100),
    );
    capture.roundtrip(&mut comp);

    assert!(capture.data.frames[f_out_idx].ready);
    assert!(capture.data.frames[f_out_idx].failed.is_none());
    assert_eq!(
        capture.data.frames[f_out_idx].transform,
        Some(wl_output::Transform::Normal)
    );
    assert_eq!(
        capture.data.frames[f_out_idx].damage,
        vec![(0, 0, 200, 100)]
    );

    let out_img = read_shm_bgra_as_rgba(&mut out_file, 200, 100);
    assert_rgb_near(
        out_img.pixel(50, 50),
        [220, 20, 20],
        2,
        "output ext-image-copy-capture left half must be red",
    );
    assert_rgb_near(
        out_img.pixel(150, 50),
        [20, 40, 220],
        2,
        "output ext-image-copy-capture right half must be blue",
    );

    // 2. Output capture with `Options::PaintCursors` draws the cursor over the red window.
    comp.state_mut().pointer.location = Point::from((50.0, 50.0));
    comp.state_mut().cursor_status = CursorImageStatus::Named(CursorIcon::Default);

    let (_cur_sess_idx, cur_session) =
        capture.create_session(&out_source, CaptureOptions::PaintCursors);
    capture.roundtrip(&mut comp);

    let (mut cur_file, _cur_pool, cur_buf) =
        create_readable_shm_buffer(&capture, 200, 100, wl_shm::Format::Argb8888);
    let (f_cur_idx, f_cur) = capture.create_frame(&cur_session);
    f_cur.attach_buffer(&cur_buf);
    f_cur.capture();
    capture.roundtrip(&mut comp);

    image_capture::process_pending_image_captures(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        Some(dp1),
        false,
        Duration::from_millis(120),
    );
    capture.roundtrip(&mut comp);
    assert!(capture.data.frames[f_cur_idx].ready);

    let cur_img = read_shm_bgra_as_rgba(&mut cur_file, 200, 100);
    let mut cursor_pixels_differ = false;
    for y in 42..66 {
        for x in 42..66 {
            let p = cur_img.pixel(x, y);
            if p[0].abs_diff(220) > 10 || p[1].abs_diff(20) > 10 || p[2].abs_diff(20) > 10 {
                cursor_pixels_differ = true;
                break;
            }
        }
    }
    assert!(
        cursor_pixels_differ,
        "PaintCursors output capture must render cursor pixels at pointer location"
    );

    // 3. Isolated per-toplevel capture of the blue window (right half, 100x100).
    let blue_handle = capture
        .data
        .foreign_toplevels
        .iter()
        .find(|r| r.app_id == "org.example.Blue" && !r.closed)
        .and_then(|r| r.handle.clone())
        .expect("Blue toplevel handle must exist");
    let tl_source = tl_src_mgr.create_source(&blue_handle, &capture.qh, ());
    let (tl_sess_idx, tl_session) = capture.create_session(&tl_source, CaptureOptions::empty());
    capture.roundtrip(&mut comp);

    let (tl_w, tl_h) = capture.data.sessions[tl_sess_idx]
        .buffer_size
        .expect("toplevel capture session must advertise buffer_size");
    assert_eq!((tl_w, tl_h), (100, 100));

    let (mut tl_file, _tl_pool, tl_buf) =
        create_readable_shm_buffer(&capture, tl_w as i32, tl_h as i32, wl_shm::Format::Argb8888);
    let (f_tl_idx, f_tl) = capture.create_frame(&tl_session);
    f_tl.attach_buffer(&tl_buf);
    f_tl.capture();
    capture.roundtrip(&mut comp);

    image_capture::process_pending_image_captures(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        None,
        true,
        Duration::from_millis(140),
    );
    capture.roundtrip(&mut comp);
    assert!(capture.data.frames[f_tl_idx].ready);
    assert!(capture.data.frames[f_tl_idx].failed.is_none());

    let tl_img = read_shm_bgra_as_rgba(&mut tl_file, tl_w, tl_h);
    assert_rgb_near(
        tl_img.pixel(50, 50),
        [20, 40, 220],
        2,
        "toplevel ext-image-copy-capture must render solid blue window in isolation",
    );
    assert_rgb_near(
        tl_img.pixel(10, 10),
        [20, 40, 220],
        2,
        "toplevel ext-image-copy-capture must not bleed adjacent red window",
    );

    // 4. Session-lock security: while locked, neither output nor toplevel pixels can be exported.
    f_out.destroy();
    f_cur.destroy();
    f_tl.destroy();
    capture.roundtrip(&mut comp);

    let mut locker = CaptureTestClient::connect(&mut comp);
    let lock = locker
        .data
        .session_lock_manager
        .clone()
        .unwrap()
        .lock(&locker.qh, ());
    locker.roundtrip(&mut comp);
    assert!(locker.data.lock_locked);

    let (mut locked_out_file, _locked_out_pool, locked_out_buf) =
        create_readable_shm_buffer(&capture, 200, 100, wl_shm::Format::Argb8888);
    let (f_lock_out_idx, f_lock_out) = capture.create_frame(&out_session);
    f_lock_out.attach_buffer(&locked_out_buf);
    f_lock_out.capture();

    let (mut locked_tl_file, _locked_tl_pool, locked_tl_buf) =
        create_readable_shm_buffer(&capture, tl_w as i32, tl_h as i32, wl_shm::Format::Argb8888);
    let (f_lock_tl_idx, f_lock_tl) = capture.create_frame(&tl_session);
    f_lock_tl.attach_buffer(&locked_tl_buf);
    f_lock_tl.capture();
    capture.roundtrip(&mut comp);

    image_capture::process_pending_image_captures(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        None,
        true,
        Duration::from_millis(160),
    );
    capture.roundtrip(&mut comp);

    assert_eq!(
        capture.data.frames[f_lock_out_idx].failed,
        Some(FailureReason::Unknown)
    );
    assert!(!capture.data.frames[f_lock_out_idx].ready);
    assert_eq!(
        capture.data.frames[f_lock_tl_idx].failed,
        Some(FailureReason::Unknown)
    );
    assert!(!capture.data.frames[f_lock_tl_idx].ready);

    // Verify buffers remain untouched (all zeroes — zero desktop/toplevel pixel leakage).
    let locked_out_img = read_shm_bgra_as_rgba(&mut locked_out_file, 200, 100);
    assert_eq!(locked_out_img.pixel(50, 50), [0, 0, 0, 0]);
    assert_eq!(locked_out_img.pixel(150, 50), [0, 0, 0, 0]);
    let locked_tl_img = read_shm_bgra_as_rgba(&mut locked_tl_file, tl_w, tl_h);
    assert_eq!(locked_tl_img.pixel(50, 50), [0, 0, 0, 0]);

    lock.unlock_and_destroy();
    locker.roundtrip(&mut comp);

    f_lock_out.destroy();
    f_lock_tl.destroy();
    tl_session.destroy();
    cur_session.destroy();
    out_session.destroy();
    tl_source.destroy();
    out_source.destroy();
}

#[test]
fn offscreen_ext_image_copy_capture_mid_flight_resize_fails_with_buffer_constraints() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (800, 600), 1.0, (0, 0));

    let mut app = CaptureTestClient::connect(&mut comp);
    let _win = app.map_solid_window(&mut comp, "org.example.Red", "Red", [220, 20, 20, 255]);

    let mut renderer = create_offscreen_renderer();
    let mut cursor_cache = CursorThemeCache::with_fallback_only(16);

    let mut capture = CaptureTestClient::connect(&mut comp);
    let out_src_mgr = capture.data.output_source_manager.clone().unwrap();
    let wl_out = capture.data.outputs[0].clone();

    let out_source = out_src_mgr.create_source(&wl_out, &capture.qh, ());
    let (sess_idx, session) = capture.create_session(&out_source, CaptureOptions::empty());
    capture.roundtrip(&mut comp);
    assert_eq!(
        capture.data.sessions[sess_idx].buffer_size,
        Some((800, 600))
    );

    // Queue a capture frame backed by an 800x600 SHM buffer.
    let (mut shm_file, _pool, buf) =
        create_readable_shm_buffer(&capture, 800, 600, wl_shm::Format::Argb8888);
    let (frame_idx, frame) = capture.create_frame(&session);
    frame.attach_buffer(&buf);
    frame.capture();
    capture.roundtrip(&mut comp);
    assert_eq!(
        comp.state()
            .image_capture_manager_state
            .pending_frame_count(),
        1
    );

    // Resize the output to 1024x768 BEFORE the queued frame is rendered.
    comp.state_mut().update_output_geometry(
        dp1,
        (1024, 768),
        60_000,
        1.0,
        (0, 0),
        Transform::Normal,
    );

    // Servicing the queued frame must reject it with BufferConstraints without writing pixels.
    image_capture::process_pending_image_captures(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        None,
        true,
        Duration::from_millis(200),
    );
    capture.roundtrip(&mut comp);

    assert_eq!(
        capture.data.frames[frame_idx].failed,
        Some(FailureReason::BufferConstraints),
        "mid-flight resized frame must fail with BufferConstraints"
    );
    assert!(!capture.data.frames[frame_idx].ready);
    assert_eq!(
        capture.data.sessions[sess_idx].buffer_size,
        Some((1024, 768)),
        "session must advertise updated 1024x768 constraints"
    );

    // SHM buffer must remain untouched (all zeroes).
    let img = read_shm_bgra_as_rgba(&mut shm_file, 800, 600);
    assert_eq!(img.pixel(0, 0), [0, 0, 0, 0]);
    assert_eq!(img.pixel(400, 300), [0, 0, 0, 0]);

    frame.destroy();
    session.destroy();
    out_source.destroy();
}

#[test]
fn zwlr_export_dmabuf_prepare_guards_session_lock_missing_output_and_cursor_grouping() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let dp1 = comp.add_output("DP-1", (640, 480), 1.0, (0, 0));
    let dp2 = comp.add_output("DP-2", (800, 600), 1.0, (640, 0));

    let mut client = CaptureTestClient::connect(&mut comp);
    assert_eq!(client.data.outputs.len(), 2);
    let wl_dp1 = client.data.outputs[0].clone();
    let wl_dp2 = client.data.outputs[1].clone();

    // 1. `overlay_cursor` grouping and per-monitor isolation.
    let (_no_cur_idx, f_no_cur) = client.capture_export_dmabuf(false, &wl_dp1);
    let (_cur_idx, f_cur) = client.capture_export_dmabuf(true, &wl_dp1);
    let (_other_idx, f_other) = client.capture_export_dmabuf(false, &wl_dp2);
    client.roundtrip(&mut comp);
    assert_eq!(comp.state().pending_export_dmabufs.len(), 3);

    let prepared = export_dmabuf::prepare_pending_export_dmabufs(comp.state_mut(), dp1)
        .expect("DP-1 frames must prepare into cursor groups");
    assert_eq!((prepared.phys_size.w, prepared.phys_size.h), (640, 480));
    assert_eq!(prepared.without_cursor.len(), 1);
    assert_eq!(prepared.with_cursor.len(), 1);
    assert!(
        !prepared.without_cursor[0].overlay_cursor && prepared.with_cursor[0].overlay_cursor,
        "frames must be partitioned by overlay_cursor"
    );
    // DP-2's frame must remain untouched in `pending_export_dmabufs`.
    assert_eq!(comp.state().pending_export_dmabufs.len(), 1);
    assert_eq!(comp.state().pending_export_dmabufs[0].monitor_id, dp2);

    // 2. Session-lock guard cancels queued frames with `CancelReason::Temporary`.
    let (lock_idx, f_lock) = client.capture_export_dmabuf(false, &wl_dp1);
    client.roundtrip(&mut comp);
    comp.state_mut().session_lock = SessionLockState::LockedClientDied;
    assert!(
        export_dmabuf::prepare_pending_export_dmabufs(comp.state_mut(), dp1).is_none(),
        "locked session must not prepare export_dmabuf frames"
    );
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.export_frames[lock_idx].cancelled,
        Some(ClientCancelReason::Temporary)
    );
    comp.state_mut().session_lock = SessionLockState::Unlocked;

    // 3. Missing-output guard cancels queued frames with `CancelReason::Permanent`.
    let (missing_idx, f_missing) = client.capture_export_dmabuf(true, &wl_dp1);
    client.roundtrip(&mut comp);
    comp.state_mut().outputs.remove(&dp1);
    assert!(
        export_dmabuf::prepare_pending_export_dmabufs(comp.state_mut(), dp1).is_none(),
        "missing output must cancel export_dmabuf frames"
    );
    client.roundtrip(&mut comp);
    assert_eq!(
        client.data.export_frames[missing_idx].cancelled,
        Some(ClientCancelReason::Permanent)
    );

    f_no_cur.destroy();
    f_cur.destroy();
    f_other.destroy();
    f_lock.destroy();
    f_missing.destroy();
}

#[test]
fn offscreen_ext_image_copy_capture_cross_frame_damage_skip_partial_and_fresh_shm() {
    let mut cfg = Config::default();
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.general.smart_gaps = false;
    cfg.general.smart_borders = false;
    cfg.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(cfg);
    let dp1 = comp.add_output("DP-1", (200, 100), 1.0, (0, 0));

    // Left half (0..100): red [220, 20, 20]; right half (100..200): blue [20, 40, 220].
    let mut app_left = CaptureTestClient::connect(&mut comp);
    let (left_surf, _left_xdg, _left_tl, _left_pool, _left_buf) =
        app_left.map_solid_window(&mut comp, "org.example.Red", "Red", [220, 20, 20, 255]);
    let mut app_right = CaptureTestClient::connect(&mut comp);
    let _right =
        app_right.map_solid_window(&mut comp, "org.example.Blue", "Blue", [20, 40, 220, 255]);

    let mut renderer = create_offscreen_renderer();
    let mut cursor_cache = CursorThemeCache::with_fallback_only(16);

    let mut capture = CaptureTestClient::connect(&mut comp);
    let out_src_mgr = capture.data.output_source_manager.clone().unwrap();
    let wl_out = capture.data.outputs[0].clone();
    let out_source = out_src_mgr.create_source(&wl_out, &capture.qh, ());
    let (_sess_idx, session) = capture.create_session(&out_source, CaptureOptions::empty());
    capture.roundtrip(&mut comp);

    // 1. First frame emits full damage (0, 0, 200, 100) and initializes session damage tracker.
    let (mut shm_file_a, _pool_a, buf_a) =
        create_readable_shm_buffer(&capture, 200, 100, wl_shm::Format::Argb8888);
    let (f1_idx, f1) = capture.create_frame(&session);
    f1.attach_buffer(&buf_a);
    f1.capture();
    capture.roundtrip(&mut comp);

    image_capture::process_pending_image_captures(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        Some(dp1),
        false,
        Duration::from_millis(100),
    );
    capture.roundtrip(&mut comp);

    assert!(capture.data.frames[f1_idx].ready);
    assert_eq!(capture.data.frames[f1_idx].damage, vec![(0, 0, 200, 100)]);
    assert_eq!(
        comp.state()
            .image_capture_manager_state
            .active_tracker_count(),
        1
    );
    let img1 = read_shm_bgra_as_rgba(&mut shm_file_a, 200, 100);
    assert_rgb_near(img1.pixel(50, 50), [220, 20, 20], 2, "frame 1 left red");
    assert_rgb_near(img1.pixel(150, 50), [20, 40, 220], 2, "frame 1 right blue");
    f1.destroy();
    capture.roundtrip(&mut comp);

    // 2. Second static frame reusing the SAME buffer with empty `frame.damage()` skips GPU render
    //    and SHM copy completely and emits empty damage (`vec![]`).
    // Write a bright green sentinel pixel at (10, 10) into `shm_file_a` (BGRA: [0, 255, 0, 255]).
    let sentinel_offset = ((10 * 200 + 10) * 4) as u64;
    shm_file_a
        .seek(SeekFrom::Start(sentinel_offset))
        .expect("seek sentinel");
    shm_file_a
        .write_all(&[0, 255, 0, 255])
        .expect("write sentinel");

    let (f2_idx, f2) = capture.create_frame(&session);
    f2.attach_buffer(&buf_a);
    f2.capture();
    capture.roundtrip(&mut comp);

    image_capture::process_pending_image_captures(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        Some(dp1),
        false,
        Duration::from_millis(116),
    );
    capture.roundtrip(&mut comp);

    assert!(capture.data.frames[f2_idx].ready);
    assert!(
        capture.data.frames[f2_idx].damage.is_empty(),
        "unchanged second frame reusing same buffer must emit empty damage, got {:?}",
        capture.data.frames[f2_idx].damage
    );
    let img2 = read_shm_bgra_as_rgba(&mut shm_file_a, 200, 100);
    assert_rgb_near(
        img2.pixel(10, 10),
        [0, 255, 0],
        0,
        "skipped frame must not overwrite reused SHM buffer",
    );
    f2.destroy();
    capture.roundtrip(&mut comp);

    // 3. Static scene reusing buffer A, but client supplies `damage_buffer(0, 0, 20, 20)` ->
    //    compositor must repaint (`age = 0`) so the sentinel pixel is restored to valid red.
    let (f3_idx, f3) = capture.create_frame(&session);
    f3.attach_buffer(&buf_a);
    f3.damage_buffer(0, 0, 20, 20);
    f3.capture();
    capture.roundtrip(&mut comp);

    image_capture::process_pending_image_captures(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        Some(dp1),
        false,
        Duration::from_millis(132),
    );
    capture.roundtrip(&mut comp);

    assert!(capture.data.frames[f3_idx].ready);
    assert!(capture.data.frames[f3_idx].damage.is_empty());
    let img3 = read_shm_bgra_as_rgba(&mut shm_file_a, 200, 100);
    assert_rgb_near(
        img3.pixel(10, 10),
        [220, 20, 20],
        2,
        "client-damaged buffer must be repainted with valid red pixels",
    );
    f3.destroy();
    capture.roundtrip(&mut comp);

    // 4. Static scene with a FRESH zero-initialized SHM buffer B -> must paint 100% valid pixels
    //    (zero uninitialized corruption) even though scene damage is empty.
    let (mut shm_file_b, _pool_b, buf_b) =
        create_readable_shm_buffer(&capture, 200, 100, wl_shm::Format::Argb8888);
    let (f4_idx, f4) = capture.create_frame(&session);
    f4.attach_buffer(&buf_b);
    f4.capture();
    capture.roundtrip(&mut comp);

    image_capture::process_pending_image_captures(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        Some(dp1),
        false,
        Duration::from_millis(148),
    );
    capture.roundtrip(&mut comp);

    assert!(capture.data.frames[f4_idx].ready);
    assert!(capture.data.frames[f4_idx].damage.is_empty());
    let img4 = read_shm_bgra_as_rgba(&mut shm_file_b, 200, 100);
    assert_rgb_near(
        img4.pixel(50, 50),
        [220, 20, 20],
        2,
        "fresh SHM buffer on static frame must contain valid red left half",
    );
    assert_rgb_near(
        img4.pixel(150, 50),
        [20, 40, 220],
        2,
        "fresh SHM buffer on static frame must contain valid blue right half",
    );
    f4.destroy();
    capture.roundtrip(&mut comp);

    // 5. Partial surface commit on left red window (20x20 yellow patch at 10..30, 10..30) ->
    //    emits scoped sub-rect damage strictly smaller than the full 200x100 output.
    let left_shm = app_left.data.shm.clone().unwrap();
    let (_patch_pool, patch_buf) =
        create_shm_buffer_fn(&left_shm, &app_left.qh, 100, 100, |x, y| {
            if (10..30).contains(&x) && (10..30).contains(&y) {
                [240, 220, 20, 255]
            } else {
                [220, 20, 20, 255]
            }
        });
    left_surf.attach(Some(&patch_buf), 0, 0);
    left_surf.damage_buffer(10, 10, 20, 20);
    left_surf.commit();
    app_left.roundtrip(&mut comp);

    let (f5_idx, f5) = capture.create_frame(&session);
    f5.attach_buffer(&buf_b);
    f5.capture();
    capture.roundtrip(&mut comp);

    image_capture::process_pending_image_captures(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        Some(dp1),
        false,
        Duration::from_millis(164),
    );
    capture.roundtrip(&mut comp);

    assert!(capture.data.frames[f5_idx].ready);
    let partial_damage = &capture.data.frames[f5_idx].damage;
    assert!(
        !partial_damage.is_empty(),
        "partial surface commit must emit non-empty damage"
    );
    let total_area: i64 = partial_damage
        .iter()
        .map(|&(x, y, w, h)| {
            assert!(
                x >= 0 && y >= 0 && w > 0 && h > 0 && x + w <= 200 && y + h <= 100,
                "damage rect ({x}, {y}, {w}, {h}) must be clamped to buffer bounds"
            );
            i64::from(w) * i64::from(h)
        })
        .sum();
    assert!(
        total_area < 200 * 100,
        "partial commit damage area ({total_area}) must be strictly smaller than full output (20000), got {partial_damage:?}"
    );
    let covers_patch = partial_damage
        .iter()
        .any(|&(x, y, w, h)| x <= 10 && y <= 10 && x + w >= 30 && y + h >= 30);
    assert!(
        covers_patch,
        "partial damage {partial_damage:?} must cover committed patch (10, 10, 20, 20)"
    );
    let img5 = read_shm_bgra_as_rgba(&mut shm_file_b, 200, 100);
    assert_rgb_near(
        img5.pixel(20, 20),
        [240, 220, 20],
        2,
        "patched yellow pixel",
    );
    assert_rgb_near(img5.pixel(50, 50), [220, 20, 20], 2, "unpatched red pixel");
    assert_rgb_near(
        img5.pixel(150, 50),
        [20, 40, 220],
        2,
        "untouched blue pixel",
    );
    f5.destroy();
    capture.roundtrip(&mut comp);

    // 6. Session lock drops per-session `OutputDamageTracker` state; session destroy cleans up.
    let mut locker = CaptureTestClient::connect(&mut comp);
    let lock = locker
        .data
        .session_lock_manager
        .clone()
        .unwrap()
        .lock(&locker.qh, ());
    locker.roundtrip(&mut comp);
    assert_eq!(
        comp.state()
            .image_capture_manager_state
            .active_tracker_count(),
        0,
        "session lock must drop per-session OutputDamageTracker state"
    );
    lock.unlock_and_destroy();
    locker.roundtrip(&mut comp);

    session.destroy();
    out_source.destroy();
    capture.roundtrip(&mut comp);
    assert_eq!(
        comp.state()
            .image_capture_manager_state
            .active_session_count(),
        0
    );
    assert_eq!(
        comp.state()
            .image_capture_manager_state
            .active_tracker_count(),
        0
    );
}

#[test]
fn offscreen_ext_image_copy_capture_toplevel_draw_cursor_fractional_scale_and_csd() {
    let mut cfg = Config::default();
    cfg.general.inner_gap = 0;
    cfg.general.outer_gap = 0;
    cfg.general.smart_gaps = false;
    cfg.general.smart_borders = false;
    cfg.theme.border_width = 0;

    let mut comp = HeadlessCompositor::new(cfg);
    // 300x200 physical at 1.5x fractional scale -> 200x133 logical.
    let _dp1 = comp.add_output("DP-1", (300, 200), 1.5, (0, 0));

    // Left half (logical x=0..100): red window.
    let mut app_left = CaptureTestClient::connect(&mut comp);
    let _left = app_left.map_solid_window(&mut comp, "org.example.Red", "Red", [220, 20, 20, 255]);

    // Right half (logical x=100..200): blue CSD window with a 10px shadow margin around
    // `window_geometry(10, 10, w, h)` to verify CSD offset + fractional-scale cursor alignment.
    let mut app_right = CaptureTestClient::connect(&mut comp);
    let r_comp = app_right.data.compositor.clone().unwrap();
    let r_wm = app_right.data.wm_base.clone().unwrap();
    let r_shm = app_right.data.shm.clone().unwrap();
    let r_surf = r_comp.create_surface(&app_right.qh, ());
    let r_xdg = r_wm.get_xdg_surface(&r_surf, &app_right.qh, ());
    let r_tl = r_xdg.get_toplevel(&app_right.qh, ());
    r_tl.set_app_id("org.example.BlueCsd".to_string());
    r_tl.set_title("BlueCsd".to_string());
    r_surf.commit();
    app_right.roundtrip(&mut comp);

    let cw = app_right.data.configure.width.max(1);
    let ch = app_right.data.configure.height.max(1);
    let margin = 10;
    let (_r_pool, r_buf) = create_shm_buffer_fn(
        &r_shm,
        &app_right.qh,
        cw + margin * 2,
        ch + margin * 2,
        |x, y| {
            if x >= margin && x < cw + margin && y >= margin && y < ch + margin {
                [20, 40, 220, 255]
            } else {
                // Distinct shadow margin color outside window_geometry — must be cropped out.
                [180, 30, 180, 255]
            }
        },
    );
    r_xdg.set_window_geometry(margin, margin, cw, ch);
    r_surf.attach(Some(&r_buf), 0, 0);
    r_surf.damage_buffer(0, 0, cw + margin * 2, ch + margin * 2);
    r_surf.commit();
    app_right.roundtrip(&mut comp);

    let mut renderer = create_offscreen_renderer();
    let mut cursor_cache = CursorThemeCache::with_fallback_only(16);

    let mut capture = CaptureTestClient::connect(&mut comp);
    let tl_src_mgr = capture.data.toplevel_source_manager.clone().unwrap();
    let blue_handle = capture
        .data
        .foreign_toplevels
        .iter()
        .find(|r| r.app_id == "org.example.BlueCsd" && !r.closed)
        .and_then(|r| r.handle.clone())
        .expect("BlueCsd foreign toplevel handle must exist");
    let tl_source = tl_src_mgr.create_source(&blue_handle, &capture.qh, ());

    let (cur_sess_idx, cur_session) =
        capture.create_session(&tl_source, CaptureOptions::PaintCursors);
    let (_nocur_sess_idx, nocur_session) =
        capture.create_session(&tl_source, CaptureOptions::empty());
    capture.roundtrip(&mut comp);

    let (tl_w, tl_h) = capture.data.sessions[cur_sess_idx]
        .buffer_size
        .expect("toplevel capture session must advertise buffer_size");
    // Expected physical size = round(cw * 1.5) x round(ch * 1.5).
    assert_eq!(
        (tl_w, tl_h),
        (
            (f64::from(cw) * 1.5).round() as u32,
            (f64::from(ch) * 1.5).round() as u32
        )
    );

    let has_non_blue_in_box =
        |img: &common::RgbaImage, x0: u32, y0: u32, x1: u32, y1: u32| -> bool {
            for y in y0..y1.min(img.height) {
                for x in x0..x1.min(img.width) {
                    let p = img.pixel(x as i32, y as i32);
                    if p[0].abs_diff(20) > 10 || p[1].abs_diff(40) > 10 || p[2].abs_diff(220) > 10 {
                        return true;
                    }
                }
            }
            false
        };

    // 1. Pointer inside blue window at global (130.0, 50.0) -> local (30.0, 50.0) ->
    //    physical (45, 75) at 1.5x scale (cursor hotspot at top-left, 24x24 physical pixels).
    comp.state_mut().pointer.location = Point::from((130.0, 50.0));
    comp.state_mut().cursor_status = CursorImageStatus::Named(CursorIcon::Default);
    comp.state_mut().cursor_auto_hidden = false;

    let (mut cur_file, _cur_pool, cur_buf) =
        create_readable_shm_buffer(&capture, tl_w as i32, tl_h as i32, wl_shm::Format::Argb8888);
    let (f1_idx, f1) = capture.create_frame(&cur_session);
    f1.attach_buffer(&cur_buf);
    f1.capture();

    let (mut nocur_file, _nocur_pool, nocur_buf) =
        create_readable_shm_buffer(&capture, tl_w as i32, tl_h as i32, wl_shm::Format::Argb8888);
    let (f_nocur_idx, f_nocur) = capture.create_frame(&nocur_session);
    f_nocur.attach_buffer(&nocur_buf);
    f_nocur.capture();
    capture.roundtrip(&mut comp);

    image_capture::process_pending_image_captures(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        None,
        true,
        Duration::from_millis(200),
    );
    capture.roundtrip(&mut comp);

    assert!(capture.data.frames[f1_idx].ready);
    assert!(capture.data.frames[f_nocur_idx].ready);

    let cur_img1 = read_shm_bgra_as_rgba(&mut cur_file, tl_w, tl_h);
    assert!(
        has_non_blue_in_box(&cur_img1, 44, 74, 70, 100),
        "Toplevel capture with PaintCursors must composite cursor at physical (45, 75)"
    );
    // Corner pixel must be solid blue (CSD shadow margin cropped out, no cursor bleed).
    assert_rgb_near(
        cur_img1.pixel(5, 5),
        [20, 40, 220],
        2,
        "CSD corner must be blue",
    );

    let nocur_img = read_shm_bgra_as_rgba(&mut nocur_file, tl_w, tl_h);
    assert!(
        !has_non_blue_in_box(&nocur_img, 2, 2, tl_w - 2, tl_h - 2),
        "Toplevel capture without PaintCursors must omit cursor pixels"
    );
    f1.destroy();
    f_nocur.destroy();
    capture.roundtrip(&mut comp);

    // 2. Move pointer inside blue window to global (160.0, 80.0) -> local (60.0, 80.0) ->
    //    physical (90, 120): must emit scoped damage and relocate cursor pixels.
    comp.state_mut().pointer.location = Point::from((160.0, 80.0));
    let (f2_idx, f2) = capture.create_frame(&cur_session);
    f2.attach_buffer(&cur_buf);
    f2.capture();
    capture.roundtrip(&mut comp);

    image_capture::process_pending_image_captures(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        None,
        true,
        Duration::from_millis(216),
    );
    capture.roundtrip(&mut comp);

    assert!(capture.data.frames[f2_idx].ready);
    assert!(
        !capture.data.frames[f2_idx].damage.is_empty(),
        "cursor move inside toplevel must emit non-empty damage"
    );
    let cur_img2 = read_shm_bgra_as_rgba(&mut cur_file, tl_w, tl_h);
    assert!(
        !has_non_blue_in_box(&cur_img2, 44, 74, 70, 100),
        "previous cursor position (45, 75) must be restored to solid blue"
    );
    assert!(
        has_non_blue_in_box(&cur_img2, 89, 119, 115, 145),
        "new cursor position (90, 120) must contain cursor pixels"
    );
    f2.destroy();
    capture.roundtrip(&mut comp);

    // 3. Move pointer outside blue window (onto left red window at global (40.0, 50.0)) ->
    //    cursor must be omitted from blue toplevel capture.
    comp.state_mut().pointer.location = Point::from((40.0, 50.0));
    let (f3_idx, f3) = capture.create_frame(&cur_session);
    f3.attach_buffer(&cur_buf);
    f3.capture();
    capture.roundtrip(&mut comp);

    image_capture::process_pending_image_captures(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        None,
        true,
        Duration::from_millis(232),
    );
    capture.roundtrip(&mut comp);

    assert!(capture.data.frames[f3_idx].ready);
    let cur_img3 = read_shm_bgra_as_rgba(&mut cur_file, tl_w, tl_h);
    assert!(
        !has_non_blue_in_box(&cur_img3, 2, 2, tl_w - 2, tl_h - 2),
        "pointer outside toplevel bounds must not draw cursor"
    );
    f3.destroy();
    capture.roundtrip(&mut comp);

    // 4. Move pointer back inside blue window, but hide cursor via `CursorImageStatus::Hidden`
    //    and then via `cursor_auto_hidden = true` -> cursor must be omitted in both cases.
    comp.state_mut().pointer.location = Point::from((130.0, 50.0));
    comp.state_mut().cursor_status = CursorImageStatus::Hidden;
    let (f4_idx, f4) = capture.create_frame(&cur_session);
    f4.attach_buffer(&cur_buf);
    f4.capture();
    capture.roundtrip(&mut comp);

    image_capture::process_pending_image_captures(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        None,
        true,
        Duration::from_millis(248),
    );
    capture.roundtrip(&mut comp);

    assert!(capture.data.frames[f4_idx].ready);
    let cur_img4 = read_shm_bgra_as_rgba(&mut cur_file, tl_w, tl_h);
    assert!(
        !has_non_blue_in_box(&cur_img4, 2, 2, tl_w - 2, tl_h - 2),
        "CursorImageStatus::Hidden must omit cursor in toplevel capture"
    );
    f4.destroy();
    capture.roundtrip(&mut comp);

    comp.state_mut().cursor_status = CursorImageStatus::Named(CursorIcon::Default);
    comp.state_mut().cursor_auto_hidden = true;
    let (f5_idx, f5) = capture.create_frame(&cur_session);
    f5.attach_buffer(&cur_buf);
    f5.capture();
    capture.roundtrip(&mut comp);

    image_capture::process_pending_image_captures(
        comp.state_mut(),
        &mut renderer,
        &mut cursor_cache,
        None,
        true,
        Duration::from_millis(264),
    );
    capture.roundtrip(&mut comp);

    assert!(capture.data.frames[f5_idx].ready);
    let cur_img5 = read_shm_bgra_as_rgba(&mut cur_file, tl_w, tl_h);
    assert!(
        !has_non_blue_in_box(&cur_img5, 2, 2, tl_w - 2, tl_h - 2),
        "cursor_auto_hidden must omit cursor in toplevel capture"
    );
    f5.destroy();

    cur_session.destroy();
    nocur_session.destroy();
    tl_source.destroy();
}
