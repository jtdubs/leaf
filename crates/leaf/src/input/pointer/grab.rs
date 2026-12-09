//! Interactive pointer grabs (floating move/resize, tiled reposition with drop-zone preview,
//! split-divider drag, tiled split resize, and marquee range selection).

use leaf_core::tree::{self, NodeKind, TiledTarget};
use leaf_core::{
    CoreAction, Direction, DropPlacement, FocusTarget, LeafContent, MonitorId, NodeId, Rect,
    SplitAxis, SplitDividerUpdate, WindowId, WorkspaceLayout, geometry,
};
use smithay::input::pointer::CursorIcon;
use smithay::utils::{Logical, Point};
use tracing::{debug, warn};

use crate::handlers::xdg_shell;
use crate::state::{LeafState, ManagedWindow};

use super::clamp::rect_contains_f64;
use super::hit_test::{hit_test_divider, monitor_at};
use super::{
    ActivePointerGrab, BTN_LEFT, BTN_RIGHT, clear_compositor_cursor, set_compositor_cursor,
    update_hover_cursor,
};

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
    pub last_applied_px: i32,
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
    /// Resizing a floating window (`Mod4 + right-drag` or client-initiated `resize_request`).
    ResizeFloating {
        window_id: WindowId,
        start_pos: Point<f64, Logical>,
        start_rect: Rect,
        last_applied_rect: Rect,
        resize_left: bool,
        resize_right: bool,
        resize_top: bool,
        resize_bottom: bool,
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
        last_applied_px: i32,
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
        last_drag_rect: Rect,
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

/// Build a positive-area logical `Rect` spanning `start..end`.
pub(super) fn normalized_drag_rect(start: Point<f64, Logical>, end: Point<f64, Logical>) -> Rect {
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
pub(super) fn compute_marquee_preview(
    state: &LeafState,
    monitor_id: MonitorId,
    drag_rect: Rect,
) -> (Option<FocusTarget>, Option<Rect>) {
    let Some(layout) = state.cached_layout(monitor_id) else {
        return (None, None);
    };
    let Some(target) = state.core.select_marquee_in_layout(&layout, drag_rect) else {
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
        FocusTarget::TiledNode(nid) => TiledTarget::Node(nid),
        FocusTarget::TiledSlice { parent, start, end } => TiledTarget::Slice { parent, start, end },
        FocusTarget::Floating(_) => return (Some(target), None),
    };
    let rect = state.core.target_raw_rect(ws_id, pt);
    (Some(target), rect)
}

/// Attempt to start a direct split-divider drag at `pos`.
pub(super) fn try_start_divider_drag(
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
    let span = match axis {
        SplitAxis::Horizontal => pair_rect.width.max(1),
        SplitAxis::Vertical => pair_rect.height.max(1),
    };
    let initial_px = (f64::from(span) * f64::from(initial_ratio)).round() as i32;

    debug!("starting direct split-divider drag on {split_id:?}[{divider_index}] ({axis:?})");
    state.interactive_resize_active = true;
    state.pointer.grab = Some(ActivePointerGrab {
        button,
        kind: PointerGrab::SplitDivider {
            split_id,
            divider_index,
            axis,
            pair_rect,
            last_applied_px: initial_px,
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
pub(super) fn try_start_mod_drag(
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
            let Some(layout) = state.cached_layout(monitor_id) else {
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
            let resize_right = !resize_left;
            let resize_top = pos.y < center_y;
            let resize_bottom = !resize_top;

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
                    resize_right,
                    resize_top,
                    resize_bottom,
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
    let Some(ws_id) = ws_id else {
        return false;
    };
    let Some(layout) = state.cached_layout(monitor_id) else {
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
            let span = match target_axis {
                SplitAxis::Horizontal => pair_rect.width.max(1),
                SplitAxis::Vertical => pair_rect.height.max(1),
            };
            let initial_px =
                (f64::from(span) * f64::from(geometry::clamp_ratio(start_ratio))).round() as i32;
            return Some(TiledAxisResize {
                split_id: pid,
                divider_index,
                pair_rect,
                start_ratio,
                last_applied_px: initial_px,
            });
        }
        child = pid;
        cur = node.parent;
    }
    None
}

/// Update an in-progress interactive grab on pointer motion.
pub(super) fn update_active_grab(state: &mut LeafState, pos: Point<f64, Logical>) {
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

            if state.core.is_hud_window(window_id)
                && let Some(old_mid) = state.core.effective_hud_monitor(window_id)
                && let Some(target_mid) = monitor_at(state, pos)
                && target_mid != old_mid
                && let (Some(old_workarea), Some((new_name, new_workarea)), Some(win_rect)) = (
                    state.core.monitors.get(old_mid).map(|m| m.workarea),
                    state
                        .core
                        .monitors
                        .get(target_mid)
                        .map(|m| (m.output_name.clone(), m.workarea)),
                    state.core.windows.get(window_id).map(|w| w.floating_rect),
                )
            {
                let new_rect = Rect::new(
                    old_workarea.x + win_rect.x + step_dx - new_workarea.x,
                    old_workarea.y + win_rect.y + step_dy - new_workarea.y,
                    win_rect.width,
                    win_rect.height,
                );
                if let Err(err) = state.apply_core_action(CoreAction::SetHudOutput {
                    window_id,
                    output_name: new_name,
                    rect: new_rect,
                }) {
                    warn!("SetHudOutput grab failed: {err}");
                }
                if let Some(ActivePointerGrab {
                    kind:
                        PointerGrab::MoveFloating {
                            start_pos: start_ref,
                            last_applied_dx: dx_ref,
                            last_applied_dy: dy_ref,
                            ..
                        },
                    ..
                }) = state.pointer.grab.as_mut()
                {
                    *start_ref = pos;
                    *dx_ref = 0;
                    *dy_ref = 0;
                }
            } else if step_dx != 0 || step_dy != 0 {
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
            resize_right,
            resize_top,
            resize_bottom,
        } => {
            let dx = (pos.x - start_pos.x).round() as i32;
            let dy = (pos.y - start_pos.y).round() as i32;
            let base_min_w = MIN_FLOATING_DIM.min(start_rect.width.max(1));
            let base_min_h = MIN_FLOATING_DIM.min(start_rect.height.max(1));

            let border2 = state
                .core
                .effective_floating_border_width(window_id)
                .saturating_mul(2);
            let (hint_min_w, hint_max_w, hint_min_h, hint_max_h) = state
                .mapped_windows
                .get(&window_id)
                .map(ManagedWindow::size_hints)
                .map_or((0, 0, 0, 0), |(min_size, max_size)| {
                    (
                        if min_size.w > 0 {
                            min_size.w.saturating_add(border2)
                        } else {
                            0
                        },
                        if max_size.w > 0 {
                            max_size.w.saturating_add(border2)
                        } else {
                            0
                        },
                        if min_size.h > 0 {
                            min_size.h.saturating_add(border2)
                        } else {
                            0
                        },
                        if max_size.h > 0 {
                            max_size.h.saturating_add(border2)
                        } else {
                            0
                        },
                    )
                });

            let min_w = if hint_min_w > 0 {
                hint_min_w
            } else if hint_max_w > 0 {
                base_min_w.min(hint_max_w)
            } else {
                base_min_w
            };
            let min_h = if hint_min_h > 0 {
                hint_min_h
            } else if hint_max_h > 0 {
                base_min_h.min(hint_max_h)
            } else {
                base_min_h
            };

            let (new_x, new_w) = if resize_left {
                let w = xdg_shell::clamp_dim(start_rect.width - dx, min_w, hint_max_w);
                let x = start_rect.right() - w;
                (x, w)
            } else if resize_right {
                let w = xdg_shell::clamp_dim(start_rect.width + dx, min_w, hint_max_w);
                (start_rect.x, w)
            } else {
                (start_rect.x, start_rect.width)
            };
            let (new_y, new_h) = if resize_top {
                let h = xdg_shell::clamp_dim(start_rect.height - dy, min_h, hint_max_h);
                let y = start_rect.bottom() - h;
                (y, h)
            } else if resize_bottom {
                let h = xdg_shell::clamp_dim(start_rect.height + dy, min_h, hint_max_h);
                (start_rect.y, h)
            } else {
                (start_rect.y, start_rect.height)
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
            last_applied_px,
        } => {
            let (span, raw_ratio) = match axis {
                SplitAxis::Horizontal => {
                    let span = pair_rect.width.max(1);
                    (span, (pos.x - f64::from(pair_rect.x)) / f64::from(span))
                }
                SplitAxis::Vertical => {
                    let span = pair_rect.height.max(1);
                    (span, (pos.y - f64::from(pair_rect.y)) / f64::from(span))
                }
            };
            let ratio = geometry::clamp_ratio(raw_ratio as f32);
            let target_px = (f64::from(span) * f64::from(ratio)).round() as i32;
            if target_px != last_applied_px {
                if let Err(err) = state.apply_core_action(CoreAction::SetSplitDividers {
                    primary: SplitDividerUpdate {
                        split_id,
                        divider_index,
                        ratio,
                    },
                    secondary: None,
                }) {
                    warn!("SetSplitDividers divider grab failed: {err}");
                }
                if let Some(ActivePointerGrab {
                    kind:
                        PointerGrab::SplitDivider {
                            last_applied_px: px_ref,
                            ..
                        },
                    ..
                }) = state.pointer.grab.as_mut()
                {
                    *px_ref = target_px;
                }
            }
        }
        PointerGrab::ResizeTiled {
            h_split,
            v_split,
            start_pos,
        } => {
            let h_update = h_split.and_then(|h| {
                let span = h.pair_rect.width.max(1);
                let delta = (pos.x - start_pos.x) / f64::from(span);
                let ratio = geometry::clamp_ratio(h.start_ratio + delta as f32);
                let target_px = (f64::from(span) * f64::from(ratio)).round() as i32;
                (target_px != h.last_applied_px).then_some((
                    SplitDividerUpdate {
                        split_id: h.split_id,
                        divider_index: h.divider_index,
                        ratio,
                    },
                    target_px,
                ))
            });
            let v_update = v_split.and_then(|v| {
                let span = v.pair_rect.height.max(1);
                let delta = (pos.y - start_pos.y) / f64::from(span);
                let ratio = geometry::clamp_ratio(v.start_ratio + delta as f32);
                let target_px = (f64::from(span) * f64::from(ratio)).round() as i32;
                (target_px != v.last_applied_px).then_some((
                    SplitDividerUpdate {
                        split_id: v.split_id,
                        divider_index: v.divider_index,
                        ratio,
                    },
                    target_px,
                ))
            });
            let combined = match (h_update, v_update) {
                (Some((h_upd, _)), Some((v_upd, _))) => Some((h_upd, Some(v_upd))),
                (Some((h_upd, _)), None) => Some((h_upd, None)),
                (None, Some((v_upd, _))) => Some((v_upd, None)),
                (None, None) => None,
            };
            if let Some((primary, secondary)) = combined {
                let _ =
                    state.apply_core_action(CoreAction::SetSplitDividers { primary, secondary });
                if let Some(ActivePointerGrab {
                    kind:
                        PointerGrab::ResizeTiled {
                            h_split: h_ref,
                            v_split: v_ref,
                            ..
                        },
                    ..
                }) = state.pointer.grab.as_mut()
                {
                    if let (Some(hr), Some((_, px))) = (h_ref.as_mut(), h_update) {
                        hr.last_applied_px = px;
                    }
                    if let (Some(vr), Some((_, px))) = (v_ref.as_mut(), v_update) {
                        vr.last_applied_px = px;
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
            last_drag_rect,
            target: prev_target,
            preview_rect: prev_rect,
        } => {
            let drag_rect = normalized_drag_rect(start_pos, pos);
            if drag_rect == last_drag_rect {
                return;
            }
            let (new_target, new_rect) = compute_marquee_preview(state, monitor_id, drag_rect);
            if new_target != prev_target || new_rect != prev_rect {
                state.redraw_requested.insert(monitor_id);
            }
            if let Some(ActivePointerGrab {
                kind:
                    PointerGrab::MarqueeSelect {
                        last_drag_rect: rect_ref,
                        target,
                        preview_rect,
                        ..
                    },
                ..
            }) = state.pointer.grab.as_mut()
            {
                *rect_ref = drag_rect;
                *target = new_target;
                *preview_rect = new_rect;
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
    let layout = state.cached_layout(monitor_id)?;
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
        ) => {
            !state
                .core
                .windows
                .get(*window_id)
                .is_some_and(|w| w.floating)
                || state.core.monitor_for_window(*window_id).is_none()
        }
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
pub(super) fn finish_active_grab(state: &mut LeafState) {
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
