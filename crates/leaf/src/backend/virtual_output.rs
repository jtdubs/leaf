//! Shared offscreen virtual output rendering & frame-pacing engine.
//!
//! Reusable across the bare-metal DRM (`udev`), nested `winit`, and standalone `headless`
//! backends. Each active virtual output owns a `GlesRenderbuffer` FBO and `OutputDamageTracker`,
//! paced strictly on demand by a one-shot `calloop::timer::Timer` so idle virtual outputs with
//! no damage and no pending capture consume zero CPU/GPU wakeups.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use calloop::timer::{TimeoutAction, Timer};
use calloop::{LoopHandle, RegistrationToken};
use leaf_core::MonitorId;
use smithay::backend::allocator::Fourcc;
use smithay::backend::allocator::gbm::GbmAllocator;
use smithay::backend::drm::{DrmDeviceFd, DrmNode};
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::{GlesRenderbuffer, GlesRenderer};
use smithay::backend::renderer::{Bind, ExportMem, Offscreen};
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback;
use smithay::reexports::wayland_protocols_wlr::export_dmabuf::v1::server::zwlr_export_dmabuf_frame_v1::CancelReason;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Buffer as BufferCoords, Physical, Rectangle, Scale, Size, Transform};
use smithay::wayland::presentation::Refresh;
use tracing::{debug, warn};

use crate::handlers::{export_dmabuf, image_capture, screencopy};
use crate::render;
use crate::render::cursor::CursorThemeCache;
use crate::render::geometry::sanitize_scale;
use crate::state::LeafState;

/// Per-output offscreen FBO and frame-pacing state.
struct VirtualOutputTarget {
    size: Size<i32, Physical>,
    scale_bits: u64,
    transform: Transform,
    refresh_mhz: i32,
    renderbuffer: GlesRenderbuffer,
    damage_tracker: OutputDamageTracker,
    next_frame_at: Option<Instant>,
    rendered_once: bool,
}

/// Summary returned by [`VirtualOutputManager::tick`].
#[derive(Debug, Default)]
pub struct VirtualOutputTickResult {
    /// Virtual monitors that rendered a frame on this tick.
    pub rendered: Vec<MonitorId>,
    /// Virtual monitors whose rendered frame produced non-empty damage (used to mark
    /// `damaged_monitors` for `zwlr_screencopy_manager_v1` `CopyWithDamage`).
    pub damaged: Vec<MonitorId>,
}

/// Manages offscreen render targets, damage-driven frame pacing, and capture servicing for
/// runtime virtual outputs.
pub struct VirtualOutputManager {
    targets: HashMap<MonitorId, VirtualOutputTarget>,
    timer_due: Rc<Cell<bool>>,
    armed_timer: Option<(RegistrationToken, Instant)>,
    paused: bool,
}

impl Default for VirtualOutputManager {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualOutputManager {
    /// Create an empty [`VirtualOutputManager`] with no armed timers.
    #[must_use]
    pub fn new() -> Self {
        Self {
            targets: HashMap::new(),
            timer_due: Rc::new(Cell::new(false)),
            armed_timer: None,
            paused: false,
        }
    }

    /// Pause virtual output rendering (e.g. during DRM `PauseSession` on VT switch away)
    /// and disarm any pending frame-pacing timer.
    pub fn pause(&mut self, loop_handle: &LoopHandle<'static, LeafState>) {
        self.paused = true;
        self.disarm_timer(loop_handle);
    }

    /// Resume virtual output rendering (e.g. during DRM `ActivateSession` on VT switch back).
    pub fn resume(&mut self) {
        self.paused = false;
        for target in self.targets.values_mut() {
            target.next_frame_at = None;
        }
    }

    /// Returns `true` while virtual output rendering is paused.
    #[must_use]
    pub const fn is_paused(&self) -> bool {
        self.paused
    }

    /// Returns `true` if `monitor_id` currently has an active virtual output render target.
    #[must_use]
    pub fn is_active(&self, monitor_id: MonitorId) -> bool {
        self.targets.contains_key(&monitor_id)
    }

    /// Iterate over all currently tracked active virtual output [`MonitorId`]s.
    pub fn active_monitor_ids(&self) -> impl Iterator<Item = MonitorId> + '_ {
        self.targets.keys().copied()
    }

    /// Returns `true` if a frame-pacing `calloop::timer::Timer` is currently armed.
    #[must_use]
    pub const fn has_armed_timer(&self) -> bool {
        self.armed_timer.is_some()
    }

    /// Return the current offscreen FBO physical dimensions for `monitor_id`, if active.
    #[must_use]
    pub fn target_size(&self, monitor_id: MonitorId) -> Option<Size<i32, Physical>> {
        self.targets.get(&monitor_id).map(|t| t.size)
    }

    /// Reconcile allocated offscreen `GlesRenderbuffer` targets against `state.virtual_outputs`,
    /// creating, resizing, or removing targets as virtual outputs are added, reconfigured, or
    /// destroyed.
    pub fn sync_targets(&mut self, state: &mut LeafState, renderer: &mut GlesRenderer) {
        let active_ids: HashSet<MonitorId> =
            state.active_virtual_monitor_ids().into_iter().collect();
        self.targets.retain(|mid, _| active_ids.contains(mid));

        for mid in active_ids {
            let Some((phys_size, refresh_mhz, scale, transform)) =
                state.outputs.get(&mid).and_then(|output| {
                    let mode = output.current_mode()?;
                    Some((
                        Size::<i32, Physical>::from((mode.size.w.max(1), mode.size.h.max(1))),
                        mode.refresh.max(1),
                        sanitize_scale(output.current_scale().fractional_scale()),
                        output.current_transform(),
                    ))
                })
            else {
                self.targets.remove(&mid);
                state.redraw_requested.remove(&mid);
                continue;
            };
            let scale_bits = scale.to_bits();

            let needs_recreate = self.targets.get(&mid).is_none_or(|t| {
                t.size != phys_size || t.scale_bits != scale_bits || t.transform != transform
            });

            if needs_recreate {
                let buf_size: Size<i32, BufferCoords> = Size::from((phys_size.w, phys_size.h));
                match Offscreen::<GlesRenderbuffer>::create_buffer(
                    renderer,
                    Fourcc::Abgr8888,
                    buf_size,
                ) {
                    Ok(renderbuffer) => {
                        debug!(
                            monitor_id = ?mid,
                            width = phys_size.w,
                            height = phys_size.h,
                            scale,
                            ?transform,
                            "allocated offscreen FBO for virtual output"
                        );
                        let damage_tracker =
                            OutputDamageTracker::new(phys_size, Scale::from(scale), transform);
                        self.targets.insert(
                            mid,
                            VirtualOutputTarget {
                                size: phys_size,
                                scale_bits,
                                transform,
                                refresh_mhz,
                                renderbuffer,
                                damage_tracker,
                                next_frame_at: None,
                                rendered_once: false,
                            },
                        );
                    }
                    Err(err) => {
                        warn!(
                            monitor_id = ?mid,
                            "failed to allocate offscreen FBO for virtual output: {err}"
                        );
                        self.targets.remove(&mid);
                        state.redraw_requested.remove(&mid);
                    }
                }
            } else if let Some(target) = self.targets.get_mut(&mid) {
                target.refresh_mhz = refresh_mhz;
            }
        }
    }

    /// Drive one virtual output pass:
    /// - Syncs offscreen FBO targets against `state.virtual_outputs`.
    /// - Renders any virtual output with pending damage or capture whose refresh interval has
    ///   elapsed, delivering frame callbacks, commit barriers, presentation feedback, and
    ///   servicing `zwlr_screencopy_manager_v1`, `ext-image-copy-capture-v1`, and
    ///   `wlr-export-dmabuf-v1`.
    /// - Arms a one-shot `calloop::timer::Timer` **only** when a virtual output has pending work
    ///   rate-limited until its next refresh deadline; disarms the timer when all virtual outputs
    ///   are idle.
    #[allow(clippy::too_many_arguments)]
    pub fn tick(
        &mut self,
        state: &mut LeafState,
        renderer: &mut GlesRenderer,
        cursor_cache: &mut CursorThemeCache,
        mut dmabuf_export: Option<(&mut GbmAllocator<DrmDeviceFd>, DrmNode)>,
        loop_handle: &LoopHandle<'static, LeafState>,
        now: Instant,
        elapsed: Duration,
    ) -> VirtualOutputTickResult {
        let mut result = VirtualOutputTickResult::default();
        if self.paused {
            self.disarm_timer(loop_handle);
            return result;
        }

        if self.timer_due.replace(false) {
            // The one-shot timer fired and dropped itself from calloop.
            self.armed_timer = None;
        } else if let Some((_, deadline)) = self.armed_timer
            && deadline <= now
        {
            self.disarm_timer(loop_handle);
        }

        self.sync_targets(state, renderer);

        let monitor_ids: Vec<MonitorId> = self.targets.keys().copied().collect();
        let mut earliest_future_deadline: Option<Instant> = None;

        for mid in monitor_ids {
            let has_redraw = state.redraw_requested.contains(&mid);
            let has_screencopy = state.pending_screencopies.iter().any(|req| {
                req.frame.is_alive() && req.monitor_id == mid && (!req.with_damage || has_redraw)
            });
            let has_image_capture = state
                .image_capture_manager_state
                .has_pending_frames_for_output(mid);
            let has_export_dmabuf = state
                .pending_export_dmabufs
                .iter()
                .any(|req| req.frame.is_alive() && req.monitor_id == mid);

            let needs_work = has_redraw || has_screencopy || has_image_capture || has_export_dmabuf;
            if !needs_work {
                continue;
            }

            if let Some(deadline) = self.targets.get(&mid).and_then(|t| t.next_frame_at)
                && now < deadline
            {
                earliest_future_deadline = Some(match earliest_future_deadline {
                    Some(cur) => cur.min(deadline),
                    None => deadline,
                });
                continue;
            }

            state.redraw_requested.remove(&mid);

            let layout = (!state.is_session_locked())
                .then(|| state.cached_layout(mid))
                .flatten();
            let clear_color = render::output_clear_color(
                &state.config.general,
                !state.is_session_locked()
                    && layout.as_deref().is_some_and(|l| l.fullscreen.is_some()),
            );
            let elements =
                render::assemble_output_elements(renderer, state, mid, layout.as_deref());

            let Some(target) = self.targets.get_mut(&mid) else {
                continue;
            };
            let age = usize::from(target.rendered_once);
            let render_outcome = {
                match renderer.bind(&mut target.renderbuffer) {
                    Ok(mut fb) => target.damage_tracker.render_output(
                        renderer,
                        &mut fb,
                        age,
                        &elements,
                        clear_color,
                    ),
                    Err(err) => {
                        warn!(monitor_id = ?mid, "failed to bind virtual output FBO: {err}");
                        continue;
                    }
                }
            };

            let (frame_damaged, render_states) = match render_outcome {
                Ok(res) => {
                    target.rendered_once = true;
                    let damaged = res.damage.is_some_and(|d| !d.is_empty());
                    (damaged, Some(res.states))
                }
                Err(err) => {
                    warn!(monitor_id = ?mid, "virtual output render_output failed: {err}");
                    (false, None)
                }
            };

            let frame_interval = frame_interval_for_refresh_mhz(target.refresh_mhz);
            target.next_frame_at = Some(now + frame_interval);

            if frame_damaged
                && let Some(ref states) = render_states
                && let Some(mut feedback) =
                    render::take_output_presentation_feedback(state, mid, layout.as_deref(), states)
            {
                feedback.presented(
                    state.clock.now(),
                    Refresh::Fixed(frame_interval),
                    0,
                    wp_presentation_feedback::Kind::empty(),
                );
            }

            render::send_output_frame_callbacks(state, mid, layout.as_deref(), elapsed);
            let commit_now = state.clock.now().into();
            render::signal_output_commit_barriers(state, mid, layout.as_deref(), commit_now);
            state.flush_x11_coalesced_configures();

            if !state.pending_screencopies.is_empty() {
                screencopy::process_pending_screencopies(
                    state,
                    renderer,
                    cursor_cache,
                    mid,
                    elapsed,
                    frame_damaged,
                );
            }

            if state
                .image_capture_manager_state
                .has_pending_frames_for_output(mid)
            {
                image_capture::process_pending_image_captures(
                    state,
                    renderer,
                    cursor_cache,
                    Some(mid),
                    false,
                    elapsed,
                );
            }

            if state
                .pending_export_dmabufs
                .iter()
                .any(|req| req.monitor_id == mid)
            {
                if let Some((allocator, render_node)) = dmabuf_export.as_mut() {
                    export_dmabuf::process_pending_export_dmabufs(
                        state,
                        renderer,
                        allocator,
                        *render_node,
                        cursor_cache,
                        mid,
                        elapsed,
                    );
                } else {
                    let reason = if state.is_session_locked() {
                        CancelReason::Temporary
                    } else {
                        CancelReason::Permanent
                    };
                    export_dmabuf::cancel_pending_for_output(state, mid, reason);
                }
            }

            result.rendered.push(mid);
            if frame_damaged {
                result.damaged.push(mid);
            }
        }

        match earliest_future_deadline {
            Some(deadline) => self.arm_timer(loop_handle, deadline),
            None => self.disarm_timer(loop_handle),
        }

        result
    }

    /// Read back the RGBA8 (`Abgr8888`) pixels of a rendered virtual output's offscreen FBO.
    #[must_use]
    pub fn read_pixels(
        &mut self,
        renderer: &mut GlesRenderer,
        monitor_id: MonitorId,
    ) -> Option<(u32, u32, Vec<u8>)> {
        let target = self.targets.get_mut(&monitor_id)?;
        let width = target.size.w.max(1);
        let height = target.size.h.max(1);
        let rect: Rectangle<i32, BufferCoords> = Rectangle::from_size((width, height).into());
        let fb = renderer.bind(&mut target.renderbuffer).ok()?;
        let mapping = renderer
            .copy_framebuffer(&fb, rect, Fourcc::Abgr8888)
            .ok()?;
        let bytes = renderer.map_texture(&mapping).ok()?.to_vec();
        Some((width as u32, height as u32, bytes))
    }

    fn arm_timer(&mut self, loop_handle: &LoopHandle<'static, LeafState>, deadline: Instant) {
        if let Some((_, current_deadline)) = self.armed_timer
            && current_deadline <= deadline
        {
            return;
        }
        self.disarm_timer(loop_handle);
        let timer_due = Rc::clone(&self.timer_due);
        match loop_handle.insert_source(Timer::from_deadline(deadline), move |_, _, _| {
            timer_due.set(true);
            TimeoutAction::Drop
        }) {
            Ok(token) => {
                self.armed_timer = Some((token, deadline));
            }
            Err(err) => {
                warn!("failed to arm virtual output frame timer: {err}");
            }
        }
    }

    fn disarm_timer(&mut self, loop_handle: &LoopHandle<'static, LeafState>) {
        if let Some((token, _)) = self.armed_timer.take() {
            loop_handle.remove(token);
        }
        self.timer_due.set(false);
    }
}

/// Convert a refresh rate in millihertz (e.g. `60_000` for 60 Hz) to a per-frame [`Duration`].
#[must_use]
pub fn frame_interval_for_refresh_mhz(refresh_mhz: i32) -> Duration {
    let mhz = u64::from(refresh_mhz.max(1) as u32);
    Duration::from_nanos((1_000_000_000_000u64 / mhz).max(1_000_000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_interval_matches_refresh_mhz() {
        // 60 Hz -> ~16.666 ms
        let d60 = frame_interval_for_refresh_mhz(60_000);
        assert!(d60 >= Duration::from_micros(16_600) && d60 <= Duration::from_micros(16_700));

        // 120 Hz -> ~8.333 ms
        let d120 = frame_interval_for_refresh_mhz(120_000);
        assert!(d120 >= Duration::from_micros(8_300) && d120 <= Duration::from_micros(8_400));

        // 144 Hz -> ~6.944 ms
        let d144 = frame_interval_for_refresh_mhz(144_000);
        assert!(d144 >= Duration::from_micros(6_900) && d144 <= Duration::from_micros(7_000));
    }
}
