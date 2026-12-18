//! Zero-allocation per-output frame-pacing and latency telemetry.
//!
//! Each active output maintains fixed-size rolling ring buffers (`PERF_WINDOW_CAPACITY`
//! samples) so recording on the compositor hot path performs zero heap allocations.
//! Percentiles are computed on demand when `leafctl query perf` is invoked.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use leaf_core::MonitorId;
use leaf_ipc::{LatencyStatsSnapshot, OutputPerfSnapshot, PerfSnapshot};

/// Number of recent samples retained per metric in each rolling ring buffer.
pub const PERF_WINDOW_CAPACITY: usize = 512;

/// Fixed-capacity rolling ring buffer storing microsecond latency samples.
#[derive(Debug, Clone)]
pub struct RingHistogram {
    samples: Box<[u64; PERF_WINDOW_CAPACITY]>,
    write_idx: usize,
    len: usize,
}

impl Default for RingHistogram {
    fn default() -> Self {
        Self::new()
    }
}

impl RingHistogram {
    /// Allocate a fresh zeroed ring buffer (called once at compositor/output creation).
    #[must_use]
    pub fn new() -> Self {
        Self {
            samples: Box::new([0; PERF_WINDOW_CAPACITY]),
            write_idx: 0,
            len: 0,
        }
    }

    /// Record a single microsecond sample in O(1) time with zero heap allocations.
    #[inline]
    pub fn record_us(&mut self, value_us: u64) {
        self.samples[self.write_idx] = value_us;
        self.write_idx = (self.write_idx + 1) % PERF_WINDOW_CAPACITY;
        if self.len < PERF_WINDOW_CAPACITY {
            self.len += 1;
        }
    }

    /// Record a [`Duration`] converted to microseconds (saturating to `u64::MAX`).
    #[inline]
    pub fn record_duration(&mut self, duration: Duration) {
        let us = u64::try_from(duration.as_micros()).unwrap_or(u64::MAX);
        self.record_us(us);
    }

    /// Number of valid samples currently stored (`0..=PERF_WINDOW_CAPACITY`).
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether no samples have been recorded yet.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Compute nearest-rank p50/p95/p99/max summary percentiles over the current window.
    #[must_use]
    pub fn snapshot(&self) -> LatencyStatsSnapshot {
        if self.len == 0 {
            return LatencyStatsSnapshot::default();
        }
        let mut sorted = Vec::with_capacity(self.len);
        sorted.extend_from_slice(&self.samples[..self.len]);
        sorted.sort_unstable();

        let pct = |p: usize| -> u64 {
            let idx = (self.len * p)
                .div_ceil(100)
                .saturating_sub(1)
                .min(self.len - 1);
            sorted[idx]
        };

        LatencyStatsSnapshot {
            samples: u32::try_from(self.len).unwrap_or(u32::MAX),
            p50_us: pct(50),
            p95_us: pct(95),
            p99_us: pct(99),
            max_us: sorted[self.len - 1],
        }
    }
}

/// Measurements captured when a frame is rendered and queued to DRM.
#[derive(Debug, Clone, Copy)]
pub struct QueuedFrameSample {
    pub render_start: Instant,
    pub queue_done: Instant,
    pub scene_assembly: Duration,
    pub render_frame: Duration,
    pub queue_frame: Duration,
    pub sync_wait: Duration,
    pub primary_scanout: bool,
    pub overlay_scanout: bool,
    pub vrr_active: bool,
    pub refresh_mhz: u32,
}

/// Per-output rolling metrics and in-flight frame timestamps.
#[derive(Debug, Clone)]
pub struct OutputMetrics {
    pub output_name: String,
    pub refresh_mhz: u32,
    pub vrr_active: bool,
    pub frames_presented: u64,
    pub empty_damage_frames: u64,
    pub primary_scanout_frames: u64,
    pub overlay_scanout_frames: u64,
    pub cursor_only_flips: u64,
    pub cursor_locked_out_commits: u64,
    pub vblank_throttled: u64,
    pub missed_deadlines: u64,
    pub scene_assembly: RingHistogram,
    pub render_frame: RingHistogram,
    pub queue_frame: RingHistogram,
    pub sync_wait: RingHistogram,
    pub commit_to_render: RingHistogram,
    pub render_to_vblank: RingHistogram,
    pub commit_to_vblank: RingHistogram,
    pending_client_commit: Option<Instant>,
    pending_cursor_only: bool,
    in_flight_queue_time: Option<Instant>,
    in_flight_commit_time: Option<Instant>,
    in_flight_is_cursor_only: bool,
    in_flight_cursor_lockout_counted: bool,
}

impl OutputMetrics {
    #[must_use]
    pub fn new(output_name: String, refresh_mhz: u32) -> Self {
        Self {
            output_name,
            refresh_mhz,
            vrr_active: false,
            frames_presented: 0,
            empty_damage_frames: 0,
            primary_scanout_frames: 0,
            overlay_scanout_frames: 0,
            cursor_only_flips: 0,
            cursor_locked_out_commits: 0,
            vblank_throttled: 0,
            missed_deadlines: 0,
            scene_assembly: RingHistogram::new(),
            render_frame: RingHistogram::new(),
            queue_frame: RingHistogram::new(),
            sync_wait: RingHistogram::new(),
            commit_to_render: RingHistogram::new(),
            render_to_vblank: RingHistogram::new(),
            commit_to_vblank: RingHistogram::new(),
            pending_client_commit: None,
            pending_cursor_only: false,
            in_flight_queue_time: None,
            in_flight_commit_time: None,
            in_flight_is_cursor_only: false,
            in_flight_cursor_lockout_counted: false,
        }
    }

    /// Build a serializable snapshot of this output's rolling metrics.
    #[must_use]
    pub fn snapshot(&self) -> OutputPerfSnapshot {
        OutputPerfSnapshot {
            output_name: self.output_name.clone(),
            refresh_mhz: self.refresh_mhz,
            vrr_active: self.vrr_active,
            frames_presented: self.frames_presented,
            empty_damage_frames: self.empty_damage_frames,
            primary_scanout_frames: self.primary_scanout_frames,
            overlay_scanout_frames: self.overlay_scanout_frames,
            cursor_only_flips: self.cursor_only_flips,
            cursor_locked_out_commits: self.cursor_locked_out_commits,
            vblank_throttled: self.vblank_throttled,
            missed_deadlines: self.missed_deadlines,
            scene_assembly: self.scene_assembly.snapshot(),
            render_frame: self.render_frame.snapshot(),
            queue_frame: self.queue_frame.snapshot(),
            sync_wait: self.sync_wait.snapshot(),
            commit_to_render: self.commit_to_render.snapshot(),
            render_to_vblank: self.render_to_vblank.snapshot(),
            commit_to_vblank: self.commit_to_vblank.snapshot(),
        }
    }
}

/// Compositor-wide performance and frame-pacing telemetry store.
#[derive(Debug, Default)]
pub struct PerfMetrics {
    event_to_flush: RingHistogram,
    outputs: HashMap<MonitorId, OutputMetrics>,
}

impl PerfMetrics {
    /// Create a new telemetry store.
    #[must_use]
    pub fn new() -> Self {
        Self {
            event_to_flush: RingHistogram::new(),
            outputs: HashMap::new(),
        }
    }

    /// Ensure an output entry exists and keep its name and refresh rate up to date.
    pub fn ensure_output(&mut self, monitor_id: MonitorId, output_name: &str, refresh_mhz: u32) {
        if let Some(entry) = self.outputs.get_mut(&monitor_id) {
            if entry.output_name != output_name {
                entry.output_name.clear();
                entry.output_name.push_str(output_name);
            }
            entry.refresh_mhz = refresh_mhz;
        } else {
            self.outputs.insert(
                monitor_id,
                OutputMetrics::new(output_name.to_string(), refresh_mhz),
            );
        }
    }

    /// Remove metrics for a disconnected output.
    pub fn remove_output(&mut self, monitor_id: MonitorId) {
        self.outputs.remove(&monitor_id);
    }

    /// Record latency between waking up to dispatch input/DRM/Wayland events and flushing
    /// outbound Wayland messages to clients.
    #[inline]
    pub fn record_event_to_flush(&mut self, duration: Duration) {
        self.event_to_flush.record_duration(duration);
    }

    /// Record a client `wl_surface.commit` targeting `monitor_id`.
    ///
    /// Preserves the earliest uncommitted timestamp for the upcoming frame and detects when a
    /// client commit arrives while a cursor-only flip is holding the CRTC in `WaitingForVBlank`.
    #[inline]
    pub fn record_client_commit(&mut self, monitor_id: MonitorId, now: Instant) {
        let Some(out) = self.outputs.get_mut(&monitor_id) else {
            return;
        };
        if out.pending_client_commit.is_none() {
            out.pending_client_commit = Some(now);
        }
        out.pending_cursor_only = false;
        if out.in_flight_is_cursor_only && !out.in_flight_cursor_lockout_counted {
            out.cursor_locked_out_commits = out.cursor_locked_out_commits.saturating_add(1);
            out.in_flight_cursor_lockout_counted = true;
        }
    }

    /// Record a cursor-only redraw request on `monitor_id`.
    #[inline]
    pub fn record_cursor_redraw(&mut self, monitor_id: MonitorId) {
        let Some(out) = self.outputs.get_mut(&monitor_id) else {
            return;
        };
        if out.pending_client_commit.is_none() {
            out.pending_cursor_only = true;
        }
    }

    /// Clear `pending_cursor_only` when a non-cursor compositor redraw (e.g. focus/layout change)
    /// is scheduled for `monitor_id`.
    #[inline]
    pub fn clear_cursor_only_pending(&mut self, monitor_id: MonitorId) {
        if let Some(out) = self.outputs.get_mut(&monitor_id) {
            out.pending_cursor_only = false;
        }
    }

    /// Returns `true` when the only pending redraw recorded for `monitor_id` is a cursor-only
    /// motion update (with no uncommitted client surface damage).
    #[must_use]
    #[inline]
    pub fn is_cursor_only_pending(&self, monitor_id: MonitorId) -> bool {
        self.outputs
            .get(&monitor_id)
            .is_some_and(|out| out.pending_cursor_only && out.pending_client_commit.is_none())
    }

    /// Record an empty-damage frame (no page-flip queued).
    #[inline]
    pub fn record_empty_damage(
        &mut self,
        monitor_id: MonitorId,
        scene_assembly: Duration,
        render_frame: Duration,
        vrr_active: bool,
        refresh_mhz: u32,
    ) {
        let Some(out) = self.outputs.get_mut(&monitor_id) else {
            return;
        };
        out.vrr_active = vrr_active;
        out.refresh_mhz = refresh_mhz;
        out.empty_damage_frames = out.empty_damage_frames.saturating_add(1);
        out.scene_assembly.record_duration(scene_assembly);
        out.render_frame.record_duration(render_frame);
        out.pending_client_commit = None;
        out.pending_cursor_only = false;
    }

    /// Record a frame that was successfully rendered and queued to DRM.
    #[inline]
    pub fn record_frame_queued(&mut self, monitor_id: MonitorId, sample: QueuedFrameSample) {
        let Some(out) = self.outputs.get_mut(&monitor_id) else {
            return;
        };
        out.vrr_active = sample.vrr_active;
        out.refresh_mhz = sample.refresh_mhz;
        out.scene_assembly.record_duration(sample.scene_assembly);
        out.render_frame.record_duration(sample.render_frame);
        out.queue_frame.record_duration(sample.queue_frame);
        out.sync_wait.record_duration(sample.sync_wait);

        if sample.primary_scanout {
            out.primary_scanout_frames = out.primary_scanout_frames.saturating_add(1);
        }
        if sample.overlay_scanout {
            out.overlay_scanout_frames = out.overlay_scanout_frames.saturating_add(1);
        }

        let commit_time = out.pending_client_commit.take();
        let is_cursor_only = commit_time.is_none() && out.pending_cursor_only;
        out.pending_cursor_only = false;

        if let Some(t_commit) = commit_time {
            out.commit_to_render
                .record_duration(sample.render_start.saturating_duration_since(t_commit));
        } else if is_cursor_only {
            out.cursor_only_flips = out.cursor_only_flips.saturating_add(1);
        }

        out.in_flight_queue_time = Some(sample.queue_done);
        out.in_flight_commit_time = commit_time;
        out.in_flight_is_cursor_only = is_cursor_only;
        out.in_flight_cursor_lockout_counted = false;
    }

    /// Record a DRM VBlank completing the in-flight frame on `monitor_id`.
    #[inline]
    pub fn record_vblank(&mut self, monitor_id: MonitorId, now: Instant) {
        let Some(out) = self.outputs.get_mut(&monitor_id) else {
            return;
        };
        out.frames_presented = out.frames_presented.saturating_add(1);
        if let Some(t_queue) = out.in_flight_queue_time.take() {
            out.render_to_vblank
                .record_duration(now.saturating_duration_since(t_queue));
        }
        if let Some(t_commit) = out.in_flight_commit_time.take() {
            out.commit_to_vblank
                .record_duration(now.saturating_duration_since(t_commit));
        }
        out.in_flight_is_cursor_only = false;
        out.in_flight_cursor_lockout_counted = false;
    }

    /// Record a VBlank deferred by `VBlankThrottle`.
    #[inline]
    pub fn record_vblank_throttled(&mut self, monitor_id: MonitorId) {
        if let Some(out) = self.outputs.get_mut(&monitor_id) {
            out.vblank_throttled = out.vblank_throttled.saturating_add(1);
        }
    }

    /// Record a missed late-latching render deadline on `monitor_id`.
    #[inline]
    pub fn record_missed_deadline(&mut self, monitor_id: MonitorId) {
        if let Some(out) = self.outputs.get_mut(&monitor_id) {
            out.missed_deadlines = out.missed_deadlines.saturating_add(1);
        }
    }

    /// Clear in-flight state if a queued frame is reset (e.g., `ContextLost` or output reset).
    #[inline]
    pub fn reset_in_flight(&mut self, monitor_id: MonitorId) {
        if let Some(out) = self.outputs.get_mut(&monitor_id) {
            out.in_flight_queue_time = None;
            out.in_flight_commit_time = None;
            out.in_flight_is_cursor_only = false;
            out.in_flight_cursor_lockout_counted = false;
        }
    }

    /// Build a deterministic serializable [`PerfSnapshot`] for `leafctl query perf`.
    #[must_use]
    pub fn snapshot(&self) -> PerfSnapshot {
        let mut outputs: Vec<OutputPerfSnapshot> =
            self.outputs.values().map(OutputMetrics::snapshot).collect();
        outputs.sort_by(|a, b| a.output_name.cmp(&b.output_name));

        PerfSnapshot {
            window_capacity: u32::try_from(PERF_WINDOW_CAPACITY).unwrap_or(u32::MAX),
            event_to_flush: self.event_to_flush.snapshot(),
            outputs,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use leaf_core::{CoreConfig, Rect, State};

    use super::*;

    fn test_monitor_id() -> MonitorId {
        let mut core = State::new(CoreConfig::default());
        let (mid, _) = core.on_monitor_added(
            "DP-1".into(),
            Rect::new(0, 0, 3840, 2160),
            Rect::new(0, 0, 3840, 2160),
        );
        mid
    }

    #[test]
    fn ring_histogram_computes_exact_percentiles_and_wraps() {
        let mut ring = RingHistogram::new();
        assert!(ring.is_empty());
        assert_eq!(ring.snapshot(), LatencyStatsSnapshot::default());

        for v in 1..=100u64 {
            ring.record_us(v * 10);
        }
        let snap = ring.snapshot();
        assert_eq!(snap.samples, 100);
        assert_eq!(snap.p50_us, 500);
        assert_eq!(snap.p95_us, 950);
        assert_eq!(snap.p99_us, 990);
        assert_eq!(snap.max_us, 1000);

        // Overfill past PERF_WINDOW_CAPACITY with constant 42us to verify wrap-around.
        for _ in 0..PERF_WINDOW_CAPACITY {
            ring.record_us(42);
        }
        let wrapped = ring.snapshot();
        assert_eq!(wrapped.samples as usize, PERF_WINDOW_CAPACITY);
        assert_eq!(wrapped.p50_us, 42);
        assert_eq!(wrapped.p99_us, 42);
        assert_eq!(wrapped.max_us, 42);
    }

    #[test]
    fn perf_metrics_tracks_commit_to_vblank_and_cursor_lockout() {
        let mid = test_monitor_id();
        let mut metrics = PerfMetrics::new();
        metrics.ensure_output(mid, "DP-1", 144_000);

        let t0 = Instant::now();
        // 1. Cursor-only flip starts.
        metrics.record_cursor_redraw(mid);
        metrics.record_frame_queued(
            mid,
            QueuedFrameSample {
                render_start: t0 + Duration::from_micros(50),
                queue_done: t0 + Duration::from_micros(250),
                scene_assembly: Duration::from_micros(40),
                render_frame: Duration::from_micros(120),
                queue_frame: Duration::from_micros(80),
                sync_wait: Duration::ZERO,
                primary_scanout: false,
                overlay_scanout: false,
                vrr_active: false,
                refresh_mhz: 144_000,
            },
        );

        // 2. Client commits twice while cursor flip is in-flight -> counts once as locked out.
        metrics.record_client_commit(mid, t0 + Duration::from_millis(1));
        metrics.record_client_commit(mid, t0 + Duration::from_millis(2));
        metrics.record_vblank(mid, t0 + Duration::from_millis(7));

        // 3. Next frame picks up the pending client commit and completes on VBlank.
        metrics.record_frame_queued(
            mid,
            QueuedFrameSample {
                render_start: t0 + Duration::from_millis(7),
                queue_done: t0 + Duration::from_millis(7) + Duration::from_micros(300),
                scene_assembly: Duration::from_micros(60),
                render_frame: Duration::from_micros(150),
                queue_frame: Duration::from_micros(90),
                sync_wait: Duration::from_micros(10),
                primary_scanout: true,
                overlay_scanout: false,
                vrr_active: true,
                refresh_mhz: 144_000,
            },
        );
        metrics.record_vblank(mid, t0 + Duration::from_millis(14));

        let snap = metrics.snapshot();
        assert_eq!(snap.outputs.len(), 1);
        let out = &snap.outputs[0];
        assert_eq!(out.output_name, "DP-1");
        assert_eq!(out.frames_presented, 2);
        assert_eq!(out.cursor_only_flips, 1);
        assert_eq!(out.cursor_locked_out_commits, 1);
        assert_eq!(out.primary_scanout_frames, 1);
        assert!(out.vrr_active);
        assert_eq!(out.commit_to_render.samples, 1);
        assert_eq!(out.commit_to_render.p50_us, 6_000);
        assert_eq!(out.commit_to_vblank.samples, 1);
        assert_eq!(out.commit_to_vblank.p50_us, 13_000);
        assert_eq!(out.render_to_vblank.samples, 2);
    }
}
