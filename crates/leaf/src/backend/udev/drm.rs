//! DRM/GBM/EGL device management, connector discovery, CRTC allocation,
//! `zwp_linux_dmabuf_v1` feedback tranches, and live multi-output reconciliation.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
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
use smithay::backend::drm::{DrmDevice, DrmDeviceFd, DrmEvent, DrmNode, VrrSupport};
use smithay::backend::egl::{EGLDevice, EGLDisplay};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::multigpu::GpuManager;
use smithay::backend::renderer::multigpu::gbm::GbmGlesBackend;
use smithay::backend::renderer::{ImportDma, ImportEgl};
use smithay::backend::session::Session;
use smithay::backend::session::libseat::LibSeatSession;
use smithay::output::{PhysicalProperties, Subpixel};
use smithay::reexports::drm::control::{
    Device as ControlDevice, Mode as DrmMode, ModeFlags, ModeTypeFlags, connector, crtc,
};
use smithay::reexports::rustix::fs::OFlags;
use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{DeviceFd, Transform};
use smithay::wayland::dmabuf::DmabufFeedbackBuilder;
use tracing::{debug, error, info, warn};

use crate::backend::output_config::{
    self, ActiveOutputSnapshot, ConnectorMode, DiscoveredOutput, OutputChange, ResolvedOutput,
    RuntimeOutputOverride,
};
use crate::backend::udev::UdevLoopEvent;
use crate::backend::udev::surface::{DrmOutputSurface, LeafDrmCompositor, VBlankState};
use crate::handlers::output_management::{self, OutputHeadState, PendingOutputConfig};
use crate::handlers::screencopy;
use crate::render::cursor::CursorThemeCache;
use crate::state::LeafState;

/// Preferred scanout color formats in priority order.
const SUPPORTED_COLOR_FORMATS: &[Fourcc] = &[
    Fourcc::Argb8888,
    Fourcc::Xrgb8888,
    Fourcc::Abgr8888,
    Fourcc::Xbgr8888,
];

/// Metadata for a physically connected DRM connector discovered during a scan.
#[derive(Debug, Clone)]
pub struct ScannedConnector {
    pub handle: connector::Handle,
    pub name: String,
    pub modes: Vec<(ConnectorMode, DrmMode)>,
    pub physical_properties: PhysicalProperties,
    pub current_crtc: Option<crtc::Handle>,
    pub possible_crtcs: Vec<crtc::Handle>,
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
        let notifier_token = loop_handle.insert_source(notifier, move |event, _metadata, _| {
            queue_clone
                .borrow_mut()
                .push_back(UdevLoopEvent::Drm { node, event });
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
        info!(
            "opened DRM device {node} (render_node={render_node:?}, connected_outputs={})",
            scanned_connectors.len()
        );

        let syncobj_fd = drm.device_fd().clone();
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
        };
        self.devices.insert(node, gpu);

        if let Some(rn) = render_node
            && (node == self.primary_gpu || self.primary_render_node.is_none())
        {
            self.primary_render_node = Some(rn);
        }

        // Advertise `wp_linux_drm_syncobj_manager_v1` (explicit sync) when supported by the
        // primary DRM device.
        if node == self.primary_gpu || state.drm_syncobj_state.is_none() {
            state.init_drm_syncobj_global(syncobj_fd);
        }

        // Initialize `zwp_linux_dmabuf_v1` feedback once a render-capable GPU is available.
        if !self.dmabuf_initialized {
            let preferred_render_node = render_node
                .or(self.primary_render_node)
                .unwrap_or(self.primary_gpu);
            if self.init_dmabuf_feedback(node, preferred_render_node, state) {
                self.dmabuf_initialized = true;
            }
        }

        self.reconcile_outputs(state);
        Ok(())
    }

    /// Advertise `zwp_linux_dmabuf_v1` with scanout + render tranches for the primary GPU
    /// and bind `wl_display` for EGL hardware-accelerated clients.
    fn init_dmabuf_feedback(
        &mut self,
        drm_node: DrmNode,
        render_node: DrmNode,
        state: &mut LeafState,
    ) -> bool {
        let Ok(mut renderer) = self.gpus.single_renderer(&render_node) else {
            return false;
        };

        match renderer.bind_wl_display(&state.display_handle) {
            Ok(()) => info!("bound EGL wl_display for hardware-accelerated clients"),
            Err(err) => debug!("EGL wl_display binding unavailable (non-fatal): {err}"),
        }

        let render_formats = renderer.dmabuf_formats();

        // Restrict the scanout preference tranche to formats that the EGL renderer can also
        // sample, ensuring a safe composited fallback if direct scanout is rejected.
        let scanout_formats: Option<FormatSet> = self.devices.get(&drm_node).and_then(|gpu| {
            let crtc = gpu.drm.crtcs().first().copied()?;
            let planes = gpu.drm.planes(&crtc).ok()?;
            let primary = planes.primary.first()?;
            let intersected: FormatSet = primary
                .formats
                .intersection(&render_formats)
                .copied()
                .collect();
            intersected.iter().next().is_some().then_some(intersected)
        });

        // Anchor both `main_device` and the scanout preference tranche on `render_node.dev_id()`
        // (same physical GPU). Advertising the primary `cardN` dev_t in a tranche while
        // `main_device` is `renderDN` triggers a `wl_array_release` double-free bug in NVIDIA's
        // `libnvidia-egl-wayland2.so.1` when it discards non-matching target_device tranches.
        let mut builder = DmabufFeedbackBuilder::new(render_node.dev_id(), render_formats);
        if let Some(scanout) = scanout_formats {
            builder = builder.add_preference_tranche(
                render_node.dev_id(),
                TrancheFlags::Scanout,
                scanout,
                4u32..=6,
            );
        }

        match builder.build() {
            Ok(feedback) => {
                state.init_dmabuf_global_with_feedback(&feedback);
                info!("advertised zwp_linux_dmabuf_v1 with DmabufFeedback (render={render_node})");
                true
            }
            Err(err) => {
                warn!("failed to build DmabufFeedback: {err}; falling back to v3 dmabuf global");
                let formats = renderer.dmabuf_formats();
                state.init_dmabuf_global(formats);
                true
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

    /// Handle `UdevEvent::Removed` for `node`: tear down its surfaces and detach outputs.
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

        for (_, mut surface) in gpu.surfaces.drain() {
            let _ = surface.compositor.clear();
            self.monitor_to_crtc.remove(&surface.monitor_id);
            state.remove_output(surface.monitor_id);
        }

        if let Some(rn) = gpu.render_node {
            self.gpus.as_mut().remove_node(&rn);
        }

        // Re-elect `primary_gpu` and `primary_render_node` if the removed device owned either.
        if self.primary_gpu == node
            && let Some((&next_node, _)) = self
                .devices
                .iter()
                .find(|(_, other)| other.render_node.is_some())
                .or_else(|| self.devices.iter().next())
        {
            self.primary_gpu = next_node;
            info!("re-elected primary GPU node after {node} removal: {next_node}");
        }
        if gpu.render_node.is_some() && gpu.render_node == self.primary_render_node {
            self.primary_render_node = self
                .devices
                .get(&self.primary_gpu)
                .and_then(|other| other.render_node)
                .or_else(|| self.devices.values().find_map(|other| other.render_node));
            info!(
                "re-elected primary render node after GPU {node} removal: {:?}",
                self.primary_render_node
            );
        }

        self.reconcile_outputs(state);
    }

    /// Reconcile all discovered connectors across all GPUs against `state.config.outputs`,
    /// `state.wlr_output_overrides`, and `state.output_enabled_overrides` (invoked on startup,
    /// hotplug, lid switch, and `leafctl reload`).
    pub fn reconcile_outputs(&mut self, state: &mut LeafState) {
        self.reconcile_outputs_inner(state);
        self.sync_output_management_heads(state);
    }

    fn reconcile_outputs_inner(&mut self, state: &mut LeafState) {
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
                active.insert(surface.connector_name.clone(), surface.snapshot);
            }
        }

        let changes = output_config::diff_outputs(
            &discovered,
            &active,
            &state.config.outputs,
            &state.output_enabled_overrides,
            &state.wlr_output_overrides,
        );

        if !changes.is_empty() {
            // Phase 1: Disable outputs first so freed CRTCs are available for newly enabled outputs.
            for change in &changes {
                if let OutputChange::Disable { name } = change {
                    self.disable_output_by_name(name, state);
                }
            }

            // Phase 2: Update existing active outputs (mode, scale, transform, position).
            for change in &changes {
                if let OutputChange::Update(resolved) = change {
                    self.update_active_output(resolved, state);
                }
            }

            // Phase 3: Enable newly connected or re-enabled outputs using an explicit backtracking
            // CRTC assignment plan per GPU so greedy ordering never rejects a valid topology.
            let mut planned_crtcs: HashMap<String, crtc::Handle> = HashMap::new();
            let mut enables_per_gpu: HashMap<DrmNode, Vec<String>> = HashMap::new();
            for change in &changes {
                if let OutputChange::Enable(resolved) = change
                    && let Some(&owner_node) = connector_owner.get(&resolved.name)
                {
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

            for change in &changes {
                if let OutputChange::Enable(resolved) = change
                    && let Some(&owner_node) = connector_owner.get(&resolved.name)
                {
                    let planned = planned_crtcs.get(&resolved.name).copied();
                    self.enable_output(owner_node, resolved, planned, state);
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
            self.monitor_to_crtc.remove(&surface.monitor_id);
            state.remove_output(surface.monitor_id);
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
                    surface.use_hardware_cursor = env::var_os("LEAF_NO_HW_CURSOR").is_none();
                    surface.vrr_capable =
                        query_vrr_capable(&surface.compositor, surface.connector, &resolved.name);
                    applied_mode = resolved.mode;
                }
            }
        }

        let monitor_id = surface.monitor_id;
        surface.snapshot = ActiveOutputSnapshot {
            mode: applied_mode,
            scale: resolved.scale,
            transform: resolved.transform,
            position: resolved.position,
        };

        state.update_output_geometry(
            monitor_id,
            (applied_mode.width, applied_mode.height),
            applied_mode.refresh_mhz,
            resolved.scale,
            resolved.position,
            resolved.transform,
        );
        state.redraw_requested.insert(monitor_id);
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

        let render_node = gpu
            .render_node
            .or(self.primary_render_node)
            .unwrap_or(self.primary_gpu);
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

        let compositor = match DrmCompositor::new(
            output,
            drm_surface,
            None,
            gpu.allocator.clone(),
            gpu.exporter.clone(),
            SUPPORTED_COLOR_FORMATS.iter().copied(),
            render_formats,
            gpu.drm.cursor_size(),
            Some(gpu.gbm.clone()),
        ) {
            Ok(c) => c,
            Err(err) => {
                error!(
                    "DrmCompositor::new failed for '{}': {err}; rolling back output",
                    resolved.name
                );
                state.remove_output(monitor_id);
                return;
            }
        };

        let vrr_capable = query_vrr_capable(&compositor, conn.handle, &resolved.name);

        info!(
            "enabled output '{}' ({}x{}@{}mHz, scale={}, pos={:?}, crtc={crtc:?}, vrr_capable={vrr_capable})",
            resolved.name,
            resolved.mode.width,
            resolved.mode.height,
            resolved.mode.refresh_mhz,
            resolved.scale,
            resolved.position
        );

        let surface = DrmOutputSurface {
            connector: conn.handle,
            connector_name: resolved.name.clone(),
            crtc,
            monitor_id,
            device_node: node,
            render_node,
            compositor,
            vblank_state: VBlankState::Idle,
            snapshot: ActiveOutputSnapshot {
                mode: resolved.mode,
                scale: resolved.scale,
                transform: resolved.transform,
                position: resolved.position,
            },
            drm_mode,
            use_hardware_cursor: env::var_os("LEAF_NO_HW_CURSOR").is_none(),
            vrr_capable,
            direct_scanout_active: false,
            dpms_on: true,
        };

        gpu.surfaces.insert(crtc, surface);
        self.monitor_to_crtc.insert(monitor_id, (node, crtc));
        state.redraw_requested.insert(monitor_id);
    }

    /// Build the complete `zwlr_output_manager_v1` head table from all connected DRM connectors
    /// (both enabled and disabled) and broadcast incremental updates + `done` to clients.
    pub fn sync_output_management_heads(&self, state: &mut LeafState) {
        let mut active_by_name: HashMap<&str, ActiveOutputSnapshot> = HashMap::new();
        for gpu in self.devices.values() {
            for surface in gpu.surfaces.values() {
                active_by_name.insert(surface.connector_name.as_str(), surface.snapshot);
            }
        }

        let mut heads = BTreeMap::new();
        for gpu in self.devices.values() {
            for (name, conn) in &gpu.scanned_connectors {
                if conn.modes.is_empty() {
                    continue;
                }
                let modes: Vec<ConnectorMode> = conn.modes.iter().map(|(cm, _)| *cm).collect();
                let (enabled, current_mode, position, transform, scale) =
                    if let Some(snap) = active_by_name.get(name.as_str()) {
                        (
                            true,
                            Some(snap.mode),
                            snap.position,
                            snap.transform,
                            snap.scale,
                        )
                    } else {
                        (false, None, (0, 0), Transform::Normal, 1.0)
                    };
                heads.insert(
                    name.clone(),
                    OutputHeadState::from_properties(
                        name.clone(),
                        conn.physical_properties.clone(),
                        modes,
                        enabled,
                        current_mode,
                        position,
                        transform,
                        scale,
                    ),
                );
            }
        }

        output_management::sync_heads(state, heads);
    }

    /// Validate and execute any queued `zwlr_output_configuration_v1` `test` or `apply` requests
    /// atomically against live DRM connectors and CRTCs.
    pub fn process_pending_output_configs(&mut self, state: &mut LeafState) {
        if state.pending_output_configs.is_empty() {
            return;
        }
        let pending = mem::take(&mut state.pending_output_configs);
        for req in pending {
            self.handle_pending_output_config(state, req);
        }
    }

    fn handle_pending_output_config(&mut self, state: &mut LeafState, req: PendingOutputConfig) {
        if req.serial != state.output_management_state.serial() {
            req.config.cancelled();
            return;
        }

        // Validate every enabled head has a matching DRM mode and a feasible CRTC assignment.
        let mut requested_per_gpu: HashMap<DrmNode, Vec<&ScannedConnector>> = HashMap::new();
        for head in &req.heads {
            if !head.enabled {
                continue;
            }
            let Some(target_mode) = head.mode else {
                req.config.failed();
                return;
            };
            let found = self.devices.iter().find_map(|(&node, gpu)| {
                gpu.scanned_connectors
                    .get(&head.name)
                    .map(|conn| (node, conn))
            });
            let Some((node, conn)) = found else {
                req.config.cancelled();
                return;
            };
            if find_matching_drm_mode(&conn.modes, target_mode).is_none() {
                req.config.failed();
                return;
            }
            requested_per_gpu.entry(node).or_default().push(conn);
        }

        for conns in requested_per_gpu.values() {
            if can_assign_crtcs(conns).is_none() {
                warn!("rejecting zwlr_output_configuration_v1: insufficient CRTCs");
                req.config.failed();
                return;
            }
        }

        if !req.is_apply {
            req.config.succeeded();
            return;
        }

        // Snapshot previous overrides so we can roll back atomically if DRM enable fails.
        let prev_wlr_overrides = state.wlr_output_overrides.clone();
        let prev_enabled_overrides = state.output_enabled_overrides.clone();

        for head in &req.heads {
            state.output_enabled_overrides.remove(&head.name);
            state.wlr_output_overrides.insert(
                head.name.clone(),
                RuntimeOutputOverride {
                    enabled: head.enabled,
                    mode: head.mode,
                    scale: head.scale,
                    transform: head.transform,
                    position: head.position,
                },
            );
        }

        self.reconcile_outputs_inner(state);

        // Verify all requested enabled heads are actually active on a CRTC with the requested mode.
        let all_enabled_applied = req.heads.iter().filter(|h| h.enabled).all(|h| {
            self.devices.values().any(|gpu| {
                gpu.surfaces.values().any(|s| {
                    s.connector_name == h.name
                        && h.mode.is_none_or(|m| {
                            s.snapshot.mode.width == m.width
                                && s.snapshot.mode.height == m.height
                                && s.snapshot.mode.refresh_mhz == m.refresh_mhz
                        })
                })
            })
        });

        if all_enabled_applied {
            info!(
                "applied zwlr_output_configuration_v1 ({} head(s))",
                req.heads.len()
            );
            self.sync_output_management_heads(state);
            req.config.succeeded();
        } else {
            warn!(
                "zwlr_output_configuration_v1 apply failed to apply all requested heads/modes; \
                 rolling back"
            );
            state.wlr_output_overrides = prev_wlr_overrides;
            state.output_enabled_overrides = prev_enabled_overrides;
            self.reconcile_outputs_inner(state);
            self.sync_output_management_heads(state);
            req.config.failed();
        }
    }

    /// Reconcile DPMS power modes (`zwlr_output_power_management_v1`) for all active CRTCs.
    ///
    /// Turning an output Off calls `DrmCompositor::clear()` (setting DPMS Off and disabling
    /// planes) and pauses scanout; turning it back On resets compositor state and schedules an
    /// immediate redraw.
    pub fn reconcile_output_power(&mut self, state: &mut LeafState) {
        for gpu in self.devices.values_mut() {
            for surface in gpu.surfaces.values_mut() {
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
                    state.redraw_requested.insert(surface.monitor_id);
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
    /// reset compositor state/buffers, re-scan connectors, and schedule full redraws.
    pub fn activate(&mut self, state: &mut LeafState) {
        let allow_hw_cursor = env::var_os("LEAF_NO_HW_CURSOR").is_none();
        let mut rescanned: Vec<(DrmNode, HashMap<String, ScannedConnector>)> = Vec::new();
        for (&node, gpu) in &mut self.devices {
            if let Err(err) = gpu.drm.activate(false) {
                error!("DrmDevice::activate failed for {node}: {err}");
                continue;
            }
            for surface in gpu.surfaces.values_mut() {
                if let Err(err) = surface.compositor.reset_state() {
                    warn!(
                        "DrmCompositor::reset_state failed on '{}': {err}",
                        surface.connector_name
                    );
                }
                surface.compositor.reset_buffers();
                surface.vblank_state.reset();
                surface.use_hardware_cursor = allow_hw_cursor;
                if surface.dpms_on {
                    state.redraw_requested.insert(surface.monitor_id);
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
        for (&mid, &(node, crtc)) in &self.monitor_to_crtc {
            let dpms_on = self
                .devices
                .get(&node)
                .and_then(|gpu| gpu.surfaces.get(&crtc))
                .is_some_and(|s| s.dpms_on);
            if dpms_on {
                state.redraw_requested.insert(mid);
            }
        }
    }

    /// Validate any queued `zwp_linux_dmabuf_v1` imports against the primary GPU's EGL renderer.
    pub fn process_dmabuf_imports(&mut self, state: &mut LeafState) {
        if state.pending_dmabuf_imports.is_empty() {
            return;
        }
        let pending = mem::take(&mut state.pending_dmabuf_imports);
        let render_node = self.primary_render_node.unwrap_or(self.primary_gpu);
        let Ok(mut renderer) = self.gpus.single_renderer(&render_node) else {
            for (_, notifier) in pending {
                notifier.failed();
            }
            return;
        };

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

    /// Handle a `DrmEvent` for `node` (`VBlank` or `Error`).
    pub fn handle_drm_event(
        &mut self,
        node: DrmNode,
        event: DrmEvent,
        state: &mut LeafState,
        elapsed: Duration,
    ) {
        match event {
            DrmEvent::VBlank(crtc) => {
                let render_target = self
                    .devices
                    .get_mut(&node)
                    .and_then(|gpu| gpu.surfaces.get_mut(&crtc))
                    .and_then(|surface| {
                        let needs_redraw = surface.on_vblank();
                        (needs_redraw && surface.dpms_on).then_some(surface.render_node)
                    });

                if let Some(render_node) = render_target {
                    self.render_crtc(node, crtc, render_node, state, elapsed);
                }
            }
            DrmEvent::Error(err) => {
                error!("DRM device {node} error event: {err}");
            }
        }
    }

    /// Drain `state.redraw_requested` and render any idle CRTC immediately (marking busy
    /// CRTCs `RedrawPending` so their independent vblank triggers the follow-up frame).
    pub fn flush_redraws(&mut self, state: &mut LeafState, elapsed: Duration) {
        if state.redraw_requested.is_empty() {
            return;
        }
        let requested: Vec<MonitorId> = state.redraw_requested.drain().collect();
        for mid in requested {
            let Some(&(node, crtc)) = self.monitor_to_crtc.get(&mid) else {
                continue;
            };
            let render_target = self
                .devices
                .get_mut(&node)
                .and_then(|gpu| gpu.surfaces.get_mut(&crtc))
                .and_then(|surface| {
                    if !surface.dpms_on {
                        return None;
                    }
                    surface
                        .vblank_state
                        .request_redraw()
                        .then_some(surface.render_node)
                });

            if let Some(render_node) = render_target {
                self.render_crtc(node, crtc, render_node, state, elapsed);
            }
        }
    }

    fn render_crtc(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        render_node: DrmNode,
        state: &mut LeafState,
        elapsed: Duration,
    ) {
        let Ok(mut renderer) = self.gpus.single_renderer(&render_node) else {
            warn!("failed to acquire renderer for {render_node}");
            return;
        };
        if let Some(gpu) = self.devices.get_mut(&node)
            && let Some(surface) = gpu.surfaces.get_mut(&crtc)
            && surface.render_and_queue(&mut renderer, state, &mut self.cursor_cache, elapsed)
        {
            self.damaged_monitors.insert(surface.monitor_id);
        }
    }

    /// Service any queued `zwlr_screencopy_frame_v1` requests using the primary GPU's renderer.
    pub fn process_pending_screencopies(&mut self, state: &mut LeafState, elapsed: Duration) {
        let damaged_monitors = std::mem::take(&mut self.damaged_monitors);
        state
            .pending_screencopies
            .retain(|req| req.frame.is_alive());
        if state.pending_screencopies.is_empty() {
            return;
        }
        let monitor_ids: Vec<MonitorId> = state
            .pending_screencopies
            .iter()
            .map(|req| req.monitor_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();

        for mid in monitor_ids {
            let damaged = damaged_monitors.contains(&mid);
            let has_actionable = state
                .pending_screencopies
                .iter()
                .any(|req| req.monitor_id == mid && (!req.with_damage || damaged));
            if !has_actionable {
                continue;
            }

            let render_node = self
                .monitor_to_crtc
                .get(&mid)
                .and_then(|(node, _)| self.devices.get(node))
                .and_then(|gpu| gpu.render_node)
                .or(self.primary_render_node);

            let Some(render_node) = render_node else {
                warn!("no render node available for screencopy; failing queued frames");
                screencopy::fail_pending_screencopies(state, mid);
                continue;
            };
            let Ok(mut renderer) = self.gpus.single_renderer(&render_node) else {
                warn!("failed to acquire renderer for screencopy on {render_node}");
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

/// Compute a valid distinct CRTC assignment for every connector in `conns` via backtracking.
///
/// Returns `Some(plan)` mapping connector name to its assigned `crtc::Handle`, or `None` if no
/// valid assignment exists.
fn can_assign_crtcs(conns: &[&ScannedConnector]) -> Option<HashMap<String, crtc::Handle>> {
    assign_crtcs_with_reserved(conns, &HashSet::new())
}

/// Compute a valid distinct CRTC assignment for `conns` via backtracking while avoiding any CRTCs
/// already occupied in `reserved`. Prefers each connector's `current_crtc` first.
fn assign_crtcs_with_reserved(
    conns: &[&ScannedConnector],
    reserved: &HashSet<crtc::Handle>,
) -> Option<HashMap<String, crtc::Handle>> {
    fn search(
        idx: usize,
        conns: &[&ScannedConnector],
        reserved: &HashSet<crtc::Handle>,
        used: &mut Vec<crtc::Handle>,
    ) -> bool {
        if idx == conns.len() {
            return true;
        }
        let conn = conns[idx];
        // Prefer `current_crtc` first (when present and valid), then remaining `possible_crtcs`.
        if let Some(current) = conn.current_crtc
            && conn.possible_crtcs.contains(&current)
            && !reserved.contains(&current)
            && !used.contains(&current)
        {
            used.push(current);
            if search(idx + 1, conns, reserved, used) {
                return true;
            }
            used.pop();
        }
        for &crtc in &conn.possible_crtcs {
            if Some(crtc) == conn.current_crtc {
                continue;
            }
            if !reserved.contains(&crtc) && !used.contains(&crtc) {
                used.push(crtc);
                if search(idx + 1, conns, reserved, used) {
                    return true;
                }
                used.pop();
            }
        }
        false
    }
    let mut used = Vec::with_capacity(conns.len());
    if search(0, conns, reserved, &mut used) {
        let plan = conns
            .iter()
            .zip(used)
            .map(|(conn, crtc)| (conn.name.clone(), crtc))
            .collect();
        Some(plan)
    } else {
        None
    }
}

/// Disambiguate connector names that collide with connectors already exposed by another GPU,
/// appending `-card{node_minor}` cleanly instead of silently overwriting.
fn disambiguate_connectors(
    node_minor: u32,
    scanned: HashMap<String, ScannedConnector>,
    other_gpu_names: &HashSet<String>,
) -> HashMap<String, ScannedConnector> {
    let mut out = HashMap::with_capacity(scanned.len());
    for (raw_name, mut conn) in scanned {
        let final_name = if other_gpu_names.contains(&raw_name) {
            let disambiguated = format!("{raw_name}-card{node_minor}");
            info!(
                "disambiguating duplicate DRM connector '{raw_name}' on card{node_minor} -> '{disambiguated}'"
            );
            conn.name = disambiguated.clone();
            conn.physical_properties.model = disambiguated.clone();
            disambiguated
        } else {
            raw_name
        };
        out.insert(final_name, conn);
    }
    out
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

/// Scan all connectors on `drm` and return metadata for every physically connected output.
fn scan_connectors(drm: &DrmDevice) -> HashMap<String, ScannedConnector> {
    let mut result = HashMap::new();
    let Ok(res) = drm.resource_handles() else {
        warn!("failed to query DRM resource handles");
        return result;
    };

    for &conn_handle in res.connectors() {
        let Ok(info) = drm.get_connector(conn_handle, true) else {
            continue;
        };
        if info.state() != connector::State::Connected {
            continue;
        }

        let name = format!("{}-{}", info.interface().as_str(), info.interface_id());
        let modes: Vec<(ConnectorMode, DrmMode)> = info
            .modes()
            .iter()
            .copied()
            .map(|m| (drm_mode_to_connector_mode(m), m))
            .collect();

        let current_crtc = info
            .current_encoder()
            .and_then(|enc| drm.get_encoder(enc).ok())
            .and_then(|enc| enc.crtc());

        let mut possible_crtcs: Vec<crtc::Handle> = Vec::new();
        for &enc_handle in info.encoders() {
            if let Ok(enc) = drm.get_encoder(enc_handle) {
                for crtc_handle in res.filter_crtcs(enc.possible_crtcs()) {
                    if !possible_crtcs.contains(&crtc_handle) {
                        possible_crtcs.push(crtc_handle);
                    }
                }
            }
        }

        let (phys_w, phys_h) = info.size().unwrap_or((0, 0));
        let physical_properties = PhysicalProperties {
            size: (phys_w as i32, phys_h as i32).into(),
            subpixel: map_drm_subpixel(info.subpixel()),
            make: "Unknown".into(),
            model: name.clone(),
            serial_number: "Unknown".into(),
        };

        result.insert(
            name.clone(),
            ScannedConnector {
                handle: conn_handle,
                name,
                modes,
                physical_properties,
                current_crtc,
                possible_crtcs,
            },
        );
    }

    result
}

/// Pick a free CRTC for `conn`, preferring the connector's current CRTC if available.
fn select_free_crtc<V>(
    conn: &ScannedConnector,
    active_surfaces: &HashMap<crtc::Handle, V>,
) -> Option<crtc::Handle> {
    if let Some(current) = conn.current_crtc
        && !active_surfaces.contains_key(&current)
    {
        return Some(current);
    }
    conn.possible_crtcs
        .iter()
        .copied()
        .find(|crtc| !active_surfaces.contains_key(crtc))
}

/// Convert a DRM kernel [`DrmMode`] into an [`output_config::ConnectorMode`] with precise
/// millihertz refresh rate calculation.
#[must_use]
pub fn drm_mode_to_connector_mode(mode: DrmMode) -> ConnectorMode {
    let (w, h) = mode.size();
    let refresh_mhz = compute_mode_refresh_mhz(mode);
    let preferred = mode.mode_type().contains(ModeTypeFlags::PREFERRED);
    ConnectorMode {
        width: i32::from(w),
        height: i32::from(h),
        refresh_mhz,
        preferred,
    }
}

/// Calculate precise refresh rate in millihertz from a DRM mode's pixel clock and timings.
fn compute_mode_refresh_mhz(mode: DrmMode) -> i32 {
    compute_mode_refresh_mhz_from_timings(
        mode.clock(),
        mode.hsync().2,
        mode.vsync().2,
        mode.vrefresh(),
        mode.flags(),
    )
}

fn compute_mode_refresh_mhz_from_timings(
    clock_khz: u32,
    htotal: u16,
    vtotal: u16,
    vrefresh: u32,
    flags: ModeFlags,
) -> i32 {
    let htotal = u64::from(htotal);
    let vtotal = u64::from(vtotal);
    let clock_khz = u64::from(clock_khz);
    if htotal == 0 || vtotal == 0 || clock_khz == 0 {
        return (vrefresh as i32).saturating_mul(1000).max(1);
    }

    // clock is in kHz; multiplying by 1_000_000 gives mHz before dividing by htotal * vtotal.
    let mut refresh = (clock_khz * 1_000_000) / (htotal * vtotal);
    if flags.contains(ModeFlags::INTERLACE) {
        refresh *= 2;
    }
    if flags.contains(ModeFlags::DBLSCAN) {
        refresh /= 2;
    }
    (refresh as i32).max(1)
}

/// Find the exact mode payload corresponding to a reconciled [`ConnectorMode`], falling back to
/// the first mode matching width and height if no exact refresh match exists.
fn find_matching_drm_mode<M: Copy>(
    modes: &[(ConnectorMode, M)],
    target: ConnectorMode,
) -> Option<M> {
    modes
        .iter()
        .find(|(cm, _)| {
            cm.width == target.width
                && cm.height == target.height
                && cm.refresh_mhz == target.refresh_mhz
        })
        .or_else(|| {
            modes
                .iter()
                .find(|(cm, _)| cm.width == target.width && cm.height == target.height)
        })
        .map(|(_, drm_mode)| *drm_mode)
}

fn map_drm_subpixel(subpixel: connector::SubPixel) -> Subpixel {
    match subpixel {
        connector::SubPixel::HorizontalRgb => Subpixel::HorizontalRgb,
        connector::SubPixel::HorizontalBgr => Subpixel::HorizontalBgr,
        connector::SubPixel::VerticalRgb => Subpixel::VerticalRgb,
        connector::SubPixel::VerticalBgr => Subpixel::VerticalBgr,
        connector::SubPixel::None => Subpixel::None,
        _ => Subpixel::Unknown,
    }
}

/// Query whether a DRM connector advertises VRR (`vrr_capable`) on `compositor`.
fn query_vrr_capable(
    compositor: &LeafDrmCompositor,
    connector: connector::Handle,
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

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use super::*;

    fn crtc_handle(id: u32) -> crtc::Handle {
        crtc::Handle::from(NonZeroU32::new(id).unwrap())
    }

    fn connector_handle(id: u32) -> connector::Handle {
        connector::Handle::from(NonZeroU32::new(id).unwrap())
    }

    fn make_scanned_connector(
        id: u32,
        name: &str,
        current_crtc: Option<u32>,
        possible_crtcs: &[u32],
    ) -> ScannedConnector {
        ScannedConnector {
            handle: connector_handle(id),
            name: name.to_string(),
            modes: Vec::new(),
            physical_properties: PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Test".into(),
                model: name.to_string(),
                serial_number: "0".into(),
            },
            current_crtc: current_crtc.map(crtc_handle),
            possible_crtcs: possible_crtcs.iter().copied().map(crtc_handle).collect(),
        }
    }

    #[test]
    fn can_assign_crtcs_backtracks_when_greedy_order_conflicts() {
        // Connector A prefers CRTC 1 (and can use 1 or 2).
        // Connector B can ONLY use CRTC 1.
        // Greedy assignment gives CRTC 1 to A and fails B; backtracking gives A=2, B=1.
        let conn_a = make_scanned_connector(1, "DP-1", Some(1), &[1, 2]);
        let conn_b = make_scanned_connector(2, "HDMI-A-1", None, &[1]);

        let plan = can_assign_crtcs(&[&conn_a, &conn_b]).expect("backtracking must succeed");
        assert_eq!(plan.get("DP-1"), Some(&crtc_handle(2)));
        assert_eq!(plan.get("HDMI-A-1"), Some(&crtc_handle(1)));

        // Three connectors sharing only two CRTCs is unsatisfiable.
        let conn_c = make_scanned_connector(3, "DP-2", None, &[1, 2]);
        assert!(can_assign_crtcs(&[&conn_a, &conn_b, &conn_c]).is_none());
    }

    #[test]
    fn assign_crtcs_with_reserved_skips_occupied_crtcs() {
        let conn_a = make_scanned_connector(1, "DP-1", Some(1), &[1, 2]);
        let conn_b = make_scanned_connector(2, "DP-2", None, &[2, 3]);
        let reserved: HashSet<crtc::Handle> = [crtc_handle(1)].into_iter().collect();

        let plan =
            assign_crtcs_with_reserved(&[&conn_a, &conn_b], &reserved).expect("plan must succeed");
        assert_eq!(plan.get("DP-1"), Some(&crtc_handle(2)));
        assert_eq!(plan.get("DP-2"), Some(&crtc_handle(3)));
    }

    #[test]
    fn select_free_crtc_prefers_current_then_falls_back() {
        let conn = make_scanned_connector(1, "DP-1", Some(2), &[1, 2, 3]);

        // Empty active set -> chooses current_crtc (2).
        let mut active: HashMap<crtc::Handle, ()> = HashMap::new();
        assert_eq!(select_free_crtc(&conn, &active), Some(crtc_handle(2)));

        // When current_crtc (2) is busy -> falls back to first free possible_crtc (1).
        active.insert(crtc_handle(2), ());
        assert_eq!(select_free_crtc(&conn, &active), Some(crtc_handle(1)));

        // When all possible_crtcs are busy -> returns None.
        active.insert(crtc_handle(1), ());
        active.insert(crtc_handle(3), ());
        assert_eq!(select_free_crtc(&conn, &active), None);
    }

    #[test]
    fn compute_mode_refresh_mhz_handles_normal_zero_total_interlace_and_dblscan() {
        // Standard 1920x1080@60Hz: clock=148500 kHz, htotal=2200, vtotal=1125 -> 60_000 mHz.
        assert_eq!(
            compute_mode_refresh_mhz_from_timings(148_500, 2200, 1125, 60, ModeFlags::empty()),
            60_000
        );

        // Zero timing totals fall back to vrefresh * 1000.
        assert_eq!(
            compute_mode_refresh_mhz_from_timings(148_500, 0, 1125, 75, ModeFlags::empty()),
            75_000
        );

        // Zero clock also falls back to vrefresh * 1000 (clamped to >= 1).
        assert_eq!(
            compute_mode_refresh_mhz_from_timings(0, 2200, 1125, 0, ModeFlags::empty()),
            1
        );

        // INTERLACE doubles field rate.
        assert_eq!(
            compute_mode_refresh_mhz_from_timings(74_250, 2200, 1125, 60, ModeFlags::INTERLACE),
            60_000
        );

        // DBLSCAN halves refresh rate.
        assert_eq!(
            compute_mode_refresh_mhz_from_timings(148_500, 2200, 1125, 30, ModeFlags::DBLSCAN),
            30_000
        );
    }

    #[test]
    fn find_matching_drm_mode_prefers_exact_refresh_then_resolution_fallback() {
        let cm60 = ConnectorMode {
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            preferred: true,
        };
        let cm120 = ConnectorMode {
            width: 1920,
            height: 1080,
            refresh_mhz: 120_000,
            preferred: false,
        };
        let modes = vec![(cm60, 60u32), (cm120, 120u32)];

        // Exact width+height+refresh match selects 120 Hz.
        let exact = ConnectorMode {
            width: 1920,
            height: 1080,
            refresh_mhz: 120_000,
            preferred: false,
        };
        assert_eq!(find_matching_drm_mode(&modes, exact), Some(120));

        // Non-matching refresh falls back to first mode with matching resolution (60 Hz).
        let fallback = ConnectorMode {
            width: 1920,
            height: 1080,
            refresh_mhz: 144_000,
            preferred: false,
        };
        assert_eq!(find_matching_drm_mode(&modes, fallback), Some(60));

        // Unmatched resolution returns None.
        let missing = ConnectorMode {
            width: 3840,
            height: 2160,
            refresh_mhz: 60_000,
            preferred: false,
        };
        assert_eq!(find_matching_drm_mode(&modes, missing), None);
    }

    #[test]
    fn map_drm_subpixel_maps_all_variants() {
        assert_eq!(
            map_drm_subpixel(connector::SubPixel::HorizontalRgb),
            Subpixel::HorizontalRgb
        );
        assert_eq!(
            map_drm_subpixel(connector::SubPixel::HorizontalBgr),
            Subpixel::HorizontalBgr
        );
        assert_eq!(
            map_drm_subpixel(connector::SubPixel::VerticalRgb),
            Subpixel::VerticalRgb
        );
        assert_eq!(
            map_drm_subpixel(connector::SubPixel::VerticalBgr),
            Subpixel::VerticalBgr
        );
        assert_eq!(map_drm_subpixel(connector::SubPixel::None), Subpixel::None);
        assert_eq!(
            map_drm_subpixel(connector::SubPixel::Unknown),
            Subpixel::Unknown
        );
    }

    #[test]
    fn disambiguate_connectors_suffixes_only_colliding_names() {
        let mut scanned = HashMap::new();
        scanned.insert(
            "DP-1".to_string(),
            make_scanned_connector(1, "DP-1", None, &[1]),
        );
        scanned.insert(
            "HDMI-A-1".to_string(),
            make_scanned_connector(2, "HDMI-A-1", None, &[2]),
        );
        let other_names: HashSet<String> = ["DP-1".to_string()].into_iter().collect();

        let result = disambiguate_connectors(1, scanned, &other_names);
        assert!(result.contains_key("DP-1-card1"));
        assert_eq!(result["DP-1-card1"].name, "DP-1-card1");
        assert!(result.contains_key("HDMI-A-1"));
        assert_eq!(result["HDMI-A-1"].name, "HDMI-A-1");
        assert!(!result.contains_key("DP-1"));
    }
}
