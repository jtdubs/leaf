//! `zwlr_screencopy_manager_v1` (`grim`, `slurp`, `farge`, `xdg-desktop-portal-wlr`)
//! protocol handler and `GlesRenderer` offscreen readback.

use std::collections::HashMap;
use std::slice;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use leaf_core::MonitorId;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::{GlesRenderbuffer, GlesRenderer};
use smithay::backend::renderer::{Bind, Color32F, ExportMem, Offscreen};
use smithay::output::Output;
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::zwlr_screencopy_frame_v1::{
    self, Flags as ScreencopyFlags, ZwlrScreencopyFrameV1,
};
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::zwlr_screencopy_manager_v1::{
    self, ZwlrScreencopyManagerV1,
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_shm;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::utils::{Buffer, Physical, Point, Rectangle, Scale, Size, Transform};
use smithay::wayland::shm;
use tracing::warn;

use crate::render;
use crate::render::cursor::CursorThemeCache;
use crate::render::geometry::sanitize_scale;
use crate::state::{ClientState, LeafState};

const SCREENCOPY_MANAGER_VERSION: u32 = 3;
const SCREENCOPY_CACHE_TTL: Duration = Duration::from_secs(5);

#[derive(Debug)]
struct CachedScreencopyTarget {
    size: Size<i32, Physical>,
    scale_bits: u64,
    transform: Transform,
    renderbuffer: GlesRenderbuffer,
    damage_tracker: OutputDamageTracker,
    last_clear_color: Option<Color32F>,
    last_used: Instant,
}

/// Registered `zwlr_screencopy_manager_v1` Wayland global state.
#[derive(Debug)]
pub struct ScreencopyManagerState {
    global: GlobalId,
    cache: HashMap<(MonitorId, bool), CachedScreencopyTarget>,
}

impl ScreencopyManagerState {
    /// Register the `zwlr_screencopy_manager_v1` global on `display`.
    #[must_use]
    pub fn new(display: &DisplayHandle) -> Self {
        let global = display
            .create_global::<LeafState, ZwlrScreencopyManagerV1, _>(SCREENCOPY_MANAGER_VERSION, ());
        Self {
            global,
            cache: HashMap::new(),
        }
    }

    #[must_use]
    pub fn global(&self) -> GlobalId {
        self.global.clone()
    }

    /// Number of currently cached offscreen screencopy renderbuffers.
    #[must_use]
    pub fn cached_target_count(&self) -> usize {
        self.cache.len()
    }

    /// Returns `true` if a cached offscreen renderbuffer exists for `(monitor_id, overlay_cursor)`.
    #[must_use]
    pub fn has_cached_target(&self, monitor_id: MonitorId, overlay_cursor: bool) -> bool {
        self.cache.contains_key(&(monitor_id, overlay_cursor))
    }

    /// Evict all cached offscreen screencopy renderbuffers (e.g. on session lock).
    pub fn clear_cache(&mut self) {
        self.cache.clear();
    }

    /// Returns `true` when no screencopy renderbuffers are cached.
    #[must_use]
    pub fn is_cache_empty(&self) -> bool {
        self.cache.is_empty()
    }

    /// Evict cached screencopy renderbuffers older than [`SCREENCOPY_CACHE_TTL`].
    ///
    /// Fast-paths to O(1) when the cache is empty so idle sessions pay zero overhead.
    pub fn evict_stale(&mut self, now: Instant) {
        if self.cache.is_empty() {
            return;
        }
        self.cache.retain(|_, entry| {
            now.saturating_duration_since(entry.last_used) <= SCREENCOPY_CACHE_TTL
        });
    }
}

#[derive(Debug, Clone, Copy)]
struct FrameCaptureSpec {
    monitor_id: MonitorId,
    phys_rect: Rectangle<i32, Physical>,
    overlay_cursor: bool,
}

/// Per-frame user data attached to each `zwlr_screencopy_frame_v1` resource.
#[derive(Debug)]
pub struct ScreencopyFrameData {
    spec: Option<FrameCaptureSpec>,
    used: AtomicBool,
}

/// A validated screencopy frame queued for GPU readback on the next render pass.
#[derive(Debug)]
pub struct PendingScreencopy {
    pub frame: ZwlrScreencopyFrameV1,
    pub buffer: WlBuffer,
    pub monitor_id: MonitorId,
    pub phys_rect: Rectangle<i32, Physical>,
    pub overlay_cursor: bool,
    pub with_damage: bool,
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, ()> for LeafState {
    fn can_view(client: Client, _global_data: &()) -> bool {
        !ClientState::is_client_sandboxed(&client)
    }

    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, ()> for LeafState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrScreencopyManagerV1,
        request: zwlr_screencopy_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_screencopy_manager_v1::Request::CaptureOutput {
                frame,
                overlay_cursor,
                output,
            } => {
                init_capture_frame(state, data_init, frame, overlay_cursor != 0, &output, None);
            }
            zwlr_screencopy_manager_v1::Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x,
                y,
                width,
                height,
            } => {
                init_capture_frame(
                    state,
                    data_init,
                    frame,
                    overlay_cursor != 0,
                    &output,
                    Some((x, y, width, height)),
                );
            }
            zwlr_screencopy_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

fn init_capture_frame(
    state: &LeafState,
    data_init: &mut DataInit<'_, LeafState>,
    frame_new: New<ZwlrScreencopyFrameV1>,
    overlay_cursor: bool,
    wl_output: &WlOutput,
    logical_region: Option<(i32, i32, i32, i32)>,
) {
    let spec = resolve_capture_spec(state, wl_output, overlay_cursor, logical_region);
    let frame = data_init.init(
        frame_new,
        ScreencopyFrameData {
            spec,
            used: AtomicBool::new(false),
        },
    );

    let Some(spec) = spec else {
        frame.failed();
        return;
    };

    let width = spec.phys_rect.size.w as u32;
    let height = spec.phys_rect.size.h as u32;
    let stride = width.saturating_mul(4);

    if frame.version() >= 3 {
        frame.buffer(wl_shm::Format::Xbgr8888, width, height, stride);
        frame.buffer(wl_shm::Format::Abgr8888, width, height, stride);
        frame.buffer(wl_shm::Format::Argb8888, width, height, stride);
        frame.buffer_done();
    } else {
        frame.buffer(wl_shm::Format::Argb8888, width, height, stride);
    }
}

fn resolve_capture_spec(
    state: &LeafState,
    wl_output: &WlOutput,
    overlay_cursor: bool,
    logical_region: Option<(i32, i32, i32, i32)>,
) -> Option<FrameCaptureSpec> {
    let target_output = Output::from_resource(wl_output)?;
    let (&monitor_id, output) = state
        .outputs
        .iter()
        .find(|(_, out)| **out == target_output)?;
    let mode = output.current_mode()?;
    let mode_size = mode.size;
    let transform = output.current_transform();
    let oriented_phys_size = transform.transform_size(mode_size);
    if mode_size.w <= 0
        || mode_size.h <= 0
        || oriented_phys_size.w <= 0
        || oriented_phys_size.h <= 0
    {
        return None;
    }

    let phys_rect = match logical_region {
        None => Rectangle::from_size(mode_size),
        Some((x, y, width, height)) => {
            if width <= 0 || height <= 0 {
                return None;
            }
            let scale = sanitize_scale(output.current_scale().fractional_scale());
            let x0 = (f64::from(x) * scale).round() as i32;
            let y0 = (f64::from(y) * scale).round() as i32;
            let x1 = (f64::from(x.saturating_add(width)) * scale).round() as i32;
            let y1 = (f64::from(y.saturating_add(height)) * scale).round() as i32;

            let clipped_x0 = x0.clamp(0, oriented_phys_size.w);
            let clipped_y0 = y0.clamp(0, oriented_phys_size.h);
            let clipped_x1 = x1.clamp(0, oriented_phys_size.w);
            let clipped_y1 = y1.clamp(0, oriented_phys_size.h);

            let clipped_w = clipped_x1 - clipped_x0;
            let clipped_h = clipped_y1 - clipped_y0;
            if clipped_w <= 0 || clipped_h <= 0 {
                return None;
            }
            let oriented_rect = Rectangle::new(
                Point::from((clipped_x0, clipped_y0)),
                Size::from((clipped_w, clipped_h)),
            );
            transform
                .invert()
                .transform_rect_in(oriented_rect, &oriented_phys_size)
        }
    };

    Some(FrameCaptureSpec {
        monitor_id,
        phys_rect,
        overlay_cursor,
    })
}

impl Dispatch<ZwlrScreencopyFrameV1, ScreencopyFrameData> for LeafState {
    fn request(
        state: &mut Self,
        _client: &Client,
        frame: &ZwlrScreencopyFrameV1,
        request: zwlr_screencopy_frame_v1::Request,
        data: &ScreencopyFrameData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let (buffer, with_damage) = match request {
            zwlr_screencopy_frame_v1::Request::Copy { buffer } => (buffer, false),
            zwlr_screencopy_frame_v1::Request::CopyWithDamage { buffer } => (buffer, true),
            zwlr_screencopy_frame_v1::Request::Destroy => {
                state
                    .pending_screencopies
                    .retain(|pending| pending.frame != *frame);
                return;
            }
            _ => return,
        };

        if data.used.swap(true, Ordering::SeqCst) {
            frame.post_error(
                zwlr_screencopy_frame_v1::Error::AlreadyUsed,
                "zwlr_screencopy_frame_v1 has already been used",
            );
            return;
        }

        let Some(spec) = data.spec else {
            return;
        };

        let expected_w = spec.phys_rect.size.w;
        let expected_h = spec.phys_rect.size.h;
        let expected_stride = expected_w.saturating_mul(4);

        let buffer_valid = shm::with_buffer_contents(&buffer, |_, len, buf_data| {
            let format_ok = matches!(
                buf_data.format,
                wl_shm::Format::Xbgr8888
                    | wl_shm::Format::Abgr8888
                    | wl_shm::Format::Argb8888
                    | wl_shm::Format::Xrgb8888
            );
            let dims_ok = buf_data.width == expected_w
                && buf_data.height == expected_h
                && buf_data.stride == expected_stride;
            let bounds_ok = buf_data.offset >= 0
                && (buf_data.offset as usize)
                    .checked_add(
                        (buf_data.stride as usize).saturating_mul(buf_data.height as usize),
                    )
                    .is_some_and(|end| end <= len);
            format_ok && dims_ok && bounds_ok
        })
        .unwrap_or(false);

        if !buffer_valid {
            frame.post_error(
                zwlr_screencopy_frame_v1::Error::InvalidBuffer,
                "invalid wl_shm buffer dimensions, stride, or format for screencopy",
            );
            return;
        }

        state.pending_screencopies.push(PendingScreencopy {
            frame: frame.clone(),
            buffer,
            monitor_id: spec.monitor_id,
            phys_rect: spec.phys_rect,
            overlay_cursor: spec.overlay_cursor,
            with_damage,
        });
        if !with_damage {
            state.redraw_requested.insert(spec.monitor_id);
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwlrScreencopyFrameV1,
        _data: &ScreencopyFrameData,
    ) {
        state
            .pending_screencopies
            .retain(|pending| pending.frame != *resource);
    }
}

/// Drain and fail all queued `zwlr_screencopy_frame_v1` requests for `monitor_id` and evict
/// any cached offscreen renderbuffers for that monitor.
pub fn fail_pending_screencopies(state: &mut LeafState, monitor_id: MonitorId) {
    state
        .screencopy_manager_state
        .cache
        .retain(|&(mid, _), _| mid != monitor_id);
    let mut remaining = Vec::new();
    for pending in state.pending_screencopies.drain(..) {
        if pending.monitor_id == monitor_id {
            if pending.frame.is_alive() {
                pending.frame.failed();
            }
        } else {
            remaining.push(pending);
        }
    }
    state.pending_screencopies = remaining;
}

/// Service queued `zwlr_screencopy_frame_v1` requests for `monitor_id` using `renderer`.
///
/// Requests queued via `copy_with_damage` remain pending until `damaged` is `true` (an actual
/// damaged frame was rendered on `monitor_id`), preventing busy-loop redraws on idle outputs.
///
/// Strictly honors `SessionLockState`: when the session is locked (whether actively locked with a
/// live lock surface or in `LockedClientDied`), only solid opaque black is captured — desktop
/// windows, lock surfaces, and cursor overlays are never exposed via screencopy.
pub fn process_pending_screencopies(
    state: &mut LeafState,
    renderer: &mut GlesRenderer,
    cursor_cache: &mut CursorThemeCache,
    monitor_id: MonitorId,
    timestamp: Duration,
    damaged: bool,
) {
    state.screencopy_manager_state.evict_stale(Instant::now());

    let mut matching = Vec::new();
    let mut remaining = Vec::new();
    for pending in state.pending_screencopies.drain(..) {
        if pending.monitor_id == monitor_id {
            if !pending.frame.is_alive() {
                continue;
            }
            if pending.with_damage && !damaged {
                remaining.push(pending);
            } else {
                matching.push(pending);
            }
        } else {
            remaining.push(pending);
        }
    }
    state.pending_screencopies = remaining;

    if matching.is_empty() {
        return;
    }

    let Some(output) = state.outputs.get(&monitor_id) else {
        for req in matching {
            req.frame.failed();
        }
        return;
    };

    let Some(mode) = output.current_mode() else {
        for req in matching {
            req.frame.failed();
        }
        return;
    };

    let phys_size = mode.size;
    let output_transform = output.current_transform();
    let scale = sanitize_scale(output.current_scale().fractional_scale());
    let clear_color = if state.is_session_locked() {
        Color32F::new(0.0, 0.0, 0.0, 1.0)
    } else {
        let layout = state.cached_layout(monitor_id);
        render::output_clear_color(
            &state.config.general,
            layout.as_deref().is_some_and(|l| l.fullscreen.is_some()),
        )
    };

    let mut without_cursor = Vec::new();
    let mut with_cursor = Vec::new();
    for req in matching {
        if req.overlay_cursor {
            with_cursor.push(req);
        } else {
            without_cursor.push(req);
        }
    }

    if !without_cursor.is_empty() {
        render_and_fulfill_group(
            state,
            renderer,
            cursor_cache,
            monitor_id,
            phys_size,
            output_transform,
            scale,
            clear_color,
            false,
            timestamp,
            without_cursor,
        );
    }

    if !with_cursor.is_empty() {
        render_and_fulfill_group(
            state,
            renderer,
            cursor_cache,
            monitor_id,
            phys_size,
            output_transform,
            scale,
            clear_color,
            true,
            timestamp,
            with_cursor,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn render_and_fulfill_group(
    state: &mut LeafState,
    renderer: &mut GlesRenderer,
    cursor_cache: &mut CursorThemeCache,
    monitor_id: MonitorId,
    phys_size: Size<i32, Physical>,
    output_transform: Transform,
    scale: f64,
    clear_color: Color32F,
    overlay_cursor: bool,
    timestamp: Duration,
    requests: Vec<PendingScreencopy>,
) {
    let elements = if state.is_session_locked() {
        // Privacy invariant: while session-locked (active lock surface or `LockedClientDied`),
        // render solid opaque black only — never expose desktop windows, lock surfaces, or cursor.
        Vec::new()
    } else {
        let layout = state.cached_layout(monitor_id);
        if overlay_cursor {
            render::assemble_output_elements_with_cursor(
                renderer,
                state,
                monitor_id,
                layout.as_deref(),
                cursor_cache,
            )
        } else {
            render::assemble_output_elements(renderer, state, monitor_id, layout.as_deref())
        }
    };

    let cache_key = (monitor_id, overlay_cursor);
    let scale_bits = scale.to_bits();
    let buf_size: Size<i32, Buffer> = Size::from((phys_size.w, phys_size.h));

    let cached = state
        .screencopy_manager_state
        .cache
        .remove(&cache_key)
        .filter(|entry| {
            entry.size == phys_size
                && entry.scale_bits == scale_bits
                && entry.transform == output_transform
        });

    let (mut target, mut age) = match cached {
        Some(entry) => {
            let age = usize::from(entry.last_clear_color == Some(clear_color));
            (entry, age)
        }
        None => {
            let renderbuffer: GlesRenderbuffer =
                match renderer.create_buffer(Fourcc::Abgr8888, buf_size) {
                    Ok(rb) => rb,
                    Err(err) => {
                        warn!("screencopy create_buffer failed: {err}");
                        for req in requests {
                            req.frame.failed();
                        }
                        return;
                    }
                };
            let damage_tracker =
                OutputDamageTracker::new(phys_size, Scale::from(scale), output_transform);
            (
                CachedScreencopyTarget {
                    size: phys_size,
                    scale_bits,
                    transform: output_transform,
                    renderbuffer,
                    damage_tracker,
                    last_clear_color: None,
                    last_used: Instant::now(),
                },
                0usize,
            )
        }
    };

    let bind_ok = loop {
        let bind_err = match renderer.bind(&mut target.renderbuffer) {
            Ok(mut fb) => {
                if let Err(err) = target.damage_tracker.render_output(
                    renderer,
                    &mut fb,
                    age,
                    &elements,
                    clear_color,
                ) {
                    warn!("screencopy render_output failed: {err}");
                    for req in requests {
                        req.frame.failed();
                    }
                    return;
                }
                target.last_clear_color = Some(clear_color);

                let secs = timestamp.as_secs();
                let tv_sec_hi = (secs >> 32) as u32;
                let tv_sec_lo = (secs & 0xffff_ffff) as u32;
                let tv_nsec = timestamp.subsec_nanos();

                let phys_bounds = Rectangle::from_size(phys_size);
                for req in requests {
                    if req.phys_rect.loc.x < 0
                        || req.phys_rect.loc.y < 0
                        || req.phys_rect.size.w <= 0
                        || req.phys_rect.size.h <= 0
                        || req.phys_rect.loc.x.saturating_add(req.phys_rect.size.w)
                            > phys_bounds.size.w
                        || req.phys_rect.loc.y.saturating_add(req.phys_rect.size.h)
                            > phys_bounds.size.h
                    {
                        warn!("screencopy region out of current output bounds; failing frame");
                        req.frame.failed();
                        continue;
                    }
                    let region: Rectangle<i32, Buffer> = Rectangle::new(
                        Point::from((req.phys_rect.loc.x, req.phys_rect.loc.y)),
                        Size::from((req.phys_rect.size.w, req.phys_rect.size.h)),
                    );
                    let mapping = match renderer.copy_framebuffer(&fb, region, Fourcc::Abgr8888) {
                        Ok(m) => m,
                        Err(err) => {
                            warn!("screencopy copy_framebuffer failed: {err}");
                            req.frame.failed();
                            continue;
                        }
                    };
                    let rgba_bytes = match renderer.map_texture(&mapping) {
                        Ok(bytes) => bytes,
                        Err(err) => {
                            warn!("screencopy map_texture failed: {err}");
                            req.frame.failed();
                            continue;
                        }
                    };

                    let write_ok = write_rgba_to_shm_buffer(&req.buffer, rgba_bytes);

                    if !write_ok {
                        warn!("screencopy failed to write pixels into client wl_shm buffer");
                        req.frame.failed();
                        continue;
                    }

                    req.frame.flags(ScreencopyFlags::empty());
                    if req.with_damage && req.frame.version() >= 2 {
                        req.frame.damage(
                            0,
                            0,
                            req.phys_rect.size.w as u32,
                            req.phys_rect.size.h as u32,
                        );
                    }
                    req.frame.ready(tv_sec_hi, tv_sec_lo, tv_nsec);
                }
                break true;
            }
            Err(err) => err,
        };

        if age > 0 {
            warn!("screencopy bind of cached renderbuffer failed ({bind_err}); recreating");
            let renderbuffer: GlesRenderbuffer =
                match renderer.create_buffer(Fourcc::Abgr8888, buf_size) {
                    Ok(rb) => rb,
                    Err(err) => {
                        warn!("screencopy create_buffer retry failed: {err}");
                        for req in requests {
                            req.frame.failed();
                        }
                        return;
                    }
                };
            target.renderbuffer = renderbuffer;
            target.damage_tracker =
                OutputDamageTracker::new(phys_size, Scale::from(scale), output_transform);
            target.last_clear_color = None;
            age = 0;
        } else {
            warn!("screencopy bind failed: {bind_err}");
            for req in requests {
                req.frame.failed();
            }
            return;
        }
    };

    if bind_ok {
        target.last_used = Instant::now();
        state
            .screencopy_manager_state
            .cache
            .insert(cache_key, target);
    }
}

/// Copy packed `GL_RGBA` (`Fourcc::Abgr8888`, tightly packed `width * 4` bytes per row) pixels into
/// a client `wl_shm` buffer, swizzling to BGRA when the target format is `Argb8888`/`Xrgb8888`.
pub(crate) fn write_rgba_to_shm_buffer(buffer: &WlBuffer, rgba_bytes: &[u8]) -> bool {
    shm::with_buffer_contents_mut(buffer, |ptr, len, buf_data| {
        let Ok(offset) = usize::try_from(buf_data.offset) else {
            return false;
        };
        let Ok(width) = usize::try_from(buf_data.width) else {
            return false;
        };
        let Ok(height) = usize::try_from(buf_data.height) else {
            return false;
        };
        let Ok(stride) = usize::try_from(buf_data.stride) else {
            return false;
        };
        let Some(row_bytes) = width.checked_mul(4) else {
            return false;
        };
        let Some(dst_len) = stride.checked_mul(height) else {
            return false;
        };
        let Some(dst_end) = offset.checked_add(dst_len) else {
            return false;
        };
        let Some(src_len) = row_bytes.checked_mul(height) else {
            return false;
        };
        if row_bytes > stride || dst_end > len || rgba_bytes.len() != src_len {
            return false;
        }
        // SAFETY: `with_buffer_contents_mut` guarantees `ptr` is valid for `len` bytes
        // and exclusively accessible for the duration of this closure; `offset + dst_len <= len`
        // was checked with overflow-safe arithmetic above.
        let dst = unsafe { slice::from_raw_parts_mut(ptr.add(offset), dst_len) };
        match buf_data.format {
            wl_shm::Format::Abgr8888 | wl_shm::Format::Xbgr8888 => {
                // Zero-swizzle copy: GL_RGBA (Abgr8888) matches little-endian RGBA directly.
                if row_bytes == stride {
                    dst[..src_len].copy_from_slice(&rgba_bytes[..src_len]);
                } else {
                    for row in 0..height {
                        let src_row = &rgba_bytes[row * row_bytes..(row + 1) * row_bytes];
                        let dst_row = &mut dst[row * stride..row * stride + row_bytes];
                        dst_row.copy_from_slice(src_row);
                    }
                }
            }
            wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888 => {
                let force_opaque = buf_data.format == wl_shm::Format::Xrgb8888;
                for row in 0..height {
                    let src_row = &rgba_bytes[row * row_bytes..(row + 1) * row_bytes];
                    let dst_row = &mut dst[row * stride..row * stride + row_bytes];
                    for (src_px, dst_px) in src_row
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                    {
                        // GL_RGBA (Abgr8888) -> wl_shm Argb8888/Xrgb8888 (little-endian BGRA).
                        dst_px[0] = src_px[2];
                        dst_px[1] = src_px[1];
                        dst_px[2] = src_px[0];
                        dst_px[3] = if force_opaque { 0xff } else { src_px[3] };
                    }
                }
            }
            _ => return false,
        }
        true
    })
    .unwrap_or(false)
}
