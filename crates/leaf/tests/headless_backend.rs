//! End-to-end Tier 2 integration tests for the standalone `leaf --backend headless` binary.
//!
//! Spawns the real `leaf` binary with `WAYLAND_DISPLAY` and `DISPLAY` unset, an isolated
//! `XDG_RUNTIME_DIR`, and `LEAF_HEADLESS_SOFTWARE=1` (`llvmpipe` fallback) so it runs
//! deterministically in CI and containers without a TTY, `libseat`, or DRM master.

mod common;

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use std::{env, process, thread};

use common::{assert_rgb_near, create_shm_buffer_fn, poll_until, read_shm_bgra_as_rgba};
use leaf::input::pointer::BTN_LEFT;
use leaf_ipc::{OutputModeSpec, Query, Request, Response, ResponseData, decode_line, encode_line};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};
use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_frame_v1::{
    self, ZwlrScreencopyFrameV1,
};
use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1;
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1;
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1;

static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct ChildGuard {
    child: Option<Child>,
    runtime_dir: PathBuf,
}

impl ChildGuard {
    fn send_sigterm_and_wait(mut self, timeout: Duration) -> ExitStatus {
        let mut child = self.child.take().expect("child still running");
        let pid = child.id() as libc::pid_t;
        // SAFETY: `pid` is the live child process spawned by this test.
        let rc = unsafe { libc::kill(pid, libc::SIGTERM) };
        assert_eq!(rc, 0, "failed to send SIGTERM to leaf headless child");

        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = child.try_wait().expect("try_wait failed") {
                return status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("leaf --backend headless did not exit within {timeout:?} after SIGTERM");
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(&self.runtime_dir);
    }
}

fn create_isolated_runtime_dir(prefix: &str) -> PathBuf {
    let n = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = env::temp_dir().join(format!("leaf-hl-{prefix}-{}-{n}", process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create isolated XDG_RUNTIME_DIR");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700 runtime dir");
    dir
}

fn find_wayland_and_ipc_sockets(runtime_dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let entries: Vec<PathBuf> = fs::read_dir(runtime_dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    let wayland = entries.iter().find(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|s| s.starts_with("wayland-") && !s.ends_with(".lock"))
    })?;
    let wayland_name = wayland.file_name()?.to_str()?;
    let ipc = runtime_dir.join(format!("leaf-{wayland_name}.sock"));
    if !ipc.exists() {
        return None;
    }
    Some((wayland.clone(), ipc))
}

fn send_ipc(socket_path: &Path, req: &Request) -> Response {
    let mut stream = UnixStream::connect(socket_path).expect("connect leaf IPC socket");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set_read_timeout");
    let encoded = encode_line(req).expect("encode IPC request");
    stream
        .write_all(encoded.as_bytes())
        .expect("write IPC request");
    stream.flush().expect("flush IPC request");

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).expect("read IPC response line");
    decode_line::<Response>(&line).expect("decode IPC response")
}

#[derive(Default)]
struct OutputInfo {
    name: Option<String>,
    mode: Option<(i32, i32)>,
}

#[derive(Default)]
struct ScreencopyState {
    buffer_info: Option<(u32, u32, u32)>,
    buffer_done: bool,
    ready: bool,
    failed: bool,
}

#[derive(Default)]
struct HeadlessClientData {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    seat: Option<WlSeat>,
    pointer: Option<WlPointer>,
    screencopy_manager: Option<ZwlrScreencopyManagerV1>,
    virtual_pointer_manager: Option<ZwlrVirtualPointerManagerV1>,
    outputs: Vec<(WlOutput, OutputInfo)>,
    configure_serial: Option<u32>,
    configure_size: (i32, i32),
    screencopy: ScreencopyState,
    pointer_entered: bool,
    pointer_buttons: Vec<(u32, wl_pointer::ButtonState)>,
}

delegate_noop!(HeadlessClientData: ignore WlCompositor);
delegate_noop!(HeadlessClientData: ignore WlSurface);
delegate_noop!(HeadlessClientData: ignore WlShm);
delegate_noop!(HeadlessClientData: ignore WlShmPool);
delegate_noop!(HeadlessClientData: ignore WlBuffer);
delegate_noop!(HeadlessClientData: ignore ZwlrScreencopyManagerV1);
delegate_noop!(HeadlessClientData: ignore ZwlrVirtualPointerManagerV1);
delegate_noop!(HeadlessClientData: ignore ZwlrVirtualPointerV1);

impl Dispatch<WlRegistry, ()> for HeadlessClientData {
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
                "wl_seat" => {
                    state.seat = Some(registry.bind(name, version.min(9), qh, ()));
                }
                "wl_output" => {
                    let idx = state.outputs.len();
                    let output = registry.bind(name, version.min(4), qh, idx);
                    state.outputs.push((output, OutputInfo::default()));
                }
                "zwlr_screencopy_manager_v1" => {
                    state.screencopy_manager = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "zwlr_virtual_pointer_manager_v1" => {
                    state.virtual_pointer_manager =
                        Some(registry.bind(name, version.min(2), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlOutput, usize> for HeadlessClientData {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        &idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some((_, info)) = state.outputs.get_mut(idx) else {
            return;
        };
        match event {
            wl_output::Event::Name { name } => info.name = Some(name),
            wl_output::Event::Mode { width, height, .. } => info.mode = Some((width, height)),
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, ()> for HeadlessClientData {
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
            && caps.contains(wl_seat::Capability::Pointer)
            && state.pointer.is_none()
        {
            state.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

impl Dispatch<WlPointer, ()> for HeadlessClientData {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter { .. } => state.pointer_entered = true,
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(btn_state),
                ..
            } => state.pointer_buttons.push((button, btn_state)),
            _ => {}
        }
    }
}

impl Dispatch<XdgWmBase, ()> for HeadlessClientData {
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

impl Dispatch<XdgSurface, ()> for HeadlessClientData {
    fn event(
        state: &mut Self,
        xdg_surface: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surface.ack_configure(serial);
            state.configure_serial = Some(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for HeadlessClientData {
    fn event(
        state: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            state.configure_size = (width, height);
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, ()> for HeadlessClientData {
    fn event(
        state: &mut Self,
        _: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                width,
                height,
                stride,
                ..
            } => {
                state.screencopy.buffer_info = Some((width, height, stride));
            }
            zwlr_screencopy_frame_v1::Event::BufferDone => {
                state.screencopy.buffer_done = true;
            }
            zwlr_screencopy_frame_v1::Event::Ready { .. } => {
                state.screencopy.ready = true;
            }
            zwlr_screencopy_frame_v1::Event::Failed => {
                state.screencopy.failed = true;
            }
            _ => {}
        }
    }
}

#[test]
fn headless_backend_boots_captures_handles_virtual_input_ipc_and_sigterm() {
    let runtime_dir = create_isolated_runtime_dir("e2e");
    let config_path = runtime_dir.join("config.kdl");
    fs::write(
        &config_path,
        r#"
general {
    inner-gap 0
    outer-gap 0
    smart-borders #true
}
xwayland {
    enabled #false
}
output-virtual "VIRTUAL-1" {
    mode "640x480@60"
    scale 1.0
}
"#,
    )
    .expect("write headless test config");

    let child = Command::new(env!("CARGO_BIN_EXE_leaf"))
        .arg("--backend")
        .arg("headless")
        .arg("--config")
        .arg(&config_path)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("LEAF_HEADLESS_SOFTWARE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn leaf --backend headless");
    let guard = ChildGuard {
        child: Some(child),
        runtime_dir: runtime_dir.clone(),
    };

    let mut sockets = None;
    let ready = poll_until(Duration::from_secs(10), Duration::from_millis(25), || {
        sockets = find_wayland_and_ipc_sockets(&runtime_dir);
        sockets.is_some()
    });
    assert!(
        ready,
        "leaf --backend headless did not create Wayland + IPC sockets in {}",
        runtime_dir.display()
    );
    let (wayland_socket, ipc_socket) = sockets.expect("sockets found");

    // 1. Verify initial VIRTUAL-1 via IPC.
    let resp = send_ipc(&ipc_socket, &Request::Query(Query::Monitors));
    assert!(resp.ok, "QueryMonitors failed: {resp:?}");
    let Some(ResponseData::Monitors(monitors)) = resp.data else {
        panic!("expected Monitors response, got: {resp:?}");
    };
    assert_eq!(monitors.len(), 1);
    assert_eq!(monitors[0].output_name, "VIRTUAL-1");
    assert!(monitors[0].is_virtual);
    assert_eq!(monitors[0].geometry.width, 640);
    assert_eq!(monitors[0].geometry.height, 480);

    // 2. Connect a real Wayland client to the spawned headless compositor.
    let stream = UnixStream::connect(&wayland_socket).expect("connect Wayland socket");
    let conn = Connection::from_socket(stream).expect("Connection::from_socket");
    let mut queue = conn.new_event_queue::<HeadlessClientData>();
    let qh = queue.handle();
    let mut data = HeadlessClientData::default();

    conn.display().get_registry(&qh, ());
    queue
        .roundtrip(&mut data)
        .expect("initial registry roundtrip");
    queue.roundtrip(&mut data).expect("output/seat roundtrip");

    let virtual_out = data
        .outputs
        .iter()
        .find(|(_, info)| info.name.as_deref() == Some("VIRTUAL-1"))
        .expect("VIRTUAL-1 wl_output must be advertised");
    assert_eq!(virtual_out.1.mode, Some((640, 480)));
    let wl_output = virtual_out.0.clone();

    // 3. Map an xdg_toplevel filled with a distinct green color and capture it via screencopy.
    let compositor = data.compositor.as_ref().expect("wl_compositor").clone();
    let shm = data.shm.as_ref().expect("wl_shm").clone();
    let wm_base = data.wm_base.as_ref().expect("xdg_wm_base").clone();

    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_app_id("headless-test".to_string());
    surface.commit();
    queue.roundtrip(&mut data).expect("configure roundtrip");

    let (w, h) = (data.configure_size.0.max(1), data.configure_size.1.max(1));
    let (_pool, buffer) = create_shm_buffer_fn(&shm, &qh, w, h, |_, _| [0x20, 0xE0, 0x40, 0xFF]);
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, w, h);
    surface.commit();
    queue
        .roundtrip(&mut data)
        .expect("first buffer commit roundtrip");

    let screencopy_mgr = data
        .screencopy_manager
        .as_ref()
        .expect("zwlr_screencopy_manager_v1")
        .clone();
    let frame = screencopy_mgr.capture_output(0, &wl_output, &qh, ());
    queue
        .roundtrip(&mut data)
        .expect("screencopy buffer_info roundtrip");
    let (cap_w, cap_h, cap_stride) = data
        .screencopy
        .buffer_info
        .expect("screencopy Buffer event must arrive");
    assert_eq!((cap_w, cap_h), (640, 480));

    let cap_size = (cap_stride * cap_h) as usize;
    let cap_path = runtime_dir.join("screencopy.bin");
    let mut cap_file: File = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&cap_path)
        .expect("create screencopy shm file");
    cap_file
        .set_len(cap_size as u64)
        .expect("size screencopy file");
    let cap_pool = shm.create_pool(cap_file.as_fd(), cap_size as i32, &qh, ());
    let cap_buf = cap_pool.create_buffer(
        0,
        cap_w as i32,
        cap_h as i32,
        cap_stride as i32,
        wl_shm::Format::Argb8888,
        &qh,
        (),
    );
    frame.copy(&cap_buf);

    let captured = poll_until(Duration::from_secs(5), Duration::from_millis(15), || {
        let _ = queue.roundtrip(&mut data);
        data.screencopy.ready || data.screencopy.failed
    });
    assert!(captured, "screencopy frame did not complete in time");
    assert!(data.screencopy.ready, "screencopy frame failed");

    let img = read_shm_bgra_as_rgba(&mut cap_file, cap_w, cap_h);
    assert_rgb_near(
        img.pixel(320, 240),
        [0x20, 0xE0, 0x40],
        4,
        "headless screencopy center pixel",
    );

    // 4. Exercise virtual pointer input over `zwlr_virtual_pointer_v1`.
    let vp_mgr = data
        .virtual_pointer_manager
        .as_ref()
        .expect("zwlr_virtual_pointer_manager_v1")
        .clone();
    let vptr = vp_mgr.create_virtual_pointer(data.seat.as_ref(), &qh, ());
    vptr.motion_absolute(1, 320, 240, 640, 480);
    vptr.frame();
    vptr.button(2, BTN_LEFT, wl_pointer::ButtonState::Pressed);
    vptr.frame();
    vptr.button(3, BTN_LEFT, wl_pointer::ButtonState::Released);
    vptr.frame();

    let got_input = poll_until(Duration::from_secs(3), Duration::from_millis(15), || {
        let _ = queue.roundtrip(&mut data);
        data.pointer_entered && data.pointer_buttons.len() >= 2
    });
    assert!(
        got_input,
        "virtual pointer events did not reach mapped window: entered={}, buttons={:?}",
        data.pointer_entered, data.pointer_buttons
    );

    // 5. Create and destroy a second virtual output over IPC.
    let create_resp = send_ipc(
        &ipc_socket,
        &Request::OutputCreate {
            name: None,
            mode: Some(OutputModeSpec {
                width: 800,
                height: 600,
                refresh_mhz: Some(60_000),
            }),
            scale: Some(1.0),
            position: None,
        },
    );
    assert!(create_resp.ok, "OutputCreate failed: {create_resp:?}");
    let Some(ResponseData::Monitor(created)) = create_resp.data else {
        panic!("expected Monitor response, got: {create_resp:?}");
    };
    assert_eq!(created.output_name, "VIRTUAL-2");
    assert!(created.is_virtual);
    assert_eq!(created.geometry.width, 800);
    assert_eq!(created.geometry.height, 600);

    let list_resp = send_ipc(&ipc_socket, &Request::Query(Query::Monitors));
    let Some(ResponseData::Monitors(after_create)) = list_resp.data else {
        panic!("expected Monitors response, got: {list_resp:?}");
    };
    assert_eq!(after_create.len(), 2);

    let destroy_resp = send_ipc(
        &ipc_socket,
        &Request::OutputDestroy {
            name: "VIRTUAL-2".to_string(),
        },
    );
    assert!(destroy_resp.ok, "OutputDestroy failed: {destroy_resp:?}");

    let list_after_destroy = send_ipc(&ipc_socket, &Request::Query(Query::Monitors));
    let Some(ResponseData::Monitors(after_destroy)) = list_after_destroy.data else {
        panic!("expected Monitors response, got: {list_after_destroy:?}");
    };
    assert_eq!(after_destroy.len(), 1);
    assert_eq!(after_destroy[0].output_name, "VIRTUAL-1");

    // Drop client connection before shutdown.
    drop((
        vptr,
        cap_buf,
        cap_pool,
        frame,
        buffer,
        toplevel,
        xdg_surface,
        surface,
    ));
    drop((queue, conn));

    // 6. Send SIGTERM and verify clean exit (code 0) without hanging.
    let status = guard.send_sigterm_and_wait(Duration::from_secs(5));
    assert!(
        status.success(),
        "leaf --backend headless exited with non-zero status on SIGTERM: {status:?}"
    );
}

#[test]
fn headless_backend_zero_virtual_outputs_boots_and_exits_cleanly() {
    let runtime_dir = create_isolated_runtime_dir("zero");
    let config_path = runtime_dir.join("config.kdl");
    fs::write(
        &config_path,
        r#"
xwayland {
    enabled #false
}
"#,
    )
    .expect("write minimal config");

    let child = Command::new(env!("CARGO_BIN_EXE_leaf"))
        .arg("--backend")
        .arg("headless")
        .arg("--virtual-outputs")
        .arg("0")
        .arg("--config")
        .arg(&config_path)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("LEAF_HEADLESS_SOFTWARE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn leaf --backend headless --virtual-outputs 0");
    let guard = ChildGuard {
        child: Some(child),
        runtime_dir: runtime_dir.clone(),
    };

    let mut sockets = None;
    let ready = poll_until(Duration::from_secs(10), Duration::from_millis(25), || {
        sockets = find_wayland_and_ipc_sockets(&runtime_dir);
        sockets.is_some()
    });
    assert!(
        ready,
        "leaf --backend headless --virtual-outputs 0 did not bind sockets"
    );
    let (_, ipc_socket) = sockets.expect("sockets found");

    let resp = send_ipc(&ipc_socket, &Request::Query(Query::Monitors));
    assert!(resp.ok, "QueryMonitors failed: {resp:?}");
    let Some(ResponseData::Monitors(monitors)) = resp.data else {
        panic!("expected Monitors response, got: {resp:?}");
    };
    assert!(
        monitors.is_empty(),
        "expected 0 initial outputs, got: {monitors:?}"
    );

    let status = guard.send_sigterm_and_wait(Duration::from_secs(5));
    assert!(
        status.success(),
        "leaf --backend headless --virtual-outputs 0 exited with non-zero status: {status:?}"
    );
}
