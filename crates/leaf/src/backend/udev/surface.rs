//! Per-CRTC `DrmCompositor` output surface and independent per-output vblank scheduling.

use std::time::Duration;

use leaf_core::MonitorId;
use smithay::backend::SwapBuffersError;
use smithay::backend::allocator::gbm::GbmAllocator;
use smithay::backend::drm::compositor::{DrmCompositor, FrameFlags, PrimaryPlaneElement};
use smithay::backend::drm::exporter::gbm::GbmFramebufferExporter;
use smithay::backend::drm::{DrmDeviceFd, DrmNode};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::multigpu::MultiRenderer;
use smithay::backend::renderer::multigpu::gbm::GbmGlesBackend;
use smithay::reexports::drm::control::{Mode as DrmMode, connector, crtc};
use tracing::{debug, error, warn};

use crate::backend::output_config::ActiveOutputSnapshot;
use crate::render;
use crate::render::cursor::CursorThemeCache;
use crate::state::LeafState;

/// Concrete `DrmCompositor` type used for every active CRTC surface in the `udev` backend.
pub type LeafDrmCompositor =
    DrmCompositor<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;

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
    /// falls back to composited software cursor rendering if cursor plane presentation fails.
    pub use_hardware_cursor: bool,
    /// Current DPMS power state (`true` = On, `false` = Off via `zwlr_output_power_management_v1`).
    pub dpms_on: bool,
}

impl DrmOutputSurface {
    /// Render `LeafRenderElement`s (including topmost `Kind::Cursor` elements) for
    /// `self.monitor_id` and queue a DRM page-flip if the frame produced damage.
    pub fn render_and_queue(
        &mut self,
        renderer: &mut MultiRenderer<
            '_,
            '_,
            GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
            GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
        >,
        state: &LeafState,
        cursor_cache: &mut CursorThemeCache,
        elapsed: Duration,
    ) {
        let elements = render::assemble_output_elements_with_cursor(
            renderer,
            state,
            self.monitor_id,
            cursor_cache,
        );
        let clear_color = render::background_clear_color(&state.config.general);
        let sw_cursor_flags = FrameFlags::DEFAULT & !FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT;
        let frame_flags = if self.use_hardware_cursor {
            FrameFlags::DEFAULT
        } else {
            sw_cursor_flags
        };

        let render_result = match self.compositor.render_frame(
            renderer,
            &elements,
            clear_color,
            frame_flags,
        ) {
            Ok(res) => res,
            Err(err) if self.use_hardware_cursor => {
                warn!(
                    output = %self.connector_name,
                    "DrmCompositor::render_frame with hardware cursor plane failed ({err}); \
                     falling back to software cursor compositing"
                );
                self.use_hardware_cursor = false;
                match self.compositor.render_frame(
                    renderer,
                    &elements,
                    clear_color,
                    sw_cursor_flags,
                ) {
                    Ok(res) => res,
                    Err(sw_err) => {
                        warn!(
                            output = %self.connector_name,
                            "DrmCompositor::render_frame failed after software cursor fallback: {sw_err}"
                        );
                        return;
                    }
                }
            }
            Err(err) => {
                warn!(
                    output = %self.connector_name,
                    "DrmCompositor::render_frame failed: {err}"
                );
                return;
            }
        };

        // Ensure GL rendering completes before KMS scanout and before any client explicit-sync
        // release point is signaled when previous frame buffer references are dropped.
        if let PrimaryPlaneElement::Swapchain(ref element) = render_result.primary_element
            && let Err(err) = element.sync.wait()
        {
            debug!(
                output = %self.connector_name,
                "swapchain sync wait returned error: {err}"
            );
        }

        if render_result.is_empty {
            // No damage to scan out, but deliver pending frame callbacks so clients don't stall.
            render::send_output_frame_callbacks(state, self.monitor_id, elapsed);
            return;
        }

        match self.compositor.queue_frame(()) {
            Ok(()) => {
                self.vblank_state.on_frame_queued();
                render::send_output_frame_callbacks(state, self.monitor_id, elapsed);
            }
            Err(err) => {
                let swap_err = SwapBuffersError::from(err);
                match swap_err {
                    SwapBuffersError::TemporaryFailure(inner) => {
                        debug!(
                            output = %self.connector_name,
                            "temporary queue_frame failure (e.g. VT switch / EBUSY): {inner}"
                        );
                    }
                    SwapBuffersError::ContextLost(inner) => {
                        error!(
                            output = %self.connector_name,
                            "DRM/EGL context lost during queue_frame: {inner}"
                        );
                    }
                    SwapBuffersError::AlreadySwapped => {
                        debug!(output = %self.connector_name, "frame already swapped");
                    }
                }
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
}
