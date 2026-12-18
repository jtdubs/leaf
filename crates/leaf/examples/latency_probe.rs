//! Reproducible Wayland commit-to-present latency probe using `wp_presentation`.
//!
//! Connects to the active `WAYLAND_DISPLAY` and measures ground-truth commit-to-present latency
//! (kernel `wp_presentation_feedback::presented` timestamp minus `clock_gettime` right before
//! `wl_surface.commit`) across four repeatable scenarios:
//!
//! - `paced`: `wl_surface.frame`-paced commits (baseline fixed-refresh & VRR pacing).
//! - `cursor-contention`: `paced` commits while a `zwlr_virtual_pointer_v1` injects continuous
//!   micro-movements (reproduces cursor-locks-out-VBlank contention on fixed refresh).
//! - `sporadic`: randomized sub-frame commits from idle (simulates typing/UI bursts).
//! - `fullscreen-vrr`: opaque fullscreen `Xrgb8888` window with `wp_content_type_v1 = Game`
//!   (verifies `Kind::ZeroCopy` direct scanout and VRR adaptation).
//!
//! Example:
//! ```bash
//! cargo run --release --example latency_probe -- --mode paced --frames 300
//! cargo run --release --example latency_probe -- --mode cursor-contention --frames 300
//! cargo run --release --example latency_probe -- --mode sporadic --frames 100
//! cargo run --release --example latency_probe -- --mode fullscreen-vrr --frames 300
//! ```

use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::io::AsRawFd;
use std::time::{Duration, Instant};

use clap::{Parser, ValueEnum};
use serde::Serialize;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::content_type::v1::client::wp_content_type_manager_v1::WpContentTypeManagerV1;
use wayland_protocols::wp::content_type::v1::client::wp_content_type_v1::{self, WpContentTypeV1};
use wayland_protocols::wp::presentation_time::client::wp_presentation::{self, WpPresentation};
use wayland_protocols::wp::presentation_time::client::wp_presentation_feedback::{
    self, WpPresentationFeedback,
};
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1;
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
enum ProbeMode {
    Paced,
    CursorContention,
    Sporadic,
    FullscreenVrr,
}

#[derive(Debug, Parser)]
#[command(
    name = "latency_probe",
    about = "Reproducible Wayland commit-to-present latency probe using wp_presentation"
)]
struct Args {
    /// Benchmark scenario to execute.
    #[arg(long, value_enum, default_value_t = ProbeMode::Paced)]
    mode: ProbeMode,
    /// Number of measured frames after warmup.
    #[arg(long, default_value_t = 300)]
    frames: usize,
    /// Number of initial warmup frames discarded from statistics.
    #[arg(long, default_value_t = 30)]
    warmup: usize,
    /// Surface width in pixels (used unless compositor configures a larger fullscreen size).
    #[arg(long, default_value_t = 640)]
    width: i32,
    /// Surface height in pixels.
    #[arg(long, default_value_t = 480)]
    height: i32,
    /// Virtual pointer motion rate in Hz for `cursor-contention` mode.
    #[arg(long, default_value_t = 250)]
    cursor_hz: u64,
    /// Minimum idle delay in milliseconds between commits for `sporadic` mode.
    #[arg(long, default_value_t = 25)]
    sporadic_min_ms: u64,
    /// Maximum idle delay in milliseconds between commits for `sporadic` mode.
    #[arg(long, default_value_t = 55)]
    sporadic_max_ms: u64,
    /// Emit JSON summary instead of human-readable text.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
struct SummaryStats {
    samples: usize,
    min_us: u64,
    p50_us: u64,
    p95_us: u64,
    p99_us: u64,
    max_us: u64,
}

impl SummaryStats {
    fn from_samples(raw: &[u64]) -> Self {
        if raw.is_empty() {
            return Self::default();
        }
        let mut sorted = raw.to_vec();
        sorted.sort_unstable();
        let len = sorted.len();
        let pct = |p: usize| -> u64 {
            let idx = (len * p).div_ceil(100).saturating_sub(1).min(len - 1);
            sorted[idx]
        };
        Self {
            samples: len,
            min_us: sorted[0],
            p50_us: pct(50),
            p95_us: pct(95),
            p99_us: pct(99),
            max_us: sorted[len - 1],
        }
    }
}

#[derive(Debug, Serialize)]
struct ProbeReport {
    mode: ProbeMode,
    warmup_frames: usize,
    measured_frames: usize,
    discarded_frames: usize,
    zero_copy_frames: usize,
    hw_clock_frames: usize,
    reported_refresh_hz: f64,
    virtual_pointer_active: bool,
    commit_to_present: SummaryStats,
    present_interval: SummaryStats,
    frame_cb_to_commit: SummaryStats,
}

struct PendingFeedback {
    commit_ns: u64,
    is_measured: bool,
}

struct ProbeState {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    presentation: Option<WpPresentation>,
    content_type_mgr: Option<WpContentTypeManagerV1>,
    vptr_mgr: Option<ZwlrVirtualPointerManagerV1>,

    clock_id: libc::clockid_t,
    configured: bool,
    closed: bool,
    width: i32,
    height: i32,
    frame_ready: bool,
    last_frame_cb_ns: Option<u64>,

    pending_feedbacks: VecDeque<PendingFeedback>,
    last_present_ns: Option<u64>,
    reported_refresh_ns: u32,
    measured_done: usize,
    discarded: usize,
    zero_copy_frames: usize,
    hw_clock_frames: usize,
    commit_to_present_us: Vec<u64>,
    present_interval_us: Vec<u64>,
    frame_cb_to_commit_us: Vec<u64>,
}

impl ProbeState {
    fn new(width: i32, height: i32) -> Self {
        Self {
            compositor: None,
            shm: None,
            wm_base: None,
            presentation: None,
            content_type_mgr: None,
            vptr_mgr: None,
            clock_id: libc::CLOCK_MONOTONIC,
            configured: false,
            closed: false,
            width,
            height,
            frame_ready: true,
            last_frame_cb_ns: None,
            pending_feedbacks: VecDeque::new(),
            last_present_ns: None,
            reported_refresh_ns: 0,
            measured_done: 0,
            discarded: 0,
            zero_copy_frames: 0,
            hw_clock_frames: 0,
            commit_to_present_us: Vec::new(),
            present_interval_us: Vec::new(),
            frame_cb_to_commit_us: Vec::new(),
        }
    }
}

fn clock_now_ns(clock_id: libc::clockid_t) -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid mutable `libc::timespec` pointer for `clock_gettime`.
    let rc = unsafe { libc::clock_gettime(clock_id, &mut ts) };
    if rc != 0 {
        return 0;
    }
    let sec = u64::try_from(ts.tv_sec).unwrap_or(0);
    let nsec = u64::try_from(ts.tv_nsec).unwrap_or(0);
    sec.saturating_mul(1_000_000_000).saturating_add(nsec)
}

fn create_solid_buffer(
    shm: &WlShm,
    qh: &QueueHandle<ProbeState>,
    width: i32,
    height: i32,
    xrgb: u32,
) -> (WlShmPool, WlBuffer) {
    let stride = width * 4;
    let size = usize::try_from(stride * height).expect("positive buffer size");
    let pid = std::process::id();
    let path = std::env::temp_dir().join(format!("leaf-latency-probe-{pid}-{xrgb:08x}.shm"));
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .expect("open shm backing file");
    let _ = std::fs::remove_file(&path);

    let pixel = xrgb.to_ne_bytes();
    let mut row = Vec::with_capacity(usize::try_from(stride).expect("positive stride"));
    for _ in 0..width {
        row.extend_from_slice(&pixel);
    }
    for _ in 0..height {
        file.write_all(&row).expect("write shm row");
    }
    file.flush().expect("flush shm file");

    let pool = shm.create_pool(file.as_fd(), i32::try_from(size).expect("i32 size"), qh, ());
    let buffer = pool.create_buffer(0, width, height, stride, wl_shm::Format::Xrgb8888, qh, ());
    (pool, buffer)
}

delegate_noop!(ProbeState: ignore WlCompositor);
delegate_noop!(ProbeState: ignore WlShm);
delegate_noop!(ProbeState: ignore WlShmPool);
delegate_noop!(ProbeState: ignore WlSurface);
delegate_noop!(ProbeState: ignore WlBuffer);
delegate_noop!(ProbeState: ignore WpContentTypeManagerV1);
delegate_noop!(ProbeState: ignore WpContentTypeV1);
delegate_noop!(ProbeState: ignore ZwlrVirtualPointerManagerV1);
delegate_noop!(ProbeState: ignore ZwlrVirtualPointerV1);

impl Dispatch<WlRegistry, ()> for ProbeState {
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
                    state.compositor = Some(registry.bind(name, version.min(5), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(5), qh, ()));
                }
                "wp_presentation" => {
                    state.presentation = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_content_type_manager_v1" => {
                    state.content_type_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwlr_virtual_pointer_manager_v1" => {
                    state.vptr_mgr = Some(registry.bind(name, version.min(2), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<XdgWmBase, ()> for ProbeState {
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

impl Dispatch<XdgSurface, ()> for ProbeState {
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
            state.configured = true;
        }
    }
}

impl Dispatch<XdgToplevel, ()> for ProbeState {
    fn event(
        state: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } => {
                if width > 0 && height > 0 {
                    state.width = width;
                    state.height = height;
                }
            }
            xdg_toplevel::Event::Close => {
                state.closed = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<WlCallback, ()> for ProbeState {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.frame_ready = true;
            state.last_frame_cb_ns = Some(clock_now_ns(state.clock_id));
        }
    }
}

impl Dispatch<WpPresentation, ()> for ProbeState {
    fn event(
        state: &mut Self,
        _: &WpPresentation,
        event: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            state.clock_id = clk_id as libc::clockid_t;
        }
    }
}

impl Dispatch<WpPresentationFeedback, ()> for ProbeState {
    fn event(
        state: &mut Self,
        _: &WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wp_presentation_feedback::Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                flags,
                ..
            } => {
                let sec = (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo);
                let present_ns = sec
                    .saturating_mul(1_000_000_000)
                    .saturating_add(u64::from(tv_nsec));
                state.reported_refresh_ns = refresh;

                if let Some(pending) = state.pending_feedbacks.pop_front()
                    && pending.is_measured
                {
                    state.measured_done += 1;
                    let delta_us = present_ns.saturating_sub(pending.commit_ns) / 1000;
                    state.commit_to_present_us.push(delta_us);

                    if let Some(prev_ns) = state.last_present_ns {
                        let interval_us = present_ns.saturating_sub(prev_ns) / 1000;
                        state.present_interval_us.push(interval_us);
                    }
                    if let WEnum::Value(kind) = flags {
                        if kind.contains(wp_presentation_feedback::Kind::ZeroCopy) {
                            state.zero_copy_frames += 1;
                        }
                        if kind.contains(wp_presentation_feedback::Kind::HwClock) {
                            state.hw_clock_frames += 1;
                        }
                    }
                }
                state.last_present_ns = Some(present_ns);
            }
            wp_presentation_feedback::Event::Discarded => {
                if let Some(pending) = state.pending_feedbacks.pop_front()
                    && pending.is_measured
                {
                    state.discarded += 1;
                }
            }
            _ => {}
        }
    }
}

fn next_pseudo_random(seed: &mut u64) -> u64 {
    // Deterministic xorshift64* so sporadic runs are 100% reproducible across A/B builds.
    let mut x = *seed;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *seed = x;
    x.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

fn main() {
    let args = Args::parse();
    let conn = Connection::connect_to_env().expect("connect to WAYLAND_DISPLAY");
    let mut queue = conn.new_event_queue::<ProbeState>();
    let qh = queue.handle();
    let mut state = ProbeState::new(args.width, args.height);

    let display = conn.display();
    let _registry = display.get_registry(&qh, ());
    queue.roundtrip(&mut state).expect("initial roundtrip");

    let compositor = state
        .compositor
        .clone()
        .expect("compositor missing wl_compositor");
    let shm = state.shm.clone().expect("compositor missing wl_shm");
    let wm_base = state
        .wm_base
        .clone()
        .expect("compositor missing xdg_wm_base");
    let presentation = state
        .presentation
        .clone()
        .expect("compositor missing wp_presentation");

    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_title(format!("leaf-latency-probe ({:?})", args.mode));
    toplevel.set_app_id("leaf-latency-probe".to_string());

    let _content_type = if args.mode == ProbeMode::FullscreenVrr {
        toplevel.set_fullscreen(None);
        state.content_type_mgr.as_ref().map(|mgr| {
            let ct = mgr.get_surface_content_type(&surface, &qh, ());
            ct.set_content_type(wp_content_type_v1::Type::Game);
            ct
        })
    } else {
        None
    };

    surface.commit();
    while !state.configured && !state.closed {
        queue.blocking_dispatch(&mut state).expect("wait configure");
    }

    let (w, h) = (state.width.max(1), state.height.max(1));
    let (_pool_a, buf_a) = create_solid_buffer(&shm, &qh, w, h, 0x0020_3040);
    let (_pool_b, buf_b) = create_solid_buffer(&shm, &qh, w, h, 0x0024_3648);

    let vptr: Option<ZwlrVirtualPointerV1> = if args.mode == ProbeMode::CursorContention {
        if let Some(ref mgr) = state.vptr_mgr {
            Some(mgr.create_virtual_pointer(None, &qh, ()))
        } else {
            eprintln!(
                "warning: compositor does not advertise zwlr_virtual_pointer_manager_v1; \
                 move the physical mouse continuously during cursor-contention mode"
            );
            None
        }
    } else {
        None
    };

    let total_commits = args.warmup + args.frames;
    let mut commits_sent = 0usize;
    let start = Instant::now();
    let cursor_interval = Duration::from_micros(1_000_000 / args.cursor_hz.max(1));
    let mut next_cursor_tick = Instant::now() + cursor_interval;
    let mut cursor_dir = 1.0_f64;

    let mut rng_seed: u64 = 0x5EED_CAFE_BABE_1234;
    let sporadic_span = args
        .sporadic_max_ms
        .saturating_sub(args.sporadic_min_ms)
        .max(1);
    let mut next_sporadic_commit = Instant::now();

    while !state.closed && (commits_sent < total_commits || !state.pending_feedbacks.is_empty()) {
        let now = Instant::now();

        if let Some(ref vp) = vptr
            && now >= next_cursor_tick
            && commits_sent < total_commits
        {
            let ms = u32::try_from(start.elapsed().as_millis()).unwrap_or(u32::MAX);
            vp.motion(ms, cursor_dir * 2.0, 0.0);
            vp.frame();
            cursor_dir = -cursor_dir;
            next_cursor_tick = now + cursor_interval;
        }

        let should_commit = if commits_sent >= total_commits {
            false
        } else {
            match args.mode {
                ProbeMode::Paced | ProbeMode::CursorContention | ProbeMode::FullscreenVrr => {
                    state.frame_ready
                }
                ProbeMode::Sporadic => {
                    now >= next_sporadic_commit && state.pending_feedbacks.is_empty()
                }
            }
        };

        if should_commit {
            let is_measured = commits_sent >= args.warmup;
            let buf = if commits_sent.is_multiple_of(2) {
                &buf_a
            } else {
                &buf_b
            };
            let _fb = presentation.feedback(&surface, &qh, ());
            if args.mode != ProbeMode::Sporadic {
                let _cb = surface.frame(&qh, ());
                state.frame_ready = false;
            }
            surface.attach(Some(buf), 0, 0);
            surface.damage_buffer(0, 0, w, h);

            let commit_ns = clock_now_ns(state.clock_id);
            if is_measured && let Some(cb_ns) = state.last_frame_cb_ns.take() {
                state
                    .frame_cb_to_commit_us
                    .push(commit_ns.saturating_sub(cb_ns) / 1000);
            }
            surface.commit();
            state.pending_feedbacks.push_back(PendingFeedback {
                commit_ns,
                is_measured,
            });
            commits_sent += 1;

            if args.mode == ProbeMode::Sporadic {
                let jitter = next_pseudo_random(&mut rng_seed) % sporadic_span;
                next_sporadic_commit = now + Duration::from_millis(args.sporadic_min_ms + jitter);
            }
        }

        let _ = conn.flush();

        // Compute tight poll timeout until next scheduled virtual pointer tick or sporadic commit.
        let mut timeout_ms = 50_i32;
        if vptr.is_some() && commits_sent < total_commits {
            let rem = next_cursor_tick
                .saturating_duration_since(Instant::now())
                .as_millis();
            timeout_ms = timeout_ms.min(i32::try_from(rem).unwrap_or(50).max(1));
        }
        if args.mode == ProbeMode::Sporadic && commits_sent < total_commits {
            let rem = next_sporadic_commit
                .saturating_duration_since(Instant::now())
                .as_millis();
            timeout_ms = timeout_ms.min(i32::try_from(rem).unwrap_or(50).max(1));
        }

        if let Some(guard) = conn.prepare_read() {
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `pfd` points to a single valid `libc::pollfd`.
            let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if rc > 0 && (pfd.revents & libc::POLLIN) != 0 {
                let _ = guard.read();
            }
        }
        queue
            .dispatch_pending(&mut state)
            .expect("dispatch pending events");
    }

    let refresh_hz = if state.reported_refresh_ns > 0 {
        1_000_000_000.0 / f64::from(state.reported_refresh_ns)
    } else {
        0.0
    };

    let report = ProbeReport {
        mode: args.mode,
        warmup_frames: args.warmup,
        measured_frames: state.measured_done,
        discarded_frames: state.discarded,
        zero_copy_frames: state.zero_copy_frames,
        hw_clock_frames: state.hw_clock_frames,
        reported_refresh_hz: refresh_hz,
        virtual_pointer_active: vptr.is_some(),
        commit_to_present: SummaryStats::from_samples(&state.commit_to_present_us),
        present_interval: SummaryStats::from_samples(&state.present_interval_us),
        frame_cb_to_commit: SummaryStats::from_samples(&state.frame_cb_to_commit_us),
    };

    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).expect("serialize report")
        );
    } else {
        let zc_pct = if report.measured_frames > 0 {
            (report.zero_copy_frames as f64 / report.measured_frames as f64) * 100.0
        } else {
            0.0
        };
        println!(
            "latency_probe mode={:?} frames={} (warmup={} discarded={}) refresh={:.2}Hz zero_copy={:.1}% hw_clock={}/{} vptr={}",
            report.mode,
            report.measured_frames,
            report.warmup_frames,
            report.discarded_frames,
            report.reported_refresh_hz,
            zc_pct,
            report.hw_clock_frames,
            report.measured_frames,
            report.virtual_pointer_active,
        );
        println!(
            "  commit->present   min={:>6}us  p50={:>6}us  p95={:>6}us  p99={:>6}us  max={:>6}us  (n={})",
            report.commit_to_present.min_us,
            report.commit_to_present.p50_us,
            report.commit_to_present.p95_us,
            report.commit_to_present.p99_us,
            report.commit_to_present.max_us,
            report.commit_to_present.samples,
        );
        println!(
            "  present_interval  min={:>6}us  p50={:>6}us  p95={:>6}us  p99={:>6}us  max={:>6}us  (n={})",
            report.present_interval.min_us,
            report.present_interval.p50_us,
            report.present_interval.p95_us,
            report.present_interval.p99_us,
            report.present_interval.max_us,
            report.present_interval.samples,
        );
        if report.frame_cb_to_commit.samples > 0 {
            println!(
                "  frame_cb->commit  min={:>6}us  p50={:>6}us  p95={:>6}us  p99={:>6}us  max={:>6}us  (n={})",
                report.frame_cb_to_commit.min_us,
                report.frame_cb_to_commit.p50_us,
                report.frame_cb_to_commit.p95_us,
                report.frame_cb_to_commit.p99_us,
                report.frame_cb_to_commit.max_us,
                report.frame_cb_to_commit.samples,
            );
        }
    }
}
