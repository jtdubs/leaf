//! Wayland `wl_surface.frame` callback delivery and `wp_presentation` feedback collection.

use std::collections::HashSet;
use std::time::Duration;

use leaf_core::{LayoutMode, LeafContent, MonitorId, Rect, WindowId, WorkspaceLayout};
use smithay::backend::renderer::element::RenderElementStates;
use smithay::desktop::utils::{
    OutputPresentationFeedback, send_dmabuf_feedback_surface_tree, send_frames_surface_tree,
    surface_presentation_feedback_flags_from_states, take_presentation_feedback_surface_tree,
};
use smithay::desktop::{self, PopupManager};
use smithay::input::pointer::CursorImageStatus;
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::IsAlive;
use smithay::wayland::compositor::SurfaceData;
use smithay::wayland::dmabuf::DmabufFeedback;
use smithay::wayland::shell::wlr_layer::Layer as WlrLayer;

use crate::handlers::input_method;
use crate::render::cursor;
use crate::render::geometry::rects_intersect;
use crate::state::{LeafState, ManagedWindow};

/// Fallback frame callback throttle interval for occluded, unviewed, or DPMS-off windows (~1 Hz).
const OCCLUDED_FRAME_THROTTLE: Duration = Duration::from_millis(950);
/// Overdue threshold before fallback delivery fires for a window visible on an active output.
const VISIBLE_OVERDUE_FRAME_THROTTLE: Duration = Duration::from_millis(100);

/// Invoke `f` for every window ID currently visible in `layout` (excluding windows occluded
/// by fullscreen or monocle mode).
fn for_each_visible_window(layout: &WorkspaceLayout, mut f: impl FnMut(WindowId)) {
    if let Some((fs_wid, _)) = layout.fullscreen {
        f(fs_wid);
        for fl in &layout.floating {
            if fl.above_fullscreen {
                f(fl.window_id);
            }
        }
    } else {
        for fl in &layout.floating {
            f(fl.window_id);
        }
        if let Some((monocle_wid, _)) = layout.monocle_window {
            f(monocle_wid);
        } else {
            for leaf in &layout.leaves {
                if let LeafContent::Window(wid) = leaf.content {
                    f(wid);
                }
            }
        }
    }
}

/// Returns `true` if any mapped window is currently occluded (by fullscreen or monocle),
/// on an unviewed workspace, or on a monitor that is not actively scanning out (e.g. DPMS-off).
///
/// Zero-allocation check used to gate the 1 Hz fallback frame callback timer so idle
/// sessions with all windows visible sleep completely without periodic wakeups.
#[must_use]
pub fn has_occluded_or_unviewed_windows(
    state: &LeafState,
    is_monitor_active: impl Fn(MonitorId) -> bool,
) -> bool {
    if state.mapped_windows.is_empty() {
        return false;
    }

    for &wid in state.mapped_windows.keys() {
        let Some(win) = state.core.windows.get(wid) else {
            continue;
        };
        let Some(ws_id) = win.workspace else {
            return true;
        };
        let active_mon = state
            .core
            .monitors
            .iter()
            .find(|&(mid, m)| m.active_workspace == ws_id && is_monitor_active(mid));
        if active_mon.is_none() {
            return true;
        }
        let Some(ws) = state.core.workspaces.get(ws_id) else {
            continue;
        };
        if let Some(fs_wid) = ws.fullscreen {
            let above_fs = win.floating && win.meta.transient_for == Some(fs_wid);
            if wid != fs_wid && !above_fs {
                return true;
            }
        } else if !win.floating
            && ws.layout == LayoutMode::Monocle
            && state.core.derived_monocle_window(ws_id) != Some(wid)
        {
            return true;
        }
    }
    false
}

/// Collect committed `wp_presentation_feedback` callbacks from all visible surfaces on
/// `monitor_id` (session lock surface when locked, or visible windows + popups, intersecting
/// X11 override-redirect windows, and visible layer-shell surfaces when unlocked).
///
/// Uses [`surface_presentation_feedback_flags_from_states`] so surfaces scanned out directly
/// onto hardware planes automatically receive `wp_presentation_feedback::Kind::ZeroCopy`.
#[must_use]
pub fn take_output_presentation_feedback(
    state: &LeafState,
    monitor_id: MonitorId,
    layout: Option<&WorkspaceLayout>,
    states: &RenderElementStates,
) -> Option<OutputPresentationFeedback> {
    let output = state.outputs.get(&monitor_id)?;
    let mut output_feedback = OutputPresentationFeedback::new(output);
    let primary_output = |_: &WlSurface, _: &SurfaceData| Some(output.clone());
    let feedback_flags = |surface: &WlSurface, _: &SurfaceData| {
        surface_presentation_feedback_flags_from_states(surface, None, states)
    };

    if state.is_session_locked() {
        if let Some(lock_surface) = state.lock_surface_for_output(output) {
            take_presentation_feedback_surface_tree(
                lock_surface.wl_surface(),
                &mut output_feedback,
                primary_output,
                feedback_flags,
            );
        }
        return Some(output_feedback);
    }

    if let Some(layout) = layout {
        for_each_visible_window(layout, |wid| {
            if let Some(window) = state.mapped_windows.get(&wid) {
                take_window_presentation_feedback(window, &mut output_feedback, output, states);
            }
        });
    }

    if let Some(monitor) = state.core.monitors.get(monitor_id) {
        let monitor_geometry = monitor.geometry;
        for x11 in &state.override_redirect_windows {
            if !x11.alive() || !x11.is_mapped() {
                continue;
            }
            let geo = x11.last_configure();
            let x11_rect = Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h);
            if !rects_intersect(x11_rect, monitor_geometry) {
                continue;
            }
            if let Some(surface) = x11.wl_surface() {
                take_presentation_feedback_surface_tree(
                    &surface,
                    &mut output_feedback,
                    primary_output,
                    feedback_flags,
                );
            }
        }
    }

    {
        let is_fullscreen = layout.is_some_and(|l| l.fullscreen.is_some());
        let map = desktop::layer_map_for_output(output);
        for layer in map.layers() {
            if is_fullscreen && layer.layer() != WlrLayer::Overlay {
                continue;
            }
            layer.take_presentation_feedback(&mut output_feedback, primary_output, feedback_flags);
        }
    }

    for popup in &state.ime_popups {
        if input_method::resolve_ime_popup_placement(state, popup, monitor_id).is_some() {
            take_presentation_feedback_surface_tree(
                popup.wl_surface(),
                &mut output_feedback,
                primary_output,
                feedback_flags,
            );
        }
    }

    Some(output_feedback)
}

fn take_window_presentation_feedback(
    window: &ManagedWindow,
    output_feedback: &mut OutputPresentationFeedback,
    output: &Output,
    states: &RenderElementStates,
) {
    let Some(surface) = window.wl_surface() else {
        return;
    };
    let primary_output = |_: &WlSurface, _: &SurfaceData| Some(output.clone());
    let feedback_flags = |s: &WlSurface, _: &SurfaceData| {
        surface_presentation_feedback_flags_from_states(s, None, states)
    };
    take_presentation_feedback_surface_tree(
        &surface,
        output_feedback,
        primary_output,
        feedback_flags,
    );
    if window.toplevel().is_some() {
        for (popup, _) in PopupManager::popups_for_surface(&surface) {
            take_presentation_feedback_surface_tree(
                popup.wl_surface(),
                output_feedback,
                primary_output,
                feedback_flags,
            );
        }
    }
}

/// Send per-surface `zwp_linux_dmabuf_v1` feedback tranches to all visible surfaces on
/// `monitor_id` (session lock surface when locked, or visible windows + popups, intersecting
/// X11 override-redirect windows, visible layer-shell surfaces, and IME popups when unlocked).
///
/// Smithay's `SurfaceDmabufFeedbackState::set_feedback` deduplicates unchanged feedback, so
/// calling this during output render is a no-op unless a window moves across GPUs or GPU
/// hotplug refreshes the feedback tranches.
pub fn send_output_dmabuf_feedback(
    state: &LeafState,
    monitor_id: MonitorId,
    layout: Option<&WorkspaceLayout>,
    feedback: &DmabufFeedback,
) {
    let Some(output) = state.outputs.get(&monitor_id) else {
        return;
    };
    let primary_output = |_: &WlSurface, _: &SurfaceData| Some(output.clone());
    let select_feedback = |_: &WlSurface, _: &SurfaceData| feedback;

    if state.is_session_locked() {
        if let Some(lock_surface) = state.lock_surface_for_output(output) {
            send_dmabuf_feedback_surface_tree(
                lock_surface.wl_surface(),
                output,
                primary_output,
                select_feedback,
            );
        }
        return;
    }

    if let Some(layout) = layout {
        for_each_visible_window(layout, |wid| {
            if let Some(window) = state.mapped_windows.get(&wid) {
                send_window_dmabuf_feedback(window, output, feedback);
            }
        });
    }

    if let Some(monitor) = state.core.monitors.get(monitor_id) {
        let monitor_geometry = monitor.geometry;
        for x11 in &state.override_redirect_windows {
            if !x11.alive() || !x11.is_mapped() {
                continue;
            }
            let geo = x11.last_configure();
            let x11_rect = Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h);
            if !rects_intersect(x11_rect, monitor_geometry) {
                continue;
            }
            if let Some(surface) = x11.wl_surface() {
                send_dmabuf_feedback_surface_tree(
                    &surface,
                    output,
                    primary_output,
                    select_feedback,
                );
            }
        }
    }

    {
        let is_fullscreen = layout.is_some_and(|l| l.fullscreen.is_some());
        let map = desktop::layer_map_for_output(output);
        for layer in map.layers() {
            if is_fullscreen && layer.layer() != WlrLayer::Overlay {
                continue;
            }
            layer.send_dmabuf_feedback(output, primary_output, select_feedback);
        }
    }

    for popup in &state.ime_popups {
        if input_method::resolve_ime_popup_placement(state, popup, monitor_id).is_some() {
            send_dmabuf_feedback_surface_tree(
                popup.wl_surface(),
                output,
                primary_output,
                select_feedback,
            );
        }
    }
}

fn send_window_dmabuf_feedback(window: &ManagedWindow, output: &Output, feedback: &DmabufFeedback) {
    let Some(surface) = window.wl_surface() else {
        return;
    };
    let primary_output = |_: &WlSurface, _: &SurfaceData| Some(output.clone());
    let select_feedback = |_: &WlSurface, _: &SurfaceData| feedback;
    send_dmabuf_feedback_surface_tree(&surface, output, primary_output, select_feedback);
    if window.toplevel().is_some() {
        for (popup, _) in PopupManager::popups_for_surface(&surface) {
            send_dmabuf_feedback_surface_tree(
                popup.wl_surface(),
                output,
                primary_output,
                select_feedback,
            );
        }
    }
}

/// Send `wl_surface.frame` callbacks to all visible windows, mapped layer-shell surfaces
/// (and their popups), and any active client cursor surface on `monitor_id`.
///
/// When session-locked, only the output's active `lock_surface` and cursor surface receive
/// frame callbacks. When a fullscreen window is active, non-`Overlay` layer surfaces are
/// occluded and skipped.
pub fn send_output_frame_callbacks(
    state: &LeafState,
    monitor_id: MonitorId,
    layout: Option<&WorkspaceLayout>,
    elapsed: Duration,
) {
    let Some(output) = state.outputs.get(&monitor_id) else {
        return;
    };

    if state.is_session_locked() {
        if let Some(lock_surface) = state.lock_surface_for_output(output) {
            send_frames_surface_tree(
                lock_surface.wl_surface(),
                output,
                elapsed,
                Some(Duration::ZERO),
                |_, _| Some(output.clone()),
            );
        }
        if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status
            && cursor_surface.alive()
            && let Some(monitor) = state.core.monitors.get(monitor_id)
            && cursor::pointer_in_monitor(monitor.geometry, state.pointer.location)
        {
            send_frames_surface_tree(
                cursor_surface,
                output,
                elapsed,
                Some(Duration::ZERO),
                |_, _| Some(output.clone()),
            );
        }
        return;
    }

    if let Some(layout) = layout {
        for_each_visible_window(layout, |wid| {
            if let Some(window) = state.mapped_windows.get(&wid) {
                send_window_frames(window, output, elapsed);
            }
        });
    }

    if let Some(monitor) = state.core.monitors.get(monitor_id) {
        let monitor_geometry = monitor.geometry;
        for x11 in &state.override_redirect_windows {
            if !x11.alive() || !x11.is_mapped() {
                continue;
            }
            let geo = x11.last_configure();
            let x11_rect = Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h);
            if !rects_intersect(x11_rect, monitor_geometry) {
                continue;
            }
            if let Some(surface) = x11.wl_surface() {
                send_frames_surface_tree(
                    &surface,
                    output,
                    elapsed,
                    Some(Duration::ZERO),
                    |_, _| Some(output.clone()),
                );
            }
        }
    }

    {
        let is_fullscreen = layout.is_some_and(|l| l.fullscreen.is_some());
        let map = desktop::layer_map_for_output(output);
        for layer in map.layers() {
            if is_fullscreen && layer.layer() != WlrLayer::Overlay {
                continue;
            }
            layer.send_frame(output, elapsed, Some(Duration::ZERO), |_, _| {
                Some(output.clone())
            });
        }
    }

    if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status
        && cursor_surface.alive()
        && let Some(monitor) = state.core.monitors.get(monitor_id)
        && cursor::pointer_in_monitor(monitor.geometry, state.pointer.location)
    {
        send_frames_surface_tree(
            cursor_surface,
            output,
            elapsed,
            Some(Duration::ZERO),
            |_, _| Some(output.clone()),
        );
    }

    if let Some(ref dnd_icon) = state.dnd_icon
        && dnd_icon.surface.alive()
        && let Some(monitor) = state.core.monitors.get(monitor_id)
        && cursor::pointer_in_monitor(monitor.geometry, state.pointer.location)
    {
        send_frames_surface_tree(
            &dnd_icon.surface,
            output,
            elapsed,
            Some(Duration::ZERO),
            |_, _| Some(output.clone()),
        );
    }

    for popup in &state.ime_popups {
        if input_method::resolve_ime_popup_placement(state, popup, monitor_id).is_some() {
            send_frames_surface_tree(
                popup.wl_surface(),
                output,
                elapsed,
                Some(Duration::ZERO),
                |_, _| Some(output.clone()),
            );
        }
    }
}

/// Fallback frame callback delivery (1 Hz) for occluded windows, unviewed workspaces, or
/// DPMS-off/disabled outputs so Wayland clients never stall waiting for `wl_surface.frame`.
///
/// Windows currently visible on an active scanout monitor (`active_monitors`) are driven by
/// that monitor's vblank loop and are only given a fallback callback if overdue by >= 100ms.
pub fn send_fallback_frame_callbacks(
    state: &LeafState,
    active_monitors: &HashSet<MonitorId>,
    fallback_output: &Output,
    elapsed: Duration,
) {
    let mut visible_on_active: HashSet<WindowId> = HashSet::new();
    for &mid in active_monitors {
        if let Some(layout) = state.cached_layout(mid) {
            for_each_visible_window(&layout, |wid| {
                visible_on_active.insert(wid);
            });
        }
    }

    for (&wid, window) in &state.mapped_windows {
        let throttle = if visible_on_active.contains(&wid) {
            VISIBLE_OVERDUE_FRAME_THROTTLE
        } else {
            OCCLUDED_FRAME_THROTTLE
        };
        send_window_frames_throttled(window, fallback_output, elapsed, throttle);
    }
}

fn send_window_frames(window: &ManagedWindow, output: &Output, elapsed: Duration) {
    let Some(surface) = window.wl_surface() else {
        return;
    };
    send_frames_surface_tree(&surface, output, elapsed, Some(Duration::ZERO), |_, _| {
        Some(output.clone())
    });
    if window.toplevel().is_some() {
        for (popup, _) in PopupManager::popups_for_surface(&surface) {
            send_frames_surface_tree(
                popup.wl_surface(),
                output,
                elapsed,
                Some(Duration::ZERO),
                |_, _| Some(output.clone()),
            );
        }
    }
}

fn send_window_frames_throttled(
    window: &ManagedWindow,
    output: &Output,
    elapsed: Duration,
    throttle: Duration,
) {
    let Some(surface) = window.wl_surface() else {
        return;
    };
    send_frames_surface_tree(&surface, output, elapsed, Some(throttle), |_, _| None);
    if window.toplevel().is_some() {
        for (popup, _) in PopupManager::popups_for_surface(&surface) {
            send_frames_surface_tree(
                popup.wl_surface(),
                output,
                elapsed,
                Some(throttle),
                |_, _| None,
            );
        }
    }
}
