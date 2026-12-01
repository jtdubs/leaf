//! Pure N-ary split, monocle, floating, and fullscreen layout geometry computation.

use serde::{Deserialize, Serialize};
use slotmap::SlotMap;

use crate::geometry::Rect;
use crate::id::{MonitorId, NodeId, WindowId, WorkspaceId};
use crate::state::State;
use crate::tree::{
    LeafContent, Node, NodeKind, collect_leaves, node_rect_in_tree, partition_split_children,
    slice_rect_in_tree, target_rect_in_tree,
};
use crate::types::{FocusTarget, LayoutMode, SplitAxis};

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

/// Complete layout snapshot for a workspace on a specific output.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WorkspaceLayout {
    pub leaves: Vec<LeafLayout>,
    pub dividers: Vec<SplitDivider>,
    pub floating: Vec<FloatingLayout>,
    pub fullscreen: Option<(WindowId, Rect)>,
    pub monocle_window: Option<(WindowId, Rect)>,
    pub preselect_rect: Option<Rect>,
    /// Bounding rect of the currently focused internal `NodeKind::Split` or `TiledSlice`, if any.
    pub selected_split_rect: Option<Rect>,
}

/// Compute the layout for the workspace currently displayed on `monitor_id`.
#[must_use]
pub fn compute_layout(state: &State, monitor_id: MonitorId) -> Option<WorkspaceLayout> {
    let monitor = state.monitors.get(monitor_id)?;
    Some(compute_workspace_layout(
        state,
        monitor.active_workspace,
        monitor.geometry,
        monitor.workarea,
    ))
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
        let leaf_count = collect_leaves(&state.nodes, root).len();
        let single_leaf = leaf_count == 1;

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

        let mut raw_leaves = Vec::with_capacity(leaf_count);
        partition_tree(
            &state.nodes,
            root,
            workarea,
            effective_inner_gap,
            &mut raw_leaves,
            &mut layout.dividers,
        );

        // Apply outer/inner gaps to compute frame_rect and content_rect.
        let half_inner = effective_inner_gap / 2;
        let rem_inner = effective_inner_gap - half_inner;

        for (node_id, content, raw_rect) in raw_leaves {
            let gap_l = if raw_rect.x == workarea.x {
                effective_outer_gap
            } else {
                half_inner
            };
            let gap_r = if raw_rect.right() == workarea.right() {
                effective_outer_gap
            } else {
                rem_inner
            };
            let gap_t = if raw_rect.y == workarea.y {
                effective_outer_gap
            } else {
                half_inner
            };
            let gap_b = if raw_rect.bottom() == workarea.bottom() {
                effective_outer_gap
            } else {
                rem_inner
            };

            let frame_rect = raw_rect.inset_sides_clamped(gap_l, gap_t, gap_r, gap_b);
            let content_rect = frame_rect.inset_clamped(effective_border);

            layout.leaves.push(LeafLayout {
                node_id,
                content,
                raw_rect,
                frame_rect,
                content_rect,
                border_width: effective_border,
            });
        }

        // Preselection overlay preview rect (for both Node and Slice targets).
        if let Some((target, presel)) = ws.preselect
            && let Some(target_rect) = target_rect_in_tree(&state.nodes, root, workarea, target)
        {
            let ratio = presel.ratio.unwrap_or(0.5);
            let (first, second) = match presel.direction.split_axis() {
                SplitAxis::Horizontal => target_rect.split_horizontal(ratio),
                SplitAxis::Vertical => target_rect.split_vertical(ratio),
            };
            let preview = if presel.direction.is_first_child() {
                first
            } else {
                second
            };
            layout.preselect_rect = Some(preview.clamp_min_one());
        }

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
            let monocle_border = if state.config.smart_borders {
                0
            } else {
                state.config.border_width.max(0)
            };
            let content_rect = workarea.inset_clamped(monocle_border);
            layout.monocle_window = Some((monocle_wid, content_rect));
        }
    }

    // Floating windows (workspace-local coords translated to workarea and clamped).
    let float_border = state.config.border_width.max(0);
    for &wid in &ws.floating {
        if let Some(win) = state.windows.get(wid) {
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

    // Fullscreen window covers full monitor geometry.
    if let Some(fs_wid) = ws.fullscreen {
        layout.fullscreen = Some((fs_wid, geometry));
    }

    layout
}

fn partition_tree(
    nodes: &SlotMap<NodeId, Node>,
    node_id: NodeId,
    area: Rect,
    inner_gap: i32,
    leaves: &mut Vec<(NodeId, LeafContent, Rect)>,
    dividers: &mut Vec<SplitDivider>,
) {
    let Some(node) = nodes.get(node_id) else {
        return;
    };
    match &node.kind {
        NodeKind::Leaf(content) => {
            leaves.push((node_id, *content, area));
        }
        NodeKind::Split { axis, children } => {
            let rects = partition_split_children(area, *axis, children);
            let thickness = inner_gap.max(1);
            let half = thickness / 2;

            for (divider_index, r) in rects.iter().enumerate().take(rects.len().saturating_sub(1)) {
                let div_rect = match axis {
                    SplitAxis::Horizontal => {
                        Rect::new(r.right() - half, area.y, thickness, area.height.max(1))
                    }
                    SplitAxis::Vertical => {
                        Rect::new(area.x, r.bottom() - half, area.width.max(1), thickness)
                    }
                };
                dividers.push(SplitDivider {
                    split_id: node_id,
                    divider_index,
                    axis: *axis,
                    rect: div_rect,
                });
            }

            for (ch, r) in children.iter().zip(rects) {
                partition_tree(nodes, ch.node, r, inner_gap, leaves, dividers);
            }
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
}
