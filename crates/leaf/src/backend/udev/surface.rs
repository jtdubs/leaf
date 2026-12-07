//! Per-CRTC `DrmCompositor` output surface and independent per-output vblank scheduling.

use std::time::Duration;

use leaf_config::VrrMode;
use leaf_core::{MonitorId, Rect, WorkspaceLayout};
use smithay::backend::SwapBuffersError;
use smithay::backend::allocator::gbm::GbmAllocator;
use smithay::backend::drm::compositor::{DrmCompositor, FrameFlags, PrimaryPlaneElement};
use smithay::backend::drm::exporter::gbm::GbmFramebufferExporter;
use smithay::backend::drm::{DrmDeviceFd, DrmNode};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::multigpu::MultiRenderer;
use smithay::backend::renderer::multigpu::gbm::GbmGlesBackend;
use smithay::desktop::{self, PopupManager};
use smithay::reexports::drm::control::{Mode as DrmMode, connector, crtc};
use smithay::wayland::shell::wlr_layer::Layer as WlrLayer;
use tracing::{debug, error, info, warn};

use crate::backend::output_config::ActiveOutputSnapshot;
use crate::render;
use crate::render::cursor::CursorThemeCache;
use crate::render::geometry::rects_intersect;
use crate::state::{LeafState, ManagedWindow};

/// Concrete `DrmCompositor` type used for every active CRTC surface in the `udev` backend.
pub type LeafDrmCompositor =
    DrmCompositor<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;

/// Snapshot of an output's fullscreen and occlusion state used to gate direct scanout and VRR.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OutputScanoutState {
    pub session_locked: bool,
    pub has_fullscreen_window: bool,
    pub has_above_fullscreen_floating: bool,
    pub has_overlay_layer: bool,
    pub has_override_redirect: bool,
    pub has_fullscreen_popups: bool,
}

impl OutputScanoutState {
    /// Returns `true` iff the output is unlocked and displays a single unoccluded fullscreen
    /// window (no overlay layer surfaces, override-redirect windows, above-fullscreen floating
    /// dialogs, or popups above it).
    #[must_use]
    pub const fn is_unoccluded_fullscreen(self) -> bool {
        !self.session_locked
            && self.has_fullscreen_window
            && !self.has_above_fullscreen_floating
            && !self.has_overlay_layer
            && !self.has_override_redirect
            && !self.has_fullscreen_popups
    }

    /// Inspect live [`LeafState`] for `monitor_id` (fetching cached layout) to determine
    /// fullscreen direct-scanout and VRR (`on-demand`) eligibility.
    #[must_use]
    pub fn from_leaf_state(state: &LeafState, monitor_id: MonitorId) -> Self {
        let layout = (!state.is_session_locked())
            .then(|| state.cached_layout(monitor_id))
            .flatten();
        Self::from_layout(state, monitor_id, layout.as_deref())
    }

    /// Inspect live [`LeafState`] and a precomputed [`WorkspaceLayout`] for `monitor_id` to
    /// determine fullscreen direct-scanout and VRR (`on-demand`) eligibility.
    #[must_use]
    pub fn from_layout(
        state: &LeafState,
        monitor_id: MonitorId,
        layout: Option<&WorkspaceLayout>,
    ) -> Self {
        if state.is_session_locked() {
            return Self {
                session_locked: true,
                ..Self::default()
            };
        }

        let Some(monitor) = state.core.monitors.get(monitor_id) else {
            return Self::default();
        };
        let Some(output) = state.outputs.get(&monitor_id) else {
            return Self::default();
        };
        let Some(layout) = layout else {
            return Self::default();
        };
        let Some((fs_wid, _)) = layout.fullscreen else {
            return Self::default();
        };

        let has_above_fullscreen_floating = layout.floating.iter().any(|f| f.above_fullscreen);
        let has_overlay_layer = desktop::layer_map_for_output(output)
            .layers_on(WlrLayer::Overlay)
            .next()
            .is_some();

        let monitor_rect = monitor.geometry;
        let has_override_redirect = state.override_redirect_windows.iter().any(|x11| {
            if !x11.alive() || !x11.is_mapped() || x11.wl_surface().is_none() {
                return false;
            }
            let geo = x11.geometry();
            let r = Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h);
            rects_intersect(r, monitor_rect)
        });

        let has_fullscreen_popups = state.has_active_popups()
            && state
                .mapped_windows
                .get(&fs_wid)
                .and_then(ManagedWindow::toplevel)
                .is_some_and(|toplevel| {
                    PopupManager::popups_for_surface(toplevel.wl_surface())
                        .next()
                        .is_some()
                });

        Self {
            session_locked: false,
            has_fullscreen_window: true,
            has_above_fullscreen_floating,
            has_overlay_layer,
            has_override_redirect,
            has_fullscreen_popups,
        }
    }
}

/// Compute whether DRM Variable Refresh Rate (VRR) should be enabled for the next frame.
#[must_use]
pub const fn desired_vrr_enabled(
    mode: VrrMode,
    vrr_capable: bool,
    scanout: OutputScanoutState,
) -> bool {
    if !vrr_capable {
        return false;
    }
    match mode {
        VrrMode::Off => false,
        VrrMode::On => true,
        VrrMode::OnDemand => scanout.is_unoccluded_fullscreen(),
    }
}

/// Build [`FrameFlags`] for `DrmCompositor::render_frame`, enabling
/// `ALLOW_PRIMARY_PLANE_SCANOUT` only when `allow_primary_scanout` is `true` and
/// `ALLOW_CURSOR_PLANE_SCANOUT` only when `use_hardware_cursor` is `true`.
#[must_use]
pub fn compute_frame_flags(use_hardware_cursor: bool, allow_primary_scanout: bool) -> FrameFlags {
    let mut flags = FrameFlags::empty();
    if use_hardware_cursor {
        flags |= FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT;
    }
    if allow_primary_scanout {
        flags |= FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT;
    }
    flags
}

/// Per-output page-flip / vblank scheduling state machine.
///
/// Each active CRTC owns an independent [`VBlankState`] so a 60 Hz output never throttles
/// a 120 Hz / 144 Hz output.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum VBlankState {
    /// No page-flip is in flight; the CRTC can render and submit immediately.
    #[default]
    Idle,
    /// A page-flip is in flight awaiting `DrmEvent::VBlank` for this CRTC.
    WaitingForVBlank,
    /// A page-flip is in flight and another redraw was requested while waiting.
    RedrawPending,
}

impl VBlankState {
    /// Request a redraw on this CRTC.
    ///
    /// Returns `true` if the CRTC is `Idle` and should render immediately, or `false` if a
    /// page-flip is already in flight (recording `RedrawPending` so the next vblank triggers
    /// the follow-up render).
    pub fn request_redraw(&mut self) -> bool {
        match self {
            Self::Idle => true,
            Self::WaitingForVBlank => {
                *self = Self::RedrawPending;
                false
            }
            Self::RedrawPending => false,
        }
    }

    /// Record that a DRM page-flip has been queued for this CRTC.
    pub fn on_frame_queued(&mut self) {
        *self = Self::WaitingForVBlank;
    }

    /// Record receipt of `DrmEvent::VBlank` for this CRTC.
    ///
    /// Transitions back to `Idle` and returns `true` if a redraw was queued while waiting
    /// (`RedrawPending`), signalling that the caller should immediately render the next frame.
    pub fn on_vblank(&mut self) -> bool {
        let needs_redraw = matches!(self, Self::RedrawPending);
        *self = Self::Idle;
        needs_redraw
    }

    /// Reset vblank state to `Idle` (e.g. on session pause/resume or mode change).
    pub fn reset(&mut self) {
        *self = Self::Idle;
    }
}

/// Active per-CRTC scanout surface and scheduling metadata.
pub struct DrmOutputSurface {
    pub connector: connector::Handle,
    pub connector_name: String,
    pub crtc: crtc::Handle,
    pub monitor_id: MonitorId,
    pub device_node: DrmNode,
    pub render_node: DrmNode,
    pub compositor: LeafDrmCompositor,
    pub vblank_state: VBlankState,
    pub snapshot: ActiveOutputSnapshot,
    pub drm_mode: DrmMode,
    /// Attempt DRM hardware cursor plane scanout (`ALLOW_CURSOR_PLANE_SCANOUT`); automatically
    /// falls back to composited software cursor rendering if cursor plane presentation fails
    /// while software compositing succeeds, and re-enables on VT activate / mode changes.
    pub use_hardware_cursor: bool,
    /// Whether the DRM connector advertises VRR (`vrr_capable`).
    pub vrr_capable: bool,
    /// Cached configured [`VrrMode`] for this output (refreshed on output reconciliation).
    pub vrr_mode: VrrMode,
    /// Whether the most recently rendered frame used primary-plane direct scanout.
    pub direct_scanout_active: bool,
    /// Current DPMS power state (`true` = On, `false` = Off via `zwlr_output_power_management_v1`).
    pub dpms_on: bool,
}

impl DrmOutputSurface {
    /// Render `LeafRenderElement`s (including topmost `Kind::Cursor` elements) for
    /// `self.monitor_id` and queue a DRM page-flip if the frame produced damage.
    ///
    /// Returns `true` when the frame produced non-empty output damage.
    pub fn render_and_queue(
        &mut self,
        renderer: &mut MultiRenderer<
            '_,
            '_,
            GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
            GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
        >,
        state: &mut LeafState,
        cursor_cache: &mut CursorThemeCache,
        elapsed: Duration,
    ) -> bool {
        let layout = (!state.is_session_locked())
            .then(|| state.cached_layout(self.monitor_id))
            .flatten();

        let scanout_state =
            OutputScanoutState::from_layout(state, self.monitor_id, layout.as_deref());
        let vrr_mode = self.vrr_mode;
        let want_vrr = desired_vrr_enabled(vrr_mode, self.vrr_capable, scanout_state);
        if want_vrr != self.compositor.vrr_enabled() {
            match self.compositor.use_vrr(want_vrr) {
                Ok(()) => {
                    info!(
                        output = %self.connector_name,
                        enabled = want_vrr,
                        ?vrr_mode,
                        "updated DRM VRR state"
                    );
                }
                Err(err) => {
                    warn!(
                        output = %self.connector_name,
                        enabled = want_vrr,
                        "DrmCompositor::use_vrr failed: {err}; disabling VRR until next mode change"
                    );
                    if want_vrr {
                        self.vrr_capable = false;
                    }
                }
            }
        }

        let elements = render::assemble_output_elements_with_cursor(
            renderer,
            state,
            self.monitor_id,
            layout.as_deref(),
            cursor_cache,
        );
        let clear_color = render::background_clear_color(&state.config.general);
        let allow_primary_scanout = scanout_state.is_unoccluded_fullscreen();
        let frame_flags = compute_frame_flags(self.use_hardware_cursor, allow_primary_scanout);

        let render_result = match self.compositor.render_frame(
            renderer,
            &elements,
            clear_color,
            frame_flags,
        ) {
            Ok(res) => res,
            Err(err) if allow_primary_scanout => {
                debug!(
                    output = %self.connector_name,
                    "DrmCompositor::render_frame with primary-plane direct scanout failed ({err}); \
                     falling back to GL compositing"
                );
                let gl_flags = compute_frame_flags(self.use_hardware_cursor, false);
                match self
                    .compositor
                    .render_frame(renderer, &elements, clear_color, gl_flags)
                {
                    Ok(res) => res,
                    Err(gl_err) if self.use_hardware_cursor => {
                        match self.compositor.render_frame(
                            renderer,
                            &elements,
                            clear_color,
                            FrameFlags::empty(),
                        ) {
                            Ok(res) => {
                                // Only disable HW cursor if SW compositing actually succeeded
                                // (avoiding latching on transient EBUSY / VT-switch failures).
                                warn!(
                                    output = %self.connector_name,
                                    "DrmCompositor::render_frame with hardware cursor plane failed ({gl_err}); \
                                     falling back to software cursor compositing until next VT activate/mode change"
                                );
                                self.use_hardware_cursor = false;
                                res
                            }
                            Err(sw_err) => {
                                warn!(
                                    output = %self.connector_name,
                                    "DrmCompositor::render_frame failed after software cursor fallback: {sw_err}"
                                );
                                return false;
                            }
                        }
                    }
                    Err(gl_err) => {
                        warn!(
                            output = %self.connector_name,
                            "DrmCompositor::render_frame failed after GL compositing fallback: {gl_err}"
                        );
                        return false;
                    }
                }
            }
            Err(err) if self.use_hardware_cursor => {
                match self.compositor.render_frame(
                    renderer,
                    &elements,
                    clear_color,
                    FrameFlags::empty(),
                ) {
                    Ok(res) => {
                        warn!(
                            output = %self.connector_name,
                            "DrmCompositor::render_frame with hardware cursor plane failed ({err}); \
                             falling back to software cursor compositing until next VT activate/mode change"
                        );
                        self.use_hardware_cursor = false;
                        res
                    }
                    Err(sw_err) => {
                        warn!(
                            output = %self.connector_name,
                            "DrmCompositor::render_frame failed after software cursor fallback: {sw_err}"
                        );
                        return false;
                    }
                }
            }
            Err(err) => {
                warn!(
                    output = %self.connector_name,
                    "DrmCompositor::render_frame failed: {err}"
                );
                return false;
            }
        };

        if render_result.is_empty {
            // No damage to scan out, but deliver pending frame callbacks so clients don't stall.
            render::send_output_frame_callbacks(state, self.monitor_id, layout.as_deref(), elapsed);
            state.flush_x11_coalesced_configures();
            return false;
        }

        let scanned_out = matches!(
            render_result.primary_element,
            PrimaryPlaneElement::Element(_)
        );
        if scanned_out != self.direct_scanout_active {
            self.direct_scanout_active = scanned_out;
            info!(
                output = %self.connector_name,
                active = scanned_out,
                "fullscreen primary-plane direct scanout state changed"
            );
        }

        // Rely on kernel dma-buf implicit/explicit sync in `DrmCompositor::queue_frame()` rather
        // than blocking the main compositor thread on GPU fence completion.
        match self.compositor.queue_frame(()) {
            Ok(()) => {
                self.vblank_state.on_frame_queued();
                render::send_output_frame_callbacks(
                    state,
                    self.monitor_id,
                    layout.as_deref(),
                    elapsed,
                );
                state.flush_x11_coalesced_configures();
                true
            }
            Err(err) => {
                let swap_err = SwapBuffersError::from(err);
                match swap_err {
                    SwapBuffersError::TemporaryFailure(inner) => {
                        debug!(
                            output = %self.connector_name,
                            "temporary queue_frame failure (e.g. VT switch / EBUSY): {inner}"
                        );
                        state.redraw_requested.insert(self.monitor_id);
                    }
                    SwapBuffersError::ContextLost(inner) => {
                        error!(
                            output = %self.connector_name,
                            "DRM/EGL context lost during queue_frame: {inner}"
                        );
                        if let Err(reset_err) = self.compositor.reset_state() {
                            warn!(
                                output = %self.connector_name,
                                "DrmCompositor::reset_state after ContextLost failed: {reset_err}"
                            );
                        }
                        self.compositor.reset_buffers();
                        self.vblank_state.reset();
                        state.redraw_requested.insert(self.monitor_id);
                    }
                    SwapBuffersError::AlreadySwapped => {
                        debug!(output = %self.connector_name, "frame already swapped");
                    }
                }
                false
            }
        }
    }

    /// Mark the in-flight page-flip as submitted on `DrmEvent::VBlank` and return whether
    /// another frame should be rendered immediately.
    pub fn on_vblank(&mut self) -> bool {
        if let Err(err) = self.compositor.frame_submitted() {
            warn!(
                output = %self.connector_name,
                "DrmCompositor::frame_submitted failed: {err}"
            );
        }
        self.vblank_state.on_vblank()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vblank_state_machine_transitions() {
        let mut vb = VBlankState::default();
        assert_eq!(vb, VBlankState::Idle);

        // First redraw on an idle CRTC renders immediately.
        assert!(vb.request_redraw());
        vb.on_frame_queued();
        assert_eq!(vb, VBlankState::WaitingForVBlank);

        // Redraw requested while waiting marks RedrawPending without rendering immediately.
        assert!(!vb.request_redraw());
        assert_eq!(vb, VBlankState::RedrawPending);

        // Repeated redraw requests coalesce cleanly.
        assert!(!vb.request_redraw());
        assert_eq!(vb, VBlankState::RedrawPending);

        // VBlank while RedrawPending transitions to Idle and instructs caller to render again.
        assert!(vb.on_vblank());
        assert_eq!(vb, VBlankState::Idle);

        // Second frame queued, no further redraws requested -> VBlank returns false.
        vb.on_frame_queued();
        assert_eq!(vb, VBlankState::WaitingForVBlank);
        assert!(!vb.on_vblank());
        assert_eq!(vb, VBlankState::Idle);

        // Reset from RedrawPending returns to Idle.
        vb.on_frame_queued();
        let _ = vb.request_redraw();
        vb.reset();
        assert_eq!(vb, VBlankState::Idle);
    }

    #[test]
    fn direct_scanout_and_vrr_on_demand_eligibility_predicates() {
        let unoccluded_fs = OutputScanoutState {
            has_fullscreen_window: true,
            ..OutputScanoutState::default()
        };
        assert!(unoccluded_fs.is_unoccluded_fullscreen());

        // Session lock always disables direct scanout and VRR on-demand.
        let locked = OutputScanoutState {
            session_locked: true,
            ..unoccluded_fs
        };
        assert!(!locked.is_unoccluded_fullscreen());
        assert!(!desired_vrr_enabled(VrrMode::OnDemand, true, locked));

        // Any occlusion (overlay layer, popup, above-fullscreen floating, override-redirect)
        // disables direct scanout and VRR on-demand.
        for occluded in [
            OutputScanoutState {
                has_above_fullscreen_floating: true,
                ..unoccluded_fs
            },
            OutputScanoutState {
                has_overlay_layer: true,
                ..unoccluded_fs
            },
            OutputScanoutState {
                has_override_redirect: true,
                ..unoccluded_fs
            },
            OutputScanoutState {
                has_fullscreen_popups: true,
                ..unoccluded_fs
            },
            OutputScanoutState::default(),
        ] {
            assert!(!occluded.is_unoccluded_fullscreen());
            assert!(!desired_vrr_enabled(VrrMode::OnDemand, true, occluded));
        }

        // VRR policy matrix.
        assert!(!desired_vrr_enabled(VrrMode::Off, true, unoccluded_fs));
        assert!(desired_vrr_enabled(
            VrrMode::On,
            true,
            OutputScanoutState::default()
        ));
        assert!(!desired_vrr_enabled(VrrMode::On, false, unoccluded_fs));
        assert!(desired_vrr_enabled(VrrMode::OnDemand, true, unoccluded_fs));
        assert!(!desired_vrr_enabled(
            VrrMode::OnDemand,
            false,
            unoccluded_fs
        ));

        // FrameFlags gating.
        let fs_hw = compute_frame_flags(true, true);
        assert!(fs_hw.contains(FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT));
        assert!(fs_hw.contains(FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT));

        let desktop_hw = compute_frame_flags(true, false);
        assert!(!desktop_hw.contains(FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT));
        assert!(desktop_hw.contains(FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT));

        let sw_only = compute_frame_flags(false, false);
        assert!(sw_only.is_empty());
    }
}
