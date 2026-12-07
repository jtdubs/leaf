//! Wayland `wl_surface.frame` callback delivery (per-output vblank and occluded/DPMS fallback).

use std::collections::HashSet;
use std::time::Duration;

use leaf_core::{
    LayoutMode, LeafContent, MonitorId, Rect, WindowId, WorkspaceLayout, compute_layout,
};
use smithay::desktop::utils::send_frames_surface_tree;
use smithay::desktop::{self, PopupManager};
use smithay::input::pointer::CursorImageStatus;
use smithay::output::Output;
use smithay::utils::IsAlive;

use crate::render::cursor;
use crate::render::geometry::rects_intersect;
use crate::state::{LeafState, ManagedWindow};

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
/// Zero-allocation check used to gate the ~60 Hz fallback frame callback timer so idle
/// sessions with all windows visible sleep completely without 60 Hz wakeups.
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
        let ws_id = win.workspace;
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

/// Send `wl_surface.frame` callbacks to all visible windows, mapped layer-shell surfaces
/// (and their popups), and any active client cursor surface on `monitor_id`.
///
/// When session-locked, only the output's active `lock_surface` and cursor surface receive
/// frame callbacks.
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
            let geo = x11.geometry();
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
        let map = desktop::layer_map_for_output(output);
        for layer in map.layers() {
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
}

/// Fallback frame callback delivery (~60Hz) for occluded windows, unviewed workspaces, or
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
        if let Some(layout) = compute_layout(&state.core, mid) {
            for_each_visible_window(&layout, |wid| {
                visible_on_active.insert(wid);
            });
        }
    }

    for (&wid, window) in &state.mapped_windows {
        let throttle = if visible_on_active.contains(&wid) {
            Duration::from_millis(100)
        } else {
            Duration::from_millis(16)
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
