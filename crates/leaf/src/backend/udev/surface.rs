//! Per-CRTC `DrmCompositor` output surface and independent per-output vblank scheduling.

use std::fmt::Display;
use std::time::{Duration, Instant};

use calloop::{LoopHandle, RegistrationToken};
use leaf_config::{MaxRenderTime, VrrMode};
use leaf_core::{LeafContent, MonitorId, Rect, WorkspaceLayout};
use smithay::backend::SwapBuffersError;
use smithay::backend::allocator::gbm::GbmAllocator;
use smithay::backend::drm::compositor::{
    DrmCompositor, FrameFlags, PrimaryPlaneElement, RenderFrameError,
};
use smithay::backend::drm::exporter::gbm::GbmFramebufferExporter;
use smithay::backend::drm::{
    DrmDevice, DrmDeviceFd, DrmEventMetadata, DrmEventTime, DrmNode, VrrSupport,
};
use smithay::backend::renderer::Color32F;
use smithay::backend::renderer::damage::Error as OutputDamageTrackerError;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::multigpu::Error as MultiError;
use smithay::backend::renderer::multigpu::gbm::GbmGlesBackend;
use smithay::desktop::utils::OutputPresentationFeedback;
use smithay::desktop::{self, PopupManager};
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::reexports::drm::control::{Device as ControlDevice, Mode as DrmMode, connector, crtc};
use smithay::reexports::wayland_protocols::wp::content_type::v1::server::wp_content_type_v1;
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::utils::{IsAlive, Monotonic, Physical, Size, Time};
use smithay::wayland::dmabuf::DmabufFeedback;
use smithay::wayland::presentation::Refresh;
use smithay::wayland::shell::wlr_layer::Layer as WlrLayer;
use tracing::{debug, error, info, warn};

use crate::backend::output_config::{self, ActiveOutputSnapshot};
use crate::backend::udev::drm::ConnectorContentTypeProp;
use crate::backend::udev::drm::gamma::GammaMode;
use crate::handlers::{desktop_protocols, input_method, tearing};
use crate::metrics::QueuedFrameSample;
use crate::render::cursor::{self, CursorThemeCache};
use crate::render::geometry::rects_intersect;
use crate::render::{self, LeafMultiRenderer, MirrorRenderCache};
use crate::state::{LeafState, ManagedWindow};

/// Consecutive hardware cursor plane failures tolerated before disabling HW cursor scanout.
const HW_CURSOR_MAX_CONSECUTIVE_FAILURES: u32 = 3;
/// Consecutive hardware overlay plane scanout failures tolerated before latching overlay scanout off.
const OVERLAY_SCANOUT_MAX_CONSECUTIVE_FAILURES: u32 = 3;
/// Consecutive `queue_frame` `ContextLost` errors before escalating from lightweight `reset_state()`
/// to full EGL/`GpuManager` + CRTC compositor teardown-and-rebuild recovery.
const CONSECUTIVE_CONTEXT_LOST_ESCALATION: u32 = 2;
/// Consecutive `use_vrr` failures tolerated before entering retry backoff.
const VRR_MAX_CONSECUTIVE_FAILURES: u32 = 3;
/// Backoff duration after [`VRR_MAX_CONSECUTIVE_FAILURES`] consecutive `use_vrr` failures.
const VRR_RETRY_BACKOFF: Duration = Duration::from_secs(5);

/// Concrete `DrmCompositor` type used for every active CRTC surface in the `udev` backend.
pub type LeafDrmCompositor = DrmCompositor<
    GbmAllocator<DrmDeviceFd>,
    GbmFramebufferExporter<DrmDeviceFd>,
    Option<OutputPresentationFeedback>,
    DrmDeviceFd,
>;

/// Comparable key for [`CursorImageStatus`] used to detect cursor shape/surface changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CursorStatusKey {
    Hidden,
    Named(CursorIcon),
    Surface(ObjectId),
}

impl CursorStatusKey {
    #[must_use]
    pub fn from_status(status: &CursorImageStatus) -> Self {
        match status {
            CursorImageStatus::Hidden => Self::Hidden,
            CursorImageStatus::Named(icon) => Self::Named(*icon),
            CursorImageStatus::Surface(surface) => Self::Surface(surface.id()),
        }
    }
}

/// Resilience policy for DRM hardware cursor plane scanout.
///
/// Tolerates up to [`HW_CURSOR_MAX_CONSECUTIVE_FAILURES`] transient failures before disabling
/// hardware cursor scanout, and automatically re-enables whenever the cursor shape/surface
/// changes, on DRM mode switches, or on VT activate (unless disabled via `LEAF_NO_HW_CURSOR`).
#[derive(Debug, Clone)]
pub struct HwCursorPolicy {
    env_disabled: bool,
    disabled: bool,
    consecutive_failures: u32,
    last_cursor_key: Option<CursorStatusKey>,
}

impl HwCursorPolicy {
    #[must_use]
    pub const fn new(env_disabled: bool) -> Self {
        Self {
            env_disabled,
            disabled: false,
            consecutive_failures: 0,
            last_cursor_key: None,
        }
    }

    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        !self.env_disabled && !self.disabled
    }

    /// Synchronize with the current cursor status; if the cursor shape/surface changed,
    /// clear any latched failure state so the new cursor can attempt HW plane scanout.
    pub fn sync_cursor_status(&mut self, status: &CursorImageStatus) {
        let key = CursorStatusKey::from_status(status);
        if self.last_cursor_key.as_ref() != Some(&key) {
            self.last_cursor_key = Some(key);
            self.consecutive_failures = 0;
            self.disabled = false;
        }
    }

    /// Record a successful `render_frame` with `ALLOW_CURSOR_PLANE_SCANOUT` enabled.
    pub fn on_hw_success(&mut self) {
        self.consecutive_failures = 0;
    }

    /// Record that `render_frame` with `ALLOW_CURSOR_PLANE_SCANOUT` failed while the
    /// software-composited fallback (`FrameFlags::empty()`) succeeded.
    ///
    /// Returns `true` on the transition that latches hardware cursor scanout off.
    pub fn on_hw_fallback_succeeded(&mut self) -> bool {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        if self.consecutive_failures >= HW_CURSOR_MAX_CONSECUTIVE_FAILURES && !self.disabled {
            self.disabled = true;
            return true;
        }
        false
    }

    /// Clear transient failure state (e.g. on VT activate or DRM mode switch) without
    /// overriding `env_disabled`.
    pub fn reset(&mut self) {
        self.disabled = false;
        self.consecutive_failures = 0;
    }
}

/// Resilience policy for DRM hardware overlay plane scanout (`FrameFlags::ALLOW_OVERLAY_PLANE_SCANOUT`).
///
/// Opt-in per output (`output { allow-overlay-scanout #true }`), immediately disabled when
/// `LEAF_NO_OVERLAY_SCANOUT` is set in the environment. Tolerates up to
/// [`OVERLAY_SCANOUT_MAX_CONSECUTIVE_FAILURES`] transient failures before latching off, and
/// resets on config change, DRM mode switch, VT activate, or GPU reset recovery.
#[derive(Debug, Clone)]
pub struct OverlayScanoutPolicy {
    env_disabled: bool,
    configured: bool,
    disabled: bool,
    consecutive_failures: u32,
}

impl OverlayScanoutPolicy {
    #[must_use]
    pub const fn new(env_disabled: bool, configured: bool) -> Self {
        Self {
            env_disabled,
            configured,
            disabled: false,
            consecutive_failures: 0,
        }
    }

    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        !self.env_disabled && self.configured && !self.disabled
    }

    #[must_use]
    pub const fn is_configured(&self) -> bool {
        self.configured
    }

    /// Update the configured opt-in flag (e.g. on live config reload), clearing any latched
    /// failure state when the setting changes.
    pub fn set_configured(&mut self, configured: bool) {
        if self.configured != configured {
            self.configured = configured;
            self.reset();
        }
    }

    /// Record a successful `render_frame` with `ALLOW_OVERLAY_PLANE_SCANOUT` enabled.
    pub fn on_overlay_success(&mut self) {
        self.consecutive_failures = 0;
    }

    /// Record that `render_frame` with `ALLOW_OVERLAY_PLANE_SCANOUT` failed while the
    /// non-overlay fallback succeeded.
    ///
    /// Returns `true` on the transition that latches hardware overlay plane scanout off.
    pub fn on_overlay_fallback_succeeded(&mut self) -> bool {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        if self.consecutive_failures >= OVERLAY_SCANOUT_MAX_CONSECUTIVE_FAILURES && !self.disabled {
            self.disabled = true;
            return true;
        }
        false
    }

    /// Clear transient failure state (e.g. on VT activate, DRM mode switch, config reload, or
    /// GPU reset recovery) without overriding `env_disabled` or `configured`.
    pub fn reset(&mut self) {
        self.disabled = false;
        self.consecutive_failures = 0;
    }
}

/// Resilience policy for DRM Variable Refresh Rate (`use_vrr`) transitions.
///
/// Preserves the connector's [`VrrSupport`] across transient errors; instead tolerates up to
/// [`VRR_MAX_CONSECUTIVE_FAILURES`] consecutive failures before backing off for
/// [`VRR_RETRY_BACKOFF`]. Backoff is cleared immediately on config change, DRM mode switch,
/// or VT activate.
#[derive(Debug, Clone)]
pub struct VrrPolicy {
    pub support: VrrSupport,
    pub mode: VrrMode,
    consecutive_failures: u32,
    backoff_until: Option<Instant>,
}

impl VrrPolicy {
    #[must_use]
    pub const fn new(support: VrrSupport, mode: VrrMode) -> Self {
        Self {
            support,
            mode,
            consecutive_failures: 0,
            backoff_until: None,
        }
    }

    /// Returns `true` when the connector advertises VRR support (either seamless or modeset).
    #[must_use]
    pub const fn is_capable(&self) -> bool {
        matches!(
            self.support,
            VrrSupport::Supported | VrrSupport::RequiresModeset
        )
    }

    /// Returns `true` if a `use_vrr` call is currently permitted (not in retry backoff).
    #[must_use]
    pub fn can_attempt(&self, now: Instant) -> bool {
        self.backoff_until.is_none_or(|until| now >= until)
    }

    /// Record a successful `use_vrr` call.
    pub fn on_success(&mut self) {
        self.consecutive_failures = 0;
        self.backoff_until = None;
    }

    /// Record a failed `use_vrr` call at `now`.
    ///
    /// Returns `true` when entering retry backoff.
    pub fn on_failure(&mut self, now: Instant) -> bool {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        if self.consecutive_failures >= VRR_MAX_CONSECUTIVE_FAILURES {
            self.backoff_until = Some(now + VRR_RETRY_BACKOFF);
            self.consecutive_failures = 0;
            return true;
        }
        false
    }

    /// Clear retry backoff and consecutive failure counter (e.g. on VRR config reload,
    /// DRM mode change, or VT activate).
    pub fn reset_backoff(&mut self) {
        self.consecutive_failures = 0;
        self.backoff_until = None;
    }
}

/// Snapshot of an output's fullscreen, occlusion, content-type, and tearing-hint state used to
/// gate direct scanout, VRR (`on-demand`), DRM connector content-type hints, and tearing
/// (`wp_tearing_control_v1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputScanoutState {
    pub session_locked: bool,
    pub has_fullscreen_window: bool,
    pub has_above_fullscreen_floating: bool,
    pub has_overlay_layer: bool,
    pub has_override_redirect: bool,
    pub has_fullscreen_popups: bool,
    pub has_ime_popup: bool,
    pub has_dnd_icon: bool,
    pub fullscreen_requests_async_flip: bool,
    /// Highest-precedence `wp_content_type_v1::Type` (`Game` > `Video` > `Photo` > `None`)
    /// advertised by visible unlocked surfaces on this output.
    pub content_type: wp_content_type_v1::Type,
}

impl Default for OutputScanoutState {
    fn default() -> Self {
        Self {
            session_locked: false,
            has_fullscreen_window: false,
            has_above_fullscreen_floating: false,
            has_overlay_layer: false,
            has_override_redirect: false,
            has_fullscreen_popups: false,
            has_ime_popup: false,
            has_dnd_icon: false,
            fullscreen_requests_async_flip: false,
            content_type: wp_content_type_v1::Type::None,
        }
    }
}

impl OutputScanoutState {
    /// Returns `true` iff the output is unlocked and displays a single unoccluded fullscreen
    /// window (no overlay layer surfaces, override-redirect windows, above-fullscreen floating
    /// dialogs, popups, IME popups, or DnD icons above it).
    #[must_use]
    pub const fn is_unoccluded_fullscreen(self) -> bool {
        !self.session_locked
            && self.has_fullscreen_window
            && !self.has_above_fullscreen_floating
            && !self.has_overlay_layer
            && !self.has_override_redirect
            && !self.has_fullscreen_popups
            && !self.has_ime_popup
            && !self.has_dnd_icon
    }

    /// Returns `true` iff tearing (asynchronous page flips) is permitted for this output:
    /// the output config opted into `allow-tearing`, the output is unlocked with an unoccluded
    /// fullscreen window, and that fullscreen window's surface tree requested
    /// `wp_tearing_control_v1::PresentationHint::Async`.
    #[must_use]
    pub const fn tearing_allowed(self, output_allow_tearing: bool) -> bool {
        output_allow_tearing
            && self.is_unoccluded_fullscreen()
            && self.fullscreen_requests_async_flip
    }

    /// Inspect live [`LeafState`] for `monitor_id` (fetching cached layout) to determine
    /// fullscreen direct-scanout, VRR (`on-demand`), content-type, and tearing eligibility.
    #[must_use]
    pub fn from_leaf_state(state: &LeafState, monitor_id: MonitorId) -> Self {
        let layout = (!state.is_session_locked())
            .then(|| state.cached_layout(monitor_id))
            .flatten();
        Self::from_layout(state, monitor_id, layout.as_deref())
    }

    /// Inspect live [`LeafState`] and a precomputed [`WorkspaceLayout`] for `monitor_id` to
    /// determine fullscreen direct-scanout, VRR (`on-demand`), content-type, and tearing
    /// eligibility.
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

        let window_content_type = |wid: leaf_core::WindowId| -> wp_content_type_v1::Type {
            if !state.has_content_type_surfaces {
                return wp_content_type_v1::Type::None;
            }
            state
                .mapped_windows
                .get(&wid)
                .and_then(ManagedWindow::wl_surface)
                .map_or(wp_content_type_v1::Type::None, |surface| {
                    desktop_protocols::surface_tree_content_type(&surface)
                })
        };

        let Some((fs_wid, _)) = layout.fullscreen else {
            let mut content_type = wp_content_type_v1::Type::None;
            for fl in &layout.floating {
                content_type = desktop_protocols::merge_content_type(
                    content_type,
                    window_content_type(fl.window_id),
                );
            }
            if let Some(monocle) = layout.monocle_window {
                content_type = desktop_protocols::merge_content_type(
                    content_type,
                    window_content_type(monocle.window_id),
                );
            } else {
                for leaf in &layout.leaves {
                    if let LeafContent::Window(wid) = leaf.content {
                        content_type = desktop_protocols::merge_content_type(
                            content_type,
                            window_content_type(wid),
                        );
                    }
                }
            }
            return Self {
                content_type,
                ..Self::default()
            };
        };

        let mut content_type = window_content_type(fs_wid);
        for fl in layout.floating.iter().filter(|f| f.above_fullscreen) {
            content_type = desktop_protocols::merge_content_type(
                content_type,
                window_content_type(fl.window_id),
            );
        }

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
            let geo = x11.last_configure();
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

        let has_ime_popup = state.ime_popups.iter().any(|popup| {
            input_method::resolve_ime_popup_placement(state, popup, monitor_id).is_some()
        });

        let has_dnd_icon = state.dnd_icon.as_ref().is_some_and(|icon| {
            icon.surface.alive() && cursor::pointer_in_monitor(monitor_rect, state.pointer.location)
        });

        let fullscreen_requests_async_flip = state
            .mapped_windows
            .get(&fs_wid)
            .and_then(ManagedWindow::wl_surface)
            .is_some_and(|surface| tearing::surface_tree_requests_async_flip(&surface));

        Self {
            session_locked: false,
            has_fullscreen_window: true,
            has_above_fullscreen_floating,
            has_overlay_layer,
            has_override_redirect,
            has_fullscreen_popups,
            has_ime_popup,
            has_dnd_icon,
            fullscreen_requests_async_flip,
            content_type,
        }
    }
}

/// Compute whether DRM Variable Refresh Rate (VRR) should be enabled for the next frame.
///
/// Under [`VrrMode::On`], both seamless (`VrrSupport::Supported`) and modeset-requiring
/// (`VrrSupport::RequiresModeset`) connectors enable VRR because the user opted in explicitly.
/// Under [`VrrMode::OnDemand`], only seamless (`VrrSupport::Supported`) connectors toggle VRR
/// dynamically (avoiding jarring blanking modesets when popups/overlays appear over fullscreen
/// windows), enabled when unlocked and either:
/// - a visible surface on the output advertises `Game` or `Video` content type, or
/// - the output displays an unoccluded fullscreen window whose content type is not `Photo`.
#[must_use]
pub const fn desired_vrr_enabled(
    mode: VrrMode,
    support: VrrSupport,
    scanout: OutputScanoutState,
) -> bool {
    match mode {
        VrrMode::Off => false,
        VrrMode::On => matches!(support, VrrSupport::Supported | VrrSupport::RequiresModeset),
        VrrMode::OnDemand => {
            if !matches!(support, VrrSupport::Supported) || scanout.session_locked {
                false
            } else {
                matches!(
                    scanout.content_type,
                    wp_content_type_v1::Type::Game | wp_content_type_v1::Type::Video
                ) || (scanout.is_unoccluded_fullscreen()
                    && !matches!(scanout.content_type, wp_content_type_v1::Type::Photo))
            }
        }
    }
}

/// Build [`FrameFlags`] for `DrmCompositor::render_frame`:
/// - `ALLOW_CURSOR_PLANE_SCANOUT` when `use_hardware_cursor` is `true`
/// - `ALLOW_PRIMARY_PLANE_SCANOUT | ALLOW_PRIMARY_PLANE_SCANOUT_ANY` when `allow_primary_scanout` is `true`
/// - `ALLOW_OVERLAY_PLANE_SCANOUT` when `allow_overlay_scanout` is `true`
/// - `SKIP_CURSOR_ONLY_UPDATES` when `skip_cursor_only_updates` is `true`
#[must_use]
pub fn compute_frame_flags(
    use_hardware_cursor: bool,
    allow_primary_scanout: bool,
    allow_overlay_scanout: bool,
    skip_cursor_only_updates: bool,
) -> FrameFlags {
    let mut flags = FrameFlags::empty();
    if use_hardware_cursor {
        flags |= FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT;
    }
    if allow_primary_scanout {
        flags |=
            FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT | FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT_ANY;
    }
    if allow_overlay_scanout {
        flags |= FrameFlags::ALLOW_OVERLAY_PLANE_SCANOUT;
    }
    if skip_cursor_only_updates {
        flags |= FrameFlags::SKIP_CURSOR_ONLY_UPDATES;
    }
    flags
}

/// Execute the progressive `DrmCompositor::render_frame` fallback ladder:
///   1. Requested flags (overlay + primary + HW cursor + optional VRR cursor-only skip)
///   2. Drop overlay scanout (if enabled) — the **only** step that credits
///      [`OverlayScanoutPolicy::on_overlay_fallback_succeeded`] on success.
///   3. Drop primary direct scanout (if enabled)
///   4. Drop HW cursor plane scanout (`FrameFlags::empty()`)
///
/// Only the final `FrameFlags::empty()` error should be classified as `ContextLost` because
/// Smithay's `From<FrameError>` maps plane-format/claim rejections to
/// `SwapBuffersError::ContextLost`, which should transparently fall back to GL compositing
/// rather than triggering GPU reset.
#[allow(clippy::too_many_arguments)]
fn run_frame_fallback_ladder<T, E: Display>(
    connector_name: &str,
    overlay_scanout: &mut OverlayScanoutPolicy,
    hw_cursor: &mut HwCursorPolicy,
    use_hw_cursor: bool,
    allow_primary_scanout: bool,
    allow_overlay_scanout: bool,
    skip_cursor_only_updates: bool,
    mut render_with_flags: impl FnMut(FrameFlags) -> Result<T, E>,
) -> Result<T, E> {
    let frame_flags = compute_frame_flags(
        use_hw_cursor,
        allow_primary_scanout,
        allow_overlay_scanout,
        skip_cursor_only_updates,
    );
    let mut attempt = render_with_flags(frame_flags);

    if attempt.is_ok() {
        if allow_overlay_scanout {
            overlay_scanout.on_overlay_success();
        }
        if use_hw_cursor {
            hw_cursor.on_hw_success();
        }
        return attempt;
    }

    // Attempt 2: drop only overlay scanout. Only a recovery here proves the overlay plane was
    // responsible for the failure.
    if allow_overlay_scanout && let Err(ref err) = attempt {
        let overlay_failed_err = err.to_string();
        let no_overlay_flags = compute_frame_flags(
            use_hw_cursor,
            allow_primary_scanout,
            false,
            skip_cursor_only_updates,
        );
        attempt = render_with_flags(no_overlay_flags);
        if attempt.is_ok() {
            if overlay_scanout.on_overlay_fallback_succeeded() {
                warn!(
                    output = %connector_name,
                    "DrmCompositor::render_frame with hardware overlay plane scanout failed repeatedly ({overlay_failed_err}); \
                     latching overlay scanout off until mode/VT/config change"
                );
            } else {
                debug!(
                    output = %connector_name,
                    "transient hardware overlay plane scanout failure ({overlay_failed_err}); \
                     fell back to non-overlay compositing"
                );
            }
            if use_hw_cursor {
                hw_cursor.on_hw_success();
            }
            return attempt;
        }
    }

    // Attempt 3: drop primary-plane direct scanout. Do NOT credit `overlay_scanout` here because
    // Attempt 2 already failed without overlay scanout, so primary-plane rejection caused the
    // failure rather than overlay scanout.
    if attempt.is_err() && allow_primary_scanout {
        if let Err(ref err) = attempt {
            debug!(
                output = %connector_name,
                "DrmCompositor::render_frame with primary-plane direct scanout failed ({err}); \
                 falling back to GL compositing"
            );
        }
        let gl_flags = compute_frame_flags(use_hw_cursor, false, false, skip_cursor_only_updates);
        attempt = render_with_flags(gl_flags);
        if attempt.is_ok() {
            if use_hw_cursor {
                hw_cursor.on_hw_success();
            }
            return attempt;
        }
    }

    // Attempt 4: drop hardware cursor plane scanout (`FrameFlags::empty()`).
    if attempt.is_err() && use_hw_cursor {
        let hw_cursor_failed_err = attempt.as_ref().err().map(ToString::to_string);
        attempt = render_with_flags(FrameFlags::empty());
        if attempt.is_ok() {
            if hw_cursor.on_hw_fallback_succeeded() {
                warn!(
                    output = %connector_name,
                    "DrmCompositor::render_frame with hardware cursor plane failed repeatedly ({}); \
                     falling back to software cursor compositing until cursor/mode/VT change",
                    hw_cursor_failed_err.as_deref().unwrap_or("unknown error")
                );
            } else {
                debug!(
                    output = %connector_name,
                    "transient hardware cursor plane failure ({}); used software fallback for this frame",
                    hw_cursor_failed_err.as_deref().unwrap_or("unknown error")
                );
            }
        }
    }

    attempt
}

/// Convert a mode refresh rate in millihertz and VRR state into a `wp_presentation` [`Refresh`].
#[must_use]
fn presentation_refresh_for_mode(refresh_mhz: i32, vrr_enabled: bool) -> Refresh {
    if refresh_mhz <= 0 {
        return Refresh::Unknown;
    }
    let period = Duration::from_nanos(1_000_000_000_000u64 / (refresh_mhz as u64));
    if vrr_enabled {
        Refresh::Variable(period)
    } else {
        Refresh::Fixed(period)
    }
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
    /// (`RedrawPending`), signalling that the caller should schedule the next frame.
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

/// Clock domain for a recorded VBlank timestamp in [`VBlankThrottle`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VBlankTimestamp {
    /// Hardware monotonic timestamp from `DrmEventMetadata::time` (`CLOCK_MONOTONIC`).
    Hardware(Duration),
    /// Fallback CPU dispatch timestamp (`start_time.elapsed()`) when kernel timestamps are absent.
    Cpu(Duration),
}

/// Extract a [`VBlankTimestamp`] from kernel `DrmEventMetadata`, preferring a non-zero
/// `DrmEventTime::Monotonic` hardware timestamp and falling back to `cpu_elapsed`.
#[must_use]
pub fn vblank_timestamp_from_metadata(
    metadata: Option<&DrmEventMetadata>,
    cpu_elapsed: Duration,
) -> VBlankTimestamp {
    match metadata {
        Some(DrmEventMetadata {
            time: DrmEventTime::Monotonic(tp),
            ..
        }) if !tp.is_zero() => VBlankTimestamp::Hardware(*tp),
        _ => VBlankTimestamp::Cpu(cpu_elapsed),
    }
}

/// Compute the throttle delay for an incoming `DrmEvent::VBlank` at `timestamp` given
/// `last_vblank` and the output's `refresh_mhz`.
///
/// Some drivers emit early/spurious VBlanks well before the refresh interval elapses.
/// When both timestamps share the same clock domain and `elapsed < refresh_period / 2`, returns
/// `Some((refresh_period / 2) - elapsed)` so the caller can defer delivery via a one-shot
/// calloop timer; otherwise returns `None`.
#[must_use]
pub fn compute_vblank_throttle_delay(
    last_vblank: Option<VBlankTimestamp>,
    timestamp: VBlankTimestamp,
    refresh_mhz: i32,
) -> Option<Duration> {
    if refresh_mhz <= 0 {
        return None;
    }
    let elapsed = match (last_vblank?, timestamp) {
        (VBlankTimestamp::Hardware(last), VBlankTimestamp::Hardware(now))
        | (VBlankTimestamp::Cpu(last), VBlankTimestamp::Cpu(now)) => now.saturating_sub(last),
        // Never compare mismatched clock domains.
        _ => return None,
    };
    let refresh_period = Duration::from_nanos(1_000_000_000_000u64 / (refresh_mhz as u64));
    let half_period = refresh_period / 2;
    if elapsed < half_period {
        Some(half_period - elapsed)
    } else {
        None
    }
}

/// Per-CRTC throttle state for deferring early/spurious `DrmEvent::VBlank` deliveries.
#[derive(Debug, Default)]
pub struct VBlankThrottle {
    pub last_vblank: Option<VBlankTimestamp>,
    pub timer_token: Option<RegistrationToken>,
    pub warned: bool,
}

impl VBlankThrottle {
    /// Cancel any pending deferred VBlank timer and clear `last_vblank` (e.g. on session pause,
    /// DPMS Off, output disable, mode change, or device removal).
    pub fn cancel(&mut self, loop_handle: &LoopHandle<'static, LeafState>) {
        if let Some(token) = self.timer_token.take() {
            loop_handle.remove(token);
        }
        self.last_vblank = None;
    }
}

/// Whether a DRM CRTC backs an independent `leaf-core` monitor or mirrors/clones another output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputSurfaceRole {
    /// Independent monitor tracked in `leaf-core`'s `Monitor` table with its own `wl_output`.
    Independent { monitor_id: MonitorId },
    /// Mirrored/cloned output rendering `source_name`'s scene without creating a `leaf-core`
    /// `Monitor` or consuming logical layout space.
    Mirror { source_name: String },
}

/// Outcome of [`DrmOutputSurface::render_and_queue`] for both independent and mirrored CRTCs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderQueueOutcome {
    /// Non-empty output damage was rendered and queued to DRM.
    Queued,
    /// No frame was queued (empty damage, non-retryable render error, or `AlreadySwapped`).
    Skipped,
    /// `render_frame` or `queue_frame` failed with a transient retryable error (`TemporaryFailure`);
    /// the caller should re-enqueue this CRTC for a retry on the next redraw pass.
    RetryNeeded,
    /// `render_frame` or `queue_frame` encountered an unrecoverable `SwapBuffersError::ContextLost`
    /// (e.g. GPU reset / hang); the caller should run bounded EGL/`GpuManager` + CRTC recovery.
    ContextLost,
}

/// Classify a [`SwapBuffersError`] from `DrmCompositor::queue_frame` (or converted from
/// `render_frame`) into a [`RenderQueueOutcome`].
#[must_use]
pub fn classify_queue_frame_error(err: &SwapBuffersError) -> RenderQueueOutcome {
    match err {
        SwapBuffersError::TemporaryFailure(_) => RenderQueueOutcome::RetryNeeded,
        SwapBuffersError::ContextLost(_) => RenderQueueOutcome::ContextLost,
        SwapBuffersError::AlreadySwapped => RenderQueueOutcome::Skipped,
    }
}

type LeafMultiError = MultiError<
    GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
    GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
>;

/// Classify a final `DrmCompositor::render_frame` error (after plane/cursor scanout fallbacks)
/// into a [`RenderQueueOutcome`], detecting `SwapBuffersError::ContextLost` from both
/// `PrepareFrame` (`FrameError`) and `RenderFrame` (`GlesError` / `MultiError::DeviceMissing`).
fn classify_render_frame_error<A, B, F>(
    err: RenderFrameError<A, B, F, LeafMultiError>,
) -> RenderQueueOutcome
where
    A: std::error::Error + Send + Sync + 'static,
    B: std::error::Error + Send + Sync + 'static,
    F: std::error::Error + Send + Sync + 'static,
{
    match err {
        RenderFrameError::PrepareFrame(frame_err) => {
            let swap_err = SwapBuffersError::from(frame_err);
            classify_queue_frame_error(&swap_err)
        }
        RenderFrameError::RenderFrame(OutputDamageTrackerError::Rendering(multi_err)) => {
            match multi_err {
                MultiError::Render(gles_err) | MultiError::Target(gles_err) => {
                    let swap_err = SwapBuffersError::from(gles_err);
                    classify_queue_frame_error(&swap_err)
                }
                MultiError::DeviceMissing => RenderQueueOutcome::ContextLost,
                _ => RenderQueueOutcome::Skipped,
            }
        }
        RenderFrameError::RenderFrame(OutputDamageTrackerError::OutputNoMode(_)) => {
            RenderQueueOutcome::Skipped
        }
    }
}

/// Scheduling decision produced by [`FrameScheduler::plan_render`] for an idle CRTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderScheduleDecision {
    /// Render and submit the frame immediately on this event-loop iteration.
    RenderNow,
    /// Defer rendering until `deadline` (`now < deadline`) so additional client commits and
    /// cursor motions coalesce into a single pre-VBlank flip.
    WaitUntil(Instant),
}

/// Default initial compositor render+queue time estimate before samples accumulate.
const INITIAL_ESTIMATED_RENDER: Duration = Duration::from_millis(2);
/// Safety headroom added above the smoothed render+queue estimate in `MaxRenderTime::Auto`.
const DEADLINE_SAFETY_MARGIN: Duration = Duration::from_micros(750);
/// Minimum pre-VBlank render deadline in `MaxRenderTime::Auto`.
const MIN_AUTO_DEADLINE: Duration = Duration::from_millis(1);
/// Minimum coalescing window preserved when clamping the render deadline against `refresh_period`.
const MIN_COALESCE_WINDOW: Duration = Duration::from_micros(500);
/// Extra headroom added after a missed VBlank deadline.
const MISSED_DEADLINE_PENALTY_STEP: Duration = Duration::from_micros(500);
/// Upper bound on accumulated missed-deadline penalty.
const MAX_MISSED_DEADLINE_PENALTY: Duration = Duration::from_millis(4);
/// Number of consecutive clean frames before decaying `missed_deadline_penalty` by 100 us.
const CLEAN_FRAMES_PER_DECAY: u32 = 30;
const PENALTY_DECAY_STEP: Duration = Duration::from_micros(100);

/// Per-CRTC fixed-refresh late-latching frame scheduler.
///
/// On fixed-refresh outputs (`!vrr_enabled`), coalesces incoming client commits and cursor
/// motions until `next_vblank - render_deadline`, preventing early commits or cursor-only flips
/// from locking out subsequent same-frame updates for an entire refresh period.
/// When VRR is actively enabled (`vrr_enabled == true`), late-latching is bypassed immediately so
/// client commits flip with zero artificial wait.
#[derive(Debug)]
pub struct FrameScheduler {
    pub policy: MaxRenderTime,
    last_vblank: Option<Instant>,
    estimated_render: Duration,
    missed_deadline_penalty: Duration,
    clean_frames_since_miss: u32,
    expected_vblank_for_in_flight: Option<Instant>,
    pub timer_token: Option<RegistrationToken>,
    deadline_ready: bool,
}

impl FrameScheduler {
    #[must_use]
    pub const fn new(policy: MaxRenderTime) -> Self {
        Self {
            policy,
            last_vblank: None,
            estimated_render: INITIAL_ESTIMATED_RENDER,
            missed_deadline_penalty: Duration::ZERO,
            clean_frames_since_miss: 0,
            expected_vblank_for_in_flight: None,
            timer_token: None,
            deadline_ready: false,
        }
    }

    /// Mark that this CRTC's armed `RenderDeadline` timer has fired and the next `flush_redraws`
    /// pass should render immediately (even if the OS timer woke slightly early).
    pub fn mark_deadline_fired(&mut self) {
        self.timer_token = None;
        self.deadline_ready = true;
    }

    /// Consume the latched `deadline_ready` flag, returning `true` if a fired deadline timer is
    /// awaiting immediate rendering.
    pub fn take_deadline_ready(&mut self) -> bool {
        std::mem::take(&mut self.deadline_ready)
    }

    /// Returns `true` when a one-shot render deadline timer is already armed for this CRTC.
    #[must_use]
    pub const fn is_armed(&self) -> bool {
        self.timer_token.is_some()
    }

    /// Compute the effective pre-VBlank render deadline for `refresh_period`.
    #[must_use]
    pub fn effective_deadline(&self, refresh_period: Duration) -> Duration {
        let raw = match self.policy {
            MaxRenderTime::Off => return Duration::ZERO,
            MaxRenderTime::FixedMs(ms) => Duration::from_millis(u64::from(ms)),
            MaxRenderTime::Auto => {
                (self.estimated_render + DEADLINE_SAFETY_MARGIN + self.missed_deadline_penalty)
                    .max(MIN_AUTO_DEADLINE)
            }
        };
        let max_allowed = refresh_period.saturating_sub(MIN_COALESCE_WINDOW);
        if max_allowed.is_zero() {
            refresh_period
        } else {
            raw.min(max_allowed)
        }
    }

    /// Decide whether an idle CRTC should render immediately or wait until a pre-VBlank deadline.
    ///
    /// When `vrr_enabled` is `true`, client/scene redraws (`!is_cursor_only`) bypass late-latching
    /// immediately for minimum VRR latency, whereas cursor-only redraws (`is_cursor_only`) still
    /// coalesce until `next_vblank - effective_deadline` so pointer motion never steals the flip
    /// slot from an actively pacing client while still moving smoothly at full refresh on idle.
    #[must_use]
    pub fn plan_render(
        &self,
        now: Instant,
        refresh_mhz: i32,
        vrr_enabled: bool,
        is_cursor_only: bool,
    ) -> RenderScheduleDecision {
        if (vrr_enabled && !is_cursor_only) || self.policy == MaxRenderTime::Off || refresh_mhz <= 0
        {
            return RenderScheduleDecision::RenderNow;
        }
        let Some(last_vblank) = self.last_vblank else {
            return RenderScheduleDecision::RenderNow;
        };
        let refresh_period = Duration::from_nanos(1_000_000_000_000u64 / (refresh_mhz as u64));
        if refresh_period.is_zero() {
            return RenderScheduleDecision::RenderNow;
        }

        let next_vblank = Self::next_vblank_after(last_vblank, now, refresh_period);
        let deadline = self.effective_deadline(refresh_period);
        let target = next_vblank.checked_sub(deadline).unwrap_or(now);
        if now >= target {
            RenderScheduleDecision::RenderNow
        } else {
            RenderScheduleDecision::WaitUntil(target)
        }
    }

    /// Record that a frame was rendered and queued to DRM at `queue_done` taking `cpu_render_time`.
    pub fn on_frame_queued(
        &mut self,
        queue_done: Instant,
        cpu_render_time: Duration,
        refresh_mhz: i32,
        vrr_enabled: bool,
    ) {
        self.deadline_ready = false;
        // Fast-rise, slow-decay smoothed render time estimate.
        if cpu_render_time > self.estimated_render {
            self.estimated_render = cpu_render_time;
        } else {
            self.estimated_render = (self.estimated_render * 15 + cpu_render_time) / 16;
        }

        if !vrr_enabled
            && refresh_mhz > 0
            && let Some(last_vblank) = self.last_vblank
        {
            let refresh_period = Duration::from_nanos(1_000_000_000_000u64 / (refresh_mhz as u64));
            // Only track missed deadlines during continuous rendering (when `last_vblank` is
            // recent); after a multi-period idle gap, CPU `Instant` phase projection can drift
            // slightly relative to hardware VBlank and falsely penalize sporadic commits.
            if !refresh_period.is_zero()
                && queue_done.saturating_duration_since(last_vblank) < refresh_period * 2
            {
                self.expected_vblank_for_in_flight = Some(Self::next_vblank_after(
                    last_vblank,
                    queue_done,
                    refresh_period,
                ));
            } else {
                self.expected_vblank_for_in_flight = None;
            }
        } else {
            self.expected_vblank_for_in_flight = None;
        }
    }

    /// Record a VBlank completion at `now`. Returns `true` if a fixed-refresh frame missed its
    /// expected VBlank deadline (causing the auto headroom penalty to widen).
    pub fn on_vblank(&mut self, now: Instant, refresh_mhz: i32, vrr_enabled: bool) -> bool {
        let mut missed = false;
        if !vrr_enabled
            && refresh_mhz > 0
            && let Some(expected) = self.expected_vblank_for_in_flight.take()
        {
            let refresh_period = Duration::from_nanos(1_000_000_000_000u64 / (refresh_mhz as u64));
            let tolerance = refresh_period / 2;
            if now > expected + tolerance {
                missed = true;
                self.clean_frames_since_miss = 0;
                self.missed_deadline_penalty = (self.missed_deadline_penalty
                    + MISSED_DEADLINE_PENALTY_STEP)
                    .min(MAX_MISSED_DEADLINE_PENALTY);
            } else {
                self.clean_frames_since_miss = self.clean_frames_since_miss.saturating_add(1);
                if self.clean_frames_since_miss >= CLEAN_FRAMES_PER_DECAY
                    && !self.missed_deadline_penalty.is_zero()
                {
                    self.clean_frames_since_miss = 0;
                    self.missed_deadline_penalty = self
                        .missed_deadline_penalty
                        .saturating_sub(PENALTY_DECAY_STEP);
                }
            }
        } else {
            self.expected_vblank_for_in_flight = None;
        }
        self.last_vblank = Some(now);
        missed
    }

    /// Disarm the deadline timer handle without clearing VBlank phase (e.g. when the timer fires
    /// or a render is triggered immediately).
    pub fn disarm_timer(&mut self, loop_handle: &LoopHandle<'static, LeafState>) {
        if let Some(token) = self.timer_token.take() {
            loop_handle.remove(token);
        }
        self.deadline_ready = false;
    }

    /// Cancel any armed deadline timer and clear VBlank phase tracking (e.g. on session pause,
    /// DPMS Off, output disable, mode change, or device removal).
    pub fn cancel(&mut self, loop_handle: &LoopHandle<'static, LeafState>) {
        self.disarm_timer(loop_handle);
        self.last_vblank = None;
        self.expected_vblank_for_in_flight = None;
    }

    fn next_vblank_after(last_vblank: Instant, now: Instant, refresh_period: Duration) -> Instant {
        let since_last = now.saturating_duration_since(last_vblank);
        let period_ns = refresh_period.as_nanos().max(1);
        let periods = u32::try_from(since_last.as_nanos() / period_ns)
            .unwrap_or(u32::MAX - 1)
            .saturating_add(1);
        last_vblank + refresh_period * periods
    }
}

/// Active per-CRTC scanout surface and scheduling metadata.
pub struct DrmOutputSurface {
    pub connector: connector::Handle,
    pub connector_name: String,
    pub crtc: crtc::Handle,
    pub role: OutputSurfaceRole,
    pub device_node: DrmNode,
    pub render_node: DrmNode,
    pub compositor: LeafDrmCompositor,
    pub vblank_state: VBlankState,
    /// Per-CRTC throttle state for deferring early/spurious VBlanks.
    pub vblank_throttle: VBlankThrottle,
    /// Per-CRTC fixed-refresh late-latching frame scheduler.
    pub frame_scheduler: FrameScheduler,
    /// Per-CRTC gamma LUT mode (atomic `GAMMA_LUT` property blob or legacy `set_gamma`).
    pub gamma_mode: GammaMode,
    pub snapshot: ActiveOutputSnapshot,
    pub drm_mode: DrmMode,
    /// Persistent per-mirror offscreen render target and damage tracker (`None` for independent
    /// outputs or before first mirror frame / after invalidation).
    pub mirror_cache: Option<MirrorRenderCache>,
    /// Hardware cursor plane scanout resilience policy.
    pub hw_cursor: HwCursorPolicy,
    /// Hardware overlay plane scanout resilience policy.
    pub overlay_scanout: OverlayScanoutPolicy,
    /// DRM Variable Refresh Rate capability, configured mode, and retry backoff policy.
    pub vrr: VrrPolicy,
    /// Opt-in `output { allow-tearing #true }` setting for this connector.
    pub allow_tearing: bool,
    /// Whether the underlying DRM driver advertises `DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP` /
    /// `DRM_CAP_ASYNC_PAGE_FLIP`.
    pub async_page_flip_capable: bool,
    /// Whether the most recently evaluated frame met all tearing eligibility conditions
    /// (`allow_tearing && is_unoccluded_fullscreen() && fullscreen_requests_async_flip`).
    pub tearing_eligible: bool,
    /// Whether the most recently rendered frame used primary-plane direct scanout.
    pub direct_scanout_active: bool,
    /// Optional DRM connector `"content type"` enum property metadata for `wp_content_type_v1`.
    pub content_type_prop: Option<ConnectorContentTypeProp>,
    /// Last-sent DRM `"content type"` property enum value (cached to avoid redundant ioctls).
    pub last_content_type: Option<u64>,
    /// Cached `(layout_generation, surface_topology_generation, session_locked)` key from the
    /// last `send_output_dmabuf_feedback` pass so steady-state frames skip redundant tree walks.
    pub last_dmabuf_feedback_key: Option<(u64, u64, bool)>,
    /// Current DPMS power state (`true` = On, `false` = Off via `zwlr_output_power_management_v1`).
    pub dpms_on: bool,
    /// Consecutive `ContextLost` errors encountered on `queue_frame` before escalating to full
    /// `DrmManager::recover_from_context_lost()`.
    pub consecutive_context_lost: u32,
}

impl DrmOutputSurface {
    /// Return the independent `leaf-core` [`MonitorId`] if this CRTC is not a mirror.
    #[must_use]
    pub const fn monitor_id(&self) -> Option<MonitorId> {
        match self.role {
            OutputSurfaceRole::Independent { monitor_id } => Some(monitor_id),
            OutputSurfaceRole::Mirror { .. } => None,
        }
    }

    /// Return the mirrored source output name if this CRTC is a mirror.
    #[must_use]
    pub fn mirror_source(&self) -> Option<&str> {
        match &self.role {
            OutputSurfaceRole::Independent { .. } => None,
            OutputSurfaceRole::Mirror { source_name } => Some(source_name.as_str()),
        }
    }

    /// Push the DRM connector `"content type"` enum property (best-effort) when the connector
    /// advertises it and the mapped enum value changed since the last frame.
    pub fn sync_content_type(&mut self, drm: &DrmDevice, content_type: wp_content_type_v1::Type) {
        let Some(prop) = self.content_type_prop else {
            return;
        };
        let Some(raw_val) = prop.value_for(content_type) else {
            return;
        };
        if self.last_content_type == Some(raw_val) {
            return;
        }
        match drm.set_property(self.connector, prop.property, raw_val) {
            Ok(()) => {
                self.last_content_type = Some(raw_val);
                debug!(
                    output = %self.connector_name,
                    ?content_type,
                    raw_val,
                    "updated DRM connector content type property"
                );
            }
            Err(err) => {
                debug!(
                    output = %self.connector_name,
                    ?content_type,
                    raw_val,
                    "best-effort DRM connector content type update failed: {err}"
                );
            }
        }
    }

    /// Render `LeafRenderElement`s (including topmost `Kind::Cursor` elements) for this CRTC
    /// and queue a DRM page-flip if the frame produced damage.
    #[allow(clippy::too_many_arguments)]
    pub fn render_and_queue(
        &mut self,
        drm: &DrmDevice,
        renderer: &mut LeafMultiRenderer<'_, '_>,
        primary_allocator: Option<&mut GbmAllocator<DrmDeviceFd>>,
        primary_render_node: DrmNode,
        surface_dmabuf_feedback: Option<&DmabufFeedback>,
        state: &mut LeafState,
        cursor_cache: &mut CursorThemeCache,
        elapsed: Duration,
    ) -> RenderQueueOutcome {
        let monitor_id = match &self.role {
            OutputSurfaceRole::Independent { monitor_id } => *monitor_id,
            OutputSurfaceRole::Mirror { source_name } => {
                let source_name = source_name.clone();
                return self.render_and_queue_mirror(
                    renderer,
                    primary_allocator,
                    primary_render_node,
                    state,
                    cursor_cache,
                    &source_name,
                );
            }
        };

        let layout = (!state.is_session_locked())
            .then(|| state.cached_layout(monitor_id))
            .flatten();

        if let Some(feedback) = surface_dmabuf_feedback {
            let feedback_key = (
                state.core.layout_generation(),
                state.surface_topology_generation,
                state.is_session_locked(),
            );
            if self.last_dmabuf_feedback_key != Some(feedback_key) {
                render::send_output_dmabuf_feedback(state, monitor_id, layout.as_deref(), feedback);
                self.last_dmabuf_feedback_key = Some(feedback_key);
            }
        }

        let scanout_state = OutputScanoutState::from_layout(state, monitor_id, layout.as_deref());
        self.sync_content_type(drm, scanout_state.content_type);
        let tearing_eligible = scanout_state.tearing_allowed(self.allow_tearing);
        if tearing_eligible != self.tearing_eligible {
            self.tearing_eligible = tearing_eligible;
            if tearing_eligible {
                // Note: Smithay `cb93115`'s `DrmCompositor` / `FrameFlags` does not yet expose
                // `AtomicCommitFlags::PAGE_FLIP_ASYNC` / `PageFlipFlags::ASYNC`, so eligible
                // frames safely fall back to VSync/VRR scanout until upstream Smithay adds
                // async-flip submission support.
                info!(
                    output = %self.connector_name,
                    drm_async_capable = self.async_page_flip_capable,
                    "fullscreen tearing eligible (wp_tearing_control_v1 Async + output allow-tearing); \
                     falling back to VSync/VRR scanout (Smithay DrmCompositor async-flip flags pending)"
                );
            } else {
                debug!(
                    output = %self.connector_name,
                    "fullscreen tearing no longer eligible; using synchronized scanout"
                );
            }
        }
        let vrr_mode = self.vrr.mode;
        let want_vrr = desired_vrr_enabled(vrr_mode, self.vrr.support, scanout_state);
        if want_vrr != self.compositor.vrr_enabled() {
            let now = Instant::now();
            if self.vrr.can_attempt(now) {
                match self.compositor.use_vrr(want_vrr) {
                    Ok(()) => {
                        self.vrr.on_success();
                        info!(
                            output = %self.connector_name,
                            enabled = want_vrr,
                            ?vrr_mode,
                            "updated DRM VRR state"
                        );
                    }
                    Err(err) => {
                        let backed_off = self.vrr.on_failure(now);
                        if backed_off {
                            warn!(
                                output = %self.connector_name,
                                enabled = want_vrr,
                                backoff_secs = VRR_RETRY_BACKOFF.as_secs(),
                                "DrmCompositor::use_vrr failed consecutively: {err}; backing off"
                            );
                        } else {
                            debug!(
                                output = %self.connector_name,
                                enabled = want_vrr,
                                "transient DrmCompositor::use_vrr failure: {err}"
                            );
                        }
                    }
                }
            }
        }

        let effective_cursor = state.effective_cursor_status();
        self.hw_cursor.sync_cursor_status(&effective_cursor);
        let use_hw_cursor = self.hw_cursor.is_enabled();

        let assembly_start = Instant::now();
        let elements = render::assemble_output_elements_with_cursor(
            renderer,
            state,
            monitor_id,
            layout.as_deref(),
            cursor_cache,
        );
        let scene_assembly_dur = assembly_start.elapsed();
        let fullscreen_black =
            !state.is_session_locked() && layout.as_deref().is_some_and(|l| l.fullscreen.is_some());
        let clear_color = render::output_clear_color(&state.config.general, fullscreen_black);
        let allow_primary_scanout = scanout_state.is_unoccluded_fullscreen();
        let allow_overlay_scanout = !state.is_session_locked() && self.overlay_scanout.is_enabled();
        let skip_cursor_only_updates = state.config.general.skip_cursor_only_updates_during_vrr
            && self.compositor.vrr_enabled();

        let render_start = Instant::now();
        let attempt = run_frame_fallback_ladder(
            &self.connector_name,
            &mut self.overlay_scanout,
            &mut self.hw_cursor,
            use_hw_cursor,
            allow_primary_scanout,
            allow_overlay_scanout,
            skip_cursor_only_updates,
            |flags| {
                self.compositor
                    .render_frame(renderer, &elements, clear_color, flags)
            },
        );
        let render_frame_dur = render_start.elapsed();

        let render_result = match attempt {
            Ok(res) => res,
            Err(err) => {
                let err_msg = err.to_string();
                let outcome = classify_render_frame_error(err);
                match outcome {
                    RenderQueueOutcome::ContextLost => {
                        error!(
                            output = %self.connector_name,
                            "DRM/EGL context lost during render_frame: {err_msg}"
                        );
                    }
                    RenderQueueOutcome::RetryNeeded => {
                        debug!(
                            output = %self.connector_name,
                            "transient render_frame failure: {err_msg}"
                        );
                    }
                    RenderQueueOutcome::Skipped | RenderQueueOutcome::Queued => {
                        warn!(
                            output = %self.connector_name,
                            "DrmCompositor::render_frame failed: {err_msg}"
                        );
                    }
                }
                return outcome;
            }
        };

        if render_result.is_empty {
            state.perf_metrics.record_empty_damage(
                monitor_id,
                scene_assembly_dur,
                render_frame_dur,
                self.compositor.vrr_enabled(),
                u32::try_from(self.snapshot.mode.refresh_mhz).unwrap_or(0),
            );
            // No damage to scan out, so no VBlank will fire; deliver pending frame callbacks
            // and signal FIFO / commit-timing barriers now so clients never stall.
            render::send_output_frame_callbacks(state, monitor_id, layout.as_deref(), elapsed);
            let now = state.clock.now().into();
            render::signal_output_commit_barriers(state, monitor_id, layout.as_deref(), now);
            state.flush_x11_coalesced_configures();
            return RenderQueueOutcome::Skipped;
        }

        let scanned_out = matches!(
            render_result.primary_element,
            PrimaryPlaneElement::Element(_)
        );
        let overlay_scanned_out = !render_result.overlay_elements.is_empty();
        if scanned_out != self.direct_scanout_active {
            self.direct_scanout_active = scanned_out;
            info!(
                output = %self.connector_name,
                active = scanned_out,
                "fullscreen primary-plane direct scanout state changed"
            );
        }

        let feedback = render::take_output_presentation_feedback(
            state,
            monitor_id,
            layout.as_deref(),
            &render_result.states,
        );

        // Wait on the primary swapchain sync fence when Smithay indicates explicit sync is
        // required (e.g. multi-GPU or drivers lacking implicit dma-buf synchronization).
        let sync_start = Instant::now();
        let mut sync_wait_dur = Duration::ZERO;
        if render_result.needs_sync()
            && let PrimaryPlaneElement::Swapchain(ref element) = render_result.primary_element
        {
            if let Err(err) = element.sync.wait() {
                warn!(
                    output = %self.connector_name,
                    "primary swapchain sync wait interrupted: {err}"
                );
            }
            sync_wait_dur = sync_start.elapsed();
        }

        let queue_start = Instant::now();
        match self.compositor.queue_frame(feedback) {
            Ok(()) => {
                let queue_done = Instant::now();
                let queue_frame_dur = queue_done.saturating_duration_since(queue_start);
                self.consecutive_context_lost = 0;
                self.vblank_state.on_frame_queued();
                let total_cpu_render =
                    scene_assembly_dur + render_frame_dur + sync_wait_dur + queue_frame_dur;
                self.frame_scheduler.on_frame_queued(
                    queue_done,
                    total_cpu_render,
                    self.snapshot.mode.refresh_mhz,
                    self.compositor.vrr_enabled(),
                );
                state.perf_metrics.record_frame_queued(
                    monitor_id,
                    QueuedFrameSample {
                        render_start: assembly_start,
                        queue_done,
                        scene_assembly: scene_assembly_dur,
                        render_frame: render_frame_dur,
                        queue_frame: queue_frame_dur,
                        sync_wait: sync_wait_dur,
                        primary_scanout: scanned_out,
                        overlay_scanout: overlay_scanned_out,
                        vrr_active: self.compositor.vrr_enabled(),
                        refresh_mhz: u32::try_from(self.snapshot.mode.refresh_mhz).unwrap_or(0),
                    },
                );
                RenderQueueOutcome::Queued
            }
            Err(err) => {
                let swap_err = SwapBuffersError::from(err);
                let outcome = classify_queue_frame_error(&swap_err);
                match &swap_err {
                    SwapBuffersError::TemporaryFailure(inner) => {
                        debug!(
                            output = %self.connector_name,
                            "temporary queue_frame failure (e.g. VT switch / EBUSY): {inner}"
                        );
                        self.compositor.reset_buffer_ages();
                        outcome
                    }
                    SwapBuffersError::ContextLost(inner) => {
                        error!(
                            output = %self.connector_name,
                            "DRM/EGL context lost during queue_frame: {inner}"
                        );
                        self.consecutive_context_lost =
                            self.consecutive_context_lost.saturating_add(1);
                        let reset_failed = if let Err(reset_err) = self.compositor.reset_state() {
                            warn!(
                                output = %self.connector_name,
                                "DrmCompositor::reset_state after ContextLost failed: {reset_err}"
                            );
                            true
                        } else {
                            false
                        };
                        self.compositor.reset_buffers();
                        self.vblank_state.reset();
                        if let Some(mid) = self.monitor_id() {
                            state.perf_metrics.reset_in_flight(mid);
                        }
                        if reset_failed
                            || self.consecutive_context_lost >= CONSECUTIVE_CONTEXT_LOST_ESCALATION
                        {
                            RenderQueueOutcome::ContextLost
                        } else {
                            RenderQueueOutcome::RetryNeeded
                        }
                    }
                    SwapBuffersError::AlreadySwapped => {
                        debug!(output = %self.connector_name, "frame already swapped");
                        outcome
                    }
                }
            }
        }
    }

    /// Render a mirrored/cloned CRTC by scaling `source_name`'s scene into this CRTC's physical
    /// mode with aspect-ratio-preserving letterboxing/pillarboxing (and full session-lock parity),
    /// using the persistent offscreen `MirrorRenderCache` + `MultiRenderer` pipeline.
    fn render_and_queue_mirror(
        &mut self,
        renderer: &mut LeafMultiRenderer<'_, '_>,
        primary_allocator: Option<&mut GbmAllocator<DrmDeviceFd>>,
        primary_render_node: DrmNode,
        state: &mut LeafState,
        cursor_cache: &mut CursorThemeCache,
        source_name: &str,
    ) -> RenderQueueOutcome {
        let mode_size = (
            self.snapshot.mode.width.max(1),
            self.snapshot.mode.height.max(1),
        );
        let oriented = output_config::transformed_physical_size(mode_size, self.snapshot.transform);
        let mirror_phys: Size<i32, Physical> = Size::from((oriented.0.max(1), oriented.1.max(1)));

        let elements = match state.monitor_id_by_name(source_name) {
            Some(source_mid) => render::assemble_mirror_output_elements_multigpu(
                renderer,
                primary_allocator,
                primary_render_node,
                state,
                source_mid,
                mirror_phys,
                cursor_cache,
                &mut self.mirror_cache,
            ),
            None => {
                self.mirror_cache = None;
                Vec::new()
            }
        };

        let clear_color = Color32F::new(0.0, 0.0, 0.0, 1.0);
        let render_result = match self.compositor.render_frame(
            renderer,
            &elements,
            clear_color,
            FrameFlags::empty(),
        ) {
            Ok(res) => res,
            Err(err) => {
                let err_msg = err.to_string();
                let outcome = classify_render_frame_error(err);
                match outcome {
                    RenderQueueOutcome::ContextLost => {
                        error!(
                            output = %self.connector_name,
                            source = %source_name,
                            "DRM/EGL context lost during mirror render_frame: {err_msg}"
                        );
                    }
                    RenderQueueOutcome::RetryNeeded => {
                        debug!(
                            output = %self.connector_name,
                            source = %source_name,
                            "transient mirror render_frame failure: {err_msg}"
                        );
                    }
                    RenderQueueOutcome::Skipped | RenderQueueOutcome::Queued => {
                        warn!(
                            output = %self.connector_name,
                            source = %source_name,
                            "mirror DrmCompositor::render_frame failed: {err_msg}"
                        );
                    }
                }
                return outcome;
            }
        };

        if render_result.is_empty {
            return RenderQueueOutcome::Skipped;
        }

        if render_result.needs_sync()
            && let PrimaryPlaneElement::Swapchain(ref element) = render_result.primary_element
            && let Err(err) = element.sync.wait()
        {
            warn!(
                output = %self.connector_name,
                "mirror primary swapchain sync wait interrupted: {err}"
            );
        }

        match self.compositor.queue_frame(None) {
            Ok(()) => {
                self.consecutive_context_lost = 0;
                self.vblank_state.on_frame_queued();
                RenderQueueOutcome::Queued
            }
            Err(err) => {
                let swap_err = SwapBuffersError::from(err);
                let outcome = classify_queue_frame_error(&swap_err);
                match &swap_err {
                    SwapBuffersError::TemporaryFailure(inner) => {
                        debug!(
                            output = %self.connector_name,
                            "temporary mirror queue_frame failure: {inner}"
                        );
                        self.compositor.reset_buffer_ages();
                        outcome
                    }
                    SwapBuffersError::ContextLost(inner) => {
                        error!(
                            output = %self.connector_name,
                            "DRM/EGL context lost during mirror queue_frame: {inner}"
                        );
                        self.consecutive_context_lost =
                            self.consecutive_context_lost.saturating_add(1);
                        let reset_failed = if let Err(reset_err) = self.compositor.reset_state() {
                            warn!(
                                output = %self.connector_name,
                                "mirror DrmCompositor::reset_state after ContextLost failed: {reset_err}"
                            );
                            true
                        } else {
                            false
                        };
                        self.compositor.reset_buffers();
                        self.vblank_state.reset();
                        if let Some(mid) = self.monitor_id() {
                            state.perf_metrics.reset_in_flight(mid);
                        }
                        self.mirror_cache = None;
                        if reset_failed
                            || self.consecutive_context_lost >= CONSECUTIVE_CONTEXT_LOST_ESCALATION
                        {
                            RenderQueueOutcome::ContextLost
                        } else {
                            RenderQueueOutcome::RetryNeeded
                        }
                    }
                    SwapBuffersError::AlreadySwapped => {
                        debug!(output = %self.connector_name, "mirror frame already swapped");
                        outcome
                    }
                }
            }
        }
    }

    /// Mark the in-flight page-flip as submitted on `DrmEvent::VBlank`, deliver
    /// `wp_presentation` feedback and VBlank-paced `wl_surface.frame` callbacks, and return
    /// whether another frame was requested while the flip was in flight.
    pub fn on_vblank(
        &mut self,
        state: &mut LeafState,
        metadata: Option<DrmEventMetadata>,
        elapsed: Duration,
    ) -> bool {
        match self.compositor.frame_submitted() {
            Ok(Some(Some(mut feedback))) => {
                let refresh = presentation_refresh_for_mode(
                    self.snapshot.mode.refresh_mhz,
                    self.compositor.vrr_enabled(),
                );
                let (time, seq, flags) = match metadata {
                    Some(DrmEventMetadata {
                        time: DrmEventTime::Monotonic(tp),
                        sequence,
                    }) if !tp.is_zero() => (
                        Time::<Monotonic>::from(tp),
                        u64::from(sequence),
                        wp_presentation_feedback::Kind::Vsync
                            | wp_presentation_feedback::Kind::HwClock
                            | wp_presentation_feedback::Kind::HwCompletion,
                    ),
                    Some(DrmEventMetadata { sequence, .. }) => (
                        state.clock.now(),
                        u64::from(sequence),
                        wp_presentation_feedback::Kind::Vsync,
                    ),
                    None => (state.clock.now(), 0, wp_presentation_feedback::Kind::Vsync),
                };
                feedback.presented(time, refresh, seq, flags);
            }
            Ok(_) => {}
            Err(err) => {
                warn!(
                    output = %self.connector_name,
                    "DrmCompositor::frame_submitted failed: {err}"
                );
            }
        }

        let needs_redraw = self.vblank_state.on_vblank();
        let now_instant = Instant::now();
        let missed_deadline = self.frame_scheduler.on_vblank(
            now_instant,
            self.snapshot.mode.refresh_mhz,
            self.compositor.vrr_enabled(),
        );
        if let Some(monitor_id) = self.monitor_id() {
            state.perf_metrics.record_vblank(monitor_id, now_instant);
            if missed_deadline {
                state.perf_metrics.record_missed_deadline(monitor_id);
            }
        }
        if self.dpms_on
            && let Some(monitor_id) = self.monitor_id()
        {
            let layout = (!state.is_session_locked())
                .then(|| state.cached_layout(monitor_id))
                .flatten();
            render::send_output_frame_callbacks(state, monitor_id, layout.as_deref(), elapsed);
            let now = state.clock.now().into();
            render::signal_output_commit_barriers(state, monitor_id, layout.as_deref(), now);
            state.flush_x11_coalesced_configures();
        }
        needs_redraw
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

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
        assert!(!desired_vrr_enabled(
            VrrMode::OnDemand,
            VrrSupport::Supported,
            locked
        ));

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
            OutputScanoutState {
                has_ime_popup: true,
                ..unoccluded_fs
            },
            OutputScanoutState {
                has_dnd_icon: true,
                ..unoccluded_fs
            },
            OutputScanoutState::default(),
        ] {
            assert!(!occluded.is_unoccluded_fullscreen());
            assert!(!desired_vrr_enabled(
                VrrMode::OnDemand,
                VrrSupport::Supported,
                occluded
            ));
        }

        // VRR policy matrix (including RequiresModeset guard on OnDemand).
        assert!(!desired_vrr_enabled(
            VrrMode::Off,
            VrrSupport::Supported,
            unoccluded_fs
        ));
        assert!(desired_vrr_enabled(
            VrrMode::On,
            VrrSupport::Supported,
            OutputScanoutState::default()
        ));
        assert!(desired_vrr_enabled(
            VrrMode::On,
            VrrSupport::RequiresModeset,
            OutputScanoutState::default()
        ));
        assert!(!desired_vrr_enabled(
            VrrMode::On,
            VrrSupport::NotSupported,
            unoccluded_fs
        ));
        assert!(desired_vrr_enabled(
            VrrMode::OnDemand,
            VrrSupport::Supported,
            unoccluded_fs
        ));
        assert!(!desired_vrr_enabled(
            VrrMode::OnDemand,
            VrrSupport::RequiresModeset,
            unoccluded_fs
        ));
        assert!(!desired_vrr_enabled(
            VrrMode::OnDemand,
            VrrSupport::NotSupported,
            unoccluded_fs
        ));

        // FrameFlags gating across all 16 combinations of
        // (hw_cursor, primary_scanout, overlay_scanout, skip_cursor_only_updates).
        for use_hw in [false, true] {
            for allow_primary in [false, true] {
                for allow_overlay in [false, true] {
                    for skip_cursor_vrr in [false, true] {
                        let flags = compute_frame_flags(
                            use_hw,
                            allow_primary,
                            allow_overlay,
                            skip_cursor_vrr,
                        );
                        assert_eq!(
                            flags.contains(FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT),
                            use_hw
                        );
                        assert_eq!(
                            flags.contains(FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT),
                            allow_primary
                        );
                        assert_eq!(
                            flags.contains(FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT_ANY),
                            allow_primary
                        );
                        assert_eq!(
                            flags.contains(FrameFlags::ALLOW_OVERLAY_PLANE_SCANOUT),
                            allow_overlay
                        );
                        assert_eq!(
                            flags.contains(FrameFlags::SKIP_CURSOR_ONLY_UPDATES),
                            skip_cursor_vrr
                        );
                        if !use_hw && !allow_primary && !allow_overlay && !skip_cursor_vrr {
                            assert!(flags.is_empty());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn hw_cursor_policy_tolerates_transient_failures_and_resets_on_cursor_change() {
        let mut policy = HwCursorPolicy::new(false);
        assert!(policy.is_enabled());

        policy.sync_cursor_status(&CursorImageStatus::Named(CursorIcon::Default));
        // Two transient failures are tolerated without latching off.
        assert!(!policy.on_hw_fallback_succeeded());
        assert!(policy.is_enabled());
        assert!(!policy.on_hw_fallback_succeeded());
        assert!(policy.is_enabled());

        // A single HW success resets the consecutive failure streak.
        policy.on_hw_success();
        assert!(!policy.on_hw_fallback_succeeded());
        assert!(!policy.on_hw_fallback_succeeded());
        assert!(policy.is_enabled());

        // Third consecutive failure latches HW cursor off.
        assert!(policy.on_hw_fallback_succeeded());
        assert!(!policy.is_enabled());

        // Same cursor status keeps it disabled.
        policy.sync_cursor_status(&CursorImageStatus::Named(CursorIcon::Default));
        assert!(!policy.is_enabled());

        // Changing cursor shape clears the latched failure and re-enables HW cursor.
        policy.sync_cursor_status(&CursorImageStatus::Named(CursorIcon::Pointer));
        assert!(policy.is_enabled());

        // Latch off again, then verify reset() re-enables unless env_disabled is set.
        for _ in 0..HW_CURSOR_MAX_CONSECUTIVE_FAILURES {
            policy.on_hw_fallback_succeeded();
        }
        assert!(!policy.is_enabled());
        policy.reset();
        assert!(policy.is_enabled());

        let mut env_off = HwCursorPolicy::new(true);
        assert!(!env_off.is_enabled());
        env_off.sync_cursor_status(&CursorImageStatus::Named(CursorIcon::Pointer));
        env_off.reset();
        assert!(!env_off.is_enabled());
    }

    #[test]
    fn vrr_policy_tolerates_transient_failures_and_backs_off_without_clearing_capable() {
        let t0 = Instant::now();
        let mut vrr = VrrPolicy::new(VrrSupport::Supported, VrrMode::OnDemand);
        assert!(vrr.is_capable());
        assert!(vrr.can_attempt(t0));

        // First two transient failures do not enter backoff and never clear `capable`.
        assert!(!vrr.on_failure(t0));
        assert!(vrr.is_capable());
        assert!(vrr.can_attempt(t0));
        assert!(!vrr.on_failure(t0));
        assert!(vrr.is_capable());
        assert!(vrr.can_attempt(t0));

        // Success resets failure counter.
        vrr.on_success();
        assert!(!vrr.on_failure(t0));
        assert!(!vrr.on_failure(t0));
        assert!(vrr.can_attempt(t0));

        // Third consecutive failure enters backoff for VRR_RETRY_BACKOFF, keeping `capable = true`.
        assert!(vrr.on_failure(t0));
        assert!(vrr.is_capable());
        assert!(!vrr.can_attempt(t0));
        assert!(!vrr.can_attempt(t0 + Duration::from_secs(4)));
        assert!(vrr.can_attempt(t0 + VRR_RETRY_BACKOFF));

        // reset_backoff() immediately re-enables attempts (e.g. config/mode/VT change).
        assert!(vrr.on_failure(t0) || vrr.on_failure(t0) || vrr.on_failure(t0));
        assert!(!vrr.can_attempt(t0));
        vrr.reset_backoff();
        assert!(vrr.is_capable());
        assert!(vrr.can_attempt(t0));
    }

    #[test]
    fn vblank_and_redraw_requested_coalesce_without_phantom_double_render() {
        // Simulate the loop turn where a redraw was requested while WaitingForVBlank,
        // and then both VBlank and another client commit arrive before flush_redraws.
        let mut vb = VBlankState::Idle;
        let mut redraw_requested: HashSet<u32> = HashSet::new();
        let mon = 1u32;

        // Frame 1 renders and queues flip.
        assert!(vb.request_redraw());
        vb.on_frame_queued();
        assert_eq!(vb, VBlankState::WaitingForVBlank);

        // Commit arrives while flip is in flight -> flush_redraws marks RedrawPending.
        assert!(!vb.request_redraw());
        assert_eq!(vb, VBlankState::RedrawPending);

        // In the next loop turn:
        // 1. A client commit inserts `mon` into `redraw_requested`.
        redraw_requested.insert(mon);
        // 2. DrmEvent::VBlank arrives: on_vblank() transitions to Idle and inserts `mon` into
        //    `redraw_requested` instead of calling render_crtc directly.
        if vb.on_vblank() {
            redraw_requested.insert(mon);
        }
        assert_eq!(vb, VBlankState::Idle);
        assert_eq!(redraw_requested.len(), 1);

        // 3. Single flush_redraws pass drains `redraw_requested` and renders exactly once,
        //    leaving VBlankState in WaitingForVBlank (NOT RedrawPending).
        let mut renders = 0usize;
        for _ in redraw_requested.drain() {
            if vb.request_redraw() {
                renders += 1;
                vb.on_frame_queued();
            }
        }
        assert_eq!(renders, 1);
        assert_eq!(vb, VBlankState::WaitingForVBlank);

        // Next VBlank with no new commits returns false (no phantom extra render).
        assert!(!vb.on_vblank());
        assert_eq!(vb, VBlankState::Idle);
    }

    #[test]
    fn tearing_allowed_policy_enforces_opt_in_fullscreen_and_lock_exclusion() {
        let eligible = OutputScanoutState {
            has_fullscreen_window: true,
            fullscreen_requests_async_flip: true,
            ..OutputScanoutState::default()
        };

        // Strictly opt-in: disabled unless output `allow-tearing` is `#true`.
        assert!(!eligible.tearing_allowed(false));
        assert!(eligible.tearing_allowed(true));

        // Client must explicitly request `PresentationHint::Async`.
        let vsync_client = OutputScanoutState {
            fullscreen_requests_async_flip: false,
            ..eligible
        };
        assert!(!vsync_client.tearing_allowed(true));

        // Session lock and any fullscreen occlusion unconditionally forbid tearing.
        for blocked in [
            OutputScanoutState {
                session_locked: true,
                ..eligible
            },
            OutputScanoutState {
                has_fullscreen_window: false,
                ..eligible
            },
            OutputScanoutState {
                has_above_fullscreen_floating: true,
                ..eligible
            },
            OutputScanoutState {
                has_overlay_layer: true,
                ..eligible
            },
            OutputScanoutState {
                has_override_redirect: true,
                ..eligible
            },
            OutputScanoutState {
                has_fullscreen_popups: true,
                ..eligible
            },
            OutputScanoutState {
                has_ime_popup: true,
                ..eligible
            },
            OutputScanoutState {
                has_dnd_icon: true,
                ..eligible
            },
        ] {
            assert!(!blocked.tearing_allowed(true));
        }
    }

    #[test]
    fn queue_frame_error_retry_semantics_for_independent_and_mirror_crtcs() {
        use std::io;

        let temp_err = SwapBuffersError::TemporaryFailure(Box::new(io::Error::new(
            io::ErrorKind::WouldBlock,
            "EBUSY",
        )));
        assert_eq!(
            classify_queue_frame_error(&temp_err),
            RenderQueueOutcome::RetryNeeded
        );

        let lost_err = SwapBuffersError::ContextLost(Box::new(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "EGL_CONTEXT_LOST",
        )));
        assert_eq!(
            classify_queue_frame_error(&lost_err),
            RenderQueueOutcome::ContextLost
        );

        assert_eq!(
            classify_queue_frame_error(&SwapBuffersError::AlreadySwapped),
            RenderQueueOutcome::Skipped
        );

        // Verify OutputSurfaceRole keeps clean value-type derives and mirror retry routing.
        let mirror_role = OutputSurfaceRole::Mirror {
            source_name: "eDP-1".to_string(),
        };
        assert_eq!(mirror_role.clone(), mirror_role);
        let mut mirror_redraw_pending: HashSet<&str> = HashSet::new();
        if classify_queue_frame_error(&temp_err) == RenderQueueOutcome::RetryNeeded {
            mirror_redraw_pending.insert("HDMI-A-1");
        }
        assert!(mirror_redraw_pending.contains("HDMI-A-1"));
    }

    #[test]
    fn overlay_scanout_policy_fallback_latch_and_reset() {
        // Opt-in disabled by default when not configured.
        let default_off = OverlayScanoutPolicy::new(false, false);
        assert!(!default_off.is_enabled());
        assert!(!default_off.is_configured());

        // Env kill-switch (`LEAF_NO_OVERLAY_SCANOUT`) overrides configured opt-in.
        let mut env_off = OverlayScanoutPolicy::new(true, true);
        assert!(!env_off.is_enabled());
        env_off.reset();
        assert!(!env_off.is_enabled());

        // Configured opt-in tolerates transient failures, resets streak on success,
        // and latches off on the 3rd consecutive failure.
        let mut policy = OverlayScanoutPolicy::new(false, true);
        assert!(policy.is_enabled());
        assert!(!policy.on_overlay_fallback_succeeded());
        assert!(policy.is_enabled());
        assert!(!policy.on_overlay_fallback_succeeded());
        assert!(policy.is_enabled());

        policy.on_overlay_success();
        assert!(!policy.on_overlay_fallback_succeeded());
        assert!(!policy.on_overlay_fallback_succeeded());
        assert!(policy.is_enabled());

        // Third consecutive failure latches off.
        assert!(policy.on_overlay_fallback_succeeded());
        assert!(!policy.is_enabled());
        // Already latched off -> subsequent call returns false.
        assert!(!policy.on_overlay_fallback_succeeded());
        assert!(!policy.is_enabled());

        // Mode switch / VT activate / GPU reset recovery clears latch.
        policy.reset();
        assert!(policy.is_enabled());

        // Latch again, then toggle configured off and back on via live reload.
        for _ in 0..3 {
            let _ = policy.on_overlay_fallback_succeeded();
        }
        assert!(!policy.is_enabled());
        policy.set_configured(false);
        assert!(!policy.is_enabled());
        assert!(!policy.is_configured());
        policy.set_configured(true);
        assert!(policy.is_enabled());
        assert!(policy.is_configured());
    }

    #[test]
    fn desired_vrr_enabled_respects_content_type_heuristics() {
        use wp_content_type_v1::Type;

        let fullscreen = OutputScanoutState {
            has_fullscreen_window: true,
            ..OutputScanoutState::default()
        };
        let windowed = OutputScanoutState::default();

        // Fullscreen unoccluded enables VRR for None/Game/Video, but suppresses VRR for Photo.
        assert!(desired_vrr_enabled(
            VrrMode::OnDemand,
            VrrSupport::Supported,
            fullscreen
        ));
        assert!(desired_vrr_enabled(
            VrrMode::OnDemand,
            VrrSupport::Supported,
            OutputScanoutState {
                content_type: Type::Game,
                ..fullscreen
            }
        ));
        assert!(desired_vrr_enabled(
            VrrMode::OnDemand,
            VrrSupport::Supported,
            OutputScanoutState {
                content_type: Type::Video,
                ..fullscreen
            }
        ));
        assert!(!desired_vrr_enabled(
            VrrMode::OnDemand,
            VrrSupport::Supported,
            OutputScanoutState {
                content_type: Type::Photo,
                ..fullscreen
            }
        ));

        // Windowed (non-fullscreen) surfaces enable VRR when advertising Game or Video,
        // and stay off for Photo or None.
        assert!(desired_vrr_enabled(
            VrrMode::OnDemand,
            VrrSupport::Supported,
            OutputScanoutState {
                content_type: Type::Game,
                ..windowed
            }
        ));
        assert!(desired_vrr_enabled(
            VrrMode::OnDemand,
            VrrSupport::Supported,
            OutputScanoutState {
                content_type: Type::Video,
                ..windowed
            }
        ));
        assert!(!desired_vrr_enabled(
            VrrMode::OnDemand,
            VrrSupport::Supported,
            OutputScanoutState {
                content_type: Type::Photo,
                ..windowed
            }
        ));
        assert!(!desired_vrr_enabled(
            VrrMode::OnDemand,
            VrrSupport::Supported,
            windowed
        ));

        // Session lock and non-seamless/non-VRR-capable outputs always disable VRR under OnDemand.
        assert!(!desired_vrr_enabled(
            VrrMode::OnDemand,
            VrrSupport::Supported,
            OutputScanoutState {
                session_locked: true,
                content_type: Type::Game,
                ..fullscreen
            }
        ));
        assert!(!desired_vrr_enabled(
            VrrMode::OnDemand,
            VrrSupport::RequiresModeset,
            OutputScanoutState {
                content_type: Type::Game,
                ..fullscreen
            }
        ));
        assert!(!desired_vrr_enabled(
            VrrMode::OnDemand,
            VrrSupport::NotSupported,
            OutputScanoutState {
                content_type: Type::Game,
                ..fullscreen
            }
        ));
    }

    #[test]
    fn fallback_ladder_only_credits_overlay_on_attempt_two_recovery() {
        let mut overlay = OverlayScanoutPolicy::new(false, true);
        let mut hw_cursor = HwCursorPolicy::new(false);

        // Scenario A: Primary-plane scanout fails (Attempts 1 and 2 fail, Attempt 3 succeeds).
        // Even across 5 consecutive frames, overlay scanout MUST NOT be latched off because
        // Attempt 2 (dropping only overlay) failed too — primary-plane rejection caused it.
        for _ in 0..5 {
            let mut seen_flags = Vec::new();
            let res = run_frame_fallback_ladder(
                "DP-1",
                &mut overlay,
                &mut hw_cursor,
                true,
                true,
                true,
                false,
                |flags| {
                    seen_flags.push(flags);
                    if flags.contains(FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT) {
                        Err("primary plane rejected")
                    } else {
                        Ok(())
                    }
                },
            );
            assert!(res.is_ok());
            assert_eq!(seen_flags.len(), 3);
            assert!(
                overlay.is_enabled(),
                "Attempt 3 recovery must not latch overlay off"
            );
            assert!(hw_cursor.is_enabled());
        }

        // Scenario B: Overlay-plane scanout fails while primary plane works (Attempt 1 fails,
        // Attempt 2 succeeds). After 3 consecutive Attempt 2 recoveries, overlay latches off.
        for frame in 0..3 {
            let res = run_frame_fallback_ladder(
                "DP-1",
                &mut overlay,
                &mut hw_cursor,
                true,
                true,
                true,
                false,
                |flags| {
                    if flags.contains(FrameFlags::ALLOW_OVERLAY_PLANE_SCANOUT) {
                        Err("overlay plane rejected")
                    } else {
                        Ok(())
                    }
                },
            );
            assert!(res.is_ok());
            if frame < 2 {
                assert!(overlay.is_enabled());
            } else {
                assert!(
                    !overlay.is_enabled(),
                    "3rd consecutive Attempt 2 recovery must latch overlay off"
                );
            }
        }
    }

    #[test]
    fn vblank_throttle_delay_calculation() {
        // 60 Hz => period = 16_666_666 ns, half_period = 8_333_333 ns.
        let refresh_60hz = 60_000;
        let expected_period = Duration::from_nanos(1_000_000_000_000u64 / 60_000);
        let expected_half = expected_period / 2;

        // First VBlank (no previous timestamp) fires immediately.
        assert_eq!(
            compute_vblank_throttle_delay(
                None,
                VBlankTimestamp::Hardware(Duration::from_millis(100)),
                refresh_60hz
            ),
            None
        );

        // Sub-half-period VBlank defers by `refresh / 2 - elapsed`.
        let last = VBlankTimestamp::Hardware(Duration::from_millis(100));
        let elapsed = Duration::from_millis(2);
        assert_eq!(
            compute_vblank_throttle_delay(
                Some(last),
                VBlankTimestamp::Hardware(Duration::from_millis(100) + elapsed),
                refresh_60hz
            ),
            Some(expected_half - elapsed)
        );

        // Zero elapsed (back-to-back spurious VBlank) defers by full `refresh / 2`.
        assert_eq!(
            compute_vblank_throttle_delay(Some(last), last, refresh_60hz),
            Some(expected_half)
        );

        // Exactly half-period or normal period fires immediately.
        assert_eq!(
            compute_vblank_throttle_delay(
                Some(last),
                VBlankTimestamp::Hardware(Duration::from_millis(100) + expected_half),
                refresh_60hz
            ),
            None
        );
        assert_eq!(
            compute_vblank_throttle_delay(
                Some(last),
                VBlankTimestamp::Hardware(Duration::from_millis(100) + expected_period),
                refresh_60hz
            ),
            None
        );

        // Simulated main-thread stall: CPU dispatch of VBlank N is delayed by 12 ms so CPU
        // elapsed between N and N+1 is only 4.6 ms (< 8.33 ms half-period), but hardware
        // timestamps are a full 16.67 ms apart -> must NOT falsely throttle!
        let hw_n = vblank_timestamp_from_metadata(
            Some(&DrmEventMetadata {
                sequence: 1,
                time: DrmEventTime::Monotonic(Duration::from_millis(1000)),
            }),
            Duration::from_millis(1012),
        );
        let hw_n1 = vblank_timestamp_from_metadata(
            Some(&DrmEventMetadata {
                sequence: 2,
                time: DrmEventTime::Monotonic(Duration::from_millis(1000) + expected_period),
            }),
            Duration::from_millis(1016),
        );
        assert_eq!(
            compute_vblank_throttle_delay(Some(hw_n), hw_n1, refresh_60hz),
            None
        );

        // Mismatched clock domains (Hardware vs Cpu) never spuriously throttle.
        assert_eq!(
            compute_vblank_throttle_delay(
                Some(VBlankTimestamp::Hardware(Duration::from_millis(1000))),
                VBlankTimestamp::Cpu(Duration::from_millis(100)),
                refresh_60hz
            ),
            None
        );

        // Zero or negative/unknown refresh rate never panics and fires immediately.
        assert_eq!(compute_vblank_throttle_delay(Some(last), last, 0), None);
        assert_eq!(
            compute_vblank_throttle_delay(Some(last), last, -60_000),
            None
        );
    }

    #[test]
    fn frame_scheduler_late_latches_fixed_refresh_and_bypasses_vrr() {
        let refresh_120hz = 120_000;
        let period = Duration::from_nanos(1_000_000_000_000u64 / 120_000);
        let t0 = Instant::now();

        let mut sched = FrameScheduler::new(MaxRenderTime::Auto);
        // Before first VBlank, renders immediately to establish phase.
        assert_eq!(
            sched.plan_render(t0, refresh_120hz, false, false),
            RenderScheduleDecision::RenderNow
        );

        // Record VBlank at t0.
        assert!(!sched.on_vblank(t0, refresh_120hz, false));

        // 1 ms after VBlank on fixed refresh -> waits until next_vblank - effective_deadline.
        let early = t0 + Duration::from_millis(1);
        let decision = sched.plan_render(early, refresh_120hz, false, false);
        let RenderScheduleDecision::WaitUntil(deadline) = decision else {
            panic!("expected WaitUntil on early fixed-refresh commit, got {decision:?}");
        };
        let expected_deadline = t0 + period - sched.effective_deadline(period);
        assert_eq!(deadline, expected_deadline);

        // Once inside the render window (at or past deadline), renders immediately.
        assert_eq!(
            sched.plan_render(deadline, refresh_120hz, false, false),
            RenderScheduleDecision::RenderNow
        );

        // Under VRR, client/scene commits bypass late-latching completely (render immediately even
        // 100us after VBlank), while cursor-only redraws coalesce until the pre-VBlank deadline so
        // pointer motion does not lock out an actively pacing client.
        assert_eq!(
            sched.plan_render(t0 + Duration::from_micros(100), refresh_120hz, true, false),
            RenderScheduleDecision::RenderNow
        );
        assert_eq!(
            sched.plan_render(t0 + Duration::from_micros(100), refresh_120hz, true, true),
            RenderScheduleDecision::WaitUntil(expected_deadline)
        );
        assert_eq!(
            sched.plan_render(deadline, refresh_120hz, true, true),
            RenderScheduleDecision::RenderNow
        );

        // MaxRenderTime::Off disables late-latching on fixed refresh and VRR cursor updates too.
        sched.policy = MaxRenderTime::Off;
        assert_eq!(
            sched.plan_render(early, refresh_120hz, false, false),
            RenderScheduleDecision::RenderNow
        );
        assert_eq!(
            sched.plan_render(early, refresh_120hz, true, true),
            RenderScheduleDecision::RenderNow
        );

        // MaxRenderTime::FixedMs(3) schedules exactly 3 ms before next VBlank.
        sched.policy = MaxRenderTime::FixedMs(3);
        assert_eq!(
            sched.plan_render(early, refresh_120hz, false, false),
            RenderScheduleDecision::WaitUntil(t0 + period - Duration::from_millis(3))
        );
    }

    #[test]
    fn frame_scheduler_widens_headroom_on_missed_deadline_and_decays() {
        let refresh_120hz = 120_000;
        let period = Duration::from_nanos(1_000_000_000_000u64 / 120_000);
        let t0 = Instant::now();

        let mut sched = FrameScheduler::new(MaxRenderTime::Auto);
        sched.on_vblank(t0, refresh_120hz, false);
        let base_deadline = sched.effective_deadline(period);

        // Queue a frame expecting VBlank at t0 + period, but VBlank arrives 2 periods late -> missed!
        sched.on_frame_queued(
            t0 + Duration::from_millis(6),
            Duration::from_millis(2),
            refresh_120hz,
            false,
        );
        assert!(sched.on_vblank(t0 + period * 2, refresh_120hz, false));
        let widened = sched.effective_deadline(period);
        assert!(widened > base_deadline);

        // 30 consecutive clean frames decay the penalty step back down.
        let mut cursor = t0 + period * 2;
        for _ in 0..CLEAN_FRAMES_PER_DECAY {
            sched.on_frame_queued(
                cursor + Duration::from_millis(5),
                Duration::from_millis(2),
                refresh_120hz,
                false,
            );
            cursor += period;
            assert!(!sched.on_vblank(cursor, refresh_120hz, false));
        }
        assert!(sched.effective_deadline(period) < widened);

        // Sporadic commit arriving after a multi-period idle gap (e.g. 37 ms at 120 Hz) must not
        // falsely count as a missed deadline due to projected CPU phase drift.
        let idle_queue = cursor + period * 4 + Duration::from_millis(2);
        sched.on_frame_queued(idle_queue, Duration::from_millis(2), refresh_120hz, false);
        assert!(!sched.on_vblank(idle_queue + period, refresh_120hz, false));
    }
}
