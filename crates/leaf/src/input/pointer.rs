//! Pointer hit-testing, click-to-focus, `focus_follows_mouse`, interactive move/resize,
//! tiled drag-to-reposition (`RepositionNode`) with drop-zone preview, direct split-divider
//! dragging, cursor shape updates, and configure-coalescing coordination.

use std::collections::HashSet;

use leaf_config::Modifier;
use leaf_core::tree::{self, NodeKind, PreselectTarget};
use leaf_core::{
    CoreAction, CoreEvent, Direction, DropPlacement, FocusDirection, FocusTarget, LeafContent,
    MonitorId, MonitorTarget, NodeId, Rect, SplitAxis, SplitDivider, WindowId, WorkspaceLayout,
    geometry, layout,
};
use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputTime,
    PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
};
use smithay::desktop::utils;
use smithay::desktop::{self, PopupManager, WindowSurfaceType};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, CursorIcon, CursorImageStatus, MotionEvent, RelativeMotionEvent,
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use smithay::wayland::shell::wlr_layer::{KeyboardInteractivity, Layer as WlrLayer};
use tracing::{debug, warn};

use crate::handlers::pointer_constraints::{self, ActiveConstraint};
use crate::input::keybinds;
use crate::render;
use crate::state::{LeafState, ManagedWindow};

/// Linux evdev button code for primary (left) mouse button.
pub const BTN_LEFT: u32 = 0x110;
/// Linux evdev button code for secondary (right) mouse button.
pub const BTN_RIGHT: u32 = 0x111;
/// Linux evdev button code for middle mouse button.
pub const BTN_MIDDLE: u32 = 0x112;

/// Half-width (in logical px) of the hit-test grab slop around split dividers so
/// even zero-gap (`1px`) dividers are effortless to grab.
const DIVIDER_HIT_HALF_WIDTH: i32 = 4;

/// Minimum logical width/height when interactively resizing a floating window.
const MIN_FLOATING_DIM: i32 = 50;

/// Drop-zone preview state during a tiled `Mod4 + left-drag` reposition gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DropPreview {
    pub target_node_id: NodeId,
    pub placement: DropPlacement,
    pub preview_rect: Rect,
    pub monitor_id: MonitorId,
}

/// One axis of a tiled `Mod4 + right-drag` split resize.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TiledAxisResize {
    pub split_id: NodeId,
    pub divider_index: usize,
    pub pair_rect: Rect,
    pub start_ratio: f32,
    pub last_applied_ratio: f32,
}

/// Active compositor-owned interactive pointer grab paired with the evdev button code
/// that initiated it.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivePointerGrab {
    /// Evdev button code that initiated this grab (e.g. `BTN_LEFT`, `BTN_RIGHT`).
    pub button: u32,
    /// Grab kind and per-grab tracking state.
    pub kind: PointerGrab,
}

/// Active compositor-owned interactive pointer grab kind.
#[derive(Debug, Clone, PartialEq)]
pub enum PointerGrab {
    /// Moving a floating window (`Mod4 + left-drag`).
    MoveFloating {
        window_id: WindowId,
        start_pos: Point<f64, Logical>,
        last_applied_dx: i32,
        last_applied_dy: i32,
    },
    /// Resizing a floating window (`Mod4 + right-drag`).
    ResizeFloating {
        window_id: WindowId,
        start_pos: Point<f64, Logical>,
        start_rect: Rect,
        last_applied_rect: Rect,
        resize_left: bool,
        resize_top: bool,
    },
    /// Dragging a tiled node to reposition it (`Mod4 + left-drag` on a tiled window).
    RepositionTiled {
        source_node_id: NodeId,
        drop_target: Option<DropPreview>,
    },
    /// Directly dragging an N-ary split divider (left-drag on a divider).
    SplitDivider {
        split_id: NodeId,
        divider_index: usize,
        axis: SplitAxis,
        pair_rect: Rect,
        last_applied_ratio: f32,
    },
    /// Resizing tiled split ancestor(s) (`Mod4 + right-drag` on a tiled window).
    ResizeTiled {
        h_split: Option<TiledAxisResize>,
        v_split: Option<TiledAxisResize>,
        start_pos: Point<f64, Logical>,
    },
    /// Marquee range select (`Shift + left-drag` in Normal/Quasi-Normal mode), snapping live
    /// to the minimal covering `FocusTarget` (`TiledNode` or canonical `TiledSlice`).
    MarqueeSelect {
        monitor_id: MonitorId,
        start_pos: Point<f64, Logical>,
        target: Option<FocusTarget>,
        preview_rect: Option<Rect>,
    },
}

impl PointerGrab {
    /// Returns `true` if this grab continuously resizes windows and therefore enables
    /// interactive configure-coalescing.
    #[must_use]
    pub const fn is_interactive_resize(&self) -> bool {
        matches!(
            self,
            Self::ResizeFloating { .. } | Self::SplitDivider { .. } | Self::ResizeTiled { .. }
        )
    }
}

/// Result of hit-testing a point in global logical coordinates.
#[derive(Debug, Clone)]
pub struct HitTestResult {
    pub monitor_id: MonitorId,
    pub window_id: Option<WindowId>,
    pub surface: Option<(WlSurface, Point<f64, Logical>)>,
    pub is_popup: bool,
    /// When the hit landed on a `wlr-layer-shell` surface (or its popup), the root layer
    /// surface, its layer tier, and its committed `KeyboardInteractivity`.
    pub layer_surface: Option<(WlSurface, WlrLayer, KeyboardInteractivity)>,
}

impl HitTestResult {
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

/// Runtime pointer tracking state owned by [`LeafState`].
#[derive(Debug, Clone, Default)]
pub struct PointerState {
    /// Current pointer location in global logical coordinates.
    pub location: Point<f64, Logical>,
    /// Last raw absolute pointer coordinate (used by `winit`/headless to compute frame-to-frame
    /// relative deltas even when `location` is pinned by a pointer lock).
    pub last_absolute_location: Option<Point<f64, Logical>>,
    /// Active compositor interactive grab, if any.
    pub grab: Option<ActivePointerGrab>,
    /// Last hovered window (used to debounce `focus_follows_mouse`).
    pub last_hovered_window: Option<WindowId>,
    /// Whether the compositor is currently overriding the cursor shape (e.g. divider hover/grab).
    pub compositor_cursor_override: bool,
    /// Last monitor that rendered the cursor (cleared on cross-monitor transitions so no ghost
    /// cursor remains on the previous output).
    pub last_cursor_monitor: Option<MonitorId>,
    /// Pointer button codes whose `Pressed` event was intercepted by the compositor so
    /// their matching `Released` event is also suppressed (zero button-leak to clients).
    pub suppressed_buttons: HashSet<u32>,
    /// Pointer button codes currently held down on the seat (used to validate client-initiated
    /// interactive move/resize requests).
    pub pressed_buttons: HashSet<u32>,
}

impl PointerState {
    /// If a tiled drag-to-reposition drop preview is active on `monitor_id`, return its rect.
    #[must_use]
    pub fn drop_preview_rect_for_monitor(&self, monitor_id: MonitorId) -> Option<Rect> {
        match &self.grab {
            Some(ActivePointerGrab {
                kind:
                    PointerGrab::RepositionTiled {
                        drop_target: Some(preview),
                        ..
                    },
                ..
            }) if preview.monitor_id == monitor_id => Some(preview.preview_rect),
            _ => None,
        }
    }

    /// If a `Shift + left-drag` marquee selection preview is active on `monitor_id`, return its snapped rect.
    #[must_use]
    pub fn marquee_preview_rect_for_monitor(&self, monitor_id: MonitorId) -> Option<Rect> {
        match &self.grab {
            Some(ActivePointerGrab {
                kind:
                    PointerGrab::MarqueeSelect {
                        monitor_id: mid,
                        preview_rect,
                        ..
                    },
                ..
            }) if *mid == monitor_id => *preview_rect,
            _ => None,
        }
    }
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

/// Perform a single-pass monitor lookup, layout computation, and front-to-back hit-test at `pos`.
///
/// Returning the computed [`WorkspaceLayout`] alongside [`HitTestResult`] lets callers (such as
/// 1000 Hz pointer motion and button press handlers) reuse the layout for divider hit-testing and
/// drag initiation without recomputing it multiple times per event.
#[must_use]
fn hit_test_and_layout(
    state: &LeafState,
    pos: Point<f64, Logical>,
) -> Option<(HitTestResult, Option<WorkspaceLayout>)> {
    let monitor_id = monitor_at(state, pos)?;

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
                Some((hit_surface, origin))
            } else if rect_contains_f64(monitor.geometry, pos) {
                Some((ls.wl_surface().clone(), output_origin))
            } else {
                None
            }
        });
        return Some((
            HitTestResult {
                monitor_id,
                window_id: None,
                surface,
                is_popup: false,
                layer_surface: None,
            },
            None,
        ));
    }

    let layout = layout::compute_layout(&state.core, monitor_id)?;
    let hit = hit_test_with_layout(state, monitor_id, &layout, pos);
    Some((hit, Some(layout)))
}

fn hit_test_with_layout(
    state: &LeafState,
    monitor_id: MonitorId,
    layout: &WorkspaceLayout,
    pos: Point<f64, Logical>,
) -> HitTestResult {
    // 0. `Overlay` layer sits above everything (including fullscreen & transients).
    if let Some(hit) = hit_test_layer(state, monitor_id, WlrLayer::Overlay, pos) {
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
        for fl in layout.floating.iter().rev().filter(|f| f.above_fullscreen) {
            if let Some(hit) = hit_test_window_popups(state, fl.window_id, fl.content_rect, pos) {
                return HitTestResult {
                    monitor_id,
                    window_id: Some(fl.window_id),
                    surface: Some(hit),
                    is_popup: true,
                    layer_surface: None,
                };
            }
        }
        // 2. `above_fullscreen` dialogs.
        for fl in layout.floating.iter().rev().filter(|f| f.above_fullscreen) {
            if rect_contains_f64(fl.frame_rect, pos) {
                let surface = hit_test_window_surface(state, fl.window_id, fl.content_rect, pos);
                return HitTestResult {
                    monitor_id,
                    window_id: Some(fl.window_id),
                    surface,
                    is_popup: false,
                    layer_surface: None,
                };
            }
        }
        // 3. Popups of fullscreen window.
        if let Some(hit) = hit_test_window_popups(state, fs_wid, fs_rect, pos) {
            return HitTestResult {
                monitor_id,
                window_id: Some(fs_wid),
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
                surface,
                is_popup: false,
                layer_surface: None,
            };
        }

        return HitTestResult {
            monitor_id,
            window_id: None,
            surface: None,
            is_popup: false,
            layer_surface: None,
        };
    }

    // Case B: Normal (non-fullscreen) composition.

    // 1. `Top` layer surfaces (e.g. `waybar`, `mako`, `wob`).
    if let Some(hit) = hit_test_layer(state, monitor_id, WlrLayer::Top, pos) {
        return hit;
    }

    // 2. Popups of floating windows (topmost first).
    for fl in layout.floating.iter().rev() {
        if let Some(hit) = hit_test_window_popups(state, fl.window_id, fl.content_rect, pos) {
            return HitTestResult {
                monitor_id,
                window_id: Some(fl.window_id),
                surface: Some(hit),
                is_popup: true,
                layer_surface: None,
            };
        }
    }

    // 3. Floating windows (topmost first).
    for fl in layout.floating.iter().rev() {
        if rect_contains_f64(fl.frame_rect, pos) {
            let surface = hit_test_window_surface(state, fl.window_id, fl.content_rect, pos);
            return HitTestResult {
                monitor_id,
                window_id: Some(fl.window_id),
                surface,
                is_popup: false,
                layer_surface: None,
            };
        }
    }

    // 4. Monocle or tiled windows (popups first, then window surfaces).
    if let Some((monocle_wid, monocle_rect)) = layout.monocle_window {
        if let Some(hit) = hit_test_window_popups(state, monocle_wid, monocle_rect, pos) {
            return HitTestResult {
                monitor_id,
                window_id: Some(monocle_wid),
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
                surface,
                is_popup: false,
                layer_surface: None,
            };
        }
    } else {
        // Dedicated unclipped popup pass for tiled windows.
        for leaf in &layout.leaves {
            if let LeafContent::Window(wid) = leaf.content
                && let Some(hit) = hit_test_window_popups(state, wid, leaf.content_rect, pos)
            {
                return HitTestResult {
                    monitor_id,
                    window_id: Some(wid),
                    surface: Some(hit),
                    is_popup: true,
                    layer_surface: None,
                };
            }
        }

        // Tiled windows.
        for leaf in &layout.leaves {
            if let LeafContent::Window(wid) = leaf.content
                && rect_contains_f64(leaf.frame_rect, pos)
            {
                let surface = hit_test_window_surface(state, wid, leaf.content_rect, pos);
                return HitTestResult {
                    monitor_id,
                    window_id: Some(wid),
                    surface,
                    is_popup: false,
                    layer_surface: None,
                };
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
                surface: Some((hit_surface, origin)),
                is_popup: true,
                layer_surface: Some((layer.wl_surface().clone(), layer_kind, interactivity)),
            });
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
                surface: Some((hit_surface, origin)),
                is_popup: false,
                layer_surface: Some((layer.wl_surface().clone(), layer_kind, interactivity)),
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
        if !x11.alive() || !x11.is_mapped() {
            continue;
        }
        let Some(surface) = x11.wl_surface() else {
            continue;
        };
        let geo = x11.geometry();
        let origin = Point::<f64, Logical>::from((f64::from(geo.loc.x), f64::from(geo.loc.y)));
        let rel = pos - origin;
        if let Some((hit_surface, hit_loc)) =
            utils::under_from_surface_tree(&surface, rel, (0, 0), WindowSurfaceType::ALL)
        {
            let hit_origin = Point::from((
                origin.x + f64::from(hit_loc.x),
                origin.y + f64::from(hit_loc.y),
            ));
            return Some(HitTestResult {
                monitor_id,
                window_id: None,
                surface: Some((hit_surface, hit_origin)),
                is_popup: true,
                layer_surface: None,
            });
        }
        let global_rect = Rect::new(geo.loc.x, geo.loc.y, geo.size.w.max(1), geo.size.h.max(1));
        if rect_contains_f64(global_rect, pos) {
            return Some(HitTestResult {
                monitor_id,
                window_id: None,
                surface: Some((surface, origin)),
                is_popup: true,
                layer_surface: None,
            });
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
) -> Option<(WlSurface, Point<f64, Logical>)> {
    if !rect_contains_f64(content_rect, pos) {
        return None;
    }
    let window = state.mapped_windows.get(&window_id)?;
    let surface = window.wl_surface()?;
    let geo_loc = if window.is_x11() {
        Point::from((0, 0))
    } else {
        render::window_geometry_loc(&surface)
    };
    let surface_origin = Point::<f64, Logical>::from((
        f64::from(content_rect.x - geo_loc.x),
        f64::from(content_rect.y - geo_loc.y),
    ));
    let rel = pos - surface_origin;
    if let Some((hit_surface, hit_loc)) =
        utils::under_from_surface_tree(&surface, rel, (0, 0), WindowSurfaceType::ALL)
    {
        let origin = Point::from((
            surface_origin.x + f64::from(hit_loc.x),
            surface_origin.y + f64::from(hit_loc.y),
        ));
        return Some((hit_surface, origin));
    }
    // Fallback to the root surface when inside `content_rect` (e.g. headless tests
    // where a minimal buffer or input region is committed).
    Some((surface, surface_origin))
}

/// Hit-test a single unclipped `xdg_popup`.
fn hit_test_single_popup(
    popup: &desktop::PopupKind,
    popup_rel_loc: Point<i32, Logical>,
    parent_content_rect: Rect,
    pos: Point<f64, Logical>,
) -> Option<(WlSurface, Point<f64, Logical>)> {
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
        return Some((hit_surface, origin));
    }
    // Check popup geometry rect directly if surface input region wasn't populated.
    let popup_global = Rect::new(
        parent_content_rect.x + popup_rel_loc.x,
        parent_content_rect.y + popup_rel_loc.y,
        popup_geo.size.w.max(1),
        popup_geo.size.h.max(1),
    );
    if rect_contains_f64(popup_global, pos) {
        return Some((popup_surface.clone(), popup_origin));
    }
    None
}

/// Hit-test unclipped `xdg_popup`s owned by `window_id` (front-to-back).
fn hit_test_window_popups(
    state: &LeafState,
    window_id: WindowId,
    parent_content_rect: Rect,
    pos: Point<f64, Logical>,
) -> Option<(WlSurface, Point<f64, Logical>)> {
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

/// Hit-test BSP split dividers on `layout` (only when tiled mode is visible and no floating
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

/// Compute the drop placement (`Swap` in center 40%, `Split(Direction)` near edges) and
/// preview rect when dragging a tiled node over `target_rect`.
#[must_use]
pub fn compute_drop_placement(
    target_rect: Rect,
    pos: Point<f64, Logical>,
) -> (DropPlacement, Rect) {
    let w = f64::from(target_rect.width.max(1));
    let h = f64::from(target_rect.height.max(1));
    let nx = ((pos.x - f64::from(target_rect.x)) / w).clamp(0.0, 1.0);
    let ny = ((pos.y - f64::from(target_rect.y)) / h).clamp(0.0, 1.0);

    // Center 40% box => Swap.
    if (0.3..=0.7).contains(&nx) && (0.3..=0.7).contains(&ny) {
        return (DropPlacement::Swap, target_rect);
    }

    let dist_west = nx;
    let dist_east = 1.0 - nx;
    let dist_north = ny;
    let dist_south = 1.0 - ny;

    let min_dist = dist_west.min(dist_east).min(dist_north).min(dist_south);
    let dir = if (min_dist - dist_west).abs() < f64::EPSILON {
        Direction::West
    } else if (min_dist - dist_east).abs() < f64::EPSILON {
        Direction::East
    } else if (min_dist - dist_north).abs() < f64::EPSILON {
        Direction::North
    } else {
        Direction::South
    };

    let (first, second) = match dir.split_axis() {
        SplitAxis::Horizontal => target_rect.split_horizontal(0.5),
        SplitAxis::Vertical => target_rect.split_vertical(0.5),
    };
    let preview = if dir.is_first_child() { first } else { second };
    (DropPlacement::Split(dir), preview.clamp_min_one())
}

/// Handle a relative pointer motion event from a backend (e.g. `libinput`).
pub fn handle_pointer_motion<B: InputBackend>(state: &mut LeafState, event: B::PointerMotionEvent) {
    handle_pointer_motion_relative(state, event.delta(), event.delta_unaccel(), event.time());
}

/// Process a relative pointer motion delta (used by `libinput` backend and tests).
pub fn handle_pointer_motion_relative(
    state: &mut LeafState,
    delta: Point<f64, Logical>,
    delta_unaccel: Point<f64, Logical>,
    time: InputTime,
) {
    if !delta.x.is_finite()
        || !delta.y.is_finite()
        || !delta_unaccel.x.is_finite()
        || !delta_unaccel.y.is_finite()
    {
        return;
    }
    state.pointer.last_absolute_location = None;
    let prev = state.pointer.location;
    let target = Point::from((prev.x + delta.x, prev.y + delta.y));
    if !target.x.is_finite() || !target.y.is_finite() {
        return;
    }
    let candidate = clamp_pointer_to_outputs_from(state, Some(prev), target);
    handle_pointer_motion_inner(state, candidate, delta, delta_unaccel, time);
}

/// Handle an absolute pointer motion event from a backend (e.g. `winit`).
pub fn handle_pointer_motion_absolute<B: InputBackend>(
    state: &mut LeafState,
    event: B::PointerMotionAbsoluteEvent,
    output_monitor: Option<MonitorId>,
) {
    let monitor_id = output_monitor.or(state.core.focused_monitor);
    let Some(monitor) = monitor_id.and_then(|mid| state.core.monitors.get(mid)) else {
        return;
    };
    let g = monitor.geometry;
    let pos = event.position_transformed((g.width, g.height).into());
    let global_pos = Point::from((f64::from(g.x) + pos.x, f64::from(g.y) + pos.y));
    handle_pointer_motion_at(state, global_pos, event.time());
}

/// Process pointer motion to global logical coordinate `location` (used by backends & tests).
pub fn handle_pointer_motion_at(
    state: &mut LeafState,
    location: Point<f64, Logical>,
    time: InputTime,
) {
    if !location.x.is_finite() || !location.y.is_finite() {
        return;
    }
    let prev = state
        .pointer
        .last_absolute_location
        .unwrap_or(state.pointer.location);
    let delta = Point::from((location.x - prev.x, location.y - prev.y));
    if !delta.x.is_finite() || !delta.y.is_finite() {
        return;
    }
    state.pointer.last_absolute_location = Some(location);
    handle_pointer_motion_inner(state, location, delta, delta, time);
}

fn handle_pointer_motion_inner(
    state: &mut LeafState,
    location: Point<f64, Logical>,
    delta: Point<f64, Logical>,
    delta_unaccel: Point<f64, Logical>,
    time: InputTime,
) {
    state.reconcile_session_lock();
    state.notify_idle_activity();

    if state.is_session_locked() {
        state.pointer.location = location;
        state.request_cursor_redraw();
        pointer_constraints::deactivate_active_constraint(state, false);
        if state.pointer.grab.is_some() {
            cancel_active_grab(state);
        }
        if state.pointer.compositor_cursor_override {
            clear_compositor_cursor(state);
        }
        let hit = hit_test(state, location);
        if let Some(pointer) = state.seat.get_pointer() {
            let serial = SERIAL_COUNTER.next_serial();
            let under = hit.and_then(|h| h.surface);
            pointer.motion(
                state,
                under,
                &MotionEvent {
                    location,
                    serial,
                    time,
                },
            );
            pointer.frame(state);
        }
        return;
    }

    if state.pointer.grab.is_some() {
        state.pointer.location = location;
        state.request_cursor_redraw();
        pointer_constraints::deactivate_active_constraint(state, false);
        update_active_grab(state, location);
        return;
    }

    // Enforce active `zwp_pointer_constraints_v1` lock or confinement.
    if let Some(active) = pointer_constraints::active_constraint(state) {
        match active {
            ActiveConstraint::Locked { surface, origin } => {
                // Pointer stays pinned at `state.pointer.location`; deliver relative motion only.
                if let Some(pointer) = state.seat.get_pointer() {
                    pointer.relative_motion(
                        state,
                        Some((surface, origin)),
                        &RelativeMotionEvent {
                            delta,
                            delta_unaccel,
                            time,
                        },
                    );
                    pointer.frame(state);
                }
                return;
            }
            ActiveConstraint::Confined {
                surface,
                origin,
                bounds,
                region,
            } => {
                let prev_local = Point::from((
                    state.pointer.location.x - origin.x,
                    state.pointer.location.y - origin.y,
                ));
                let cand_local = Point::from((location.x - origin.x, location.y - origin.y));
                let clamped_local = pointer_constraints::clamp_confined_position(
                    cand_local,
                    prev_local,
                    bounds,
                    region.as_ref(),
                );
                let clamped_global = clamp_pointer_to_outputs(
                    state,
                    Point::from((origin.x + clamped_local.x, origin.y + clamped_local.y)),
                );
                state.pointer.location = clamped_global;
                state.request_cursor_redraw();

                if let Some(pointer) = state.seat.get_pointer() {
                    let serial = SERIAL_COUNTER.next_serial();
                    pointer.motion(
                        state,
                        Some((surface.clone(), origin)),
                        &MotionEvent {
                            location: clamped_global,
                            serial,
                            time,
                        },
                    );
                    pointer.relative_motion(
                        state,
                        Some((surface, origin)),
                        &RelativeMotionEvent {
                            delta,
                            delta_unaccel,
                            time,
                        },
                    );
                    pointer.frame(state);
                }
                return;
            }
        }
    }

    state.pointer.location = location;
    state.request_cursor_redraw();

    // Single-pass layout + hit-test reused for divider hover cursor, `focus_follows_mouse`,
    // and client pointer forwarding.
    let (hit, layout) = match hit_test_and_layout(state, location) {
        Some((hit, layout)) => (Some(hit), layout),
        None => (None, None),
    };
    update_hover_cursor_with_hit(state, location, hit.as_ref(), layout.as_ref());

    if state.config.general.focus_follows_mouse
        && let Some(ref hit) = hit
        && let Some(wid) = hit.window_id
        && state.pointer.last_hovered_window != Some(wid)
    {
        state.pointer.last_hovered_window = Some(wid);
        if state.core.derived_focused_window() != Some(wid) {
            state.apply_core_event(CoreEvent::PointerFocusWindow { window_id: wid });
        } else if state.focus_arbiter.on_demand_layer_surface.is_some() {
            state.focus_arbiter.on_demand_layer_surface = None;
            state.reevaluate_focus();
        }
    } else if let Some(ref hit) = hit {
        state.pointer.last_hovered_window = hit.window_id;
    }

    if let Some(pointer) = state.seat.get_pointer() {
        let serial = SERIAL_COUNTER.next_serial();
        let under = hit.and_then(|h| h.surface);
        pointer.motion(
            state,
            under.clone(),
            &MotionEvent {
                location,
                serial,
                time,
            },
        );
        pointer.relative_motion(
            state,
            under,
            &RelativeMotionEvent {
                delta,
                delta_unaccel,
                time,
            },
        );
        pointer.frame(state);
    }

    // Activate any pending pointer constraint whose region the pointer just entered.
    pointer_constraints::sync_pointer_constraint(state);
}

/// Handle a pointer button event from a backend.
pub fn handle_pointer_button<B: InputBackend>(state: &mut LeafState, event: B::PointerButtonEvent) {
    handle_pointer_button_raw(state, event.button_code(), event.state(), event.time());
}

/// Process a pointer button press/release by raw evdev button code (used by backends & tests).
pub fn handle_pointer_button_raw(
    state: &mut LeafState,
    button: u32,
    button_state: ButtonState,
    time: InputTime,
) {
    state.reconcile_session_lock();
    state.notify_idle_activity();
    match button_state {
        ButtonState::Pressed => {
            state.pointer.pressed_buttons.insert(button);
        }
        ButtonState::Released => {
            state.pointer.pressed_buttons.remove(&button);
        }
    }
    let pos = state.pointer.location;

    if state.is_session_locked() {
        if button_state == ButtonState::Released {
            let suppressed = state.pointer.suppressed_buttons.remove(&button);
            if state.pointer.grab.is_some() {
                cancel_active_grab(state);
            }
            if suppressed {
                return;
            }
        }
        // Forward button events strictly to the currently focused lock surface (if any).
        if let Some(pointer) = state.seat.get_pointer() {
            let serial = SERIAL_COUNTER.next_serial();
            pointer.button(
                state,
                &ButtonEvent {
                    button,
                    state: button_state,
                    serial,
                    time,
                },
            );
            pointer.frame(state);
        }
        return;
    }

    if button_state == ButtonState::Released {
        let was_suppressed = state.pointer.suppressed_buttons.remove(&button);
        if let Some(active) = &state.pointer.grab {
            if button == active.button {
                finish_active_grab(state);
            }
            return;
        }
        if was_suppressed {
            return;
        }
    }

    if button_state == ButtonState::Pressed {
        // While a compositor grab is active, swallow all concurrent button presses so a
        // secondary button can neither overwrite the active grab (leaking
        // `interactive_resize_active`) nor leak through to clients underneath.
        if state.pointer.grab.is_some() {
            state.pointer.suppressed_buttons.insert(button);
            return;
        }

        let interaction_active = is_interaction_mode_active(state);
        let (hit, layout) = match hit_test_and_layout(state, pos) {
            Some((hit, layout)) => (Some(hit), layout),
            None => (None, None),
        };

        // 1. Unified Normal / Quasi-Normal pointer gestures (Mod4 held OR Latched Normal):
        //    - `Middle-click`: focus clicked leaf and toggle persistent `Mark` (`Space`)
        //    - `Shift + left-drag`: marquee range select (`select_marquee` LCA)
        //    - `Left-click/drag` or `Right-drag`: select/move/reposition or resize
        if interaction_active {
            if button == BTN_MIDDLE {
                state.pointer.suppressed_buttons.insert(button);
                if focus_tiled_or_window_at(state, pos, hit.as_ref(), layout.as_ref()) {
                    let _ = state.apply_core_action(CoreAction::ToggleMark);
                }
                return;
            }
            if button == BTN_LEFT && is_shift_held(state) {
                state.pointer.suppressed_buttons.insert(button);
                if !hit
                    .as_ref()
                    .is_some_and(HitTestResult::is_above_workspace_layer)
                    && let Some(ref hit) = hit
                    && layout
                        .as_ref()
                        .is_some_and(|l| l.fullscreen.is_none() && l.monocle_window.is_none())
                {
                    let monitor_id = hit.monitor_id;
                    if state.core.focused_monitor != Some(monitor_id)
                        && let Some(mon_name) = state
                            .core
                            .monitors
                            .get(monitor_id)
                            .map(|m| m.output_name.clone())
                    {
                        let _ = state.apply_core_action(CoreAction::FocusMonitor {
                            target: MonitorTarget::Name(mon_name),
                        });
                    }
                    let drag_rect = normalized_drag_rect(pos, pos);
                    let (target, preview_rect) =
                        compute_marquee_preview(state, monitor_id, drag_rect);
                    pointer_constraints::deactivate_active_constraint(state, false);
                    state.pointer.grab = Some(ActivePointerGrab {
                        button,
                        kind: PointerGrab::MarqueeSelect {
                            monitor_id,
                            start_pos: pos,
                            target,
                            preview_rect,
                        },
                    });
                    state.redraw_requested.insert(monitor_id);
                    set_compositor_cursor(state, CursorIcon::Crosshair);
                }
                return;
            }
            if button == BTN_LEFT || button == BTN_RIGHT {
                state.pointer.suppressed_buttons.insert(button);
                if let Some(ref hit) = hit {
                    if let Some(wid) = hit.window_id {
                        state.apply_core_event(CoreEvent::PointerFocusWindow { window_id: wid });
                        if try_start_mod_drag(state, wid, hit.monitor_id, button, pos) {
                            pointer_constraints::deactivate_active_constraint(state, false);
                        }
                    } else if button == BTN_LEFT {
                        // Allow selecting an empty tiled receptacle in Normal / Quasi-Normal mode.
                        let _ = focus_tiled_leaf_at(state, pos, Some(hit), layout.as_ref());
                    }
                }
                return;
            }
        }

        // 2. Direct split-divider drag (left button on a divider, no modifier needed).
        // Skip only if an `Overlay`/`Top` layer surface covers `pos` (never block on `Background`/`Bottom`).
        if button == BTN_LEFT
            && !hit
                .as_ref()
                .is_some_and(HitTestResult::is_above_workspace_layer)
            && let Some(ref hit) = hit
            && let Some(ref layout) = layout
            && try_start_divider_drag(state, pos, button, hit.monitor_id, layout)
        {
            pointer_constraints::deactivate_active_constraint(state, false);
            state.pointer.suppressed_buttons.insert(button);
            return;
        }

        // 3. Normal click-to-focus.
        if let Some(hit) = hit {
            if !hit.is_popup && state.focus_arbiter.popup_grab_surface.is_some() {
                state.focus_arbiter.popup_grab_surface = None;
                state.reevaluate_focus();
            }

            if let Some((layer_surface, _layer, interactivity)) = hit.layer_surface {
                if interactivity == KeyboardInteractivity::OnDemand {
                    state.focus_arbiter.on_demand_layer_surface = Some(layer_surface);
                    state.reevaluate_focus();
                } else {
                    if state.focus_arbiter.on_demand_layer_surface.is_some() {
                        state.focus_arbiter.on_demand_layer_surface = None;
                        state.reevaluate_focus();
                    }
                    if state.core.focused_monitor != Some(hit.monitor_id)
                        && let Some(mon_name) = state
                            .core
                            .monitors
                            .get(hit.monitor_id)
                            .map(|m| m.output_name.clone())
                    {
                        let _ = state.apply_core_action(CoreAction::FocusMonitor {
                            target: MonitorTarget::Name(mon_name),
                        });
                    }
                }
            } else {
                if state.focus_arbiter.on_demand_layer_surface.is_some() {
                    state.focus_arbiter.on_demand_layer_surface = None;
                    state.reevaluate_focus();
                }
                if let Some(wid) = hit.window_id {
                    state.apply_core_event(CoreEvent::PointerFocusWindow { window_id: wid });
                } else if state.core.focused_monitor != Some(hit.monitor_id)
                    && let Some(mon_name) = state
                        .core
                        .monitors
                        .get(hit.monitor_id)
                        .map(|m| m.output_name.clone())
                {
                    let _ = state.apply_core_action(CoreAction::FocusMonitor {
                        target: MonitorTarget::Name(mon_name),
                    });
                }
            }
        }
    }

    // Forward button event to the focused Wayland client pointer surface.
    if let Some(pointer) = state.seat.get_pointer() {
        let serial = SERIAL_COUNTER.next_serial();
        pointer.button(
            state,
            &ButtonEvent {
                button,
                state: button_state,
                serial,
                time,
            },
        );
        pointer.frame(state);
    }
}

/// Handle a vertical scroll step in Normal / Quasi-Normal mode (`scroll up` -> `FocusParent`,
/// `scroll down` -> `FocusChild`). Returns `true` if intercepted by the compositor.
pub fn handle_pointer_scroll(state: &mut LeafState, vertical_amount: f64) -> bool {
    if state.is_session_locked() || !is_interaction_mode_active(state) || vertical_amount == 0.0 {
        return false;
    }
    let direction = if vertical_amount < 0.0 {
        FocusDirection::Parent
    } else {
        FocusDirection::Child
    };
    let _ = state.apply_core_action(CoreAction::Focus { direction });
    true
}

/// Handle a pointer scroll/axis event from a backend.
pub fn handle_pointer_axis<B: InputBackend>(state: &mut LeafState, event: B::PointerAxisEvent) {
    state.reconcile_session_lock();
    state.notify_idle_activity();

    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };

    let source = event.source();
    let horizontal_amount = event.amount(Axis::Horizontal).unwrap_or_else(|| {
        event
            .amount_v120(Axis::Horizontal)
            .map_or(0.0, |v| v * 15.0 / 120.0)
    });
    let vertical_amount = event.amount(Axis::Vertical).unwrap_or_else(|| {
        event
            .amount_v120(Axis::Vertical)
            .map_or(0.0, |v| v * 15.0 / 120.0)
    });

    // In Normal / Quasi-Normal mode, vertical scroll steps up/down the tiling tree,
    // and all scroll events (vertical & horizontal) are suppressed from Wayland clients.
    if !state.is_session_locked() && is_interaction_mode_active(state) {
        let _ = handle_pointer_scroll(state, vertical_amount);
        return;
    }

    let mut frame = AxisFrame::new(event.time()).source(source);
    if horizontal_amount != 0.0 {
        frame = frame.value(Axis::Horizontal, horizontal_amount);
        if let Some(discrete) = event.amount_v120(Axis::Horizontal) {
            frame = frame.v120(Axis::Horizontal, discrete.round() as i32);
        }
    } else if source == AxisSource::Finger {
        frame = frame.stop(Axis::Horizontal);
    }
    if vertical_amount != 0.0 {
        frame = frame.value(Axis::Vertical, vertical_amount);
        if let Some(discrete) = event.amount_v120(Axis::Vertical) {
            frame = frame.v120(Axis::Vertical, discrete.round() as i32);
        }
    } else if source == AxisSource::Finger {
        frame = frame.stop(Axis::Vertical);
    }

    pointer.axis(state, frame);
    pointer.frame(state);
}

/// Check if the configured `floating_modifier` (with `--nested-mod` remapping) is held.
fn is_floating_modifier_held(state: &LeafState) -> bool {
    let Some(keyboard) = state.seat.get_keyboard() else {
        return false;
    };
    let mods = keyboard.modifier_state();
    let target_mod =
        keybinds::effective_modifier(state.config.general.floating_modifier, state.nested_mod);
    keybinds::modifier_is_active(&mods, target_mod)
}

/// Returns `true` when unified WM pointer gestures are active (`floating_modifier` held,
/// Quasi-Normal active, or any latched non-default mode).
fn is_interaction_mode_active(state: &LeafState) -> bool {
    is_floating_modifier_held(state) || state.keybinds.is_modal_active()
}

/// Check if `Shift` is currently held on the seat keyboard.
fn is_shift_held(state: &LeafState) -> bool {
    state
        .seat
        .get_keyboard()
        .is_some_and(|kb| keybinds::modifier_is_active(&kb.modifier_state(), Modifier::Shift))
}

/// Focus the window or tiled leaf (including receptacles) under `pos`.
fn focus_tiled_or_window_at(
    state: &mut LeafState,
    pos: Point<f64, Logical>,
    hit: Option<&HitTestResult>,
    layout: Option<&WorkspaceLayout>,
) -> bool {
    if let Some(hit) = hit
        && let Some(wid) = hit.window_id
    {
        state.apply_core_event(CoreEvent::PointerFocusWindow { window_id: wid });
        return true;
    }
    focus_tiled_leaf_at(state, pos, hit, layout)
}

/// Focus any tiled leaf (window or receptacle) under `pos` on its monitor.
fn focus_tiled_leaf_at(
    state: &mut LeafState,
    pos: Point<f64, Logical>,
    hit: Option<&HitTestResult>,
    layout: Option<&WorkspaceLayout>,
) -> bool {
    if hit.is_some_and(HitTestResult::is_above_workspace_layer) {
        return false;
    }
    let Some(monitor_id) = hit.map(|h| h.monitor_id) else {
        return false;
    };
    let Some(layout) = layout else {
        return false;
    };
    if layout.fullscreen.is_some() || layout.monocle_window.is_some() {
        return false;
    }
    let Some(leaf_id) = layout
        .leaves
        .iter()
        .find(|leaf| rect_contains_f64(leaf.raw_rect, pos))
        .map(|leaf| leaf.node_id)
    else {
        return false;
    };
    if state.core.focused_monitor != Some(monitor_id)
        && let Some(mon_name) = state
            .core
            .monitors
            .get(monitor_id)
            .map(|m| m.output_name.clone())
    {
        let _ = state.apply_core_action(CoreAction::FocusMonitor {
            target: MonitorTarget::Name(mon_name),
        });
    }
    state
        .apply_core_action(CoreAction::SetFocusTarget {
            target: FocusTarget::TiledNode(leaf_id),
        })
        .is_ok()
}

/// Build a positive-area logical `Rect` spanning `start..end`.
fn normalized_drag_rect(start: Point<f64, Logical>, end: Point<f64, Logical>) -> Rect {
    let x0 = start.x.min(end.x).floor() as i32;
    let y0 = start.y.min(end.y).floor() as i32;
    let x1 = start.x.max(end.x).ceil() as i32;
    let y1 = start.y.max(end.y).ceil() as i32;
    Rect::new(
        x0,
        y0,
        x1.saturating_sub(x0).max(1),
        y1.saturating_sub(y0).max(1),
    )
}

/// Snap a marquee `drag_rect` on `monitor_id` to its minimal covering `FocusTarget` and raw bounding rect.
fn compute_marquee_preview(
    state: &LeafState,
    monitor_id: MonitorId,
    drag_rect: Rect,
) -> (Option<FocusTarget>, Option<Rect>) {
    let Some(target) = state.core.select_marquee(monitor_id, drag_rect) else {
        return (None, None);
    };
    let Some(ws_id) = state
        .core
        .monitors
        .get(monitor_id)
        .map(|m| m.active_workspace)
    else {
        return (Some(target), None);
    };
    let pt = match target {
        FocusTarget::TiledNode(nid) => PreselectTarget::Node(nid),
        FocusTarget::TiledSlice { parent, start, end } => {
            PreselectTarget::Slice { parent, start, end }
        }
        FocusTarget::Floating(_) => return (Some(target), None),
    };
    let rect = state.core.target_raw_rect(ws_id, pt);
    (Some(target), rect)
}

/// Attempt to start a direct split-divider drag at `pos`.
fn try_start_divider_drag(
    state: &mut LeafState,
    pos: Point<f64, Logical>,
    button: u32,
    monitor_id: MonitorId,
    layout: &WorkspaceLayout,
) -> bool {
    let Some(divider) = hit_test_divider(layout, pos) else {
        return false;
    };
    let split_id = divider.split_id;
    let divider_index = divider.divider_index;
    let axis = divider.axis;

    let Some(monitor) = state.core.monitors.get(monitor_id) else {
        return false;
    };
    let workarea = monitor.workarea;
    let Some(root) = state
        .core
        .workspaces
        .get(monitor.active_workspace)
        .and_then(|ws| ws.root)
    else {
        return false;
    };
    let Some(pair_rect) = tree::slice_rect_in_tree(
        &state.core.nodes,
        root,
        workarea,
        split_id,
        divider_index,
        divider_index + 2,
    ) else {
        return false;
    };
    let initial_ratio = match state.core.nodes.get(split_id).map(|n| &n.kind) {
        Some(NodeKind::Split { children, .. }) if divider_index + 1 < children.len() => {
            let w_left = children[divider_index].weight;
            let w_right = children[divider_index + 1].weight;
            let pair_weight = w_left + w_right;
            if pair_weight > 0.0 {
                geometry::clamp_ratio(w_left / pair_weight)
            } else {
                0.5
            }
        }
        _ => 0.5,
    };

    debug!("starting direct split-divider drag on {split_id:?}[{divider_index}] ({axis:?})");
    state.interactive_resize_active = true;
    state.pointer.grab = Some(ActivePointerGrab {
        button,
        kind: PointerGrab::SplitDivider {
            split_id,
            divider_index,
            axis,
            pair_rect,
            last_applied_ratio: initial_ratio,
        },
    });
    let icon = match axis {
        SplitAxis::Horizontal => CursorIcon::EwResize,
        SplitAxis::Vertical => CursorIcon::NsResize,
    };
    set_compositor_cursor(state, icon);
    true
}

/// Attempt to start a `Mod4 + left-drag` or `Mod4 + right-drag` grab on `window_id`.
fn try_start_mod_drag(
    state: &mut LeafState,
    window_id: WindowId,
    monitor_id: MonitorId,
    button: u32,
    pos: Point<f64, Logical>,
) -> bool {
    let Some(win) = state.core.windows.get(window_id) else {
        return false;
    };
    let is_floating = win.floating;
    let start_floating_rect = win.floating_rect;
    let ws_id = win.workspace;

    if is_floating {
        if button == BTN_LEFT {
            debug!("starting floating move grab on {window_id:?}");
            state.pointer.grab = Some(ActivePointerGrab {
                button,
                kind: PointerGrab::MoveFloating {
                    window_id,
                    start_pos: pos,
                    last_applied_dx: 0,
                    last_applied_dy: 0,
                },
            });
            set_compositor_cursor(state, CursorIcon::Grabbing);
            return true;
        }
        if button == BTN_RIGHT {
            let Some(layout) = layout::compute_layout(&state.core, monitor_id) else {
                return false;
            };
            let frame_rect = layout
                .floating
                .iter()
                .find(|f| f.window_id == window_id)
                .map_or(start_floating_rect, |f| f.frame_rect);
            let center_x = f64::from(frame_rect.x) + f64::from(frame_rect.width) / 2.0;
            let center_y = f64::from(frame_rect.y) + f64::from(frame_rect.height) / 2.0;
            let resize_left = pos.x < center_x;
            let resize_top = pos.y < center_y;

            debug!("starting floating resize grab on {window_id:?}");
            state.interactive_resize_active = true;
            state.pointer.grab = Some(ActivePointerGrab {
                button,
                kind: PointerGrab::ResizeFloating {
                    window_id,
                    start_pos: pos,
                    start_rect: start_floating_rect,
                    last_applied_rect: start_floating_rect,
                    resize_left,
                    resize_top,
                },
            });
            let icon = match (resize_left, resize_top) {
                (true, true) | (false, false) => CursorIcon::NwseResize,
                (true, false) | (false, true) => CursorIcon::NeswResize,
            };
            set_compositor_cursor(state, icon);
            return true;
        }
        return false;
    }

    // Tiled window: find its leaf node in the layout.
    let Some(layout) = layout::compute_layout(&state.core, monitor_id) else {
        return false;
    };
    if layout.fullscreen.is_some() || layout.monocle_window.is_some() {
        return false;
    }
    let Some(leaf) = layout
        .leaves
        .iter()
        .find(|l| l.content == LeafContent::Window(window_id))
    else {
        return false;
    };
    let node_id = leaf.node_id;

    if button == BTN_LEFT {
        debug!("starting tiled reposition drag on {node_id:?}");
        state.pointer.grab = Some(ActivePointerGrab {
            button,
            kind: PointerGrab::RepositionTiled {
                source_node_id: node_id,
                drop_target: None,
            },
        });
        set_compositor_cursor(state, CursorIcon::Grabbing);
        return true;
    }

    if button == BTN_RIGHT {
        let Some(monitor) = state.core.monitors.get(monitor_id) else {
            return false;
        };
        let workarea = monitor.workarea;
        let Some(root) = state.core.workspaces.get(ws_id).and_then(|ws| ws.root) else {
            return false;
        };

        let h_split = find_ancestor_split(state, root, workarea, node_id, SplitAxis::Horizontal);
        let v_split = find_ancestor_split(state, root, workarea, node_id, SplitAxis::Vertical);
        if h_split.is_none() && v_split.is_none() {
            return false;
        }

        debug!("starting tiled split resize grab on {node_id:?}");
        state.interactive_resize_active = true;
        state.pointer.grab = Some(ActivePointerGrab {
            button,
            kind: PointerGrab::ResizeTiled {
                h_split,
                v_split,
                start_pos: pos,
            },
        });
        let icon = match (h_split.is_some(), v_split.is_some()) {
            (true, true) => CursorIcon::Move,
            (true, false) => CursorIcon::EwResize,
            (false, true) => CursorIcon::NsResize,
            (false, false) => CursorIcon::Default,
        };
        set_compositor_cursor(state, icon);
        return true;
    }

    false
}

/// Walk up from `node_id` to find the nearest ancestor `Split` matching `target_axis`.
fn find_ancestor_split(
    state: &LeafState,
    root: NodeId,
    workarea: Rect,
    node_id: NodeId,
    target_axis: SplitAxis,
) -> Option<TiledAxisResize> {
    let mut child = node_id;
    let mut cur = state.core.nodes.get(node_id)?.parent;
    while let Some(pid) = cur {
        let node = state.core.nodes.get(pid)?;
        if let NodeKind::Split { axis, children } = &node.kind
            && *axis == target_axis
            && let Some(idx) = children.iter().position(|ch| ch.node == child)
        {
            let divider_index = if idx + 1 < children.len() {
                idx
            } else {
                idx.saturating_sub(1)
            };
            if divider_index + 1 >= children.len() {
                return None;
            }
            let pair_rect = tree::slice_rect_in_tree(
                &state.core.nodes,
                root,
                workarea,
                pid,
                divider_index,
                divider_index + 2,
            )?;
            let w_left = children[divider_index].weight;
            let w_right = children[divider_index + 1].weight;
            let pair_weight = w_left + w_right;
            let start_ratio = if pair_weight > 0.0 {
                w_left / pair_weight
            } else {
                0.5
            };
            return Some(TiledAxisResize {
                split_id: pid,
                divider_index,
                pair_rect,
                start_ratio,
                last_applied_ratio: geometry::clamp_ratio(start_ratio),
            });
        }
        child = pid;
        cur = node.parent;
    }
    None
}

/// Update an in-progress interactive grab on pointer motion.
fn update_active_grab(state: &mut LeafState, pos: Point<f64, Logical>) {
    let Some(grab) = state.pointer.grab.as_ref().map(|g| g.kind.clone()) else {
        return;
    };

    match grab {
        PointerGrab::MoveFloating {
            window_id,
            start_pos,
            last_applied_dx,
            last_applied_dy,
        } => {
            let total_dx = (pos.x - start_pos.x).round() as i32;
            let total_dy = (pos.y - start_pos.y).round() as i32;
            let step_dx = total_dx - last_applied_dx;
            let step_dy = total_dy - last_applied_dy;
            if step_dx != 0 || step_dy != 0 {
                if let Err(err) = state.apply_core_action(CoreAction::MoveFloating {
                    window_id,
                    dx: step_dx,
                    dy: step_dy,
                }) {
                    warn!("MoveFloating grab failed: {err}");
                }
                if let Some(ActivePointerGrab {
                    kind:
                        PointerGrab::MoveFloating {
                            last_applied_dx: dx_ref,
                            last_applied_dy: dy_ref,
                            ..
                        },
                    ..
                }) = state.pointer.grab.as_mut()
                {
                    *dx_ref = total_dx;
                    *dy_ref = total_dy;
                }
            }
        }
        PointerGrab::ResizeFloating {
            window_id,
            start_pos,
            start_rect,
            last_applied_rect,
            resize_left,
            resize_top,
        } => {
            let dx = (pos.x - start_pos.x).round() as i32;
            let dy = (pos.y - start_pos.y).round() as i32;
            let min_w = MIN_FLOATING_DIM.min(start_rect.width.max(1));
            let min_h = MIN_FLOATING_DIM.min(start_rect.height.max(1));

            let (new_x, new_w) = if resize_left {
                let w = (start_rect.width - dx).max(min_w);
                let x = start_rect.right() - w;
                (x, w)
            } else {
                (start_rect.x, (start_rect.width + dx).max(min_w))
            };
            let (new_y, new_h) = if resize_top {
                let h = (start_rect.height - dy).max(min_h);
                let y = start_rect.bottom() - h;
                (y, h)
            } else {
                (start_rect.y, (start_rect.height + dy).max(min_h))
            };

            let new_rect = Rect::new(new_x, new_y, new_w, new_h);
            if new_rect != last_applied_rect {
                if let Err(err) = state.apply_core_action(CoreAction::SetFloatingRect {
                    window_id,
                    rect: new_rect,
                }) {
                    warn!("SetFloatingRect grab failed: {err}");
                }
                if let Some(ActivePointerGrab {
                    kind:
                        PointerGrab::ResizeFloating {
                            last_applied_rect: rect_ref,
                            ..
                        },
                    ..
                }) = state.pointer.grab.as_mut()
                {
                    *rect_ref = new_rect;
                }
            }
        }
        PointerGrab::SplitDivider {
            split_id,
            divider_index,
            axis,
            pair_rect,
            last_applied_ratio,
        } => {
            let raw_ratio = match axis {
                SplitAxis::Horizontal => {
                    (pos.x - f64::from(pair_rect.x)) / f64::from(pair_rect.width.max(1))
                }
                SplitAxis::Vertical => {
                    (pos.y - f64::from(pair_rect.y)) / f64::from(pair_rect.height.max(1))
                }
            };
            let ratio = geometry::clamp_ratio(raw_ratio as f32);
            if ratio.to_bits() != last_applied_ratio.to_bits() {
                if let Err(err) = state.apply_core_action(CoreAction::SetSplitDivider {
                    split_id,
                    divider_index,
                    ratio,
                }) {
                    warn!("SetSplitDivider divider grab failed: {err}");
                }
                if let Some(ActivePointerGrab {
                    kind:
                        PointerGrab::SplitDivider {
                            last_applied_ratio: ratio_ref,
                            ..
                        },
                    ..
                }) = state.pointer.grab.as_mut()
                {
                    *ratio_ref = ratio;
                }
            }
        }
        PointerGrab::ResizeTiled {
            h_split,
            v_split,
            start_pos,
        } => {
            if let Some(h) = h_split {
                let delta = (pos.x - start_pos.x) / f64::from(h.pair_rect.width.max(1));
                let ratio = geometry::clamp_ratio(h.start_ratio + delta as f32);
                if ratio.to_bits() != h.last_applied_ratio.to_bits() {
                    let _ = state.apply_core_action(CoreAction::SetSplitDivider {
                        split_id: h.split_id,
                        divider_index: h.divider_index,
                        ratio,
                    });
                    if let Some(ActivePointerGrab {
                        kind:
                            PointerGrab::ResizeTiled {
                                h_split: Some(h_ref),
                                ..
                            },
                        ..
                    }) = state.pointer.grab.as_mut()
                    {
                        h_ref.last_applied_ratio = ratio;
                    }
                }
            }
            if let Some(v) = v_split {
                let delta = (pos.y - start_pos.y) / f64::from(v.pair_rect.height.max(1));
                let ratio = geometry::clamp_ratio(v.start_ratio + delta as f32);
                if ratio.to_bits() != v.last_applied_ratio.to_bits() {
                    let _ = state.apply_core_action(CoreAction::SetSplitDivider {
                        split_id: v.split_id,
                        divider_index: v.divider_index,
                        ratio,
                    });
                    if let Some(ActivePointerGrab {
                        kind:
                            PointerGrab::ResizeTiled {
                                v_split: Some(v_ref),
                                ..
                            },
                        ..
                    }) = state.pointer.grab.as_mut()
                    {
                        v_ref.last_applied_ratio = ratio;
                    }
                }
            }
        }
        PointerGrab::RepositionTiled {
            source_node_id,
            drop_target: prev_target,
        } => {
            let new_target = compute_tiled_drop_target(state, source_node_id, pos);
            if new_target != prev_target {
                if let Some(prev) = prev_target {
                    state.redraw_requested.insert(prev.monitor_id);
                }
                if let Some(next) = new_target {
                    state.redraw_requested.insert(next.monitor_id);
                }
                if let Some(ActivePointerGrab {
                    kind: PointerGrab::RepositionTiled { drop_target, .. },
                    ..
                }) = state.pointer.grab.as_mut()
                {
                    *drop_target = new_target;
                }
            }
        }
        PointerGrab::MarqueeSelect {
            monitor_id,
            start_pos,
            target: prev_target,
            preview_rect: prev_rect,
        } => {
            let drag_rect = normalized_drag_rect(start_pos, pos);
            let (new_target, new_rect) = compute_marquee_preview(state, monitor_id, drag_rect);
            if new_target != prev_target || new_rect != prev_rect {
                state.redraw_requested.insert(monitor_id);
                if let Some(ActivePointerGrab {
                    kind:
                        PointerGrab::MarqueeSelect {
                            target,
                            preview_rect,
                            ..
                        },
                    ..
                }) = state.pointer.grab.as_mut()
                {
                    *target = new_target;
                    *preview_rect = new_rect;
                }
            }
        }
    }
}

/// Compute the candidate [`DropPreview`] under `pos` for a tiled reposition drag.
fn compute_tiled_drop_target(
    state: &LeafState,
    source_node_id: NodeId,
    pos: Point<f64, Logical>,
) -> Option<DropPreview> {
    let monitor_id = monitor_at(state, pos)?;
    let layout = layout::compute_layout(&state.core, monitor_id)?;
    if layout.fullscreen.is_some() || layout.monocle_window.is_some() {
        return None;
    }
    for leaf in &layout.leaves {
        if leaf.node_id != source_node_id && rect_contains_f64(leaf.frame_rect, pos) {
            let (placement, preview_rect) = compute_drop_placement(leaf.frame_rect, pos);
            return Some(DropPreview {
                target_node_id: leaf.node_id,
                placement,
                preview_rect,
                monitor_id,
            });
        }
    }
    None
}

/// Cancel an active interactive grab without applying any drop action (e.g. on focus loss
/// or when the grabbed window/split is destroyed mid-drag).
pub fn cancel_active_grab(state: &mut LeafState) {
    let Some(active) = state.pointer.grab.take() else {
        return;
    };

    let was_resize = active.kind.is_interactive_resize();
    match active.kind {
        PointerGrab::RepositionTiled {
            drop_target: Some(preview),
            ..
        } => {
            state.redraw_requested.insert(preview.monitor_id);
        }
        PointerGrab::MarqueeSelect { monitor_id, .. } => {
            state.redraw_requested.insert(monitor_id);
        }
        _ => {}
    }

    if was_resize {
        state.interactive_resize_active = false;
        state.flush_coalesced_configures();
    }

    clear_compositor_cursor(state);
    update_hover_cursor(state, state.pointer.location);
}

/// Cancel the active pointer grab if its target window or tree node no longer exists in `leaf-core`.
///
/// Also clears `RepositionTiled.drop_target` if its target node or monitor was removed while the
/// source node remains alive.
pub fn cancel_grab_if_invalidated(state: &mut LeafState) {
    let invalid = match state.pointer.grab.as_ref().map(|g| &g.kind) {
        None => return,
        Some(
            PointerGrab::MoveFloating { window_id, .. }
            | PointerGrab::ResizeFloating { window_id, .. },
        ) => !state
            .core
            .windows
            .get(*window_id)
            .is_some_and(|w| w.floating),
        Some(PointerGrab::RepositionTiled { source_node_id, .. }) => {
            !state.core.nodes.contains_key(*source_node_id)
        }
        Some(PointerGrab::SplitDivider {
            split_id,
            divider_index,
            ..
        }) => !matches!(
            state.core.nodes.get(*split_id).map(|n| &n.kind),
            Some(NodeKind::Split { children, .. }) if *divider_index + 1 < children.len()
        ),
        Some(PointerGrab::ResizeTiled {
            h_split, v_split, ..
        }) => {
            let h_invalid = h_split.is_some_and(|s| {
                !matches!(
                    state.core.nodes.get(s.split_id).map(|n| &n.kind),
                    Some(NodeKind::Split { children, .. }) if s.divider_index + 1 < children.len()
                )
            });
            let v_invalid = v_split.is_some_and(|s| {
                !matches!(
                    state.core.nodes.get(s.split_id).map(|n| &n.kind),
                    Some(NodeKind::Split { children, .. }) if s.divider_index + 1 < children.len()
                )
            });
            h_invalid || v_invalid
        }
        Some(PointerGrab::MarqueeSelect { monitor_id, .. }) => {
            !state.core.monitors.contains_key(*monitor_id)
        }
    };

    if invalid {
        cancel_active_grab(state);
        return;
    }

    if let Some(ActivePointerGrab {
        kind: PointerGrab::RepositionTiled { drop_target, .. },
        ..
    }) = state.pointer.grab.as_mut()
        && let Some(preview) = *drop_target
        && (!state.core.nodes.contains_key(preview.target_node_id)
            || !state.core.monitors.contains_key(preview.monitor_id))
    {
        *drop_target = None;
        if state.core.monitors.contains_key(preview.monitor_id) {
            state.redraw_requested.insert(preview.monitor_id);
        }
    }
}

/// Cancel geometry-dependent grabs (`SplitDivider`, `ResizeTiled`, `MarqueeSelect`) when
/// `monitor_id`'s geometry changes so cached `pair_rect` / marquee coordinates never go stale.
pub fn cancel_geometry_dependent_grab_for_monitor(state: &mut LeafState, monitor_id: MonitorId) {
    let monitor_root = state
        .core
        .monitors
        .get(monitor_id)
        .and_then(|m| state.core.workspaces.get(m.active_workspace))
        .and_then(|ws| ws.root);

    let node_on_monitor = |node_id: NodeId| -> bool {
        let mut cur = node_id;
        while let Some(parent) = state.core.nodes.get(cur).and_then(|n| n.parent) {
            cur = parent;
        }
        monitor_root == Some(cur) || !state.core.nodes.contains_key(node_id)
    };

    let should_cancel = match state.pointer.grab.as_ref().map(|g| &g.kind) {
        Some(PointerGrab::MarqueeSelect {
            monitor_id: grab_mid,
            ..
        }) => *grab_mid == monitor_id,
        Some(PointerGrab::SplitDivider { split_id, .. }) => node_on_monitor(*split_id),
        Some(PointerGrab::ResizeTiled {
            h_split, v_split, ..
        }) => {
            h_split.is_some_and(|s| node_on_monitor(s.split_id))
                || v_split.is_some_and(|s| node_on_monitor(s.split_id))
        }
        _ => false,
    };

    if should_cancel {
        cancel_active_grab(state);
    }
}

/// Complete an active interactive grab on button release.
fn finish_active_grab(state: &mut LeafState) {
    let Some(active) = state.pointer.grab.take() else {
        return;
    };

    let was_resize = active.kind.is_interactive_resize();

    match active.kind {
        PointerGrab::RepositionTiled {
            source_node_id,
            drop_target: Some(preview),
        } => {
            state.redraw_requested.insert(preview.monitor_id);
            if let Err(err) = state.apply_core_action(CoreAction::RepositionNode {
                source: source_node_id,
                target: preview.target_node_id,
                placement: preview.placement,
            }) {
                warn!("RepositionNode drop failed: {err}");
            }
        }
        PointerGrab::MarqueeSelect {
            monitor_id, target, ..
        } => {
            state.redraw_requested.insert(monitor_id);
            if let Some(target) = target
                && let Err(err) = state.apply_core_action(CoreAction::SetFocusTarget { target })
            {
                warn!("MarqueeSelect SetFocusTarget failed: {err}");
            }
        }
        _ => {}
    }

    if was_resize {
        state.interactive_resize_active = false;
        state.flush_coalesced_configures();
    }

    clear_compositor_cursor(state);
    update_hover_cursor(state, state.pointer.location);
}

/// Update `state.cursor_status` when hovering over (or leaving) a split divider.
fn update_hover_cursor(state: &mut LeafState, pos: Point<f64, Logical>) {
    if state.is_session_locked() {
        if state.pointer.compositor_cursor_override {
            clear_compositor_cursor(state);
        }
        return;
    }

    let (hit, layout) = match hit_test_and_layout(state, pos) {
        Some((hit, layout)) => (Some(hit), layout),
        None => (None, None),
    };
    update_hover_cursor_with_hit(state, pos, hit.as_ref(), layout.as_ref());
}

/// Update `state.cursor_status` reusing an already-computed hit-test and layout.
fn update_hover_cursor_with_hit(
    state: &mut LeafState,
    pos: Point<f64, Logical>,
    hit: Option<&HitTestResult>,
    layout: Option<&WorkspaceLayout>,
) {
    if state.is_session_locked() {
        if state.pointer.compositor_cursor_override {
            clear_compositor_cursor(state);
        }
        return;
    }

    if !hit.is_some_and(HitTestResult::is_above_workspace_layer)
        && let Some(layout) = layout
        && let Some(divider) = hit_test_divider(layout, pos)
    {
        let icon = match divider.axis {
            SplitAxis::Horizontal => CursorIcon::EwResize,
            SplitAxis::Vertical => CursorIcon::NsResize,
        };
        set_compositor_cursor(state, icon);
        return;
    }

    if state.pointer.compositor_cursor_override {
        clear_compositor_cursor(state);
    }
}

fn set_compositor_cursor(state: &mut LeafState, icon: CursorIcon) {
    state.pointer.compositor_cursor_override = true;
    state.cursor_status = CursorImageStatus::Named(icon);
    state.request_cursor_redraw();
}

fn clear_compositor_cursor(state: &mut LeafState) {
    state.pointer.compositor_cursor_override = false;
    state.cursor_status = state.client_cursor_status.clone();
    state.request_cursor_redraw();
}

fn rect_contains_f64(rect: Rect, pos: Point<f64, Logical>) -> bool {
    let x = f64::from(rect.x);
    let y = f64::from(rect.y);
    let right = f64::from(rect.right());
    let bottom = f64::from(rect.bottom());
    pos.x >= x && pos.x < right && pos.y >= y && pos.y < bottom
}

fn clamp_point_to_rect(rect: Rect, pos: Point<f64, Logical>) -> Point<f64, Logical> {
    let min_x = f64::from(rect.x);
    let min_y = f64::from(rect.y);
    let max_x = f64::from((rect.right() - 1).max(rect.x));
    let max_y = f64::from((rect.bottom() - 1).max(rect.y));
    Point::from((pos.x.clamp(min_x, max_x), pos.y.clamp(min_y, max_y)))
}

fn dist_sq(a: Point<f64, Logical>, b: Point<f64, Logical>) -> f64 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    dx * dx + dy * dy
}

/// Project `candidate` onto the union of monitor rectangles `rects`.
///
/// - If `candidate` is already inside any monitor, it is returned unchanged.
/// - When moving from `prev` across an edge of its monitor toward an adjacent monitor on that
///   side (even into a mismatched-height/mismatched-scale dead corner), `candidate` is smoothly
///   projected onto the nearest valid edge of that adjacent monitor so the cursor never catches
///   on dead corners.
/// - Otherwise, `candidate` is clamped onto the nearest valid point across all monitors so the
///   pointer can never escape into unmapped space.
#[must_use]
pub(crate) fn clamp_pointer_to_rects(
    rects: &[Rect],
    prev: Option<Point<f64, Logical>>,
    candidate: Point<f64, Logical>,
) -> Point<f64, Logical> {
    if rects.is_empty() {
        return candidate;
    }
    if rects.iter().any(|&r| rect_contains_f64(r, candidate)) {
        return candidate;
    }

    if let Some(prev_pos) = prev
        && let Some((prev_idx, &prev_rect)) = rects
            .iter()
            .enumerate()
            .find(|(_, r)| rect_contains_f64(**r, prev_pos))
    {
        let crossed_right = candidate.x >= f64::from(prev_rect.right());
        let crossed_left = candidate.x < f64::from(prev_rect.x);
        let crossed_bottom = candidate.y >= f64::from(prev_rect.bottom());
        let crossed_top = candidate.y < f64::from(prev_rect.y);

        let mut best_seam: Option<(Point<f64, Logical>, f64)> = None;
        for (idx, &rect) in rects.iter().enumerate() {
            if idx == prev_idx {
                continue;
            }
            let overlaps_y = rect.y < prev_rect.bottom() && rect.bottom() > prev_rect.y;
            let overlaps_x = rect.x < prev_rect.right() && rect.right() > prev_rect.x;
            let on_crossed_side = (overlaps_y
                && ((crossed_right && rect.x >= prev_rect.right())
                    || (crossed_left && rect.right() <= prev_rect.x)))
                || (overlaps_x
                    && ((crossed_bottom && rect.y >= prev_rect.bottom())
                        || (crossed_top && rect.bottom() <= prev_rect.y)));
            if !on_crossed_side {
                continue;
            }
            let projected = clamp_point_to_rect(rect, candidate);
            let d2 = dist_sq(projected, candidate);
            if best_seam.is_none_or(|(_, best_d2)| d2 < best_d2) {
                best_seam = Some((projected, d2));
            }
        }
        if let Some((projected, _)) = best_seam {
            return projected;
        }
        return clamp_point_to_rect(prev_rect, candidate);
    }

    let mut best = clamp_point_to_rect(rects[0], candidate);
    let mut best_d2 = dist_sq(best, candidate);
    for &rect in &rects[1..] {
        let projected = clamp_point_to_rect(rect, candidate);
        let d2 = dist_sq(projected, candidate);
        if d2 < best_d2 {
            best = projected;
            best_d2 = d2;
        }
    }
    best
}

pub(crate) fn clamp_pointer_to_outputs_from(
    state: &LeafState,
    prev: Option<Point<f64, Logical>>,
    pos: Point<f64, Logical>,
) -> Point<f64, Logical> {
    let count = state.core.monitors.len();
    if count == 0 {
        return pos;
    }
    if count <= 16 {
        let mut stack_rects = [Rect::new(0, 0, 0, 0); 16];
        let mut len = 0;
        for mon in state.core.monitors.values() {
            stack_rects[len] = mon.geometry;
            len += 1;
        }
        return clamp_pointer_to_rects(&stack_rects[..len], prev, pos);
    }
    let rects: Vec<Rect> = state
        .core
        .monitors
        .values()
        .map(|mon| mon.geometry)
        .collect();
    clamp_pointer_to_rects(&rects, prev, pos)
}

pub(crate) fn clamp_pointer_to_outputs(
    state: &LeafState,
    pos: Point<f64, Logical>,
) -> Point<f64, Logical> {
    clamp_pointer_to_outputs_from(state, None, pos)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seam_clamping_crosses_mismatched_height_outputs_without_catching() {
        // DP-1: 4K @ 2x -> 1920x1080 at (0, 0)
        // eDP-1: 2256x1504 @ 1.5x -> 1504x1003 at (1920, 0)
        let rects = [Rect::new(0, 0, 1920, 1080), Rect::new(1920, 0, 1504, 1003)];

        // Moving right from bottom-right of DP-1 (below eDP-1's bottom edge) crosses smoothly
        // onto eDP-1's bottom edge instead of catching at x=1919 or escaping into unmapped space.
        let prev = Point::from((1915.0, 1050.0));
        let crossed = clamp_pointer_to_rects(&rects, Some(prev), Point::from((1935.0, 1050.0)));
        assert_eq!(crossed, Point::from((1935.0, 1002.0)));
        assert!(rects.iter().any(|&r| rect_contains_f64(r, crossed)));

        // Moving down on eDP-1 clamps to eDP-1's bottom edge without teleporting to DP-1.
        let prev_edp = Point::from((2500.0, 1000.0));
        let clamped_bottom =
            clamp_pointer_to_rects(&rects, Some(prev_edp), Point::from((2500.0, 1020.0)));
        assert_eq!(clamped_bottom, Point::from((2500.0, 1002.0)));

        // Fast horizontal flick across eDP-1 lands on eDP-1's right edge, never escapes.
        let fast_flick = clamp_pointer_to_rects(&rects, Some(prev), Point::from((5000.0, 1050.0)));
        assert_eq!(fast_flick, Point::from((3423.0, 1002.0)));

        // Moving left from DP-1's left edge clamps to DP-1's left edge.
        let left_edge = clamp_pointer_to_rects(
            &rects,
            Some(Point::from((10.0, 500.0))),
            Point::from((-40.0, 500.0)),
        );
        assert_eq!(left_edge, Point::from((0.0, 500.0)));
    }

    #[test]
    fn seam_clamping_crosses_vertically_stacked_mismatched_width_outputs() {
        let rects = [Rect::new(0, 0, 1920, 1080), Rect::new(0, 1080, 1280, 720)];

        // Moving down from bottom-right of Top (past Bottom's right edge) projects onto Bottom.
        let prev = Point::from((1800.0, 1075.0));
        let crossed = clamp_pointer_to_rects(&rects, Some(prev), Point::from((1800.0, 1095.0)));
        assert_eq!(crossed, Point::from((1279.0, 1095.0)));
        assert!(rects.iter().any(|&r| rect_contains_f64(r, crossed)));
    }

    #[test]
    fn seam_clamping_does_not_teleport_on_l_shaped_three_monitor_layout() {
        // L-shaped layout: DP-1 left, DP-2 right, eDP-1 below DP-1 (no horizontal overlap with DP-2).
        let rects = [
            Rect::new(0, 0, 1920, 1080),
            Rect::new(1920, 0, 1920, 1080),
            Rect::new(0, 1080, 1504, 1003),
        ];

        // Touching the bottom edge of DP-2 must clamp to DP-2, never teleport left onto eDP-1.
        let prev = Point::from((3800.0, 1075.0));
        let clamped = clamp_pointer_to_rects(&rects, Some(prev), Point::from((3800.0, 1085.0)));
        assert_eq!(clamped, Point::from((3800.0, 1079.0)));
    }
}
