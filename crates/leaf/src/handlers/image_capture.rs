//! `ext_image_capture_source_v1` & `ext_image_copy_capture_v1` zero-copy GPU and SHM capture
//! handlers for outputs and foreign toplevels.
//!
//! Security & lifecycle invariants:
//! - All capture globals (`ext_output_image_capture_source_manager_v1`,
//!   `ext_foreign_toplevel_image_capture_source_manager_v1`, `ext_image_copy_capture_manager_v1`)
//!   are hidden from `wp_security_context_v1` sandboxed clients via
//!   `!ClientState::is_client_sandboxed(client)`.
//! - While `SessionLockState != Unlocked`, desktop and toplevel pixels are never exported:
//!   pending frames are immediately failed on lock and new frame requests are rejected until
//!   the session is unlocked.
//! - Removing an output or unmapping a window stops all active capture sessions targeting it
//!   (sending `ext_image_copy_capture_session_v1.stopped` and failing any active frame).

use std::collections::HashMap;
use std::time::Duration;

use leaf_core::{MonitorId, WindowId};
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::{Buffer as AllocBuffer, Format, Fourcc, Modifier};
use smithay::backend::drm::DrmNode;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::{GlesRenderbuffer, GlesRenderer};
use smithay::backend::renderer::{Bind, BufferType, Color32F, ExportMem, Offscreen, buffer_type};
use smithay::desktop::utils as desktop_utils;
use smithay::output::Output;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_shm;
use smithay::utils::{
    Buffer as BufferCoords, IsAlive, Physical, Point, Rectangle, Scale, Size, Transform,
};
use smithay::wayland::compositor;
use smithay::wayland::dmabuf::get_dmabuf;
use smithay::wayland::foreign_toplevel_list::ForeignToplevelHandle;
use smithay::wayland::image_capture_source::{
    ImageCaptureSource, ImageCaptureSourceHandler, OutputCaptureSourceHandler,
    OutputCaptureSourceState, ToplevelCaptureSourceHandler, ToplevelCaptureSourceState,
};
use smithay::wayland::image_copy_capture::{
    BufferConstraints, CaptureFailureReason, DmabufConstraints, Frame, FrameRef,
    ImageCopyCaptureHandler, ImageCopyCaptureState, Session, SessionRef,
};
use smithay::wayland::shell::xdg::SurfaceCachedState;
use smithay::wayland::shm;
use tracing::{debug, warn};

use crate::handlers::screencopy;
use crate::render;
use crate::render::cursor::CursorThemeCache;
use crate::render::geometry::sanitize_scale;
use crate::state::{LeafState, ManagedWindow};

const SUPPORTED_SHM_FORMATS: &[wl_shm::Format] = &[
    wl_shm::Format::Xbgr8888,
    wl_shm::Format::Abgr8888,
    wl_shm::Format::Argb8888,
    wl_shm::Format::Xrgb8888,
];

const SUPPORTED_DMABUF_FOURCCS: &[Fourcc] = &[
    Fourcc::Abgr8888,
    Fourcc::Xbgr8888,
    Fourcc::Argb8888,
    Fourcc::Xrgb8888,
];

/// Identifies the compositor object referenced by an [`ImageCaptureSource`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureSourceKind {
    Output(MonitorId),
    Toplevel(WindowId),
}

/// A validated `ext_image_copy_capture_frame_v1` queued for rendering on the next render pass.
#[derive(Debug)]
pub struct PendingImageCopyFrame {
    pub session: SessionRef,
    pub frame: Frame,
    pub source: CaptureSourceKind,
}

/// Persistent per-session damage tracking state for `ext_image_copy_capture_v1`.
#[derive(Debug, Default)]
struct SessionCaptureState {
    tracker: Option<OutputDamageTracker>,
    phys_size: Size<i32, Physical>,
    scale_bits: u64,
    transform: Transform,
    last_clear_color: Option<Color32F>,
    has_captured: bool,
    last_buffer_id: Option<ObjectId>,
    shm_renderbuffer: Option<(Size<i32, BufferCoords>, GlesRenderbuffer)>,
}

impl SessionCaptureState {
    fn reset(&mut self) {
        self.tracker = None;
        self.last_clear_color = None;
        self.has_captured = false;
        self.last_buffer_id = None;
        self.shm_renderbuffer = None;
    }

    const fn has_tracker(&self) -> bool {
        self.tracker.is_some()
    }

    /// Ensure the session's [`OutputDamageTracker`] matches `(phys_size, scale, transform)` and
    /// return `(tracker, scene_age)` where `scene_age == 0` on the first frame or after any
    /// geometry/scale/transform/clear-color change, and `scene_age == 1` otherwise.
    fn prepare_tracker(
        &mut self,
        phys_size: Size<i32, Physical>,
        scale: f64,
        transform: Transform,
        clear_color: Color32F,
    ) -> (&mut OutputDamageTracker, usize) {
        let scale_bits = scale.to_bits();
        let geometry_changed = self.tracker.is_none()
            || self.phys_size != phys_size
            || self.scale_bits != scale_bits
            || self.transform != transform;
        if geometry_changed {
            self.tracker = Some(OutputDamageTracker::new(
                phys_size,
                Scale::from(scale),
                transform,
            ));
            self.phys_size = phys_size;
            self.scale_bits = scale_bits;
            self.transform = transform;
            self.last_clear_color = None;
            self.has_captured = false;
            self.last_buffer_id = None;
        }
        let clear_color_changed = self.last_clear_color != Some(clear_color);
        let scene_age = usize::from(self.has_captured && !clear_color_changed);
        (
            self.tracker
                .as_mut()
                .expect("session OutputDamageTracker must be initialized"),
            scene_age,
        )
    }
}

#[derive(Debug)]
struct TrackedSession {
    session: Session,
    capture: SessionCaptureState,
}

/// Decision for how to service a validated `ext_image_copy_capture_frame_v1` after computing
/// session scene damage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureRenderDecision {
    /// Scene damage is empty, client buffer damage is empty, and the target `wl_buffer` matches
    /// the last captured buffer — skip GPU rendering and SHM readback completely.
    Skip,
    /// Render into the target framebuffer using `render_age` (`0` for a full repaint into a
    /// fresh/different/client-damaged buffer or fresh SHM `GlesRenderbuffer`; `2` for
    /// incremental repaint of a reused DMA-BUF right after `damage_output(1, ...)`).
    Render { render_age: usize },
}

/// Decide whether to skip rendering or which `age` to pass to `render_output_with_states`
/// after `tracker.damage_output(scene_age, &elements)` has already computed session scene damage.
#[must_use]
pub const fn decide_capture_render(
    scene_has_damage: bool,
    client_has_damage: bool,
    same_buffer: bool,
    is_shm: bool,
    scene_age: usize,
) -> CaptureRenderDecision {
    if !scene_has_damage && !client_has_damage && same_buffer {
        return CaptureRenderDecision::Skip;
    }
    // Fresh SHM `GlesRenderbuffer`, different target `wl_buffer`, client-supplied
    // `frame.damage()`, or first/resized/clear-color-changed frame (`scene_age == 0`) all
    // require a full `age = 0` repaint so the target buffer contains 100% valid pixels.
    if is_shm || !same_buffer || client_has_damage || scene_age == 0 {
        CaptureRenderDecision::Render { render_age: 0 }
    } else {
        // `damage_output(1, ...)` already pushed this frame's `new_damage` to `old_damage[0]`,
        // so `age = 2` replays exactly `old_damage[0]` onto the reused DMA-BUF.
        CaptureRenderDecision::Render { render_age: 2 }
    }
}

/// Convert [`OutputDamageTracker`] physical damage rects (in upright oriented coordinates) into
/// `BufferCoords` clamped to `phys_size`.
#[must_use]
pub fn physical_damage_to_buffer_coords(
    damage: &[Rectangle<i32, Physical>],
    phys_size: Size<i32, Physical>,
    transform: Transform,
) -> Vec<Rectangle<i32, BufferCoords>> {
    let buf_bounds = Rectangle::from_size(Size::<i32, BufferCoords>::from((
        phys_size.w.max(0),
        phys_size.h.max(0),
    )));
    if buf_bounds.is_empty() {
        return Vec::new();
    }
    let output_transform = transform.invert();
    let oriented_size = output_transform.transform_size(phys_size);
    let mut out = Vec::with_capacity(damage.len());
    for &rect in damage {
        let raw = output_transform.transform_rect_in(rect, &oriented_size);
        let buf_rect = Rectangle::<i32, BufferCoords>::new(
            Point::from((raw.loc.x, raw.loc.y)),
            Size::from((raw.size.w, raw.size.h)),
        );
        if let Some(clamped) = buf_rect.intersection(buf_bounds)
            && !clamped.is_empty()
        {
            out.push(clamped);
        }
    }
    out
}

/// Compositor-side tracking for active `ext_image_copy_capture_v1` sessions, pending frames,
/// and advertised GPU DMA-BUF capture constraints.
#[derive(Debug, Default)]
pub struct ImageCaptureManagerState {
    sessions: Vec<TrackedSession>,
    pending_frames: Vec<PendingImageCopyFrame>,
    dmabuf_constraints: Option<DmabufConstraints>,
}

impl ImageCaptureManagerState {
    /// Returns `true` if there is at least one queued `ext_image_copy_capture_frame_v1`.
    #[must_use]
    pub fn has_pending_frames(&self) -> bool {
        !self.pending_frames.is_empty()
    }

    /// Returns `true` if there is at least one queued `ext_image_copy_capture_frame_v1`
    /// targeting `monitor_id`.
    #[must_use]
    pub fn has_pending_frames_for_output(&self, monitor_id: MonitorId) -> bool {
        self.pending_frames.iter().any(|p| {
            p.session.alive()
                && !p.frame.has_failed()
                && p.source == CaptureSourceKind::Output(monitor_id)
        })
    }

    /// Returns `true` if there is at least one queued `ext_image_copy_capture_frame_v1`
    /// targeting either a toplevel window or an output not in `active_outputs`.
    #[must_use]
    pub fn has_pending_non_output_frames(&self, active_outputs: &[MonitorId]) -> bool {
        self.pending_frames.iter().any(|p| {
            p.session.alive()
                && !p.frame.has_failed()
                && match p.source {
                    CaptureSourceKind::Toplevel(_) => true,
                    CaptureSourceKind::Output(mid) => !active_outputs.contains(&mid),
                }
        })
    }

    /// Number of currently active owned `ext_image_copy_capture_session_v1` sessions.
    #[must_use]
    pub fn active_session_count(&self) -> usize {
        self.sessions.len()
    }

    /// Number of active capture sessions that currently hold an initialized
    /// [`OutputDamageTracker`].
    #[must_use]
    pub fn active_tracker_count(&self) -> usize {
        self.sessions
            .iter()
            .filter(|entry| entry.capture.has_tracker())
            .count()
    }

    /// Number of currently queued `ext_image_copy_capture_frame_v1` requests.
    #[must_use]
    pub fn pending_frame_count(&self) -> usize {
        self.pending_frames.len()
    }

    /// Update the advertised DMA-BUF constraints (e.g. on DRM GPU init or hotplug).
    pub fn set_dmabuf_constraints(&mut self, constraints: Option<DmabufConstraints>) {
        self.dmabuf_constraints = constraints;
    }

    /// Current advertised DMA-BUF constraints, if backed by a DRM render node.
    #[must_use]
    pub fn dmabuf_constraints(&self) -> Option<&DmabufConstraints> {
        self.dmabuf_constraints.as_ref()
    }

    /// Collect the distinct [`MonitorId`]s that have pending output capture frames.
    #[must_use]
    pub fn pending_output_monitors(&self) -> Vec<MonitorId> {
        let mut monitors = Vec::new();
        for pending in &self.pending_frames {
            if let CaptureSourceKind::Output(mid) = pending.source
                && !monitors.contains(&mid)
            {
                monitors.push(mid);
            }
        }
        monitors
    }

    /// Returns `true` if there is at least one pending toplevel capture frame.
    #[must_use]
    pub fn has_pending_toplevel_frames(&self) -> bool {
        self.pending_frames
            .iter()
            .any(|p| matches!(p.source, CaptureSourceKind::Toplevel(_)))
    }

    fn reset_all_session_trackers(&mut self) {
        for entry in &mut self.sessions {
            entry.capture.reset();
        }
    }

    fn capture_state_for_session_mut(
        &mut self,
        session: &SessionRef,
    ) -> Option<&mut SessionCaptureState> {
        self.sessions
            .iter_mut()
            .find(|entry| entry.session == *session)
            .map(|entry| &mut entry.capture)
    }
}

/// Build [`DmabufConstraints`] for `render_node` from the renderer's supported DMA-BUF render
/// formats (filtered to 32-bit RGBA/BGRA formats suitable for `ext_image_copy_capture_v1`).
#[must_use]
pub fn build_dmabuf_constraints<'a>(
    render_node: DrmNode,
    render_formats: impl IntoIterator<Item = &'a Format>,
) -> Option<DmabufConstraints> {
    let mut by_code: HashMap<Fourcc, Vec<Modifier>> = HashMap::new();
    for fmt in render_formats {
        if SUPPORTED_DMABUF_FOURCCS.contains(&fmt.code) {
            let entry = by_code.entry(fmt.code).or_default();
            if !entry.contains(&fmt.modifier) {
                entry.push(fmt.modifier);
            }
        }
    }
    let formats: Vec<(Fourcc, Vec<Modifier>)> = SUPPORTED_DMABUF_FOURCCS
        .iter()
        .filter_map(|&code| {
            let mods = by_code.remove(&code)?;
            (!mods.is_empty()).then_some((code, mods))
        })
        .collect();
    if formats.is_empty() {
        return None;
    }
    Some(DmabufConstraints {
        node: render_node,
        formats,
    })
}

/// Check whether `format` is accepted by the currently advertised DMA-BUF capture constraints.
///
/// Both the fourcc (restricted to `SUPPORTED_DMABUF_FOURCCS`) and the modifier must match an
/// advertised entry; if no DMA-BUF constraints are advertised (`None`), DMA-BUF targets are
/// rejected so the client falls back to `wl_shm` or waits for updated constraints.
#[must_use]
pub fn dmabuf_format_matches_constraints(
    constraints: Option<&[(Fourcc, Vec<Modifier>)]>,
    format: Format,
) -> bool {
    if !SUPPORTED_DMABUF_FOURCCS.contains(&format.code) {
        return false;
    }
    let Some(formats) = constraints else {
        return false;
    };
    formats
        .iter()
        .any(|(code, modifiers)| *code == format.code && modifiers.contains(&format.modifier))
}

fn dmabuf_constraints_eq(a: Option<&DmabufConstraints>, b: Option<&DmabufConstraints>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.node == b.node && a.formats == b.formats,
        _ => false,
    }
}

impl ImageCaptureSourceHandler for LeafState {
    fn source_destroyed(&mut self, _source: ImageCaptureSource) {
        // Per `ext-image-capture-source-v1`, destroying the source object does not stop
        // existing capture sessions created from it.
    }
}

impl OutputCaptureSourceHandler for LeafState {
    fn output_capture_source_state(&mut self) -> &mut OutputCaptureSourceState {
        &mut self.output_capture_source_state
    }

    fn output_source_created(&mut self, source: ImageCaptureSource, output: &Output) {
        if let Some((&monitor_id, _)) = self.outputs.iter().find(|(_, out)| **out == *output) {
            source
                .user_data()
                .insert_if_missing(|| CaptureSourceKind::Output(monitor_id));
            debug!(
                "created ext-image-capture-source for output '{}' ({monitor_id:?})",
                output.name()
            );
        }
    }
}

impl ToplevelCaptureSourceHandler for LeafState {
    fn toplevel_capture_source_state(&mut self) -> &mut ToplevelCaptureSourceState {
        &mut self.toplevel_capture_source_state
    }

    fn toplevel_source_created(
        &mut self,
        source: ImageCaptureSource,
        toplevel: ForeignToplevelHandle,
    ) {
        if let Some(window_id) = self
            .wlr_foreign_toplevel_state
            .window_id_for_ext_handle(&toplevel)
        {
            source
                .user_data()
                .insert_if_missing(|| CaptureSourceKind::Toplevel(window_id));
            debug!("created ext-image-capture-source for toplevel {window_id:?}");
        }
    }
}

impl ImageCopyCaptureHandler for LeafState {
    fn image_copy_capture_state(&mut self) -> &mut ImageCopyCaptureState {
        &mut self.image_copy_capture_state
    }

    fn capture_constraints(&mut self, source: &ImageCaptureSource) -> Option<BufferConstraints> {
        let &kind = source.user_data().get::<CaptureSourceKind>()?;
        compute_constraints_for_kind(self, kind)
    }

    fn new_session(&mut self, session: Session) {
        self.image_capture_manager_state
            .sessions
            .push(TrackedSession {
                session,
                capture: SessionCaptureState::default(),
            });
    }

    fn frame(&mut self, session: &SessionRef, frame: Frame) {
        if self.is_session_locked() {
            frame.fail(CaptureFailureReason::Unknown);
            return;
        }

        let source_obj = session.source();
        let Some(&kind) = source_obj.user_data().get::<CaptureSourceKind>() else {
            frame.fail(CaptureFailureReason::Stopped);
            return;
        };

        let Some(latest_constraints) = compute_constraints_for_kind(self, kind) else {
            frame.fail(CaptureFailureReason::Stopped);
            return;
        };

        if session
            .current_constraints()
            .is_some_and(|cur| cur.size != latest_constraints.size)
        {
            session.update_constraints(latest_constraints);
            frame.fail(CaptureFailureReason::BufferConstraints);
            return;
        }

        self.image_capture_manager_state
            .pending_frames
            .push(PendingImageCopyFrame {
                session: session.clone(),
                frame,
                source: kind,
            });

        match kind {
            CaptureSourceKind::Output(monitor_id) => {
                self.redraw_requested.insert(monitor_id);
            }
            CaptureSourceKind::Toplevel(window_id) => {
                if let Some(mid) = monitor_for_window(self, window_id)
                    .or_else(|| self.outputs.keys().next().copied())
                {
                    self.redraw_requested.insert(mid);
                }
            }
        }
    }

    fn frame_aborted(&mut self, frame: FrameRef) {
        self.image_capture_manager_state
            .pending_frames
            .retain(|pending| pending.frame != frame);
    }

    fn session_destroyed(&mut self, session: SessionRef) {
        self.image_capture_manager_state
            .pending_frames
            .retain(|pending| pending.session != session);
        self.image_capture_manager_state
            .sessions
            .retain(|entry| entry.session != session);
    }
}

/// Fail all queued `ext_image_copy_capture_frame_v1` requests with `reason` (e.g. when the
/// session locks or when no renderer is available) and drop per-session damage tracker state.
pub fn fail_all_pending_frames(state: &mut LeafState, reason: CaptureFailureReason) {
    for pending in state.image_capture_manager_state.pending_frames.drain(..) {
        pending.frame.fail(reason);
    }
    state
        .image_capture_manager_state
        .reset_all_session_trackers();
}

/// Stop all active `ext_image_copy_capture_v1` sessions targeting `monitor_id` and fail any
/// queued frames for that output.
pub fn stop_sessions_for_output(state: &mut LeafState, monitor_id: MonitorId) {
    stop_sessions_matching(state, CaptureSourceKind::Output(monitor_id));
}

/// Stop all active `ext_image_copy_capture_v1` sessions targeting `window_id` and fail any
/// queued frames for that toplevel.
pub fn stop_sessions_for_toplevel(state: &mut LeafState, window_id: WindowId) {
    stop_sessions_matching(state, CaptureSourceKind::Toplevel(window_id));
}

fn stop_sessions_matching(state: &mut LeafState, target: CaptureSourceKind) {
    let mut remaining_frames = Vec::new();
    for pending in state.image_capture_manager_state.pending_frames.drain(..) {
        if pending.source == target {
            pending.frame.fail(CaptureFailureReason::Stopped);
        } else {
            remaining_frames.push(pending);
        }
    }
    state.image_capture_manager_state.pending_frames = remaining_frames;

    // Dropping an owned `Session` sends `ext_image_copy_capture_session_v1.stopped` and fails
    // any active frame on the protocol object; dropping `TrackedSession` also drops its
    // persistent `OutputDamageTracker`.
    state.image_capture_manager_state.sessions.retain(|entry| {
        let src = entry.session.source();
        src.user_data().get::<CaptureSourceKind>() != Some(&target)
    });
    state.image_copy_capture_state.cleanup();
}

/// Recompute and push updated [`BufferConstraints`] to active sessions targeting `monitor_id`
/// (e.g. after an output mode change).
pub fn refresh_output_constraints(state: &mut LeafState, monitor_id: MonitorId) {
    let Some(constraints) =
        compute_constraints_for_kind(state, CaptureSourceKind::Output(monitor_id))
    else {
        return;
    };
    for entry in &state.image_capture_manager_state.sessions {
        let src = entry.session.source();
        if src.user_data().get::<CaptureSourceKind>()
            == Some(&CaptureSourceKind::Output(monitor_id))
        {
            entry.session.update_constraints(constraints.clone());
        }
    }
}

/// Recompute and push updated [`BufferConstraints`] to all active capture sessions (e.g. when
/// DRM DMA-BUF constraints change after GPU hotplug).
pub fn refresh_all_session_constraints(state: &mut LeafState) {
    let updates: Vec<(SessionRef, BufferConstraints)> = state
        .image_capture_manager_state
        .sessions
        .iter()
        .filter_map(|entry| {
            let src = entry.session.source();
            let &kind = src.user_data().get::<CaptureSourceKind>()?;
            let constraints = compute_constraints_for_kind(state, kind)?;
            Some((entry.session.as_ref(), constraints))
        })
        .collect();
    for (session, constraints) in updates {
        session.update_constraints(constraints);
    }
}

/// Service queued `ext_image_copy_capture_frame_v1` requests using `renderer`.
///
/// - When `monitor_filter` is `Some(mid)`, services pending frames for `Output(mid)` (and
///   if `include_toplevels` is `true`, also services pending `Toplevel(_)` frames).
/// - When `monitor_filter` is `None`, services all pending frames (outputs and toplevels).
///
/// Supports both zero-copy GPU DMA-BUF targets (`Bind<Dmabuf>`) and `wl_shm` targets (via
/// offscreen `GlesRenderbuffer` readback). Strictly honors `SessionLockState`: if locked,
/// all drained frames are failed without rendering any desktop or toplevel content.
pub fn process_pending_image_captures(
    state: &mut LeafState,
    renderer: &mut GlesRenderer,
    cursor_cache: &mut CursorThemeCache,
    monitor_filter: Option<MonitorId>,
    include_toplevels: bool,
    timestamp: Duration,
) {
    process_pending_image_captures_matching(state, renderer, cursor_cache, timestamp, |source| {
        match (monitor_filter, source) {
            (None, _) => true,
            (Some(mid), CaptureSourceKind::Output(src_mid)) => src_mid == mid,
            (Some(_), CaptureSourceKind::Toplevel(_)) => include_toplevels,
        }
    });
}

/// Service pending `ext_image_copy_capture_frame_v1` requests targeting toplevel windows or
/// outputs not in `active_outputs` (so destroyed/disabled outputs fail cleanly with `Stopped`)
/// without bypassing refresh-rate pacing for outputs in `active_outputs`.
pub fn process_pending_toplevel_and_inactive_output_captures(
    state: &mut LeafState,
    renderer: &mut GlesRenderer,
    cursor_cache: &mut CursorThemeCache,
    active_outputs: &[MonitorId],
    timestamp: Duration,
) {
    process_pending_image_captures_matching(state, renderer, cursor_cache, timestamp, |source| {
        match source {
            CaptureSourceKind::Toplevel(_) => true,
            CaptureSourceKind::Output(mid) => !active_outputs.contains(&mid),
        }
    });
}

fn process_pending_image_captures_matching(
    state: &mut LeafState,
    renderer: &mut GlesRenderer,
    cursor_cache: &mut CursorThemeCache,
    timestamp: Duration,
    mut predicate: impl FnMut(CaptureSourceKind) -> bool,
) {
    let mut matching = Vec::new();
    let mut remaining = Vec::new();
    for pending in state.image_capture_manager_state.pending_frames.drain(..) {
        if !pending.session.alive() || pending.frame.has_failed() {
            continue;
        }
        if predicate(pending.source) {
            matching.push(pending);
        } else {
            remaining.push(pending);
        }
    }
    state.image_capture_manager_state.pending_frames = remaining;

    if matching.is_empty() {
        return;
    }

    if state.is_session_locked() {
        state
            .image_capture_manager_state
            .reset_all_session_trackers();
        for req in matching {
            req.frame.fail(CaptureFailureReason::Unknown);
        }
        return;
    }

    for req in matching {
        fulfill_frame(state, renderer, cursor_cache, req, timestamp);
    }
}

fn fulfill_frame(
    state: &mut LeafState,
    renderer: &mut GlesRenderer,
    cursor_cache: &mut CursorThemeCache,
    req: PendingImageCopyFrame,
    timestamp: Duration,
) {
    let (phys_size, scale, transform, clear_color, elements) = match req.source {
        CaptureSourceKind::Output(monitor_id) => {
            let Some(output) = state.outputs.get(&monitor_id) else {
                req.frame.fail(CaptureFailureReason::Stopped);
                return;
            };
            let Some(mode) = output.current_mode() else {
                req.frame.fail(CaptureFailureReason::Stopped);
                return;
            };
            if mode.size.w <= 0 || mode.size.h <= 0 {
                req.frame.fail(CaptureFailureReason::Stopped);
                return;
            }
            let phys_size = mode.size;
            let transform = output.current_transform();
            let scale = sanitize_scale(output.current_scale().fractional_scale());
            let layout = state.cached_layout(monitor_id);
            let clear_color = render::output_clear_color(
                &state.config.general,
                layout.as_deref().is_some_and(|l| l.fullscreen.is_some()),
            );
            let elements = if req.session.draw_cursor() {
                render::assemble_output_elements_with_cursor(
                    renderer,
                    state,
                    monitor_id,
                    layout.as_deref(),
                    cursor_cache,
                )
            } else {
                render::assemble_output_elements(renderer, state, monitor_id, layout.as_deref())
            };
            (phys_size, scale, transform, clear_color, elements)
        }
        CaptureSourceKind::Toplevel(window_id) => {
            let Some((phys_size, scale)) = toplevel_capture_geometry(state, window_id) else {
                req.frame.fail(CaptureFailureReason::Stopped);
                return;
            };
            let elements = if req.session.draw_cursor() {
                render::assemble_toplevel_elements_with_cursor(
                    renderer,
                    state,
                    window_id,
                    scale,
                    phys_size,
                    cursor_cache,
                )
            } else {
                render::assemble_toplevel_elements(renderer, state, window_id, scale, phys_size)
            };
            (
                phys_size,
                scale,
                Transform::Normal,
                Color32F::new(0.0, 0.0, 0.0, 0.0),
                elements,
            )
        }
    };

    let buffer = req.frame.buffer();
    let buffer_id = buffer.id();
    let client_has_damage = !req.frame.damage().is_empty();
    let buf_size: Size<i32, BufferCoords> = Size::from((phys_size.w, phys_size.h));
    let full_damage = Rectangle::from_size(buf_size);

    let fail_constraints = |state: &LeafState, req: PendingImageCopyFrame| {
        if let Some(updated) = compute_constraints_for_kind(state, req.source)
            && req.session.current_constraints().is_none_or(|c| {
                c.size != updated.size
                    || !dmabuf_constraints_eq(c.dma.as_ref(), updated.dma.as_ref())
            })
        {
            req.session.update_constraints(updated);
        }
        req.frame.fail(CaptureFailureReason::BufferConstraints);
    };

    // Validate target buffer constraints BEFORE mutating the session's `OutputDamageTracker`.
    enum ValidatedTarget {
        Dma(Dmabuf),
        Shm,
    }

    let validated_target = match buffer_type(&buffer) {
        Some(BufferType::Dma) => {
            let Ok(dmabuf) = get_dmabuf(&buffer).cloned() else {
                fail_constraints(state, req);
                return;
            };
            if dmabuf.size() != buf_size
                || !dmabuf_format_matches_constraints(
                    state
                        .image_capture_manager_state
                        .dmabuf_constraints()
                        .map(|c| c.formats.as_slice()),
                    dmabuf.format(),
                )
            {
                fail_constraints(state, req);
                return;
            }
            ValidatedTarget::Dma(dmabuf)
        }
        Some(BufferType::Shm) => {
            let dims_match = shm::with_buffer_contents(&buffer, |_, _, d| {
                d.width == buf_size.w && d.height == buf_size.h
            })
            .unwrap_or(false);
            if !dims_match {
                fail_constraints(state, req);
                return;
            }
            ValidatedTarget::Shm
        }
        _ => {
            req.frame.fail(CaptureFailureReason::BufferConstraints);
            return;
        }
    };

    let is_shm = matches!(validated_target, ValidatedTarget::Shm);
    let mut fallback_state = SessionCaptureState::default();
    let session_state = state
        .image_capture_manager_state
        .capture_state_for_session_mut(&req.session)
        .unwrap_or(&mut fallback_state);

    let same_buffer = session_state.last_buffer_id.as_ref() == Some(&buffer_id);
    let (tracker, scene_age) =
        session_state.prepare_tracker(phys_size, scale, transform, clear_color);

    let (scene_damage, element_states) = match tracker.damage_output(scene_age, &elements) {
        Ok((damage_opt, states)) => {
            let rects = damage_opt
                .map(|rects| physical_damage_to_buffer_coords(rects, phys_size, transform))
                .unwrap_or_default();
            (rects, states)
        }
        Err(err) => {
            warn!("ext-image-copy-capture damage_output failed: {err}");
            session_state.reset();
            req.frame.fail(CaptureFailureReason::Unknown);
            return;
        }
    };

    let decision = decide_capture_render(
        !scene_damage.is_empty(),
        client_has_damage,
        same_buffer,
        is_shm,
        scene_age,
    );

    let render_age = match decision {
        CaptureRenderDecision::Skip => {
            session_state.has_captured = true;
            session_state.last_clear_color = Some(clear_color);
            session_state.last_buffer_id = Some(buffer_id);
            req.frame.success(transform, Some(Vec::new()), timestamp);
            return;
        }
        CaptureRenderDecision::Render { render_age } => render_age,
    };

    match validated_target {
        ValidatedTarget::Dma(mut dmabuf) => {
            let mut fb = match renderer.bind(&mut dmabuf) {
                Ok(fb) => fb,
                Err(err) => {
                    warn!("ext-image-copy-capture dmabuf bind failed: {err}");
                    session_state.reset();
                    req.frame.fail(CaptureFailureReason::Unknown);
                    return;
                }
            };
            let tracker = session_state
                .tracker
                .as_mut()
                .expect("session OutputDamageTracker must be initialized");
            match tracker.render_output_with_states(
                renderer,
                &mut fb,
                render_age,
                &elements,
                clear_color,
                element_states,
            ) {
                Ok(res) => {
                    drop(fb);
                    if let Err(err) = res.sync.wait() {
                        warn!("ext-image-copy-capture dmabuf sync wait interrupted: {err}");
                    }
                    session_state.has_captured = true;
                    session_state.last_clear_color = Some(clear_color);
                    session_state.last_buffer_id = Some(buffer_id);
                    req.frame.success(transform, Some(scene_damage), timestamp);
                }
                Err(err) => {
                    warn!("ext-image-copy-capture dmabuf render_output failed: {err}");
                    session_state.reset();
                    req.frame.fail(CaptureFailureReason::Unknown);
                }
            }
        }
        ValidatedTarget::Shm => {
            let mut renderbuffer: GlesRenderbuffer = match session_state.shm_renderbuffer.take() {
                Some((sz, rb)) if sz == buf_size => rb,
                _ => match renderer.create_buffer(Fourcc::Abgr8888, buf_size) {
                    Ok(rb) => rb,
                    Err(err) => {
                        warn!("ext-image-copy-capture create_buffer failed: {err}");
                        session_state.reset();
                        req.frame.fail(CaptureFailureReason::Unknown);
                        return;
                    }
                },
            };
            let copy_res = (|| -> Result<(), CaptureFailureReason> {
                let mut fb = renderer.bind(&mut renderbuffer).map_err(|err| {
                    warn!("ext-image-copy-capture bind failed: {err}");
                    CaptureFailureReason::Unknown
                })?;
                let tracker = session_state
                    .tracker
                    .as_mut()
                    .expect("session OutputDamageTracker must be initialized");
                tracker
                    .render_output_with_states(
                        renderer,
                        &mut fb,
                        render_age,
                        &elements,
                        clear_color,
                        element_states,
                    )
                    .map_err(|err| {
                        warn!("ext-image-copy-capture render_output failed: {err}");
                        CaptureFailureReason::Unknown
                    })?;
                let mapping = renderer
                    .copy_framebuffer(&fb, full_damage, Fourcc::Abgr8888)
                    .map_err(|err| {
                        warn!("ext-image-copy-capture copy_framebuffer failed: {err}");
                        CaptureFailureReason::Unknown
                    })?;
                let rgba_bytes = renderer.map_texture(&mapping).map_err(|err| {
                    warn!("ext-image-copy-capture map_texture failed: {err}");
                    CaptureFailureReason::Unknown
                })?;
                if !screencopy::write_rgba_to_shm_buffer(&buffer, rgba_bytes) {
                    warn!("ext-image-copy-capture failed to write pixels into wl_shm buffer");
                    return Err(CaptureFailureReason::BufferConstraints);
                }
                Ok(())
            })();
            if let Err(reason) = copy_res {
                session_state.reset();
                req.frame.fail(reason);
                return;
            }
            session_state.shm_renderbuffer = Some((buf_size, renderbuffer));
            session_state.has_captured = true;
            session_state.last_clear_color = Some(clear_color);
            session_state.last_buffer_id = Some(buffer_id);
            req.frame.success(transform, Some(scene_damage), timestamp);
        }
    }
}

fn compute_constraints_for_kind(
    state: &LeafState,
    kind: CaptureSourceKind,
) -> Option<BufferConstraints> {
    let size: Size<i32, BufferCoords> = match kind {
        CaptureSourceKind::Output(monitor_id) => {
            let output = state.outputs.get(&monitor_id)?;
            let mode = output.current_mode()?;
            if mode.size.w <= 0 || mode.size.h <= 0 {
                return None;
            }
            Size::from((mode.size.w, mode.size.h))
        }
        CaptureSourceKind::Toplevel(window_id) => {
            let (phys_size, _) = toplevel_capture_geometry(state, window_id)?;
            Size::from((phys_size.w, phys_size.h))
        }
    };

    Some(BufferConstraints {
        size,
        shm: SUPPORTED_SHM_FORMATS.to_vec(),
        dma: state.image_capture_manager_state.dmabuf_constraints.clone(),
    })
}

fn monitor_for_window(state: &LeafState, window_id: WindowId) -> Option<MonitorId> {
    state.core.monitor_for_window(window_id)
}

/// Resolve `(physical_size, scale)` for capturing a mapped toplevel window.
fn toplevel_capture_geometry(
    state: &LeafState,
    window_id: WindowId,
) -> Option<(Size<i32, Physical>, f64)> {
    let managed = state.mapped_windows.get(&window_id)?;
    let scale = monitor_for_window(state, window_id)
        .and_then(|mid| state.outputs.get(&mid))
        .map_or(1.0, |out| {
            sanitize_scale(out.current_scale().fractional_scale())
        });

    let logical_size = match managed {
        ManagedWindow::Wayland(toplevel) => {
            let surface = toplevel.wl_surface();
            let geo_size = compositor::with_states(surface, |states| {
                states
                    .cached_state
                    .get::<SurfaceCachedState>()
                    .current()
                    .geometry
                    .map(|g| g.size)
            });
            if let Some(size) = geo_size
                && size.w > 0
                && size.h > 0
            {
                size
            } else {
                let bbox = desktop_utils::bbox_from_surface_tree(surface, (0, 0));
                if bbox.size.w > 0 && bbox.size.h > 0 {
                    bbox.size
                } else {
                    let rect = state.core.windows.get(window_id).map(|w| w.floating_rect)?;
                    Size::from((rect.width, rect.height))
                }
            }
        }
        ManagedWindow::X11(x11) => x11.geometry().size,
    };

    if logical_size.w <= 0 || logical_size.h <= 0 {
        return None;
    }

    let phys_w = (f64::from(logical_size.w) * scale).round().max(1.0) as i32;
    let phys_h = (f64::from(logical_size.h) * scale).round().max(1.0) as i32;
    Some((Size::from((phys_w, phys_h)), scale))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dmabuf_format_matches_constraints_validates_fourcc_and_modifier() {
        let formats = vec![
            (Fourcc::Abgr8888, vec![Modifier::Linear]),
            (Fourcc::Xrgb8888, vec![Modifier::Invalid, Modifier::Linear]),
        ];

        // No advertised constraints rejects DMA-BUF targets.
        assert!(!dmabuf_format_matches_constraints(
            None,
            Format {
                code: Fourcc::Abgr8888,
                modifier: Modifier::Linear,
            },
        ));

        // Exact fourcc + modifier match succeeds.
        assert!(dmabuf_format_matches_constraints(
            Some(&formats),
            Format {
                code: Fourcc::Abgr8888,
                modifier: Modifier::Linear,
            },
        ));
        assert!(dmabuf_format_matches_constraints(
            Some(&formats),
            Format {
                code: Fourcc::Xrgb8888,
                modifier: Modifier::Invalid,
            },
        ));

        // Unadvertised modifier for an advertised fourcc is rejected.
        assert!(!dmabuf_format_matches_constraints(
            Some(&formats),
            Format {
                code: Fourcc::Abgr8888,
                modifier: Modifier::Invalid,
            },
        ));

        // Unadvertised or unsupported fourcc is rejected.
        assert!(!dmabuf_format_matches_constraints(
            Some(&formats),
            Format {
                code: Fourcc::Argb8888,
                modifier: Modifier::Linear,
            },
        ));
        assert!(!dmabuf_format_matches_constraints(
            Some(&formats),
            Format {
                code: Fourcc::Nv12,
                modifier: Modifier::Linear,
            },
        ));
    }

    #[test]
    fn physical_damage_to_buffer_coords_clamps_and_transforms() {
        let phys = Size::from((200, 100));

        // Normal transform: preserves in-bounds rects, clamps partial out-of-bounds, drops outside/empty.
        let rects = vec![
            Rectangle::new(Point::from((10, 20)), Size::from((30, 40))),
            Rectangle::new(Point::from((-5, 90)), Size::from((25, 30))),
            Rectangle::new(Point::from((250, 0)), Size::from((10, 10))),
            Rectangle::new(Point::from((50, 50)), Size::from((0, 10))),
        ];
        let out = physical_damage_to_buffer_coords(&rects, phys, Transform::Normal);
        assert_eq!(
            out,
            vec![
                Rectangle::new(Point::from((10, 20)), Size::from((30, 40))),
                Rectangle::new(Point::from((0, 90)), Size::from((20, 10))),
            ]
        );

        // 180-degree rotation maps top-left (10, 20, 30, 40) to bottom-right (160, 40, 30, 40).
        let rot180 = physical_damage_to_buffer_coords(
            &[Rectangle::new(Point::from((10, 20)), Size::from((30, 40)))],
            phys,
            Transform::_180,
        );
        assert_eq!(
            rot180,
            vec![Rectangle::new(Point::from((160, 40)), Size::from((30, 40)))]
        );

        // 90-degree rotation: oriented size is (100, 200); output_transform is _270, mapping
        // full oriented rect (0, 0, 100, 200) back into raw buffer bounds (0, 0, 200, 100).
        let rot90_full = physical_damage_to_buffer_coords(
            &[Rectangle::from_size(Size::from((100, 200)))],
            phys,
            Transform::_90,
        );
        assert_eq!(
            rot90_full,
            vec![Rectangle::from_size(Size::from((200, 100)))]
        );

        // Non-positive physical size yields empty damage.
        assert!(
            physical_damage_to_buffer_coords(
                &[Rectangle::from_size(Size::from((10, 10)))],
                Size::from((0, 100)),
                Transform::Normal,
            )
            .is_empty()
        );
    }

    #[test]
    fn decide_capture_render_separates_scene_damage_from_target_buffer_age() {
        // Static scene, no client damage, same buffer -> Skip for both SHM and DMA-BUF.
        assert_eq!(
            decide_capture_render(false, false, true, true, 1),
            CaptureRenderDecision::Skip
        );
        assert_eq!(
            decide_capture_render(false, false, true, false, 1),
            CaptureRenderDecision::Skip
        );

        // Static scene, different target buffer -> full repaint (age = 0) so fresh buffer is valid.
        assert_eq!(
            decide_capture_render(false, false, false, true, 1),
            CaptureRenderDecision::Render { render_age: 0 }
        );
        assert_eq!(
            decide_capture_render(false, false, false, false, 1),
            CaptureRenderDecision::Render { render_age: 0 }
        );

        // Static scene, same buffer, non-empty client frame.damage() -> full repaint (age = 0).
        assert_eq!(
            decide_capture_render(false, true, true, true, 1),
            CaptureRenderDecision::Render { render_age: 0 }
        );
        assert_eq!(
            decide_capture_render(false, true, true, false, 1),
            CaptureRenderDecision::Render { render_age: 0 }
        );

        // Scene changed, same SHM buffer -> fresh GlesRenderbuffer requires full repaint (age = 0).
        assert_eq!(
            decide_capture_render(true, false, true, true, 1),
            CaptureRenderDecision::Render { render_age: 0 }
        );

        // Scene changed, same DMA-BUF, no client damage, scene_age == 1 -> incremental repaint (age = 2).
        assert_eq!(
            decide_capture_render(true, false, true, false, 1),
            CaptureRenderDecision::Render { render_age: 2 }
        );

        // First/resized/clear-color-changed frame (scene_age == 0) -> full repaint (age = 0).
        assert_eq!(
            decide_capture_render(true, false, true, false, 0),
            CaptureRenderDecision::Render { render_age: 0 }
        );

        // Scene changed, different DMA-BUF -> full repaint (age = 0).
        assert_eq!(
            decide_capture_render(true, false, false, false, 1),
            CaptureRenderDecision::Render { render_age: 0 }
        );
    }
}
