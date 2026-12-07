//! Unit tests for the modal/quasi-mode interaction model primitives in `leaf-core`:
//! persistent `Mark`, `SwapWithMark`, `MoveMarkToFocused`, `OpenReceptacle`,
//! sticky-depth symmetric tree navigation, `CollapseToLeaf`, `FocusMru`,
//! Visual slice mode, Resize edge mode, and Marquee LCA selection.

use leaf_core::{
    CoreAction, CoreConfig, CoreEvent, Direction, DropPlacement, FlipAxis, FocusDirection,
    FocusTarget, NodeKind, NodeSelector, PreselectTarget, Rect, RotationAngle, SplitAxis, State,
    WindowId, WindowMeta,
};

fn setup_single_monitor() -> (State, leaf_core::MonitorId) {
    let mut state = State::new(CoreConfig::default());
    let (mid, _) = state.on_monitor_added(
        "DP-1".to_string(),
        Rect::new(0, 0, 1600, 900),
        Rect::new(0, 0, 1600, 900),
    );
    (state, mid)
}

fn spawn_active_window(state: &mut State, app_id: &str) -> WindowId {
    let meta = WindowMeta {
        app_id: Some(app_id.to_string()),
        ..WindowMeta::default()
    };
    let (wid, _) = state.on_window_pending(meta);
    let _ = state.apply(CoreEvent::WindowActivated { window_id: wid });
    wid
}

/// Build a canonical 4-window horizontal strip `H[A, B, C, D]` on workspace "1",
/// leaving focus on `A`.
fn setup_horizontal_strip_4() -> (State, leaf_core::MonitorId, [WindowId; 4]) {
    let (mut state, mid) = setup_single_monitor();
    let a = spawn_active_window(&mut state, "A");
    state
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::East,
        })
        .unwrap();
    let b = spawn_active_window(&mut state, "B");
    state
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::East,
        })
        .unwrap();
    let c = spawn_active_window(&mut state, "C");
    state
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::East,
        })
        .unwrap();
    let d = spawn_active_window(&mut state, "D");

    // Focus back to A (westmost).
    for _ in 0..3 {
        state
            .apply(CoreAction::Focus {
                direction: FocusDirection::West,
            })
            .unwrap();
    }
    assert_eq!(state.derived_focused_window(), Some(a));
    (state, mid, [a, b, c, d])
}

#[test]
fn toggle_mark_space_space_clears_and_persists_across_collapse() {
    let (mut state, _mid, [a, b, _c, _d]) = setup_horizontal_strip_4();

    // Mark A with Space.
    state.apply(CoreAction::ToggleMark).unwrap();
    let mark_a = state.mark.expect("mark should be set on A");
    assert_eq!(state.derived_focused_window(), Some(a));

    // Move to B; mark remains on A.
    state
        .apply(CoreAction::Focus {
            direction: FocusDirection::East,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(b));
    assert_eq!(state.mark, Some(mark_a));

    // Elevate to parent Split, then CollapseToLeaf: mark STILL persists!
    state
        .apply(CoreAction::Focus {
            direction: FocusDirection::Parent,
        })
        .unwrap();
    state.apply(CoreAction::CollapseToLeaf).unwrap();
    assert_eq!(state.mark, Some(mark_a));

    // Space + Space from B moves mark to B, then clears it.
    state.apply(CoreAction::ToggleMark).unwrap();
    assert!(state.mark.is_some());
    assert_ne!(state.mark, Some(mark_a));
    state.apply(CoreAction::ToggleMark).unwrap();
    assert_eq!(state.mark, None);
}

#[test]
fn visual_slice_open_receptacle_and_move_mark_workflow() {
    // Exact workflow from docs/interaction-model.md:
    // On H[A, B, C, D] focused on A: {Space, l, v, l, O, m}
    // moves A above the [B, C] slice -> H[ V[ A, H[B, C] ], D ] with zero leftover receptacles.
    let (mut state, _mid, [a, b, c, d]) = setup_horizontal_strip_4();

    // Space: mark A
    state.apply(CoreAction::ToggleMark).unwrap();
    // l: focus B
    state
        .apply(CoreAction::Focus {
            direction: FocusDirection::East,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(b));

    // v: start visual mode on B
    state.apply(CoreAction::VisualStart).unwrap();
    // Off-axis (North/South) is a clean no-op in Horizontal parent.
    state
        .apply(CoreAction::VisualMove {
            direction: Direction::North,
        })
        .unwrap();
    let ws_id = state.active_or_fallback_workspace();
    assert!(matches!(
        state.workspaces[ws_id].focused_target,
        Some(FocusTarget::TiledNode(_))
    ));

    // l: extend visual slice to [B, C]
    state
        .apply(CoreAction::VisualMove {
            direction: Direction::East,
        })
        .unwrap();
    assert!(matches!(
        state.workspaces[ws_id].focused_target,
        Some(FocusTarget::TiledSlice {
            start: 1,
            end: 3,
            ..
        })
    ));

    // O: open receptacle North (above) [B, C]
    state
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::North,
        })
        .unwrap();
    let Some(FocusTarget::TiledNode(rec_nid)) = state.workspaces[ws_id].focused_target else {
        panic!("expected focused receptacle");
    };
    assert!(state.nodes[rec_nid].is_receptacle());

    // m: move marked A into focused receptacle (consumes mark, collapses A's old slot)
    state.apply(CoreAction::MoveMarkToFocused).unwrap();
    assert_eq!(state.mark, None, "move should consume mark");
    assert_eq!(state.derived_focused_window(), Some(a));

    // Verify resulting tree structure: root is H[ V[ A, H[B, C] ], D ].
    let root = state.workspaces[ws_id].root.unwrap();
    let NodeKind::Split {
        axis: SplitAxis::Horizontal,
        children: root_children,
    } = &state.nodes[root].kind
    else {
        panic!("root should be Horizontal Split");
    };
    assert_eq!(root_children.len(), 2);
    assert_eq!(state.nodes[root_children[1].node].window_id(), Some(d));

    let NodeKind::Split {
        axis: SplitAxis::Vertical,
        children: v_children,
    } = &state.nodes[root_children[0].node].kind
    else {
        panic!("first child of root should be Vertical Split");
    };
    assert_eq!(v_children.len(), 2);
    assert_eq!(state.nodes[v_children[0].node].window_id(), Some(a));

    let NodeKind::Split {
        axis: SplitAxis::Horizontal,
        children: bc_children,
    } = &state.nodes[v_children[1].node].kind
    else {
        panic!("second child of V should be H[B, C]");
    };
    assert_eq!(bc_children.len(), 2);
    assert_eq!(state.nodes[bc_children[0].node].window_id(), Some(b));
    assert_eq!(state.nodes[bc_children[1].node].window_id(), Some(c));
}

#[test]
fn sticky_depth_navigation_is_symmetric_across_uneven_tree() {
    // Build H[ V[A, B], C ] where V[A, B] and C are both at depth 1, while A and B are at depth 2.
    let (mut state, _mid) = setup_single_monitor();
    let a = spawn_active_window(&mut state, "A");
    state
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::East,
        })
        .unwrap();
    let c = spawn_active_window(&mut state, "C");

    // Focus A and split South to create V[A, B].
    state
        .apply(CoreAction::Focus {
            direction: FocusDirection::West,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(a));
    state
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::South,
        })
        .unwrap();
    let _b = spawn_active_window(&mut state, "B");

    let ws_id = state.active_or_fallback_workspace();
    // u: elevate from B (depth 2) -> V[A, B] (depth 1).
    state
        .apply(CoreAction::Focus {
            direction: FocusDirection::Parent,
        })
        .unwrap();
    let v_split = match state.workspaces[ws_id].focused_target {
        Some(FocusTarget::TiledNode(nid)) => nid,
        other => panic!("expected V split, got {other:?}"),
    };
    assert!(state.nodes[v_split].is_split());
    assert_eq!(state.workspaces[ws_id].navigation_depth, Some(1));

    // l: move East -> C (depth 1), preserving navigation_depth == Some(1).
    state
        .apply(CoreAction::Focus {
            direction: FocusDirection::East,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(c));
    assert_eq!(state.workspaces[ws_id].navigation_depth, Some(1));

    // h: move West -> returns symmetrically to V[A, B] (not leaf A or B!).
    state
        .apply(CoreAction::Focus {
            direction: FocusDirection::West,
        })
        .unwrap();
    assert_eq!(
        state.workspaces[ws_id].focused_target,
        Some(FocusTarget::TiledNode(v_split))
    );
    assert_eq!(state.workspaces[ws_id].navigation_depth, Some(1));

    // d: step down to leaf clears navigation_depth.
    state
        .apply(CoreAction::Focus {
            direction: FocusDirection::Child,
        })
        .unwrap();
    assert_eq!(state.workspaces[ws_id].navigation_depth, None);
}

#[test]
fn swap_with_mark_mru_tab_and_cross_workspace() {
    let (mut state, _mid, [a, b, _c, _d]) = setup_horizontal_strip_4();

    // Swap without mark is a clean no-op.
    state.apply(CoreAction::SwapWithMark).unwrap();
    assert_eq!(state.derived_focused_window(), Some(a));

    // Focus B then A so MRU history ends with [..., B, A].
    state
        .apply(CoreAction::Focus {
            direction: FocusDirection::East,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(b));
    state
        .apply(CoreAction::Focus {
            direction: FocusDirection::West,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(a));

    // {Space, Tab, s} -> mark A, jump to MRU (B), swap A and B.
    state.apply(CoreAction::ToggleMark).unwrap();
    state.apply(CoreAction::FocusMru).unwrap();
    assert_eq!(state.derived_focused_window(), Some(b));
    state.apply(CoreAction::SwapWithMark).unwrap();
    assert_eq!(state.mark, None);

    // Verify B is now child 0 and A is child 1 in the horizontal strip.
    let ws1 = state.active_or_fallback_workspace();
    let root = state.workspaces[ws1].root.unwrap();
    let NodeKind::Split { children, .. } = &state.nodes[root].kind else {
        panic!("expected root split");
    };
    assert_eq!(state.nodes[children[0].node].window_id(), Some(b));
    assert_eq!(state.nodes[children[1].node].window_id(), Some(a));

    // Cross-workspace swap: mark B on ws1, switch to ws2, spawn E, swap E <-> B.
    state.apply(CoreAction::ToggleMark).unwrap();
    assert!(state.mark.is_some());
    state
        .apply(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    let e = spawn_active_window(&mut state, "E");
    assert_eq!(state.derived_focused_window(), Some(e));
    state.apply(CoreAction::SwapWithMark).unwrap();
    assert_eq!(state.mark, None);
    assert_eq!(state.windows[b].workspace, state.workspace_by_name("2"));
    assert_eq!(state.windows[e].workspace, Some(ws1));
}

#[test]
fn resize_edge_mode_selects_and_pushes_literal_directions() {
    let (mut state, _mid, [_a, b, _c, _d]) = setup_horizontal_strip_4();

    // Focus B (middle child: both East and West edges are movable; North/South are not).
    state
        .apply(CoreAction::Focus {
            direction: FocusDirection::East,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(b));
    let ws_id = state.active_or_fallback_workspace();

    // Enter resize mode -> auto-selects East.
    state.apply(CoreAction::ResizeAutoEdge).unwrap();
    assert_eq!(state.workspaces[ws_id].resize_edge, Some(Direction::East));

    // Selecting North (unmovable in horizontal strip) is a no-op; East stays selected.
    state
        .apply(CoreAction::ResizeSelectEdge {
            direction: Direction::North,
        })
        .unwrap();
    assert_eq!(state.workspaces[ws_id].resize_edge, Some(Direction::East));

    let b_nid = match state.workspaces[ws_id].focused_target {
        Some(FocusTarget::TiledNode(nid)) => nid,
        _ => panic!("expected B node"),
    };
    let w0 = state.node_raw_rect(ws_id, b_nid).unwrap().width;

    // Push East edge East (L) -> grows B wider.
    state
        .apply(CoreAction::ResizePushEdge {
            direction: Direction::East,
            delta_px: 80,
        })
        .unwrap();
    let w1 = state.node_raw_rect(ws_id, b_nid).unwrap().width;
    assert!(
        w1 > w0,
        "pushing East edge East should widen B ({w1} vs {w0})"
    );

    // Push East edge North (orthogonal) -> no-op.
    state
        .apply(CoreAction::ResizePushEdge {
            direction: Direction::North,
            delta_px: 80,
        })
        .unwrap();
    assert_eq!(state.node_raw_rect(ws_id, b_nid).unwrap().width, w1);

    // Select West edge (h), then push West edge West (H) -> grows B wider on the left!
    state
        .apply(CoreAction::ResizeSelectEdge {
            direction: Direction::West,
        })
        .unwrap();
    assert_eq!(state.workspaces[ws_id].resize_edge, Some(Direction::West));
    state
        .apply(CoreAction::ResizePushEdge {
            direction: Direction::West,
            delta_px: 80,
        })
        .unwrap();
    let w2 = state.node_raw_rect(ws_id, b_nid).unwrap().width;
    assert!(
        w2 > w1,
        "pushing West edge West should widen B ({w2} vs {w1})"
    );

    // Exit resize mode clears resize_edge.
    state.apply(CoreAction::ResizeExit).unwrap();
    assert_eq!(state.workspaces[ws_id].resize_edge, None);
}

#[test]
fn select_marquee_computes_minimal_covering_target() {
    // On 1600x900 horizontal strip H[A, B, C, D], each leaf is 400px wide:
    // A: [0..400), B: [400..800), C: [800..1200), D: [1200..1600).
    let (state, mid, _wins) = setup_horizontal_strip_4();
    let ws_id = state.active_or_fallback_workspace();
    let root = state.workspaces[ws_id].root.unwrap();

    // Marquee inside A only -> TiledNode(A).
    let sel_a = state.select_marquee(mid, Rect::new(50, 50, 100, 100));
    assert!(matches!(sel_a, Some(FocusTarget::TiledNode(_))));

    // Marquee spanning B and C -> TiledSlice { parent: root, start: 1, end: 3 }.
    let sel_bc = state.select_marquee(mid, Rect::new(500, 100, 400, 100));
    assert_eq!(
        sel_bc,
        Some(FocusTarget::TiledSlice {
            parent: root,
            start: 1,
            end: 3,
        })
    );

    // Marquee spanning A..D -> canonicalizes to TiledNode(root).
    let sel_all = state.select_marquee(mid, Rect::new(100, 100, 1300, 100));
    assert_eq!(sel_all, Some(FocusTarget::TiledNode(root)));
}

#[test]
fn mark_repairs_when_marked_slice_shrinks_or_collapses() {
    let (mut state, _mid, [_a, b, c, _d]) = setup_horizontal_strip_4();
    let ws_id = state.active_or_fallback_workspace();

    // Select [B, C] and mark it.
    state
        .apply(CoreAction::Focus {
            direction: FocusDirection::East,
        })
        .unwrap();
    state.apply(CoreAction::VisualStart).unwrap();
    state
        .apply(CoreAction::VisualMove {
            direction: Direction::East,
        })
        .unwrap();
    state.apply(CoreAction::ToggleMark).unwrap();
    assert!(matches!(
        state.mark.map(|m| m.target),
        Some(PreselectTarget::Slice {
            start: 1,
            end: 3,
            ..
        })
    ));

    // Unmap B -> marked slice [B, C] shrinks to single leaf C!
    state
        .apply(CoreEvent::WindowUnmapped { window_id: b })
        .unwrap();
    let Some(mark) = state.mark else {
        panic!("mark should survive as C when B unmaps");
    };
    let PreselectTarget::Node(c_nid) = mark.target else {
        panic!("expected mark to canonicalize to TiledNode(C), got {mark:?}");
    };
    assert_eq!(state.nodes[c_nid].window_id(), Some(c));

    // Unmap C -> mark clears cleanly.
    state
        .apply(CoreEvent::WindowUnmapped { window_id: c })
        .unwrap();
    assert_eq!(state.mark, None);
    assert_eq!(state.workspaces[ws_id].visual_anchor, None);
}

#[test]
fn visual_anchor_cleared_on_slice_rotate_and_cross_workspace_subtree_move() {
    // Path A: Selecting [B, C, D] in Visual mode on H[A, B, C, D] and rotating 90 deg
    // wraps [B, C, D] into a new child, shrinking H.children.len() from 4 to 2.
    let (mut state, _mid, [_a, _b, _c, _d]) = setup_horizontal_strip_4();
    let ws1 = state.active_or_fallback_workspace();

    state
        .apply(CoreAction::Focus {
            direction: FocusDirection::East,
        })
        .unwrap();
    state.apply(CoreAction::VisualStart).unwrap();
    state
        .apply(CoreAction::VisualMove {
            direction: Direction::East,
        })
        .unwrap();
    state
        .apply(CoreAction::VisualMove {
            direction: Direction::East,
        })
        .unwrap();
    assert!(state.workspaces[ws1].visual_anchor.is_some());

    state
        .apply(CoreAction::Rotate {
            angle: RotationAngle::Deg90,
            target: None,
        })
        .unwrap();
    assert_eq!(state.workspaces[ws1].visual_anchor, None);
    state.check_invariants().unwrap();
}

#[test]
fn cross_workspace_move_mark_clears_dangling_preselect_and_visual_anchor() {
    // Build ws1 = H[ V[A, B], C ]. Arm Preselect on A, set VisualAnchor on V, mark V,
    // then move V into a receptacle on ws2. Both ws1.preselect and ws1.visual_anchor must clear.
    let (mut state, _mid) = setup_single_monitor();
    let ws1 = state.active_or_fallback_workspace();
    let a = spawn_active_window(&mut state, "A");
    state
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::East,
        })
        .unwrap();
    let _c = spawn_active_window(&mut state, "C");

    state
        .apply(CoreAction::Focus {
            direction: FocusDirection::West,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(a));
    state
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::South,
        })
        .unwrap();
    let _b = spawn_active_window(&mut state, "B");

    // Arm preselect on B (inside V).
    state
        .apply(CoreAction::Preselect {
            direction: Direction::East,
            ratio: None,
            target: None,
        })
        .unwrap();
    assert!(state.workspaces[ws1].preselect.is_some());

    // Elevate to V and mark it, then step down to B and start Visual mode (anchor.parent = V).
    state
        .apply(CoreAction::Focus {
            direction: FocusDirection::Parent,
        })
        .unwrap();
    state.apply(CoreAction::ToggleMark).unwrap();
    state
        .apply(CoreAction::Focus {
            direction: FocusDirection::Child,
        })
        .unwrap();
    state.apply(CoreAction::VisualStart).unwrap();
    assert!(state.workspaces[ws1].visual_anchor.is_some());

    // Switch to ws2, open a receptacle, and move marked V into it.
    state
        .apply(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    state
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::East,
        })
        .unwrap();
    state.apply(CoreAction::MoveMarkToFocused).unwrap();

    assert_eq!(state.mark, None);
    assert_eq!(state.workspaces[ws1].preselect, None);
    assert_eq!(state.workspaces[ws1].visual_anchor, None);
    state.check_invariants().unwrap();
}

#[test]
fn orthogonal_open_receptacle_repairs_slice_preselect_on_same_parent() {
    let (mut state, mid, [a, b, c, d]) = setup_horizontal_strip_4();
    let ws_id = state.monitors[mid].active_workspace;
    let root = state.workspaces[ws_id].root.unwrap();

    // Case 1: preselect on exact focused slice [B, C] (1..3), then orthogonal OpenReceptacle(South).
    state
        .apply(CoreAction::SetFocusTarget {
            target: FocusTarget::TiledSlice {
                parent: root,
                start: 1,
                end: 3,
            },
        })
        .unwrap();
    state
        .apply(CoreAction::Preselect {
            direction: Direction::South,
            ratio: None,
            target: None,
        })
        .unwrap();
    assert!(matches!(
        state.workspaces[ws_id].preselect,
        Some((
            PreselectTarget::Slice {
                parent,
                start: 1,
                end: 3
            },
            _
        )) if parent == root
    ));

    state
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::South,
        })
        .unwrap();
    state.check_invariants().unwrap();

    // Preselect should now point to the inner horizontal split wrapping [B, C].
    let (repaired_pt, _) = state.workspaces[ws_id]
        .preselect
        .expect("preselect should be repaired rather than dangling");
    let PreselectTarget::Node(inner_split) = repaired_pt else {
        panic!("expected repaired PreselectTarget::Node, got {repaired_pt:?}");
    };
    let NodeKind::Split { axis, children } = &state.nodes[inner_split].kind else {
        panic!("expected inner Split node");
    };
    assert_eq!(*axis, SplitAxis::Horizontal);
    assert_eq!(children.len(), 2);
    assert_eq!(state.nodes[children[0].node].window_id(), Some(b));
    assert_eq!(state.nodes[children[1].node].window_id(), Some(c));

    // Case 2: disjoint slice preselect on same parent shifts cleanly when earlier slice is wrapped.
    let (mut state2, mid2, [_a2, _b2, c2, d2]) = setup_horizontal_strip_4();
    let ws2 = state2.monitors[mid2].active_workspace;
    let root2 = state2.workspaces[ws2].root.unwrap();

    state2
        .apply(CoreAction::SetFocusTarget {
            target: FocusTarget::TiledSlice {
                parent: root2,
                start: 2,
                end: 4,
            },
        })
        .unwrap();
    state2
        .apply(CoreAction::Preselect {
            direction: Direction::South,
            ratio: None,
            target: None,
        })
        .unwrap();
    state2
        .apply(CoreAction::SetFocusTarget {
            target: FocusTarget::TiledSlice {
                parent: root2,
                start: 0,
                end: 2,
            },
        })
        .unwrap();
    state2
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::South,
        })
        .unwrap();
    state2.check_invariants().unwrap();

    // root2 now has 3 children: [V[H[A, B], Rec], C, D]; preselect on [C, D] shifted to (1..3).
    let (shifted_pt, _) = state2.workspaces[ws2]
        .preselect
        .expect("disjoint preselect slice should survive");
    assert_eq!(
        shifted_pt,
        PreselectTarget::Slice {
            parent: root2,
            start: 1,
            end: 3,
        }
    );
    let NodeKind::Split { children, .. } = &state2.nodes[root2].kind else {
        panic!("expected root2 Split");
    };
    assert_eq!(state2.nodes[children[1].node].window_id(), Some(c2));
    assert_eq!(state2.nodes[children[2].node].window_id(), Some(d2));
    let _ = (a, d);
}

#[test]
fn wrap_slice_into_split_repairs_mark_on_same_parent() {
    let (mut state, mid, [a, b, c, d]) = setup_horizontal_strip_4();
    let ws_id = state.monitors[mid].active_workspace;
    let root = state.workspaces[ws_id].root.unwrap();

    // Mark disjoint slice [C, D] at (2..4).
    state
        .apply(CoreAction::SetFocusTarget {
            target: FocusTarget::TiledSlice {
                parent: root,
                start: 2,
                end: 4,
            },
        })
        .unwrap();
    state.apply(CoreAction::ToggleMark).unwrap();
    assert_eq!(
        state.mark.map(|m| m.target),
        Some(PreselectTarget::Slice {
            parent: root,
            start: 2,
            end: 4,
        })
    );

    // Focus slice [A, B] at (0..2) and rotate it 90° (calls wrap_slice_into_split).
    state
        .apply(CoreAction::SetFocusTarget {
            target: FocusTarget::TiledSlice {
                parent: root,
                start: 0,
                end: 2,
            },
        })
        .unwrap();
    state
        .apply(CoreAction::Rotate {
            angle: RotationAngle::Deg90,
            target: None,
        })
        .unwrap();
    state.check_invariants().unwrap();

    // root now has 3 children: [V[A, B], C, D]; mark must have shifted to (1..3) covering [C, D].
    assert_eq!(
        state.mark.map(|m| m.target),
        Some(PreselectTarget::Slice {
            parent: root,
            start: 1,
            end: 3,
        })
    );
    let NodeKind::Split { children, .. } = &state.nodes[root].kind else {
        panic!("expected root Split");
    };
    assert_eq!(state.nodes[children[1].node].window_id(), Some(c));
    assert_eq!(state.nodes[children[2].node].window_id(), Some(d));
    let _ = (a, b);
}

#[test]
fn move_mark_to_focused_preserves_valid_source_workspace_focus() {
    let (mut state, mid) = setup_single_monitor();
    let ws1 = state.monitors[mid].active_workspace;

    let a = spawn_active_window(&mut state, "A");
    let _b = spawn_active_window(&mut state, "B");
    // Open a receptacle R on ws1 so we can focus R while B is in focus_history.
    state
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::East,
        })
        .unwrap();
    let Some(FocusTarget::TiledNode(rec_on_ws1)) = state.workspaces[ws1].focused_target else {
        panic!("expected receptacle focused on ws1");
    };

    // Mark A, then return focus to rec_on_ws1 on ws1.
    let node_a = state.window_node(a).unwrap();
    state
        .apply(CoreAction::SetFocusTarget {
            target: FocusTarget::TiledNode(node_a),
        })
        .unwrap();
    state.apply(CoreAction::ToggleMark).unwrap();
    state
        .apply(CoreAction::SetFocusTarget {
            target: FocusTarget::TiledNode(rec_on_ws1),
        })
        .unwrap();
    assert_eq!(
        state.workspaces[ws1].focused_target,
        Some(FocusTarget::TiledNode(rec_on_ws1))
    );

    // Switch to ws2, open a receptacle, and move marked A into it.
    state
        .apply(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    state
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::East,
        })
        .unwrap();
    state.apply(CoreAction::MoveMarkToFocused).unwrap();
    state.check_invariants().unwrap();

    // ws1's valid focus on rec_on_ws1 must NOT have been clobbered to B!
    assert_eq!(
        state.workspaces[ws1].focused_target,
        Some(FocusTarget::TiledNode(rec_on_ws1))
    );
}

#[test]
fn modal_state_cleared_across_focus_layer_cycle_float_move_reposition_rotate_flip() {
    let (mut state, mid, [a, b, c, _d]) = setup_horizontal_strip_4();
    let ws_id = state.monitors[mid].active_workspace;

    // Helper: set navigation_depth, visual_anchor, and resize_edge via normal actions.
    let arm_modal = |s: &mut State| {
        let nid_b = s.window_node(b).unwrap();
        s.apply(CoreAction::SetFocusTarget {
            target: FocusTarget::TiledNode(nid_b),
        })
        .unwrap();
        s.apply(CoreAction::VisualStart).unwrap();
        s.apply(CoreAction::VisualMove {
            direction: Direction::East,
        })
        .unwrap();
        s.apply(CoreAction::ResizeAutoEdge).unwrap();
        // Also set navigation_depth via parent/child or directly by focusing parent after visual.
        assert!(s.workspaces[ws_id].visual_anchor.is_some());
        assert!(s.workspaces[ws_id].resize_edge.is_some());
    };

    // 1. focus_cycle_tiled clears modal state.
    arm_modal(&mut state);
    state
        .apply(CoreAction::Focus {
            direction: FocusDirection::Next,
        })
        .unwrap();
    assert_eq!(state.workspaces[ws_id].navigation_depth, None);
    assert_eq!(state.workspaces[ws_id].visual_anchor, None);
    assert_eq!(state.workspaces[ws_id].resize_edge, None);
    state.check_invariants().unwrap();

    // 2. focus_window_in_workspace (via PointerFocusWindow) clears modal state.
    arm_modal(&mut state);
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: a });
    assert_eq!(state.workspaces[ws_id].navigation_depth, None);
    assert_eq!(state.workspaces[ws_id].visual_anchor, None);
    assert_eq!(state.workspaces[ws_id].resize_edge, None);
    state.check_invariants().unwrap();

    // 3. toggle_window_floating clears modal state, and focus_tiled_layer clears modal state.
    arm_modal(&mut state);
    state
        .apply(CoreAction::ToggleFloating {
            target: Some(NodeSelector::Window(a)),
        })
        .unwrap();
    assert_eq!(state.workspaces[ws_id].navigation_depth, None);
    assert_eq!(state.workspaces[ws_id].visual_anchor, None);
    assert_eq!(state.workspaces[ws_id].resize_edge, None);
    state.check_invariants().unwrap();

    // Arm resize_edge on floating window, then switch to tiled layer -> cleared.
    state.apply(CoreAction::ResizeAutoEdge).unwrap();
    assert!(state.workspaces[ws_id].resize_edge.is_some());
    state
        .apply(CoreAction::Focus {
            direction: FocusDirection::Tiled,
        })
        .unwrap();
    assert_eq!(state.workspaces[ws_id].navigation_depth, None);
    assert_eq!(state.workspaces[ws_id].visual_anchor, None);
    assert_eq!(state.workspaces[ws_id].resize_edge, None);
    state.check_invariants().unwrap();

    // Re-tile `a` so we have 4 tiled windows again.
    state
        .apply(CoreAction::ToggleFloating {
            target: Some(NodeSelector::Window(a)),
        })
        .unwrap();

    // 4. flip_subtree clears visual_anchor when va.parent is in subtree.
    arm_modal(&mut state);
    state
        .apply(CoreAction::Flip {
            axis: FlipAxis::Horizontal,
            target: None,
        })
        .unwrap();
    assert_eq!(state.workspaces[ws_id].visual_anchor, None);
    state.check_invariants().unwrap();

    // 5. rotate_subtree clears visual_anchor when va.parent is in subtree.
    arm_modal(&mut state);
    state
        .apply(CoreAction::Rotate {
            angle: RotationAngle::Deg90,
            target: None,
        })
        .unwrap();
    assert_eq!(state.workspaces[ws_id].visual_anchor, None);
    state.check_invariants().unwrap();

    // 6. reposition_node clears modal state.
    let nb = state.window_node(b).unwrap();
    let nc = state.window_node(c).unwrap();
    state
        .apply(CoreAction::SetFocusTarget {
            target: FocusTarget::TiledNode(nb),
        })
        .unwrap();
    state.apply(CoreAction::ResizeAutoEdge).unwrap();
    state
        .apply(CoreAction::RepositionNode {
            source: nb,
            target: nc,
            placement: DropPlacement::Swap,
        })
        .unwrap();
    assert_eq!(state.workspaces[ws_id].navigation_depth, None);
    assert_eq!(state.workspaces[ws_id].visual_anchor, None);
    assert_eq!(state.workspaces[ws_id].resize_edge, None);
    state.check_invariants().unwrap();

    // 7. move_leaf_in_direction (receptacle branch) clears modal state.
    let (mut s2, mid2) = setup_single_monitor();
    let ws2 = s2.monitors[mid2].active_workspace;
    let w1 = spawn_active_window(&mut s2, "w1");
    s2.apply(CoreAction::OpenReceptacle {
        direction: Direction::East,
    })
    .unwrap();
    let n1 = s2.window_node(w1).unwrap();
    s2.apply(CoreAction::SetFocusTarget {
        target: FocusTarget::TiledNode(n1),
    })
    .unwrap();
    s2.apply(CoreAction::VisualStart).unwrap();
    s2.apply(CoreAction::ResizeAutoEdge).unwrap();
    assert!(s2.workspaces[ws2].visual_anchor.is_some());
    assert!(s2.workspaces[ws2].resize_edge.is_some());
    s2.apply(CoreAction::Move {
        direction: Direction::East,
        target: Some(NodeSelector::Node(n1)),
    })
    .unwrap();
    assert_eq!(s2.workspaces[ws2].navigation_depth, None);
    assert_eq!(s2.workspaces[ws2].visual_anchor, None);
    assert_eq!(s2.workspaces[ws2].resize_edge, None);
    s2.check_invariants().unwrap();
}

#[test]
fn move_mark_to_focused_exits_fullscreen_and_updates_focus_history() {
    let (mut state, mid) = setup_single_monitor();
    let ws1 = state.monitors[mid].active_workspace;

    // Create w1 on ws1 and mark it.
    let w1 = spawn_active_window(&mut state, "marked-win");
    state.apply(CoreAction::ToggleMark).unwrap();
    assert!(state.mark.is_some());

    // Switch to ws2, open w2, fullscreen w2, then open a receptacle (which focuses the receptacle
    // while leaving w2 fullscreen, or fullscreen w2 explicitly by Window selector).
    state
        .apply(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    let ws2 = state.workspace_by_name("2").unwrap();
    let w2 = spawn_active_window(&mut state, "fs-win");
    state
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::East,
        })
        .unwrap();
    state
        .apply(CoreAction::ToggleFullscreen {
            target: Some(NodeSelector::Window(w2)),
        })
        .unwrap();
    assert_eq!(state.workspaces[ws2].fullscreen, Some(w2));

    // Move marked w1 into the focused receptacle on ws2.
    state.apply(CoreAction::MoveMarkToFocused).unwrap();
    state.check_invariants().unwrap();

    // Fullscreen on ws2 must have exited and w1 must be most recent in focus_history.
    assert_eq!(
        state.workspaces[ws2].fullscreen, None,
        "moving marked window onto workspace with active fullscreen must exit fullscreen"
    );
    assert_eq!(
        state.workspaces[ws2].focus_history.last().copied(),
        Some(w1),
        "moved window must be promoted to top of destination focus_history"
    );
    assert_eq!(state.derived_focused_window(), Some(w1));
    let _ = ws1;
}
