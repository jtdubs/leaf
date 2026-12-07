//! DRM/GBM/EGL device management, connector discovery, CRTC allocation,
//! `zwp_linux_dmabuf_v1` feedback tranches, and live multi-output reconciliation.

mod connector;
mod output_mgmt;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::error::Error;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;
use std::{env, mem};

use calloop::{LoopHandle, RegistrationToken};
use leaf_config::{CursorConfig, VrrMode};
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
use smithay::reexports::rustix::fs::OFlags;
use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{DeviceFd, Scale};
use smithay::wayland::dmabuf::DmabufFeedbackBuilder;
use tracing::{debug, error, info, warn};

use crate::backend::output_config::{
    self, ActiveOutputSnapshot, DiscoveredOutput, OutputChange, ResolvedOutput,
};
use crate::backend::udev::UdevLoopEvent;
use crate::backend::udev::surface::{
    DrmOutputSurface, HwCursorPolicy, LeafDrmCompositor, OutputSurfaceRole, VBlankState, VrrPolicy,
};
use crate::handlers::screencopy;
use crate::render::cursor::CursorThemeCache;
use crate::state::LeafState;

pub use self::connector::{ScannedConnector, drm_mode_to_connector_mode};

use self::connector::{
    assign_crtcs_with_reserved, disambiguate_connectors, find_matching_drm_mode, scan_connectors,
    select_free_crtc,
};

/// Preferred scanout color formats in priority order (opaque formats first so primary-plane
/// direct scanout is not blocked by an alpha-bearing swapchain format).
const SUPPORTED_COLOR_FORMATS: &[Fourcc] = &[
    Fourcc::Xrgb8888,
    Fourcc::Xbgr8888,
    Fourcc::Argb8888,
    Fourcc::Abgr8888,
];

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
    pub mirror_redraw_pending: HashSet<(DrmNode, crtc::Handle)>,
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

        // Refresh cached VRR mode unconditionally across all active surfaces (a VRR-only
        // config reload produces no mode/scale/position `OutputChange`).
        for (&node, gpu) in &mut self.devices {
            for (&crtc, surface) in &mut gpu.surfaces {
                let new_vrr = state
                    .config
                    .outputs
                    .iter()
                    .find(|o| o.name == surface.connector_name)
                    .map_or(VrrMode::Off, |o| o.vrr);
                if surface.vrr.mode != new_vrr {
                    surface.vrr.mode = new_vrr;
                    surface.vrr.reset_backoff();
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
                if let Some(ref new_source) = resolved.mirror_of {
                    *source_name = new_source.clone();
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
            mode_source,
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
        let vrr_mode = state
            .config
            .outputs
            .iter()
            .find(|o| o.name == resolved.name)
            .map_or(VrrMode::Off, |o| o.vrr);

        match &role {
            OutputSurfaceRole::Independent { monitor_id } => {
                info!(
                    "enabled output '{}' ({}x{}@{}mHz, scale={}, pos={:?}, crtc={crtc:?}, vrr_capable={vrr_capable}, gamma_size={gamma_size})",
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
            hw_cursor: HwCursorPolicy::new(env::var_os("LEAF_NO_HW_CURSOR").is_some()),
            vrr: VrrPolicy::new(vrr_capable, vrr_mode),
            direct_scanout_active: false,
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
    /// reset compositor state/buffers, re-scan connectors, re-apply active gamma LUTs, and
    /// schedule full redraws.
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
        state.gamma_control_state.mark_active_luts_dirty();
        self.reconcile_gamma(state);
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

    /// Drain `state.redraw_requested` and render any idle CRTC immediately (marking busy
    /// CRTCs `RedrawPending` so their independent vblank triggers the follow-up frame).
    /// Damage on a source monitor automatically propagates redraw requests to all active
    /// mirror CRTCs cloning it.
    pub fn flush_redraws(&mut self, state: &mut LeafState, elapsed: Duration) {
        if !state.redraw_requested.is_empty() {
            self.redraw_scratch.clear();
            self.redraw_scratch.extend(state.redraw_requested.drain());
            for idx in 0..self.redraw_scratch.len() {
                let mid = self.redraw_scratch[idx];

                // Propagate damage from this source monitor to any active mirror CRTCs cloning it.
                if let Some(source_name) = state.outputs.get(&mid).map(|o| o.name()) {
                    for (&m_node, gpu) in &self.devices {
                        for (&m_crtc, surf) in &gpu.surfaces {
                            if surf.mirror_source() == Some(source_name.as_str()) {
                                self.mirror_redraw_pending.insert((m_node, m_crtc));
                            }
                        }
                    }
                }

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
            self.redraw_scratch.clear();
        }

        if !self.mirror_redraw_pending.is_empty() {
            self.mirror_redraw_scratch.clear();
            self.mirror_redraw_scratch
                .extend(self.mirror_redraw_pending.drain());
            for idx in 0..self.mirror_redraw_scratch.len() {
                let (node, crtc) = self.mirror_redraw_scratch[idx];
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
            self.mirror_redraw_scratch.clear();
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
            && let Some(monitor_id) = surface.monitor_id()
        {
            self.damaged_monitors.insert(monitor_id);
        }
    }

    /// Service any queued `zwlr_screencopy_frame_v1` requests using the primary GPU's renderer.
    pub fn process_pending_screencopies(&mut self, state: &mut LeafState, elapsed: Duration) {
        state
            .pending_screencopies
            .retain(|req| req.frame.is_alive());
        if state.pending_screencopies.is_empty() {
            self.damaged_monitors.clear();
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
            let damaged = self.damaged_monitors.contains(&mid);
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
