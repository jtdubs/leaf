//! DRM/GBM/EGL device management, connector discovery, CRTC allocation,
//! `zwp_linux_dmabuf_v1` feedback tranches, and live multi-output reconciliation.

mod connector;
mod edid;
pub mod multigpu;
mod output_mgmt;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::error::Error;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;
use std::{env, mem};

use calloop::{LoopHandle, RegistrationToken};
use leaf_config::CursorConfig;
use leaf_core::MonitorId;
use smithay::backend::allocator::Fourcc;
use smithay::backend::allocator::format::FormatSet;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::drm::compositor::DrmCompositor;
use smithay::backend::drm::exporter::gbm::GbmFramebufferExporter;
use smithay::backend::drm::{
    DrmDevice, DrmDeviceFd, DrmEvent, DrmEventMetadata, DrmNode, VrrSupport,
};
use smithay::backend::egl::{EGLDevice, EGLDisplay};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::multigpu::GpuManager;
use smithay::backend::renderer::multigpu::gbm::GbmGlesBackend;
use smithay::backend::renderer::{ImportDma, ImportEgl};
use smithay::backend::session::Session;
use smithay::backend::session::libseat::LibSeatSession;
use smithay::output::OutputModeSource;
use smithay::reexports::drm::control::{Device as ControlDevice, connector as drm_connector, crtc};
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
    DrmOutputSurface, HwCursorPolicy, LeafDrmCompositor, OutputSurfaceRole, RenderQueueOutcome,
    VBlankState, VrrPolicy,
};
use crate::handlers::{export_dmabuf, image_capture, screencopy};
use crate::render::cursor::CursorThemeCache;
use crate::state::{LeafState, SessionLockState};

pub use self::connector::{ConnectorContentTypeProp, ScannedConnector, drm_mode_to_connector_mode};

use self::connector::{
    assign_crtcs_with_reserved, disambiguate_connectors, find_matching_drm_mode, scan_connectors,
    select_free_crtc,
};
use self::multigpu::{
    GpuRenderRoute, build_dmabuf_feedback_spec, dmabuf_import_node_order, elect_primary_gpu,
    prime_linear_fallback_formats, select_gpu_render_route,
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
    pub drm: DrmDevice,
    pub gbm: GbmDevice<DrmDeviceFd>,
    pub allocator: GbmAllocator<DrmDeviceFd>,
    pub exporter: GbmFramebufferExporter<DrmDeviceFd>,
    pub notifier_token: RegistrationToken,
    pub surfaces: HashMap<crtc::Handle, DrmOutputSurface>,
    pub scanned_connectors: HashMap<String, ScannedConnector>,
    /// Per-surface `zwp_linux_dmabuf_v1` feedback tranches for windows displayed on this GPU's
    /// outputs (strictly anchored on `render_node.dev_id()`, never mismatched `cardN` dev IDs).
    pub surface_dmabuf_feedback: Option<DmabufFeedback>,
    /// Whether the kernel DRM driver advertises asynchronous page-flip support
    /// (`DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP` or `DRM_CAP_ASYNC_PAGE_FLIP`).
    pub async_page_flip_capable: bool,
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
    last_session_lock: SessionLockTag,
    redraw_scratch: Vec<MonitorId>,
    mirror_redraw_scratch: Vec<(DrmNode, crtc::Handle)>,
}

impl DrmManager {
    /// Create a new [`DrmManager`] anchored on `primary_gpu`.
    pub fn new(primary_gpu: DrmNode, cursor_config: &CursorConfig) -> Result<Self, Box<dyn Error>> {
        let gpus = GpuManager::new(GbmGlesBackend::default())?;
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
        self.reconcile_outputs(state);
    }

    /// Handle `UdevEvent::Removed` for `node`: tear down its surfaces, detach outputs,
    /// re-elect `primary_gpu`/`primary_render_node` if needed, and refresh dmabuf feedback.
    pub fn remove_device(
        &mut self,
        node: DrmNode,
        loop_handle: &LoopHandle<'static, LeafState>,
        state: &mut LeafState,
    ) {
        let Some(mut gpu) = self.devices.remove(&node) else {
            return;
        };
        info!("removing DRM device {node}");
        loop_handle.remove(gpu.notifier_token);

        for (crtc, mut surface) in gpu.surfaces.drain() {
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
        }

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
            // removed primary GPU's `GbmAllocator`; tear down their surfaces so
            // `reconcile_outputs` rebuilds them cleanly against the newly elected primary GPU.
            let renderless_nodes: Vec<DrmNode> = self
                .devices
                .iter()
                .filter(|(_, other)| other.render_node.is_none())
                .map(|(&n, _)| n)
                .collect();
            for rl_node in renderless_nodes {
                if let Some(rl_gpu) = self.devices.get_mut(&rl_node) {
                    for (crtc, mut surface) in rl_gpu.surfaces.drain() {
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
                if conn.modes.is_empty() {
                    continue;
                }
                connector_owner.insert(name.clone(), node);
                discovered.push(DiscoveredOutput {
                    name: name.clone(),
                    modes: conn.modes.iter().map(|(cm, _)| *cm).collect(),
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
                    let reserved: HashSet<crtc::Handle> = gpu.surfaces.keys().copied().collect();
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
                let output_cfg = state
                    .config
                    .outputs
                    .iter()
                    .find(|o| o.name == surface.connector_name);
                let new_vrr = output_config::resolve_output_vrr(
                    &surface.connector_name,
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
                    surface.hw_cursor.reset();
                    surface.vrr.capable =
                        query_vrr_capable(&surface.compositor, surface.connector, &resolved.name);
                    surface.vrr.reset_backoff();
                    applied_mode = resolved.mode;
                    mode_changed = true;
                }
            }
        }

        surface.snapshot = ActiveOutputSnapshot {
            mode: applied_mode,
            scale: resolved.scale,
            transform: resolved.transform,
            position: resolved.position,
            mirror_of: resolved.mirror_of.clone(),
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

        let Some(crtc) = planned_crtc
            .filter(|c| !gpu.surfaces.contains_key(c))
            .or_else(|| select_free_crtc(&conn, &gpu.surfaces))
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

        let drm_surface = match gpu.drm.create_surface(crtc, drm_mode, &[conn.handle]) {
            Ok(s) => s,
            Err(err) => {
                warn!(
                    "DrmDevice::create_surface failed for '{}' on crtc={crtc:?}: {err}",
                    resolved.name
                );
                return;
            }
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
                conn.physical_properties,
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

        let compositor = match DrmCompositor::new(
            mode_source.clone(),
            drm_surface,
            None,
            compositor_allocator.clone(),
            compositor_exporter.clone(),
            SUPPORTED_COLOR_FORMATS.iter().copied(),
            render_formats.clone(),
            gpu.drm.cursor_size(),
            Some(gpu.gbm.clone()),
        ) {
            Ok(c) => c,
            Err(first_err) if is_renderless_prime => {
                let linear_formats =
                    prime_linear_fallback_formats(SUPPORTED_COLOR_FORMATS, &render_formats);
                warn!(
                    "DrmCompositor::new failed for render-less PRIME output '{}' ({first_err}); \
                     retrying with linear modifier fallback",
                    resolved.name
                );
                let retry_surface = match gpu.drm.create_surface(crtc, drm_mode, &[conn.handle]) {
                    Ok(s) => s,
                    Err(err) => {
                        error!(
                            "DrmDevice::create_surface retry failed for '{}': {err}; rolling back output",
                            resolved.name
                        );
                        if let OutputSurfaceRole::Independent { monitor_id } = role {
                            state.remove_output(monitor_id);
                        }
                        return;
                    }
                };
                match DrmCompositor::new(
                    mode_source,
                    retry_surface,
                    None,
                    compositor_allocator,
                    compositor_exporter,
                    SUPPORTED_COLOR_FORMATS.iter().copied(),
                    linear_formats,
                    gpu.drm.cursor_size(),
                    Some(gpu.gbm.clone()),
                ) {
                    Ok(c) => c,
                    Err(retry_err) => {
                        error!(
                            "DrmCompositor::new linear fallback failed for '{}': {retry_err}; rolling back output",
                            resolved.name
                        );
                        if let OutputSurfaceRole::Independent { monitor_id } = role {
                            state.remove_output(monitor_id);
                        }
                        return;
                    }
                }
            }
            Err(err) => {
                error!(
                    "DrmCompositor::new failed for '{}': {err}; rolling back output",
                    resolved.name
                );
                if let OutputSurfaceRole::Independent { monitor_id } = role {
                    state.remove_output(monitor_id);
                }
                return;
            }
        };

        let gamma_size = match gpu.drm.get_crtc(crtc) {
            Ok(info) => info.gamma_length(),
            Err(err) => {
                warn!(
                    "failed to query CRTC gamma_length for '{}' (crtc={crtc:?}): {err}",
                    resolved.name
                );
                0
            }
        };
        if let OutputSurfaceRole::Independent { monitor_id } = role {
            state.set_output_gamma_size(monitor_id, gamma_size);
        }

        let vrr_capable = query_vrr_capable(&compositor, conn.handle, &resolved.name);
        let output_cfg = state
            .config
            .outputs
            .iter()
            .find(|o| o.name == resolved.name);
        let vrr_mode = output_config::resolve_output_vrr(
            &resolved.name,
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
            snapshot: ActiveOutputSnapshot {
                mode: resolved.mode,
                scale: resolved.scale,
                transform: resolved.transform,
                position: resolved.position,
                mirror_of: resolved.mirror_of.clone(),
            },
            drm_mode,
            mirror_cache: None,
            hw_cursor: HwCursorPolicy::new(env::var_os("LEAF_NO_HW_CURSOR").is_some()),
            vrr: VrrPolicy::new(vrr_capable, vrr_mode),
            allow_tearing,
            async_page_flip_capable,
            tearing_eligible: false,
            direct_scanout_active: false,
            content_type_prop: conn.content_type_prop,
            last_content_type: None,
            dpms_on: true,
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
    /// resets) via `drm::control::Device::set_gamma`.
    ///
    /// If DRM rejects the LUT upload, the active controller (if any) is notified with `failed`.
    pub fn reconcile_gamma(&mut self, state: &mut LeafState) {
        let dirty = state.take_dirty_gamma_monitors();
        for monitor_id in dirty {
            let Some(&(node, crtc)) = self.monitor_to_crtc.get(&monitor_id) else {
                continue;
            };
            let Some(gpu) = self.devices.get(&node) else {
                continue;
            };
            let Some(surface) = gpu.surfaces.get(&crtc) else {
                continue;
            };
            if !surface.dpms_on {
                // Defer hardware upload until DPMS returns On (`reconcile_output_power` re-marks
                // the monitor dirty on DPMS On).
                continue;
            }
            let Some(lut) = state.effective_gamma_lut(monitor_id) else {
                continue;
            };
            match gpu.drm.set_gamma(crtc, &lut.red, &lut.green, &lut.blue) {
                Ok(()) => {
                    debug!(
                        "applied {}-entry gamma LUT to '{}' (crtc={crtc:?})",
                        lut.red.len(),
                        surface.connector_name
                    );
                }
                Err(err) => {
                    warn!(
                        "DRM set_gamma failed on '{}' (crtc={crtc:?}): {err}",
                        surface.connector_name
                    );
                    state.gamma_control_state.notify_apply_failed(monitor_id);
                }
            }
        }
    }

    /// Pause all DRM devices (called on `SessionEvent::PauseSession` during VT switch away).
    pub fn pause(&mut self) {
        for gpu in self.devices.values_mut() {
            gpu.drm.pause();
            for surface in gpu.surfaces.values_mut() {
                surface.vblank_state.reset();
            }
        }
    }

    /// Resume all DRM devices (called on `SessionEvent::ActivateSession` during VT switch back),
    /// reset compositor state/buffers, re-scan connectors, mark active gamma LUTs dirty for
    /// post-redraw upload, and schedule full redraws.
    pub fn activate(&mut self, state: &mut LeafState) {
        let mut rescanned: Vec<(DrmNode, HashMap<String, ScannedConnector>)> = Vec::new();
        for (&node, gpu) in &mut self.devices {
            if let Err(err) = gpu.drm.activate(false) {
                error!("DrmDevice::activate failed for {node}: {err}");
                continue;
            }
            for (&crtc, surface) in &mut gpu.surfaces {
                if let Err(err) = surface.compositor.reset_state() {
                    warn!(
                        "DrmCompositor::reset_state failed on '{}': {err}",
                        surface.connector_name
                    );
                }
                surface.compositor.reset_buffers();
                surface.vblank_state.reset();
                surface.mirror_cache = None;
                surface.hw_cursor.reset();
                surface.vrr.reset_backoff();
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

    /// Handle a `DrmEvent` for `node` (`VBlank` or `Error`).
    pub fn handle_drm_event(
        &mut self,
        node: DrmNode,
        event: DrmEvent,
        metadata: Option<DrmEventMetadata>,
        state: &mut LeafState,
        elapsed: Duration,
    ) {
        match event {
            DrmEvent::VBlank(crtc) => {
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
            DrmEvent::Error(err) => {
                error!("DRM device {node} error event: {err}");
            }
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

        if !state.redraw_requested.is_empty() {
            self.redraw_scratch.clear();
            self.redraw_scratch.extend(state.redraw_requested.drain());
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

                if should_render {
                    self.render_crtc(node, crtc, state, elapsed);
                }
            }
            self.redraw_scratch.clear();
        }

        if !self.mirror_redraw_pending.is_empty() {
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

                if should_render {
                    self.render_crtc(node, crtc, state, elapsed);
                }
            }
            self.mirror_redraw_scratch.clear();
        }
    }

    fn render_crtc(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        state: &mut LeafState,
        elapsed: Duration,
    ) {
        let device_render_node = self.devices.get(&node).and_then(|gpu| gpu.render_node);
        let Some(route) = select_gpu_render_route(self.primary_render_node, device_render_node)
        else {
            warn!("no render-capable GPU available to render CRTC {crtc:?} on {node}");
            return;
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

        let mut renderer = match route {
            GpuRenderRoute::PrimarySingle { render_node } => {
                match self.gpus.single_renderer(&render_node) {
                    Ok(r) => r,
                    Err(err) => {
                        warn!("failed to acquire single renderer for {render_node}: {err}");
                        return;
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
                    return;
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
                    return;
                }
            },
        };

        let mut rendered_source_monitor = None;
        let mut retry_target = None;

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
                        if let Some(monitor_id) = surface.monitor_id() {
                            self.damaged_monitors.insert(monitor_id);
                            rendered_source_monitor = Some(monitor_id);
                        }
                    }
                    RenderQueueOutcome::RetryNeeded => {
                        retry_target = Some(surface.monitor_id());
                    }
                    RenderQueueOutcome::Skipped => {}
                }
            }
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

    /// Return `true` if `monitor_id` is currently backed by an active, DPMS-On scanout CRTC.
    #[must_use]
    pub fn is_monitor_active(&self, monitor_id: MonitorId) -> bool {
        self.monitor_to_crtc
            .get(&monitor_id)
            .and_then(|&(node, crtc)| self.devices.get(&node)?.surfaces.get(&crtc))
            .is_some_and(|s| s.dpms_on)
    }

    /// Return the set of `MonitorId`s currently backed by an active, DPMS-On scanout CRTC.
    ///
    /// DPMS-Off monitors are excluded so the ~60 Hz fallback frame timer continues delivering
    /// frame callbacks to their clients without stalling.
    #[must_use]
    pub fn active_monitor_ids(&self) -> HashSet<MonitorId> {
        self.monitor_to_crtc
            .iter()
            .filter_map(|(&mid, &(node, crtc))| {
                let dpms_on = self
                    .devices
                    .get(&node)
                    .and_then(|gpu| gpu.surfaces.get(&crtc))
                    .is_some_and(|s| s.dpms_on);
                dpms_on.then_some(mid)
            })
            .collect()
    }
}

/// Initialize an EGL display on `gbm` and register its hardware render node in `gpus`.
fn init_egl_render_node(
    gpus: &mut GpuManager<GbmGlesBackend<GlesRenderer, DrmDeviceFd>>,
    gbm: &GbmDevice<DrmDeviceFd>,
    fallback_node: DrmNode,
) -> Result<DrmNode, Box<dyn Error>> {
    // SAFETY: `gbm` is a valid open `GbmDevice` whose lifetime exceeds EGL initialization.
    let display = unsafe { EGLDisplay::new(gbm.clone())? };
    let egl_device = EGLDevice::device_for_display(&display)?;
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
