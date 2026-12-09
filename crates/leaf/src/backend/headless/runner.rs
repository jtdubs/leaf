//! Standalone display-less (`--backend headless`) compositor runtime.
//!
//! Requires no TTY, `libseat`, DRM master, `WAYLAND_DISPLAY`, `DISPLAY`, or `winit`.
//! Initializes a GPU-backed EGL/GBM render-node (`GlesRenderer` + `GbmAllocator` with
//! `GbmBufferFlags::RENDERING`) for zero-copy DMA-BUF client import and capture
//! (`zwp_linux_dmabuf_v1`, `ext-image-copy-capture-v1`, `wlr-export-dmabuf-v1`,
//! `zwlr_screencopy_manager_v1`), automatically falling back to `llvmpipe` software EGL
//! (SHM capture) when no GPU render node is available or `LEAF_HEADLESS_SOFTWARE=1` is set.

use std::error::Error;
use std::fs::{self, OpenOptions};
use std::os::fd::OwnedFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::{env, mem};

use calloop::EventLoop;
use leaf_config::Config;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::drm::{DrmDeviceFd, DrmNode};
use smithay::backend::egl::context::EGLContext;
use smithay::backend::egl::display::EGLDisplay;
use smithay::backend::egl::EGLDevice;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::{ImportDma, ImportEgl};
use smithay::reexports::wayland_protocols_wlr::export_dmabuf::v1::server::zwlr_export_dmabuf_frame_v1::CancelReason;
use smithay::reexports::wayland_server::{Display, Resource};
use smithay::utils::DeviceFd;
use smithay::wayland::dmabuf::DmabufFeedbackBuilder;
use tracing::{debug, info, warn};

use crate::backend;
use crate::backend::virtual_output::VirtualOutputManager;
use crate::config_reload::ConfigSource;
use crate::handlers::{export_dmabuf, image_capture};
use crate::render;
use crate::render::cursor::CursorThemeCache;
use crate::state::LeafState;

/// Active renderer backend for standalone headless mode.
///
/// Field declaration order in `Gpu` ensures `renderer` and `allocator` drop before `_gbm`
/// so GBM buffers and EGL state release while the underlying `GbmDevice` is still alive.
enum HeadlessRenderer {
    Gpu {
        renderer: GlesRenderer,
        allocator: GbmAllocator<DrmDeviceFd>,
        _gbm: GbmDevice<DrmDeviceFd>,
        render_node: DrmNode,
    },
    Software {
        renderer: GlesRenderer,
    },
}

impl HeadlessRenderer {
    fn renderer_mut(&mut self) -> &mut GlesRenderer {
        match self {
            Self::Gpu { renderer, .. } | Self::Software { renderer } => renderer,
        }
    }

    fn split_mut(
        &mut self,
    ) -> (
        &mut GlesRenderer,
        Option<(&mut GbmAllocator<DrmDeviceFd>, DrmNode)>,
    ) {
        match self {
            Self::Gpu {
                renderer,
                allocator,
                render_node,
                ..
            } => (renderer, Some((allocator, *render_node))),
            Self::Software { renderer } => (renderer, None),
        }
    }

    const fn has_gbm_allocator(&self) -> bool {
        matches!(self, Self::Gpu { .. })
    }
}

/// Run `leaf` in standalone headless mode without a TTY, DRM master, or host windowing system.
///
/// Spawns `initial_virtual_outputs` virtual outputs (`VIRTUAL-1..=N`, `0` allowed) whose mode,
/// scale, and position inherit from any matching `output-virtual "<name>"` KDL block and otherwise
/// default to `1920x1080@60`.
pub fn run_headless(
    config: Config,
    config_source: Option<ConfigSource>,
    initial_virtual_outputs: usize,
) -> Result<(), Box<dyn Error>> {
    let mut event_loop: EventLoop<'static, LeafState> = EventLoop::try_new()?;
    let mut display: Display<LeafState> = Display::new()?;
    backend::set_wayland_default_max_buffer_size(&mut display);
    let display_handle = display.handle();

    let mut state = LeafState::new(display_handle, event_loop.handle(), config)?;
    state.config_source = config_source;

    backend::bind_wayland_and_ipc(&event_loop, &mut display, &mut state)?;

    let mut headless_renderer = init_headless_renderer()?;
    configure_headless_dmabuf(&mut state, &mut headless_renderer);

    for _ in 0..initial_virtual_outputs {
        let snapshot = state
            .create_virtual_output(None, None, None, None)
            .map_err(|err| format!("failed to create initial headless virtual output: {err}"))?;
        info!(
            output = %snapshot.output_name,
            width = snapshot.geometry.width,
            height = snapshot.geometry.height,
            "created initial headless virtual output"
        );
    }

    backend::start_session_services(&mut state);

    let mut cursor_cache = CursorThemeCache::from_config(&state.config.cursor);
    let mut virtual_outputs = VirtualOutputManager::new();
    let start_time = Instant::now();

    while state.running {
        let has_unarmed_virtual_work =
            !virtual_outputs.has_armed_timer() && has_immediate_virtual_work(&state);
        let mut dispatch_timeout = if has_unarmed_virtual_work {
            Some(Duration::ZERO)
        } else {
            None
        };
        if let Some(timer_wait) = render::commit_timer_timeout(&state) {
            dispatch_timeout = Some(match dispatch_timeout {
                Some(cur) => cur.min(timer_wait),
                None => timer_wait,
            });
        }

        event_loop.dispatch(dispatch_timeout, &mut state)?;
        display.dispatch_clients(&mut state)?;

        if render::commit_timer_timeout(&state) == Some(Duration::ZERO) {
            let now = state.clock.now().into();
            render::signal_expired_commit_timers(&mut state, now);
        }

        if state.output_config_dirty {
            state.output_config_dirty = false;
            state.reconcile_virtual_outputs();
        }

        state.flush_ipc_events();

        if state.cursor_config_dirty {
            state.cursor_config_dirty = false;
            cursor_cache = CursorThemeCache::from_config(&state.config.cursor);
        }

        if !state.pending_dmabuf_imports.is_empty() {
            let pending = mem::take(&mut state.pending_dmabuf_imports);
            let renderer = headless_renderer.renderer_mut();
            for (dmabuf, notifier) in pending {
                match renderer.import_dmabuf(&dmabuf, None) {
                    Ok(_) => {
                        let _ = notifier.successful::<LeafState>();
                    }
                    Err(err) => {
                        warn!("EGL dmabuf import failed: {err}");
                        notifier.failed();
                    }
                }
            }
        }

        let elapsed = start_time.elapsed();
        let (renderer, dmabuf_export) = headless_renderer.split_mut();
        virtual_outputs.tick(
            &mut state,
            renderer,
            &mut cursor_cache,
            dmabuf_export,
            &event_loop.handle(),
            Instant::now(),
            elapsed,
        );

        let active_virtual_ids = state.active_virtual_monitor_ids();
        if state
            .image_capture_manager_state
            .has_pending_non_output_frames(&active_virtual_ids)
        {
            image_capture::process_pending_toplevel_and_inactive_output_captures(
                &mut state,
                headless_renderer.renderer_mut(),
                &mut cursor_cache,
                &active_virtual_ids,
                elapsed,
            );
        }

        if !state.pending_export_dmabufs.is_empty() && !headless_renderer.has_gbm_allocator() {
            let reason = if state.is_session_locked() {
                CancelReason::Temporary
            } else {
                CancelReason::Permanent
            };
            export_dmabuf::cancel_all_pending(&mut state, reason);
        }

        display.flush_clients()?;
    }

    Ok(())
}

/// Returns `true` if any active virtual output has immediate pending render/capture work,
/// or if any toplevel / inactive-output `ext-image-copy-capture-v1` frame is queued.
fn has_immediate_virtual_work(state: &LeafState) -> bool {
    let active_ids = state.active_virtual_monitor_ids();
    if state
        .image_capture_manager_state
        .has_pending_non_output_frames(&active_ids)
    {
        return true;
    }
    for mid in active_ids {
        let has_redraw = state.redraw_requested.contains(&mid);
        if has_redraw {
            return true;
        }
        if state
            .pending_screencopies
            .iter()
            .any(|req| req.frame.is_alive() && req.monitor_id == mid && !req.with_damage)
        {
            return true;
        }
        if state
            .image_capture_manager_state
            .has_pending_frames_for_output(mid)
        {
            return true;
        }
        if state
            .pending_export_dmabufs
            .iter()
            .any(|req| req.frame.is_alive() && req.monitor_id == mid)
        {
            return true;
        }
    }
    false
}

/// Returns `true` when `LEAF_HEADLESS_SOFTWARE` explicitly requests the `llvmpipe` fallback.
fn force_software_renderer() -> bool {
    env::var("LEAF_HEADLESS_SOFTWARE")
        .ok()
        .is_some_and(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false"))
}

/// Initialize the headless renderer: GPU-backed EGL/GBM render-node path first, automatically
/// falling back to `llvmpipe` software EGL when no GPU render node is available or
/// `LEAF_HEADLESS_SOFTWARE=1` is set.
fn init_headless_renderer() -> Result<HeadlessRenderer, Box<dyn Error>> {
    if force_software_renderer() {
        info!("LEAF_HEADLESS_SOFTWARE is set; using software EGL (llvmpipe) headless renderer");
        return init_software_renderer();
    }

    let candidates = discover_render_nodes(Path::new("/dev/dri"));
    let mut gpu_errors = Vec::new();
    for path in candidates {
        match try_init_gpu_render_node(&path) {
            Ok(renderer) => return Ok(renderer),
            Err(err) => {
                debug!("skipping render node {}: {err}", path.display());
                gpu_errors.push(format!("{}: {err}", path.display()));
            }
        }
    }

    if gpu_errors.is_empty() {
        info!("no /dev/dri/renderD* nodes found; falling back to software EGL (llvmpipe)");
    } else {
        warn!(
            "failed to initialize GPU render node ({}); falling back to software EGL (llvmpipe)",
            gpu_errors.join("; ")
        );
    }

    init_software_renderer()
}

/// Discover candidate DRM render nodes under `dri_dir`, preferring `renderD128` first followed by
/// any remaining `renderD*` nodes in lexicographical order.
fn discover_render_nodes(dri_dir: &Path) -> Vec<PathBuf> {
    let mut nodes: Vec<PathBuf> = match fs::read_dir(dri_dir) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|path| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| name.starts_with("renderD"))
            })
            .collect(),
        Err(_) => return Vec::new(),
    };
    nodes.sort();
    if let Some(pos) = nodes
        .iter()
        .position(|p| p.file_name().and_then(|n| n.to_str()) == Some("renderD128"))
    {
        let preferred = nodes.remove(pos);
        nodes.insert(0, preferred);
    }
    nodes
}

/// Attempt to open a DRM render node and initialize a hardware-backed GBM + EGL `GlesRenderer`.
fn try_init_gpu_render_node(path: &Path) -> Result<HeadlessRenderer, Box<dyn Error>> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    let fallback_node = DrmNode::from_path(path)?;
    let device_fd = DeviceFd::from(OwnedFd::from(file));
    let drm_fd = DrmDeviceFd::new(device_fd);
    let gbm = GbmDevice::new(drm_fd)?;

    // SAFETY: `gbm` is a valid open `GbmDevice` whose lifetime exceeds EGL initialization
    // and is kept alive inside `HeadlessRenderer::Gpu` until after `renderer` and `allocator` drop.
    let egl_display = unsafe { EGLDisplay::new(gbm.clone())? };
    let egl_device = EGLDevice::device_for_display(&egl_display)?;
    if egl_device.is_software() {
        return Err("render node resolved to software EGL device".into());
    }
    let render_node = egl_device
        .try_get_render_node()
        .ok()
        .flatten()
        .unwrap_or(fallback_node);

    let egl_context = EGLContext::new(&egl_display)?;
    // SAFETY: `egl_context` is freshly created on `egl_display` and not current on another thread.
    let renderer = unsafe { GlesRenderer::new(egl_context)? };
    let allocator = GbmAllocator::new(gbm.clone(), GbmBufferFlags::RENDERING);

    info!(
        path = %path.display(),
        %render_node,
        "initialized GPU-backed EGL/GBM headless renderer"
    );

    Ok(HeadlessRenderer::Gpu {
        renderer,
        allocator,
        _gbm: gbm,
        render_node,
    })
}

/// Initialize a software EGL (`llvmpipe`) `GlesRenderer` via `EGLDevice::enumerate()`.
fn init_software_renderer() -> Result<HeadlessRenderer, Box<dyn Error>> {
    let mut devices: Vec<EGLDevice> = EGLDevice::enumerate()?.collect();
    devices.sort_by_key(|d| !d.is_software());

    let mut errors = Vec::new();
    for device in devices {
        // SAFETY: `device` is an enumerated `EGLDevice` handle valid for EGL display creation.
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
        // SAFETY: `context` is freshly created on `display` and not current on another thread.
        match unsafe { GlesRenderer::new(context) } {
            Ok(renderer) => {
                info!("initialized software EGL (llvmpipe) headless renderer");
                return Ok(HeadlessRenderer::Software { renderer });
            }
            Err(err) => errors.push(format!("GlesRenderer::new: {err}")),
        }
    }

    Err(format!(
        "failed to initialize headless EGL renderer on any device: {}",
        errors.join("; ")
    )
    .into())
}

/// Advertise `zwp_linux_dmabuf_v1` feedback and `ext-image-copy-capture-v1` DMA-BUF constraints
/// when running on a GPU-backed render node; leave SHM-only in software fallback mode.
fn configure_headless_dmabuf(state: &mut LeafState, headless_renderer: &mut HeadlessRenderer) {
    let HeadlessRenderer::Gpu {
        renderer,
        render_node,
        ..
    } = headless_renderer
    else {
        state
            .image_capture_manager_state
            .set_dmabuf_constraints(None);
        return;
    };

    match renderer.bind_wl_display(&state.display_handle) {
        Ok(()) => info!("bound EGL wl_display for hardware-accelerated headless clients"),
        Err(err) => debug!("EGL wl_display binding unavailable (non-fatal): {err}"),
    }

    let dmabuf_formats = renderer.dmabuf_formats();
    match DmabufFeedbackBuilder::new(render_node.dev_id(), dmabuf_formats.iter().copied()).build() {
        Ok(feedback) => {
            state.init_dmabuf_global_with_feedback(&feedback);
            info!("advertised zwp_linux_dmabuf_v1 with DmabufFeedback (render={render_node})");
        }
        Err(err) => {
            warn!("failed to build DmabufFeedback ({err}); falling back to v3 zwp_linux_dmabuf_v1");
            state.init_dmabuf_global(dmabuf_formats);
        }
    }

    let capture_constraints = image_capture::build_dmabuf_constraints(
        *render_node,
        renderer.egl_context().dmabuf_render_formats().iter(),
    );
    state
        .image_capture_manager_state
        .set_dmabuf_constraints(capture_constraints);
    image_capture::refresh_all_session_constraints(state);
}

#[cfg(test)]
mod tests {
    use std::process;

    use super::*;

    #[test]
    fn discover_render_nodes_prefers_render_d128() {
        let dir = env::temp_dir().join(format!("leaf-headless-render-nodes-{}", process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dri dir");
        fs::write(dir.join("card0"), b"").unwrap();
        fs::write(dir.join("renderD129"), b"").unwrap();
        fs::write(dir.join("renderD128"), b"").unwrap();
        fs::write(dir.join("renderD130"), b"").unwrap();

        let nodes = discover_render_nodes(&dir);
        let names: Vec<&str> = nodes
            .iter()
            .filter_map(|p| p.file_name().and_then(|n| n.to_str()))
            .collect();
        assert_eq!(names, vec!["renderD128", "renderD129", "renderD130"]);

        let _ = fs::remove_dir_all(&dir);
    }
}
