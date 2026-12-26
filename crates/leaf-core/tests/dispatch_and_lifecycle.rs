//! Unit & integration tests covering the core dispatch matrix, two-stage window lifecycle,
//! monitor hotplug, 0-monitor fallback, ad-hoc workspace GC, rules, and layout edge cases.

use leaf_core::{
    AutomaticScheme, CoreAction, CoreConfig, CoreError, CoreEvent, CoreIpcEvent, Direction,
    DropPlacement, Effect, FlipAxis, FloatingReorder, FocusDirection, FocusTarget, LayoutMode,
    LayoutSelection, LeafContent, MIN_RATIO, MonitorTarget, MonocleCycleAxis, NodeKind,
    NodeSelector, Rect, RotationAngle, RuleAction, RuleMatcher, Size, SplitAxis,
    SplitDividerUpdate, State, SwapTarget, WindowLifecycle, WindowMeta, WindowRule, WindowType,
    compute_layout,
};

fn setup_single_monitor() -> (State, leaf_core::MonitorId) {
    let mut state = State::new(CoreConfig::default());
    let (mid, _) = state.on_monitor_added(
        "DP-1".to_string(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 32, 1920, 1048),
    );
    (state, mid)
}

fn map_active_window(state: &mut State, app_id: &str) -> leaf_core::WindowId {
    let (wid, _) = state.on_window_pending(WindowMeta {
        app_id: Some(app_id.to_string()),
        ..Default::default()
    });
    state.apply_event(CoreEvent::WindowActivated { window_id: wid });
    wid
}

#[test]
fn two_stage_lifecycle_pending_does_not_steal_focus_and_unmap_cleans_up() {
    let (mut state, _) = setup_single_monitor();
    let w1 = map_active_window(&mut state, "alacritty");
    assert_eq!(state.derived_focused_window(), Some(w1));

    // Stage 1: Pending window receives initial ConfigureWindow without stealing focus.
    let (w2, pending_effects) = state.on_window_pending(WindowMeta {
        app_id: Some("firefox".to_string()),
        ..Default::default()
    });
    assert_eq!(state.windows[w2].lifecycle, WindowLifecycle::Pending);
    assert_eq!(state.derived_focused_window(), Some(w1));
    assert!(pending_effects.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow { id, tiled: true, rect, .. }
            if *id == w2 && rect.width >= 1 && rect.height >= 1
    )));

    // Unmapping while still Pending leaves no ghost slot.
    state.apply_event(CoreEvent::WindowUnmapped { window_id: w2 });
    assert!(!state.windows.contains_key(w2));
    assert_eq!(state.nodes.len(), 1);
    assert_eq!(state.derived_focused_window(), Some(w1));
    state.check_invariants().unwrap();

    // Stage 1 -> Stage 2: Activating promotes to Active and takes focus.
    let (w3, _) = state.on_window_pending(WindowMeta {
        app_id: Some("foot".to_string()),
        ..Default::default()
    });
    assert_eq!(state.derived_focused_window(), Some(w1));
    state.apply_event(CoreEvent::WindowActivated { window_id: w3 });
    assert_eq!(state.windows[w3].lifecycle, WindowLifecycle::Active);
    assert_eq!(state.derived_focused_window(), Some(w3));
    state.check_invariants().unwrap();
}

#[test]
fn dispatch_matrix_leaf_receptacle_split_floating() {
    let (mut state, mid) = setup_single_monitor();
    let w1 = map_active_window(&mut state, "a");
    let w2 = map_active_window(&mut state, "b");
    let ws_id = state.monitors[mid].active_workspace;

    // Focus parent -> internal Split.
    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::Parent,
        })
        .unwrap();
    let split_nid = match state.workspaces[ws_id].focused_target {
        Some(FocusTarget::TiledNode(nid)) => nid,
        other => panic!("expected TiledNode(Split), got {other:?}"),
    };
    assert!(matches!(
        state.nodes[split_nid].kind,
        NodeKind::Split { .. }
    ));
    // Derived focused window on Split uses focus_history (w2 is most recent).
    assert_eq!(state.derived_focused_window(), Some(w2));

    // Close on Split is a no-op (prevents accidental subtree loss).
    let close_out = state
        .apply_action(CoreAction::Close { target: None })
        .unwrap();
    assert!(close_out.effects.is_empty());
    assert!(!close_out.changed);
    assert_eq!(state.windows.len(), 2);

    // ToggleFloating / ToggleFullscreen / MoveToWorkspace on Split are no-ops.
    state
        .apply_action(CoreAction::ToggleFloating { target: None })
        .unwrap();
    state
        .apply_action(CoreAction::ToggleFullscreen { target: None })
        .unwrap();
    state
        .apply_action(CoreAction::MoveToWorkspace {
            name: "2".to_string(),
            target: None,
        })
        .unwrap();
    assert_eq!(state.windows[w1].workspace, Some(ws_id));
    assert_eq!(state.windows[w2].workspace, Some(ws_id));
    assert!(!state.windows[w2].floating);
    assert_eq!(state.workspaces[ws_id].fullscreen, None);

    // Focus child steps toward most recent focus_history descendant (w2).
    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::Child,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w2));

    // Insert receptacle and focus it.
    state.apply_action(CoreAction::InsertReceptacle).unwrap();
    let rec_nid = state
        .nodes
        .iter()
        .find_map(|(nid, n)| n.is_receptacle().then_some(nid))
        .expect("receptacle inserted");

    // ToggleFloating / ToggleFullscreen on receptacle are no-ops.
    state
        .apply_action(CoreAction::ToggleFloating {
            target: Some(NodeSelector::Node(rec_nid)),
        })
        .unwrap();
    state
        .apply_action(CoreAction::ToggleFullscreen {
            target: Some(NodeSelector::Node(rec_nid)),
        })
        .unwrap();
    assert!(state.nodes.contains_key(rec_nid));

    // Close on receptacle deletes it immediately without emitting CloseWindow.
    let out = state
        .apply_action(CoreAction::Close {
            target: Some(NodeSelector::Node(rec_nid)),
        })
        .unwrap();
    assert!(out.changed);
    assert!(!state.nodes.contains_key(rec_nid));
    assert!(
        !out.effects
            .iter()
            .any(|e| matches!(e, Effect::CloseWindow { .. }))
    );

    // Floating window dispatch: toggle-floating, close emits CloseWindow, focus-layer-toggle switches back to tiled.
    state
        .apply_action(CoreAction::ToggleFloating { target: None })
        .unwrap();
    assert!(state.windows[w2].floating);
    assert_eq!(
        state.workspaces[ws_id].focused_target,
        Some(FocusTarget::Floating(w2))
    );
    let close_float = state
        .apply_action(CoreAction::Close { target: None })
        .unwrap();
    assert!(close_float.changed);
    assert!(
        close_float
            .effects
            .iter()
            .any(|e| matches!(e, Effect::CloseWindow { id } if *id == w2))
    );

    // focus-layer-toggle switches from floating -> tiled -> floating.
    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::ToggleLayer,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w1));
    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::ToggleLayer,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w2));

    state.check_invariants().unwrap();
}

#[test]
fn fullscreen_auto_exit_and_transient_sublayer() {
    let (mut state, mid) = setup_single_monitor();
    let w1 = map_active_window(&mut state, "game");
    let w2 = map_active_window(&mut state, "term");
    let ws_id = state.monitors[mid].active_workspace;

    // Focus w1 and make it fullscreen.
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: w1 });
    state
        .apply_action(CoreAction::ToggleFullscreen { target: None })
        .unwrap();
    assert_eq!(state.workspaces[ws_id].fullscreen, Some(w1));

    // Map a transient floating dialog of w1: should NOT exit fullscreen and renders above_fullscreen.
    let (dlg, _) = state.on_window_pending(WindowMeta {
        app_id: Some("game-dialog".to_string()),
        window_type: WindowType::Dialog,
        transient_for: Some(w1),
        ..Default::default()
    });
    state.apply_event(CoreEvent::WindowActivated { window_id: dlg });
    assert_eq!(state.workspaces[ws_id].fullscreen, Some(w1));
    let layout = compute_layout(&state, mid).unwrap();
    let dlg_layout = layout
        .floating
        .iter()
        .find(|f| f.window_id == dlg)
        .expect("dialog in floating layout");
    assert!(dlg_layout.above_fullscreen);

    // Focusing non-transient w2 automatically exits fullscreen.
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: w2 });
    assert_eq!(state.workspaces[ws_id].fullscreen, None);
    state.check_invariants().unwrap();
}

#[test]
fn monitor_hotplug_bijection_swap_and_zero_monitor_fallback() {
    let mut state = State::new(CoreConfig::default());

    // 0-monitor fallback: map a window before any monitor connects.
    let w0 = map_active_window(&mut state, "headless-app");
    assert_eq!(state.focused_monitor, None);
    assert_eq!(state.windows[w0].workspace, state.workspace_by_name("1"));
    state.check_invariants().unwrap();

    // Configure workspace "2" preferred_output = "eDP-1".
    state.apply_event(CoreEvent::WorkspacePreferredOutputUpdated {
        name: "2".to_string(),
        preferred_output: Some("eDP-1".to_string()),
    });

    // Connect DP-1 (gets lowest-numbered unviewed: "1") and eDP-1 (gets preferred: "2").
    let (dp1, _) = state.on_monitor_added(
        "DP-1".to_string(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );
    let (edp1, _) = state.on_monitor_added(
        "eDP-1".to_string(),
        Rect::new(1920, 0, 1504, 1003),
        Rect::new(1920, 0, 1504, 1003),
    );
    let ws1 = state.workspace_by_name("1").unwrap();
    let ws2 = state.workspace_by_name("2").unwrap();
    assert_eq!(state.monitors[dp1].active_workspace, ws1);
    assert_eq!(state.monitors[edp1].active_workspace, ws2);

    // Switch focused monitor (DP-1) to "2" (viewed on eDP-1) -> swaps workspaces!
    state
        .apply_action(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    assert_eq!(state.monitors[dp1].active_workspace, ws2);
    assert_eq!(state.monitors[edp1].active_workspace, ws1);

    // Disconnect eDP-1 -> records last_workspace_by_output["eDP-1"] = ws1.
    state.apply_event(CoreEvent::MonitorRemoved { monitor_id: edp1 });
    assert_eq!(state.last_workspace_by_output.get("eDP-1"), Some(&ws1));

    // Reconnect eDP-1 -> restores ws1 via Priority 1!
    let (edp1_reconnected, _) = state.on_monitor_added(
        "eDP-1".to_string(),
        Rect::new(1920, 0, 1504, 1003),
        Rect::new(1920, 0, 1504, 1003),
    );
    assert_eq!(state.monitors[edp1_reconnected].active_workspace, ws1);

    // Ad-hoc named workspace GC: switch to "scratch", then switch away while empty -> pruned.
    state
        .apply_action(CoreAction::FocusWorkspace {
            name: "scratch".to_string(),
        })
        .unwrap();
    assert!(state.workspace_by_name("scratch").is_some());
    state
        .apply_action(CoreAction::FocusWorkspace {
            name: "3".to_string(),
        })
        .unwrap();
    assert!(state.workspace_by_name("scratch").is_none());
    state.check_invariants().unwrap();
}

#[test]
fn tree_ops_swap_cycle_guard_rotate_flip_balance_equalize_resize_reposition() {
    let (mut state, mid) = setup_single_monitor();
    let w1 = map_active_window(&mut state, "w1");
    let w2 = map_active_window(&mut state, "w2");
    let w3 = map_active_window(&mut state, "w3");
    let ws_id = state.monitors[mid].active_workspace;
    let root = state.workspaces[ws_id].root.unwrap();

    // Find leaf for w1.
    let n1 = state
        .nodes
        .iter()
        .find_map(|(nid, n)| (n.window_id() == Some(w1)).then_some(nid))
        .unwrap();
    let n3 = state
        .nodes
        .iter()
        .find_map(|(nid, n)| (n.window_id() == Some(w3)).then_some(nid))
        .unwrap();

    // Cycle guard: cannot reposition root onto its own descendant n1.
    let err = state.apply_action(CoreAction::RepositionNode {
        source: root,
        target: n1,
        placement: DropPlacement::Swap,
    });
    assert_eq!(err, Err(CoreError::CycleDetected));

    // Set split divider directly (clamped).
    state
        .apply_action(CoreAction::SetSplitDividers {
            primary: SplitDividerUpdate {
                split_id: root,
                divider_index: 0,
                ratio: 0.001,
            },
            secondary: None,
        })
        .unwrap();
    if let NodeKind::Split { children, .. } = &state.nodes[root].kind {
        let pair_sum = children[0].weight + children[1].weight;
        assert!((children[0].weight / pair_sum - MIN_RATIO).abs() < 1e-5);
    } else {
        panic!("root should be Split");
    }

    // Equalize resets all weights to 1.0; Balance sets weights proportional to leaf counts (1 vs 2 -> 1/3 or 2/3).
    state
        .apply_action(CoreAction::Equalize {
            target: Some(NodeSelector::Node(root)),
        })
        .unwrap();
    if let NodeKind::Split { children, .. } = &state.nodes[root].kind {
        let sum: f32 = children.iter().map(|c| c.weight).sum();
        assert!((children[0].weight / sum - 0.5).abs() < 1e-6);
    }
    state
        .apply_action(CoreAction::Balance {
            target: Some(NodeSelector::Node(root)),
        })
        .unwrap();
    if let NodeKind::Split { children, .. } = &state.nodes[root].kind {
        let sum: f32 = children.iter().map(|c| c.weight).sum();
        let share = children[0].weight / sum;
        assert!((share - (1.0 / 3.0)).abs() < 1e-4 || (share - (2.0 / 3.0)).abs() < 1e-4);
    }

    // Rotate 90.
    state
        .apply_action(CoreAction::Rotate {
            angle: RotationAngle::Deg90,
            target: Some(NodeSelector::Node(root)),
        })
        .unwrap();

    // Flip horizontal & vertical.
    state
        .apply_action(CoreAction::Flip {
            axis: FlipAxis::Horizontal,
            target: Some(NodeSelector::Node(root)),
        })
        .unwrap();
    state
        .apply_action(CoreAction::Flip {
            axis: FlipAxis::Vertical,
            target: Some(NodeSelector::Node(root)),
        })
        .unwrap();

    // Reposition n3 to Split(North) of n1.
    state
        .apply_action(CoreAction::RepositionNode {
            source: n3,
            target: n1,
            placement: DropPlacement::Split(Direction::North),
        })
        .unwrap();

    // Swap with Biggest and Last.
    state
        .apply_action(CoreAction::Swap {
            target: SwapTarget::Biggest,
            source: Some(NodeSelector::Window(w2)),
        })
        .unwrap();
    state
        .apply_action(CoreAction::Swap {
            target: SwapTarget::Last,
            source: Some(NodeSelector::Window(w2)),
        })
        .unwrap();

    // Resize edge in logical pixels.
    state
        .apply_action(CoreAction::Resize {
            direction: Direction::East,
            delta_px: 100,
            target: Some(NodeSelector::Window(w1)),
        })
        .unwrap();

    state.check_invariants().unwrap();
}

#[test]
fn one_shot_target_receptacle_rule_and_monocle_skips_receptacles() {
    let (mut state, mid) = setup_single_monitor();
    let w1 = map_active_window(&mut state, "w1");
    state.apply_action(CoreAction::InsertReceptacle).unwrap();
    let rec_nid = state
        .nodes
        .iter()
        .find_map(|(nid, n)| n.is_receptacle().then_some(nid))
        .unwrap();

    // Add one-shot rule targeting that receptacle.
    state
        .apply_action(CoreAction::AddOneShotRule {
            rule: WindowRule {
                matcher: RuleMatcher {
                    app_id: Some("targeted".to_string()),
                    ..Default::default()
                },
                action: RuleAction {
                    target_receptacle: Some(rec_nid),
                    ..Default::default()
                },
                one_shot: true,
            },
        })
        .unwrap();

    let w2 = map_active_window(&mut state, "targeted");
    // Receptacle was replaced in place by w2!
    assert_eq!(state.nodes[rec_nid].window_id(), Some(w2));
    assert!(state.one_shot_rules().is_empty());

    // Insert another receptacle and switch to Monocle: focus next cycles w2 -> w1 -> w2 skipping receptacle.
    state.apply_action(CoreAction::InsertReceptacle).unwrap();
    state
        .apply_action(CoreAction::SetLayout {
            selection: LayoutSelection::Monocle,
        })
        .unwrap();
    let ws_id = state.monitors[mid].active_workspace;
    assert_eq!(state.workspaces[ws_id].layout, LayoutMode::Monocle);

    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::Next,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w1));
    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::Next,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w2));
    state.check_invariants().unwrap();
}

#[test]
fn monocle_cycle_axis_controls_cardinal_focus() {
    let (mut state, mid) = setup_single_monitor();
    let w1 = map_active_window(&mut state, "a");
    let w2 = map_active_window(&mut state, "b");
    let w3 = map_active_window(&mut state, "c");
    // Add a receptacle to ensure monocle cardinal cycling skips it.
    state.apply_action(CoreAction::InsertReceptacle).unwrap();
    state
        .apply_action(CoreAction::SetLayout {
            selection: LayoutSelection::Monocle,
        })
        .unwrap();

    // Focus w1 explicitly to establish deterministic order [w1, w2, w3].
    let w1_nid = state.window_node(w1).unwrap();
    let ws_id = state.monitors[mid].active_workspace;
    state.workspaces[ws_id].focused_target = Some(FocusTarget::TiledNode(w1_nid));

    // Default (`Both`): East/South advance, West/North retreat, wrapping around and skipping receptacles.
    assert_eq!(state.config.monocle_cycle_axis, MonocleCycleAxis::Both);
    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::East,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w2));
    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::South,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w3));
    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::East,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w1));
    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::North,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w3));
    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::West,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w2));

    // Elevated Split target in monocle anchors on its derived monocle window (w2 -> w3).
    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::Parent,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w2));
    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::East,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w3));

    // `Horizontal`: East/West cycle; North/South are no-ops.
    state.config.monocle_cycle_axis = MonocleCycleAxis::Horizontal;
    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::South,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w3));
    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::North,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w3));
    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::East,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w1));

    // `Vertical`: South/North cycle; East/West are no-ops.
    state.config.monocle_cycle_axis = MonocleCycleAxis::Vertical;
    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::East,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w1));
    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::West,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w1));
    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::South,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w2));

    // `None`: all cardinal directions are no-ops, while explicit Next/Prev still cycle.
    state.config.monocle_cycle_axis = MonocleCycleAxis::None;
    for dir in [
        FocusDirection::North,
        FocusDirection::South,
        FocusDirection::East,
        FocusDirection::West,
    ] {
        state
            .apply_action(CoreAction::Focus { direction: dir })
            .unwrap();
        assert_eq!(state.derived_focused_window(), Some(w2));
    }
    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::Next,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w3));

    // Floating windows on a monocle workspace keep 2D spatial navigation even when `None`.
    let f1 = map_active_window(&mut state, "float-left");
    state
        .apply_action(CoreAction::ToggleFloating { target: None })
        .unwrap();
    state.windows[f1].floating_rect = Rect::new(100, 100, 300, 200);
    let f2 = map_active_window(&mut state, "float-right");
    state
        .apply_action(CoreAction::ToggleFloating { target: None })
        .unwrap();
    state.windows[f2].floating_rect = Rect::new(600, 100, 300, 200);
    assert_eq!(state.derived_focused_window(), Some(f2));
    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::West,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(f1));
    state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::East,
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(f2));

    state.check_invariants().unwrap();
}

#[test]
fn monocle_keeps_all_tiled_windows_configured_at_monocle_size() {
    let (mut state, mid) = setup_single_monitor();
    let workarea = state.monitors[mid].workarea;
    let w1 = map_active_window(&mut state, "a");
    let w2 = map_active_window(&mut state, "b");

    // In Tiled mode, both windows are narrower than the full workarea.
    let tiled_layout = compute_layout(&state, mid).unwrap();
    assert_eq!(tiled_layout.leaves.len(), 2);
    for leaf in &tiled_layout.leaves {
        assert!(leaf.content_rect.width < workarea.width);
    }

    // Enter Monocle: both w1 and w2 must be configured to the monocle rect (smart_borders => 0).
    let enter_effects = state
        .apply_action(CoreAction::SetLayout {
            selection: LayoutSelection::Monocle,
        })
        .unwrap()
        .effects;
    for wid in [w1, w2] {
        let rect = enter_effects.iter().find_map(|e| match *e {
            Effect::ConfigureWindow { id, rect, .. } if id == wid => Some(rect),
            _ => None,
        });
        assert_eq!(
            rect,
            Some(workarea),
            "entering monocle must configure every tiled window to monocle workarea"
        );
    }

    // Cycle focus in Monocle: both windows remain configured at full monocle size (no tiled resize).
    let cycle_effects = state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::East,
        })
        .unwrap()
        .effects;
    for wid in [w1, w2] {
        let rect = cycle_effects.iter().find_map(|e| match *e {
            Effect::ConfigureWindow { id, rect, .. } if id == wid => Some(rect),
            _ => None,
        });
        assert_eq!(
            rect,
            Some(workarea),
            "cycling in monocle must keep both focused and unfocused tiled windows at monocle size"
        );
    }

    // Exit Monocle back to Tiled: both windows return to their tiled rects.
    let exit_effects = state
        .apply_action(CoreAction::SetLayout {
            selection: LayoutSelection::Tiled,
        })
        .unwrap()
        .effects;
    for wid in [w1, w2] {
        let rect = exit_effects.iter().find_map(|e| match *e {
            Effect::ConfigureWindow { id, rect, .. } if id == wid => Some(rect),
            _ => None,
        });
        assert!(
            rect.is_some_and(|r| r.width < workarea.width),
            "exiting monocle must restore tiled rects"
        );
    }
    state.check_invariants().unwrap();
}

#[test]
fn layout_smart_gaps_smart_borders_dividers_and_tiny_workarea_clamping() {
    let mut state = State::new(CoreConfig {
        automatic_scheme: AutomaticScheme::Spiral,
        inner_gap: 12,
        outer_gap: 16,
        border_width: 4,
        smart_gaps: true,
        smart_borders: true,
        default_floating_size: Size::new(400, 300),
        ..CoreConfig::default()
    });
    let (mid, _) = state.on_monitor_added(
        "DP-1".to_string(),
        Rect::new(0, 0, 1000, 800),
        Rect::new(0, 0, 1000, 800),
    );

    // Single leaf: smart_gaps & smart_borders activate -> zero gap, zero border.
    let _w1 = map_active_window(&mut state, "a");
    let layout1 = compute_layout(&state, mid).unwrap();
    assert_eq!(layout1.leaves.len(), 1);
    assert_eq!(layout1.dividers.len(), 0);
    assert_eq!(layout1.leaves[0].border_width, 0);
    assert_eq!(layout1.leaves[0].content_rect, Rect::new(0, 0, 1000, 800));

    // Two leaves: gaps, borders, and 1 split divider appear.
    let _w2 = map_active_window(&mut state, "b");
    let layout2 = compute_layout(&state, mid).unwrap();
    assert_eq!(layout2.leaves.len(), 2);
    assert_eq!(layout2.dividers.len(), 1);
    assert_eq!(layout2.leaves[0].border_width, 4);
    assert!(layout2.leaves[0].content_rect.width < layout2.leaves[0].raw_rect.width);

    // Tiny workarea (5x5) with huge gaps/borders still clamps configure rects to >= 1x1.
    state.apply_event(CoreEvent::MonitorGeometryChanged {
        monitor_id: mid,
        geometry: Rect::new(0, 0, 5, 5),
        workarea: Rect::new(0, 0, 5, 5),
    });
    let tiny_layout = compute_layout(&state, mid).unwrap();
    for leaf in &tiny_layout.leaves {
        assert!(leaf.content_rect.width >= 1 && leaf.content_rect.height >= 1);
    }
    state.check_invariants().unwrap();
}

#[test]
fn nary_canonical_strip_slice_receptacle_and_local_divider_drag() {
    let mut state = State::new(CoreConfig {
        inner_gap: 0,
        outer_gap: 0,
        border_width: 0,
        smart_gaps: false,
        smart_borders: false,
        ..Default::default()
    });
    let (mid, _) = state.on_monitor_added(
        "DP-1".to_string(),
        Rect::new(0, 0, 900, 300),
        Rect::new(0, 0, 900, 300),
    );
    let ws_id = state.monitors[mid].active_workspace;

    // 1. Canonical uniqueness: opening 3 windows horizontally produces H([A, B, C]) with equal [1/3, 1/3, 1/3] widths.
    let wa = map_active_window(&mut state, "A");
    let wb = map_active_window(&mut state, "B");
    let wc = map_active_window(&mut state, "C");

    let root = state.workspaces[ws_id].root.unwrap();
    match &state.nodes[root].kind {
        NodeKind::Split { axis, children } => {
            assert_eq!(*axis, SplitAxis::Horizontal);
            assert_eq!(children.len(), 3);
            assert_eq!(state.nodes[children[0].node].window_id(), Some(wa));
            assert_eq!(state.nodes[children[1].node].window_id(), Some(wb));
            assert_eq!(state.nodes[children[2].node].window_id(), Some(wc));
        }
        other => panic!("expected 3-child horizontal Split, got {other:?}"),
    }
    let layout3 = compute_layout(&state, mid).unwrap();
    assert_eq!(layout3.leaves[0].raw_rect, Rect::new(0, 0, 300, 300));
    assert_eq!(layout3.leaves[1].raw_rect, Rect::new(300, 0, 300, 300));
    assert_eq!(layout3.leaves[2].raw_rect, Rect::new(600, 0, 300, 300));
    assert_eq!(layout3.dividers.len(), 2);

    // 2. Local divider drag: dragging divider 0 in H([A, B, C]) modifies only A and B, leaving C untouched.
    state
        .apply_action(CoreAction::SetSplitDividers {
            primary: SplitDividerUpdate {
                split_id: root,
                divider_index: 0,
                ratio: 0.25,
            },
            secondary: None,
        })
        .unwrap();
    let layout_after_drag = compute_layout(&state, mid).unwrap();
    assert_eq!(
        layout_after_drag.leaves[0].raw_rect,
        Rect::new(0, 0, 150, 300)
    );
    assert_eq!(
        layout_after_drag.leaves[1].raw_rect,
        Rect::new(150, 0, 450, 300)
    );
    assert_eq!(
        layout_after_drag.leaves[2].raw_rect,
        Rect::new(600, 0, 300, 300)
    );

    // 3. Slice receptacle: select [A, B] via `select-extend east`, open receptacle `south`, map D
    //    -> yields H([V([H([A, B]), D]), C]).
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: wa });
    state
        .apply_action(CoreAction::SelectExtend {
            direction: Direction::East,
        })
        .unwrap();
    assert_eq!(
        state.workspaces[ws_id].focused_target,
        Some(FocusTarget::TiledSlice {
            parent: root,
            start: 0,
            end: 2,
        })
    );
    state
        .apply_action(CoreAction::OpenReceptacle {
            direction: Direction::South,
        })
        .unwrap();
    let wd = map_active_window(&mut state, "D");

    let root = state.workspaces[ws_id].root.unwrap();
    let NodeKind::Split {
        axis: root_axis,
        children: root_children,
    } = &state.nodes[root].kind
    else {
        panic!("expected root Split");
    };
    assert_eq!(*root_axis, SplitAxis::Horizontal);
    assert_eq!(root_children.len(), 2);
    // Right child of root is C.
    assert_eq!(state.nodes[root_children[1].node].window_id(), Some(wc));

    // Left child of root is V([H([A, B]), D]).
    let v_id = root_children[0].node;
    let NodeKind::Split {
        axis: v_axis,
        children: v_children,
    } = &state.nodes[v_id].kind
    else {
        panic!("expected vertical Split");
    };
    assert_eq!(*v_axis, SplitAxis::Vertical);
    assert_eq!(v_children.len(), 2);
    assert_eq!(state.nodes[v_children[1].node].window_id(), Some(wd));

    let inner_h_id = v_children[0].node;
    let NodeKind::Split {
        axis: ih_axis,
        children: ih_children,
    } = &state.nodes[inner_h_id].kind
    else {
        panic!("expected inner horizontal Split");
    };
    assert_eq!(*ih_axis, SplitAxis::Horizontal);
    assert_eq!(ih_children.len(), 2);
    assert_eq!(state.nodes[ih_children[0].node].window_id(), Some(wa));
    assert_eq!(state.nodes[ih_children[1].node].window_id(), Some(wb));

    state.check_invariants().unwrap();
}

#[test]
fn multi_monitor_focus_changes_emit_deactivate_and_redraw_on_previous_monitor() {
    let mut state = State::new(CoreConfig::default());
    let (m1, _) = state.on_monitor_added(
        "DP-1".to_string(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );
    let (m2, _) = state.on_monitor_added(
        "DP-2".to_string(),
        Rect::new(1920, 0, 1920, 1080),
        Rect::new(1920, 0, 1920, 1080),
    );
    assert_eq!(state.focused_monitor, Some(m1));

    let w1 = map_active_window(&mut state, "app-on-m1");
    state
        .apply(CoreAction::FocusMonitor {
            target: leaf_core::MonitorTarget::Name("DP-2".to_string()),
        })
        .unwrap();
    let w2 = map_active_window(&mut state, "app-on-m2");

    // Switch back to m1 via FocusMonitor: m2's w2 must receive activated: false + redraw on m2.
    let effects = state
        .apply(CoreAction::FocusMonitor {
            target: leaf_core::MonitorTarget::Name("DP-1".to_string()),
        })
        .unwrap();
    assert!(effects.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            id,
            activated: false,
            ..
        } if *id == w2
    )));
    assert!(effects.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            id,
            activated: true,
            ..
        } if *id == w1
    )));
    assert!(effects.contains(&Effect::RequestRedraw { monitor_id: m2 }));
    assert!(effects.contains(&Effect::RequestRedraw { monitor_id: m1 }));

    // Focus w2 on m2 via PointerFocusWindow: m1's w1 must receive activated: false + redraw on m1.
    let ptr_effects = state
        .apply(CoreEvent::PointerFocusWindow { window_id: w2 })
        .unwrap();
    assert!(ptr_effects.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            id,
            activated: false,
            ..
        } if *id == w1
    )));
    assert!(ptr_effects.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            id,
            activated: true,
            ..
        } if *id == w2
    )));
    assert!(ptr_effects.contains(&Effect::RequestRedraw { monitor_id: m1 }));
    assert!(ptr_effects.contains(&Effect::RequestRedraw { monitor_id: m2 }));

    // Removing focused monitor m2 falls back to m1 and emits activated: true + redraw on m1.
    let rm_effects = state
        .apply(CoreEvent::MonitorRemoved { monitor_id: m2 })
        .unwrap();
    assert_eq!(state.focused_monitor, Some(m1));
    assert!(rm_effects.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            id,
            activated: true,
            ..
        } if *id == w1
    )));
    assert!(rm_effects.contains(&Effect::RequestRedraw { monitor_id: m1 }));
    state.check_invariants().unwrap();
}

#[test]
fn derived_monocle_window_skips_pending_leftmost_leaf() {
    let (mut state, mid) = setup_single_monitor();
    let ws_id = state.monitors[mid].active_workspace;

    // First window stays Pending (leftmost leaf).
    let (w_pending, _) = state.on_window_pending(WindowMeta {
        app_id: Some("pending".to_string()),
        ..Default::default()
    });
    // Second window activates with focus_on_activate = false (or we clear focus onto receptacle/floating).
    let w_active = map_active_window(&mut state, "active");
    // Open a floating window so focused_target is Floating (forcing monocle fallback path),
    // and clear w_active from focus_history via a synthetic check? Better: add a receptacle and focus it,
    // and test with a fresh pending + non-focused active window.
    let (w_float, _) = state.on_window_pending(WindowMeta {
        app_id: Some("dialog".to_string()),
        window_type: WindowType::Dialog,
        ..Default::default()
    });
    state
        .apply(CoreEvent::WindowActivated { window_id: w_float })
        .unwrap();

    // Remove w_active from focus_history only? We don't need to mutate internals:
    // w_pending is leftmost and Pending; w_active is Active.
    // Even if focus_history has no tiled windows (simulate by using a fresh state where w_active
    // was activated before focus_history? Actually on_window_pending with focus=false still inserts into
    // focus_history on WindowActivated). Either way, derived_monocle_window must pick w_active, never w_pending!
    assert_ne!(w_pending, w_active);
    assert_eq!(state.derived_monocle_window(ws_id), Some(w_active));
    state.check_invariants().unwrap();
}

#[test]
fn set_split_dividers_applies_both_atomically_and_rejects_partial_error() {
    let (mut state, mid) = setup_single_monitor();
    let ws_id = state.monitors[mid].active_workspace;

    // Build H([w1, V([w2, w3])]):
    let _w1 = map_active_window(&mut state, "w1");
    let _w2 = map_active_window(&mut state, "w2");
    state
        .apply_action(CoreAction::OpenReceptacle {
            direction: Direction::South,
        })
        .unwrap();
    let _w3 = map_active_window(&mut state, "w3");

    let root = state.workspaces[ws_id].root.unwrap();
    let v_split = match &state.nodes[root].kind {
        NodeKind::Split { children, .. } => children[1].node,
        _ => panic!("expected root Split"),
    };

    // Snapshot weights before an invalid combined update (valid primary, invalid secondary index).
    let root_weights_before = match &state.nodes[root].kind {
        NodeKind::Split { children, .. } => children.iter().map(|c| c.weight).collect::<Vec<_>>(),
        _ => unreachable!(),
    };
    let gen_before_err = state.layout_generation();

    let err = state.apply_action(CoreAction::SetSplitDividers {
        primary: SplitDividerUpdate {
            split_id: root,
            divider_index: 0,
            ratio: 0.25,
        },
        secondary: Some(SplitDividerUpdate {
            split_id: v_split,
            divider_index: 99,
            ratio: 0.75,
        }),
    });
    assert_eq!(err, Err(CoreError::InvalidDividerIndex(v_split, 99)));
    assert_eq!(state.layout_generation(), gen_before_err);
    let root_weights_after_err = match &state.nodes[root].kind {
        NodeKind::Split { children, .. } => children.iter().map(|c| c.weight).collect::<Vec<_>>(),
        _ => unreachable!(),
    };
    assert_eq!(
        root_weights_before, root_weights_after_err,
        "primary split must remain untouched when secondary validation fails"
    );

    // Valid combined update applies both and emits configures & redraw once for the workspace.
    let outcome = state
        .apply_action(CoreAction::SetSplitDividers {
            primary: SplitDividerUpdate {
                split_id: root,
                divider_index: 0,
                ratio: 0.25,
            },
            secondary: Some(SplitDividerUpdate {
                split_id: v_split,
                divider_index: 0,
                ratio: 0.75,
            }),
        })
        .unwrap();
    assert!(outcome.changed);
    assert_eq!(state.layout_generation(), gen_before_err + 1);
    let redraw_count = outcome
        .effects
        .iter()
        .filter(|e| matches!(e, Effect::RequestRedraw { monitor_id } if *monitor_id == mid))
        .count();
    assert_eq!(
        redraw_count, 1,
        "combined resize must emit exactly one RequestRedraw"
    );
    let configure_count = outcome
        .effects
        .iter()
        .filter(|e| matches!(e, Effect::ConfigureWindow { .. }))
        .count();
    assert_eq!(
        configure_count, 3,
        "combined resize must configure each window once"
    );
    state.check_invariants().unwrap();
}

#[test]
fn layout_generation_is_monotonic_across_all_layout_affecting_transitions() {
    let mut state = State::new(CoreConfig::default());
    assert_eq!(state.layout_generation(), 0);

    let (mid, _) = state.on_monitor_added(
        "DP-1".to_string(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );
    let g1 = state.layout_generation();
    assert!(g1 > 0);

    let (w1, _) = state.on_window_pending(WindowMeta::default());
    let g2 = state.layout_generation();
    assert!(g2 > g1);

    state.apply_event(CoreEvent::WindowActivated { window_id: w1 });
    let g3 = state.layout_generation();
    assert!(g3 > g2);

    // No-op action (clear-mark when no mark is active) does not bump generation.
    let outcome = state.apply_action(CoreAction::ClearMark).unwrap();
    assert!(outcome.effects.is_empty());
    assert!(!outcome.changed);
    assert_eq!(state.layout_generation(), g3);

    // ConfigUpdated always bumps generation even with 0 effects or unchanged gaps.
    state.apply_event(CoreEvent::ConfigUpdated {
        config: CoreConfig {
            inner_gap: 12,
            ..Default::default()
        },
        static_rules: Vec::new(),
    });
    let g4 = state.layout_generation();
    assert!(g4 > g3);

    // restore_layout bumps generation on Ok.
    let tpl = state.export_layout(None).unwrap();
    let _plan = state.restore_layout(&tpl, Some("restored"), false).unwrap();
    let g5 = state.layout_generation();
    assert!(g5 > g4);

    // Verify monitor layout matches fresh compute_layout.
    assert!(compute_layout(&state, mid).is_some());
    state.check_invariants().unwrap();
}

#[test]
fn ring_toggle_rotate_eject_fullscreen_exit_and_adhoc_ws_pruning() {
    let mut state = State::new(CoreConfig::default());
    let (mid, _) = state.on_monitor_added(
        "DP-1".to_string(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1040),
    );

    // Create two windows on ad-hoc workspace "ring-src".
    state
        .apply(CoreAction::FocusWorkspace {
            name: "ring-src".to_string(),
        })
        .unwrap();
    let w1 = map_active_window(&mut state, "term-1");
    let w2 = map_active_window(&mut state, "term-2");

    // Fullscreen w2, then add it to the Ring -> exits fullscreen and hides in the Ring (default ring_show_on_add = false).
    state
        .apply(CoreAction::ToggleFullscreen { target: None })
        .unwrap();
    let src_ws = state.workspace_by_name("ring-src").unwrap();
    assert_eq!(state.workspaces[src_ws].fullscreen, Some(w2));

    let eff = state
        .apply(CoreAction::RingToggleWindow { target: None })
        .unwrap();
    assert_eq!(state.workspaces[src_ws].fullscreen, None);
    assert_eq!(state.windows[w2].workspace, None);
    assert!(state.windows[w2].floating);
    assert_eq!(state.ring, vec![w2]);
    assert_eq!(state.ring_index, 0);
    assert_eq!(state.ring_monitor, None);
    assert!(!state.ring_focused);
    assert!(eff.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            id,
            fullscreen: false,
            activated: false,
            ..
        } if *id == w2
    )));
    assert_eq!(state.derived_focused_window(), Some(w1));

    // Add w1 into the Ring as well -> inserted after ring_index (0) -> [w2, w1], ring_index = 1.
    state
        .apply(CoreAction::RingToggleWindow { target: None })
        .unwrap();
    assert_eq!(state.ring, vec![w2, w1]);
    assert_eq!(state.ring_index, 1);
    assert_eq!(state.windows[w1].workspace, None);
    assert_eq!(state.derived_focused_window(), None);

    // Switch away to workspace "1" -> empty ad-hoc workspace "ring-src" is pruned cleanly
    // while both windows remain in the Ring with workspace == None (no dangling WorkspaceId!).
    state
        .apply(CoreAction::FocusWorkspace {
            name: "1".to_string(),
        })
        .unwrap();
    assert!(state.workspace_by_name("ring-src").is_none());
    assert_eq!(state.ring, vec![w2, w1]);
    state.check_invariants().unwrap();

    // RingToggle shows active Ring window (w1 at index 1) on monitor `mid` as centered floating and focused.
    state.apply(CoreAction::RingToggle).unwrap();
    assert_eq!(state.ring_monitor, Some(mid));
    assert!(state.ring_focused);
    assert_eq!(state.active_ring_window(), Some(w1));
    assert_eq!(state.derived_focused_window(), Some(w1));
    assert_eq!(state.windows[w1].workspace, None);
    let r = state.windows[w1].floating_rect;
    assert!(r.x >= 0 && r.y >= 0 && r.x + r.width <= 1920 && r.y + r.height <= 1040);

    // Orthogonal to workspaces: switching to workspace "2" keeps the Ring visible and focused!
    state
        .apply(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    assert_eq!(state.ring_monitor, Some(mid));
    assert!(state.ring_focused);
    assert_eq!(state.derived_focused_window(), Some(w1));

    // RingNext wraps forward from index 1 -> index 0 (w2), keeping Ring visible and focused.
    state.apply(CoreAction::RingNext).unwrap();
    assert_eq!(state.ring_index, 0);
    assert_eq!(state.active_ring_window(), Some(w2));
    assert_eq!(state.derived_focused_window(), Some(w2));

    // RingPrev wraps backward from index 0 -> index 1 (w1).
    state.apply(CoreAction::RingPrev).unwrap();
    assert_eq!(state.ring_index, 1);
    assert_eq!(state.active_ring_window(), Some(w1));
    assert_eq!(state.derived_focused_window(), Some(w1));

    // RingToggle on the same monitor hides the Ring without losing its members or index.
    state.apply(CoreAction::RingToggle).unwrap();
    assert_eq!(state.ring_monitor, None);
    assert!(!state.ring_focused);
    assert_eq!(state.ring, vec![w2, w1]);
    assert_eq!(state.ring_index, 1);

    // RingNext while hidden rotates (1 -> 0 = w2) AND auto-shows the Ring!
    state.apply(CoreAction::RingNext).unwrap();
    assert_eq!(state.ring_monitor, Some(mid));
    assert!(state.ring_focused);
    assert_eq!(state.active_ring_window(), Some(w2));
    assert_eq!(state.derived_focused_window(), Some(w2));

    // RingToggleWindow while w2 is focused ejects w2 back into the active workspace ("2") as tiled.
    let ws2 = state.workspace_by_name("2").unwrap();
    state
        .apply(CoreAction::RingToggleWindow { target: None })
        .unwrap();
    assert_eq!(state.windows[w2].workspace, Some(ws2));
    assert!(!state.windows[w2].floating);
    assert_eq!(state.ring, vec![w1]);
    assert_eq!(state.derived_focused_window(), Some(w2));

    // Unmapping a Ring window while hidden cleans it up without corrupting focus.
    state.apply(CoreAction::RingToggle).unwrap();
    assert_eq!(state.ring_monitor, None);
    state.apply_event(CoreEvent::WindowUnmapped { window_id: w1 });
    assert!(!state.windows.contains_key(w1));
    assert!(state.ring.is_empty());
    assert_eq!(state.derived_focused_window(), Some(w2));
    state.check_invariants().unwrap();
}

#[test]
fn ring_window_rule_show_on_add_and_multi_monitor_summon() {
    let mut state = State::new(CoreConfig::default());
    let (m1, _) = state.on_monitor_added(
        "DP-1".to_string(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );
    let (m2, _) = state.on_monitor_added(
        "DP-2".to_string(),
        Rect::new(1920, 0, 1920, 1080),
        Rect::new(1920, 0, 1920, 1080),
    );
    let main_win = map_active_window(&mut state, "editor");

    // Static window rule `ring #true` starts hidden in the Ring (default ring_show_on_add = false).
    state.apply_event(CoreEvent::ConfigUpdated {
        config: CoreConfig::default(),
        static_rules: vec![WindowRule {
            matcher: RuleMatcher {
                app_id: Some("^dropdown-term$".to_string()),
                ..Default::default()
            },
            action: RuleAction {
                ring: Some(true),
                ..Default::default()
            },
            one_shot: false,
        }],
    });

    let (ring_win, pending_eff) = state.on_window_pending(WindowMeta {
        app_id: Some("dropdown-term".to_string()),
        ..Default::default()
    });
    assert_eq!(state.windows[ring_win].workspace, None);
    assert!(state.is_in_ring(ring_win));
    assert_eq!(state.ring_monitor, None);
    assert!(pending_eff.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            id,
            tiled: false,
            activated: false,
            ..
        } if *id == ring_win
    )));

    // First buffer commit activates the window while keeping it hidden in the Ring.
    state.apply_event(CoreEvent::WindowActivated {
        window_id: ring_win,
    });
    assert!(state.windows[ring_win].is_active());
    assert_eq!(state.windows[ring_win].workspace, None);
    assert_eq!(state.derived_focused_window(), Some(main_win));

    // Toggle Ring on m1 -> visible and focused on m1.
    state.apply(CoreAction::RingToggle).unwrap();
    assert_eq!(state.ring_monitor, Some(m1));
    assert!(state.ring_focused);
    assert_eq!(state.derived_focused_window(), Some(ring_win));

    // Focus m2 and press RingToggle -> emits deactivate configure for Ring on m1, then summons Ring to m2!
    let focus_m2_eff = state
        .apply(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("DP-2".into()),
        })
        .unwrap();
    assert_eq!(state.focused_monitor, Some(m2));
    assert_eq!(state.ring_monitor, Some(m1));
    assert!(!state.ring_focused);
    assert!(focus_m2_eff.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            id,
            activated: false,
            ..
        } if *id == ring_win
    )));

    // Fullscreen main_win on m1, focus m1, and toggle Ring -> renders above fullscreen without clearing ws.fullscreen.
    state
        .apply(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("DP-1".into()),
        })
        .unwrap();
    let ws1 = state.monitors[m1].active_workspace;
    // Focus main_win and fullscreen it.
    state
        .apply(CoreAction::ToggleFullscreen {
            target: Some(NodeSelector::Window(main_win)),
        })
        .unwrap();
    assert_eq!(state.workspaces[ws1].fullscreen, Some(main_win));
    // Hide Ring then re-show Ring over fullscreen main_win -> ws.fullscreen stays Some(main_win).
    state.apply(CoreAction::RingToggle).unwrap();
    assert_eq!(state.ring_monitor, None);
    state.apply(CoreAction::RingToggle).unwrap();
    assert_eq!(state.ring_monitor, Some(m1));
    assert!(state.ring_focused);
    assert_eq!(state.workspaces[ws1].fullscreen, Some(main_win));
    assert_eq!(state.derived_focused_window(), Some(ring_win));
    let layout_fs = compute_layout(&state, m1).unwrap();
    assert!(
        layout_fs
            .floating
            .iter()
            .any(|fl| fl.window_id == ring_win && fl.above_fullscreen)
    );

    // Focus m2 and summon Ring onto m2.
    state
        .apply(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("DP-2".into()),
        })
        .unwrap();
    state.apply(CoreAction::RingToggle).unwrap();
    assert_eq!(state.ring_monitor, Some(m2));
    assert!(state.ring_focused);
    assert_eq!(state.derived_focused_window(), Some(ring_win));

    // Hide the Ring, enable `ring_show_on_add = true`, and add a tiled window -> auto-shows & focuses it.
    state.apply(CoreAction::RingToggle).unwrap();
    assert_eq!(state.ring_monitor, None);

    let mut cfg = state.config.clone();
    cfg.ring_show_on_add = true;
    state.apply_event(CoreEvent::ConfigUpdated {
        config: cfg,
        static_rules: vec![],
    });
    let extra = map_active_window(&mut state, "extra");
    state
        .apply(CoreAction::RingToggleWindow {
            target: Some(NodeSelector::Window(extra)),
        })
        .unwrap();
    assert_eq!(state.ring_monitor, Some(m2));
    assert!(state.ring_focused);
    assert_eq!(state.active_ring_window(), Some(extra));
    assert_eq!(state.derived_focused_window(), Some(extra));
    state.check_invariants().unwrap();
}

#[test]
fn urgency_hints_ignore_focused_window_and_autoclear_on_focus_and_workspace_switch() {
    let mut state = State::new(CoreConfig::default());
    let (mid, _) = state.on_monitor_added(
        "DP-1".to_string(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );
    let ws1 = state.workspace_by_name("1").unwrap();
    let w1 = map_active_window(&mut state, "app-1");
    let w2 = map_active_window(&mut state, "app-2");
    assert_eq!(state.derived_focused_window(), Some(w2));

    // Marking the currently focused window urgent is a strict no-op.
    let eff = state.apply_event(CoreEvent::WindowUrgencyChanged {
        window_id: w2,
        urgent: true,
    });
    assert!(eff.is_empty());
    assert!(!state.windows[w2].urgent);
    assert!(!state.workspace_has_urgent(ws1));

    // Marking unfocused window w1 urgent sets urgent, updates workspace_has_urgent, and emits events.
    let eff = state.apply_event(CoreEvent::WindowUrgencyChanged {
        window_id: w1,
        urgent: true,
    });
    assert!(state.windows[w1].urgent);
    assert!(state.workspace_has_urgent(ws1));
    assert!(
        eff.contains(&Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
            window_id: w1
        }))
    );
    assert!(
        eff.contains(&Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
            workspace_id: ws1
        }))
    );
    assert!(eff.contains(&Effect::RequestRedraw { monitor_id: mid }));

    // Focusing w1 via PointerFocusWindow auto-clears urgency and emits WindowChanged + WorkspaceChanged + RequestRedraw.
    let eff = state.apply_event(CoreEvent::PointerFocusWindow { window_id: w1 });
    assert_eq!(state.derived_focused_window(), Some(w1));
    assert!(!state.windows[w1].urgent);
    assert!(!state.workspace_has_urgent(ws1));
    assert!(
        eff.contains(&Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
            window_id: w1
        }))
    );
    assert!(
        eff.contains(&Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
            workspace_id: ws1
        }))
    );
    assert!(eff.contains(&Effect::RequestRedraw { monitor_id: mid }));

    // Switch to workspace "2", mark w1 on unviewed ws1 urgent, then switch back to "1".
    state
        .apply(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    let _w3 = map_active_window(&mut state, "app-3");
    let eff = state.apply_event(CoreEvent::WindowUrgencyChanged {
        window_id: w1,
        urgent: true,
    });
    assert!(state.windows[w1].urgent);
    assert!(state.workspace_has_urgent(ws1));
    assert!(
        eff.contains(&Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
            workspace_id: ws1
        }))
    );

    // Switching back to "1" derives focus on w1 and auto-clears urgency.
    let eff = state
        .apply(CoreAction::FocusWorkspace {
            name: "1".to_string(),
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w1));
    assert!(!state.windows[w1].urgent);
    assert!(!state.workspace_has_urgent(ws1));
    assert!(
        eff.contains(&Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
            window_id: w1
        }))
    );
    state.check_invariants().unwrap();
}

#[test]
fn workspace_cycle_next_prev_wraps_swaps_and_clears_urgency() {
    let (mut state, _) = setup_single_monitor();

    // Single workspace: next/prev are clean no-ops.
    let eff = state.apply(CoreAction::FocusWorkspaceNext).unwrap();
    assert!(eff.is_empty());
    let eff = state.apply(CoreAction::FocusWorkspacePrev).unwrap();
    assert!(eff.is_empty());

    // Create workspaces "1", "2", "3" (all persistent numbered workspaces).
    let w1 = map_active_window(&mut state, "app-1");
    state
        .apply(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    let _w2 = map_active_window(&mut state, "app-2");
    state
        .apply(CoreAction::FocusWorkspace {
            name: "3".to_string(),
        })
        .unwrap();
    let _w3 = map_active_window(&mut state, "app-3");

    // Mark w1 urgent while on workspace "3".
    state.apply_event(CoreEvent::WindowUrgencyChanged {
        window_id: w1,
        urgent: true,
    });
    assert!(state.windows[w1].urgent);

    let active_ws_name = |s: &State| -> String {
        let mid = s.focused_monitor.unwrap();
        let ws = s.monitors[mid].active_workspace;
        s.workspaces[ws].name.clone()
    };
    assert_eq!(active_ws_name(&state), "3");

    // Next wraps "3" -> "1" and auto-clears urgency on w1.
    state.apply(CoreAction::FocusWorkspaceNext).unwrap();
    assert_eq!(active_ws_name(&state), "1");
    assert_eq!(state.derived_focused_window(), Some(w1));
    assert!(!state.windows[w1].urgent);
    state.check_invariants().unwrap();

    // Next: "1" -> "2".
    state.apply(CoreAction::FocusWorkspaceNext).unwrap();
    assert_eq!(active_ws_name(&state), "2");

    // Prev: "2" -> "1", then wrap "1" -> "3".
    state.apply(CoreAction::FocusWorkspacePrev).unwrap();
    assert_eq!(active_ws_name(&state), "1");
    state.apply(CoreAction::FocusWorkspacePrev).unwrap();
    assert_eq!(active_ws_name(&state), "3");
    state.check_invariants().unwrap();

    // Multi-monitor: cycling onto a workspace viewed by another monitor swaps viewports.
    let (m2, _) = state.on_monitor_added(
        "HDMI-A-1".to_string(),
        Rect::new(1920, 0, 1920, 1080),
        Rect::new(1920, 0, 1920, 1080),
    );
    let m2_ws_before = state.monitors[m2].active_workspace;
    let m1 = state.focused_monitor.unwrap();
    let m1_ws_before = state.monitors[m1].active_workspace;
    assert_ne!(m1_ws_before, m2_ws_before);

    // Cycle until m1 lands on m2_ws_before, verifying bijection holds at every step.
    for _ in 0..state.workspace_order.len() {
        state.apply(CoreAction::FocusWorkspaceNext).unwrap();
        state.check_invariants().unwrap();
    }
}

#[test]
fn set_split_dividers_rejects_usize_max_without_panicking() {
    let (mut state, mid) = setup_single_monitor();
    let ws_id = state.monitors[mid].active_workspace;
    let _w1 = map_active_window(&mut state, "w1");
    let _w2 = map_active_window(&mut state, "w2");
    let root = state.workspaces[ws_id].root.unwrap();

    let err = state.apply_action(CoreAction::SetSplitDividers {
        primary: SplitDividerUpdate {
            split_id: root,
            divider_index: usize::MAX,
            ratio: 0.5,
        },
        secondary: None,
    });
    assert_eq!(err, Err(CoreError::InvalidDividerIndex(root, usize::MAX)));
    state.check_invariants().unwrap();
}

#[test]
fn pointer_focus_window_is_noop_when_already_focused() {
    let (mut state, _mid) = setup_single_monitor();
    let w1 = map_active_window(&mut state, "w1");
    let w2 = map_active_window(&mut state, "w2");
    assert_eq!(state.derived_focused_window(), Some(w2));

    // Repeated PointerFocusWindow on already-focused tiled window is a strict no-op.
    let gen_before = state.layout_generation();
    let eff = state.apply_event(CoreEvent::PointerFocusWindow { window_id: w2 });
    assert!(eff.is_empty(), "expected no effects on no-op pointer focus");
    assert_eq!(state.layout_generation(), gen_before);

    // Same for an already-focused top floating window.
    state
        .apply(CoreAction::ToggleFloating {
            target: Some(NodeSelector::Window(w1)),
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w1));
    let gen_float = state.layout_generation();
    let eff_float = state.apply_event(CoreEvent::PointerFocusWindow { window_id: w1 });
    assert!(
        eff_float.is_empty(),
        "expected no effects on no-op floating pointer focus"
    );
    assert_eq!(state.layout_generation(), gen_float);

    // However, if modal state (e.g. resize_edge) is active on the focused window,
    // PointerFocusWindow clears it and emits effects.
    state.apply(CoreAction::ResizeAutoEdge).unwrap();
    let ws_id = state.active_or_fallback_workspace();
    assert!(state.workspaces[ws_id].resize_edge.is_some());
    let eff_modal = state.apply_event(CoreEvent::PointerFocusWindow { window_id: w1 });
    assert!(!eff_modal.is_empty());
    assert_eq!(state.workspaces[ws_id].resize_edge, None);
    state.check_invariants().unwrap();
}

#[test]
fn close_explicit_window_selector_works_on_hidden_ring_window() {
    let (mut state, _mid) = setup_single_monitor();
    let _w1 = map_active_window(&mut state, "w1");
    let w2 = map_active_window(&mut state, "w2");

    state
        .apply(CoreAction::RingToggleWindow {
            target: Some(NodeSelector::Window(w2)),
        })
        .unwrap();
    assert_eq!(state.windows[w2].workspace, None);
    assert_eq!(state.ring, vec![w2]);

    let eff = state
        .apply(CoreAction::Close {
            target: Some(NodeSelector::Window(w2)),
        })
        .unwrap();
    assert!(
        eff.contains(&Effect::CloseWindow { id: w2 }),
        "explicit Close must emit CloseWindow for hidden Ring window"
    );
    state.check_invariants().unwrap();
}

#[test]
fn workspace_switch_effects_scoped_to_affected_monitors() {
    let mut state = State::new(CoreConfig::default());
    let (m1, _) = state.on_monitor_added(
        "DP-1".to_string(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );
    let (m2, _) = state.on_monitor_added(
        "DP-2".to_string(),
        Rect::new(1920, 0, 1920, 1080),
        Rect::new(1920, 0, 1920, 1080),
    );
    let (m3, _) = state.on_monitor_added(
        "DP-3".to_string(),
        Rect::new(3840, 0, 1920, 1080),
        Rect::new(3840, 0, 1920, 1080),
    );
    assert_eq!(state.focused_monitor, Some(m1));

    // Switch m1 to an unviewed workspace "9": only m1 should be redrawn.
    let eff = state
        .apply(CoreAction::FocusWorkspace {
            name: "9".to_string(),
        })
        .unwrap();
    assert!(eff.contains(&Effect::RequestRedraw { monitor_id: m1 }));
    assert!(!eff.contains(&Effect::RequestRedraw { monitor_id: m2 }));
    assert!(!eff.contains(&Effect::RequestRedraw { monitor_id: m3 }));

    // Switch m1 to m2's active workspace (swap m1 <-> m2): m1 and m2 redrawn, m3 untouched.
    let m2_ws_name = state.workspaces[state.monitors[m2].active_workspace]
        .name
        .clone();
    let eff_swap = state
        .apply(CoreAction::FocusWorkspace { name: m2_ws_name })
        .unwrap();
    assert!(eff_swap.contains(&Effect::RequestRedraw { monitor_id: m1 }));
    assert!(eff_swap.contains(&Effect::RequestRedraw { monitor_id: m2 }));
    assert!(!eff_swap.contains(&Effect::RequestRedraw { monitor_id: m3 }));
    state.check_invariants().unwrap();
}

#[test]
fn directional_navigation_prefers_perpendicular_overlap_at_4k_plus() {
    let mut state = State::new(CoreConfig::default());
    state.on_monitor_added(
        "DP-1".to_string(),
        Rect::new(0, 0, 3840, 2160),
        Rect::new(0, 0, 3840, 2160),
    );

    // Three floating windows on a 4K display:
    // - src at x=0..400, y=0..400
    // - non_overlap slightly east (x=450..850) but far south (y=1200..1600, no Y overlap)
    // - overlap far east (x=2500..2900, primary_gap=2100 > 1000) sharing Y span (y=0..400)
    // With the old scalar penalty (100_000 vs primary_gap * 100), primary_gap=2100 scored
    // 210_000 > 100_000 and wrongly preferred non_overlap. Lexicographic tuple must pick overlap.
    let src = map_active_window(&mut state, "src");
    let non_overlap = map_active_window(&mut state, "non-overlap");
    let overlap = map_active_window(&mut state, "overlap");
    for (wid, rect) in [
        (src, Rect::new(0, 0, 400, 400)),
        (non_overlap, Rect::new(450, 1200, 400, 400)),
        (overlap, Rect::new(2500, 0, 400, 400)),
    ] {
        state
            .apply(CoreAction::ToggleFloating {
                target: Some(NodeSelector::Window(wid)),
            })
            .unwrap();
        state
            .apply(CoreAction::SetFloatingRect {
                window_id: wid,
                rect,
            })
            .unwrap();
    }

    state.apply_event(CoreEvent::PointerFocusWindow { window_id: src });
    assert_eq!(state.derived_focused_window(), Some(src));

    state
        .apply(CoreAction::Focus {
            direction: FocusDirection::East,
        })
        .unwrap();
    assert_eq!(
        state.derived_focused_window(),
        Some(overlap),
        "perpendicular-overlapping window must strictly outrank non-overlapping window at 4K+"
    );
    state.check_invariants().unwrap();
}

#[test]
fn count_window_leaves_matches_collect_window_leaves() {
    let (mut state, mid) = setup_single_monitor();
    let ws_id = state.monitors[mid].active_workspace;
    let _w1 = map_active_window(&mut state, "w1");
    let _w2 = map_active_window(&mut state, "w2");
    state.apply(CoreAction::InsertReceptacle).unwrap();
    let _w3 = map_active_window(&mut state, "w3");
    state
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::South,
        })
        .unwrap();

    let root = state.workspaces[ws_id].root.unwrap();
    let collected = leaf_core::tree::collect_window_leaves(&state.nodes, root);
    let counted = leaf_core::tree::count_window_leaves(&state.nodes, root);
    assert_eq!(counted, 3);
    assert_eq!(counted, collected.len());
}

#[test]
fn pending_preferred_workspace_precedence_and_explicit_workspace_rule() {
    let (mut state, mid) = setup_single_monitor();
    let ws1 = state.monitors[mid].active_workspace;
    // Keep ws1 alive when switching away by placing a window on it.
    let w_ws1 = map_active_window(&mut state, "ws1-anchor");

    // Configure rules: explicit workspace rule for "chat" -> "3", ring rule for "dropdown".
    state.apply_event(CoreEvent::ConfigUpdated {
        config: CoreConfig::default(),
        static_rules: vec![
            WindowRule {
                matcher: RuleMatcher {
                    app_id: Some("^chat$".to_string()),
                    ..Default::default()
                },
                action: RuleAction {
                    workspace: Some("3".to_string()),
                    ..Default::default()
                },
                one_shot: false,
            },
            WindowRule {
                matcher: RuleMatcher {
                    app_id: Some("^dropdown$".to_string()),
                    ..Default::default()
                },
                action: RuleAction {
                    ring: Some(true),
                    ..Default::default()
                },
                one_shot: false,
            },
        ],
    });

    // Switch to workspace "2" with an active window focused.
    state
        .apply(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    let ws2 = state.monitors[mid].active_workspace;
    assert_ne!(ws1, ws2);
    let w_ws2 = map_active_window(&mut state, "ws2-focused");
    assert_eq!(state.derived_focused_window(), Some(w_ws2));

    // 1. Plain window with preferred_workspace = Some(ws1) lands on ws1 without stealing focus
    //    from ws2, and has explicit_workspace_rule == false.
    let (w_hinted, _) = state.on_window_pending_in_workspace(
        WindowMeta {
            app_id: Some("slow-app".to_string()),
            ..Default::default()
        },
        Some(ws1),
    );
    assert_eq!(state.windows[w_hinted].workspace, Some(ws1));
    assert!(!state.windows[w_hinted].explicit_workspace_rule);
    assert!(!state.is_in_ring(w_hinted));
    state.apply_event(CoreEvent::WindowActivated {
        window_id: w_hinted,
    });
    assert_eq!(state.monitors[mid].active_workspace, ws2);
    assert_eq!(state.derived_focused_window(), Some(w_ws2));

    // 2. Explicit window-rule `workspace` overrides preferred_workspace and sets
    //    explicit_workspace_rule == true.
    let (w_rule_ws, _) = state.on_window_pending_in_workspace(
        WindowMeta {
            app_id: Some("chat".to_string()),
            ..Default::default()
        },
        Some(ws1),
    );
    let ws3 = state.workspace_by_name("3").unwrap();
    assert_eq!(state.windows[w_rule_ws].workspace, Some(ws3));
    assert!(state.windows[w_rule_ws].explicit_workspace_rule);
    assert!(!state.is_in_ring(w_rule_ws));

    // 3. Explicit window-rule `ring #true` overrides preferred_workspace.
    let (w_rule_sp, _) = state.on_window_pending_in_workspace(
        WindowMeta {
            app_id: Some("dropdown".to_string()),
            ..Default::default()
        },
        Some(ws1),
    );
    assert_eq!(state.windows[w_rule_sp].workspace, None);
    assert!(!state.windows[w_rule_sp].explicit_workspace_rule);
    assert!(state.is_in_ring(w_rule_sp));

    // 4. Stale/removed preferred_workspace safely falls back to active_or_fallback_workspace().
    state
        .apply(CoreAction::FocusWorkspace {
            name: "ephemeral".to_string(),
        })
        .unwrap();
    let stale_ws = state.monitors[mid].active_workspace;
    // Switch back to ws2 -> empty non-persistent "ephemeral" workspace is GC'd.
    state
        .apply(CoreAction::FocusWorkspace {
            name: "2".to_string(),
        })
        .unwrap();
    assert!(!state.workspaces.contains_key(stale_ws));

    let (w_fallback, _) = state.on_window_pending_in_workspace(
        WindowMeta {
            app_id: Some("fallback-app".to_string()),
            ..Default::default()
        },
        Some(stale_ws),
    );
    assert_eq!(state.windows[w_fallback].workspace, Some(ws2));
    assert!(!state.windows[w_fallback].explicit_workspace_rule);

    // Ensure anchor window on ws1 is still intact and all invariants hold.
    assert_eq!(state.windows[w_ws1].workspace, Some(ws1));
    state.check_invariants().unwrap();
}

#[test]
fn focus_urgent_picks_most_recent_active_ignores_pending_surfaces_ring_and_clears() {
    let mut state = State::new(CoreConfig::default());
    let (m1, _) = state.on_monitor_added(
        "DP-1".into(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );
    let (m2, _) = state.on_monitor_added(
        "DP-2".into(),
        Rect::new(1920, 0, 1920, 1080),
        Rect::new(1920, 0, 1920, 1080),
    );
    assert_eq!(state.focused_monitor, Some(m1));

    // Clean no-op when no window is urgent.
    let noop_eff = state.apply(CoreAction::FocusUrgent).unwrap();
    assert!(noop_eff.is_empty());

    // Map w1 on ws1 (m1), w2 on ws2 (m2), w3 on unviewed ws3, w_ring in Ring, and w_pending (Pending).
    let w1 = map_active_window(&mut state, "w1");
    state
        .apply(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("DP-2".into()),
        })
        .unwrap();
    let w2 = map_active_window(&mut state, "w2");
    state
        .apply(CoreAction::FocusWorkspace { name: "3".into() })
        .unwrap();
    let w3 = map_active_window(&mut state, "w3");
    // Switch m2 back to ws2 so ws3 is unviewed.
    state
        .apply(CoreAction::FocusWorkspace { name: "2".into() })
        .unwrap();

    // Ring window.
    let w_ring = map_active_window(&mut state, "w_ring");
    state
        .apply(CoreAction::RingToggleWindow {
            target: Some(NodeSelector::Window(w_ring)),
        })
        .unwrap();
    assert!(state.is_in_ring(w_ring));

    // Focus back on m1/w1.
    state
        .apply(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("DP-1".into()),
        })
        .unwrap();
    assert_eq!(state.derived_focused_window(), Some(w1));

    // Create a Pending window on ws1 and mark it urgent -> must be ignored by FocusUrgent.
    let (w_pending, _) = state.on_window_pending(WindowMeta {
        app_id: Some("pending".into()),
        ..Default::default()
    });
    state.apply_event(CoreEvent::WindowUrgencyChanged {
        window_id: w_pending,
        urgent: true,
    });
    assert!(state.windows[w_pending].urgent);
    let pending_only_eff = state.apply(CoreAction::FocusUrgent).unwrap();
    assert!(
        pending_only_eff.is_empty(),
        "Pending urgent windows must be ignored"
    );
    assert_eq!(state.derived_focused_window(), Some(w1));

    // Mark w2 urgent (seq 2), then w3 urgent (seq 3), then w_ring urgent (seq 4).
    for wid in [w2, w3, w_ring] {
        state.apply_event(CoreEvent::WindowUrgencyChanged {
            window_id: wid,
            urgent: true,
        });
    }
    assert!(state.windows[w2].urgent_seq < state.windows[w3].urgent_seq);
    assert!(state.windows[w3].urgent_seq < state.windows[w_ring].urgent_seq);

    // 1st FocusUrgent: picks w_ring (highest urgent_seq), reveals it in the Ring on m1 and clears urgency.
    state.apply(CoreAction::FocusUrgent).unwrap();
    assert_eq!(state.derived_focused_window(), Some(w_ring));
    assert!(state.is_in_ring(w_ring));
    assert_eq!(state.ring_monitor, Some(m1));
    assert!(state.ring_focused);
    assert!(!state.windows[w_ring].urgent);
    assert_eq!(state.windows[w_ring].urgent_seq, None);

    // 2nd FocusUrgent: picks w3 (unviewed ws3), brings ws3 onto focused monitor (m1), clears urgency.
    state.apply(CoreAction::FocusUrgent).unwrap();
    assert_eq!(state.focused_monitor, Some(m1));
    assert_eq!(state.derived_focused_window(), Some(w3));
    assert!(!state.windows[w3].urgent);
    assert_eq!(state.windows[w3].urgent_seq, None);

    // 3rd FocusUrgent: picks w2 (displayed on m2), focuses m2 and w2, clears urgency.
    state.apply(CoreAction::FocusUrgent).unwrap();
    assert_eq!(state.focused_monitor, Some(m2));
    assert_eq!(state.derived_focused_window(), Some(w2));
    assert!(!state.windows[w2].urgent);
    assert_eq!(state.windows[w2].urgent_seq, None);

    // 4th FocusUrgent: only w_pending remains urgent -> clean no-op.
    assert!(state.apply(CoreAction::FocusUrgent).unwrap().is_empty());
    state.check_invariants().unwrap();
}

#[test]
fn move_workspace_to_output_swaps_bijection_follows_workspace_and_noops_on_same_or_missing() {
    let mut state = State::new(CoreConfig::default());
    let (m1, _) = state.on_monitor_added(
        "DP-1".into(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );
    let (m2, _) = state.on_monitor_added(
        "HDMI-A-1".into(),
        Rect::new(1920, 0, 1920, 1080),
        Rect::new(1920, 0, 1920, 1080),
    );
    let ws1 = state.monitors[m1].active_workspace;
    let ws2 = state.monitors[m2].active_workspace;
    assert_ne!(ws1, ws2);
    assert_eq!(state.focused_monitor, Some(m1));

    // Same monitor -> no-op.
    assert!(
        state
            .apply(CoreAction::MoveWorkspaceToOutput {
                target: MonitorTarget::Name("DP-1".into()),
            })
            .unwrap()
            .is_empty()
    );
    // Missing monitor -> no-op.
    assert!(
        state
            .apply(CoreAction::MoveWorkspaceToOutput {
                target: MonitorTarget::Name("NONEXISTENT".into()),
            })
            .unwrap()
            .is_empty()
    );

    // Move ws1 from DP-1 to east (HDMI-A-1): swaps ws1 <-> ws2 and follows ws1 onto m2.
    let eff = state
        .apply(CoreAction::MoveWorkspaceToOutput {
            target: MonitorTarget::Direction(Direction::East),
        })
        .unwrap();
    assert!(!eff.is_empty());
    assert_eq!(state.monitors[m2].active_workspace, ws1);
    assert_eq!(state.monitors[m1].active_workspace, ws2);
    assert_eq!(state.focused_monitor, Some(m2));
    state.check_invariants().unwrap();
}

#[test]
fn floating_size_hints_clamp_resize_and_push_edge_with_border_and_return_false_at_bounds() {
    let mut state = State::new(CoreConfig {
        border_width: 4,
        ..Default::default()
    });
    let (mid, _) = state.on_monitor_added(
        "DP-1".into(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );

    let wid = map_active_window(&mut state, "float-hints");
    state
        .apply(CoreAction::ToggleFloating {
            target: Some(NodeSelector::Window(wid)),
        })
        .unwrap();
    // Set initial outer frame to 408x308 (content 400x300 with border_width = 4 => 2*4 = 8).
    state
        .apply(CoreAction::SetFloatingRect {
            window_id: wid,
            rect: Rect::new(100, 100, 408, 308),
        })
        .unwrap();

    // Client sets content min_size = 300x200, max_size = 500x400.
    // Expected outer frame bounds: min = 308x208, max = 508x408.
    state.apply_event(CoreEvent::WindowSizeHintsChanged {
        window_id: wid,
        min_size: Some(Size::new(300, 200)),
        max_size: Some(Size::new(500, 400)),
    });

    // Shrink East beyond min -> clamps to width 308 (content 300).
    let eff = state
        .apply(CoreAction::Resize {
            direction: Direction::East,
            delta_px: -500,
            target: Some(NodeSelector::Window(wid)),
        })
        .unwrap();
    assert!(!eff.is_empty());
    assert_eq!(
        state.windows[wid].floating_rect,
        Rect::new(100, 100, 308, 308)
    );
    let layout = compute_layout(&state, mid).unwrap();
    assert_eq!(layout.floating[0].content_rect.width, 300);

    // Further shrink at min bound -> returns false (empty effects).
    let at_min_eff = state
        .apply(CoreAction::Resize {
            direction: Direction::East,
            delta_px: -20,
            target: Some(NodeSelector::Window(wid)),
        })
        .unwrap();
    assert!(
        at_min_eff.is_empty(),
        "resize already clamped at min bound should emit no effects"
    );

    // Grow West beyond max -> clamps to width 508 and anchors right edge (100 + 308 = 408 => x = -100).
    let right_before = state.windows[wid].floating_rect.right();
    state
        .apply(CoreAction::Resize {
            direction: Direction::West,
            delta_px: 500,
            target: Some(NodeSelector::Window(wid)),
        })
        .unwrap();
    assert_eq!(state.windows[wid].floating_rect.width, 508);
    assert_eq!(state.windows[wid].floating_rect.right(), right_before);

    // Further grow West via ResizePushEdge at max bound -> no-op.
    state
        .apply(CoreAction::ResizeSelectEdge {
            direction: Direction::West,
        })
        .unwrap();
    let at_max_eff = state
        .apply(CoreAction::ResizePushEdge {
            direction: Direction::West,
            delta_px: 40,
        })
        .unwrap();
    assert!(at_max_eff.is_empty());

    // Grow North beyond max -> clamps to height 408 and anchors bottom edge.
    let bottom_before = state.windows[wid].floating_rect.bottom();
    state
        .apply(CoreAction::Resize {
            direction: Direction::North,
            delta_px: 500,
            target: Some(NodeSelector::Window(wid)),
        })
        .unwrap();
    assert_eq!(state.windows[wid].floating_rect.height, 408);
    assert_eq!(state.windows[wid].floating_rect.bottom(), bottom_before);

    // Tiled window with size hints remains strictly governed by exact-partition invariant.
    let t1 = map_active_window(&mut state, "tiled-hints");
    let t2 = map_active_window(&mut state, "tiled-peer");
    state.apply_event(CoreEvent::WindowSizeHintsChanged {
        window_id: t1,
        min_size: Some(Size::new(1500, 900)),
        max_size: Some(Size::new(1500, 900)),
    });
    let layout = compute_layout(&state, mid).unwrap();
    let sum_w: i32 = layout.leaves.iter().map(|l| l.raw_rect.width).sum();
    assert_eq!(sum_w, 1920);
    assert_ne!(t1, t2);
    state.check_invariants().unwrap();
}

#[test]
fn window_rule_border_and_inhibit_idle_apply_to_tiled_floating_and_monocle_layouts() {
    use leaf_core::{InhibitIdleRule, WindowBorder};

    let mut state = State::new(CoreConfig {
        border_width: 4,
        smart_borders: true,
        ..Default::default()
    });
    let (mid, _) = state.on_monitor_added(
        "DP-1".into(),
        Rect::new(0, 0, 1000, 800),
        Rect::new(0, 0, 1000, 800),
    );
    state.set_static_rules(vec![
        WindowRule {
            matcher: RuleMatcher {
                app_id: Some("^noborder$".into()),
                ..Default::default()
            },
            action: RuleAction {
                border: Some(WindowBorder::None),
                inhibit_idle: Some(InhibitIdleRule::Visible),
                ..Default::default()
            },
            one_shot: false,
        },
        WindowRule {
            matcher: RuleMatcher {
                app_id: Some("^thick$".into()),
                ..Default::default()
            },
            action: RuleAction {
                border: Some(WindowBorder::Pixel(10)),
                inhibit_idle: Some(InhibitIdleRule::Fullscreen),
                ..Default::default()
            },
            one_shot: false,
        },
        WindowRule {
            matcher: RuleMatcher {
                app_id: Some("^floatbox$".into()),
                ..Default::default()
            },
            action: RuleAction {
                floating: Some(true),
                floating_rect: Some(Rect::new(40, 50, 420, 320)),
                border: Some(WindowBorder::Pixel(6)),
                inhibit_idle: Some(InhibitIdleRule::Focus),
                ..Default::default()
            },
            one_shot: false,
        },
    ]);

    let w_thick = map_active_window(&mut state, "thick");
    // Even with smart_borders=true and single leaf, explicit border=Pixel(10) wins!
    let layout1 = compute_layout(&state, mid).unwrap();
    assert_eq!(layout1.leaves[0].border_width, 10);
    assert_eq!(layout1.leaves[0].content_rect, Rect::new(10, 10, 980, 780));
    assert_eq!(
        state.windows[w_thick].inhibit_idle,
        Some(InhibitIdleRule::Fullscreen)
    );

    // Monocle layout: MonocleLayout carries resolved border_width overriding smart_borders.
    state
        .apply(CoreAction::SetLayout {
            selection: LayoutSelection::Monocle,
        })
        .unwrap();
    let monocle_layout = compute_layout(&state, mid).unwrap();
    let monocle = monocle_layout.monocle_window.expect("monocle window");
    assert_eq!(monocle.window_id, w_thick);
    assert_eq!(monocle.border_width, 10);
    assert_eq!(monocle.content_rect, Rect::new(10, 10, 980, 780));

    // Add noborder window -> in monocle (focused on w_noborder), border_width is 0.
    let w_noborder = map_active_window(&mut state, "noborder");
    let monocle_layout2 = compute_layout(&state, mid).unwrap();
    let monocle2 = monocle_layout2.monocle_window.expect("monocle window 2");
    assert_eq!(monocle2.window_id, w_noborder);
    assert_eq!(monocle2.border_width, 0);
    assert_eq!(monocle2.content_rect, Rect::new(0, 0, 1000, 800));
    assert_eq!(
        state.windows[w_noborder].inhibit_idle,
        Some(InhibitIdleRule::Visible)
    );

    // Back to tiled: w_thick has border 10, w_noborder has border 0.
    state
        .apply(CoreAction::SetLayout {
            selection: LayoutSelection::Tiled,
        })
        .unwrap();
    let tiled = compute_layout(&state, mid).unwrap();
    let thick_leaf = tiled
        .leaves
        .iter()
        .find(|l| l.content == LeafContent::Window(w_thick))
        .unwrap();
    let noborder_leaf = tiled
        .leaves
        .iter()
        .find(|l| l.content == LeafContent::Window(w_noborder))
        .unwrap();
    assert_eq!(thick_leaf.border_width, 10);
    assert_eq!(noborder_leaf.border_width, 0);

    // Floating rule with floating_rect and border=Pixel(6).
    let w_float = map_active_window(&mut state, "floatbox");
    let with_float = compute_layout(&state, mid).unwrap();
    assert_eq!(with_float.floating.len(), 1);
    assert_eq!(with_float.floating[0].window_id, w_float);
    assert_eq!(
        with_float.floating[0].frame_rect,
        Rect::new(40, 50, 420, 320)
    );
    assert_eq!(with_float.floating[0].border_width, 6);
    assert_eq!(
        with_float.floating[0].content_rect,
        Rect::new(46, 56, 408, 308)
    );
    assert_eq!(
        state.windows[w_float].inhibit_idle,
        Some(InhibitIdleRule::Focus)
    );
    state.check_invariants().unwrap();
}

#[test]
fn explicit_action_outcome_changed_tracks_zero_effect_mutations_and_noops() {
    // 1. 0-monitor state mutations emit zero Effects yet accurately report changed == true.
    let mut headless = State::new(CoreConfig::default());
    let (w0, _) = headless.on_window_pending(WindowMeta {
        app_id: Some("term".into()),
        ..WindowMeta::default()
    });
    headless.apply_event(CoreEvent::WindowActivated { window_id: w0 });
    let (w0b, _) = headless.on_window_pending(WindowMeta {
        app_id: Some("term2".into()),
        ..WindowMeta::default()
    });
    headless.apply_event(CoreEvent::WindowActivated { window_id: w0b });

    // AddOneShotRule emits 0 effects and mutates state -> changed == true.
    let add_rule_out = headless
        .apply_action(CoreAction::AddOneShotRule {
            rule: WindowRule {
                matcher: RuleMatcher {
                    app_id: Some("^foo$".into()),
                    ..RuleMatcher::default()
                },
                action: RuleAction {
                    floating: Some(true),
                    ..RuleAction::default()
                },
                one_shot: true,
            },
        })
        .unwrap();
    assert!(add_rule_out.effects.is_empty());
    assert!(add_rule_out.changed);

    // ClearOneShotRules when non-empty -> 0 effects, changed == true.
    let clear_nonempty = headless
        .apply_action(CoreAction::ClearOneShotRules)
        .unwrap();
    assert!(clear_nonempty.effects.is_empty());
    assert!(clear_nonempty.changed);

    // ClearOneShotRules when already empty -> 0 effects, changed == false.
    let clear_empty = headless
        .apply_action(CoreAction::ClearOneShotRules)
        .unwrap();
    assert!(clear_empty.effects.is_empty());
    assert!(!clear_empty.changed);

    // 0-monitor ToggleMark / ClearMark / Visual / ResizeAutoEdge
    // all emit 0 effects (no monitor to redraw) yet report changed == true.
    let mark_on = headless.apply_action(CoreAction::ToggleMark).unwrap();
    assert!(mark_on.effects.is_empty());
    assert!(mark_on.changed);
    let mark_clear = headless.apply_action(CoreAction::ClearMark).unwrap();
    assert!(mark_clear.effects.is_empty());
    assert!(mark_clear.changed);
    assert!(
        !headless
            .apply_action(CoreAction::ClearMark)
            .unwrap()
            .changed
    );

    let vis_start = headless.apply_action(CoreAction::VisualStart).unwrap();
    assert!(vis_start.effects.is_empty());
    assert!(vis_start.changed);
    let vis_exit = headless.apply_action(CoreAction::VisualExit).unwrap();
    assert!(vis_exit.effects.is_empty());
    assert!(vis_exit.changed);

    let resize_auto = headless.apply_action(CoreAction::ResizeAutoEdge).unwrap();
    assert!(resize_auto.effects.is_empty());
    assert!(resize_auto.changed);
    let resize_exit = headless.apply_action(CoreAction::ResizeExit).unwrap();
    assert!(resize_exit.effects.is_empty());
    assert!(resize_exit.changed);

    // 2. Populated monitor: verify boundary no-ops report changed == false and real mutations true.
    let mut state = State::new(CoreConfig::default());
    let (_mid, _) = state.on_monitor_added(
        "DP-1".into(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );
    let w1 = map_active_window(&mut state, "a");
    let w2 = map_active_window(&mut state, "b");
    assert_eq!(state.derived_focused_window(), Some(w2));

    // Focus west moves from w2 -> w1 (changed == true), then west again at left edge (changed == false).
    let focus_ok = state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::West,
        })
        .unwrap();
    assert!(focus_ok.changed);
    assert_eq!(state.derived_focused_window(), Some(w1));

    let focus_edge = state
        .apply_action(CoreAction::Focus {
            direction: FocusDirection::West,
        })
        .unwrap();
    assert!(!focus_edge.changed);
    assert!(focus_edge.effects.is_empty());

    // FocusUrgent when no window is urgent -> changed == false.
    assert!(!state.apply_action(CoreAction::FocusUrgent).unwrap().changed);

    // MoveWorkspaceToOutput to current monitor -> changed == false.
    assert!(
        !state
            .apply_action(CoreAction::MoveWorkspaceToOutput {
                target: MonitorTarget::Name("DP-1".into()),
            })
            .unwrap()
            .changed
    );

    // SelectShrink on a leaf -> changed == false.
    assert!(
        !state
            .apply_action(CoreAction::SelectShrink)
            .unwrap()
            .changed
    );

    // RingToggle / RingPrev / RingNext when Ring is empty -> changed == false.
    assert!(!state.apply_action(CoreAction::RingToggle).unwrap().changed);
    assert!(!state.apply_action(CoreAction::RingPrev).unwrap().changed);
    assert!(!state.apply_action(CoreAction::RingNext).unwrap().changed);

    // Floating resize clamped at min_size bound -> changed == false.
    assert!(
        state
            .apply_action(CoreAction::ToggleFloating { target: None })
            .unwrap()
            .changed
    );
    state.apply_event(CoreEvent::WindowSizeHintsChanged {
        window_id: w1,
        min_size: Some(Size::new(300, 200)),
        max_size: Some(Size::new(300, 200)),
    });
    let border = state.config.border_width;
    let exact_frame = Rect::new(100, 100, 300 + 2 * border, 200 + 2 * border);
    assert!(
        state
            .apply_action(CoreAction::SetFloatingRect {
                window_id: w1,
                rect: exact_frame,
            })
            .unwrap()
            .changed
    );
    let clamped_resize = state
        .apply_action(CoreAction::Resize {
            direction: Direction::East,
            delta_px: 50,
            target: None,
        })
        .unwrap();
    assert!(!clamped_resize.changed);
    assert!(clamped_resize.effects.is_empty());
    state.check_invariants().unwrap();
}

#[test]
fn window_always_above_partitions_floating_layout_and_preserves_fullscreen_transients() {
    let mut state = State::default();
    let area = Rect::new(0, 0, 1920, 1080);
    let (mid, _) = state.on_monitor_added("DP-1".into(), area, area);

    let spawn_floating = |state: &mut State, transient_for: Option<leaf_core::WindowId>| {
        let (wid, _) = state.on_window_pending(WindowMeta {
            window_type: WindowType::Dialog,
            transient_for,
            ..Default::default()
        });
        state.apply_event(CoreEvent::WindowActivated { window_id: wid });
        wid
    };

    let f1 = spawn_floating(&mut state, None);
    let f2 = spawn_floating(&mut state, None);
    let f3 = spawn_floating(&mut state, None);

    let order = |s: &State| -> Vec<leaf_core::WindowId> {
        compute_layout(s, mid)
            .unwrap()
            .floating
            .into_iter()
            .map(|fl| fl.window_id)
            .collect()
    };
    assert_eq!(order(&state), vec![f1, f2, f3]);

    // Marking `f1` always_above moves it above regular floating windows `f2` and `f3`.
    let prev_gen = state.layout_generation();
    let effects = state.apply_event(CoreEvent::WindowAboveChanged {
        window_id: f1,
        above: true,
    });
    assert!(state.windows[f1].always_above);
    assert!(state.layout_generation() > prev_gen);
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::RequestRedraw { monitor_id } if *monitor_id == mid))
    );
    assert_eq!(order(&state), vec![f2, f3, f1]);

    // Redundant WindowAboveChanged(true) is a no-op.
    let gen_after = state.layout_generation();
    assert!(
        state
            .apply_event(CoreEvent::WindowAboveChanged {
                window_id: f1,
                above: true,
            })
            .is_empty()
    );
    assert_eq!(state.layout_generation(), gen_after);

    // Focusing regular `f2` raises it above `f3`, but still below `always_above` `f1`.
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: f2 });
    assert_eq!(order(&state), vec![f3, f2, f1]);

    // Fullscreen isolation: `always_above` does NOT set `above_fullscreen`; only a transient of
    // the fullscreen window gets `above_fullscreen = true`.
    let (tiled_fs, _) = state.on_window_pending(WindowMeta::default());
    state.apply_event(CoreEvent::WindowActivated {
        window_id: tiled_fs,
    });
    state
        .apply_action(CoreAction::ToggleFullscreen {
            target: Some(NodeSelector::Window(tiled_fs)),
        })
        .unwrap();
    let fs_transient = spawn_floating(&mut state, Some(tiled_fs));
    let layout = compute_layout(&state, mid).unwrap();
    assert_eq!(layout.fullscreen, Some((tiled_fs, area)));
    let f1_layout = layout
        .floating
        .iter()
        .find(|fl| fl.window_id == f1)
        .unwrap();
    let tr_layout = layout
        .floating
        .iter()
        .find(|fl| fl.window_id == fs_transient)
        .unwrap();
    assert!(!f1_layout.above_fullscreen);
    assert!(tr_layout.above_fullscreen);

    // Clearing always_above on `f1` returns it to the regular floating partition.
    state.apply_event(CoreEvent::WindowAboveChanged {
        window_id: f1,
        above: false,
    });
    assert!(!state.windows[f1].always_above);
    state.check_invariants().unwrap();
}

#[test]
fn floating_reorder_handles_all_modes_and_ignores_invalid_targets() {
    use leaf_core::FloatingReorder;

    let mut state = State::default();
    let area = Rect::new(0, 0, 1920, 1080);
    let (mid, _) = state.on_monitor_added("DP-1".into(), area, area);

    let spawn_floating = |state: &mut State| {
        let (wid, _) = state.on_window_pending(WindowMeta {
            window_type: WindowType::Dialog,
            ..Default::default()
        });
        state.apply_event(CoreEvent::WindowActivated { window_id: wid });
        wid
    };

    let (tiled, _) = state.on_window_pending(WindowMeta::default());
    state.apply_event(CoreEvent::WindowActivated { window_id: tiled });

    let f1 = spawn_floating(&mut state);
    let f2 = spawn_floating(&mut state);
    let f3 = spawn_floating(&mut state);

    let order = |s: &State| -> Vec<leaf_core::WindowId> {
        compute_layout(s, mid)
            .unwrap()
            .floating
            .into_iter()
            .map(|fl| fl.window_id)
            .collect()
    };
    assert_eq!(order(&state), vec![f1, f2, f3]);

    // Top / Bottom / Above / Below within regular floating stack.
    state.apply_event(CoreEvent::FloatingReorder {
        window_id: f1,
        reorder: FloatingReorder::Top,
    });
    assert_eq!(order(&state), vec![f2, f3, f1]);

    state.apply_event(CoreEvent::FloatingReorder {
        window_id: f1,
        reorder: FloatingReorder::Bottom,
    });
    assert_eq!(order(&state), vec![f1, f2, f3]);

    state.apply_event(CoreEvent::FloatingReorder {
        window_id: f1,
        reorder: FloatingReorder::Above(f2),
    });
    assert_eq!(order(&state), vec![f2, f1, f3]);

    state.apply_event(CoreEvent::FloatingReorder {
        window_id: f3,
        reorder: FloatingReorder::Below(f1),
    });
    assert_eq!(order(&state), vec![f2, f3, f1]);

    // Partitioning with always_above: regular window cannot rise above always_above window,
    // and always_above window cannot drop below regular windows.
    state.apply_event(CoreEvent::WindowAboveChanged {
        window_id: f1,
        above: true,
    });
    assert_eq!(order(&state), vec![f2, f3, f1]);

    state.apply_event(CoreEvent::FloatingReorder {
        window_id: f2,
        reorder: FloatingReorder::Above(f1),
    });
    assert_eq!(order(&state), vec![f3, f2, f1]);

    state.apply_event(CoreEvent::FloatingReorder {
        window_id: f1,
        reorder: FloatingReorder::Bottom,
    });
    assert_eq!(order(&state), vec![f3, f2, f1]);

    // Invalid targets are strict no-ops (no layout_generation bump, no effects):
    let gen_before = state.layout_generation();
    // 1. Self-target.
    assert!(
        state
            .apply_event(CoreEvent::FloatingReorder {
                window_id: f2,
                reorder: FloatingReorder::Above(f2),
            })
            .is_empty()
    );
    // 2. Tiled window.
    assert!(
        state
            .apply_event(CoreEvent::FloatingReorder {
                window_id: tiled,
                reorder: FloatingReorder::Top,
            })
            .is_empty()
    );
    // 3. Tiled sibling.
    assert!(
        state
            .apply_event(CoreEvent::FloatingReorder {
                window_id: f2,
                reorder: FloatingReorder::Below(tiled),
            })
            .is_empty()
    );
    assert_eq!(state.layout_generation(), gen_before);

    // 4. Cross-workspace sibling.
    state
        .apply_action(CoreAction::FocusWorkspace { name: "2".into() })
        .unwrap();
    let other_ws_float = spawn_floating(&mut state);
    state
        .apply_action(CoreAction::FocusWorkspace { name: "1".into() })
        .unwrap();
    let gen_before_cross = state.layout_generation();
    assert!(
        state
            .apply_event(CoreEvent::FloatingReorder {
                window_id: f2,
                reorder: FloatingReorder::Above(other_ws_float),
            })
            .is_empty()
    );
    assert_eq!(state.layout_generation(), gen_before_cross);
    assert_eq!(order(&state), vec![f3, f2, f1]);

    // 5. Fullscreen floating window cannot be reordered.
    state
        .apply_action(CoreAction::ToggleFullscreen {
            target: Some(NodeSelector::Window(f2)),
        })
        .unwrap();
    let gen_before_fs = state.layout_generation();
    assert!(
        state
            .apply_event(CoreEvent::FloatingReorder {
                window_id: f2,
                reorder: FloatingReorder::Bottom,
            })
            .is_empty()
    );
    assert_eq!(state.layout_generation(), gen_before_fs);

    state.check_invariants().unwrap();
}

#[test]
fn ws_floating_stays_partitioned_across_spawn_move_ring_and_refocus() {
    use leaf_core::FloatingReorder;

    let mut state = State::default();
    let area = Rect::new(0, 0, 1920, 1080);
    let (mid, _) = state.on_monitor_added("DP-1".into(), area, area);
    let ws1 = state.active_or_fallback_workspace();

    let spawn_floating = |state: &mut State| {
        let (wid, _) = state.on_window_pending(WindowMeta {
            window_type: WindowType::Dialog,
            ..Default::default()
        });
        state.apply_event(CoreEvent::WindowActivated { window_id: wid });
        wid
    };

    // 1. Mark `above_win` always_above, then spawn regular floating windows `reg1`, `reg2`.
    let above_win = spawn_floating(&mut state);
    state.apply_event(CoreEvent::WindowAboveChanged {
        window_id: above_win,
        above: true,
    });
    let reg1 = spawn_floating(&mut state);
    let reg2 = spawn_floating(&mut state);
    assert_eq!(state.workspaces[ws1].floating, vec![reg1, reg2, above_win]);

    // Reordering `reg1` Below(above_win) places it at the top of the regular partition
    // (immediately below `above_win`).
    state.apply_event(CoreEvent::FloatingReorder {
        window_id: reg1,
        reorder: FloatingReorder::Below(above_win),
    });
    assert_eq!(state.workspaces[ws1].floating, vec![reg2, reg1, above_win]);

    // 2. Re-focusing `reg1` (already top of its regular partition, focused) under `above_win`
    // must be a strict no-op (no spurious effects or layout_generation bump).
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: reg1 });
    let gen_before_refocus = state.layout_generation();
    let refocus_effects = state.apply_event(CoreEvent::PointerFocusWindow { window_id: reg1 });
    assert!(
        refocus_effects.is_empty(),
        "re-focusing top-of-partition regular floating window under always_above must be a no-op"
    );
    assert_eq!(state.layout_generation(), gen_before_refocus);

    // 3. Moving a regular floating window from another workspace onto ws1 keeps `above_win` on top.
    state
        .apply_action(CoreAction::FocusWorkspace { name: "2".into() })
        .unwrap();
    let moved_reg = spawn_floating(&mut state);
    state
        .apply_action(CoreAction::MoveToWorkspace {
            name: "1".into(),
            target: Some(NodeSelector::Window(moved_reg)),
        })
        .unwrap();
    assert_eq!(
        state.workspaces[ws1].floating,
        vec![reg2, reg1, moved_reg, above_win]
    );

    // 4. Moving `reg2` to the Ring keeps ws1's floating stack partitioned, and toggling the Ring
    // visible renders `reg2` as the top overlay layer in compute_layout.
    state
        .apply_action(CoreAction::FocusWorkspace { name: "1".into() })
        .unwrap();
    state
        .apply_action(CoreAction::RingToggleWindow {
            target: Some(NodeSelector::Window(reg2)),
        })
        .unwrap();
    state.apply_action(CoreAction::RingToggle).unwrap();
    assert_eq!(
        state.workspaces[ws1].floating,
        vec![reg1, moved_reg, above_win]
    );
    let layout_order: Vec<_> = compute_layout(&state, mid)
        .unwrap()
        .floating
        .into_iter()
        .map(|fl| fl.window_id)
        .collect();
    assert_eq!(layout_order, vec![reg1, moved_reg, above_win, reg2]);
    state.check_invariants().unwrap();
}

#[test]
fn floating_size_committed_syncs_frame_without_configure_and_ignores_non_floating() {
    let mut state = State::new(CoreConfig {
        border_width: 2,
        ..CoreConfig::default()
    });
    let (mid, _) = state.on_monitor_added(
        "DP-1".into(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );

    // 1. Floating window opened with explicit 800x500 rule.
    state
        .apply(CoreAction::AddOneShotRule {
            rule: WindowRule {
                matcher: RuleMatcher {
                    app_id: Some("foot".into()),
                    ..Default::default()
                },
                action: RuleAction {
                    floating: Some(true),
                    floating_rect: Some(Rect::new(100, 100, 800, 500)),
                    ..Default::default()
                },
                one_shot: true,
            },
        })
        .unwrap();
    let w_float = map_active_window(&mut state, "foot");
    let orig_rect = state.windows[w_float].floating_rect;
    assert_eq!((orig_rect.width, orig_rect.height), (800, 500));

    // Client commits character-cell-rounded 792x494 content -> frame wraps to 796x498 with 2px border.
    let gen_before = state.layout_generation();
    let eff = state.apply_event(CoreEvent::FloatingSizeCommitted {
        window_id: w_float,
        content_size: Size::new(792, 494),
    });
    assert!(
        !eff.iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. })),
        "FloatingSizeCommitted must not re-emit ConfigureWindow: {eff:?}"
    );
    assert!(eff.contains(&Effect::RequestRedraw { monitor_id: mid }));
    assert!(state.layout_generation() > gen_before);
    let updated = state.windows[w_float].floating_rect;
    assert_eq!((updated.x, updated.y), (orig_rect.x, orig_rect.y));
    assert_eq!((updated.width, updated.height), (796, 498));
    let layout = compute_layout(&state, mid).unwrap();
    let fl = layout
        .floating
        .iter()
        .find(|f| f.window_id == w_float)
        .unwrap();
    assert_eq!((fl.content_rect.width, fl.content_rect.height), (792, 494));

    // 2. Repeating the same committed size is a strict no-op.
    let gen_same = state.layout_generation();
    let noop_eff = state.apply_event(CoreEvent::FloatingSizeCommitted {
        window_id: w_float,
        content_size: Size::new(792, 494),
    });
    assert!(noop_eff.is_empty());
    assert_eq!(state.layout_generation(), gen_same);

    // 3. Borderless floating window wraps content_size with 0px border.
    state
        .apply(CoreAction::AddOneShotRule {
            rule: WindowRule {
                matcher: RuleMatcher {
                    app_id: Some("noborder".into()),
                    ..Default::default()
                },
                action: RuleAction {
                    floating: Some(true),
                    floating_rect: Some(Rect::new(120, 120, 600, 400)),
                    border: Some(leaf_core::WindowBorder::None),
                    ..Default::default()
                },
                one_shot: true,
            },
        })
        .unwrap();
    let w_nb = map_active_window(&mut state, "noborder");
    state.apply_event(CoreEvent::FloatingSizeCommitted {
        window_id: w_nb,
        content_size: Size::new(590, 390),
    });
    assert_eq!(
        (
            state.windows[w_nb].floating_rect.width,
            state.windows[w_nb].floating_rect.height
        ),
        (590, 390)
    );

    // 4. Tiled and fullscreen windows ignore FloatingSizeCommitted.
    let w_tiled = map_active_window(&mut state, "tiled");
    let tiled_eff = state.apply_event(CoreEvent::FloatingSizeCommitted {
        window_id: w_tiled,
        content_size: Size::new(300, 200),
    });
    assert!(tiled_eff.is_empty());

    state
        .apply(CoreAction::ToggleFullscreen {
            target: Some(NodeSelector::Window(w_float)),
        })
        .unwrap();
    let fs_eff = state.apply_event(CoreEvent::FloatingSizeCommitted {
        window_id: w_float,
        content_size: Size::new(500, 300),
    });
    assert!(fs_eff.is_empty());
    assert_eq!(
        (
            state.windows[w_float].floating_rect.width,
            state.windows[w_float].floating_rect.height
        ),
        (796, 498)
    );
    state.check_invariants().unwrap();
}

#[test]
fn activating_focused_urgent_ring_window_clears_urgency() {
    let mut state = State::new(CoreConfig::default());
    let (wid, _) = state.on_window_pending(WindowMeta {
        app_id: Some("term".into()),
        ..WindowMeta::default()
    });
    state.apply_event(CoreEvent::WindowUrgencyChanged {
        window_id: wid,
        urgent: true,
    });
    state
        .apply(CoreAction::RingToggleWindow {
            target: Some(NodeSelector::Window(wid)),
        })
        .unwrap();
    state.apply_event(CoreEvent::MonitorAdded {
        output_name: "DP-1".into(),
        device_name: None,
        geometry: Rect::new(0, 0, 1920, 1080),
        workarea: Rect::new(0, 0, 1920, 1080),
    });
    state.apply(CoreAction::RingPrev).unwrap();
    // Window is still Pending, so urgency remains until it activates and becomes derived focused.
    state.apply_event(CoreEvent::WindowActivated { window_id: wid });

    assert_eq!(state.derived_focused_window(), Some(wid));
    assert!(!state.windows[wid].urgent);
    state.check_invariants().unwrap();
}

#[test]
fn hud_pin_tiled_and_floating_capture_rect_unpin_and_toggle_visibility() {
    let mut state = State::new(CoreConfig::default());
    let (mid, _) = state.on_monitor_added(
        "DP-1".to_string(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 40, 1920, 1040),
    );

    // HudToggle on empty HUD is a no-op.
    let noop = state.apply_action(CoreAction::HudToggle).unwrap();
    assert!(!noop.changed);
    assert!(!state.hud_visible);

    // Create two tiled windows on ad-hoc workspace "hud-src".
    state
        .apply(CoreAction::FocusWorkspace {
            name: "hud-src".to_string(),
        })
        .unwrap();
    let w1 = map_active_window(&mut state, "term-1");
    let w2 = map_active_window(&mut state, "term-2");

    // Capture w2's tiled frame_rect before pinning.
    let pre_layout = compute_layout(&state, mid).unwrap();
    let w2_frame = pre_layout
        .leaves
        .iter()
        .find(|l| l.content == LeafContent::Window(w2))
        .unwrap()
        .frame_rect;
    let expected_local = Rect::new(w2_frame.x, w2_frame.y - 40, w2_frame.width, w2_frame.height);

    // Fullscreen w2, then pin it to HUD -> exits fullscreen, captures workarea-relative rect,
    // auto-shows HUD (hud_show_on_add default = true), and keeps focus on w2.
    state
        .apply(CoreAction::ToggleFullscreen { target: None })
        .unwrap();
    let src_ws = state.workspace_by_name("hud-src").unwrap();
    assert_eq!(state.workspaces[src_ws].fullscreen, Some(w2));

    state
        .apply(CoreAction::HudToggleWindow { target: None })
        .unwrap();
    assert_eq!(state.workspaces[src_ws].fullscreen, None);
    assert!(state.is_hud_window(w2));
    assert_eq!(state.windows[w2].workspace, None);
    assert!(state.windows[w2].floating);
    assert_eq!(state.windows[w2].hud_output.as_deref(), Some("DP-1"));
    assert_eq!(state.windows[w2].floating_rect, expected_local);
    assert!(state.hud_visible);
    assert_eq!(state.hud_focused, Some(w2));
    assert_eq!(state.derived_focused_window(), Some(w2));
    assert_eq!(state.monitor_for_window(w2), Some(mid));

    // Toggle w1 to floating with an exact rect, then pin it to HUD -> preserves exact rect.
    state
        .apply(CoreAction::ToggleFloating {
            target: Some(NodeSelector::Window(w1)),
        })
        .unwrap();
    let custom_rect = Rect::new(120, 80, 480, 320);
    state
        .apply(CoreAction::SetFloatingRect {
            window_id: w1,
            rect: custom_rect,
        })
        .unwrap();
    state
        .apply(CoreAction::HudToggleWindow {
            target: Some(NodeSelector::Window(w1)),
        })
        .unwrap();
    assert!(state.is_hud_window(w1));
    assert_eq!(state.windows[w1].floating_rect, custom_rect);
    assert_eq!(state.hud, vec![w2, w1]);

    // Switching away from now-empty ad-hoc workspace "hud-src" prunes it cleanly.
    state
        .apply(CoreAction::FocusWorkspace {
            name: "1".to_string(),
        })
        .unwrap();
    assert!(state.workspace_by_name("hud-src").is_none());
    // Switching workspaces clears hud_focused while keeping HUD visible.
    assert!(state.hud_visible);
    assert_eq!(state.hud_focused, None);

    // Map a window on workspace "1" so we can verify HudToggle does not steal focus.
    let ws1_win = map_active_window(&mut state, "editor");
    assert_eq!(state.derived_focused_window(), Some(ws1_win));

    // Focus w2 via pointer, then hide HUD -> clears hud_focused and returns focus to ws1_win.
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: w2 });
    assert_eq!(state.hud_focused, Some(w2));
    assert_eq!(state.derived_focused_window(), Some(w2));

    state.apply(CoreAction::HudToggle).unwrap();
    assert!(!state.hud_visible);
    assert_eq!(state.hud_focused, None);
    assert_eq!(state.monitor_for_window(w2), None);
    assert_eq!(state.derived_focused_window(), Some(ws1_win));

    // Show HUD again -> does NOT steal focus from ws1_win.
    state.apply(CoreAction::HudToggle).unwrap();
    assert!(state.hud_visible);
    assert_eq!(state.hud_focused, None);
    assert_eq!(state.derived_focused_window(), Some(ws1_win));

    // Unpin w1 -> drops into DP-1's active workspace ("1") floating layer at exact custom_rect.
    let ws1 = state.workspace_by_name("1").unwrap();
    state
        .apply(CoreAction::HudToggleWindow {
            target: Some(NodeSelector::Window(w1)),
        })
        .unwrap();
    assert!(!state.is_hud_window(w1));
    assert_eq!(state.windows[w1].workspace, Some(ws1));
    assert!(state.windows[w1].floating);
    assert_eq!(state.windows[w1].hud_output, None);
    assert_eq!(state.windows[w1].floating_rect, custom_rect);
    assert_eq!(
        state.workspaces[ws1].focused_target,
        Some(FocusTarget::Floating(w1))
    );
    assert_eq!(state.derived_focused_window(), Some(w1));
    assert!(state.hud_visible);

    // Unpin last HUD window w2 -> resets hud_visible = false.
    state
        .apply(CoreAction::HudToggleWindow {
            target: Some(NodeSelector::Window(w2)),
        })
        .unwrap();
    assert!(state.hud.is_empty());
    assert!(!state.hud_visible);
    assert_eq!(state.hud_focused, None);
    assert_eq!(state.windows[w2].workspace, Some(ws1));
    assert_eq!(state.windows[w2].floating_rect, expected_local);
    state.check_invariants().unwrap();
}

#[test]
fn hud_focus_clearing_pointer_raise_toggle_layer_actions_and_fullscreen_occlusion() {
    let mut state = State::new(CoreConfig::default());
    let (m1, _) = state.on_monitor_added(
        "DP-1".to_string(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );
    let (m2, _) = state.on_monitor_added(
        "DP-2".to_string(),
        Rect::new(1920, 0, 1920, 1080),
        Rect::new(1920, 0, 1920, 1080),
    );

    let ws1_tiled = map_active_window(&mut state, "editor");
    let hud_a = map_active_window(&mut state, "pip-a");
    let hud_b = map_active_window(&mut state, "pip-b");

    state
        .apply(CoreAction::HudToggleWindow {
            target: Some(NodeSelector::Window(hud_a)),
        })
        .unwrap();
    state
        .apply(CoreAction::HudToggleWindow {
            target: Some(NodeSelector::Window(hud_b)),
        })
        .unwrap();
    assert_eq!(state.hud, vec![hud_a, hud_b]);

    // Mark hud_a urgent and pointer-focus it -> raises hud_a to top, focuses it, clears urgency.
    state.apply_event(CoreEvent::WindowUrgencyChanged {
        window_id: hud_a,
        urgent: true,
    });
    assert!(state.windows[hud_a].urgent);
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: hud_a });
    assert_eq!(state.hud, vec![hud_b, hud_a]);
    assert_eq!(state.hud_focused, Some(hud_a));
    assert_eq!(state.focused_monitor, Some(m1));
    assert!(!state.windows[hud_a].urgent);

    // No-op actions on focused HUD window: ToggleFloating, ToggleFullscreen, MoveToWorkspace, FloatingReorder.
    assert!(
        !state
            .apply_action(CoreAction::ToggleFloating { target: None })
            .unwrap()
            .changed
    );
    assert!(
        !state
            .apply_action(CoreAction::ToggleFullscreen { target: None })
            .unwrap()
            .changed
    );
    assert!(
        !state
            .apply_action(CoreAction::MoveToWorkspace {
                name: "3".to_string(),
                target: None,
            })
            .unwrap()
            .changed
    );
    let reorder_eff = state.apply_event(CoreEvent::FloatingReorder {
        window_id: hud_a,
        reorder: FloatingReorder::Bottom,
    });
    assert!(reorder_eff.is_empty());
    assert_eq!(state.hud, vec![hud_b, hud_a]);

    // Working actions on HUD window: MoveFloating, SetFloatingRect, FloatingSizeCommitted, Resize, Close.
    let rect_before = state.windows[hud_a].floating_rect;
    state
        .apply(CoreAction::MoveFloating {
            window_id: hud_a,
            dx: 25,
            dy: 15,
        })
        .unwrap();
    assert_eq!(state.windows[hud_a].floating_rect.x, rect_before.x + 25);
    assert_eq!(state.windows[hud_a].floating_rect.y, rect_before.y + 15);

    state
        .apply(CoreAction::SetFloatingRect {
            window_id: hud_a,
            rect: Rect::new(50, 60, 400, 300),
        })
        .unwrap();
    assert_eq!(
        state.windows[hud_a].floating_rect,
        Rect::new(50, 60, 400, 300)
    );

    state
        .apply(CoreAction::Resize {
            direction: Direction::East,
            delta_px: 40,
            target: None,
        })
        .unwrap();
    assert_eq!(state.windows[hud_a].floating_rect.width, 440);

    let committed_eff = state.apply_event(CoreEvent::FloatingSizeCommitted {
        window_id: hud_a,
        content_size: Size::new(500, 350),
    });
    assert!(
        committed_eff
            .iter()
            .any(|e| matches!(e, Effect::RequestRedraw { monitor_id } if *monitor_id == m1))
    );
    assert_eq!(state.windows[hud_a].floating_rect.width, 504); // 500 + 2 * border(2)

    let close_eff = state.apply(CoreAction::Close { target: None }).unwrap();
    assert!(
        close_eff
            .iter()
            .any(|e| matches!(e, Effect::CloseWindow { id } if *id == hud_a))
    );

    // FocusWorkspace on the ALREADY-active workspace ("1") clears hud_focused!
    let ws1_name = state.workspaces[state.monitors[m1].active_workspace]
        .name
        .clone();
    let same_ws = state
        .apply_action(CoreAction::FocusWorkspace { name: ws1_name })
        .unwrap();
    assert!(same_ws.changed);
    assert_eq!(state.hud_focused, None);
    assert_eq!(state.derived_focused_window(), Some(ws1_tiled));

    // FocusDirection::ToggleLayer from a HUD window returns focus to the workspace's tiled layer.
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: hud_a });
    assert_eq!(state.hud_focused, Some(hud_a));
    state
        .apply(CoreAction::Focus {
            direction: FocusDirection::ToggleLayer,
        })
        .unwrap();
    assert_eq!(state.hud_focused, None);
    assert_eq!(state.derived_focused_window(), Some(ws1_tiled));

    // FocusMonitor clears hud_focused.
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: hud_a });
    state
        .apply(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("DP-2".into()),
        })
        .unwrap();
    assert_eq!(state.focused_monitor, Some(m2));
    assert_eq!(state.hud_focused, None);

    // MoveWorkspaceToOutput clears hud_focused.
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: hud_a });
    assert_eq!(state.focused_monitor, Some(m1));
    state
        .apply(CoreAction::MoveWorkspaceToOutput {
            target: MonitorTarget::Name("DP-2".into()),
        })
        .unwrap();
    assert_eq!(state.hud_focused, None);

    // FocusWorkspaceNext / FocusWorkspacePrev clear hud_focused.
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: hud_a });
    state.apply(CoreAction::FocusWorkspaceNext).unwrap();
    assert_eq!(state.hud_focused, None);
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: hud_a });
    state.apply(CoreAction::FocusWorkspacePrev).unwrap();
    assert_eq!(state.hud_focused, None);

    // Fullscreening ws1_tiled (currently on m2 after MoveWorkspaceToOutput) does NOT occlude hud_a on m1.
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: hud_a });
    assert_eq!(state.hud_focused, Some(hud_a));
    state
        .apply(CoreAction::ToggleFullscreen {
            target: Some(NodeSelector::Window(ws1_tiled)),
        })
        .unwrap();
    assert_eq!(state.hud_focused, Some(hud_a));
    // Un-fullscreen ws1_tiled and bring its workspace back to m1 so it shares m1 with hud_a.
    state
        .apply(CoreAction::ToggleFullscreen {
            target: Some(NodeSelector::Window(ws1_tiled)),
        })
        .unwrap();
    let ws1_name = state.workspaces[state.windows[ws1_tiled].workspace.unwrap()]
        .name
        .clone();
    state
        .apply(CoreAction::FocusWorkspace { name: ws1_name })
        .unwrap();

    // Fullscreen occlusion on effective_hud_monitor (m1) clears hud_focused.
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: hud_a });
    assert_eq!(state.hud_focused, Some(hud_a));
    state
        .apply(CoreAction::ToggleFullscreen {
            target: Some(NodeSelector::Window(ws1_tiled)),
        })
        .unwrap();
    assert_eq!(state.hud_focused, None);

    // Un-fullscreen ws1_tiled, refocus hud_a, then activate a fullscreen_on_activate window on m1.
    state
        .apply(CoreAction::ToggleFullscreen {
            target: Some(NodeSelector::Window(ws1_tiled)),
        })
        .unwrap();
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: hud_a });
    assert_eq!(state.hud_focused, Some(hud_a));
    state
        .apply(CoreAction::AddOneShotRule {
            rule: WindowRule {
                matcher: RuleMatcher {
                    app_id: Some("^game$".to_string()),
                    ..Default::default()
                },
                action: RuleAction {
                    fullscreen: Some(true),
                    ..Default::default()
                },
                one_shot: true,
            },
        })
        .unwrap();
    let _game = map_active_window(&mut state, "game");
    assert_eq!(state.hud_focused, None);

    // FocusUrgent on a hidden urgent HUD window calls activate_hud_window -> shows & focuses it.
    state.apply(CoreAction::HudToggle).unwrap();
    assert!(!state.hud_visible);
    state.apply_event(CoreEvent::WindowUrgencyChanged {
        window_id: hud_b,
        urgent: true,
    });
    assert!(state.windows[hud_b].urgent);
    state.apply(CoreAction::FocusUrgent).unwrap();
    assert!(state.hud_visible);
    assert_eq!(state.hud_focused, Some(hud_b));
    assert_eq!(state.derived_focused_window(), Some(hud_b));
    assert!(!state.windows[hud_b].urgent);
    state.check_invariants().unwrap();
}

#[test]
fn hud_multi_monitor_anchoring_hotplug_fallback_restore_and_set_hud_output() {
    let mut state = State::new(CoreConfig::default());
    let (m1, _) = state.on_monitor_added(
        "DP-1".to_string(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );
    let (m2, _) = state.on_monitor_added(
        "DP-2".to_string(),
        Rect::new(1920, 0, 1920, 1080),
        Rect::new(1920, 0, 1920, 1080),
    );
    let (m3, _) = state.on_monitor_added(
        "DP-3".to_string(),
        Rect::new(3840, 0, 1920, 1080),
        Rect::new(3840, 0, 1920, 1080),
    );

    // Focus DP-2, map a window, and pin it to HUD -> anchored to "DP-2".
    state
        .apply(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("DP-2".into()),
        })
        .unwrap();
    let pip = map_active_window(&mut state, "pip");
    state
        .apply(CoreAction::HudToggleWindow { target: None })
        .unwrap();
    assert_eq!(state.windows[pip].hud_output.as_deref(), Some("DP-2"));
    assert_eq!(state.effective_hud_monitor(pip), Some(m2));

    // Focus DP-3, then disconnect DP-2 -> fallback MUST be focus-independent canonical spatial
    // order (DP-1 at x=0, NOT focused DP-3 at x=3840!), while preserving hud_output == Some("DP-2").
    state
        .apply(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("DP-3".into()),
        })
        .unwrap();
    assert_eq!(state.focused_monitor, Some(m3));
    let rm_eff = state.apply_event(CoreEvent::MonitorRemoved { monitor_id: m2 });
    assert_eq!(state.windows[pip].hud_output.as_deref(), Some("DP-2"));
    assert_eq!(state.effective_hud_monitor(pip), Some(m1));
    assert!(
        rm_eff
            .iter()
            .any(|e| matches!(e, Effect::RequestRedraw { monitor_id } if *monitor_id == m1))
    );

    // Reconnect DP-2 -> HUD window automatically restores to the new DP-2 monitor,
    // redrawing both old fallback DP-1 and reconnected DP-2!
    let (m2_reconnected, add_eff) = state.on_monitor_added(
        "DP-2".to_string(),
        Rect::new(1920, 0, 1920, 1080),
        Rect::new(1920, 0, 1920, 1080),
    );
    assert_eq!(state.effective_hud_monitor(pip), Some(m2_reconnected));
    assert!(
        add_eff
            .iter()
            .any(|e| matches!(e, Effect::RequestRedraw { monitor_id } if *monitor_id == m1))
    );
    assert!(add_eff.iter().any(
        |e| matches!(e, Effect::RequestRedraw { monitor_id } if *monitor_id == m2_reconnected)
    ));

    // Focus pip on DP-2, then drag it onto DP-3 via SetHudOutput -> updates hud_output, rect, and focused_monitor.
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: pip });
    assert_eq!(state.focused_monitor, Some(m2_reconnected));
    assert_eq!(state.hud_focused, Some(pip));
    let drag_rect = Rect::new(100, 120, 640, 360);
    let drag_eff = state
        .apply(CoreAction::SetHudOutput {
            window_id: pip,
            output_name: "DP-3".to_string(),
            rect: drag_rect,
        })
        .unwrap();
    assert_eq!(state.windows[pip].hud_output.as_deref(), Some("DP-3"));
    assert_eq!(state.windows[pip].floating_rect, drag_rect);
    assert_eq!(state.effective_hud_monitor(pip), Some(m3));
    assert_eq!(state.focused_monitor, Some(m3));
    assert!(drag_eff.iter().any(
        |e| matches!(e, Effect::RequestRedraw { monitor_id } if *monitor_id == m2_reconnected)
    ));
    assert!(
        drag_eff
            .iter()
            .any(|e| matches!(e, Effect::RequestRedraw { monitor_id } if *monitor_id == m3))
    );
    state.check_invariants().unwrap();
}

#[test]
fn hud_ring_interop_layout_z_order_rules_and_unmap() {
    let mut state = State::new(CoreConfig::default());
    let (mid, _) = state.on_monitor_added(
        "DP-1".to_string(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );

    // AddOneShotRule rejects conflicting ring + hud.
    let err = state
        .apply(CoreAction::AddOneShotRule {
            rule: WindowRule {
                matcher: RuleMatcher::default(),
                action: RuleAction {
                    ring: Some(true),
                    hud: Some(true),
                    ..Default::default()
                },
                one_shot: true,
            },
        })
        .unwrap_err();
    assert!(matches!(err, CoreError::InvalidRule(_)));

    // Static rule `hud #true` places window into HUD at Stage 1 and auto-shows at Stage 2.
    state.apply_event(CoreEvent::ConfigUpdated {
        config: CoreConfig::default(),
        static_rules: vec![WindowRule {
            matcher: RuleMatcher {
                app_id: Some("^pip-video$".to_string()),
                ..Default::default()
            },
            action: RuleAction {
                hud: Some(true),
                ..Default::default()
            },
            one_shot: false,
        }],
    });
    let (hud_rule_win, _) = state.on_window_pending(WindowMeta {
        app_id: Some("pip-video".to_string()),
        ..Default::default()
    });
    assert!(state.is_hud_window(hud_rule_win));
    assert!(!state.hud_visible);
    state.apply_event(CoreEvent::WindowActivated {
        window_id: hud_rule_win,
    });
    assert!(state.hud_visible);
    assert_eq!(state.hud, vec![hud_rule_win]);

    // Verify layout.floating z-order: workspace float -> always_above float -> HUD (above_fullscreen: false) -> Ring (above_fullscreen: true).
    let ws_float = map_active_window(&mut state, "float-regular");
    state
        .apply(CoreAction::ToggleFloating {
            target: Some(NodeSelector::Window(ws_float)),
        })
        .unwrap();
    let ws_above = map_active_window(&mut state, "float-above");
    state
        .apply(CoreAction::ToggleFloating {
            target: Some(NodeSelector::Window(ws_above)),
        })
        .unwrap();
    state.apply_event(CoreEvent::WindowAboveChanged {
        window_id: ws_above,
        above: true,
    });
    let ring_win = map_active_window(&mut state, "ring-app");
    state
        .apply(CoreAction::RingToggleWindow {
            target: Some(NodeSelector::Window(ring_win)),
        })
        .unwrap();
    state.apply(CoreAction::RingToggle).unwrap();

    let layout = compute_layout(&state, mid).unwrap();
    let ids: Vec<_> = layout.floating.iter().map(|f| f.window_id).collect();
    assert_eq!(ids, vec![ws_float, ws_above, hud_rule_win, ring_win]);
    assert!(!layout.floating[2].above_fullscreen);
    assert!(layout.floating[3].above_fullscreen);

    // Symmetric Ring <-> HUD interop:
    // Ring -> HUD via HudToggleWindow.
    state
        .apply(CoreAction::HudToggleWindow {
            target: Some(NodeSelector::Window(ring_win)),
        })
        .unwrap();
    assert!(!state.is_in_ring(ring_win));
    assert!(state.is_hud_window(ring_win));
    assert_eq!(state.hud, vec![hud_rule_win, ring_win]);

    // HUD -> Ring via RingToggleWindow.
    state
        .apply(CoreAction::RingToggleWindow {
            target: Some(NodeSelector::Window(hud_rule_win)),
        })
        .unwrap();
    assert!(!state.is_hud_window(hud_rule_win));
    assert!(state.is_in_ring(hud_rule_win));
    assert_eq!(state.windows[hud_rule_win].hud_output, None);
    assert_eq!(state.hud, vec![ring_win]);

    // Unmapping last HUD window clears hud_focused and resets hud_visible = false.
    state.apply_event(CoreEvent::PointerFocusWindow {
        window_id: ring_win,
    });
    assert_eq!(state.hud_focused, Some(ring_win));
    state.apply_event(CoreEvent::WindowUnmapped {
        window_id: ring_win,
    });
    assert!(state.hud.is_empty());
    assert!(!state.hud_visible);
    assert_eq!(state.hud_focused, None);
    state.check_invariants().unwrap();
}

#[test]
fn hud_reconnect_and_geometry_reposition_clear_focus_and_reactivate_workspace() {
    let mut state = State::new(CoreConfig::default());
    let (m1, _) = state.on_monitor_added(
        "DP-1".to_string(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );
    let (m2, _) = state.on_monitor_added(
        "DP-2".to_string(),
        Rect::new(1920, 0, 1920, 1080),
        Rect::new(1920, 0, 1920, 1080),
    );
    let (m3, _) = state.on_monitor_added(
        "DP-3".to_string(),
        Rect::new(3840, 0, 1920, 1080),
        Rect::new(3840, 0, 1920, 1080),
    );

    let ws1_win = map_active_window(&mut state, "editor");
    assert_eq!(state.focused_monitor, Some(m1));

    // Anchor pip to DP-2, disconnect DP-2 -> falls back to DP-1, then focus pip on DP-1.
    state
        .apply(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("DP-2".into()),
        })
        .unwrap();
    let pip = map_active_window(&mut state, "pip");
    state
        .apply(CoreAction::HudToggleWindow { target: None })
        .unwrap();
    state.apply_event(CoreEvent::MonitorRemoved { monitor_id: m2 });
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: pip });
    assert_eq!(state.focused_monitor, Some(m1));
    assert_eq!(state.hud_focused, Some(pip));

    // Reconnect DP-2 -> pip restores to DP-2, hud_focused clears, and ws1_win on m1 gets activated: true.
    let (m2_new, add_eff) = state.on_monitor_added(
        "DP-2".to_string(),
        Rect::new(1920, 0, 1920, 1080),
        Rect::new(1920, 0, 1920, 1080),
    );
    assert_eq!(state.hud_focused, None);
    assert_eq!(state.derived_focused_window(), Some(ws1_win));
    assert!(add_eff.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            id,
            activated: true,
            ..
        } if *id == ws1_win
    )));
    assert!(
        add_eff
            .iter()
            .any(|e| matches!(e, Effect::RequestRedraw { monitor_id } if *monitor_id == m1))
    );

    // Disconnect DP-2 again and focus pip on DP-1 (fallback).
    state.apply_event(CoreEvent::MonitorRemoved { monitor_id: m2_new });
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: pip });
    assert_eq!(state.focused_monitor, Some(m1));
    assert_eq!(state.hud_focused, Some(pip));

    // Reposition DP-3 to x = -1920 so canonical spatial fallback moves pip from DP-1 to DP-3 ->
    // hud_focused clears, and ws1_win on m1 gets activated: true + redraw on m1.
    let geo_eff = state.apply_event(CoreEvent::MonitorGeometryChanged {
        monitor_id: m3,
        geometry: Rect::new(-1920, 0, 1920, 1080),
        workarea: Rect::new(-1920, 0, 1920, 1080),
    });
    assert_eq!(state.effective_hud_monitor(pip), Some(m3));
    assert_eq!(state.hud_focused, None);
    assert_eq!(state.derived_focused_window(), Some(ws1_win));
    assert!(geo_eff.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            id,
            activated: true,
            ..
        } if *id == ws1_win
    )));
    assert!(
        geo_eff
            .iter()
            .any(|e| matches!(e, Effect::RequestRedraw { monitor_id } if *monitor_id == m1))
    );
    state.check_invariants().unwrap();
}

#[test]
fn hud_pin_from_ring_preserves_inactive_ring_focus_and_restores_workspace_on_hidden_add() {
    let mut state = State::new(CoreConfig::default());
    let (m1, _) = state.on_monitor_added(
        "DP-1".to_string(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );
    let ws_win = map_active_window(&mut state, "editor");
    let r1 = map_active_window(&mut state, "ring-1");
    let r2 = map_active_window(&mut state, "ring-2");

    state
        .apply(CoreAction::RingToggleWindow {
            target: Some(NodeSelector::Window(r1)),
        })
        .unwrap();
    state
        .apply(CoreAction::RingToggleWindow {
            target: Some(NodeSelector::Window(r2)),
        })
        .unwrap();
    // Show Ring (active is r2), rotate so active is r1 and r2 is inactive.
    state.apply(CoreAction::RingToggle).unwrap();
    state.apply(CoreAction::RingNext).unwrap();
    assert_eq!(state.active_ring_window(), Some(r1));
    assert!(state.ring_focused);
    assert_eq!(state.derived_focused_window(), Some(r1));

    // Pin inactive Ring window r2 -> ring_focused stays true on r1!
    state
        .apply(CoreAction::HudToggleWindow {
            target: Some(NodeSelector::Window(r2)),
        })
        .unwrap();
    assert!(state.is_hud_window(r2));
    assert!(state.ring_focused);
    assert_eq!(state.hud_focused, None);
    assert_eq!(state.derived_focused_window(), Some(r1));

    // Set hud_show_on_add = false and hide HUD, then pin active focused Ring window r1 ->
    // HUD stays hidden, focus falls back to ws_win, and ws_win receives activated: true!
    state.apply(CoreAction::HudToggle).unwrap();
    assert!(!state.hud_visible);
    let mut cfg = state.config.clone();
    cfg.hud_show_on_add = false;
    state.apply_event(CoreEvent::ConfigUpdated {
        config: cfg,
        static_rules: vec![],
    });
    assert!(state.ring_focused);
    let pin_eff = state
        .apply(CoreAction::HudToggleWindow { target: None })
        .unwrap();
    assert!(!state.hud_visible);
    assert!(!state.ring_focused);
    assert_eq!(state.hud_focused, None);
    assert_eq!(state.derived_focused_window(), Some(ws_win));
    assert!(pin_eff.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            id,
            activated: true,
            ..
        } if *id == ws_win
    )));
    assert!(
        pin_eff
            .iter()
            .any(|e| matches!(e, Effect::RequestRedraw { monitor_id } if *monitor_id == m1))
    );

    // SetFocusTarget with the already-selected workspace target clears hud_focused and reactivates ws_win.
    state.apply(CoreAction::HudToggle).unwrap();
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: r1 });
    assert_eq!(state.hud_focused, Some(r1));
    let ws1 = state.monitors[m1].active_workspace;
    let existing_target = state.workspaces[ws1].focused_target.unwrap();
    let set_target = state
        .apply_action(CoreAction::SetFocusTarget {
            target: existing_target,
        })
        .unwrap();
    assert!(set_target.changed);
    assert_eq!(state.hud_focused, None);
    assert_eq!(state.derived_focused_window(), Some(ws_win));
    assert!(set_target.effects.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            id,
            activated: true,
            ..
        } if *id == ws_win
    )));
    state.check_invariants().unwrap();
}

#[test]
fn monitor_device_name_precedence_and_hotplug_restore() {
    let mut state = State::new(CoreConfig::default());
    state.apply_event(CoreEvent::WorkspacePreferredOutputUpdated {
        name: "1".into(),
        preferred_output: Some("HDMI-A-1".into()),
    });
    state.apply_event(CoreEvent::WorkspacePreferredOutputUpdated {
        name: "2".into(),
        preferred_output: Some("desk-oled".into()),
    });
    state.apply_event(CoreEvent::WorkspacePreferredOutputUpdated {
        name: "3".into(),
        preferred_output: Some("eDP-1".into()),
    });

    // Connecting HDMI-A-1 with device_name "desk-oled" prefers workspace "2" (device name)
    // over workspace "1" (connector name).
    let (m_oled, _) = state.on_monitor_added_with_device(
        "HDMI-A-1".into(),
        Some("desk-oled".into()),
        Rect::new(0, 0, 3840, 2160),
        Rect::new(0, 0, 3840, 2160),
    );
    assert_eq!(
        state.workspaces[state.monitors[m_oled].active_workspace].name,
        "2"
    );

    let (m_edp, _) = state.on_monitor_added_with_device(
        "eDP-1".into(),
        None,
        Rect::new(3840, 0, 1504, 1003),
        Rect::new(3840, 0, 1504, 1003),
    );
    assert_eq!(
        state.workspaces[state.monitors[m_edp].active_workspace].name,
        "3"
    );

    // FocusMonitor and MoveWorkspaceToOutput resolve by device name and connector name.
    assert_eq!(state.monitor_by_name("desk-oled"), Some(m_oled));
    assert_eq!(state.monitor_by_name("HDMI-A-1"), Some(m_oled));
    assert_eq!(state.monitor_by_name("eDP-1"), Some(m_edp));

    state
        .apply(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("eDP-1".into()),
        })
        .unwrap();
    assert_eq!(state.focused_monitor, Some(m_edp));

    state
        .apply(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("desk-oled".into()),
        })
        .unwrap();
    assert_eq!(state.focused_monitor, Some(m_oled));

    // Switch desk-oled to workspace "4", unplug from HDMI-A-1, and replug on DP-3:
    // last_workspace_by_output restores workspace "4" via device_name across ports.
    state
        .apply(CoreAction::FocusWorkspace { name: "4".into() })
        .unwrap();
    assert_eq!(
        state.workspaces[state.monitors[m_oled].active_workspace].name,
        "4"
    );
    state.apply_event(CoreEvent::MonitorRemoved { monitor_id: m_oled });

    let (m_oled_replugged, _) = state.on_monitor_added_with_device(
        "DP-3".into(),
        Some("desk-oled".into()),
        Rect::new(0, 0, 3840, 2160),
        Rect::new(0, 0, 3840, 2160),
    );
    assert_eq!(
        state.workspaces[state.monitors[m_oled_replugged].active_workspace].name,
        "4"
    );

    // If a device name matches one monitor and a connector name matches another, device name wins.
    state.set_monitor_device_name(m_edp, Some("DP-3".into()));
    assert_eq!(state.monitor_by_name("DP-3"), Some(m_edp));

    state.check_invariants().unwrap();
}

#[test]
fn virtual_monitor_connect_metadata_and_hotplug_workspace_preservation() {
    let mut state = State::new(CoreConfig::default());

    let (m_phys, _) = state.on_monitor_added(
        "DP-1".into(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );
    assert!(!state.monitors[m_phys].is_virtual);

    let (m_virt, effects) = state.on_virtual_monitor_added(
        "VIRTUAL-1".into(),
        Rect::new(1920, 0, 1920, 1080),
        Rect::new(1920, 0, 1920, 1080),
    );
    let virt = &state.monitors[m_virt];
    assert!(virt.is_virtual);
    assert_eq!(virt.output_name, "VIRTUAL-1");
    assert_eq!(virt.device_name, None);
    assert!(effects.iter().any(|e| matches!(
        e,
        Effect::EmitIpcEvent(CoreIpcEvent::MonitorChanged { monitor_id }) if *monitor_id == m_virt
    )));
    let virt_ws = virt.active_workspace;
    assert_ne!(virt_ws, state.monitors[m_phys].active_workspace);

    // Focus the virtual monitor and place a window on its workspace.
    state
        .apply(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("VIRTUAL-1".into()),
        })
        .unwrap();
    assert_eq!(state.focused_monitor, Some(m_virt));
    let (win_id, _) = state.on_window_pending(WindowMeta {
        app_id: Some("foot".into()),
        ..Default::default()
    });
    state
        .apply(CoreEvent::WindowActivated { window_id: win_id })
        .unwrap();
    assert_eq!(state.windows[win_id].workspace, Some(virt_ws));

    // Detaching the virtual monitor preserves its workspace and falls back focus to DP-1.
    state.apply_event(CoreEvent::MonitorRemoved { monitor_id: m_virt });
    assert!(!state.monitors.contains_key(m_virt));
    assert_eq!(state.focused_monitor, Some(m_phys));
    assert!(state.workspaces.contains_key(virt_ws));
    assert_eq!(state.windows[win_id].workspace, Some(virt_ws));

    // Reconnecting VIRTUAL-1 restores its last viewed workspace via `last_workspace_by_output`.
    let (m_virt2, _) = state.on_virtual_monitor_added(
        "VIRTUAL-1".into(),
        Rect::new(1920, 0, 2560, 1440),
        Rect::new(1920, 0, 2560, 1440),
    );
    assert!(state.monitors[m_virt2].is_virtual);
    assert_eq!(state.monitors[m_virt2].active_workspace, virt_ws);

    state.check_invariants().unwrap();
}

#[test]
fn window_size_hints_changed_clamps_floating_rect_and_preserves_center() {
    let mut state = State::new(CoreConfig {
        border_width: 2,
        default_floating_size: Size::new(800, 600),
        ..Default::default()
    });
    let workarea = Rect::new(0, 0, 2560, 1080);
    let (mid, _) = state.on_monitor_added("DP-1".into(), workarea, workarea);

    let (wid, _) = state.on_window_pending(WindowMeta {
        app_id: Some("splash".into()),
        window_type: WindowType::Splash,
        ..Default::default()
    });
    state
        .apply(CoreEvent::WindowActivated { window_id: wid })
        .unwrap();
    state
        .apply(CoreAction::ToggleFloating {
            target: Some(NodeSelector::Window(wid)),
        })
        .unwrap();
    assert!(state.windows[wid].floating);
    let initial = state.windows[wid].floating_rect;
    assert_eq!(initial, Rect::new(880, 240, 800, 600));

    // Fixed size smaller than default (650x375 content -> 654x379 outer with 2px border).
    let eff = state.apply_event(CoreEvent::WindowSizeHintsChanged {
        window_id: wid,
        min_size: Some(Size::new(650, 375)),
        max_size: Some(Size::new(650, 375)),
    });
    let clamped_small = state.windows[wid].floating_rect;
    assert_eq!(clamped_small.width, 654);
    assert_eq!(clamped_small.height, 379);
    // Center preserved within 1px integer rounding.
    assert!(
        (clamped_small.x + clamped_small.width / 2 - (initial.x + initial.width / 2)).abs() <= 1
    );
    assert!(
        (clamped_small.y + clamped_small.height / 2 - (initial.y + initial.height / 2)).abs() <= 1
    );
    assert!(eff.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow { id, rect, tiled: false, fullscreen: false, .. }
            if *id == wid && rect.width == 650 && rect.height == 375
    )));
    assert!(eff.iter().any(|e| matches!(
        e,
        Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged { window_id }) if *window_id == wid
    )));
    assert!(
        eff.iter()
            .any(|e| matches!(e, Effect::RequestRedraw { monitor_id } if *monitor_id == mid))
    );

    // Fixed size wider than default (1280x540 content -> 1284x544 outer).
    let eff_wide = state.apply_event(CoreEvent::WindowSizeHintsChanged {
        window_id: wid,
        min_size: Some(Size::new(1280, 540)),
        max_size: Some(Size::new(1280, 540)),
    });
    let clamped_wide = state.windows[wid].floating_rect;
    assert_eq!(clamped_wide.width, 1284);
    assert_eq!(clamped_wide.height, 544);
    assert!(eff_wide.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow { id, rect, .. }
            if *id == wid && rect.width == 1280 && rect.height == 540
    )));

    // Fullscreen floating window is NOT clamped by WindowSizeHintsChanged.
    state
        .apply(CoreAction::ToggleFullscreen {
            target: Some(NodeSelector::Window(wid)),
        })
        .unwrap();
    let eff_fs = state.apply_event(CoreEvent::WindowSizeHintsChanged {
        window_id: wid,
        min_size: Some(Size::new(160, 20)),
        max_size: Some(Size::new(160, 20)),
    });
    assert!(eff_fs.is_empty());
    assert_eq!(state.windows[wid].floating_rect, clamped_wide);

    state.check_invariants().unwrap();
}

#[test]
fn unfocused_receptacle_tree_order_consumption_and_pointer_focus() {
    let mut state = State::new(CoreConfig::default());
    let (mid1, _) = state.on_monitor_added(
        "DP-1".to_string(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );
    let (mid2, _) = state.on_monitor_added(
        "DP-2".to_string(),
        Rect::new(1920, 0, 1920, 1080),
        Rect::new(1920, 0, 1920, 1080),
    );
    let ws1 = state.monitors[mid1].active_workspace;

    // Focus DP-1 and open a window + two receptacles:
    // H([rec_west, w1, rec_east])
    state
        .apply(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("DP-1".to_string()),
        })
        .unwrap();
    let w1 = map_active_window(&mut state, "w1");
    state
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::West,
        })
        .unwrap();
    let rec_west = state
        .focused_receptacle()
        .expect("rec_west should be focused");

    // Re-focus w1 and open rec_east to its east.
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: w1 });
    state
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::East,
        })
        .unwrap();
    let rec_east = state
        .focused_receptacle()
        .expect("rec_east should be focused");

    // 1. Focused receptacle (rec_east) still takes priority over earlier-in-tree rec_west.
    let w2 = map_active_window(&mut state, "w2");
    assert_eq!(state.window_node(w2), Some(rec_east));
    assert!(state.nodes[rec_west].is_receptacle());

    // 2. Now focus w1 (no receptacle focused) and open a second receptacle east of w2.
    //    Tree order of receptacles is [rec_west, rec_far_east].
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: w2 });
    state
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::East,
        })
        .unwrap();
    let rec_far_east = state
        .focused_receptacle()
        .expect("rec_far_east should be focused");
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: w1 });
    assert_eq!(state.focused_receptacle(), None);

    // Reserve rec_west via a one-shot rule for "reserved-app".
    state
        .apply_action(CoreAction::AddOneShotRule {
            rule: WindowRule {
                matcher: RuleMatcher {
                    app_id: Some("^reserved-app$".to_string()),
                    ..Default::default()
                },
                action: RuleAction {
                    target_receptacle: Some(rec_west),
                    ..Default::default()
                },
                one_shot: true,
            },
        })
        .unwrap();

    // Mapping an unrelated window must skip the reserved rec_west and consume rec_far_east.
    let w3 = map_active_window(&mut state, "unrelated-app");
    assert_eq!(state.window_node(w3), Some(rec_far_east));
    assert!(
        state.nodes[rec_west].is_receptacle(),
        "reserved receptacle must remain untouched for its one-shot rule"
    );

    // Mapping a second unrelated window while only the reserved rec_west remains must auto-split
    // instead of stealing the reserved receptacle.
    let w4 = map_active_window(&mut state, "another-unrelated");
    assert_ne!(state.window_node(w4), Some(rec_west));
    assert!(state.nodes[rec_west].is_receptacle());

    // Now the reserved app arrives and claims rec_west via Priority 1.
    let w5 = map_active_window(&mut state, "reserved-app");
    assert_eq!(state.window_node(w5), Some(rec_west));

    // 3. Unclaimed tree-order consumption: open rec_a west of w1 and rec_b east of w4,
    //    focus w1, then launch two windows -> they consume rec_a then rec_b in tree order.
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: w1 });
    state
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::West,
        })
        .unwrap();
    let rec_a = state.focused_receptacle().unwrap();
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: w4 });
    state
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::East,
        })
        .unwrap();
    let rec_b = state.focused_receptacle().unwrap();
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: w1 });

    let w6 = map_active_window(&mut state, "fill-1");
    assert_eq!(state.window_node(w6), Some(rec_a));
    // Focus w1 again so rec_b is not focused, then launch fill-2 -> consumes rec_b.
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: w1 });
    let w7 = map_active_window(&mut state, "fill-2");
    assert_eq!(state.window_node(w7), Some(rec_b));

    // 4. Cross-monitor PointerFocusReceptacle updates focused_monitor and clears focus cleanly.
    state.apply_event(CoreEvent::PointerFocusWindow { window_id: w1 });
    state
        .apply(CoreAction::OpenReceptacle {
            direction: Direction::West,
        })
        .unwrap();
    let rec_cross = state.focused_receptacle().unwrap();
    state
        .apply(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("DP-2".to_string()),
        })
        .unwrap();
    assert_eq!(state.focused_monitor, Some(mid2));
    assert_eq!(state.focused_receptacle(), None);

    let eff = state.apply_event(CoreEvent::PointerFocusReceptacle { node_id: rec_cross });
    assert_eq!(state.focused_monitor, Some(mid1));
    assert_eq!(state.focused_receptacle(), Some(rec_cross));
    assert_eq!(
        state.workspaces[ws1].focused_target,
        Some(FocusTarget::TiledNode(rec_cross))
    );
    assert!(eff.iter().any(|e| matches!(e, Effect::ReevaluateFocus)));

    state.check_invariants().unwrap();
}
