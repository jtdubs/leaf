//! DRM/GBM/EGL device management, connector discovery, CRTC allocation,
//! `zwp_linux_dmabuf_v1` feedback tranches, and live multi-output reconciliation.

mod connector;
mod edid;
pub mod gamma;
pub mod multigpu;
mod output_mgmt;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::error::Error;
use std::hash::Hash;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};
use std::{env, mem};

use calloop::timer::{TimeoutAction, Timer};
use calloop::{LoopHandle, RegistrationToken};
use leaf_config::CursorConfig;
use leaf_core::MonitorId;
use smithay::backend::allocator::format::FormatSet;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::allocator::{Format, Fourcc};
use smithay::backend::drm::compositor::DrmCompositor;
use smithay::backend::drm::exporter::gbm::GbmFramebufferExporter;
use smithay::backend::drm::{
    DrmDevice, DrmDeviceFd, DrmError, DrmEvent, DrmEventMetadata, DrmNode, VrrSupport,
};
use smithay::backend::egl::context::ContextPriority;
use smithay::backend::egl::{EGLDevice, EGLDisplay};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::multigpu::GpuManager;
use smithay::backend::renderer::multigpu::gbm::GbmGlesBackend;
use smithay::backend::renderer::{ImportDma, ImportEgl};
use smithay::backend::session::Session;
use smithay::backend::session::libseat::LibSeatSession;
use smithay::output::OutputModeSource;
use smithay::reexports::drm::control::atomic::AtomicModeReq;
use smithay::reexports::drm::control::{
    AtomicCommitFlags, Device as ControlDevice, Mode as DrmMode, ResourceHandle,
    connector as drm_connector, crtc, property,
};
use smithay::reexports::drm::{Device as DrmCapDevice, DriverCapability};
use smithay::reexports::rustix::fs::OFlags;
use smithay::reexports::wayland_protocols_wlr::export_dmabuf::v1::server::zwlr_export_dmabuf_frame_v1::CancelReason;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{DeviceFd, Scale};
use smithay::wayland::dmabuf::DmabufFeedback;
use smithay::wayland::image_copy_capture::CaptureFailureReason;
use tracing::{debug, error, info, warn};

use crate::backend::output_config::{
    self, ActiveOutputSnapshot, DiscoveredOutput, OutputChange, ResolvedOutput,
};
use crate::backend::udev::UdevLoopEvent;
use crate::backend::udev::surface::{
    DrmOutputSurface, FrameScheduler, HwCursorPolicy, LeafDrmCompositor, OutputSurfaceRole,
    OverlayScanoutPolicy, RenderQueueOutcome, RenderScheduleDecision, VBlankState, VBlankThrottle,
    VrrPolicy, compute_vblank_throttle_delay, vblank_timestamp_from_metadata,
};
use crate::backend::virtual_output::VirtualOutputManager;
use crate::handlers::{drm_lease, export_dmabuf, image_capture, screencopy};
use crate::render::cursor::CursorThemeCache;
use crate::state::{LeafState, SessionLockState};

pub use self::connector::{
    ConnectorContentTypeProp, LeasableConnectorDiff, ScannedConnector, diff_leasable_connectors,
    drm_mode_to_connector_mode, format_lease_connector_description, plan_lease_crtc_assignment,
};

use self::connector::{
    assign_crtcs_with_reserved, disambiguate_connectors, find_matching_drm_mode, scan_connectors,
    select_free_crtc,
};
use self::gamma::GammaMode;
use self::multigpu::{
    GpuRenderRoute, build_dmabuf_feedback_spec, dmabuf_import_node_order, elect_primary_gpu,
    filter_intel_ccs_modifiers, invalid_modifier_fallback_formats, prime_linear_fallback_formats,
    select_gpu_render_route,
};

/// Preferred scanout color formats in priority order (opaque formats first so primary-plane
/// direct scanout is not blocked by an alpha-bearing swapchain format).
const SUPPORTED_COLOR_FORMATS: &[Fourcc] = &[
    Fourcc::Xrgb8888,
    Fourcc::Xbgr8888,
    Fourcc::Argb8888,
    Fourcc::Abgr8888,
];

/// Compact tag of [`SessionLockState`] used to detect lock transitions (including
/// `Locked -> LockedClientDied`) and force mirror CRTC redraws immediately.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum SessionLockTag {
    #[default]
    Unlocked,
    Locked,
    LockedClientDied,
}

impl SessionLockTag {
    #[must_use]
    const fn from_state(lock: &SessionLockState) -> Self {
        match lock {
            SessionLockState::Unlocked => Self::Unlocked,
            SessionLockState::Locked { .. } => Self::Locked,
            SessionLockState::LockedClientDied => Self::LockedClientDied,
        }
    }
}

/// Per-GPU DRM + GBM + scanout state.
pub struct DrmGpu {
    pub node: DrmNode,
    pub render_node: Option<DrmNode>,
    // SAFETY: Rust drops struct fields in declaration order. `surfaces` (which hold
    // `DrmCompositor`s and framebuffers), `allocator`, and `exporter` MUST be declared before
    // `gbm` and `drm` so all GBM buffers and DRM framebuffers are released while the underlying
    // `GbmDevice` and `DrmDevice` are still alive (Smithay #1102).
    pub surfaces: HashMap<crtc::Handle, DrmOutputSurface>,
    pub allocator: GbmAllocator<DrmDeviceFd>,
    pub exporter: GbmFramebufferExporter<DrmDeviceFd>,
    pub gbm: GbmDevice<DrmDeviceFd>,
    pub drm: DrmDevice,
    pub notifier_token: RegistrationToken,
    pub scanned_connectors: HashMap<String, ScannedConnector>,
    /// Per-surface `zwp_linux_dmabuf_v1` feedback tranches for windows displayed on this GPU's
    /// outputs (strictly anchored on `render_node.dev_id()`, never mismatched `cardN` dev IDs).
    pub surface_dmabuf_feedback: Option<DmabufFeedback>,
    /// Whether the kernel DRM driver advertises asynchronous page-flip support
    /// (`DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP` or `DRM_CAP_ASYNC_PAGE_FLIP`).
    pub async_page_flip_capable: bool,
    /// Per-GPU bounded backoff state for `DrmEvent::Error` VBlank recovery so persistent hardware
    /// errors never busy-spin.
    pub error_backoff: DrmErrorBackoff,
}

/// Maximum immediate `DrmEvent::Error` recovery attempts allowed within [`DRM_ERROR_WINDOW`]
/// before entering cooldown.
const DRM_ERROR_MAX_ATTEMPTS: u32 = 5;
/// Sliding window for counting consecutive `DrmEvent::Error` recovery attempts.
const DRM_ERROR_WINDOW: Duration = Duration::from_secs(30);
/// Base backoff duration between `DrmEvent::Error` recovery attempts (doubles per attempt, capped
/// at [`DRM_ERROR_MAX_BACKOFF`]).
const DRM_ERROR_BASE_BACKOFF: Duration = Duration::from_millis(50);
/// Maximum per-attempt backoff duration for `DrmEvent::Error` recovery.
const DRM_ERROR_MAX_BACKOFF: Duration = Duration::from_secs(5);
/// Cooldown duration once [`DRM_ERROR_MAX_ATTEMPTS`] are exhausted within [`DRM_ERROR_WINDOW`].
const DRM_ERROR_CAP_COOLDOWN: Duration = Duration::from_secs(10);

/// Decision returned by [`DrmErrorBackoff::on_drm_error`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrmErrorDecision {
    /// Session is paused (VT-switch race); ignore without mutating state or scheduling redraws.
    IgnorePaused,
    /// Proceed with immediate surface reset and redraw re-queueing.
    RecoverNow { attempt: u32 },
    /// Recovery is rate-limited; reset wedged VBlank state and defer redraw retry until `retry_at`.
    Backoff { retry_at: Instant },
}

/// Per-GPU bounded backoff state machine for `DrmEvent::Error` recovery.
///
/// Ensures a transient DRM page-flip/access error immediately unwedges `VBlankState` and
/// re-queues redraws, while persistent hardware errors back off exponentially and never busy-spin.
#[derive(Debug, Clone, Default)]
pub struct DrmErrorBackoff {
    attempts_in_window: u32,
    window_start: Option<Instant>,
    next_allowed_at: Option<Instant>,
    backoff_until: Option<Instant>,
}

impl DrmErrorBackoff {
    /// Active backoff deadline until which redraws for this GPU should be deferred.
    #[must_use]
    pub const fn retry_at(&self) -> Option<Instant> {
        self.backoff_until
    }

    /// Returns `true` if redraws on this GPU are currently deferred by backoff at `now`.
    #[must_use]
    pub fn is_backed_off(&self, now: Instant) -> bool {
        self.backoff_until.is_some_and(|until| now < until)
    }

    /// Clear `backoff_until` once `now` has reached or passed the deadline.
    pub fn clear_elapsed_backoff(&mut self, now: Instant) {
        if self.backoff_until.is_some_and(|until| now >= until) {
            self.backoff_until = None;
        }
    }

    /// Record an incoming `DrmEvent::Error` at `now` and decide whether to recover immediately,
    /// ignore because the session is paused, or defer retries under backoff.
    pub fn on_drm_error(&mut self, session_paused: bool, now: Instant) -> DrmErrorDecision {
        if session_paused {
            return DrmErrorDecision::IgnorePaused;
        }

        if let Some(until) = self.next_allowed_at
            && now < until
        {
            self.backoff_until = Some(until);
            return DrmErrorDecision::Backoff { retry_at: until };
        }

        if let Some(start) = self.window_start
            && now.saturating_duration_since(start) >= DRM_ERROR_WINDOW
        {
            self.attempts_in_window = 0;
            self.window_start = None;
        }

        if self.attempts_in_window >= DRM_ERROR_MAX_ATTEMPTS {
            let until = now + DRM_ERROR_CAP_COOLDOWN;
            self.next_allowed_at = Some(until);
            self.backoff_until = Some(until);
            self.attempts_in_window = 0;
            self.window_start = None;
            return DrmErrorDecision::Backoff { retry_at: until };
        }

        if self.window_start.is_none() {
            self.window_start = Some(now);
        }
        self.attempts_in_window = self.attempts_in_window.saturating_add(1);
        let shift = self.attempts_in_window.saturating_sub(1);
        let mult = 1u32.checked_shl(shift).unwrap_or(u32::MAX);
        let delay = DRM_ERROR_BASE_BACKOFF
            .saturating_mul(mult)
            .min(DRM_ERROR_MAX_BACKOFF);
        self.next_allowed_at = Some(now + delay);
        self.backoff_until = None;
        DrmErrorDecision::RecoverNow {
            attempt: self.attempts_in_window,
        }
    }

    /// Record a successful `DrmEvent::VBlank`, clearing any prior error streak and backoff.
    pub fn on_vblank(&mut self) {
        self.reset();
    }

    /// Clear all error counters and backoff timers (e.g. on VT activate or system resume).
    pub fn reset(&mut self) {
        self.attempts_in_window = 0;
        self.window_start = None;
        self.next_allowed_at = None;
        self.backoff_until = None;
    }
}

/// Maximum full GPU/EGL recovery attempts allowed within [`GPU_RECOVERY_WINDOW`] before
/// entering cooldown/cap.
const GPU_RECOVERY_MAX_ATTEMPTS: u32 = 3;
/// Sliding window for counting consecutive GPU recovery attempts.
const GPU_RECOVERY_WINDOW: Duration = Duration::from_secs(30);
/// Base backoff duration between GPU recovery attempts (doubles per attempt within window).
const GPU_RECOVERY_BASE_BACKOFF: Duration = Duration::from_secs(1);
/// Cooldown duration once [`GPU_RECOVERY_MAX_ATTEMPTS`] are exhausted within [`GPU_RECOVERY_WINDOW`].
const GPU_RECOVERY_CAP_COOLDOWN: Duration = Duration::from_secs(30);

/// Decision returned by [`GpuResetRecoveryPolicy::request_recovery`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuRecoveryDecision {
    /// Proceed with full EGL/`GpuManager` + CRTC compositor teardown-and-rebuild now.
    Proceed { attempt: u32 },
    /// Recovery is currently rate-limited (backoff or attempt cap active); defer until `retry_at`.
    Backoff { retry_at: Instant },
}

/// Outcome of attempting a `ContextLost` GPU/EGL recovery pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextLostRecovery {
    /// Full GPU/EGL and CRTC surface rebuild completed.
    Recovered,
    /// Recovery was rate-limited by exponential backoff until the given instant.
    Backoff(Instant),
    /// Recovery failed before surfaces could be rebuilt.
    Failed,
}

/// Bounded backoff / rate-limiting state machine for full GPU reset (`ContextLost`) recovery.
///
/// Prevents a permanently hung or wedged GPU from spin-looping EGL/`DrmCompositor` rebuilds,
/// while automatically resetting its attempt counter once frames queue successfully or the
/// compositor runs cleanly past [`GPU_RECOVERY_WINDOW`].
#[derive(Debug, Clone, Default)]
pub struct GpuResetRecoveryPolicy {
    attempts_in_window: u32,
    window_start: Option<Instant>,
    next_allowed_at: Option<Instant>,
    backoff_until: Option<Instant>,
}

impl GpuResetRecoveryPolicy {
    /// Returns the active backoff deadline if a recovery attempt was rate-limited (or failed)
    /// and redraws should wait before retrying.
    #[must_use]
    pub const fn retry_at(&self) -> Option<Instant> {
        self.backoff_until
    }

    /// Request permission to execute a full GPU/EGL `ContextLost` recovery at `now`.
    pub fn request_recovery(&mut self, now: Instant) -> GpuRecoveryDecision {
        if let Some(until) = self.next_allowed_at
            && now < until
        {
            self.backoff_until = Some(until);
            return GpuRecoveryDecision::Backoff { retry_at: until };
        }

        if let Some(start) = self.window_start
            && now.saturating_duration_since(start) >= GPU_RECOVERY_WINDOW
        {
            self.attempts_in_window = 0;
            self.window_start = None;
        }

        if self.attempts_in_window >= GPU_RECOVERY_MAX_ATTEMPTS {
            let until = now + GPU_RECOVERY_CAP_COOLDOWN;
            self.next_allowed_at = Some(until);
            self.backoff_until = Some(until);
            self.attempts_in_window = 0;
            self.window_start = None;
            return GpuRecoveryDecision::Backoff { retry_at: until };
        }

        if self.window_start.is_none() {
            self.window_start = Some(now);
        }
        self.attempts_in_window = self.attempts_in_window.saturating_add(1);
        let backoff_mult = 1u32
            .checked_shl(self.attempts_in_window.saturating_sub(1))
            .unwrap_or(u32::MAX);
        let delay = GPU_RECOVERY_BASE_BACKOFF.saturating_mul(backoff_mult);
        self.next_allowed_at = Some(now + delay);
        self.backoff_until = None;
        GpuRecoveryDecision::Proceed {
            attempt: self.attempts_in_window,
        }
    }

    /// Activate backoff until the next allowed recovery instant when a `Proceed` attempt itself
    /// fails before rebuilding surfaces (e.g. `GpuManager::new` error).
    pub fn enter_backoff_after_failure(&mut self) -> Option<Instant> {
        self.backoff_until = self.next_allowed_at;
        self.backoff_until
    }

    /// Record that a frame queued successfully to DRM, clearing any prior recovery streak.
    pub fn on_frame_queued(&mut self) {
        self.reset();
    }

    /// Clear all recovery attempt counters and backoff timers (e.g. on VT activate).
    pub fn reset(&mut self) {
        self.attempts_in_window = 0;
        self.window_start = None;
        self.next_allowed_at = None;
        self.backoff_until = None;
    }
}

/// Manages all DRM GPUs, EGL/GBM multi-GPU renderer state, and active CRTC surfaces.
pub struct DrmManager {
    pub primary_gpu: DrmNode,
    pub primary_render_node: Option<DrmNode>,
    pub gpus: GpuManager<GbmGlesBackend<GlesRenderer, DrmDeviceFd>>,
    pub devices: HashMap<DrmNode, DrmGpu>,
    pub monitor_to_crtc: HashMap<MonitorId, (DrmNode, crtc::Handle)>,
    pub dmabuf_initialized: bool,
    pub cursor_cache: CursorThemeCache,
    pub damaged_monitors: HashSet<MonitorId>,
    pub mirror_redraw_pending: HashSet<(DrmNode, crtc::Handle)>,
    pub virtual_outputs: VirtualOutputManager,
    loop_handle: LoopHandle<'static, LeafState>,
    gpu_recovery: GpuResetRecoveryPolicy,
    last_session_lock: SessionLockTag,
    redraw_scratch: Vec<MonitorId>,
    mirror_redraw_scratch: Vec<(DrmNode, crtc::Handle)>,
}

impl DrmManager {
    /// Create a new [`DrmManager`] anchored on `primary_gpu`.
    pub fn new(
        primary_gpu: DrmNode,
        cursor_config: &CursorConfig,
        loop_handle: LoopHandle<'static, LeafState>,
    ) -> Result<Self, Box<dyn Error>> {
        let gpus = GpuManager::new(GbmGlesBackend::with_context_priority(ContextPriority::High))?;
        Ok(Self {
            primary_gpu,
            primary_render_node: None,
            gpus,
            devices: HashMap::new(),
            monitor_to_crtc: HashMap::new(),
            dmabuf_initialized: false,
            cursor_cache: CursorThemeCache::from_config(cursor_config),
            damaged_monitors: HashSet::new(),
            mirror_redraw_pending: HashSet::new(),
            virtual_outputs: VirtualOutputManager::new(),
            loop_handle,
            gpu_recovery: GpuResetRecoveryPolicy::default(),
            last_session_lock: SessionLockTag::Unlocked,
            redraw_scratch: Vec::new(),
            mirror_redraw_scratch: Vec::new(),
        })
    }

    /// Rebuild the cached XCursor theme textures after a live `cursor` config reload.
    pub fn rebuild_cursor_cache(&mut self, cursor_config: &CursorConfig) {
        self.cursor_cache = CursorThemeCache::from_config(cursor_config);
    }

    /// Open a DRM device via `libseat`, initialize GBM/EGL/GlesRenderer, register its
    /// vblank notifier on `loop_handle`, advertise `zwp_linux_dmabuf_v1` feedback on the
    /// primary GPU, and reconcile connected outputs.
    pub fn add_device(
        &mut self,
        node: DrmNode,
        path: &Path,
        session: &mut LibSeatSession,
        loop_handle: &LoopHandle<'static, LeafState>,
        event_queue: &Rc<RefCell<VecDeque<UdevLoopEvent>>>,
        state: &mut LeafState,
    ) -> Result<(), Box<dyn Error>> {
        if self.devices.contains_key(&node) {
            debug!("DRM device {node} already tracked; skipping duplicate add");
            return Ok(());
        }

        let raw_fd = session.open(
            path,
            OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
        )?;
        let fd = DrmDeviceFd::new(DeviceFd::from(raw_fd));

        let (drm, notifier) = DrmDevice::new(fd.clone(), true)?;
        let gbm = GbmDevice::new(fd)?;

        let queue_clone = Rc::clone(event_queue);
        let notifier_token = loop_handle.insert_source(notifier, move |event, metadata, _| {
            queue_clone.borrow_mut().push_back(UdevLoopEvent::Drm {
                node,
                event,
                metadata: metadata.take(),
            });
        })?;

        let render_node = match init_egl_render_node(&mut self.gpus, &gbm, node) {
            Ok(rn) => Some(rn),
            Err(err) => {
                warn!("EGL render node initialization failed for {node}: {err}");
                None
            }
        };

        let allocator = GbmAllocator::new(
            gbm.clone(),
            GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
        );
        let exporter = GbmFramebufferExporter::new(gbm.clone(), render_node.into());

        let other_names = self.other_gpu_connector_names(node);
        let scanned_connectors =
            disambiguate_connectors(node.minor(), scan_connectors(&drm), &other_names);
        let atomic_async_flip = drm
            .get_driver_capability(DriverCapability::AtomicASyncPageFlip)
            .is_ok_and(|v| v != 0);
        let legacy_async_flip = drm
            .get_driver_capability(DriverCapability::ASyncPageFlip)
            .is_ok_and(|v| v != 0);
        let async_page_flip_capable = atomic_async_flip || legacy_async_flip;
        info!(
            "opened DRM device {node} (render_node={render_node:?}, connected_outputs={}, \
             async_page_flip={async_page_flip_capable} [atomic={atomic_async_flip}, legacy={legacy_async_flip}])",
            scanned_connectors.len()
        );

        let old_primary_gpu = self.primary_gpu;
        let had_primary_device = self.devices.contains_key(&old_primary_gpu);
        let gpu = DrmGpu {
            node,
            render_node,
            drm,
            gbm,
            allocator,
            exporter,
            notifier_token,
            surfaces: HashMap::new(),
            scanned_connectors,
            surface_dmabuf_feedback: None,
            async_page_flip_capable,
            error_backoff: DrmErrorBackoff::default(),
        };
        self.devices.insert(node, gpu);

        self.reelect_primary_gpu("device add");

        // Reconcile `wp_linux_drm_syncobj_manager_v1` (explicit sync) against the elected
        // primary DRM device without leaking globals if the primary changes.
        if self.primary_gpu != old_primary_gpu || !had_primary_device {
            let primary_fd = self
                .devices
                .get(&self.primary_gpu)
                .map(|g| g.drm.device_fd().clone());
            state.reconcile_drm_syncobj_device(primary_fd);
        }

        // Initialize or refresh `zwp_linux_dmabuf_v1` default + per-GPU surface feedback.
        self.refresh_dmabuf_feedback(state);

        self.reconcile_outputs(state);
        if let Some(gpu) = self.devices.get(&node) {
            drm_lease::init_node(state, node, &gpu.scanned_connectors);
        }
        Ok(())
    }

    /// Deterministically elect `primary_gpu` and `primary_render_node` from currently attached
    /// devices via [`elect_primary_gpu`].
    fn reelect_primary_gpu(&mut self, reason: &str) {
        let attached: Vec<(DrmNode, Option<DrmNode>)> = self
            .devices
            .iter()
            .map(|(&n, gpu)| (n, gpu.render_node))
            .collect();
        let old_primary_gpu = self.primary_gpu;
        let old_primary_rn = self.primary_render_node;

        match elect_primary_gpu(self.primary_gpu, &attached) {
            Some((next_gpu, next_rn)) => {
                self.primary_gpu = next_gpu;
                self.primary_render_node = next_rn;
            }
            None => {
                self.primary_render_node = None;
            }
        }

        if self.primary_gpu != old_primary_gpu || self.primary_render_node != old_primary_rn {
            info!(
                reason,
                primary_gpu = %self.primary_gpu,
                primary_render_node = ?self.primary_render_node,
                "updated primary GPU election"
            );
        }
    }

    /// Clone the [`GbmAllocator`] belonging to the DRM device that owns `render_node` (falling
    /// back to `primary_gpu`'s allocator if available).
    fn allocator_for_render_node(&self, render_node: DrmNode) -> Option<GbmAllocator<DrmDeviceFd>> {
        if let Some(gpu) = self.devices.get(&self.primary_gpu)
            && gpu.render_node == Some(render_node)
        {
            return Some(gpu.allocator.clone());
        }
        self.devices
            .values()
            .find(|gpu| gpu.render_node == Some(render_node))
            .or_else(|| self.devices.get(&self.primary_gpu))
            .map(|gpu| gpu.allocator.clone())
    }

    /// Query the primary-plane scanout formats for `drm_node` intersected with `render_formats`,
    /// ensuring a safe composited fallback if direct scanout is rejected.
    fn gpu_scanout_formats(
        &self,
        drm_node: DrmNode,
        render_formats: &FormatSet,
    ) -> Option<FormatSet> {
        self.devices.get(&drm_node).and_then(|gpu| {
            let crtc = gpu.drm.crtcs().first().copied()?;
            let planes = gpu.drm.planes(&crtc).ok()?;
            let primary = planes.primary.first()?;
            let intersected: FormatSet = primary
                .formats
                .intersection(render_formats)
                .copied()
                .collect();
            intersected.iter().next().is_some().then_some(intersected)
        })
    }

    /// Initialize or refresh `zwp_linux_dmabuf_v1` default feedback (anchored on the primary
    /// render node) and per-GPU surface feedback tranches for all attached DRM devices.
    ///
    /// Strictly anchors `main_device` and all preference tranches on `render_node.dev_id()`
    /// (never mismatched `cardN` dev IDs) so NVIDIA's `libnvidia-egl-wayland2.so.1` never hits
    /// its `wl_array_release` double-free.
    fn refresh_dmabuf_feedback(&mut self, state: &mut LeafState) {
        state.surface_topology_generation = state.surface_topology_generation.wrapping_add(1);
        let Some(primary_rn) = self.primary_render_node else {
            for gpu in self.devices.values_mut() {
                gpu.surface_dmabuf_feedback = None;
            }
            state
                .image_capture_manager_state
                .set_dmabuf_constraints(None);
            image_capture::refresh_all_session_constraints(state);
            return;
        };

        let (primary_render_formats, capture_dmabuf_constraints) = {
            let Ok(mut renderer) = self.gpus.single_renderer(&primary_rn) else {
                return;
            };
            if !self.dmabuf_initialized {
                match renderer.bind_wl_display(&state.display_handle) {
                    Ok(()) => info!("bound EGL wl_display for hardware-accelerated clients"),
                    Err(err) => debug!("EGL wl_display binding unavailable (non-fatal): {err}"),
                }
            }
            let render_formats = renderer.dmabuf_formats();
            let capture_constraints = image_capture::build_dmabuf_constraints(
                primary_rn,
                renderer
                    .as_ref()
                    .egl_context()
                    .dmabuf_render_formats()
                    .iter(),
            );
            (render_formats, capture_constraints)
        };
        state
            .image_capture_manager_state
            .set_dmabuf_constraints(capture_dmabuf_constraints);
        image_capture::refresh_all_session_constraints(state);

        let primary_scanout = self.gpu_scanout_formats(self.primary_gpu, &primary_render_formats);
        let default_spec = build_dmabuf_feedback_spec(
            primary_rn,
            &primary_render_formats,
            Some(primary_rn),
            Some(&primary_render_formats),
            primary_scanout.as_ref(),
        );

        let default_feedback = match default_spec.build() {
            Ok(feedback) => {
                if !self.dmabuf_initialized {
                    state.init_dmabuf_global_with_feedback(&feedback);
                    self.dmabuf_initialized = true;
                    info!(
                        "advertised zwp_linux_dmabuf_v1 with DmabufFeedback (render={primary_rn})"
                    );
                } else {
                    state.update_dmabuf_default_feedback(&feedback);
                    debug!(
                        "refreshed default zwp_linux_dmabuf_v1 DmabufFeedback (render={primary_rn})"
                    );
                }
                Some(feedback)
            }
            Err(err) => {
                warn!("failed to build DmabufFeedback: {err}");
                if !self.dmabuf_initialized {
                    warn!("falling back to v3 zwp_linux_dmabuf_v1 global");
                    state.init_dmabuf_global(primary_render_formats.clone());
                    self.dmabuf_initialized = true;
                }
                None
            }
        };

        let device_nodes: Vec<(DrmNode, Option<DrmNode>)> = self
            .devices
            .iter()
            .map(|(&node, gpu)| (node, gpu.render_node))
            .collect();

        for (drm_node, target_rn) in device_nodes {
            let feedback = match target_rn {
                Some(rn) if rn == primary_rn => default_feedback.clone(),
                Some(sec_rn) => {
                    let sec_render_formats = self
                        .gpus
                        .single_renderer(&sec_rn)
                        .ok()
                        .map(|r| r.dmabuf_formats());
                    let sec_scanout = sec_render_formats
                        .as_ref()
                        .and_then(|fmts| self.gpu_scanout_formats(drm_node, fmts));
                    let spec = build_dmabuf_feedback_spec(
                        primary_rn,
                        &primary_render_formats,
                        Some(sec_rn),
                        sec_render_formats.as_ref(),
                        sec_scanout.as_ref(),
                    );
                    spec.build().ok()
                }
                None => build_dmabuf_feedback_spec(
                    primary_rn,
                    &primary_render_formats,
                    None,
                    None,
                    None,
                )
                .build()
                .ok(),
            };
            if let Some(gpu) = self.devices.get_mut(&drm_node) {
                gpu.surface_dmabuf_feedback = feedback;
            }
        }
    }

    /// Collect all connector names currently exposed by GPUs other than `exclude_node`.
    fn other_gpu_connector_names(&self, exclude_node: DrmNode) -> HashSet<String> {
        let mut names = HashSet::new();
        for (&other_node, gpu) in &self.devices {
            if other_node == exclude_node {
                continue;
            }
            names.extend(gpu.scanned_connectors.keys().cloned());
        }
        names
    }

    /// Handle `UdevEvent::Changed` for `node`: re-scan connectors and reconcile live outputs.
    pub fn device_changed(&mut self, node: DrmNode, state: &mut LeafState) {
        let other_names = self.other_gpu_connector_names(node);
        let Some(gpu) = self.devices.get_mut(&node) else {
            return;
        };
        gpu.scanned_connectors =
            disambiguate_connectors(node.minor(), scan_connectors(&gpu.drm), &other_names);
        info!(
            "DRM device {node} changed: {} connected connector(s)",
            gpu.scanned_connectors.len()
        );
        if let Some(gpu) = self.devices.get(&node) {
            drm_lease::reconcile_node_connectors(state, node, &gpu.scanned_connectors);
        }
        self.reconcile_outputs(state);
    }

    /// Handle `UdevEvent::Removed` for `node`: tear down its surfaces, detach outputs,
    /// re-elect `primary_gpu`/`primary_render_node` if needed, close the DRM device FD via
    /// `libseat`, and refresh dmabuf feedback.
    pub fn remove_device(
        &mut self,
        node: DrmNode,
        session: &mut LibSeatSession,
        loop_handle: &LoopHandle<'static, LeafState>,
        state: &mut LeafState,
    ) {
        let Some(mut gpu) = self.devices.remove(&node) else {
            return;
        };
        info!("removing DRM device {node}");
        loop_handle.remove(gpu.notifier_token);

        let device_fd = gpu.drm.device_fd().device_fd();

        // Drain all active DRM leases and connector references BEFORE dropping `gpu` and
        // unwrapping `device_fd` for `session.close(fd)`.
        drm_lease::disable_node(state, node);

        for (crtc, mut surface) in gpu.surfaces.drain() {
            surface.vblank_throttle.cancel(&self.loop_handle);
            surface.frame_scheduler.cancel(&self.loop_handle);
            surface.gamma_mode.destroy_active_blob(&gpu.drm);
            let _ = surface.compositor.clear();
            match surface.role {
                OutputSurfaceRole::Independent { monitor_id } => {
                    self.monitor_to_crtc.remove(&monitor_id);
                    state.remove_output(monitor_id);
                }
                OutputSurfaceRole::Mirror { .. } => {
                    self.mirror_redraw_pending.remove(&(node, crtc));
                }
            }
        }

        if let Some(rn) = gpu.render_node {
            self.gpus.as_mut().remove_node(&rn);
            let _ = self.gpus.devices();
        }

        drop(gpu);

        let old_primary_gpu = self.primary_gpu;
        let old_primary_rn = self.primary_render_node;
        self.reelect_primary_gpu("device remove");

        if node == old_primary_gpu || self.primary_gpu != old_primary_gpu || self.devices.is_empty()
        {
            let primary_fd = self
                .devices
                .get(&self.primary_gpu)
                .map(|g| g.drm.device_fd().clone());
            state.reconcile_drm_syncobj_device(primary_fd);
        }

        if self.primary_render_node != old_primary_rn {
            // Any surviving render-less DRM devices had their `DrmCompositor`s backed by the
            // removed primary GPU's `GbmAllocator` (which holds a clone of its `DrmDeviceFd`);
            // tear down their surfaces before unwrapping `device_fd` so `reconcile_outputs`
            // rebuilds them cleanly against the newly elected primary GPU.
            let renderless_nodes: Vec<DrmNode> = self
                .devices
                .iter()
                .filter(|(_, other)| other.render_node.is_none())
                .map(|(&n, _)| n)
                .collect();
            for rl_node in renderless_nodes {
                if let Some(rl_gpu) = self.devices.get_mut(&rl_node) {
                    for (crtc, mut surface) in rl_gpu.surfaces.drain() {
                        surface.vblank_throttle.cancel(&self.loop_handle);
                        surface.frame_scheduler.cancel(&self.loop_handle);
                        surface.gamma_mode.destroy_active_blob(&rl_gpu.drm);
                        let _ = surface.compositor.clear();
                        match surface.role {
                            OutputSurfaceRole::Independent { monitor_id } => {
                                self.monitor_to_crtc.remove(&monitor_id);
                                state.remove_output(monitor_id);
                            }
                            OutputSurfaceRole::Mirror { .. } => {
                                self.mirror_redraw_pending.remove(&(rl_node, crtc));
                            }
                        }
                    }
                }
            }
        }

        match device_fd.try_into() {
            Ok(fd) => {
                if let Err(err) = session.close(fd) {
                    warn!("libseat session.close failed for removed DRM device {node}: {err}");
                }
            }
            Err(_) => {
                warn!(
                    "DRM device {node} still has live DeviceFd references after teardown; \
                     deferring FD close until remaining references drop"
                );
            }
        }

        if self.primary_render_node != old_primary_rn {
            self.refresh_dmabuf_feedback(state);

            // Schedule redraws on surviving outputs so updated per-surface dmabuf feedback is pushed.
            for (&surv_node, surv_gpu) in &self.devices {
                for (&crtc, surface) in &surv_gpu.surfaces {
                    if !surface.dpms_on {
                        continue;
                    }
                    match surface.role {
                        OutputSurfaceRole::Independent { monitor_id } => {
                            state.redraw_requested.insert(monitor_id);
                        }
                        OutputSurfaceRole::Mirror { .. } => {
                            self.mirror_redraw_pending.insert((surv_node, crtc));
                        }
                    }
                }
            }
        }

        self.reconcile_outputs(state);
    }

    /// Reconcile all discovered connectors across all GPUs against `state.config.outputs`,
    /// `state.wlr_output_overrides`, `state.output_enabled_overrides`, and
    /// `state.output_mirror_overrides` (invoked on startup, hotplug, lid switch, and reload).
    pub fn reconcile_outputs(&mut self, state: &mut LeafState) {
        self.reconcile_outputs_inner(state);
        self.sync_output_management_heads(state);
    }

    pub(super) fn reconcile_outputs_inner(&mut self, state: &mut LeafState) {
        let mut discovered: Vec<DiscoveredOutput> = Vec::new();
        let mut connector_owner: HashMap<String, DrmNode> = HashMap::new();

        for (&node, gpu) in &self.devices {
            for (name, conn) in &gpu.scanned_connectors {
                if conn.non_desktop || conn.modes.is_empty() {
                    continue;
                }
                connector_owner.insert(name.clone(), node);
                discovered.push(DiscoveredOutput {
                    name: name.clone(),
                    make: output_config::non_empty_metadata(&conn.physical_properties.make)
                        .map(str::to_string),
                    model: output_config::non_empty_metadata(&conn.physical_properties.model)
                        .map(str::to_string),
                    serial: output_config::non_empty_metadata(
                        &conn.physical_properties.serial_number,
                    )
                    .map(str::to_string),
                    modes: conn.modes.iter().map(|(cm, _)| *cm).collect(),
                    is_virtual: false,
                });
            }
        }
        discovered.sort_by(|a, b| a.name.cmp(&b.name));

        let mut active: HashMap<String, ActiveOutputSnapshot> = HashMap::new();
        for gpu in self.devices.values() {
            for surface in gpu.surfaces.values() {
                active.insert(surface.connector_name.clone(), surface.snapshot.clone());
            }
        }

        let changes = output_config::diff_outputs(
            &discovered,
            &active,
            &state.config.outputs,
            &state.output_enabled_overrides,
            &state.wlr_output_overrides,
            &state.output_mirror_overrides,
        );

        if !changes.is_empty() {
            // Partition role-changing Updates (Independent <-> Mirror) into Disable + Enable so
            // `leaf-core`'s Monitor table and `DrmCompositor`'s OutputModeSource transition cleanly.
            let mut disables: Vec<String> = Vec::new();
            let mut updates: Vec<ResolvedOutput> = Vec::new();
            let mut enables: Vec<ResolvedOutput> = Vec::new();

            for change in changes {
                match change {
                    OutputChange::Disable { name } => disables.push(name),
                    OutputChange::Enable(resolved) => enables.push(resolved),
                    OutputChange::Update(resolved) => {
                        let role_changed = active.get(&resolved.name).is_some_and(|live| {
                            live.mirror_of.is_some() != resolved.mirror_of.is_some()
                        });
                        if role_changed {
                            disables.push(resolved.name.clone());
                            enables.push(resolved);
                        } else {
                            updates.push(resolved);
                        }
                    }
                }
            }

            // Phase 1: Disable outputs first so freed CRTCs are available for newly enabled outputs.
            for name in &disables {
                self.disable_output_by_name(name, state);
            }

            // Phase 2: Update existing active outputs (mode, scale, transform, position, mirror source).
            for resolved in &updates {
                self.update_active_output(resolved, state);
            }

            // Phase 3: Enable newly connected, re-enabled, or role-changed outputs. Enable
            // independent monitors BEFORE mirror outputs so mirror sources exist first.
            enables.sort_by_key(|r| r.mirror_of.is_some());

            let mut planned_crtcs: HashMap<String, crtc::Handle> = HashMap::new();
            let mut enables_per_gpu: HashMap<DrmNode, Vec<String>> = HashMap::new();
            for resolved in &enables {
                if let Some(&owner_node) = connector_owner.get(&resolved.name) {
                    enables_per_gpu
                        .entry(owner_node)
                        .or_default()
                        .push(resolved.name.clone());
                }
            }
            for (node, names) in &enables_per_gpu {
                if let Some(gpu) = self.devices.get(node) {
                    let conns: Vec<&ScannedConnector> = names
                        .iter()
                        .filter_map(|name| gpu.scanned_connectors.get(name))
                        .collect();
                    let mut reserved: HashSet<crtc::Handle> =
                        gpu.surfaces.keys().copied().collect();
                    reserved.extend(state.leased_crtcs_for_node(*node));
                    if let Some(plan) = assign_crtcs_with_reserved(&conns, &reserved) {
                        planned_crtcs.extend(plan);
                    }
                }
            }

            for resolved in &enables {
                if let Some(&owner_node) = connector_owner.get(&resolved.name) {
                    let planned = planned_crtcs.get(&resolved.name).copied();
                    self.enable_output(owner_node, resolved, planned, state);
                }
            }
        }

        // Refresh cached VRR mode and opt-in `allow-tearing` setting unconditionally across all
        // active surfaces (VRR-only or tearing-only config reloads produce no `OutputChange`).
        for (&node, gpu) in &mut self.devices {
            for (&crtc, surface) in &mut gpu.surfaces {
                let props = gpu
                    .scanned_connectors
                    .get(&surface.connector_name)
                    .map(|c| &c.physical_properties);
                let make = props.and_then(|p| output_config::non_empty_metadata(&p.make));
                let model = props.and_then(|p| output_config::non_empty_metadata(&p.model));
                let serial =
                    props.and_then(|p| output_config::non_empty_metadata(&p.serial_number));
                let output_cfg = leaf_config::resolve_output_config(
                    &state.config.outputs,
                    &surface.connector_name,
                    make,
                    model,
                    serial,
                    false,
                );
                let new_vrr = output_config::resolve_output_vrr(
                    &surface.connector_name,
                    make,
                    model,
                    serial,
                    &state.config.outputs,
                    &state.wlr_output_overrides,
                );
                let new_allow_tearing = output_cfg.is_some_and(|o| o.allow_tearing);
                let new_max_render_time = output_config::resolve_output_max_render_time(
                    &surface.connector_name,
                    make,
                    model,
                    serial,
                    &state.config.outputs,
                );
                let mut changed = false;
                if surface.vrr.mode != new_vrr {
                    surface.vrr.mode = new_vrr;
                    surface.vrr.reset_backoff();
                    changed = true;
                }
                if surface.allow_tearing != new_allow_tearing {
                    surface.allow_tearing = new_allow_tearing;
                    changed = true;
                }
                if surface.frame_scheduler.policy != new_max_render_time {
                    surface.frame_scheduler.policy = new_max_render_time;
                    surface.frame_scheduler.disarm_timer(&self.loop_handle);
                    changed = true;
                }
                if changed {
                    match surface.role {
                        OutputSurfaceRole::Independent { monitor_id } => {
                            state.redraw_requested.insert(monitor_id);
                        }
                        OutputSurfaceRole::Mirror { .. } => {
                            self.mirror_redraw_pending.insert((node, crtc));
                        }
                    }
                }
            }
        }

        // Sync `LeafState.active_mirrors` from live mirror CRTCs for IPC `Query::Monitors`.
        state.active_mirrors.clear();
        for gpu in self.devices.values() {
            for surface in gpu.surfaces.values() {
                if let OutputSurfaceRole::Mirror { ref source_name } = surface.role {
                    state
                        .active_mirrors
                        .insert(surface.connector_name.clone(), source_name.clone());
                }
            }
        }

        // Reconcile runtime virtual outputs after physical outputs so auto-placement sees the
        // updated physical output layout.
        state.reconcile_virtual_outputs();
    }

    fn disable_output_by_name(&mut self, name: &str, state: &mut LeafState) {
        let target = self.devices.iter().find_map(|(&node, gpu)| {
            gpu.surfaces
                .iter()
                .find(|(_, s)| s.connector_name == name)
                .map(|(&crtc, _)| (node, crtc))
        });

        let Some((node, crtc)) = target else {
            return;
        };

        if let Some(gpu) = self.devices.get_mut(&node)
            && let Some(mut surface) = gpu.surfaces.remove(&crtc)
        {
            info!("disabling output '{name}' (crtc={crtc:?})");
            surface.vblank_throttle.cancel(&self.loop_handle);
            surface.frame_scheduler.cancel(&self.loop_handle);
            surface.gamma_mode.destroy_active_blob(&gpu.drm);
            if let Err(err) = surface.compositor.clear() {
                debug!("clear CRTC on disable '{name}' returned: {err}");
            }
            match surface.role {
                OutputSurfaceRole::Independent { monitor_id } => {
                    self.monitor_to_crtc.remove(&monitor_id);
                    state.remove_output(monitor_id);
                }
                OutputSurfaceRole::Mirror { .. } => {
                    self.mirror_redraw_pending.remove(&(node, crtc));
                }
            }
        }
    }

    fn update_active_output(&mut self, resolved: &ResolvedOutput, state: &mut LeafState) {
        let target = self.devices.iter().find_map(|(&node, gpu)| {
            gpu.surfaces
                .iter()
                .find(|(_, s)| s.connector_name == resolved.name)
                .map(|(&crtc, _)| (node, crtc))
        });

        let Some((node, crtc)) = target else {
            return;
        };

        let Some(gpu) = self.devices.get_mut(&node) else {
            return;
        };
        let drm_mode = gpu
            .scanned_connectors
            .get(&resolved.name)
            .and_then(|c| find_matching_drm_mode(&c.modes, resolved.mode));

        let Some(surface) = gpu.surfaces.get_mut(&crtc) else {
            return;
        };

        let mut applied_mode = surface.snapshot.mode;
        let mut mode_changed = false;
        if let Some(new_drm_mode) = drm_mode {
            if new_drm_mode == surface.drm_mode {
                applied_mode = resolved.mode;
            } else {
                info!(
                    "updating DRM mode on '{}' to {}x{}@{}mHz",
                    resolved.name,
                    resolved.mode.width,
                    resolved.mode.height,
                    resolved.mode.refresh_mhz
                );
                if let Err(err) = surface.compositor.use_mode(new_drm_mode) {
                    warn!("failed to switch DRM mode on '{}': {err}", resolved.name);
                } else {
                    surface.drm_mode = new_drm_mode;
                    surface.compositor.reset_buffers();
                    surface.vblank_state.reset();
                    surface.vblank_throttle.cancel(&self.loop_handle);
                    surface.frame_scheduler.cancel(&self.loop_handle);
                    surface.hw_cursor.reset();
                    surface.overlay_scanout.reset();
                    surface.vrr.support =
                        query_vrr_support(&surface.compositor, surface.connector, &resolved.name);
                    surface.vrr.reset_backoff();
                    applied_mode = resolved.mode;
                    mode_changed = true;
                }
            }
        }

        surface
            .overlay_scanout
            .set_configured(resolved.allow_overlay_scanout);

        surface.snapshot = ActiveOutputSnapshot {
            mode: applied_mode,
            scale: resolved.scale,
            transform: resolved.transform,
            position: resolved.position,
            mirror_of: resolved.mirror_of.clone(),
            allow_overlay_scanout: resolved.allow_overlay_scanout,
        };

        match &mut surface.role {
            OutputSurfaceRole::Independent { monitor_id } => {
                let monitor_id = *monitor_id;
                state.update_output_geometry(
                    monitor_id,
                    (applied_mode.width, applied_mode.height),
                    applied_mode.refresh_mhz,
                    resolved.scale,
                    resolved.position,
                    resolved.transform,
                );
                if mode_changed && state.output_gamma_lut(monitor_id).is_some() {
                    state.mark_gamma_dirty(monitor_id);
                }
                state.redraw_requested.insert(monitor_id);
            }
            OutputSurfaceRole::Mirror { source_name } => {
                if let Some(ref new_source) = resolved.mirror_of
                    && *source_name != *new_source
                {
                    *source_name = new_source.clone();
                    surface.mirror_cache = None;
                }
                surface
                    .compositor
                    .set_output_mode_source(OutputModeSource::Static {
                        size: (applied_mode.width.max(1), applied_mode.height.max(1)).into(),
                        scale: Scale::from(1.0),
                        transform: resolved.transform,
                    });
                self.mirror_redraw_pending.insert((node, crtc));
            }
        }
    }

    fn enable_output(
        &mut self,
        node: DrmNode,
        resolved: &ResolvedOutput,
        planned_crtc: Option<crtc::Handle>,
        state: &mut LeafState,
    ) {
        let Some(gpu) = self.devices.get(&node) else {
            return;
        };
        let Some(conn) = gpu.scanned_connectors.get(&resolved.name).cloned() else {
            return;
        };
        let Some(drm_mode) = find_matching_drm_mode(&conn.modes, resolved.mode) else {
            warn!(
                "no matching DRM mode for '{}' ({:?})",
                resolved.name, resolved.mode
            );
            return;
        };

        let mut reserved_crtcs: HashSet<crtc::Handle> = gpu.surfaces.keys().copied().collect();
        reserved_crtcs.extend(state.leased_crtcs_for_node(node));

        let Some(crtc) = planned_crtc
            .filter(|c| !reserved_crtcs.contains(c))
            .or_else(|| select_free_crtc(&conn, &reserved_crtcs))
        else {
            warn!("no free CRTC available for connector '{}'", resolved.name);
            return;
        };

        let Some(route) = select_gpu_render_route(self.primary_render_node, gpu.render_node) else {
            warn!(
                "no render-capable GPU available while enabling '{}' on {node}",
                resolved.name
            );
            return;
        };

        let (render_node, compositor_allocator, compositor_exporter, is_renderless_prime) =
            match route {
                GpuRenderRoute::PrimarySingle { render_node } => (
                    render_node,
                    gpu.allocator.clone(),
                    gpu.exporter.clone(),
                    false,
                ),
                GpuRenderRoute::SecondaryMultiGpu {
                    target_render_node, ..
                } => (
                    target_render_node,
                    gpu.allocator.clone(),
                    gpu.exporter.clone(),
                    false,
                ),
                GpuRenderRoute::SecondaryRenderlessPrime {
                    primary_render_node,
                } => {
                    let Some(primary_allocator) =
                        self.allocator_for_render_node(primary_render_node)
                    else {
                        warn!(
                            "primary GPU GBM allocator unavailable for render-less device {node} while enabling '{}'",
                            resolved.name
                        );
                        return;
                    };
                    let prime_exporter = GbmFramebufferExporter::new(
                        gpu.gbm.clone(),
                        Some(primary_render_node).into(),
                    );
                    (primary_render_node, primary_allocator, prime_exporter, true)
                }
            };

        let render_formats = {
            let Ok(mut renderer) = self.gpus.single_renderer(&render_node) else {
                warn!(
                    "unable to acquire renderer for {render_node} while enabling '{}'",
                    resolved.name
                );
                return;
            };
            renderer
                .as_mut()
                .egl_context()
                .dmabuf_render_formats()
                .iter()
                .copied()
                .collect::<Vec<_>>()
        };

        let Some(gpu) = self.devices.get_mut(&node) else {
            return;
        };

        let (role, mode_source) = if let Some(ref source_name) = resolved.mirror_of {
            let static_source = OutputModeSource::Static {
                size: (resolved.mode.width.max(1), resolved.mode.height.max(1)).into(),
                scale: Scale::from(1.0),
                transform: resolved.transform,
            };
            (
                OutputSurfaceRole::Mirror {
                    source_name: source_name.clone(),
                },
                static_source,
            )
        } else {
            let monitor_id = state.add_output(
                resolved.name.clone(),
                (resolved.mode.width, resolved.mode.height),
                resolved.mode.refresh_mhz,
                resolved.scale,
                resolved.position,
                resolved.transform,
                conn.physical_properties.clone(),
            );
            let output = state
                .outputs
                .get(&monitor_id)
                .expect("newly added output must exist in LeafState");
            (
                OutputSurfaceRole::Independent { monitor_id },
                OutputModeSource::from(output),
            )
        };

        reset_connector_hdr_and_colorspace(&gpu.drm, conn.handle, &resolved.name);

        let mut compositor = match create_drm_compositor_with_fallbacks(
            gpu,
            crtc,
            drm_mode,
            conn.handle,
            &resolved.name,
            mode_source,
            compositor_allocator,
            compositor_exporter,
            render_formats,
            is_renderless_prime,
        ) {
            Ok(c) => c,
            Err(err) => {
                error!(
                    "failed to create DrmCompositor for '{}' (crtc={crtc:?}): {err}; rolling back output",
                    resolved.name
                );
                if let OutputSurfaceRole::Independent { monitor_id } = role {
                    state.remove_output(monitor_id);
                }
                return;
            }
        };

        let mut gamma_mode = GammaMode::probe(&gpu.drm, crtc, &resolved.name);
        if let Err(err) = gamma_mode.reset_to_identity(&gpu.drm, crtc) {
            debug!(
                "best-effort initial gamma identity reset failed on '{}' (crtc={crtc:?}): {err}",
                resolved.name
            );
        }
        let gamma_size = gamma_mode.gamma_size();
        if let OutputSurfaceRole::Independent { monitor_id } = role {
            state.set_output_gamma_size(monitor_id, gamma_size);
        }

        let vrr_support = query_vrr_support(&compositor, conn.handle, &resolved.name);
        // Explicitly disable VRR on output enable even when `!vrr_capable` so a stale kernel
        // `VRR_ENABLED=1` from a prior session/modeset never persists.
        let _ = compositor.use_vrr(false);
        let make = output_config::non_empty_metadata(&conn.physical_properties.make);
        let model = output_config::non_empty_metadata(&conn.physical_properties.model);
        let serial = output_config::non_empty_metadata(&conn.physical_properties.serial_number);
        let output_cfg = leaf_config::resolve_output_config(
            &state.config.outputs,
            &resolved.name,
            make,
            model,
            serial,
            false,
        );
        let vrr_mode = output_config::resolve_output_vrr(
            &resolved.name,
            make,
            model,
            serial,
            &state.config.outputs,
            &state.wlr_output_overrides,
        );
        let allow_tearing = output_cfg.is_some_and(|o| o.allow_tearing);
        let async_page_flip_capable = gpu.async_page_flip_capable;

        match &role {
            OutputSurfaceRole::Independent { monitor_id } => {
                info!(
                    "enabled output '{}' ({}x{}@{}mHz, scale={}, pos={:?}, crtc={crtc:?}, \
                     vrr_support={vrr_support:?}, allow_tearing={allow_tearing}, \
                     async_flip_capable={async_page_flip_capable}, gamma_size={gamma_size})",
                    resolved.name,
                    resolved.mode.width,
                    resolved.mode.height,
                    resolved.mode.refresh_mhz,
                    resolved.scale,
                    resolved.position
                );
                self.monitor_to_crtc.insert(*monitor_id, (node, crtc));
                state.redraw_requested.insert(*monitor_id);
            }
            OutputSurfaceRole::Mirror { source_name } => {
                info!(
                    "enabled mirror output '{}' -> '{}' ({}x{}@{}mHz, crtc={crtc:?})",
                    resolved.name,
                    source_name,
                    resolved.mode.width,
                    resolved.mode.height,
                    resolved.mode.refresh_mhz,
                );
                self.mirror_redraw_pending.insert((node, crtc));
            }
        }

        let max_render_time = output_config::resolve_output_max_render_time(
            &resolved.name,
            make,
            model,
            serial,
            &state.config.outputs,
        );
        let surface = DrmOutputSurface {
            connector: conn.handle,
            connector_name: resolved.name.clone(),
            crtc,
            role,
            device_node: node,
            render_node,
            compositor,
            vblank_state: VBlankState::Idle,
            vblank_throttle: VBlankThrottle::default(),
            frame_scheduler: FrameScheduler::new(max_render_time),
            gamma_mode,
            snapshot: ActiveOutputSnapshot {
                mode: resolved.mode,
                scale: resolved.scale,
                transform: resolved.transform,
                position: resolved.position,
                mirror_of: resolved.mirror_of.clone(),
                allow_overlay_scanout: resolved.allow_overlay_scanout,
            },
            drm_mode,
            mirror_cache: None,
            hw_cursor: HwCursorPolicy::new(env::var_os("LEAF_NO_HW_CURSOR").is_some()),
            overlay_scanout: OverlayScanoutPolicy::new(
                env::var_os("LEAF_NO_OVERLAY_SCANOUT").is_some(),
                resolved.allow_overlay_scanout,
            ),
            vrr: VrrPolicy::new(vrr_support, vrr_mode),
            allow_tearing,
            async_page_flip_capable,
            tearing_eligible: false,
            direct_scanout_active: false,
            content_type_prop: conn.content_type_prop,
            last_content_type: None,
            last_dmabuf_feedback_key: None,
            dpms_on: true,
            consecutive_context_lost: 0,
        };

        gpu.surfaces.insert(crtc, surface);
    }

    /// Reconcile DPMS power modes (`zwlr_output_power_management_v1`) for all active CRTCs.
    ///
    /// Turning an output Off calls `DrmCompositor::clear()` (setting DPMS Off and disabling
    /// planes) and pauses scanout; turning it back On resets compositor state and schedules an
    /// immediate redraw.
    pub fn reconcile_output_power(&mut self, state: &mut LeafState) {
        for (&node, gpu) in &mut self.devices {
            for (&crtc, surface) in &mut gpu.surfaces {
                let desired_on = state.is_output_powered_on(&surface.connector_name);
                if surface.dpms_on == desired_on {
                    continue;
                }
                if !desired_on {
                    info!("setting DPMS Off for output '{}'", surface.connector_name);
                    if let Err(err) = surface.compositor.clear() {
                        warn!(
                            "DrmCompositor::clear (DPMS Off) failed on '{}': {err}",
                            surface.connector_name
                        );
                    }
                    surface.vblank_state.reset();
                    surface.vblank_throttle.cancel(&self.loop_handle);
                    surface.frame_scheduler.cancel(&self.loop_handle);
                    surface.mirror_cache = None;
                    surface.dpms_on = false;
                } else {
                    info!("setting DPMS On for output '{}'", surface.connector_name);
                    surface.dpms_on = true;
                    if let Err(err) = surface.compositor.reset_state() {
                        debug!(
                            "DrmCompositor::reset_state (DPMS On) returned on '{}': {err}",
                            surface.connector_name
                        );
                    }
                    surface.compositor.reset_buffers();
                    surface.vblank_state.reset();
                    surface.vblank_throttle.cancel(&self.loop_handle);
                    surface.frame_scheduler.cancel(&self.loop_handle);
                    surface.mirror_cache = None;
                    match surface.role {
                        OutputSurfaceRole::Independent { monitor_id } => {
                            state.mark_gamma_dirty(monitor_id);
                            state.redraw_requested.insert(monitor_id);
                        }
                        OutputSurfaceRole::Mirror { .. } => {
                            self.mirror_redraw_pending.insert((node, crtc));
                        }
                    }
                }
            }
        }
    }

    /// Apply pending `zwlr_gamma_control_manager_v1` CRTC gamma LUT updates (or linear identity
    /// resets) via atomic `GAMMA_LUT` property blobs with legacy `set_gamma` fallback.
    ///
    /// If DRM rejects the LUT upload, the active controller (if any) is notified with `failed`.
    pub fn reconcile_gamma(&mut self, state: &mut LeafState) {
        let dirty = state.take_dirty_gamma_monitors();
        for monitor_id in dirty {
            let Some(&(node, crtc)) = self.monitor_to_crtc.get(&monitor_id) else {
                continue;
            };
            let Some(gpu) = self.devices.get_mut(&node) else {
                continue;
            };
            let Some(surface) = gpu.surfaces.get_mut(&crtc) else {
                continue;
            };
            if !surface.dpms_on {
                // Defer hardware upload until DPMS returns On (`reconcile_output_power` re-marks
                // the monitor dirty on DPMS On).
                continue;
            }
            let result = if let Some(lut) = state.output_gamma_lut(monitor_id) {
                surface.gamma_mode.apply(&gpu.drm, crtc, lut)
            } else {
                surface.gamma_mode.reset_to_identity(&gpu.drm, crtc)
            };
            match result {
                Ok(()) => {
                    debug!(
                        "applied gamma LUT update to '{}' (crtc={crtc:?})",
                        surface.connector_name
                    );
                }
                Err(err) => {
                    warn!(
                        "DRM gamma LUT update failed on '{}' (crtc={crtc:?}): {err}",
                        surface.connector_name
                    );
                    state.gamma_control_state.notify_apply_failed(monitor_id);
                }
            }
        }
    }

    /// Pause all DRM devices (called on `SessionEvent::PauseSession` during VT switch away).
    pub fn pause(&mut self, state: &mut LeafState) {
        state.drm_session_paused = true;
        self.virtual_outputs.pause(&self.loop_handle);
        drm_lease::suspend_all_nodes(state);
        for gpu in self.devices.values_mut() {
            gpu.drm.pause();
            for surface in gpu.surfaces.values_mut() {
                surface.vblank_state.reset();
                surface.vblank_throttle.cancel(&self.loop_handle);
                surface.frame_scheduler.cancel(&self.loop_handle);
            }
        }
    }

    /// Resume all DRM devices (called on `SessionEvent::ActivateSession` during VT switch back),
    /// reset compositor state/buffers, reset connector HDR/Colorspace state, re-scan connectors,
    /// blank any unmanaged `disable #true` connectors left lit by another VT, mark active gamma
    /// LUTs dirty for post-redraw upload, and schedule full redraws.
    pub fn activate(&mut self, state: &mut LeafState) {
        self.recover_after_activation(state, true);
    }

    /// Perform full DRM surface/buffer/VBlank/connector/gamma-LUT recovery after system resume
    /// (`org.freedesktop.login1` `PrepareForSleep(false)`) when resuming directly onto `leaf`'s
    /// active VT without a `libseat` `PauseSession`/`ActivateSession` cycle.
    pub fn on_system_resumed(&mut self, state: &mut LeafState) {
        self.recover_after_activation(state, false);
    }

    /// Shared recovery path for VT activation (`call_drm_activate == true`) and direct S3 resume
    /// on the active VT (`call_drm_activate == false`).
    fn recover_after_activation(&mut self, state: &mut LeafState, call_drm_activate: bool) {
        self.gpu_recovery.reset();
        let mut rescanned: Vec<(DrmNode, HashMap<String, ScannedConnector>)> = Vec::new();
        for (&node, gpu) in &mut self.devices {
            gpu.error_backoff.reset();
            if call_drm_activate && let Err(err) = gpu.drm.activate(false) {
                error!("DrmDevice::activate failed for {node}: {err}");
                continue;
            }
            for (&crtc, surface) in &mut gpu.surfaces {
                reset_connector_hdr_and_colorspace(
                    &gpu.drm,
                    surface.connector,
                    &surface.connector_name,
                );
                if let Err(err) = surface.compositor.reset_state() {
                    warn!(
                        "DrmCompositor::reset_state failed on '{}': {err}",
                        surface.connector_name
                    );
                }
                surface.compositor.reset_buffers();
                surface.vblank_state.reset();
                surface.vblank_throttle.cancel(&self.loop_handle);
                surface.frame_scheduler.cancel(&self.loop_handle);
                surface.mirror_cache = None;
                surface.hw_cursor.reset();
                surface.overlay_scanout.reset();
                surface.vrr.reset_backoff();
                surface.consecutive_context_lost = 0;
                if surface.dpms_on {
                    match surface.role {
                        OutputSurfaceRole::Independent { monitor_id } => {
                            state.redraw_requested.insert(monitor_id);
                        }
                        OutputSurfaceRole::Mirror { .. } => {
                            self.mirror_redraw_pending.insert((node, crtc));
                        }
                    }
                } else if let Err(err) = surface.compositor.clear() {
                    debug!(
                        "re-applying DPMS Off on '{}' after DRM resume returned: {err}",
                        surface.connector_name
                    );
                }
            }
            rescanned.push((node, scan_connectors(&gpu.drm)));
        }

        // Disambiguate connector names deterministically, giving the primary GPU priority.
        rescanned.sort_by_key(|(node, _)| (*node != self.primary_gpu, node.minor()));
        let mut seen_names: HashSet<String> = HashSet::new();
        for (node, raw_connectors) in rescanned {
            let disambiguated = disambiguate_connectors(node.minor(), raw_connectors, &seen_names);
            seen_names.extend(disambiguated.keys().cloned());
            if let Some(gpu) = self.devices.get_mut(&node) {
                gpu.scanned_connectors = disambiguated;
            }
        }

        state.output_config_dirty = false;
        self.reconcile_outputs(state);
        self.disable_unmanaged_disabled_connectors(state);
        if call_drm_activate {
            state.drm_session_paused = false;
        }
        if !state.is_session_locked() {
            for (&node, gpu) in &self.devices {
                drm_lease::reconcile_and_resume_node(state, node, &gpu.scanned_connectors);
            }
        }
        // Mark active LUTs dirty so the post-`flush_redraws` pass in `run_udev` uploads them
        // once CRTCs have committed their post-activation/resume modeset.
        state.gamma_control_state.mark_active_luts_dirty();
        for (&node, gpu) in &self.devices {
            for (&crtc, surface) in &gpu.surfaces {
                if !surface.dpms_on {
                    continue;
                }
                match surface.role {
                    OutputSurfaceRole::Independent { monitor_id } => {
                        state.redraw_requested.insert(monitor_id);
                    }
                    OutputSurfaceRole::Mirror { .. } => {
                        self.mirror_redraw_pending.insert((node, crtc));
                    }
                }
            }
        }
        if call_drm_activate {
            self.virtual_outputs.resume();
        }
        for mid in state.active_virtual_monitor_ids() {
            state.redraw_requested.insert(mid);
        }
    }

    /// Blank any connected desktop connector configured as disabled (`disable #true` or runtime
    /// override) that has no active `DrmCompositor` surface and is not leased out, yet still has
    /// an active CRTC in kernel KMS state (e.g., left lit by `fbcon` or a greeter on another VT).
    fn disable_unmanaged_disabled_connectors(&mut self, state: &LeafState) {
        for (&node, gpu) in &mut self.devices {
            let active_surface_connectors: HashSet<drm_connector::Handle> =
                gpu.surfaces.values().map(|s| s.connector).collect();
            let active_surface_crtcs: HashSet<crtc::Handle> =
                gpu.surfaces.keys().copied().collect();
            let leased_connectors = state.leased_connectors_for_node(node);
            let leased_crtcs = state.leased_crtcs_for_node(node);

            let targets = select_disabled_connector_crtcs(
                &gpu.scanned_connectors,
                &active_surface_connectors,
                &active_surface_crtcs,
                &leased_connectors,
                &leased_crtcs,
                |conn| {
                    let make = output_config::non_empty_metadata(&conn.physical_properties.make);
                    let model = output_config::non_empty_metadata(&conn.physical_properties.model);
                    let serial =
                        output_config::non_empty_metadata(&conn.physical_properties.serial_number);
                    let cfg = leaf_config::resolve_output_config(
                        &state.config.outputs,
                        &conn.name,
                        make,
                        model,
                        serial,
                        false,
                    );
                    let device_name = cfg.and_then(|c| c.device_name());
                    let wlr = state.wlr_output_overrides.get(&conn.name);
                    let enabled = device_name
                        .and_then(|dev| state.output_enabled_overrides.get(dev))
                        .or_else(|| state.output_enabled_overrides.get(&conn.name))
                        .copied()
                        .or_else(|| wlr.map(|o| o.enabled))
                        .unwrap_or_else(|| cfg.is_none_or(|c| c.enabled));
                    !enabled
                },
            );

            for target in targets {
                match disable_connector_crtc(&gpu.drm, &target) {
                    Ok(()) => {
                        info!(
                            output = %target.connector_name,
                            crtc = ?target.crtc,
                            "blanked unmanaged disabled connector CRTC after VT activation/resume"
                        );
                        if let Some(conn) = gpu.scanned_connectors.get_mut(&target.connector_name) {
                            conn.current_crtc = None;
                        }
                    }
                    Err(err) => {
                        warn!(
                            output = %target.connector_name,
                            crtc = ?target.crtc,
                            "failed to blank unmanaged disabled connector CRTC: {err}"
                        );
                    }
                }
            }
        }
    }

    /// Validate any queued `zwp_linux_dmabuf_v1` imports against the primary GPU's EGL renderer
    /// and any attached secondary render nodes (instead of failing secondary-GPU client buffers).
    pub fn process_dmabuf_imports(&mut self, state: &mut LeafState) {
        if state.pending_dmabuf_imports.is_empty() {
            return;
        }
        let pending = mem::take(&mut state.pending_dmabuf_imports);
        let device_render_nodes: Vec<DrmNode> = self
            .devices
            .values()
            .filter_map(|gpu| gpu.render_node)
            .collect();

        if self.primary_render_node.is_none() && device_render_nodes.is_empty() {
            for (_, notifier) in pending {
                notifier.failed();
            }
            return;
        }

        for (dmabuf, notifier) in pending {
            let candidates = dmabuf_import_node_order(
                self.primary_render_node,
                &device_render_nodes,
                dmabuf.node(),
            );
            let mut imported = false;
            let mut last_err = None;

            for rn in &candidates {
                let Ok(mut renderer) = self.gpus.single_renderer(rn) else {
                    continue;
                };
                match renderer.as_mut().import_dmabuf(&dmabuf, None) {
                    Ok(_) => {
                        dmabuf.set_node(*rn);
                        imported = true;
                        break;
                    }
                    Err(err) => {
                        last_err = Some((*rn, err));
                    }
                }
            }

            if imported {
                let _ = notifier.successful::<LeafState>();
            } else {
                if let Some((rn, err)) = last_err {
                    warn!(
                        "EGL dmabuf import failed across {} render node(s) (last={rn}): {err}",
                        candidates.len()
                    );
                } else {
                    warn!("EGL dmabuf import failed: no usable EGL renderer available");
                }
                notifier.failed();
            }
        }
    }

    /// Handle a `DrmEvent` for `node` (`VBlank` or `Error`), deferring early/spurious VBlanks
    /// via a one-shot calloop timer (`UdevLoopEvent::DeferredVBlank`).
    pub fn handle_drm_event(
        &mut self,
        node: DrmNode,
        event: DrmEvent,
        mut metadata: Option<DrmEventMetadata>,
        event_queue: &Rc<RefCell<VecDeque<UdevLoopEvent>>>,
        state: &mut LeafState,
        elapsed: Duration,
    ) {
        match event {
            DrmEvent::VBlank(crtc) => {
                if let Some(surface) = self
                    .devices
                    .get_mut(&node)
                    .and_then(|gpu| gpu.surfaces.get_mut(&crtc))
                {
                    if let Some(token) = surface.vblank_throttle.timer_token.take() {
                        self.loop_handle.remove(token);
                    }
                    let vblank_ts = vblank_timestamp_from_metadata(metadata.as_ref(), elapsed);
                    if !surface.compositor.vrr_enabled()
                        && let Some(delay) = compute_vblank_throttle_delay(
                            surface.vblank_throttle.last_vblank,
                            vblank_ts,
                            surface.snapshot.mode.refresh_mhz,
                        )
                    {
                        if let Some(monitor_id) = surface.monitor_id() {
                            state.perf_metrics.record_vblank_throttled(monitor_id);
                        }
                        if !surface.vblank_throttle.warned {
                            surface.vblank_throttle.warned = true;
                            warn!(
                                output = %surface.connector_name,
                                refresh_mhz = surface.snapshot.mode.refresh_mhz,
                                ?delay,
                                "output delivering VBlanks faster than expected; throttling early VBlank"
                            );
                        }
                        let queue_clone = Rc::clone(event_queue);
                        let mut deferred_meta = metadata;
                        match self.loop_handle.insert_source(
                            Timer::from_duration(delay),
                            move |_, _, _| {
                                queue_clone
                                    .borrow_mut()
                                    .push_back(UdevLoopEvent::DeferredVBlank {
                                        node,
                                        crtc,
                                        metadata: deferred_meta.take(),
                                    });
                                TimeoutAction::Drop
                            },
                        ) {
                            Ok(token) => {
                                surface.vblank_throttle.timer_token = Some(token);
                                return;
                            }
                            Err(err) => {
                                warn!(
                                    output = %surface.connector_name,
                                    "failed to arm VBlankThrottle timer ({err}); delivering VBlank immediately"
                                );
                                metadata = deferred_meta;
                            }
                        }
                    }
                    surface.vblank_throttle.last_vblank = Some(vblank_ts);
                }

                self.deliver_vblank(node, crtc, metadata, state, elapsed);
            }
            DrmEvent::Error(err) => {
                if state.drm_session_paused {
                    debug!("ignoring DRM error event on {node} while session is paused: {err}");
                    return;
                }
                let now = Instant::now();
                let Some(gpu) = self.devices.get_mut(&node) else {
                    error!("DRM device {node} error event (untracked device): {err}");
                    return;
                };
                let decision = gpu.error_backoff.on_drm_error(false, now);
                let is_device_wide = matches!(err, DrmError::Access(_) | DrmError::DeviceInactive);
                match decision {
                    DrmErrorDecision::IgnorePaused => return,
                    DrmErrorDecision::RecoverNow { attempt } => {
                        error!(
                            %node,
                            attempt,
                            "DRM device error event ({err}); resetting affected CRTC surfaces and re-queueing redraws"
                        );
                    }
                    DrmErrorDecision::Backoff { retry_at } => {
                        warn!(
                            %node,
                            retry_in_ms = retry_at.saturating_duration_since(now).as_millis(),
                            "DRM device error event ({err}); resetting wedged VBlank state and deferring redraw retry"
                        );
                    }
                }
                for (&crtc, surface) in &mut gpu.surfaces {
                    let is_waiting = surface.vblank_state != VBlankState::Idle;
                    if !is_waiting && !is_device_wide {
                        continue;
                    }
                    surface.vblank_state.reset();
                    surface.vblank_throttle.cancel(&self.loop_handle);
                    surface.frame_scheduler.cancel(&self.loop_handle);
                    if let Err(reset_err) = surface.compositor.reset_state() {
                        debug!(
                            output = %surface.connector_name,
                            "DrmCompositor::reset_state during DRM error recovery returned: {reset_err}"
                        );
                    }
                    surface.compositor.reset_buffers();
                    surface.mirror_cache = None;
                    if surface.dpms_on {
                        match surface.role {
                            OutputSurfaceRole::Independent { monitor_id } => {
                                state.redraw_requested.insert(monitor_id);
                            }
                            OutputSurfaceRole::Mirror { .. } => {
                                self.mirror_redraw_pending.insert((node, crtc));
                            }
                        }
                    }
                }
            }
        }
    }

    /// Deliver a previously throttled `UdevLoopEvent::DeferredVBlank` without re-throttling so
    /// deferred VBlanks can never loop.
    pub fn handle_deferred_vblank(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        metadata: Option<DrmEventMetadata>,
        state: &mut LeafState,
        elapsed: Duration,
    ) {
        if let Some(surface) = self
            .devices
            .get_mut(&node)
            .and_then(|gpu| gpu.surfaces.get_mut(&crtc))
        {
            surface.vblank_throttle.timer_token = None;
            surface.vblank_throttle.last_vblank =
                Some(vblank_timestamp_from_metadata(metadata.as_ref(), elapsed));
        }
        self.deliver_vblank(node, crtc, metadata, state, elapsed);
    }

    fn deliver_vblank(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        metadata: Option<DrmEventMetadata>,
        state: &mut LeafState,
        elapsed: Duration,
    ) {
        let redraw_target = self
            .devices
            .get_mut(&node)
            .and_then(|gpu| {
                gpu.error_backoff.on_vblank();
                gpu.surfaces.get_mut(&crtc)
            })
            .and_then(|surface| {
                let needs_redraw = surface.on_vblank(state, metadata, elapsed);
                (needs_redraw && surface.dpms_on).then(|| surface.monitor_id())
            });

        match redraw_target {
            Some(Some(monitor_id)) => {
                state.redraw_requested.insert(monitor_id);
            }
            Some(None) => {
                self.mirror_redraw_pending.insert((node, crtc));
            }
            None => {}
        }
    }

    /// Enqueue all active (DPMS-On) mirror CRTCs cloning `source_monitor_id` into
    /// `self.mirror_redraw_pending`.
    fn enqueue_mirrors_for_monitor(&mut self, source_monitor_id: MonitorId, state: &LeafState) {
        if state.active_mirrors.is_empty() {
            return;
        }
        let Some(source_name) = state.outputs.get(&source_monitor_id).map(|o| o.name()) else {
            return;
        };
        for (&m_node, gpu) in &self.devices {
            for (&m_crtc, surf) in &gpu.surfaces {
                if surf.dpms_on && surf.mirror_source() == Some(source_name.as_str()) {
                    self.mirror_redraw_pending.insert((m_node, m_crtc));
                }
            }
        }
    }

    /// Remaining wait duration until an active `ContextLost` or per-GPU `DrmEvent::Error`
    /// backoff deadline expires, or `None` if no recovery backoff blocks pending redraws.
    /// Returns `Some(Duration::ZERO)` once a deadline has elapsed so the caller wakes immediately
    /// to retry.
    #[must_use]
    pub fn recovery_retry_timeout(&self, state: &LeafState, now: Instant) -> Option<Duration> {
        if let Some(retry_at) = self.gpu_recovery.retry_at() {
            return Some(retry_at.saturating_duration_since(now));
        }

        let mut has_unbacked_redraw = false;
        let mut min_backoff: Option<Duration> = None;

        for &mid in &state.redraw_requested {
            if self.virtual_outputs.is_active(mid) {
                continue;
            }
            let Some(&(node, _)) = self.monitor_to_crtc.get(&mid) else {
                continue;
            };
            if let Some(retry_at) = self
                .devices
                .get(&node)
                .and_then(|gpu| gpu.error_backoff.retry_at())
            {
                let wait = retry_at.saturating_duration_since(now);
                min_backoff = Some(min_backoff.map_or(wait, |cur| cur.min(wait)));
            } else {
                has_unbacked_redraw = true;
            }
        }

        for &(node, _) in &self.mirror_redraw_pending {
            if let Some(retry_at) = self
                .devices
                .get(&node)
                .and_then(|gpu| gpu.error_backoff.retry_at())
            {
                let wait = retry_at.saturating_duration_since(now);
                min_backoff = Some(min_backoff.map_or(wait, |cur| cur.min(wait)));
            } else {
                has_unbacked_redraw = true;
            }
        }

        if has_unbacked_redraw {
            None
        } else {
            min_backoff
        }
    }

    /// Handle a fired fixed-refresh late-latching deadline timer by latching `deadline_ready` and
    /// re-enqueuing the CRTC for the normal `flush_redraws` pass (preserving early
    /// `display.flush_clients()` ordering and `gpu_recovery` / `error_backoff` gates).
    pub fn handle_render_deadline(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        state: &mut LeafState,
    ) {
        let Some(surface) = self
            .devices
            .get_mut(&node)
            .and_then(|gpu| gpu.surfaces.get_mut(&crtc))
        else {
            return;
        };
        surface.frame_scheduler.mark_deadline_fired();
        if !surface.dpms_on {
            return;
        }
        match surface.role {
            OutputSurfaceRole::Independent { monitor_id } => {
                state.redraw_requested.insert(monitor_id);
            }
            OutputSurfaceRole::Mirror { .. } => {
                self.mirror_redraw_pending.insert((node, crtc));
            }
        }
    }

    /// Decide whether a CRTC should render immediately during `flush_redraws` or arm a one-shot
    /// late-latching `RenderDeadline` timer to coalesce further commits and cursor motion.
    fn schedule_crtc_render(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        now: Instant,
        is_cursor_only: bool,
        event_queue: &Rc<RefCell<VecDeque<UdevLoopEvent>>>,
    ) -> bool {
        let Some(surface) = self
            .devices
            .get_mut(&node)
            .and_then(|gpu| gpu.surfaces.get_mut(&crtc))
        else {
            return false;
        };
        if !surface.dpms_on {
            return false;
        }
        if surface.vblank_state != VBlankState::Idle {
            return surface.vblank_state.request_redraw();
        }
        if surface.frame_scheduler.take_deadline_ready() {
            surface.frame_scheduler.disarm_timer(&self.loop_handle);
            return surface.vblank_state.request_redraw();
        }
        match surface.frame_scheduler.plan_render(
            now,
            surface.snapshot.mode.refresh_mhz,
            surface.compositor.vrr_enabled(),
            is_cursor_only,
        ) {
            RenderScheduleDecision::RenderNow => {
                surface.frame_scheduler.disarm_timer(&self.loop_handle);
                surface.vblank_state.request_redraw()
            }
            RenderScheduleDecision::WaitUntil(deadline) => {
                if !surface.frame_scheduler.is_armed() {
                    let delay = deadline.saturating_duration_since(now);
                    let queue_clone = Rc::clone(event_queue);
                    match self.loop_handle.insert_source(
                        Timer::from_duration(delay),
                        move |_, _, _| {
                            queue_clone
                                .borrow_mut()
                                .push_back(UdevLoopEvent::RenderDeadline { node, crtc });
                            TimeoutAction::Drop
                        },
                    ) {
                        Ok(token) => {
                            surface.frame_scheduler.timer_token = Some(token);
                            false
                        }
                        Err(err) => {
                            warn!(
                                output = %surface.connector_name,
                                "failed to arm late-latching render timer ({err}); rendering immediately"
                            );
                            surface.vblank_state.request_redraw()
                        }
                    }
                } else {
                    false
                }
            }
        }
    }

    /// Drain `state.redraw_requested` and render any idle CRTC immediately (or arm a per-CRTC
    /// fixed-refresh late-latching deadline timer so commits and cursor motions coalesce before
    /// VBlank), marking busy CRTCs `RedrawPending` so their independent vblank triggers the
    /// follow-up frame. Mirror CRTCs are only enqueued when their source monitor actually rendered
    /// non-empty damage or when session-lock state transitions.
    pub fn flush_redraws(
        &mut self,
        state: &mut LeafState,
        event_queue: &Rc<RefCell<VecDeque<UdevLoopEvent>>>,
        elapsed: Duration,
    ) {
        let now = Instant::now();
        let lock_tag = SessionLockTag::from_state(&state.session_lock);
        if lock_tag != self.last_session_lock {
            self.last_session_lock = lock_tag;
            for (&m_node, gpu) in &self.devices {
                for (&m_crtc, surf) in &gpu.surfaces {
                    if surf.dpms_on && surf.mirror_source().is_some() {
                        self.mirror_redraw_pending.insert((m_node, m_crtc));
                    }
                }
            }
        }

        // While a `ContextLost` backoff window is active, leave `redraw_requested` and
        // `mirror_redraw_pending` untouched so unrelated event-loop wakeups do not spam
        // `render_frame` / `ContextLost` logs before `retry_at`.
        if self
            .gpu_recovery
            .retry_at()
            .is_some_and(|retry_at| retry_at > now)
        {
            return;
        }

        let mut interrupted_by_context_lost = false;
        if !state.redraw_requested.is_empty() {
            self.redraw_scratch.clear();
            let core = &state.core;
            state.redraw_requested.retain(|&mid| {
                if core.monitors.get(mid).is_some_and(|m| m.is_virtual) {
                    true
                } else {
                    if self.monitor_to_crtc.contains_key(&mid) {
                        self.redraw_scratch.push(mid);
                    }
                    false
                }
            });
            for idx in 0..self.redraw_scratch.len() {
                let mid = self.redraw_scratch[idx];
                let Some(&(node, crtc)) = self.monitor_to_crtc.get(&mid) else {
                    continue;
                };
                if let Some(gpu) = self.devices.get_mut(&node) {
                    if gpu.error_backoff.is_backed_off(now) {
                        state.redraw_requested.insert(mid);
                        continue;
                    }
                    gpu.error_backoff.clear_elapsed_backoff(now);
                }
                let is_cursor_only = state.perf_metrics.is_cursor_only_pending(mid);
                let should_render =
                    self.schedule_crtc_render(node, crtc, now, is_cursor_only, event_queue);

                if should_render
                    && let Some(recovery) = self.render_crtc(node, crtc, state, elapsed)
                {
                    interrupted_by_context_lost = true;
                    requeue_remaining_on_backoff(
                        recovery,
                        &self.redraw_scratch[idx..],
                        &mut state.redraw_requested,
                    );
                    break;
                }
            }
            self.redraw_scratch.clear();
        }

        if !interrupted_by_context_lost {
            self.flush_virtual_outputs(state, elapsed);
        }

        if !interrupted_by_context_lost && !self.mirror_redraw_pending.is_empty() {
            self.mirror_redraw_scratch.clear();
            self.mirror_redraw_scratch
                .extend(self.mirror_redraw_pending.drain());
            for idx in 0..self.mirror_redraw_scratch.len() {
                let (node, crtc) = self.mirror_redraw_scratch[idx];
                if let Some(gpu) = self.devices.get_mut(&node) {
                    if gpu.error_backoff.is_backed_off(now) {
                        self.mirror_redraw_pending.insert((node, crtc));
                        continue;
                    }
                    gpu.error_backoff.clear_elapsed_backoff(now);
                }
                let should_render = self.schedule_crtc_render(node, crtc, now, false, event_queue);

                if should_render
                    && let Some(recovery) = self.render_crtc(node, crtc, state, elapsed)
                {
                    requeue_remaining_on_backoff(
                        recovery,
                        &self.mirror_redraw_scratch[idx..],
                        &mut self.mirror_redraw_pending,
                    );
                    break;
                }
            }
            self.mirror_redraw_scratch.clear();
        }
    }

    /// Render any damaged or capture-requested runtime virtual outputs using the primary GPU's
    /// `GlesRenderer` and `GbmAllocator`, marking damaged virtual monitors for `CopyWithDamage`.
    fn flush_virtual_outputs(&mut self, state: &mut LeafState, elapsed: Duration) {
        if state.virtual_outputs.is_empty()
            && self.virtual_outputs.active_monitor_ids().next().is_none()
        {
            return;
        }
        let Some(primary_rn) = self.primary_render_node else {
            return;
        };
        let mut allocator = self.allocator_for_render_node(primary_rn);
        let Ok(mut renderer) = self.gpus.single_renderer(&primary_rn) else {
            warn!("failed to acquire primary renderer for virtual outputs on {primary_rn}");
            return;
        };
        let dmabuf_export = allocator.as_mut().map(|alloc| (alloc, primary_rn));
        let tick_result = self.virtual_outputs.tick(
            state,
            renderer.as_mut(),
            &mut self.cursor_cache,
            dmabuf_export,
            &self.loop_handle,
            Instant::now(),
            elapsed,
        );
        for mid in tick_result.damaged {
            self.damaged_monitors.insert(mid);
        }
    }

    /// Render a single CRTC; returns `Some(recovery)` if `ContextLost` occurred and recovery was
    /// attempted (so the caller stops iterating stale redraw scratch entries and re-queues them
    /// on backoff/failure).
    fn render_crtc(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        state: &mut LeafState,
        elapsed: Duration,
    ) -> Option<ContextLostRecovery> {
        let device_render_node = self.devices.get(&node).and_then(|gpu| gpu.render_node);
        let Some(route) = select_gpu_render_route(self.primary_render_node, device_render_node)
        else {
            warn!("no render-capable GPU available to render CRTC {crtc:?} on {node}");
            return None;
        };

        let primary_rn = match route {
            GpuRenderRoute::PrimarySingle { render_node } => render_node,
            GpuRenderRoute::SecondaryMultiGpu {
                primary_render_node,
                ..
            }
            | GpuRenderRoute::SecondaryRenderlessPrime {
                primary_render_node,
            } => primary_render_node,
        };
        let is_mirror = self
            .devices
            .get(&node)
            .and_then(|gpu| gpu.surfaces.get(&crtc))
            .is_some_and(|surface| matches!(surface.role, OutputSurfaceRole::Mirror { .. }));
        let mut primary_allocator = is_mirror
            .then(|| self.allocator_for_render_node(primary_rn))
            .flatten();

        let mut rendered_source_monitor = None;
        let mut retry_target = None;
        let mut context_lost = false;

        {
            let mut renderer = match route {
                GpuRenderRoute::PrimarySingle { render_node } => {
                    match self.gpus.single_renderer(&render_node) {
                        Ok(r) => r,
                        Err(err) => {
                            warn!("failed to acquire single renderer for {render_node}: {err}");
                            return None;
                        }
                    }
                }
                GpuRenderRoute::SecondaryMultiGpu {
                    primary_render_node,
                    target_render_node,
                } => match self.gpus.renderer(
                    &primary_render_node,
                    &target_render_node,
                    Fourcc::Abgr8888,
                ) {
                    Ok(r) => r,
                    Err(err) => {
                        warn!(
                            "failed to acquire multi-GPU renderer ({primary_render_node} -> {target_render_node}): {err}"
                        );
                        return None;
                    }
                },
                GpuRenderRoute::SecondaryRenderlessPrime {
                    primary_render_node,
                } => match self.gpus.single_renderer(&primary_render_node) {
                    Ok(r) => r,
                    Err(err) => {
                        warn!(
                            "failed to acquire primary renderer for render-less device {node} ({primary_render_node}): {err}"
                        );
                        return None;
                    }
                },
            };

            if let Some(gpu) = self.devices.get_mut(&node) {
                let drm = &gpu.drm;
                let surface_feedback = gpu.surface_dmabuf_feedback.as_ref();
                if let Some(surface) = gpu.surfaces.get_mut(&crtc) {
                    let outcome = surface.render_and_queue(
                        drm,
                        &mut renderer,
                        primary_allocator.as_mut(),
                        primary_rn,
                        surface_feedback,
                        state,
                        &mut self.cursor_cache,
                        elapsed,
                    );
                    match outcome {
                        RenderQueueOutcome::Queued => {
                            self.gpu_recovery.on_frame_queued();
                            if let Some(monitor_id) = surface.monitor_id() {
                                self.damaged_monitors.insert(monitor_id);
                                rendered_source_monitor = Some(monitor_id);
                            }
                        }
                        RenderQueueOutcome::RetryNeeded => {
                            retry_target = Some(surface.monitor_id());
                        }
                        RenderQueueOutcome::ContextLost => {
                            context_lost = true;
                        }
                        RenderQueueOutcome::Skipped => {}
                    }
                }
            }
        }

        if context_lost {
            return Some(self.recover_from_context_lost(state));
        }

        if let Some(mid) = rendered_source_monitor {
            self.enqueue_mirrors_for_monitor(mid, state);
        }
        if let Some(target) = retry_target {
            match target {
                Some(monitor_id) => {
                    state.redraw_requested.insert(monitor_id);
                }
                None => {
                    self.mirror_redraw_pending.insert((node, crtc));
                }
            }
        }
        None
    }

    /// Remove a stale `DrmOutputSurface` (bound to a torn-down `GpuManager`), drop its
    /// `LeafDrmCompositor`, and clean up monitor/mirror tracking in `self` and `state`.
    fn remove_stale_crtc_surface(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        state: &mut LeafState,
    ) {
        if let Some(gpu) = self.devices.get_mut(&node)
            && let Some(mut old_surface) = gpu.surfaces.remove(&crtc)
        {
            old_surface.vblank_throttle.cancel(&self.loop_handle);
            old_surface.frame_scheduler.cancel(&self.loop_handle);
            old_surface.gamma_mode.destroy_active_blob(&gpu.drm);
            let role = old_surface.role.clone();
            drop(old_surface);
            self.cleanup_removed_crtc_role(node, crtc, role, state);
        }
    }

    /// Clean up compositor and mirror state for a removed CRTC surface role.
    fn cleanup_removed_crtc_role(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        role: OutputSurfaceRole,
        state: &mut LeafState,
    ) {
        match role {
            OutputSurfaceRole::Independent { monitor_id } => {
                self.monitor_to_crtc.remove(&monitor_id);
                state.remove_output(monitor_id);
            }
            OutputSurfaceRole::Mirror { .. } => {
                self.mirror_redraw_pending.remove(&(node, crtc));
            }
        }
    }

    /// Tear down and rebuild `GpuManager`, EGL displays, `wl_display` EGL binding, cursor cache,
    /// `zwp_linux_dmabuf_v1` / `ext_image_copy_capture_v1` constraints, and every active CRTC's
    /// `LeafDrmCompositor` **in-place** after an unrecoverable GPU reset (`ContextLost`).
    ///
    /// Preserves `MonitorId`, `wl_output`, `role`, `snapshot`, `drm_mode`, and `dpms_on` so
    /// windows, workspaces, and layouts are never disrupted, and keeps existing `DrmDevice` fds
    /// and `calloop` notifier registrations intact.
    ///
    /// Rate-limited by [`GpuResetRecoveryPolicy`] so a permanently hung GPU cannot spin-loop.
    pub fn recover_from_context_lost(&mut self, state: &mut LeafState) -> ContextLostRecovery {
        let now = Instant::now();
        let attempt = match self.gpu_recovery.request_recovery(now) {
            GpuRecoveryDecision::Proceed { attempt } => attempt,
            GpuRecoveryDecision::Backoff { retry_at } => {
                let remaining_ms = retry_at.saturating_duration_since(now).as_millis();
                warn!(
                    remaining_ms,
                    "GPU ContextLost recovery rate-limited by backoff; skipping rebuild"
                );
                return ContextLostRecovery::Backoff(retry_at);
            }
        };

        error!(
            attempt,
            max_attempts = GPU_RECOVERY_MAX_ATTEMPTS,
            "starting full GPU/EGL ContextLost recovery"
        );

        // Drop all GPU-bound mirror textures before replacing `GpuManager`.
        for gpu in self.devices.values_mut() {
            for surface in gpu.surfaces.values_mut() {
                surface.mirror_cache = None;
            }
        }

        match GpuManager::new(GbmGlesBackend::with_context_priority(ContextPriority::High)) {
            Ok(fresh_gpus) => {
                self.gpus = fresh_gpus;
            }
            Err(err) => {
                error!("failed to recreate GpuManager during ContextLost recovery: {err}");
                return self
                    .gpu_recovery
                    .enter_backoff_after_failure()
                    .map_or(ContextLostRecovery::Failed, ContextLostRecovery::Backoff);
            }
        }

        // Re-initialize EGL render nodes on all live DRM GPUs (preserving `DrmDevice` fds and
        // `calloop` notifier tokens).
        for (&node, gpu) in &mut self.devices {
            let render_node = match init_egl_render_node(&mut self.gpus, &gpu.gbm, node) {
                Ok(rn) => Some(rn),
                Err(err) => {
                    warn!("EGL re-initialization failed for {node} during recovery: {err}");
                    None
                }
            };
            gpu.render_node = render_node;
            gpu.exporter = GbmFramebufferExporter::new(gpu.gbm.clone(), render_node.into());
        }

        self.reelect_primary_gpu("ContextLost recovery");

        // Re-bind `wl_display` on the newly built primary EGL renderer so hardware-accelerated
        // clients can continue importing buffers cleanly.
        if let Some(primary_rn) = self.primary_render_node {
            match self.gpus.single_renderer(&primary_rn) {
                Ok(mut renderer) => match renderer.bind_wl_display(&state.display_handle) {
                    Ok(()) => info!("re-bound EGL wl_display after ContextLost recovery"),
                    Err(err) => warn!(
                        "EGL wl_display re-bind after ContextLost recovery failed (non-fatal): {err}"
                    ),
                },
                Err(err) => {
                    warn!(
                        "failed to acquire rebuilt primary renderer {primary_rn} to re-bind wl_display: {err}"
                    );
                }
            }
        }

        // Rebuild cursor theme textures and refresh dmabuf / image-capture constraints.
        self.cursor_cache = CursorThemeCache::from_config(&state.config.cursor);
        self.refresh_dmabuf_feedback(state);

        // Recreate each active CRTC's `LeafDrmCompositor` in-place while preserving MonitorId,
        // wl_output, role, snapshot, drm_mode, and dpms_on.
        let targets: Vec<(DrmNode, crtc::Handle)> = self
            .devices
            .iter()
            .flat_map(|(&node, gpu)| gpu.surfaces.keys().map(move |&crtc| (node, crtc)))
            .collect();

        for (node, crtc) in targets {
            let device_render_node = self.devices.get(&node).and_then(|gpu| gpu.render_node);
            let Some(route) = select_gpu_render_route(self.primary_render_node, device_render_node)
            else {
                warn!(
                    "no render-capable GPU available to rebuild CRTC {crtc:?} on {node} after ContextLost; removing stale surface"
                );
                self.remove_stale_crtc_surface(node, crtc, state);
                continue;
            };

            let (render_node, compositor_allocator, compositor_exporter, is_renderless_prime) = {
                let Some(gpu) = self.devices.get(&node) else {
                    continue;
                };
                match route {
                    GpuRenderRoute::PrimarySingle { render_node } => (
                        render_node,
                        gpu.allocator.clone(),
                        gpu.exporter.clone(),
                        false,
                    ),
                    GpuRenderRoute::SecondaryMultiGpu {
                        target_render_node, ..
                    } => (
                        target_render_node,
                        gpu.allocator.clone(),
                        gpu.exporter.clone(),
                        false,
                    ),
                    GpuRenderRoute::SecondaryRenderlessPrime {
                        primary_render_node,
                    } => {
                        let Some(primary_allocator) =
                            self.allocator_for_render_node(primary_render_node)
                        else {
                            warn!(
                                "primary GPU GBM allocator unavailable while rebuilding render-less CRTC {crtc:?} on {node}; removing stale surface"
                            );
                            self.remove_stale_crtc_surface(node, crtc, state);
                            continue;
                        };
                        let prime_exporter = GbmFramebufferExporter::new(
                            gpu.gbm.clone(),
                            Some(primary_render_node).into(),
                        );
                        (primary_render_node, primary_allocator, prime_exporter, true)
                    }
                }
            };

            let render_formats = {
                let Ok(mut renderer) = self.gpus.single_renderer(&render_node) else {
                    warn!(
                        "unable to acquire renderer {render_node} while rebuilding CRTC {crtc:?} on {node}; removing stale surface"
                    );
                    self.remove_stale_crtc_surface(node, crtc, state);
                    continue;
                };
                renderer
                    .as_mut()
                    .egl_context()
                    .dmabuf_render_formats()
                    .iter()
                    .copied()
                    .collect::<Vec<_>>()
            };

            let Some(gpu) = self.devices.get_mut(&node) else {
                continue;
            };
            let Some(old_surface) = gpu.surfaces.remove(&crtc) else {
                continue;
            };

            // Destructure and explicitly drop the old `LeafDrmCompositor` before calling
            // `DrmDevice::create_surface` so the CRTC handle is released cleanly.
            let DrmOutputSurface {
                connector,
                connector_name,
                crtc,
                role,
                device_node,
                compositor: old_compositor,
                vblank_throttle: mut old_vblank_throttle,
                frame_scheduler: mut old_frame_scheduler,
                gamma_mode: mut old_gamma_mode,
                snapshot,
                drm_mode,
                overlay_scanout: old_overlay_policy,
                vrr: old_vrr,
                allow_tearing,
                async_page_flip_capable,
                content_type_prop,
                dpms_on,
                ..
            } = old_surface;
            old_vblank_throttle.cancel(&self.loop_handle);
            old_frame_scheduler.cancel(&self.loop_handle);
            old_gamma_mode.destroy_active_blob(&gpu.drm);
            drop(old_compositor);

            let mode_source = match &role {
                OutputSurfaceRole::Independent { monitor_id } => {
                    let Some(output) = state.outputs.get(monitor_id) else {
                        warn!(
                            "wl_output missing for monitor {monitor_id:?} ('{connector_name}') during recovery; dropping CRTC"
                        );
                        self.monitor_to_crtc.remove(monitor_id);
                        continue;
                    };
                    OutputModeSource::from(output)
                }
                OutputSurfaceRole::Mirror { .. } => OutputModeSource::Static {
                    size: (snapshot.mode.width.max(1), snapshot.mode.height.max(1)).into(),
                    scale: Scale::from(1.0),
                    transform: snapshot.transform,
                },
            };

            let mut compositor = match create_drm_compositor_with_fallbacks(
                gpu,
                crtc,
                drm_mode,
                connector,
                &connector_name,
                mode_source,
                compositor_allocator,
                compositor_exporter,
                render_formats,
                is_renderless_prime,
            ) {
                Ok(c) => c,
                Err(err) => {
                    error!(
                        "failed to rebuild DrmCompositor for '{connector_name}' during ContextLost recovery: {err}"
                    );
                    self.cleanup_removed_crtc_role(node, crtc, role, state);
                    continue;
                }
            };

            let gamma_mode = GammaMode::probe(&gpu.drm, crtc, &connector_name);
            let vrr_support = query_vrr_support(&compositor, connector, &connector_name);
            let _ = compositor.use_vrr(false);
            if !dpms_on && let Err(err) = compositor.clear() {
                debug!(
                    "re-applying DPMS Off on '{connector_name}' after ContextLost recovery returned: {err}"
                );
            }

            let rebuilt = DrmOutputSurface {
                connector,
                connector_name: connector_name.clone(),
                crtc,
                role: role.clone(),
                device_node,
                render_node,
                compositor,
                vblank_state: VBlankState::Idle,
                vblank_throttle: VBlankThrottle::default(),
                frame_scheduler: FrameScheduler::new(old_frame_scheduler.policy),
                gamma_mode,
                snapshot,
                drm_mode,
                mirror_cache: None,
                hw_cursor: HwCursorPolicy::new(env::var_os("LEAF_NO_HW_CURSOR").is_some()),
                overlay_scanout: OverlayScanoutPolicy::new(
                    env::var_os("LEAF_NO_OVERLAY_SCANOUT").is_some(),
                    old_overlay_policy.is_configured(),
                ),
                vrr: VrrPolicy::new(vrr_support, old_vrr.mode),
                allow_tearing,
                async_page_flip_capable,
                tearing_eligible: false,
                direct_scanout_active: false,
                content_type_prop,
                last_content_type: None,
                last_dmabuf_feedback_key: None,
                dpms_on,
                consecutive_context_lost: 0,
            };
            gpu.surfaces.insert(crtc, rebuilt);

            if dpms_on {
                match role {
                    OutputSurfaceRole::Independent { monitor_id } => {
                        state.mark_gamma_dirty(monitor_id);
                        state.redraw_requested.insert(monitor_id);
                    }
                    OutputSurfaceRole::Mirror { .. } => {
                        self.mirror_redraw_pending.insert((node, crtc));
                    }
                }
            }

            info!(
                output = %connector_name,
                ?crtc,
                dpms_on,
                "rebuilt LeafDrmCompositor in-place after ContextLost"
            );
        }

        ContextLostRecovery::Recovered
    }

    /// Service any queued `zwlr_screencopy_frame_v1`, `ext_image_copy_capture_frame_v1`, and
    /// `zwlr_export_dmabuf_frame_v1` requests using the primary GPU renderer / GBM allocator.
    pub fn process_pending_screencopies(&mut self, state: &mut LeafState, elapsed: Duration) {
        state
            .pending_screencopies
            .retain(|req| req.frame.is_alive());
        state
            .pending_export_dmabufs
            .retain(|req| req.frame.is_alive());

        if state.pending_screencopies.is_empty() {
            if !state.screencopy_manager_state.is_cache_empty() {
                state.screencopy_manager_state.evict_stale(Instant::now());
            }
        } else {
            let monitor_ids: Vec<MonitorId> = state
                .pending_screencopies
                .iter()
                .map(|req| req.monitor_id)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();

            for mid in monitor_ids {
                let damaged = self.damaged_monitors.contains(&mid);
                let has_actionable = state
                    .pending_screencopies
                    .iter()
                    .any(|req| req.monitor_id == mid && (!req.with_damage || damaged));
                if !has_actionable {
                    continue;
                }

                // Always service `zwlr_screencopy` on `primary_render_node` (matching
                // `ext_image_copy_capture_v1`) so secondary-GPU monitors can import primary-GPU
                // tiled client textures cleanly.
                let Some(primary_rn) = self.primary_render_node else {
                    warn!("no primary render node available for screencopy; failing queued frames");
                    screencopy::fail_pending_screencopies(state, mid);
                    continue;
                };
                let Ok(mut renderer) = self.gpus.single_renderer(&primary_rn) else {
                    warn!("failed to acquire primary renderer for screencopy on {primary_rn}");
                    screencopy::fail_pending_screencopies(state, mid);
                    continue;
                };
                screencopy::process_pending_screencopies(
                    state,
                    renderer.as_mut(),
                    &mut self.cursor_cache,
                    mid,
                    elapsed,
                    damaged,
                );
            }
        }

        if state.image_capture_manager_state.has_pending_frames() {
            // Always service `ext_image_copy_capture_v1` (both output and toplevel frames) on
            // `primary_render_node` so the rendering GPU matches the advertised
            // `DmabufConstraints.node` and primary-GPU client textures.
            if let Some(primary_rn) = self.primary_render_node
                && let Ok(mut renderer) = self.gpus.single_renderer(&primary_rn)
            {
                image_capture::process_pending_image_captures(
                    state,
                    renderer.as_mut(),
                    &mut self.cursor_cache,
                    None,
                    true,
                    elapsed,
                );
            } else {
                warn!(
                    "no primary renderer available for ext-image-copy-capture; failing queued frames"
                );
                image_capture::fail_all_pending_frames(state, CaptureFailureReason::Unknown);
            }
        }

        if !state.pending_export_dmabufs.is_empty() {
            let monitor_ids: Vec<MonitorId> = state
                .pending_export_dmabufs
                .iter()
                .map(|req| req.monitor_id)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();

            for mid in monitor_ids {
                // Always service `zwlr_export_dmabuf` on `primary_render_node` using the primary
                // allocator (matching `ext_image_copy_capture_v1`) so secondary-GPU monitors can
                // import primary-GPU tiled client textures cleanly.
                let Some(primary_rn) = self.primary_render_node else {
                    warn!(
                        "no primary render node available for export-dmabuf; cancelling queued frames"
                    );
                    export_dmabuf::cancel_pending_for_output(state, mid, CancelReason::Permanent);
                    continue;
                };
                let Some(mut allocator) = self.allocator_for_render_node(primary_rn) else {
                    warn!("no primary GBM allocator available for export-dmabuf on {primary_rn}");
                    export_dmabuf::cancel_pending_for_output(state, mid, CancelReason::Permanent);
                    continue;
                };
                let Ok(mut renderer) = self.gpus.single_renderer(&primary_rn) else {
                    warn!("failed to acquire primary renderer for export-dmabuf on {primary_rn}");
                    export_dmabuf::cancel_pending_for_output(state, mid, CancelReason::Temporary);
                    continue;
                };
                export_dmabuf::process_pending_export_dmabufs(
                    state,
                    renderer.as_mut(),
                    &mut allocator,
                    primary_rn,
                    &mut self.cursor_cache,
                    mid,
                    elapsed,
                );
            }
        }

        self.damaged_monitors.clear();
    }

    /// Return `true` if `monitor_id` is currently backed by an active, DPMS-On scanout CRTC or an
    /// active runtime virtual output.
    #[must_use]
    pub fn is_monitor_active(&self, monitor_id: MonitorId) -> bool {
        if self.virtual_outputs.is_active(monitor_id) {
            return true;
        }
        self.monitor_to_crtc
            .get(&monitor_id)
            .and_then(|&(node, crtc)| self.devices.get(&node)?.surfaces.get(&crtc))
            .is_some_and(|s| s.dpms_on)
    }

    /// Return the set of `MonitorId`s currently backed by an active, DPMS-On scanout CRTC or an
    /// active runtime virtual output.
    ///
    /// DPMS-Off monitors are excluded so the ~60 Hz fallback frame timer continues delivering
    /// frame callbacks to their clients without stalling.
    #[must_use]
    pub fn active_monitor_ids(&self) -> HashSet<MonitorId> {
        let mut active: HashSet<MonitorId> = self
            .monitor_to_crtc
            .iter()
            .filter_map(|(&mid, &(node, crtc))| {
                let dpms_on = self
                    .devices
                    .get(&node)
                    .and_then(|gpu| gpu.surfaces.get(&crtc))
                    .is_some_and(|s| s.dpms_on);
                dpms_on.then_some(mid)
            })
            .collect();
        active.extend(self.virtual_outputs.active_monitor_ids());
        active
    }
}

/// Create a [`LeafDrmCompositor`] for `(crtc, connector)` using the progressive modifier fallback
/// ladder:
/// 1. `render_formats` with Intel CCS modifiers filtered out (to prevent display bandwidth
///    exhaustion on multi-monitor Intel setups).
/// 2. For render-less PRIME devices (`is_renderless_prime`), retry with
///    [`prime_linear_fallback_formats`].
/// 3. Universal [`Modifier::Invalid`](smithay::backend::allocator::Modifier::Invalid) fallback via
///    [`invalid_modifier_fallback_formats`] when explicit modifier negotiation fails.
#[allow(clippy::too_many_arguments)]
fn create_drm_compositor_with_fallbacks(
    gpu: &mut DrmGpu,
    crtc: crtc::Handle,
    drm_mode: DrmMode,
    connector: drm_connector::Handle,
    output_name: &str,
    mode_source: OutputModeSource,
    allocator: GbmAllocator<DrmDeviceFd>,
    exporter: GbmFramebufferExporter<DrmDeviceFd>,
    render_formats: Vec<Format>,
    is_renderless_prime: bool,
) -> Result<LeafDrmCompositor, Box<dyn Error>> {
    let filtered_formats = filter_intel_ccs_modifiers(render_formats);

    let drm_surface = gpu.drm.create_surface(crtc, drm_mode, &[connector])?;
    let first_err = match DrmCompositor::new(
        mode_source.clone(),
        drm_surface,
        None,
        allocator.clone(),
        exporter.clone(),
        SUPPORTED_COLOR_FORMATS.iter().copied(),
        filtered_formats.clone(),
        gpu.drm.cursor_size(),
        Some(gpu.gbm.clone()),
    ) {
        Ok(compositor) => return Ok(compositor),
        Err(err) => err,
    };

    let mut last_err: Box<dyn Error> = Box::new(first_err);

    if is_renderless_prime {
        let linear_formats =
            prime_linear_fallback_formats(SUPPORTED_COLOR_FORMATS, &filtered_formats);
        warn!(
            "DrmCompositor::new failed for render-less PRIME output '{output_name}' ({last_err}); \
             retrying with linear modifier fallback"
        );
        let retry_surface = gpu.drm.create_surface(crtc, drm_mode, &[connector])?;
        match DrmCompositor::new(
            mode_source.clone(),
            retry_surface,
            None,
            allocator.clone(),
            exporter.clone(),
            SUPPORTED_COLOR_FORMATS.iter().copied(),
            linear_formats,
            gpu.drm.cursor_size(),
            Some(gpu.gbm.clone()),
        ) {
            Ok(compositor) => return Ok(compositor),
            Err(err) => {
                last_err = Box::new(err);
            }
        }
    }

    let invalid_formats =
        invalid_modifier_fallback_formats(SUPPORTED_COLOR_FORMATS, &filtered_formats);
    warn!(
        "DrmCompositor::new failed for '{output_name}' ({last_err}); \
         retrying with Modifier::Invalid fallback"
    );
    let invalid_surface = gpu.drm.create_surface(crtc, drm_mode, &[connector])?;
    DrmCompositor::new(
        mode_source,
        invalid_surface,
        None,
        allocator,
        exporter,
        SUPPORTED_COLOR_FORMATS.iter().copied(),
        invalid_formats,
        gpu.drm.cursor_size(),
        Some(gpu.gbm.clone()),
    )
    .map_err(Into::into)
}

/// Initialize an EGL display on `gbm` and register its hardware render node in `gpus`.
///
/// Software EGL renderers (e.g. `llvmpipe` on DisplayLink/`evdi`/`udl`/`simpledrm`) are
/// explicitly rejected so the device falls back to `SecondaryRenderlessPrime` on the primary
/// hardware GPU instead of slow software multi-GPU rendering.
fn init_egl_render_node(
    gpus: &mut GpuManager<GbmGlesBackend<GlesRenderer, DrmDeviceFd>>,
    gbm: &GbmDevice<DrmDeviceFd>,
    fallback_node: DrmNode,
) -> Result<DrmNode, Box<dyn Error>> {
    // SAFETY: `gbm` is a valid open `GbmDevice` whose lifetime exceeds EGL initialization.
    let display = unsafe { EGLDisplay::new(gbm.clone())? };
    let egl_device = EGLDevice::device_for_display(&display)?;
    if egl_device.is_software() {
        return Err(format!(
            "rejecting software EGL renderer for DRM device {fallback_node}; \
             falling back to render-less PRIME scanout"
        )
        .into());
    }
    let render_node = egl_device
        .try_get_render_node()
        .ok()
        .flatten()
        .unwrap_or(fallback_node);
    gpus.as_mut().add_node(render_node, gbm.clone())?;
    Ok(render_node)
}

/// Query a DRM connector's [`VrrSupport`] (`Supported`, `RequiresModeset`, or `NotSupported`).
fn query_vrr_support(
    compositor: &LeafDrmCompositor,
    connector: drm_connector::Handle,
    output_name: &str,
) -> VrrSupport {
    match compositor.vrr_supported(connector) {
        Ok(support @ (VrrSupport::Supported | VrrSupport::RequiresModeset)) => {
            debug!(
                output = %output_name,
                ?support,
                "DRM connector supports Variable Refresh Rate"
            );
            support
        }
        Ok(VrrSupport::NotSupported) => VrrSupport::NotSupported,
        Err(err) => {
            debug!(
                output = %output_name,
                "vrr_supported query failed (treating as unsupported): {err}"
            );
            VrrSupport::NotSupported
        }
    }
}

/// Best-effort reset of DRM connector `"HDR_OUTPUT_METADATA"` (to `0`) and `"Colorspace"` (to
/// `"Default"`) on output connect and VT resume so switching from an HDR session (e.g. Gamescope
/// or KDE) back into SDR `leaf` never leaves displays washed out.
fn reset_connector_hdr_and_colorspace(
    drm: &DrmDevice,
    connector: drm_connector::Handle,
    output_name: &str,
) {
    let Ok(props) = drm.get_properties(connector) else {
        return;
    };
    let mut updates: Vec<(property::Handle, u64)> = Vec::new();
    let (handles, values) = props.as_props_and_values();
    for (&prop_handle, &raw_value) in handles.iter().zip(values.iter()) {
        let Ok(prop_info) = drm.get_property(prop_handle) else {
            continue;
        };
        match prop_info.name().to_str() {
            Ok("HDR_OUTPUT_METADATA") => {
                if matches!(prop_info.value_type(), property::ValueType::Blob) && raw_value != 0 {
                    updates.push((prop_handle, 0));
                }
            }
            Ok("Colorspace") => {
                if let property::ValueType::Enum(values) = prop_info.value_type() {
                    let default_val = values
                        .values()
                        .1
                        .iter()
                        .find(|item| item.name().to_str() == Ok("Default"))
                        .map_or(0, |item| item.value());
                    if raw_value != default_val {
                        updates.push((prop_handle, default_val));
                    }
                }
            }
            _ => {}
        }
    }

    if updates.is_empty() {
        return;
    }

    if drm.is_atomic() {
        let mut req = AtomicModeReq::new();
        for &(prop_handle, val) in &updates {
            req.add_raw_property(connector.into(), prop_handle, val);
        }
        match drm.atomic_commit(AtomicCommitFlags::ALLOW_MODESET, req) {
            Ok(()) => {
                debug!(
                    output = %output_name,
                    count = updates.len(),
                    "reset connector HDR_OUTPUT_METADATA / Colorspace to SDR default (atomic)"
                );
            }
            Err(err) => {
                debug!(
                    output = %output_name,
                    "best-effort atomic HDR_OUTPUT_METADATA / Colorspace reset failed: {err}"
                );
            }
        }
    } else {
        for &(prop_handle, val) in &updates {
            if let Err(err) = drm.set_property(connector, prop_handle, val) {
                debug!(
                    output = %output_name,
                    ?prop_handle,
                    val,
                    "best-effort legacy HDR_OUTPUT_METADATA / Colorspace reset failed: {err}"
                );
            }
        }
    }
}

/// Candidate unmanaged disabled connector and its currently attached kernel KMS CRTC.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DisabledConnectorCrtcTarget {
    connector_name: String,
    connector: drm_connector::Handle,
    crtc: crtc::Handle,
}

/// Select connected desktop connectors configured as disabled that have no active `DrmCompositor`
/// surface, are not leased out via `wp_drm_lease_v1`, and still have an attached CRTC in kernel
/// KMS state not owned by any active surface or DRM lease.
#[must_use]
fn select_disabled_connector_crtcs(
    scanned_connectors: &HashMap<String, ScannedConnector>,
    active_surface_connectors: &HashSet<drm_connector::Handle>,
    active_surface_crtcs: &HashSet<crtc::Handle>,
    leased_connectors: &HashSet<drm_connector::Handle>,
    leased_crtcs: &HashSet<crtc::Handle>,
    is_connector_disabled: impl Fn(&ScannedConnector) -> bool,
) -> Vec<DisabledConnectorCrtcTarget> {
    let mut targets: Vec<DisabledConnectorCrtcTarget> = scanned_connectors
        .values()
        .filter_map(|conn| {
            if conn.non_desktop || !is_connector_disabled(conn) {
                return None;
            }
            if active_surface_connectors.contains(&conn.handle)
                || leased_connectors.contains(&conn.handle)
            {
                return None;
            }
            let crtc = conn.current_crtc?;
            if active_surface_crtcs.contains(&crtc) || leased_crtcs.contains(&crtc) {
                return None;
            }
            Some(DisabledConnectorCrtcTarget {
                connector_name: conn.name.clone(),
                connector: conn.handle,
                crtc,
            })
        })
        .collect();
    targets.sort_by(|a, b| a.connector_name.cmp(&b.connector_name));
    targets
}

/// Look up a DRM object property handle by name.
fn find_drm_property<T: ResourceHandle>(
    drm: &DrmDevice,
    handle: T,
    prop_name: &str,
) -> Option<property::Handle> {
    let props = drm.get_properties(handle).ok()?;
    for &prop_handle in props.as_props_and_values().0 {
        let Ok(info) = drm.get_property(prop_handle) else {
            continue;
        };
        if info.name().to_str() == Ok(prop_name) {
            return Some(prop_handle);
        }
    }
    None
}

/// Blank an unmanaged disabled connector's CRTC via atomic KMS (detaching all planes currently
/// bound to that CRTC to avoid kernel `drm_atomic_crtc_check` `-EINVAL`) or legacy `set_crtc`.
fn disable_connector_crtc(
    drm: &DrmDevice,
    target: &DisabledConnectorCrtcTarget,
) -> Result<(), Box<dyn Error>> {
    if drm.is_atomic() {
        let mut req = AtomicModeReq::new();
        if let Some(conn_crtc_prop) = find_drm_property(drm, target.connector, "CRTC_ID") {
            req.add_property(
                target.connector,
                conn_crtc_prop,
                property::Value::CRTC(None),
            );
        }
        if let Some(active_prop) = find_drm_property(drm, target.crtc, "ACTIVE") {
            req.add_property(target.crtc, active_prop, property::Value::Boolean(false));
        }
        if let Some(mode_id_prop) = find_drm_property(drm, target.crtc, "MODE_ID") {
            req.add_property(target.crtc, mode_id_prop, property::Value::Blob(0));
        }
        // Detach every plane currently bound to `target.crtc` (e.g., an `fbcon` primary plane
        // left attached after a VT switch) so `drm_atomic_crtc_check` does not fail with -EINVAL.
        if let Ok(planes) = drm.plane_handles() {
            for plane in planes {
                if drm.get_plane(plane).ok().and_then(|p| p.crtc()) != Some(target.crtc) {
                    continue;
                }
                if let Some(plane_crtc_prop) = find_drm_property(drm, plane, "CRTC_ID") {
                    req.add_property(plane, plane_crtc_prop, property::Value::CRTC(None));
                }
                if let Some(plane_fb_prop) = find_drm_property(drm, plane, "FB_ID") {
                    req.add_property(plane, plane_fb_prop, property::Value::Framebuffer(None));
                }
            }
        }
        drm.atomic_commit(AtomicCommitFlags::ALLOW_MODESET, req)?;
    } else {
        drm.set_crtc(target.crtc, None, (0, 0), &[], None)?;
    }
    Ok(())
}

/// Re-insert the failed and all remaining unvisited redraw targets back into `pending` when
/// `ContextLost` recovery was rate-limited by backoff or failed before rebuilding surfaces.
/// When full recovery succeeded (`ContextLostRecovery::Recovered`), rebuilt active CRTCs were
/// already re-queued by `recover_from_context_lost` so stale scratch entries are not re-added.
fn requeue_remaining_on_backoff<T: Copy + Eq + Hash>(
    recovery: ContextLostRecovery,
    remaining: &[T],
    pending: &mut HashSet<T>,
) {
    match recovery {
        ContextLostRecovery::Recovered => {}
        ContextLostRecovery::Backoff(_) | ContextLostRecovery::Failed => {
            pending.extend(remaining.iter().copied());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_reset_recovery_policy_enforces_exponential_backoff_and_cap() {
        let mut policy = GpuResetRecoveryPolicy::default();
        let t0 = Instant::now();
        assert_eq!(policy.retry_at(), None);

        // Attempt 1 proceeds immediately (no active backoff) and sets 1s next-allowed window.
        assert_eq!(
            policy.request_recovery(t0),
            GpuRecoveryDecision::Proceed { attempt: 1 }
        );
        assert_eq!(policy.retry_at(), None);

        // A second ContextLost within 1s enters active backoff until `t0 + 1s`.
        assert_eq!(
            policy.request_recovery(t0 + Duration::from_millis(500)),
            GpuRecoveryDecision::Backoff {
                retry_at: t0 + Duration::from_secs(1)
            }
        );
        assert_eq!(policy.retry_at(), Some(t0 + Duration::from_secs(1)));

        // Attempt 2 proceeds after 1s (clearing active backoff) and sets 2s next-allowed window.
        let t1 = t0 + Duration::from_secs(1);
        assert_eq!(
            policy.request_recovery(t1),
            GpuRecoveryDecision::Proceed { attempt: 2 }
        );
        assert_eq!(policy.retry_at(), None);
        assert_eq!(
            policy.request_recovery(t1 + Duration::from_secs(1)),
            GpuRecoveryDecision::Backoff {
                retry_at: t1 + Duration::from_secs(2)
            }
        );
        assert_eq!(policy.retry_at(), Some(t1 + Duration::from_secs(2)));

        // Attempt 3 proceeds after 2s and sets 4s next-allowed window.
        let t2 = t1 + Duration::from_secs(2);
        assert_eq!(
            policy.request_recovery(t2),
            GpuRecoveryDecision::Proceed { attempt: 3 }
        );
        assert_eq!(policy.retry_at(), None);

        // Attempt 4 within the 30s window hits the cap and enters 30s cooldown.
        let t3 = t2 + Duration::from_secs(4);
        assert_eq!(
            policy.request_recovery(t3),
            GpuRecoveryDecision::Backoff {
                retry_at: t3 + GPU_RECOVERY_CAP_COOLDOWN
            }
        );
        assert_eq!(policy.retry_at(), Some(t3 + GPU_RECOVERY_CAP_COOLDOWN));

        // Still backed off during cooldown.
        assert_eq!(
            policy.request_recovery(t3 + Duration::from_secs(15)),
            GpuRecoveryDecision::Backoff {
                retry_at: t3 + GPU_RECOVERY_CAP_COOLDOWN
            }
        );

        // After cooldown elapses, recovery is permitted again starting at attempt 1.
        let t4 = t3 + GPU_RECOVERY_CAP_COOLDOWN;
        assert_eq!(
            policy.request_recovery(t4),
            GpuRecoveryDecision::Proceed { attempt: 1 }
        );
        assert_eq!(policy.retry_at(), None);
    }

    #[test]
    fn gpu_reset_recovery_policy_resets_on_frame_queued_and_window_expiry() {
        let mut policy = GpuResetRecoveryPolicy::default();
        let t0 = Instant::now();

        assert_eq!(
            policy.request_recovery(t0),
            GpuRecoveryDecision::Proceed { attempt: 1 }
        );
        // Simulate GpuManager::new failure after Proceed -> enters backoff until next_allowed_at.
        assert_eq!(
            policy.enter_backoff_after_failure(),
            Some(t0 + Duration::from_secs(1))
        );
        assert_eq!(policy.retry_at(), Some(t0 + Duration::from_secs(1)));

        // Successful frame queues (or VT activate reset) clear both backoff and attempt count.
        policy.on_frame_queued();
        assert_eq!(policy.retry_at(), None);
        assert_eq!(
            policy.request_recovery(t0 + Duration::from_millis(10)),
            GpuRecoveryDecision::Proceed { attempt: 1 }
        );

        // Advancing past GPU_RECOVERY_WINDOW resets the attempt count naturally.
        let t_later = t0 + GPU_RECOVERY_WINDOW + Duration::from_secs(1);
        assert_eq!(
            policy.request_recovery(t_later),
            GpuRecoveryDecision::Proceed { attempt: 1 }
        );
    }

    #[test]
    fn requeue_remaining_on_backoff_preserves_failed_and_unvisited_targets() {
        let scratch = [1u32, 2, 3, 4];
        let mut pending = HashSet::new();

        // Backoff at index 1 re-queues the failed target (2) and all unvisited targets (3, 4).
        requeue_remaining_on_backoff(
            ContextLostRecovery::Backoff(Instant::now() + Duration::from_secs(1)),
            &scratch[1..],
            &mut pending,
        );
        assert_eq!(pending, HashSet::from([2, 3, 4]));

        // Failed recovery also preserves failed + unvisited targets.
        pending.clear();
        requeue_remaining_on_backoff(ContextLostRecovery::Failed, &scratch[2..], &mut pending);
        assert_eq!(pending, HashSet::from([3, 4]));

        // Successful recovery does NOT re-insert stale scratch targets (recover_from_context_lost
        // already re-queued every surviving active CRTC).
        pending.clear();
        requeue_remaining_on_backoff(ContextLostRecovery::Recovered, &scratch[1..], &mut pending);
        assert!(pending.is_empty());
    }

    #[test]
    fn drm_error_backoff_guards_paused_session_backs_off_and_resets_on_vblank() {
        let mut backoff = DrmErrorBackoff::default();
        let t0 = Instant::now();

        // Paused session (VT switch race) is ignored without mutating backoff state.
        assert_eq!(
            backoff.on_drm_error(true, t0),
            DrmErrorDecision::IgnorePaused
        );
        assert_eq!(backoff.retry_at(), None);
        assert!(!backoff.is_backed_off(t0));

        // First active-session error recovers immediately and arms 50ms next-allowed window.
        assert_eq!(
            backoff.on_drm_error(false, t0),
            DrmErrorDecision::RecoverNow { attempt: 1 }
        );
        assert_eq!(backoff.retry_at(), None);

        // Immediate follow-up error within 50ms enters backoff instead of busy-spinning.
        let t_soon = t0 + Duration::from_millis(10);
        assert_eq!(
            backoff.on_drm_error(false, t_soon),
            DrmErrorDecision::Backoff {
                retry_at: t0 + DRM_ERROR_BASE_BACKOFF
            }
        );
        assert!(backoff.is_backed_off(t_soon));
        assert_eq!(backoff.retry_at(), Some(t0 + DRM_ERROR_BASE_BACKOFF));

        // Once the deadline elapses, `clear_elapsed_backoff` clears `backoff_until` and attempt 2
        // proceeds with doubled (100ms) window.
        let t1 = t0 + DRM_ERROR_BASE_BACKOFF;
        assert!(!backoff.is_backed_off(t1));
        backoff.clear_elapsed_backoff(t1);
        assert_eq!(backoff.retry_at(), None);
        assert_eq!(
            backoff.on_drm_error(false, t1),
            DrmErrorDecision::RecoverNow { attempt: 2 }
        );

        // Exhaust remaining attempts (3, 4, 5) to trigger the cap cooldown.
        let t2 = t1 + Duration::from_millis(100);
        assert_eq!(
            backoff.on_drm_error(false, t2),
            DrmErrorDecision::RecoverNow { attempt: 3 }
        );
        let t3 = t2 + Duration::from_millis(200);
        assert_eq!(
            backoff.on_drm_error(false, t3),
            DrmErrorDecision::RecoverNow { attempt: 4 }
        );
        let t4 = t3 + Duration::from_millis(400);
        assert_eq!(
            backoff.on_drm_error(false, t4),
            DrmErrorDecision::RecoverNow { attempt: 5 }
        );
        let t5 = t4 + Duration::from_millis(800);
        assert_eq!(
            backoff.on_drm_error(false, t5),
            DrmErrorDecision::Backoff {
                retry_at: t5 + DRM_ERROR_CAP_COOLDOWN
            }
        );
        assert!(backoff.is_backed_off(t5 + Duration::from_secs(1)));

        // A successful VBlank immediately resets both backoff and attempt count.
        backoff.on_vblank();
        assert_eq!(backoff.retry_at(), None);
        assert!(!backoff.is_backed_off(t5 + Duration::from_secs(1)));
        assert_eq!(
            backoff.on_drm_error(false, t5 + Duration::from_secs(1)),
            DrmErrorDecision::RecoverNow { attempt: 1 }
        );
    }

    #[test]
    fn select_disabled_connector_crtcs_filters_active_leased_and_enabled_connectors() {
        use std::num::NonZeroU32;

        use smithay::output::{PhysicalProperties, Subpixel};

        let make_conn = |id: u32, name: &str, current_crtc: Option<u32>, non_desktop: bool| {
            let handle = drm_connector::Handle::from(NonZeroU32::new(id).unwrap());
            let crtc = current_crtc.map(|c| crtc::Handle::from(NonZeroU32::new(c).unwrap()));
            ScannedConnector {
                handle,
                name: name.to_string(),
                modes: Vec::new(),
                physical_properties: PhysicalProperties {
                    size: (0, 0).into(),
                    subpixel: Subpixel::Unknown,
                    make: "Unknown".into(),
                    model: "Unknown".into(),
                    serial_number: "Unknown".into(),
                },
                current_crtc: crtc,
                possible_crtcs: Vec::new(),
                vrr_capable: false,
                content_type_prop: None,
                non_desktop,
            }
        };

        let mut scanned = HashMap::new();
        // 1. Disabled connector with an unmanaged attached CRTC -> MUST be selected.
        scanned.insert("DP-1".into(), make_conn(1, "DP-1", Some(10), false));
        // 2. Disabled connector with no attached CRTC -> skipped.
        scanned.insert("DP-2".into(), make_conn(2, "DP-2", None, false));
        // 3. Enabled connector with an attached CRTC -> skipped.
        scanned.insert("DP-3".into(), make_conn(3, "DP-3", Some(30), false));
        // 4. Disabled connector that still has an active surface -> skipped.
        scanned.insert("HDMI-A-1".into(), make_conn(4, "HDMI-A-1", Some(40), false));
        // 5. Disabled connector whose CRTC is shared with an active surface -> skipped.
        scanned.insert("HDMI-A-2".into(), make_conn(5, "HDMI-A-2", Some(50), false));
        // 6. Leased connector -> skipped.
        scanned.insert("DP-4".into(), make_conn(6, "DP-4", Some(60), false));
        // 7. Disabled connector whose CRTC is leased -> skipped.
        scanned.insert("DP-5".into(), make_conn(7, "DP-5", Some(70), false));
        // 8. Non-desktop HMD connector -> skipped.
        scanned.insert("DP-6".into(), make_conn(8, "DP-6", Some(80), true));

        let active_connectors =
            HashSet::from([drm_connector::Handle::from(NonZeroU32::new(4).unwrap())]);
        let active_crtcs = HashSet::from([
            crtc::Handle::from(NonZeroU32::new(40).unwrap()),
            crtc::Handle::from(NonZeroU32::new(50).unwrap()),
        ]);
        let leased_connectors =
            HashSet::from([drm_connector::Handle::from(NonZeroU32::new(6).unwrap())]);
        let leased_crtcs = HashSet::from([
            crtc::Handle::from(NonZeroU32::new(60).unwrap()),
            crtc::Handle::from(NonZeroU32::new(70).unwrap()),
        ]);

        let targets = select_disabled_connector_crtcs(
            &scanned,
            &active_connectors,
            &active_crtcs,
            &leased_connectors,
            &leased_crtcs,
            |conn| conn.name != "DP-3",
        );

        assert_eq!(
            targets,
            vec![DisabledConnectorCrtcTarget {
                connector_name: "DP-1".into(),
                connector: drm_connector::Handle::from(NonZeroU32::new(1).unwrap()),
                crtc: crtc::Handle::from(NonZeroU32::new(10).unwrap()),
            }]
        );
    }
}
