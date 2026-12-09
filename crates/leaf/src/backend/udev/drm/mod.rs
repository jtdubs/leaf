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
    DrmDevice, DrmDeviceFd, DrmEvent, DrmEventMetadata, DrmNode, VrrSupport,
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
    AtomicCommitFlags, Device as ControlDevice, Mode as DrmMode, connector as drm_connector, crtc,
    property,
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
    DrmOutputSurface, HwCursorPolicy, LeafDrmCompositor, OutputSurfaceRole, OverlayScanoutPolicy,
    RenderQueueOutcome, VBlankState, VBlankThrottle, VrrPolicy, compute_vblank_throttle_delay,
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
                    surface.hw_cursor.reset();
                    surface.overlay_scanout.reset();
                    surface.vrr.capable =
                        query_vrr_capable(&surface.compositor, surface.connector, &resolved.name);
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

        let vrr_capable = query_vrr_capable(&compositor, conn.handle, &resolved.name);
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
                     vrr_capable={vrr_capable}, allow_tearing={allow_tearing}, \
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
            vrr: VrrPolicy::new(vrr_capable, vrr_mode),
            allow_tearing,
            async_page_flip_capable,
            tearing_eligible: false,
            direct_scanout_active: false,
            content_type_prop: conn.content_type_prop,
            last_content_type: None,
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
            }
        }
    }

    /// Resume all DRM devices (called on `SessionEvent::ActivateSession` during VT switch back),
    /// reset compositor state/buffers, reset connector HDR/Colorspace state, re-scan connectors,
    /// mark active gamma LUTs dirty for post-redraw upload, and schedule full redraws.
    pub fn activate(&mut self, state: &mut LeafState) {
        self.gpu_recovery.reset();
        let mut rescanned: Vec<(DrmNode, HashMap<String, ScannedConnector>)> = Vec::new();
        for (&node, gpu) in &mut self.devices {
            if let Err(err) = gpu.drm.activate(false) {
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
                        "re-applying DPMS Off on '{}' after VT activate returned: {err}",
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
        state.drm_session_paused = false;
        if !state.is_session_locked() {
            for (&node, gpu) in &self.devices {
                drm_lease::reconcile_and_resume_node(state, node, &gpu.scanned_connectors);
            }
        }
        // Mark active LUTs dirty so the post-`flush_redraws` pass in `run_udev` uploads them
        // once CRTCs have committed their post-VT-switch modeset.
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
        self.virtual_outputs.resume();
        for mid in state.active_virtual_monitor_ids() {
            state.redraw_requested.insert(mid);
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
                    if let Some(delay) = compute_vblank_throttle_delay(
                        surface.vblank_throttle.last_vblank,
                        elapsed,
                        surface.snapshot.mode.refresh_mhz,
                    ) {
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
                    surface.vblank_throttle.last_vblank = Some(elapsed);
                }

                self.deliver_vblank(node, crtc, metadata, state, elapsed);
            }
            DrmEvent::Error(err) => {
                error!("DRM device {node} error event: {err}");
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
            surface.vblank_throttle.last_vblank = Some(elapsed);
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
            .and_then(|gpu| gpu.surfaces.get_mut(&crtc))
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

    /// Remaining wait duration until an active `ContextLost` backoff deadline expires, or `None`
    /// if no recovery backoff is currently active. Returns `Some(Duration::ZERO)` once the
    /// deadline has elapsed so the caller wakes immediately to retry.
    #[must_use]
    pub fn context_lost_retry_timeout(&self, now: Instant) -> Option<Duration> {
        self.gpu_recovery
            .retry_at()
            .map(|retry_at| retry_at.saturating_duration_since(now))
    }

    /// Drain `state.redraw_requested` and render any idle CRTC immediately (marking busy
    /// CRTCs `RedrawPending` so their independent vblank triggers the follow-up frame).
    /// Mirror CRTCs are only enqueued when their source monitor actually rendered non-empty
    /// damage or when session-lock state transitions.
    pub fn flush_redraws(&mut self, state: &mut LeafState, elapsed: Duration) {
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
            .is_some_and(|retry_at| retry_at > Instant::now())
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
                let should_render = self
                    .devices
                    .get_mut(&node)
                    .and_then(|gpu| gpu.surfaces.get_mut(&crtc))
                    .is_some_and(|surface| {
                        surface.dpms_on && surface.vblank_state.request_redraw()
                    });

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
                let should_render = self
                    .devices
                    .get_mut(&node)
                    .and_then(|gpu| gpu.surfaces.get_mut(&crtc))
                    .is_some_and(|surface| {
                        surface.dpms_on && surface.vblank_state.request_redraw()
                    });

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
            let vrr_capable = query_vrr_capable(&compositor, connector, &connector_name);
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
                gamma_mode,
                snapshot,
                drm_mode,
                mirror_cache: None,
                hw_cursor: HwCursorPolicy::new(env::var_os("LEAF_NO_HW_CURSOR").is_some()),
                overlay_scanout: OverlayScanoutPolicy::new(
                    env::var_os("LEAF_NO_OVERLAY_SCANOUT").is_some(),
                    old_overlay_policy.is_configured(),
                ),
                vrr: VrrPolicy::new(vrr_capable, old_vrr.mode),
                allow_tearing,
                async_page_flip_capable,
                tearing_eligible: false,
                direct_scanout_active: false,
                content_type_prop,
                last_content_type: None,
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

        if !state.pending_screencopies.is_empty() {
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

/// Query whether a DRM connector advertises VRR (`vrr_capable`) on `compositor`.
fn query_vrr_capable(
    compositor: &LeafDrmCompositor,
    connector: drm_connector::Handle,
    output_name: &str,
) -> bool {
    match compositor.vrr_supported(connector) {
        Ok(support @ (VrrSupport::Supported | VrrSupport::RequiresModeset)) => {
            debug!(
                output = %output_name,
                ?support,
                "DRM connector supports Variable Refresh Rate"
            );
            true
        }
        Ok(VrrSupport::NotSupported) => false,
        Err(err) => {
            debug!(
                output = %output_name,
                "vrr_supported query failed (treating as unsupported): {err}"
            );
            false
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
}
