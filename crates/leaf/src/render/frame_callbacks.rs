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
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::{IsAlive, Monotonic, Time};
use smithay::wayland::commit_timing::{CommitTimerBarrierStateUserData, Timestamp};
use smithay::wayland::compositor::{self, CompositorHandler, SurfaceData, TraversalAction};
use smithay::wayland::dmabuf::DmabufFeedback;
use smithay::wayland::fifo::FifoBarrierCachedState;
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
        if let Some(monocle) = layout.monocle_window {
            f(monocle.window_id);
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
    if state.is_session_locked() {
        if !state.mapped_windows.is_empty() {
            return true;
        }
        // Even with zero mapped windows, a lock surface on an inactive (DPMS-off) output needs
        // throttled fallback frame callbacks so the locker never stalls.
        for (&mid, output) in &state.outputs {
            if !is_monitor_active(mid) && state.lock_surface_for_output(output).is_some() {
                return true;
            }
        }
    }

    // Layer-shell surfaces on inactive (DPMS-off) outputs also need throttled fallback frame
    // callbacks even when `mapped_windows` is empty.
    for (&mid, output) in &state.outputs {
        if !is_monitor_active(mid)
            && desktop::layer_map_for_output(output)
                .layers()
                .next()
                .is_some()
        {
            return true;
        }
    }

    if state.mapped_windows.is_empty() {
        return false;
    }

    for &wid in state.mapped_windows.keys() {
        let Some(win) = state.core.windows.get(wid) else {
            continue;
        };
        let Some(mid) = state.core.monitor_for_window(wid) else {
            return true;
        };
        if !is_monitor_active(mid) {
            return true;
        }
        let Some(ws_id) = win.workspace else {
            if state.core.is_hud_window(wid)
                && state
                    .core
                    .monitors
                    .get(mid)
                    .and_then(|m| state.core.workspaces.get(m.active_workspace))
                    .is_some_and(|ws| ws.fullscreen.is_some())
            {
                return true;
            }
            continue;
        };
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
            && state.is_cursor_surface_allowed(cursor_surface)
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
    if !state.is_session_locked() {
        for &mid in active_monitors {
            if let Some(layout) = state.cached_layout(mid) {
                for_each_visible_window(&layout, |wid| {
                    visible_on_active.insert(wid);
                });
            }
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

    // Deliver throttled fallback frame callbacks to lock surfaces and layer-shell surfaces
    // (plus their popups) attached to inactive (DPMS-off) outputs so lockers and bars never
    // stall while displays are powered off.
    for (&mid, output) in &state.outputs {
        if active_monitors.contains(&mid) {
            continue;
        }
        if let Some(lock_surface) = state.lock_surface_for_output(output) {
            send_frames_surface_tree(
                lock_surface.wl_surface(),
                output,
                elapsed,
                Some(OCCLUDED_FRAME_THROTTLE),
                |_, _| None,
            );
        }
        let map = desktop::layer_map_for_output(output);
        for layer in map.layers() {
            layer.send_frame(output, elapsed, Some(OCCLUDED_FRAME_THROTTLE), |_, _| None);
            for (popup, _) in PopupManager::popups_for_surface(layer.wl_surface()) {
                send_frames_surface_tree(
                    popup.wl_surface(),
                    output,
                    elapsed,
                    Some(OCCLUDED_FRAME_THROTTLE),
                    |_, _| None,
                );
            }
        }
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

fn signal_surface_tree_commit_barriers(
    root: &WlSurface,
    target_time: Timestamp,
    signal_fifo: bool,
    affected_clients: &mut Vec<Client>,
) {
    compositor::with_surface_tree_downward(
        root,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |surface, states, _| {
            let mut signaled = false;

            if signal_fifo
                && let Some(fifo_barrier) = states
                    .cached_state
                    .get::<FifoBarrierCachedState>()
                    .current()
                    .barrier
                    .take()
            {
                fifo_barrier.signal();
                signaled = true;
            }

            if let Some(timer_state) = states.data_map.get::<CommitTimerBarrierStateUserData>()
                && let Ok(mut guard) = timer_state.lock()
                && guard.signal_until(target_time)
            {
                signaled = true;
            }

            if signaled
                && let Some(client) = surface.client()
                && !affected_clients.iter().any(|c| c.id() == client.id())
            {
                affected_clients.push(client);
            }
        },
        |_, _, _| true,
    );
}

fn signal_window_commit_barriers(
    window: &ManagedWindow,
    target_time: Timestamp,
    signal_fifo: bool,
    affected_clients: &mut Vec<Client>,
) {
    let Some(surface) = window.wl_surface() else {
        return;
    };
    signal_surface_tree_commit_barriers(&surface, target_time, signal_fifo, affected_clients);
    if window.toplevel().is_some() {
        for (popup, _) in PopupManager::popups_for_surface(&surface) {
            signal_surface_tree_commit_barriers(
                popup.wl_surface(),
                target_time,
                signal_fifo,
                affected_clients,
            );
        }
    }
}

fn signal_layer_commit_barriers(
    surface: &WlSurface,
    target_time: Timestamp,
    signal_fifo: bool,
    affected_clients: &mut Vec<Client>,
) {
    signal_surface_tree_commit_barriers(surface, target_time, signal_fifo, affected_clients);
    for (popup, _) in PopupManager::popups_for_surface(surface) {
        signal_surface_tree_commit_barriers(
            popup.wl_surface(),
            target_time,
            signal_fifo,
            affected_clients,
        );
    }
}

fn flush_cleared_blockers(state: &mut LeafState, affected_clients: Vec<Client>) -> usize {
    let count = affected_clients.len();
    if count == 0 {
        return 0;
    }
    let dh = state.display_handle.clone();
    for client in affected_clients {
        state
            .client_compositor_state(&client)
            .blocker_cleared(state, &dh);
    }
    count
}

/// Signal `wp_fifo_v1` barriers and expired `wp_commit_timing_v1` timers across all visible
/// surface trees on `monitor_id` (plus any pending unmapped toplevels), then notify Smithay's
/// `CompositorClientState::blocker_cleared` for every affected client so blocked toplevel and
/// subsurface commits resume immediately.
///
/// Returns the number of clients notified via `blocker_cleared`.
pub fn signal_output_commit_barriers(
    state: &mut LeafState,
    monitor_id: MonitorId,
    layout: Option<&WorkspaceLayout>,
    target_time: Timestamp,
) -> usize {
    let Some(output) = state.outputs.get(&monitor_id).cloned() else {
        return 0;
    };

    let mut affected_clients = Vec::new();

    if state.is_session_locked() {
        if let Some(lock_surface) = state.lock_surface_for_output(&output) {
            signal_surface_tree_commit_barriers(
                lock_surface.wl_surface(),
                target_time,
                true,
                &mut affected_clients,
            );
        }
        if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status
            && cursor_surface.alive()
            && state.is_cursor_surface_allowed(cursor_surface)
            && let Some(monitor) = state.core.monitors.get(monitor_id)
            && cursor::pointer_in_monitor(monitor.geometry, state.pointer.location)
        {
            signal_surface_tree_commit_barriers(
                cursor_surface,
                target_time,
                true,
                &mut affected_clients,
            );
        }
        return flush_cleared_blockers(state, affected_clients);
    }

    if let Some(layout) = layout {
        for_each_visible_window(layout, |wid| {
            if let Some(window) = state.mapped_windows.get(&wid) {
                signal_window_commit_barriers(window, target_time, true, &mut affected_clients);
            }
        });
    }

    for pending in state.pending_toplevels.values() {
        signal_surface_tree_commit_barriers(
            pending.surface.wl_surface(),
            target_time,
            true,
            &mut affected_clients,
        );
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
                signal_surface_tree_commit_barriers(
                    &surface,
                    target_time,
                    true,
                    &mut affected_clients,
                );
            }
        }
    }

    {
        let is_fullscreen = layout.is_some_and(|l| l.fullscreen.is_some());
        let map = desktop::layer_map_for_output(&output);
        for layer in map.layers() {
            if is_fullscreen && layer.layer() != WlrLayer::Overlay {
                continue;
            }
            signal_layer_commit_barriers(
                layer.wl_surface(),
                target_time,
                true,
                &mut affected_clients,
            );
        }
    }

    if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status
        && cursor_surface.alive()
        && let Some(monitor) = state.core.monitors.get(monitor_id)
        && cursor::pointer_in_monitor(monitor.geometry, state.pointer.location)
    {
        signal_surface_tree_commit_barriers(
            cursor_surface,
            target_time,
            true,
            &mut affected_clients,
        );
    }

    if let Some(ref dnd_icon) = state.dnd_icon
        && dnd_icon.surface.alive()
        && let Some(monitor) = state.core.monitors.get(monitor_id)
        && cursor::pointer_in_monitor(monitor.geometry, state.pointer.location)
    {
        signal_surface_tree_commit_barriers(
            &dnd_icon.surface,
            target_time,
            true,
            &mut affected_clients,
        );
    }

    for popup in &state.ime_popups {
        if input_method::resolve_ime_popup_placement(state, popup, monitor_id).is_some() {
            signal_surface_tree_commit_barriers(
                popup.wl_surface(),
                target_time,
                true,
                &mut affected_clients,
            );
        }
    }

    flush_cleared_blockers(state, affected_clients)
}

/// Signal only expired `wp_commit_timing_v1` timers (`CommitTimerBarrierStateUserData`) across
/// all tracked surface trees without clearing active `wp_fifo_v1` barriers, then invoke
/// `blocker_cleared` for every affected client.
///
/// Used by commit-timing deadline wakeups so timed commits fire precisely on deadline without
/// prematurely releasing active FIFO barriers before vblank.
pub fn signal_expired_commit_timers(state: &mut LeafState, target_time: Timestamp) -> usize {
    let mut affected_clients = Vec::new();

    for window in state.mapped_windows.values() {
        signal_window_commit_barriers(window, target_time, false, &mut affected_clients);
    }

    for pending in state.pending_toplevels.values() {
        signal_surface_tree_commit_barriers(
            pending.surface.wl_surface(),
            target_time,
            false,
            &mut affected_clients,
        );
    }

    for x11 in &state.override_redirect_windows {
        if x11.alive()
            && let Some(surface) = x11.wl_surface()
        {
            signal_surface_tree_commit_barriers(
                &surface,
                target_time,
                false,
                &mut affected_clients,
            );
        }
    }

    for output in state.outputs.values() {
        if let Some(lock_surface) = state.lock_surface_for_output(output) {
            signal_surface_tree_commit_barriers(
                lock_surface.wl_surface(),
                target_time,
                false,
                &mut affected_clients,
            );
        }
        let map = desktop::layer_map_for_output(output);
        for layer in map.layers() {
            signal_layer_commit_barriers(
                layer.wl_surface(),
                target_time,
                false,
                &mut affected_clients,
            );
        }
    }

    if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status
        && cursor_surface.alive()
        && state.is_cursor_surface_allowed(cursor_surface)
    {
        signal_surface_tree_commit_barriers(
            cursor_surface,
            target_time,
            false,
            &mut affected_clients,
        );
    }

    if let Some(ref dnd_icon) = state.dnd_icon
        && dnd_icon.surface.alive()
    {
        signal_surface_tree_commit_barriers(
            &dnd_icon.surface,
            target_time,
            false,
            &mut affected_clients,
        );
    }

    for popup in &state.ime_popups {
        signal_surface_tree_commit_barriers(
            popup.wl_surface(),
            target_time,
            false,
            &mut affected_clients,
        );
    }

    flush_cleared_blockers(state, affected_clients)
}

/// Fallback barrier signaling (called on the 1 Hz fallback timer) walking every tracked surface
/// tree across all windows, pending toplevels, layer surfaces, lock surfaces, override-redirect
/// windows, and popups so occluded, unviewed, or DPMS-off clients using `wp_fifo_v1` or
/// `wp_commit_timing_v1` never deadlock.
///
/// Windows currently visible on an active scanout monitor (`active_monitors`) while unlocked are
/// paced by that monitor's vblank loop and keep their `wp_fifo_v1` barriers intact (only expired
/// commit timers are signaled for them).
///
/// Returns the number of clients notified via `blocker_cleared`.
pub fn signal_fallback_commit_barriers(
    state: &mut LeafState,
    active_monitors: &HashSet<MonitorId>,
    target_time: Timestamp,
) -> usize {
    let mut visible_on_active: HashSet<WindowId> = HashSet::new();
    let is_locked = state.is_session_locked();
    if !is_locked {
        for &mid in active_monitors {
            if let Some(layout) = state.cached_layout(mid) {
                for_each_visible_window(&layout, |wid| {
                    visible_on_active.insert(wid);
                });
            }
        }
    }

    let mut affected_clients = Vec::new();

    for (&wid, window) in &state.mapped_windows {
        let signal_fifo = !visible_on_active.contains(&wid);
        signal_window_commit_barriers(window, target_time, signal_fifo, &mut affected_clients);
    }

    for pending in state.pending_toplevels.values() {
        signal_surface_tree_commit_barriers(
            pending.surface.wl_surface(),
            target_time,
            true,
            &mut affected_clients,
        );
    }

    for x11 in &state.override_redirect_windows {
        if x11.alive()
            && let Some(surface) = x11.wl_surface()
        {
            signal_surface_tree_commit_barriers(&surface, target_time, true, &mut affected_clients);
        }
    }

    for (&mid, output) in &state.outputs {
        let monitor_active = active_monitors.contains(&mid);
        if let Some(lock_surface) = state.lock_surface_for_output(output) {
            signal_surface_tree_commit_barriers(
                lock_surface.wl_surface(),
                target_time,
                !monitor_active,
                &mut affected_clients,
            );
        }
        let is_fullscreen = !is_locked
            && state
                .cached_layout(mid)
                .is_some_and(|l| l.fullscreen.is_some());
        let map = desktop::layer_map_for_output(output);
        for layer in map.layers() {
            let visible_on_active_output = monitor_active
                && !is_locked
                && (!is_fullscreen || layer.layer() == WlrLayer::Overlay);
            signal_layer_commit_barriers(
                layer.wl_surface(),
                target_time,
                !visible_on_active_output,
                &mut affected_clients,
            );
        }
    }

    if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status
        && cursor_surface.alive()
        && state.is_cursor_surface_allowed(cursor_surface)
    {
        signal_surface_tree_commit_barriers(
            cursor_surface,
            target_time,
            active_monitors.is_empty(),
            &mut affected_clients,
        );
    }

    if let Some(ref dnd_icon) = state.dnd_icon
        && dnd_icon.surface.alive()
    {
        signal_surface_tree_commit_barriers(
            &dnd_icon.surface,
            target_time,
            active_monitors.is_empty(),
            &mut affected_clients,
        );
    }

    for popup in &state.ime_popups {
        signal_surface_tree_commit_barriers(
            popup.wl_surface(),
            target_time,
            active_monitors.is_empty(),
            &mut affected_clients,
        );
    }

    flush_cleared_blockers(state, affected_clients)
}

fn collect_surface_tree_deadline(root: &WlSurface, earliest: &mut Option<Timestamp>) {
    compositor::with_surface_tree_downward(
        root,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |_, states, _| {
            if let Some(timer_state) = states.data_map.get::<CommitTimerBarrierStateUserData>()
                && let Ok(guard) = timer_state.lock()
                && let Some(ts) = guard.next_deadline()
            {
                *earliest = Some(match *earliest {
                    Some(cur) => cur.min(ts),
                    None => ts,
                });
            }
        },
        |_, _, _| true,
    );
}

/// Return the earliest pending `wp_commit_timing_v1` deadline across all tracked surface trees,
/// or `None` when no commits are waiting on a commit timer.
#[must_use]
pub fn next_commit_timer_deadline(state: &LeafState) -> Option<Timestamp> {
    if !state.has_pending_commit_timers.get() {
        return None;
    }

    let mut earliest = None;

    for window in state.mapped_windows.values() {
        if let Some(surface) = window.wl_surface() {
            collect_surface_tree_deadline(&surface, &mut earliest);
            if window.toplevel().is_some() {
                for (popup, _) in PopupManager::popups_for_surface(&surface) {
                    collect_surface_tree_deadline(popup.wl_surface(), &mut earliest);
                }
            }
        }
    }

    for pending in state.pending_toplevels.values() {
        collect_surface_tree_deadline(pending.surface.wl_surface(), &mut earliest);
    }

    for x11 in &state.override_redirect_windows {
        if x11.alive()
            && let Some(surface) = x11.wl_surface()
        {
            collect_surface_tree_deadline(&surface, &mut earliest);
        }
    }

    for output in state.outputs.values() {
        if let Some(lock_surface) = state.lock_surface_for_output(output) {
            collect_surface_tree_deadline(lock_surface.wl_surface(), &mut earliest);
        }
        let map = desktop::layer_map_for_output(output);
        for layer in map.layers() {
            let surface = layer.wl_surface();
            collect_surface_tree_deadline(surface, &mut earliest);
            for (popup, _) in PopupManager::popups_for_surface(surface) {
                collect_surface_tree_deadline(popup.wl_surface(), &mut earliest);
            }
        }
    }

    let mut skipped_locked_cursor = false;
    if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status
        && cursor_surface.alive()
    {
        if state.is_cursor_surface_allowed(cursor_surface) {
            collect_surface_tree_deadline(cursor_surface, &mut earliest);
        } else {
            skipped_locked_cursor = true;
        }
    }

    if let Some(ref dnd_icon) = state.dnd_icon
        && dnd_icon.surface.alive()
    {
        collect_surface_tree_deadline(&dnd_icon.surface, &mut earliest);
    }

    for popup in &state.ime_popups {
        collect_surface_tree_deadline(popup.wl_surface(), &mut earliest);
    }

    if earliest.is_none() && !skipped_locked_cursor {
        state.has_pending_commit_timers.set(false);
    }

    earliest
}

/// Compute how long until the earliest pending `wp_commit_timing_v1` deadline relative to
/// `state.clock.now()`. Returns `None` if no commit timers are active, or `Some(Duration::ZERO)`
/// if a deadline is already due.
#[must_use]
pub fn commit_timer_timeout(state: &LeafState) -> Option<Duration> {
    let deadline: Time<Monotonic> = next_commit_timer_deadline(state)?.into();
    let now = state.clock.now();
    if deadline <= now {
        Some(Duration::ZERO)
    } else {
        Some(Duration::from(deadline).saturating_sub(Duration::from(now)))
    }
}
