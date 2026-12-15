//! Shared headless Wayland, SHM, IPC, and polling test helpers for `leaf` integration tests.

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use std::{env, mem, process, thread};

use leaf::HeadlessCompositor;
use leaf_ipc::{Request, Response, decode_line, encode_line};
use smithay::backend::egl::EGLDevice;
use smithay::backend::egl::context::EGLContext;
use smithay::backend::egl::display::EGLDisplay;
use smithay::backend::renderer::gles::GlesRenderer;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

static UNIQUE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Generate a process- and counter-unique path in the system temp directory.
#[allow(dead_code)]
pub fn unique_temp_path(prefix: &str, ext: &str) -> PathBuf {
    let n = UNIQUE_COUNTER.fetch_add(1, Ordering::Relaxed);
    env::temp_dir().join(format!("leaf-test-{prefix}-{}-{n}.{ext}", process::id()))
}

/// Poll `pred` until it returns `true` or `timeout` elapses, sleeping `step` between iterations.
#[allow(dead_code)]
pub fn poll_until(timeout: Duration, step: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if pred() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(step);
    }
}

/// Create a solid white (`0xFF`) `Argb8888` SHM pool and buffer backed by an unlinked temp file.
#[allow(dead_code)]
pub fn create_shm_buffer<D>(
    shm: &WlShm,
    qh: &QueueHandle<D>,
    width: i32,
    height: i32,
) -> (WlShmPool, WlBuffer)
where
    D: Dispatch<WlShmPool, ()> + Dispatch<WlBuffer, ()> + 'static,
{
    let stride = width * 4;
    let size = (stride * height) as usize;
    let path = unique_temp_path("shm", "bin");
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .expect("create temp shm file");
    file.write_all(&vec![0xFFu8; size]).expect("write shm data");
    let _ = fs::remove_file(&path);
    let pool = shm.create_pool(file.as_fd(), size as i32, qh, ());
    let buffer = pool.create_buffer(0, width, height, stride, wl_shm::Format::Argb8888, qh, ());
    (pool, buffer)
}

/// Create an `Argb8888` SHM pool and buffer populated per-pixel via `pixel_rgba(x, y) -> [r, g, b, a]`.
#[allow(dead_code)]
pub fn create_shm_buffer_fn<D, F>(
    shm: &WlShm,
    qh: &QueueHandle<D>,
    width: i32,
    height: i32,
    mut pixel_rgba: F,
) -> (WlShmPool, WlBuffer)
where
    D: Dispatch<WlShmPool, ()> + Dispatch<WlBuffer, ()> + 'static,
    F: FnMut(i32, i32) -> [u8; 4],
{
    let stride = width * 4;
    let size = (stride * height) as usize;
    let path = unique_temp_path("render-shm", "bin");
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .expect("create temp shm file");
    let mut pixels = Vec::with_capacity(size);
    for y in 0..height {
        for x in 0..width {
            let [r, g, b, a] = pixel_rgba(x, y);
            // wl_shm::Format::Argb8888 on little-endian is [B, G, R, A] premultiplied.
            let af = f32::from(a) / 255.0;
            let pr = (f32::from(r) * af).round() as u8;
            let pg = (f32::from(g) * af).round() as u8;
            let pb = (f32::from(b) * af).round() as u8;
            pixels.extend_from_slice(&[pb, pg, pr, a]);
        }
    }
    file.write_all(&pixels).expect("write shm pixels");
    file.flush().expect("flush shm file");
    let _ = fs::remove_file(&path);

    let pool = shm.create_pool(file.as_fd(), size as i32, qh, ());
    let buffer = pool.create_buffer(0, width, height, stride, wl_shm::Format::Argb8888, qh, ());
    (pool, buffer)
}

/// Pump a Wayland client connection and headless compositor in lockstep for `iters` iterations.
#[allow(dead_code)]
pub fn roundtrip_client<D>(
    conn: &Connection,
    queue: &mut EventQueue<D>,
    data: &mut D,
    comp: &mut HeadlessCompositor,
    iters: usize,
) {
    let _ = conn.flush();
    for _ in 0..iters {
        comp.dispatch();
        let _ = queue.dispatch_pending(data);
        if let Some(guard) = conn.prepare_read() {
            let _ = guard.read();
        }
        let _ = queue.dispatch_pending(data);
        let _ = conn.flush();
    }
    comp.dispatch();
}

/// Send one NDJSON IPC request over a fresh Unix socket while pumping `comp.dispatch()` in-process.
#[allow(dead_code)]
pub fn ipc_request(comp: &mut HeadlessCompositor, socket_path: &Path, req: &Request) -> Response {
    let mut stream = UnixStream::connect(socket_path).expect("connect IPC socket");
    stream.set_nonblocking(true).expect("set_nonblocking");
    let encoded = encode_line(req).expect("encode request");
    stream
        .write_all(encoded.as_bytes())
        .expect("write IPC request");

    let mut raw = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        comp.dispatch();
        let mut buf = [0u8; 4096];
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.contains(&b'\n') {
                    break;
                }
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(err) => panic!("IPC read error: {err}"),
        }
    }

    let line = String::from_utf8(raw).expect("valid UTF-8 IPC response");
    decode_line::<Response>(&line).expect("decode IPC response")
}

/// Send one NDJSON IPC request over an existing blocking `UnixStream` while pumping `comp.dispatch()`.
#[allow(dead_code)]
pub fn ipc_roundtrip(
    comp: &mut HeadlessCompositor,
    stream: &mut UnixStream,
    req: &Request,
) -> Response {
    let encoded = encode_line(req).expect("failed to encode IPC request");
    stream
        .write_all(encoded.as_bytes())
        .expect("failed to write IPC request");
    stream.flush().expect("failed to flush IPC request");
    for _ in 0..8 {
        comp.dispatch();
    }
    let cloned = stream.try_clone().expect("failed to clone IPC stream");
    cloned
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("failed to set IPC read timeout");
    let mut reader = BufReader::new(cloned);
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .expect("failed to read IPC response");
    decode_line::<Response>(&line).expect("failed to decode IPC response")
}

/// Recorded `xdg_toplevel` configure event for `SimpleTestClient`.
#[allow(dead_code)]
#[derive(Debug, Clone, Default)]
pub struct ToplevelConfigure {
    pub width: i32,
    pub height: i32,
    pub states: Vec<xdg_toplevel::State>,
}

/// Minimal Wayland client state for tests that only need `xdg_toplevel` mapping and keyboard seat.
#[allow(dead_code)]
#[derive(Default)]
pub struct SimpleClientData {
    pub compositor: Option<WlCompositor>,
    pub shm: Option<WlShm>,
    pub seat: Option<WlSeat>,
    pub keyboard: Option<WlKeyboard>,
    pub wm_base: Option<XdgWmBase>,
    pub pending_width: i32,
    pub pending_height: i32,
    pub pending_states: Vec<xdg_toplevel::State>,
    pub configures: Vec<ToplevelConfigure>,
}

impl Dispatch<WlRegistry, ()> for SimpleClientData {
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
                "wl_seat" => {
                    state.seat = Some(registry.bind(name, version.min(9), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for SimpleClientData {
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
            && caps.contains(wl_seat::Capability::Keyboard)
            && state.keyboard.is_none()
        {
            state.keyboard = Some(seat.get_keyboard(qh, ()));
        }
    }
}

impl Dispatch<WlKeyboard, ()> for SimpleClientData {
    fn event(
        _: &mut Self,
        _: &WlKeyboard,
        _: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgWmBase, ()> for SimpleClientData {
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

impl Dispatch<XdgSurface, ()> for SimpleClientData {
    fn event(
        state: &mut Self,
        xdg_surface: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.configures.push(ToplevelConfigure {
                width: mem::take(&mut state.pending_width),
                height: mem::take(&mut state.pending_height),
                states: mem::take(&mut state.pending_states),
            });
            xdg_surface.ack_configure(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for SimpleClientData {
    fn event(
        state: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure {
            width,
            height,
            states,
        } = event
        {
            state.pending_width = width;
            state.pending_height = height;
            state.pending_states = states
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .filter_map(|c| xdg_toplevel::State::try_from(u32::from_ne_bytes(c)).ok())
                .collect();
        }
    }
}

delegate_noop!(SimpleClientData: ignore WlCompositor);
delegate_noop!(SimpleClientData: ignore WlSurface);
delegate_noop!(SimpleClientData: ignore WlShm);
delegate_noop!(SimpleClientData: ignore WlShmPool);
delegate_noop!(SimpleClientData: ignore WlBuffer);

/// Owned handles for a mapped `xdg_toplevel` window created by [`SimpleTestClient`].
#[allow(dead_code)]
pub struct MappedWindow {
    pub surface: WlSurface,
    pub xdg_surface: XdgSurface,
    pub toplevel: XdgToplevel,
    pub pool: WlShmPool,
    pub buffer: WlBuffer,
}

#[allow(dead_code)]
impl MappedWindow {
    pub fn destroy(self) {
        self.toplevel.destroy();
        self.xdg_surface.destroy();
        self.surface.destroy();
        self.buffer.destroy();
        self.pool.destroy();
    }
}

/// Reusable minimal Wayland test client for E2E and layout save/restore tests.
#[allow(dead_code)]
pub struct SimpleTestClient {
    pub conn: Connection,
    pub queue: EventQueue<SimpleClientData>,
    pub data: SimpleClientData,
}

#[allow(dead_code)]
impl SimpleTestClient {
    pub fn connect(comp: &mut HeadlessCompositor) -> Self {
        let stream = comp.connect_client().expect("connect headless client");
        let conn = Connection::from_socket(stream).expect("Connection::from_socket");
        let queue = conn.new_event_queue::<SimpleClientData>();
        let qh = queue.handle();
        let display = conn.display();
        let _registry = display.get_registry(&qh, ());
        let mut client = Self {
            conn,
            queue,
            data: SimpleClientData::default(),
        };
        client.roundtrip(comp);
        client.roundtrip(comp);
        client
    }

    pub fn roundtrip(&mut self, comp: &mut HeadlessCompositor) {
        // Pump multiple iterations because Unix SOCK_STREAM recvmsg() stops at SCM_RIGHTS
        // boundaries (e.g. wl_keyboard.keymap memfd), which can leave subsequent events
        // like xdg_surface.configure unread after a single read.
        roundtrip_client(&self.conn, &mut self.queue, &mut self.data, comp, 4);
    }

    pub fn spawn_mapped_window(
        &mut self,
        comp: &mut HeadlessCompositor,
        app_id: &str,
        title: &str,
    ) -> MappedWindow {
        let qh = self.queue.handle();
        let compositor = self.data.compositor.as_ref().expect("wl_compositor");
        let wm_base = self.data.wm_base.as_ref().expect("xdg_wm_base");
        let shm = self.data.shm.clone().expect("wl_shm");

        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.to_string());
        toplevel.set_title(title.to_string());
        surface.commit();

        self.roundtrip(comp);

        let cfg = self
            .data
            .configures
            .last()
            .cloned()
            .expect("initial configure must be sent before buffer commit");
        let w = cfg.width.max(1);
        let h = cfg.height.max(1);

        let (pool, buffer) = create_shm_buffer(&shm, &qh, w, h);

        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        self.roundtrip(comp);

        MappedWindow {
            surface,
            xdg_surface,
            toplevel,
            pool,
            buffer,
        }
    }
}

/// Create an offscreen `GlesRenderer` using EGL device enumeration, preferring software
/// (`llvmpipe`) first for deterministic headless pixel readback. Panics if no EGL device works.
#[allow(dead_code)]
pub fn create_offscreen_renderer() -> GlesRenderer {
    let mut devices: Vec<EGLDevice> = EGLDevice::enumerate()
        .expect("EGLDevice::enumerate failed")
        .collect();
    // Prefer software (llvmpipe) first for deterministic headless pixel readback.
    devices.sort_by_key(|d| !d.is_software());

    let mut errors = Vec::new();
    for device in devices {
        let display = match unsafe { EGLDisplay::new(device) } {
            Ok(d) => d,
            Err(err) => {
                errors.push(format!("EGLDisplay::new: {err}"));
                continue;
            }
        };
        let context = match EGLContext::new(&display) {
            Ok(c) => c,
            Err(err) => {
                errors.push(format!("EGLContext::new: {err}"));
                continue;
            }
        };
        match unsafe { GlesRenderer::new(context) } {
            Ok(renderer) => return renderer,
            Err(err) => errors.push(format!("GlesRenderer::new: {err}")),
        }
    }

    panic!(
        "failed to create offscreen GlesRenderer on any EGL device: {}",
        errors.join("; ")
    );
}

/// Tightly packed 8-bit RGBA image captured from an offscreen framebuffer or SHM buffer.
#[allow(dead_code)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl RgbaImage {
    /// Read the `[R, G, B, A]` pixel at `(x, y)`, panicking if out of bounds.
    #[allow(dead_code)]
    pub fn pixel(&self, x: i32, y: i32) -> [u8; 4] {
        assert!(
            x >= 0 && y >= 0 && (x as u32) < self.width && (y as u32) < self.height,
            "pixel ({x}, {y}) out of bounds ({}x{})",
            self.width,
            self.height
        );
        let idx = ((y as u32 * self.width + x as u32) * 4) as usize;
        [
            self.rgba[idx],
            self.rgba[idx + 1],
            self.rgba[idx + 2],
            self.rgba[idx + 3],
        ]
    }
}

/// Read an `Argb8888` / `Xrgb8888` (little-endian BGRA) SHM buffer file into an [`RgbaImage`].
#[allow(dead_code)]
pub fn read_shm_bgra_as_rgba(file: &mut File, width: u32, height: u32) -> RgbaImage {
    file.seek(SeekFrom::Start(0)).unwrap();
    let mut raw = vec![0u8; (width * height * 4) as usize];
    file.read_exact(&mut raw).unwrap();
    let mut rgba = vec![0u8; raw.len()];
    for (src, dst) in raw
        .as_chunks::<4>()
        .0
        .iter()
        .zip(rgba.as_chunks_mut::<4>().0.iter_mut())
    {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = src[3];
    }
    RgbaImage {
        width,
        height,
        rgba,
    }
}

/// Assert that the RGB channels of `actual` are each within `tolerance` of `expected`.
#[allow(dead_code)]
pub fn assert_rgb_near(actual: [u8; 4], expected: [u8; 3], tolerance: u8, context: &str) {
    for c in 0..3 {
        let diff = actual[c].abs_diff(expected[c]);
        assert!(
            diff <= tolerance,
            "{context}: channel {c} mismatch: actual={actual:?}, expected={expected:?} (tol={tolerance})"
        );
    }
}
