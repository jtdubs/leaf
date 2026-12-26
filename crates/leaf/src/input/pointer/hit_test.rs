//! Front-to-back pointer hit-testing for windows, popups, layer-shell surfaces,
//! X11 override-redirect menus, split dividers, and session-lock surfaces.

use std::rc::Rc;

use leaf_core::{
    LeafContent, MonitorId, NodeId, Rect, SplitAxis, SplitDivider, WindowId, WorkspaceLayout,
};
use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
use smithay::desktop::utils;
use smithay::desktop::{self, PopupManager, WindowSurfaceType};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point};
use smithay::wayland::compositor;
use smithay::wayland::shell::wlr_layer::{KeyboardInteractivity, Layer as WlrLayer};

use crate::handlers::input_method;
use crate::state::{LeafState, ManagedWindow, PointerFocusTarget};

use super::clamp::rect_contains_f64;

/// Half-width (in logical px) of the hit-test grab slop around split dividers so
/// even zero-gap (`1px`) dividers are effortless to grab.
const DIVIDER_HIT_HALF_WIDTH: i32 = 4;

/// A focusable leaf target under the pointer: either a concrete window or a tiled receptacle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerLeafTarget {
    Window(WindowId),
    Receptacle(NodeId),
}

/// Result of hit-testing a point in global logical coordinates.
#[derive(Debug, Clone)]
pub struct HitTestResult {
    pub monitor_id: MonitorId,
    pub window_id: Option<WindowId>,
    pub receptacle_id: Option<NodeId>,
    pub surface: Option<(PointerFocusTarget, Point<f64, Logical>)>,
    pub is_popup: bool,
    /// When the hit landed on a `wlr-layer-shell` surface (or its popup), the root layer
    /// surface, its layer tier, and its committed `KeyboardInteractivity`.
    pub layer_surface: Option<(WlSurface, WlrLayer, KeyboardInteractivity)>,
}

impl HitTestResult {
    /// Return the focusable leaf target (window or tiled receptacle) under the hit, if any.
    #[must_use]
    pub fn focus_target(&self) -> Option<PointerLeafTarget> {
        self.window_id
            .map(PointerLeafTarget::Window)
            .or_else(|| self.receptacle_id.map(PointerLeafTarget::Receptacle))
    }

    /// Returns `true` when the hit landed on an `Overlay` or `Top` layer surface (above
    /// workspace windows and split dividers).
    #[must_use]
    pub fn is_above_workspace_layer(&self) -> bool {
        matches!(
            self.layer_surface,
            Some((_, WlrLayer::Overlay | WlrLayer::Top, _))
        )
    }
}

/// Compute the global logical surface origin and content geometry offset
/// (`xdg_surface.window_geometry.loc` for Wayland, `_GTK_FRAME_EXTENTS` `(left, top)` for X11)
/// for a managed window positioned at `content_rect`.
#[must_use]
pub(crate) fn window_surface_origin(
    window: &ManagedWindow,
    content_rect: Rect,
) -> (Point<f64, Logical>, Point<i32, Logical>) {
    let geo_loc = window.geometry_loc();
    let origin = Point::<f64, Logical>::from((
        f64::from(content_rect.x - geo_loc.x),
        f64::from(content_rect.y - geo_loc.y),
    ));
    (origin, geo_loc)
}

/// Find the monitor whose full `geometry` contains `pos` (falling back to `focused_monitor`).
#[must_use]
pub fn monitor_at(state: &LeafState, pos: Point<f64, Logical>) -> Option<MonitorId> {
    let px = pos.x.floor() as i32;
    let py = pos.y.floor() as i32;
    for (mid, monitor) in &state.core.monitors {
        let g = monitor.geometry;
        if px >= g.x && px < g.right() && py >= g.y && py < g.bottom() {
            return Some(mid);
        }
    }
    state.core.focused_monitor
}

/// Perform full front-to-back pointer hit-testing at global logical coordinate `pos`.
///
/// Respects:
/// - `wlr-layer-shell` z-order (`Overlay` -> `Top` -> `Floating` -> `Tiled/Monocle` -> `Bottom` -> `Background`)
///   and per-surface input regions (passing clicks through empty/transparent regions)
/// - Unclipped `xdg_popup`s above their parent layer
/// - Fullscreen + `above_fullscreen` transient dialogs (covering `Top`, underneath `Overlay`)
/// - Floating windows over tiled/monocle windows
/// - CSD `window_geometry.loc` surface offsets
/// - Slot clipping (`content_rect`) so oversized client buffers cannot steal input
#[must_use]
pub fn hit_test(state: &LeafState, pos: Point<f64, Logical>) -> Option<HitTestResult> {
    hit_test_and_layout(state, pos).map(|(hit, _)| hit)
}

/// Perform a single-pass monitor lookup, cached layout fetch, and front-to-back hit-test at `pos`.
#[must_use]
pub(super) fn hit_test_and_layout(
    state: &LeafState,
    pos: Point<f64, Logical>,
) -> Option<(HitTestResult, Option<Rc<WorkspaceLayout>>)> {
    let monitor_id = monitor_at(state, pos)?;
    hit_test_and_layout_on_monitor(state, monitor_id, pos)
}

/// Perform cached layout fetch and front-to-back hit-test at `pos` on a pre-resolved `monitor_id`.
#[must_use]
pub(super) fn hit_test_and_layout_on_monitor(
    state: &LeafState,
    monitor_id: MonitorId,
    pos: Point<f64, Logical>,
) -> Option<(HitTestResult, Option<Rc<WorkspaceLayout>>)> {
    // Security invariant: while session-locked (including `LockedClientDied`), route pointer
    // strictly to the output's live `lock_surface` (or `None` when missing).
    if state.is_session_locked() {
        let output = state.outputs.get(&monitor_id)?;
        let monitor = state.core.monitors.get(monitor_id)?;
        let surface = state.lock_surface_for_output(output).and_then(|ls| {
            let output_origin = Point::<f64, Logical>::from((
                f64::from(monitor.geometry.x),
                f64::from(monitor.geometry.y),
            ));
            let rel = pos - output_origin;
            if let Some((hit_surface, hit_loc)) =
                utils::under_from_surface_tree(ls.wl_surface(), rel, (0, 0), WindowSurfaceType::ALL)
            {
                let origin = Point::from((
                    output_origin.x + f64::from(hit_loc.x),
                    output_origin.y + f64::from(hit_loc.y),
                ));
                Some((PointerFocusTarget::Wayland(hit_surface), origin))
            } else if rect_contains_f64(monitor.geometry, pos) {
                Some((
                    PointerFocusTarget::Wayland(ls.wl_surface().clone()),
                    output_origin,
                ))
            } else {
                None
            }
        });
        return Some((
            HitTestResult {
                monitor_id,
                window_id: None,
                receptacle_id: None,
                surface,
                is_popup: false,
                layer_surface: None,
            },
            None,
        ));
    }

    let layout = state.cached_layout(monitor_id)?;
    let hit = hit_test_with_layout(state, monitor_id, &layout, pos);
    Some((hit, Some(layout)))
}

fn hit_test_with_layout(
    state: &LeafState,
    monitor_id: MonitorId,
    layout: &WorkspaceLayout,
    pos: Point<f64, Logical>,
) -> HitTestResult {
    let has_popups = state.has_active_popups();
    // Per `xdg-toplevel-drag-v1`: the attached window does not participate in the selection of
    // the drag target, so `DnDGrab` hits underlying windows (e.g. for tab re-docking).
    let excluded_wid = state
        .toplevel_drag_state
        .active_dragged_toplevel_window(state);

    // 0. `Overlay` layer sits above everything (including fullscreen & transients).
    if let Some(hit) = hit_test_layer(state, monitor_id, WlrLayer::Overlay, pos) {
        return hit;
    }

    // 0.25 IME candidate popups (`zwp_input_popup_surface_v2`) sit above workspace windows
    // without stealing tiling focus (`window_id: None, is_popup: true`).
    if let Some(hit) = hit_test_ime_popups(state, monitor_id, pos) {
        return hit;
    }

    // 0.5 X11 override-redirect popups/menus sit above fullscreen, floating, and tiled windows
    // without stealing tiling focus (`window_id: None, is_popup: true`).
    if let Some(hit) = hit_test_override_redirect(state, monitor_id, pos) {
        return hit;
    }

    // Case A: Fullscreen active on this monitor's workspace.
    if let Some((fs_wid, fs_rect)) = layout.fullscreen {
        // 1. Popups of `above_fullscreen` dialogs.
        if has_popups {
            for fl in layout.floating.iter().rev().filter(|f| f.above_fullscreen) {
                if excluded_wid == Some(fl.window_id) {
                    continue;
                }
                if let Some(hit) = hit_test_window_popups(state, fl.window_id, fl.content_rect, pos)
                {
                    return HitTestResult {
                        monitor_id,
                        window_id: Some(fl.window_id),
                        receptacle_id: None,
                        surface: Some(hit),
                        is_popup: true,
                        layer_surface: None,
                    };
                }
            }
        }
        // 2. `above_fullscreen` dialogs.
        for fl in layout.floating.iter().rev().filter(|f| f.above_fullscreen) {
            if excluded_wid == Some(fl.window_id) {
                continue;
            }
            if rect_contains_f64(fl.frame_rect, pos) {
                let surface = hit_test_window_surface(state, fl.window_id, fl.content_rect, pos);
                return HitTestResult {
                    monitor_id,
                    window_id: Some(fl.window_id),
                    receptacle_id: None,
                    surface,
                    is_popup: false,
                    layer_surface: None,
                };
            }
        }
        if excluded_wid != Some(fs_wid) {
            // 3. Popups of fullscreen window.
            if has_popups && let Some(hit) = hit_test_window_popups(state, fs_wid, fs_rect, pos) {
                return HitTestResult {
                    monitor_id,
                    window_id: Some(fs_wid),
                    receptacle_id: None,
                    surface: Some(hit),
                    is_popup: true,
                    layer_surface: None,
                };
            }
            // 4. Fullscreen window.
            if rect_contains_f64(fs_rect, pos) {
                let surface = hit_test_window_surface(state, fs_wid, fs_rect, pos);
                return HitTestResult {
                    monitor_id,
                    window_id: Some(fs_wid),
                    receptacle_id: None,
                    surface,
                    is_popup: false,
                    layer_surface: None,
                };
            }
        }

        return HitTestResult {
            monitor_id,
            window_id: None,
            receptacle_id: None,
            surface: None,
            is_popup: false,
            layer_surface: None,
        };
    }

    // Case B: Normal (non-fullscreen) composition.

    // 1. `above_fullscreen` floating windows (The Ring: popups first, then window surfaces)
    //    render above `Top` layer surfaces.
    if has_popups {
        for fl in layout.floating.iter().rev().filter(|f| f.above_fullscreen) {
            if excluded_wid == Some(fl.window_id) {
                continue;
            }
            if let Some(hit) = hit_test_window_popups(state, fl.window_id, fl.content_rect, pos) {
                return HitTestResult {
                    monitor_id,
                    window_id: Some(fl.window_id),
                    receptacle_id: None,
                    surface: Some(hit),
                    is_popup: true,
                    layer_surface: None,
                };
            }
        }
    }
    for fl in layout.floating.iter().rev().filter(|f| f.above_fullscreen) {
        if excluded_wid == Some(fl.window_id) {
            continue;
        }
        if rect_contains_f64(fl.frame_rect, pos) {
            let surface = hit_test_window_surface(state, fl.window_id, fl.content_rect, pos);
            return HitTestResult {
                monitor_id,
                window_id: Some(fl.window_id),
                receptacle_id: None,
                surface,
                is_popup: false,
                layer_surface: None,
            };
        }
    }

    // 2. `Top` layer surfaces (e.g. `waybar`, `mako`, `wob`).
    if let Some(hit) = hit_test_layer(state, monitor_id, WlrLayer::Top, pos) {
        return hit;
    }

    // 3. Popups of HUD and workspace floating windows (topmost first).
    if has_popups {
        for fl in layout.floating.iter().rev().filter(|f| !f.above_fullscreen) {
            if excluded_wid == Some(fl.window_id) {
                continue;
            }
            if let Some(hit) = hit_test_window_popups(state, fl.window_id, fl.content_rect, pos) {
                return HitTestResult {
                    monitor_id,
                    window_id: Some(fl.window_id),
                    receptacle_id: None,
                    surface: Some(hit),
                    is_popup: true,
                    layer_surface: None,
                };
            }
        }
    }

    // 4. HUD and workspace floating windows (topmost first: HUD above workspace floating).
    for fl in layout.floating.iter().rev().filter(|f| !f.above_fullscreen) {
        if excluded_wid == Some(fl.window_id) {
            continue;
        }
        if rect_contains_f64(fl.frame_rect, pos) {
            let surface = hit_test_window_surface(state, fl.window_id, fl.content_rect, pos);
            return HitTestResult {
                monitor_id,
                window_id: Some(fl.window_id),
                receptacle_id: None,
                surface,
                is_popup: false,
                layer_surface: None,
            };
        }
    }

    // 4. Monocle or tiled windows (popups first, then window surfaces).
    if let Some(monocle) = layout.monocle_window {
        let monocle_wid = monocle.window_id;
        let monocle_rect = monocle.content_rect;
        if excluded_wid != Some(monocle_wid) {
            if has_popups
                && let Some(hit) = hit_test_window_popups(state, monocle_wid, monocle_rect, pos)
            {
                return HitTestResult {
                    monitor_id,
                    window_id: Some(monocle_wid),
                    receptacle_id: None,
                    surface: Some(hit),
                    is_popup: true,
                    layer_surface: None,
                };
            }
            if let Some(workarea) = state.core.monitors.get(monitor_id).map(|m| m.workarea)
                && rect_contains_f64(workarea, pos)
            {
                let surface = hit_test_window_surface(state, monocle_wid, monocle_rect, pos);
                return HitTestResult {
                    monitor_id,
                    window_id: Some(monocle_wid),
                    receptacle_id: None,
                    surface,
                    is_popup: false,
                    layer_surface: None,
                };
            }
        }
    } else {
        // Dedicated unclipped popup pass for tiled windows.
        if has_popups {
            for leaf in &layout.leaves {
                if let LeafContent::Window(wid) = leaf.content
                    && excluded_wid != Some(wid)
                    && let Some(hit) = hit_test_window_popups(state, wid, leaf.content_rect, pos)
                {
                    return HitTestResult {
                        monitor_id,
                        window_id: Some(wid),
                        receptacle_id: None,
                        surface: Some(hit),
                        is_popup: true,
                        layer_surface: None,
                    };
                }
            }
        }

        // Tiled windows and receptacles.
        for leaf in &layout.leaves {
            match leaf.content {
                LeafContent::Window(wid)
                    if excluded_wid != Some(wid) && rect_contains_f64(leaf.frame_rect, pos) =>
                {
                    let surface = hit_test_window_surface(state, wid, leaf.content_rect, pos);
                    return HitTestResult {
                        monitor_id,
                        window_id: Some(wid),
                        receptacle_id: None,
                        surface,
                        is_popup: false,
                        layer_surface: None,
                    };
                }
                LeafContent::Receptacle if rect_contains_f64(leaf.frame_rect, pos) => {
                    return HitTestResult {
                        monitor_id,
                        window_id: None,
                        receptacle_id: Some(leaf.node_id),
                        surface: None,
                        is_popup: false,
                        layer_surface: None,
                    };
                }
                _ => {}
            }
        }
    }

    // 5. `Bottom` and `Background` layers (behind workspace windows).
    if let Some(hit) = hit_test_layer(state, monitor_id, WlrLayer::Bottom, pos) {
        return hit;
    }
    if let Some(hit) = hit_test_layer(state, monitor_id, WlrLayer::Background, pos) {
        return hit;
    }

    HitTestResult {
        monitor_id,
        window_id: None,
        receptacle_id: None,
        surface: None,
        is_popup: false,
        layer_surface: None,
    }
}

/// Hit-test mapped `wlr-layer-shell` surfaces (and their popups) on `layer_kind`, strictly
/// honoring each surface's Wayland input region so transparent/click-through regions pass
/// pointer events through to surfaces underneath.
fn hit_test_layer(
    state: &LeafState,
    monitor_id: MonitorId,
    layer_kind: WlrLayer,
    pos: Point<f64, Logical>,
) -> Option<HitTestResult> {
    let output = state.outputs.get(&monitor_id)?;
    let monitor = state.core.monitors.get(monitor_id)?;
    let output_origin =
        Point::<f64, Logical>::from((f64::from(monitor.geometry.x), f64::from(monitor.geometry.y)));

    let map = desktop::layer_map_for_output(output);

    // 1. Popup pass across all layer surfaces on `layer_kind` (matches render z-order).
    if state.has_active_popups() {
        for layer in map.layers_on(layer_kind).rev() {
            let Some(geo) = map.layer_geometry(layer) else {
                continue;
            };
            let layer_origin = Point::from((
                output_origin.x + f64::from(geo.loc.x),
                output_origin.y + f64::from(geo.loc.y),
            ));
            let rel = pos - layer_origin;

            if let Some((hit_surface, hit_loc)) = layer.surface_under(
                rel,
                WindowSurfaceType::POPUP | WindowSurfaceType::SUBSURFACE,
            ) {
                let origin = Point::from((
                    layer_origin.x + f64::from(hit_loc.x),
                    layer_origin.y + f64::from(hit_loc.y),
                ));
                let interactivity = layer.cached_state().keyboard_interactivity;
                return Some(HitTestResult {
                    monitor_id,
                    window_id: None,
                    receptacle_id: None,
                    surface: Some((PointerFocusTarget::Wayland(hit_surface), origin)),
                    is_popup: true,
                    layer_surface: Some((layer.wl_surface().clone(), layer_kind, interactivity)),
                });
            }
        }
    }

    // 2. Toplevel pass across all layer surfaces on `layer_kind`.
    for layer in map.layers_on(layer_kind).rev() {
        let Some(geo) = map.layer_geometry(layer) else {
            continue;
        };
        let layer_origin = Point::from((
            output_origin.x + f64::from(geo.loc.x),
            output_origin.y + f64::from(geo.loc.y),
        ));
        let rel = pos - layer_origin;

        if let Some((hit_surface, hit_loc)) = layer.surface_under(
            rel,
            WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE,
        ) {
            let origin = Point::from((
                layer_origin.x + f64::from(hit_loc.x),
                layer_origin.y + f64::from(hit_loc.y),
            ));
            let interactivity = layer.cached_state().keyboard_interactivity;
            return Some(HitTestResult {
                monitor_id,
                window_id: None,
                receptacle_id: None,
                surface: Some((PointerFocusTarget::Wayland(hit_surface), origin)),
                is_popup: false,
                layer_surface: Some((layer.wl_surface().clone(), layer_kind, interactivity)),
            });
        }
    }

    None
}

/// Hit-test active `zwp_input_popup_surface_v2` IME candidate popups on `monitor_id`
/// (front-to-back), returning `window_id: None` and `is_popup: true` so clicks reach
/// the IME surface without stealing tiling focus.
fn hit_test_ime_popups(
    state: &LeafState,
    monitor_id: MonitorId,
    pos: Point<f64, Logical>,
) -> Option<HitTestResult> {
    if state.ime_popups.is_empty() {
        return None;
    }
    for popup in state.ime_popups.iter().rev() {
        let Some(global_loc) = input_method::resolve_ime_popup_placement(state, popup, monitor_id)
        else {
            continue;
        };
        let popup_surface = popup.wl_surface();
        let origin =
            Point::<f64, Logical>::from((f64::from(global_loc.x), f64::from(global_loc.y)));
        let rel = pos - origin;
        if let Some((hit_surface, hit_loc)) =
            utils::under_from_surface_tree(popup_surface, rel, (0, 0), WindowSurfaceType::ALL)
        {
            let hit_origin = Point::from((
                origin.x + f64::from(hit_loc.x),
                origin.y + f64::from(hit_loc.y),
            ));
            return Some(HitTestResult {
                monitor_id,
                window_id: None,
                receptacle_id: None,
                surface: Some((PointerFocusTarget::Wayland(hit_surface), hit_origin)),
                is_popup: true,
                layer_surface: None,
            });
        }
    }
    None
}

/// Hit-test mapped X11 override-redirect windows (menus, tooltips, dropdowns) at global
/// logical coordinate `pos`, returning `window_id: None` and `is_popup: true` so interacting
/// with them never steals tiling focus.
fn hit_test_override_redirect(
    state: &LeafState,
    monitor_id: MonitorId,
    pos: Point<f64, Logical>,
) -> Option<HitTestResult> {
    for x11 in state.override_redirect_windows.iter().rev() {
        if !x11.alive() || !x11.is_mapped() || x11.opacity() == Some(0) {
            continue;
        }
        let Some(surface) = x11.wl_surface() else {
            continue;
        };
        let geo = x11.last_configure();
        let origin = Point::<f64, Logical>::from((f64::from(geo.loc.x), f64::from(geo.loc.y)));
        let rel = pos - origin;
        if let Some((_hit_surface, hit_loc)) =
            utils::under_from_surface_tree(&surface, rel, (0, 0), WindowSurfaceType::ALL)
        {
            let hit_origin = Point::from((
                origin.x + f64::from(hit_loc.x),
                origin.y + f64::from(hit_loc.y),
            ));
            return Some(HitTestResult {
                monitor_id,
                window_id: None,
                receptacle_id: None,
                surface: Some((PointerFocusTarget::X11(Box::new(x11.clone())), hit_origin)),
                is_popup: true,
                layer_surface: None,
            });
        }
        // Once XWayland has committed a buffer to the OR surface, trust
        // `under_from_surface_tree` so XShape empty-input-region overlays stay click-through.
        // Only fall back to the bounding rect before the first buffer commit.
        let has_committed_buffer = compositor::with_states(&surface, |states| {
            states
                .data_map
                .get::<RendererSurfaceStateUserData>()
                .and_then(|data| data.lock().ok())
                .is_some_and(|data| data.buffer().is_some() || data.surface_size().is_some())
        });
        if !has_committed_buffer {
            let global_rect = Rect::new(geo.loc.x, geo.loc.y, geo.size.w.max(1), geo.size.h.max(1));
            if rect_contains_f64(global_rect, pos) {
                return Some(HitTestResult {
                    monitor_id,
                    window_id: None,
                    receptacle_id: None,
                    surface: Some((PointerFocusTarget::X11(Box::new(x11.clone())), origin)),
                    is_popup: true,
                    layer_surface: None,
                });
            }
        }
    }
    None
}

/// Hit-test a window's surface tree, offsetting by `-xdg_surface.window_geometry.loc` (for
/// Wayland toplevels) and clipping to `content_rect`.
fn hit_test_window_surface(
    state: &LeafState,
    window_id: WindowId,
    content_rect: Rect,
    pos: Point<f64, Logical>,
) -> Option<(PointerFocusTarget, Point<f64, Logical>)> {
    if !rect_contains_f64(content_rect, pos) {
        return None;
    }
    let window = state.mapped_windows.get(&window_id)?;
    let surface = window.wl_surface()?;
    let (surface_origin, _geo_loc) = window_surface_origin(window, content_rect);
    let rel = pos - surface_origin;
    let target_for = |s: WlSurface| match window {
        ManagedWindow::Wayland(_) => PointerFocusTarget::Wayland(s),
        ManagedWindow::X11(x11) => PointerFocusTarget::X11(x11.clone()),
    };
    if let Some((hit_surface, hit_loc)) =
        utils::under_from_surface_tree(&surface, rel, (0, 0), WindowSurfaceType::ALL)
    {
        let origin = Point::from((
            surface_origin.x + f64::from(hit_loc.x),
            surface_origin.y + f64::from(hit_loc.y),
        ));
        return Some((target_for(hit_surface), origin));
    }
    // Fallback to the root surface when inside `content_rect` (e.g. headless tests
    // where a minimal buffer or input region is committed).
    Some((target_for(surface), surface_origin))
}

/// Hit-test a single unclipped `xdg_popup`.
fn hit_test_single_popup(
    popup: &desktop::PopupKind,
    popup_rel_loc: Point<i32, Logical>,
    parent_content_rect: Rect,
    pos: Point<f64, Logical>,
) -> Option<(PointerFocusTarget, Point<f64, Logical>)> {
    let popup_surface = popup.wl_surface();
    let popup_geo = popup.geometry();
    let popup_origin = Point::<f64, Logical>::from((
        f64::from(parent_content_rect.x + popup_rel_loc.x - popup_geo.loc.x),
        f64::from(parent_content_rect.y + popup_rel_loc.y - popup_geo.loc.y),
    ));
    let rel = pos - popup_origin;
    if let Some((hit_surface, hit_loc)) =
        utils::under_from_surface_tree(popup_surface, rel, (0, 0), WindowSurfaceType::ALL)
    {
        let origin = Point::from((
            popup_origin.x + f64::from(hit_loc.x),
            popup_origin.y + f64::from(hit_loc.y),
        ));
        return Some((PointerFocusTarget::Wayland(hit_surface), origin));
    }
    // Check popup geometry rect directly if surface input region wasn't populated.
    let popup_global = Rect::new(
        parent_content_rect.x + popup_rel_loc.x,
        parent_content_rect.y + popup_rel_loc.y,
        popup_geo.size.w.max(1),
        popup_geo.size.h.max(1),
    );
    if rect_contains_f64(popup_global, pos) {
        return Some((
            PointerFocusTarget::Wayland(popup_surface.clone()),
            popup_origin,
        ));
    }
    None
}

/// Hit-test unclipped `xdg_popup`s owned by `window_id` (front-to-back).
fn hit_test_window_popups(
    state: &LeafState,
    window_id: WindowId,
    parent_content_rect: Rect,
    pos: Point<f64, Logical>,
) -> Option<(PointerFocusTarget, Point<f64, Logical>)> {
    let ManagedWindow::Wayland(toplevel) = state.mapped_windows.get(&window_id)? else {
        return None;
    };
    let mut iter = PopupManager::popups_for_surface(toplevel.wl_surface());
    let first = iter.next()?;
    let Some(second) = iter.next() else {
        return hit_test_single_popup(&first.0, first.1, parent_content_rect, pos);
    };
    let mut popups = Vec::with_capacity(4);
    popups.push(first);
    popups.push(second);
    popups.extend(iter);
    for (popup, popup_rel_loc) in popups.into_iter().rev() {
        if let Some(hit) = hit_test_single_popup(&popup, popup_rel_loc, parent_content_rect, pos) {
            return Some(hit);
        }
    }
    None
}

/// Hit-test split dividers on `layout` (only when tiled mode is visible and no floating
/// window covers `pos`).
#[must_use]
pub fn hit_test_divider(
    layout: &WorkspaceLayout,
    pos: Point<f64, Logical>,
) -> Option<&SplitDivider> {
    if layout.fullscreen.is_some() || layout.monocle_window.is_some() {
        return None;
    }
    for fl in &layout.floating {
        if rect_contains_f64(fl.frame_rect, pos) {
            return None;
        }
    }
    for div in &layout.dividers {
        let expanded = match div.axis {
            SplitAxis::Horizontal => Rect::new(
                div.rect.x - DIVIDER_HIT_HALF_WIDTH,
                div.rect.y,
                div.rect.width + DIVIDER_HIT_HALF_WIDTH * 2,
                div.rect.height,
            ),
            SplitAxis::Vertical => Rect::new(
                div.rect.x,
                div.rect.y - DIVIDER_HIT_HALF_WIDTH,
                div.rect.width,
                div.rect.height + DIVIDER_HIT_HALF_WIDTH * 2,
            ),
        };
        if rect_contains_f64(expanded, pos) {
            return Some(div);
        }
    }
    None
}
