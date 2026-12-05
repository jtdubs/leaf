//! Stateful `proptest` suite asserting all 7 core invariants across random mutation sequences.

use leaf_core::{
    AutomaticScheme, CoreAction, CoreConfig, CoreEvent, Direction, DropPlacement, FlipAxis,
    FocusDirection, LayoutSelection, MonitorTarget, NodeSelector, Rect, RotationAngle, RuleAction,
    RuleMatcher, Size, State, SwapTarget, WindowMeta, WindowRule, WindowType,
};
use proptest::collection;
use proptest::option;
use proptest::prelude::*;

#[derive(Debug, Clone)]
enum Op {
    AddMonitor {
        name_idx: u8,
        w: i32,
        h: i32,
    },
    RemoveMonitor {
        idx: usize,
    },
    ResizeMonitor {
        idx: usize,
        w: i32,
        h: i32,
    },
    WindowPending {
        app_idx: u8,
        is_dialog: bool,
        transient_idx: Option<usize>,
    },
    WindowActivate {
        idx: usize,
    },
    WindowUnmap {
        idx: usize,
    },
    PointerFocus {
        idx: usize,
    },
    Focus(FocusDirection),
    SelectExtend(Direction),
    SelectShrink,
    Preselect {
        dir: Direction,
        ratio: Option<f32>,
    },
    PreselectCancel,
    InsertReceptacle,
    KillReceptacles,
    Swap(SwapTarget),
    Move(Direction),
    Rotate(RotationAngle),
    Flip(FlipAxis),
    Balance,
    Equalize,
    Resize {
        dir: Direction,
        delta: i32,
    },
    SetSplitDivider {
        idx: usize,
        divider_index: usize,
        ratio: f32,
    },
    Reposition {
        src_idx: usize,
        dst_idx: usize,
        placement: DropPlacement,
    },
    Close {
        use_explicit_node: bool,
        idx: usize,
    },
    ToggleFloating,
    ToggleFullscreen,
    FocusWorkspace {
        name_idx: u8,
    },
    MoveToWorkspace {
        name_idx: u8,
    },
    SetLayout(LayoutSelection),
    FocusMonitor {
        idx: u8,
    },
    AddOneShotRule {
        floating: Option<bool>,
        focus: Option<bool>,
        ws_idx: Option<u8>,
    },
    ClearOneShotRules,
    ToggleScheme,
    ToggleMark,
    ClearMark,
    SwapWithMark,
    MoveMarkToFocused,
    OpenReceptacle(Direction),
    CollapseToLeaf,
    FocusMru,
    VisualStart,
    VisualMove(Direction),
    VisualExit,
    ResizeAutoEdge,
    ResizeSelectEdge(Direction),
    ResizePushEdge {
        dir: Direction,
        delta: i32,
    },
    ResizeExit,
    SelectMarquee {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    },
}

fn arb_direction() -> impl Strategy<Value = Direction> {
    prop_oneof![
        Just(Direction::North),
        Just(Direction::South),
        Just(Direction::East),
        Just(Direction::West),
    ]
}

fn arb_focus_direction() -> impl Strategy<Value = FocusDirection> {
    prop_oneof![
        Just(FocusDirection::North),
        Just(FocusDirection::South),
        Just(FocusDirection::East),
        Just(FocusDirection::West),
        Just(FocusDirection::Next),
        Just(FocusDirection::Prev),
        Just(FocusDirection::Parent),
        Just(FocusDirection::Child),
        Just(FocusDirection::Tiled),
        Just(FocusDirection::Floating),
        Just(FocusDirection::ToggleLayer),
    ]
}

fn arb_swap_target() -> impl Strategy<Value = SwapTarget> {
    prop_oneof![
        arb_direction().prop_map(SwapTarget::Direction),
        Just(SwapTarget::Biggest),
        Just(SwapTarget::Last),
    ]
}

fn arb_rotation() -> impl Strategy<Value = RotationAngle> {
    prop_oneof![
        Just(RotationAngle::Deg90),
        Just(RotationAngle::Deg180),
        Just(RotationAngle::Deg270),
    ]
}

fn arb_flip() -> impl Strategy<Value = FlipAxis> {
    prop_oneof![Just(FlipAxis::Horizontal), Just(FlipAxis::Vertical)]
}

fn arb_placement() -> impl Strategy<Value = DropPlacement> {
    prop_oneof![
        Just(DropPlacement::Swap),
        arb_direction().prop_map(DropPlacement::Split),
    ]
}

fn arb_layout_selection() -> impl Strategy<Value = LayoutSelection> {
    prop_oneof![
        Just(LayoutSelection::Tiled),
        Just(LayoutSelection::Monocle),
        Just(LayoutSelection::Toggle),
    ]
}

fn arb_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        2 => (0u8..4, 100i32..3840, 100i32..2160).prop_map(|(name_idx, w, h)| Op::AddMonitor { name_idx, w, h }),
        1 => (0usize..4).prop_map(|idx| Op::RemoveMonitor { idx }),
        1 => (0usize..4, 8i32..2560, 8i32..1440).prop_map(|(idx, w, h)| Op::ResizeMonitor { idx, w, h }),
        6 => (0u8..4, any::<bool>(), option::of(0usize..8)).prop_map(|(app_idx, is_dialog, transient_idx)| Op::WindowPending { app_idx, is_dialog, transient_idx }),
        6 => (0usize..12).prop_map(|idx| Op::WindowActivate { idx }),
        4 => (0usize..12).prop_map(|idx| Op::WindowUnmap { idx }),
        2 => (0usize..12).prop_map(|idx| Op::PointerFocus { idx }),
        5 => arb_focus_direction().prop_map(Op::Focus),
        4 => arb_direction().prop_map(Op::SelectExtend),
        3 => Just(Op::SelectShrink),
        3 => (arb_direction(), option::of(-0.5f32..1.5f32)).prop_map(|(dir, ratio)| Op::Preselect { dir, ratio }),
        2 => Just(Op::PreselectCancel),
        3 => Just(Op::InsertReceptacle),
        2 => Just(Op::KillReceptacles),
        3 => arb_swap_target().prop_map(Op::Swap),
        3 => arb_direction().prop_map(Op::Move),
        2 => arb_rotation().prop_map(Op::Rotate),
        2 => arb_flip().prop_map(Op::Flip),
        2 => Just(Op::Balance),
        2 => Just(Op::Equalize),
        3 => (arb_direction(), -500i32..500i32).prop_map(|(dir, delta)| Op::Resize { dir, delta }),
        2 => (0usize..16, 0usize..6, prop_oneof![-1.0f32..2.0f32, Just(f32::NAN)]).prop_map(|(idx, divider_index, ratio)| Op::SetSplitDivider { idx, divider_index, ratio }),
        3 => (0usize..16, 0usize..16, arb_placement()).prop_map(|(src_idx, dst_idx, placement)| Op::Reposition { src_idx, dst_idx, placement }),
        2 => (any::<bool>(), 0usize..16).prop_map(|(use_explicit_node, idx)| Op::Close { use_explicit_node, idx }),
        3 => Just(Op::ToggleFloating),
        3 => Just(Op::ToggleFullscreen),
        3 => (0u8..6).prop_map(|name_idx| Op::FocusWorkspace { name_idx }),
        3 => (0u8..6).prop_map(|name_idx| Op::MoveToWorkspace { name_idx }),
        2 => arb_layout_selection().prop_map(Op::SetLayout),
        2 => (0u8..6).prop_map(|idx| Op::FocusMonitor { idx }),
        2 => (option::of(any::<bool>()), option::of(any::<bool>()), option::of(0u8..5))
            .prop_map(|(floating, focus, ws_idx)| Op::AddOneShotRule { floating, focus, ws_idx }),
        1 => Just(Op::ClearOneShotRules),
        1 => Just(Op::ToggleScheme),
        3 => Just(Op::ToggleMark),
        1 => Just(Op::ClearMark),
        3 => Just(Op::SwapWithMark),
        3 => Just(Op::MoveMarkToFocused),
        3 => arb_direction().prop_map(Op::OpenReceptacle),
        2 => Just(Op::CollapseToLeaf),
        2 => Just(Op::FocusMru),
        2 => Just(Op::VisualStart),
        3 => arb_direction().prop_map(Op::VisualMove),
        1 => Just(Op::VisualExit),
        2 => Just(Op::ResizeAutoEdge),
        2 => arb_direction().prop_map(Op::ResizeSelectEdge),
        2 => (arb_direction(), -200i32..200).prop_map(|(dir, delta)| Op::ResizePushEdge { dir, delta }),
        1 => Just(Op::ResizeExit),
        2 => (0i32..1600, 0i32..900, 10i32..800, 10i32..600)
            .prop_map(|(x, y, w, h)| Op::SelectMarquee { x, y, w, h }),
    ]
}

fn ws_name(idx: u8) -> String {
    match idx {
        0 => "1".to_string(),
        1 => "2".to_string(),
        2 => "3".to_string(),
        3 => "4".to_string(),
        4 => "adhoc-a".to_string(),
        _ => "adhoc-b".to_string(),
    }
}

fn monitor_name(idx: u8) -> String {
    match idx {
        0 => "DP-1".to_string(),
        1 => "DP-2".to_string(),
        2 => "eDP-1".to_string(),
        _ => "HDMI-A-1".to_string(),
    }
}

fn apply_op(state: &mut State, op: Op) {
    let monitor_ids: Vec<_> = state.monitors.keys().collect();
    let window_ids: Vec<_> = state.windows.keys().collect();
    let node_ids: Vec<_> = state.nodes.keys().collect();

    match op {
        Op::AddMonitor { name_idx, w, h } => {
            let name = monitor_name(name_idx);
            // Avoid duplicate output names if already connected.
            if !state.monitors.values().any(|m| m.output_name == name) {
                let x = (state.monitors.len() as i32) * 2000;
                let _ = state.on_monitor_added(
                    name,
                    Rect::new(x, 0, w, h),
                    Rect::new(x, 0, w, h.saturating_sub(24).max(1)),
                );
            }
        }
        Op::RemoveMonitor { idx } => {
            if !monitor_ids.is_empty() {
                let mid = monitor_ids[idx % monitor_ids.len()];
                state.apply_event(CoreEvent::MonitorRemoved { monitor_id: mid });
            }
        }
        Op::ResizeMonitor { idx, w, h } => {
            if !monitor_ids.is_empty() {
                let mid = monitor_ids[idx % monitor_ids.len()];
                let x = state.monitors[mid].geometry.x;
                state.apply_event(CoreEvent::MonitorGeometryChanged {
                    monitor_id: mid,
                    geometry: Rect::new(x, 0, w, h),
                    workarea: Rect::new(x, 0, w, h),
                });
            }
        }
        Op::WindowPending {
            app_idx,
            is_dialog,
            transient_idx,
        } => {
            let transient_for = transient_idx.and_then(|i| {
                if window_ids.is_empty() {
                    None
                } else {
                    Some(window_ids[i % window_ids.len()])
                }
            });
            let _ = state.on_window_pending(WindowMeta {
                app_id: Some(format!("app-{app_idx}")),
                window_type: if is_dialog {
                    WindowType::Dialog
                } else {
                    WindowType::Normal
                },
                transient_for,
                ..Default::default()
            });
        }
        Op::WindowActivate { idx } => {
            if !window_ids.is_empty() {
                let wid = window_ids[idx % window_ids.len()];
                state.apply_event(CoreEvent::WindowActivated { window_id: wid });
            }
        }
        Op::WindowUnmap { idx } => {
            if !window_ids.is_empty() {
                let wid = window_ids[idx % window_ids.len()];
                state.apply_event(CoreEvent::WindowUnmapped { window_id: wid });
            }
        }
        Op::PointerFocus { idx } => {
            if !window_ids.is_empty() {
                let wid = window_ids[idx % window_ids.len()];
                state.apply_event(CoreEvent::PointerFocusWindow { window_id: wid });
            }
        }
        Op::Focus(direction) => {
            let _ = state.apply_action(CoreAction::Focus { direction });
        }
        Op::SelectExtend(direction) => {
            let _ = state.apply_action(CoreAction::SelectExtend { direction });
        }
        Op::SelectShrink => {
            let _ = state.apply_action(CoreAction::SelectShrink);
        }
        Op::Preselect { dir, ratio } => {
            let _ = state.apply_action(CoreAction::Preselect {
                direction: dir,
                ratio,
                target: None,
            });
        }
        Op::PreselectCancel => {
            let _ = state.apply_action(CoreAction::PreselectCancel);
        }
        Op::InsertReceptacle => {
            let _ = state.apply_action(CoreAction::InsertReceptacle);
        }
        Op::KillReceptacles => {
            let _ = state.apply_action(CoreAction::KillReceptacles);
        }
        Op::Swap(target) => {
            let _ = state.apply_action(CoreAction::Swap {
                target,
                source: None,
            });
        }
        Op::Move(direction) => {
            let _ = state.apply_action(CoreAction::Move {
                direction,
                target: None,
            });
        }
        Op::Rotate(angle) => {
            let _ = state.apply_action(CoreAction::Rotate {
                angle,
                target: None,
            });
        }
        Op::Flip(axis) => {
            let _ = state.apply_action(CoreAction::Flip { axis, target: None });
        }
        Op::Balance => {
            let _ = state.apply_action(CoreAction::Balance { target: None });
        }
        Op::Equalize => {
            let _ = state.apply_action(CoreAction::Equalize { target: None });
        }
        Op::Resize { dir, delta } => {
            let _ = state.apply_action(CoreAction::Resize {
                direction: dir,
                delta_px: delta,
                target: None,
            });
        }
        Op::SetSplitDivider {
            idx,
            divider_index,
            ratio,
        } => {
            if !node_ids.is_empty() {
                let nid = node_ids[idx % node_ids.len()];
                let _ = state.apply_action(CoreAction::SetSplitDivider {
                    split_id: nid,
                    divider_index,
                    ratio,
                });
            }
        }
        Op::Reposition {
            src_idx,
            dst_idx,
            placement,
        } => {
            if !node_ids.is_empty() {
                let source = node_ids[src_idx % node_ids.len()];
                let target = node_ids[dst_idx % node_ids.len()];
                let _ = state.apply_action(CoreAction::RepositionNode {
                    source,
                    target,
                    placement,
                });
            }
        }
        Op::Close {
            use_explicit_node,
            idx,
        } => {
            let target = if use_explicit_node && !node_ids.is_empty() {
                Some(NodeSelector::Node(node_ids[idx % node_ids.len()]))
            } else {
                None
            };
            let _ = state.apply_action(CoreAction::Close { target });
        }
        Op::ToggleFloating => {
            let _ = state.apply_action(CoreAction::ToggleFloating { target: None });
        }
        Op::ToggleFullscreen => {
            let _ = state.apply_action(CoreAction::ToggleFullscreen { target: None });
        }
        Op::FocusWorkspace { name_idx } => {
            let _ = state.apply_action(CoreAction::FocusWorkspace {
                name: ws_name(name_idx),
            });
        }
        Op::MoveToWorkspace { name_idx } => {
            let _ = state.apply_action(CoreAction::MoveToWorkspace {
                name: ws_name(name_idx),
                target: None,
            });
        }
        Op::SetLayout(selection) => {
            let _ = state.apply_action(CoreAction::SetLayout { selection });
        }
        Op::FocusMonitor { idx } => {
            let target = match idx {
                0 => MonitorTarget::Next,
                1 => MonitorTarget::Prev,
                2 => MonitorTarget::Direction(Direction::East),
                3 => MonitorTarget::Direction(Direction::West),
                4 => MonitorTarget::Name("DP-1".to_string()),
                _ => MonitorTarget::Name("eDP-1".to_string()),
            };
            let _ = state.apply_action(CoreAction::FocusMonitor { target });
        }
        Op::AddOneShotRule {
            floating,
            focus,
            ws_idx,
        } => {
            let _ = state.apply_action(CoreAction::AddOneShotRule {
                rule: WindowRule {
                    matcher: RuleMatcher::default(),
                    action: RuleAction {
                        floating,
                        focus,
                        workspace: ws_idx.map(ws_name),
                        ..Default::default()
                    },
                    one_shot: true,
                },
            });
        }
        Op::ClearOneShotRules => {
            let _ = state.apply_action(CoreAction::ClearOneShotRules);
        }
        Op::ToggleScheme => {
            let mut cfg = state.config.clone();
            cfg.automatic_scheme = match cfg.automatic_scheme {
                AutomaticScheme::LongestSide => AutomaticScheme::Spiral,
                AutomaticScheme::Spiral => AutomaticScheme::LongestSide,
            };
            cfg.default_floating_size = Size::new(600, 400);
            state.apply_event(CoreEvent::ConfigUpdated {
                config: cfg,
                static_rules: state.static_rules.clone(),
            });
        }
        Op::ToggleMark => {
            let _ = state.apply_action(CoreAction::ToggleMark);
        }
        Op::ClearMark => {
            let _ = state.apply_action(CoreAction::ClearMark);
        }
        Op::SwapWithMark => {
            let _ = state.apply_action(CoreAction::SwapWithMark);
        }
        Op::MoveMarkToFocused => {
            let _ = state.apply_action(CoreAction::MoveMarkToFocused);
        }
        Op::OpenReceptacle(direction) => {
            let _ = state.apply_action(CoreAction::OpenReceptacle { direction });
        }
        Op::CollapseToLeaf => {
            let _ = state.apply_action(CoreAction::CollapseToLeaf);
        }
        Op::FocusMru => {
            let _ = state.apply_action(CoreAction::FocusMru);
        }
        Op::VisualStart => {
            let _ = state.apply_action(CoreAction::VisualStart);
        }
        Op::VisualMove(direction) => {
            let _ = state.apply_action(CoreAction::VisualMove { direction });
        }
        Op::VisualExit => {
            let _ = state.apply_action(CoreAction::VisualExit);
        }
        Op::ResizeAutoEdge => {
            let _ = state.apply_action(CoreAction::ResizeAutoEdge);
        }
        Op::ResizeSelectEdge(direction) => {
            let _ = state.apply_action(CoreAction::ResizeSelectEdge { direction });
        }
        Op::ResizePushEdge { dir, delta } => {
            let _ = state.apply_action(CoreAction::ResizePushEdge {
                direction: dir,
                delta_px: delta,
            });
        }
        Op::ResizeExit => {
            let _ = state.apply_action(CoreAction::ResizeExit);
        }
        Op::SelectMarquee { x, y, w, h } => {
            if let Some(mid) = state.focused_monitor
                && let Some(target) = state.select_marquee(mid, Rect::new(x, y, w, h))
            {
                let _ = state.apply_action(CoreAction::SetFocusTarget { target });
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn all_seven_invariants_hold_under_random_sequences(
        ops in collection::vec(arb_op(), 1..80)
    ) {
        let mut state = State::new(CoreConfig {
            inner_gap: 4,
            outer_gap: 8,
            border_width: 2,
            ..Default::default()
        });
        state.check_invariants().unwrap();

        for (step, op) in ops.into_iter().enumerate() {
            apply_op(&mut state, op.clone());
            if let Err(err) = state.check_invariants() {
                prop_assert!(false, "invariant failed at step {step} after {op:?}: {err}");
            }
        }
    }
}
