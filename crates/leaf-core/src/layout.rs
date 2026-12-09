//! Pure N-ary split, monocle, floating, and fullscreen layout geometry computation.

use serde::{Deserialize, Serialize};
use slotmap::SlotMap;

use crate::geometry::Rect;
use crate::id::{MonitorId, NodeId, WindowId, WorkspaceId};
use crate::rules::WindowBorder;
use crate::state::State;
use crate::tree::{
    LeafContent, Node, NodeKind, for_each_split_child_rect, node_rect_in_tree, slice_rect_in_tree,
};
use crate::types::{FocusTarget, LayoutMode, SplitAxis};
use crate::window::Window;

/// Computed geometry for a single tiling leaf (window or receptacle).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeafLayout {
    pub node_id: NodeId,
    pub content: LeafContent,
    /// Exact zero-gap integer partition rect within `workarea`.
    pub raw_rect: Rect,
    /// Outer frame rect (after applying inner/outer gaps, including border).
    pub frame_rect: Rect,
    /// Inner surface configure rect (after subtracting border, always `width >= 1 && height >= 1`).
    pub content_rect: Rect,
    pub border_width: i32,
}

/// Computed hit-test rectangle for a divider between `children[divider_index]` and
/// `children[divider_index + 1]` inside an internal N-ary `Split`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitDivider {
    pub split_id: NodeId,
    pub divider_index: usize,
    pub axis: SplitAxis,
    pub rect: Rect,
}

/// Computed geometry for a floating window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FloatingLayout {
    pub window_id: WindowId,
    /// Outer frame rect in global logical coordinates.
    pub frame_rect: Rect,
    /// Inner surface configure rect (always `width >= 1 && height >= 1`).
    pub content_rect: Rect,
    pub border_width: i32,
    /// True when this floating window is a transient dialog of the workspace's fullscreen window.
    pub above_fullscreen: bool,
}

/// Computed geometry for the active monocle window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonocleLayout {
    pub window_id: WindowId,
    /// Inner surface configure rect (after subtracting `border_width`, always `width >= 1 && height >= 1`).
    pub content_rect: Rect,
    pub border_width: i32,
}

/// Complete layout snapshot for a workspace on a specific output.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WorkspaceLayout {
    pub leaves: Vec<LeafLayout>,
    pub dividers: Vec<SplitDivider>,
    pub floating: Vec<FloatingLayout>,
    pub fullscreen: Option<(WindowId, Rect)>,
    pub monocle_window: Option<MonocleLayout>,
    /// Bounding rect of the currently focused internal `NodeKind::Split` or `TiledSlice`, if any.
    pub selected_split_rect: Option<Rect>,
}

/// Compute the layout for the workspace currently displayed on `monitor_id`,
/// plus any visible HUD windows anchored/fallen-back to `monitor_id`,
/// plus the active global Ring window if the Ring is currently visible on `monitor_id`.
#[must_use]
pub fn compute_layout(state: &State, monitor_id: MonitorId) -> Option<WorkspaceLayout> {
    let monitor = state.monitors.get(monitor_id)?;
    let mut layout = compute_workspace_layout(
        state,
        monitor.active_workspace,
        monitor.geometry,
        monitor.workarea,
    );
    let workarea = monitor.workarea.clamp_min_one();
    if state.hud_visible {
        for &hud_wid in &state.hud {
            if state.effective_hud_monitor(hud_wid) == Some(monitor_id)
                && let Some(win) = state.windows.get(hud_wid)
                && win.is_active()
            {
                let local = clamp_floating_to_workarea(win.floating_rect, workarea);
                let float_border = win
                    .border
                    .map_or(state.config.border_width.max(0), WindowBorder::width);
                let frame_rect = Rect::new(
                    workarea.x + local.x,
                    workarea.y + local.y,
                    local.width,
                    local.height,
                )
                .clamp_min_one();
                let content_rect = frame_rect.inset_clamped(float_border);
                layout.floating.push(FloatingLayout {
                    window_id: hud_wid,
                    frame_rect,
                    content_rect,
                    border_width: float_border,
                    above_fullscreen: false,
                });
            }
        }
    }
    if state.ring_monitor == Some(monitor_id)
        && let Some(ring_wid) = state.active_ring_window()
        && let Some(win) = state.windows.get(ring_wid)
        && win.is_active()
    {
        let local = clamp_floating_to_workarea(win.floating_rect, workarea);
        let float_border = win
            .border
            .map_or(state.config.border_width.max(0), WindowBorder::width);
        let frame_rect = Rect::new(
            workarea.x + local.x,
            workarea.y + local.y,
            local.width,
            local.height,
        )
        .clamp_min_one();
        let content_rect = frame_rect.inset_clamped(float_border);
        layout.floating.push(FloatingLayout {
            window_id: ring_wid,
            frame_rect,
            content_rect,
            border_width: float_border,
            above_fullscreen: true,
        });
    }
    Some(layout)
}

#[derive(Debug, Clone, Copy)]
struct LayoutMetrics {
    workarea: Rect,
    outer_gap: i32,
    inner_gap: i32,
    half_inner: i32,
    rem_inner: i32,
    border: i32,
}

/// Compute the layout for `ws_id` given an output's full `geometry` and usable `workarea`.
#[must_use]
pub fn compute_workspace_layout(
    state: &State,
    ws_id: WorkspaceId,
    geometry: Rect,
    workarea: Rect,
) -> WorkspaceLayout {
    let mut layout = WorkspaceLayout::default();
    let Some(ws) = state.workspaces.get(ws_id) else {
        return layout;
    };

    let workarea = workarea.clamp_min_one();
    let geometry = geometry.clamp_min_one();

    // Tiled tree partition (always computed so raw rects and dividers are available).
    if let Some(root) = ws.root {
        let single_leaf = state.nodes.get(root).is_some_and(Node::is_leaf);

        let effective_outer_gap = if state.config.smart_gaps && single_leaf {
            0
        } else {
            state.config.outer_gap.max(0)
        };
        let effective_inner_gap = if state.config.smart_gaps && single_leaf {
            0
        } else {
            state.config.inner_gap.max(0)
        };
        let effective_border = if state.config.smart_borders && single_leaf {
            0
        } else {
            state.config.border_width.max(0)
        };

        let tiled_hint = if single_leaf {
            1
        } else {
            state.windows.len().saturating_sub(ws.floating.len()).max(2)
        };
        layout.leaves.reserve(tiled_hint);
        layout.dividers.reserve(tiled_hint.saturating_sub(1));

        let half_inner = effective_inner_gap / 2;
        let metrics = LayoutMetrics {
            workarea,
            outer_gap: effective_outer_gap,
            inner_gap: effective_inner_gap,
            half_inner,
            rem_inner: effective_inner_gap - half_inner,
            border: effective_border,
        };

        partition_tree(
            &state.nodes,
            &state.windows,
            root,
            workarea,
            metrics,
            &mut layout.leaves,
            &mut layout.dividers,
        );

        // Selected internal split or contiguous slice bounding-box rect.
        match ws.focused_target {
            Some(FocusTarget::TiledNode(focused_nid))
                if matches!(
                    state.nodes.get(focused_nid).map(|n| &n.kind),
                    Some(NodeKind::Split { .. })
                ) =>
            {
                if let Some(split_rect) =
                    node_rect_in_tree(&state.nodes, root, workarea, focused_nid)
                {
                    layout.selected_split_rect = Some(split_rect.clamp_min_one());
                }
            }
            Some(FocusTarget::TiledSlice { parent, start, end }) => {
                if let Some(slice_rect) =
                    slice_rect_in_tree(&state.nodes, root, workarea, parent, start, end)
                {
                    layout.selected_split_rect = Some(slice_rect.clamp_min_one());
                }
            }
            _ => {}
        }

        // Monocle window rect.
        if ws.layout == LayoutMode::Monocle
            && let Some(monocle_wid) = state.derived_monocle_window(ws_id)
        {
            let default_monocle_border = if state.config.smart_borders {
                0
            } else {
                state.config.border_width.max(0)
            };
            let monocle_border = state.resolve_window_border(monocle_wid, default_monocle_border);
            let content_rect = workarea.inset_clamped(monocle_border);
            layout.monocle_window = Some(MonocleLayout {
                window_id: monocle_wid,
                content_rect,
                border_width: monocle_border,
            });
        }
    }

    // Floating windows (workspace-local coords translated to workarea and clamped).
    // Regular floating windows precede `always_above` floating windows, preserving relative
    // stacking order within each partition.
    layout.floating.reserve(ws.floating.len());
    let default_float_border = state.config.border_width.max(0);
    for want_above in [false, true] {
        for &wid in &ws.floating {
            if let Some(win) = state.windows.get(wid)
                && win.always_above == want_above
            {
                let float_border = win.border.map_or(default_float_border, WindowBorder::width);
                let local = clamp_floating_to_workarea(win.floating_rect, workarea);
                let frame_rect = Rect::new(
                    workarea.x + local.x,
                    workarea.y + local.y,
                    local.width,
                    local.height,
                )
                .clamp_min_one();
                let content_rect = frame_rect.inset_clamped(float_border);
                let above_fullscreen = ws
                    .fullscreen
                    .is_some_and(|fs_wid| win.meta.transient_for == Some(fs_wid));
                layout.floating.push(FloatingLayout {
                    window_id: wid,
                    frame_rect,
                    content_rect,
                    border_width: float_border,
                    above_fullscreen,
                });
            }
        }
    }

    // Fullscreen window covers full monitor geometry.
    if let Some(fs_wid) = ws.fullscreen {
        layout.fullscreen = Some((fs_wid, geometry));
    }

    layout
}

fn partition_tree(
    nodes: &SlotMap<NodeId, Node>,
    windows: &SlotMap<WindowId, Window>,
    node_id: NodeId,
    area: Rect,
    metrics: LayoutMetrics,
    leaves: &mut Vec<LeafLayout>,
    dividers: &mut Vec<SplitDivider>,
) {
    let Some(node) = nodes.get(node_id) else {
        return;
    };
    match &node.kind {
        NodeKind::Leaf(content) => {
            let gap_l = if area.x == metrics.workarea.x {
                metrics.outer_gap
            } else {
                metrics.half_inner
            };
            let gap_r = if area.right() == metrics.workarea.right() {
                metrics.outer_gap
            } else {
                metrics.rem_inner
            };
            let gap_t = if area.y == metrics.workarea.y {
                metrics.outer_gap
            } else {
                metrics.half_inner
            };
            let gap_b = if area.bottom() == metrics.workarea.bottom() {
                metrics.outer_gap
            } else {
                metrics.rem_inner
            };
            let border_width = match content {
                LeafContent::Window(wid) => windows
                    .get(*wid)
                    .and_then(|w| w.border)
                    .map_or(metrics.border, WindowBorder::width),
                LeafContent::Receptacle => metrics.border,
            };
            let frame_rect = area.inset_sides_clamped(gap_l, gap_t, gap_r, gap_b);
            let content_rect = frame_rect.inset_clamped(border_width);
            leaves.push(LeafLayout {
                node_id,
                content: *content,
                raw_rect: area,
                frame_rect,
                content_rect,
                border_width,
            });
        }
        NodeKind::Split { axis, children } => {
            let thickness = metrics.inner_gap.max(1);
            let half = thickness / 2;
            let num_children = children.len();

            for_each_split_child_rect(area, *axis, children, |divider_index, ch, child_rect| {
                // Emit divider BEFORE recursing into child so outer splits precede inner splits.
                if divider_index + 1 < num_children {
                    let div_rect = match axis {
                        SplitAxis::Horizontal => Rect::new(
                            child_rect.right() - half,
                            area.y,
                            thickness,
                            area.height.max(1),
                        ),
                        SplitAxis::Vertical => Rect::new(
                            area.x,
                            child_rect.bottom() - half,
                            area.width.max(1),
                            thickness,
                        ),
                    };
                    dividers.push(SplitDivider {
                        split_id: node_id,
                        divider_index,
                        axis: *axis,
                        rect: div_rect,
                    });
                }
                partition_tree(
                    nodes, windows, ch.node, child_rect, metrics, leaves, dividers,
                );
            });
        }
    }
}

/// Clamp a workspace-local floating rect so it fits reasonably within `workarea` when
/// viewed on a smaller monitor, while preserving its dimensions when it already fits.
fn clamp_floating_to_workarea(local: Rect, workarea: Rect) -> Rect {
    let w = local.width.max(1).min(workarea.width.max(1));
    let h = local.height.max(1).min(workarea.height.max(1));
    let max_x = (workarea.width - w).max(0);
    let max_y = (workarea.height - h).max(0);
    let x = local.x.clamp(0, max_x);
    let y = local.y.clamp(0, max_y);
    Rect::new(x, y, w, h)
}

#[cfg(test)]
mod tests {
    use crate::action::{CoreAction, CoreEvent};
    use crate::geometry::Rect;
    use crate::layout::compute_layout;
    use crate::state::State;
    use crate::types::{Direction, FocusDirection, WindowMeta};

    #[test]
    fn selected_split_rect_populated_only_when_internal_split_focused() {
        let mut state = State::default();
        let area = Rect::new(0, 0, 1000, 800);
        let (mid, _) = state.on_monitor_added("DP-1".into(), area, area);

        let (w1, _) = state.on_window_pending(WindowMeta::default());
        state
            .apply(CoreEvent::WindowActivated { window_id: w1 })
            .unwrap();
        let (w2, _) = state.on_window_pending(WindowMeta::default());
        state
            .apply(CoreEvent::WindowActivated { window_id: w2 })
            .unwrap();

        // Focused on a leaf window -> selected_split_rect is None.
        let layout = compute_layout(&state, mid).unwrap();
        assert_eq!(layout.selected_split_rect, None);

        // Move focus to parent internal split -> selected_split_rect covers the split's bounding rect.
        state
            .apply(CoreAction::Focus {
                direction: FocusDirection::Parent,
            })
            .unwrap();
        let layout = compute_layout(&state, mid).unwrap();
        assert_eq!(layout.selected_split_rect, Some(area));
    }

    #[test]
    fn selected_split_rect_covers_contiguous_slice() {
        let mut state = State::default();
        let area = Rect::new(0, 0, 900, 300);
        let (mid, _) = state.on_monitor_added("DP-1".into(), area, area);

        for _ in 0..3 {
            let (w, _) = state.on_window_pending(WindowMeta::default());
            state
                .apply(CoreEvent::WindowActivated { window_id: w })
                .unwrap();
        }
        // Focus leftmost leaf and extend east to select [A, B] of H([A, B, C]).
        state
            .apply(CoreAction::Focus {
                direction: FocusDirection::West,
            })
            .unwrap();
        state
            .apply(CoreAction::Focus {
                direction: FocusDirection::West,
            })
            .unwrap();
        state
            .apply(CoreAction::SelectExtend {
                direction: Direction::East,
            })
            .unwrap();

        let layout = compute_layout(&state, mid).unwrap();
        assert_eq!(layout.selected_split_rect, Some(Rect::new(0, 0, 600, 300)));
        assert_eq!(layout.dividers.len(), 2);
        assert_eq!(layout.dividers[0].divider_index, 0);
        assert_eq!(layout.dividers[1].divider_index, 1);
    }

    #[test]
    fn for_each_split_child_rect_partitions_exact_without_drift() {
        use crate::tree::{LeafContent, Node, NodeKind, SplitChild, for_each_split_child_rect};
        use crate::types::SplitAxis;
        use slotmap::SlotMap;

        let mut nodes = SlotMap::with_key();
        let n1 = nodes.insert(Node {
            parent: None,
            kind: NodeKind::Leaf(LeafContent::Receptacle),
        });
        let n2 = nodes.insert(Node {
            parent: None,
            kind: NodeKind::Leaf(LeafContent::Receptacle),
        });
        let n3 = nodes.insert(Node {
            parent: None,
            kind: NodeKind::Leaf(LeafContent::Receptacle),
        });

        let area = Rect::new(10, 20, 1001, 503);
        let children = [
            SplitChild {
                node: n1,
                weight: 1.0,
            },
            SplitChild {
                node: n2,
                weight: 2.0,
            },
            SplitChild {
                node: n3,
                weight: 1.0,
            },
        ];

        let mut h_rects = Vec::new();
        for_each_split_child_rect(area, SplitAxis::Horizontal, &children, |i, ch, r| {
            h_rects.push((i, ch.node, r));
        });
        assert_eq!(h_rects.len(), 3);
        assert_eq!(h_rects[0].2.x, area.x);
        assert_eq!(h_rects[0].2.right(), h_rects[1].2.x);
        assert_eq!(h_rects[1].2.right(), h_rects[2].2.x);
        assert_eq!(h_rects[2].2.right(), area.right());
        assert_eq!(
            h_rects.iter().map(|(_, _, r)| r.width).sum::<i32>(),
            area.width
        );

        let mut v_rects = Vec::new();
        for_each_split_child_rect(area, SplitAxis::Vertical, &children, |i, ch, r| {
            v_rects.push((i, ch.node, r));
        });
        assert_eq!(v_rects.len(), 3);
        assert_eq!(v_rects[0].2.y, area.y);
        assert_eq!(v_rects[0].2.bottom(), v_rects[1].2.y);
        assert_eq!(v_rects[1].2.bottom(), v_rects[2].2.y);
        assert_eq!(v_rects[2].2.bottom(), area.bottom());
        assert_eq!(
            v_rects.iter().map(|(_, _, r)| r.height).sum::<i32>(),
            area.height
        );

        // Non-finite/zero weights fall back to uniform distribution without drift.
        let bad_children = [
            SplitChild {
                node: n1,
                weight: f32::NAN,
            },
            SplitChild {
                node: n2,
                weight: 0.0,
            },
        ];
        let mut fallback_rects = Vec::new();
        for_each_split_child_rect(area, SplitAxis::Horizontal, &bad_children, |_, _, r| {
            fallback_rects.push(r);
        });
        assert_eq!(fallback_rects.len(), 2);
        assert_eq!(
            fallback_rects[0].width + fallback_rects[1].width,
            area.width
        );
    }

    #[test]
    fn single_leaf_smart_gaps_and_borders_matches_root_is_leaf() {
        use crate::types::CoreConfig;

        let mut state = State::new(CoreConfig {
            inner_gap: 10,
            outer_gap: 12,
            border_width: 4,
            smart_gaps: true,
            smart_borders: true,
            ..Default::default()
        });
        let area = Rect::new(0, 0, 1000, 800);
        let (mid, _) = state.on_monitor_added("DP-1".into(), area, area);

        let (w1, _) = state.on_window_pending(WindowMeta::default());
        state
            .apply(CoreEvent::WindowActivated { window_id: w1 })
            .unwrap();
        let layout1 = compute_layout(&state, mid).unwrap();
        assert_eq!(layout1.leaves.len(), 1);
        assert_eq!(layout1.leaves[0].frame_rect, area);
        assert_eq!(layout1.leaves[0].content_rect, area);
        assert_eq!(layout1.leaves[0].border_width, 0);

        let (w2, _) = state.on_window_pending(WindowMeta::default());
        state
            .apply(CoreEvent::WindowActivated { window_id: w2 })
            .unwrap();
        let layout2 = compute_layout(&state, mid).unwrap();
        assert_eq!(layout2.leaves.len(), 2);
        assert_eq!(layout2.leaves[0].border_width, 4);
        assert_eq!(layout2.leaves[0].frame_rect.x, 12);
    }
}
