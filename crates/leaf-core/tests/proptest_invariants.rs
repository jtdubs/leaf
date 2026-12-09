//! Stateful `proptest` suite asserting all 7 core invariants across random mutation sequences.

use leaf_core::{
    AutomaticScheme, CoreAction, CoreConfig, CoreEvent, Direction, DropPlacement, FlipAxis,
    FloatingReorder, FocusDirection, LayoutSelection, MonitorTarget, NodeSelector, Rect,
    RotationAngle, RuleAction, RuleMatcher, Size, SplitDividerUpdate, State, SwapTarget,
    WindowMeta, WindowRule, WindowType,
};
use proptest::collection;
use proptest::option;
use proptest::prelude::*;

#[derive(Debug, Clone, Copy)]
enum TargetChoice {
    Focused,
    Node(usize),
    Window(usize),
}

#[derive(Debug, Clone)]
enum Op {
    AddMonitor {
        name_idx: u8,
        w: i32,
        h: i32,
        is_virtual: bool,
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
    InsertReceptacle,
    KillReceptacles,
    Swap {
        target: SwapTarget,
        source: TargetChoice,
    },
    Move {
        dir: Direction,
        target: TargetChoice,
    },
    Rotate {
        angle: RotationAngle,
        target: TargetChoice,
    },
    Flip {
        axis: FlipAxis,
        target: TargetChoice,
    },
    Balance {
        target: TargetChoice,
    },
    Equalize {
        target: TargetChoice,
    },
    Resize {
        dir: Direction,
        delta: i32,
        target: TargetChoice,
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
    MoveFloating {
        idx: usize,
        dx: i32,
        dy: i32,
    },
    SetFloatingRect {
        idx: usize,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    },
    Close {
        target: TargetChoice,
    },
    ToggleFloating {
        target: TargetChoice,
    },
    ToggleFullscreen {
        target: TargetChoice,
    },
    FocusWorkspace {
        name_idx: u8,
    },
    FocusWorkspaceNext,
    FocusWorkspacePrev,
    MoveToWorkspace {
        name_idx: u8,
        target: TargetChoice,
    },
    SetLayout(LayoutSelection),
    FocusMonitor {
        idx: u8,
    },
    AddOneShotRule {
        floating: Option<bool>,
        fullscreen: Option<bool>,
        focus: Option<bool>,
        ring: Option<bool>,
        hud: Option<bool>,
        ws_idx: Option<u8>,
        target_receptacle_idx: Option<usize>,
        floating_rect: Option<(i32, i32, i32, i32)>,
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
    RingToggle,
    RingToggleWindow {
        target: TargetChoice,
    },
    RingPrev,
    RingNext,
    HudToggle,
    HudToggleWindow {
        target: TargetChoice,
    },
    SetHudOutput {
        idx: usize,
        output_idx: u8,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    },
    WindowUrgencyChanged {
        idx: usize,
        urgent: bool,
    },
    WindowMetaUpdated {
        idx: usize,
        app_idx: u8,
        title_idx: u8,
    },
    WorkspacePreferredOutputUpdated {
        name_idx: u8,
        output_idx: Option<u8>,
    },
    RestoreLayout {
        target_ws_idx: Option<u8>,
        replace: bool,
    },
    FocusUrgent,
    MoveWorkspaceToOutput {
        idx: u8,
    },
    WindowSizeHintsChanged {
        idx: usize,
        min_w: i32,
        min_h: i32,
        max_w: i32,
        max_h: i32,
    },
    WindowAboveChanged {
        idx: usize,
        above: bool,
    },
    FloatingReorder {
        idx: usize,
        kind: u8,
        sibling_idx: usize,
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

fn arb_target_choice() -> impl Strategy<Value = TargetChoice> {
    prop_oneof![
        4 => Just(TargetChoice::Focused),
        1 => (0usize..16).prop_map(TargetChoice::Node),
        1 => (0usize..12).prop_map(TargetChoice::Window),
    ]
}

fn arb_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        2 => (0u8..4, 100i32..3840, 100i32..2160, any::<bool>()).prop_map(|(name_idx, w, h, is_virtual)| Op::AddMonitor { name_idx, w, h, is_virtual }),
        1 => (0usize..4).prop_map(|idx| Op::RemoveMonitor { idx }),
        1 => (0usize..4, 8i32..2560, 8i32..1440).prop_map(|(idx, w, h)| Op::ResizeMonitor { idx, w, h }),
        6 => (0u8..4, any::<bool>(), option::of(0usize..8)).prop_map(|(app_idx, is_dialog, transient_idx)| Op::WindowPending { app_idx, is_dialog, transient_idx }),
        6 => (0usize..12).prop_map(|idx| Op::WindowActivate { idx }),
        4 => (0usize..12).prop_map(|idx| Op::WindowUnmap { idx }),
        2 => (0usize..12).prop_map(|idx| Op::PointerFocus { idx }),
        5 => arb_focus_direction().prop_map(Op::Focus),
        4 => arb_direction().prop_map(Op::SelectExtend),
        3 => Just(Op::SelectShrink),
        3 => Just(Op::InsertReceptacle),
        2 => Just(Op::KillReceptacles),
        3 => (arb_swap_target(), arb_target_choice()).prop_map(|(target, source)| Op::Swap { target, source }),
        3 => (arb_direction(), arb_target_choice()).prop_map(|(dir, target)| Op::Move { dir, target }),
        2 => (arb_rotation(), arb_target_choice()).prop_map(|(angle, target)| Op::Rotate { angle, target }),
        2 => (arb_flip(), arb_target_choice()).prop_map(|(axis, target)| Op::Flip { axis, target }),
        2 => arb_target_choice().prop_map(|target| Op::Balance { target }),
        2 => arb_target_choice().prop_map(|target| Op::Equalize { target }),
        3 => (arb_direction(), -500i32..500i32, arb_target_choice()).prop_map(|(dir, delta, target)| Op::Resize { dir, delta, target }),
        2 => (0usize..16, 0usize..6, prop_oneof![-1.0f32..2.0f32, Just(f32::NAN)]).prop_map(|(idx, divider_index, ratio)| Op::SetSplitDivider { idx, divider_index, ratio }),
        3 => (0usize..16, 0usize..16, arb_placement()).prop_map(|(src_idx, dst_idx, placement)| Op::Reposition { src_idx, dst_idx, placement }),
        2 => (0usize..12, -1000i32..1000i32, -1000i32..1000i32).prop_map(|(idx, dx, dy)| Op::MoveFloating { idx, dx, dy }),
        2 => (0usize..12, -2000i32..2000i32, -2000i32..2000i32, -10i32..1600i32, -10i32..1200i32)
            .prop_map(|(idx, x, y, w, h)| Op::SetFloatingRect { idx, x, y, w, h }),
        2 => arb_target_choice().prop_map(|target| Op::Close { target }),
        3 => arb_target_choice().prop_map(|target| Op::ToggleFloating { target }),
        3 => arb_target_choice().prop_map(|target| Op::ToggleFullscreen { target }),
        3 => (0u8..6).prop_map(|name_idx| Op::FocusWorkspace { name_idx }),
        2 => Just(Op::FocusWorkspaceNext),
        2 => Just(Op::FocusWorkspacePrev),
        3 => (0u8..6, arb_target_choice()).prop_map(|(name_idx, target)| Op::MoveToWorkspace { name_idx, target }),
        2 => arb_layout_selection().prop_map(Op::SetLayout),
        2 => (0u8..6).prop_map(|idx| Op::FocusMonitor { idx }),
        2 => (
            option::of(any::<bool>()),
            option::of(any::<bool>()),
            option::of(any::<bool>()),
            option::of(any::<bool>()),
            option::of(any::<bool>()),
            option::of(0u8..5),
            option::of(0usize..16),
            option::of((0i32..800, 0i32..600, 1i32..800, 1i32..600)),
        )
            .prop_map(
                |(
                    floating,
                    fullscreen,
                    focus,
                    ring,
                    hud,
                    ws_idx,
                    target_receptacle_idx,
                    floating_rect,
                )| {
                    Op::AddOneShotRule {
                        floating,
                        fullscreen,
                        focus,
                        ring,
                        hud,
                        ws_idx,
                        target_receptacle_idx,
                        floating_rect,
                    }
                },
            ),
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
        3 => Just(Op::RingToggle),
        3 => arb_target_choice().prop_map(|target| Op::RingToggleWindow { target }),
        2 => Just(Op::RingPrev),
        2 => Just(Op::RingNext),
        3 => Just(Op::HudToggle),
        4 => arb_target_choice().prop_map(|target| Op::HudToggleWindow { target }),
        3 => (0usize..12, 0u8..4, -200i32..1600, -200i32..1000, -5i32..1000, -5i32..800)
            .prop_map(|(idx, output_idx, x, y, w, h)| Op::SetHudOutput {
                idx,
                output_idx,
                x,
                y,
                w,
                h,
            }),
        4 => (0usize..12, any::<bool>()).prop_map(|(idx, urgent)| Op::WindowUrgencyChanged { idx, urgent }),
        2 => (0usize..12, 0u8..4, 0u8..4)
            .prop_map(|(idx, app_idx, title_idx)| Op::WindowMetaUpdated { idx, app_idx, title_idx }),
        2 => (0u8..6, option::of(0u8..4))
            .prop_map(|(name_idx, output_idx)| Op::WorkspacePreferredOutputUpdated { name_idx, output_idx }),
        1 => (option::of(0u8..6), any::<bool>())
            .prop_map(|(target_ws_idx, replace)| Op::RestoreLayout { target_ws_idx, replace }),
        3 => Just(Op::FocusUrgent),
        3 => (0u8..6).prop_map(|idx| Op::MoveWorkspaceToOutput { idx }),
        2 => (0usize..12, 0i32..600, 0i32..400, 0i32..1200, 0i32..900)
            .prop_map(|(idx, min_w, min_h, max_w, max_h)| Op::WindowSizeHintsChanged {
                idx,
                min_w,
                min_h,
                max_w,
                max_h,
            }),
        4 => (0usize..12, any::<bool>()).prop_map(|(idx, above)| Op::WindowAboveChanged { idx, above }),
        4 => (0usize..12, 0u8..4, 0usize..12).prop_map(|(idx, kind, sibling_idx)| Op::FloatingReorder {
            idx,
            kind,
            sibling_idx,
        }),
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

fn resolve_choice(
    choice: TargetChoice,
    node_ids: &[leaf_core::NodeId],
    window_ids: &[leaf_core::WindowId],
) -> Option<NodeSelector> {
    match choice {
        TargetChoice::Focused => None,
        TargetChoice::Node(idx) if !node_ids.is_empty() => {
            Some(NodeSelector::Node(node_ids[idx % node_ids.len()]))
        }
        TargetChoice::Window(idx) if !window_ids.is_empty() => {
            Some(NodeSelector::Window(window_ids[idx % window_ids.len()]))
        }
        _ => None,
    }
}

fn apply_op(state: &mut State, op: Op) {
    let monitor_ids: Vec<_> = state.monitors.keys().collect();
    let window_ids: Vec<_> = state.windows.keys().collect();
    let node_ids: Vec<_> = state.nodes.keys().collect();

    match op {
        Op::AddMonitor {
            name_idx,
            w,
            h,
            is_virtual,
        } => {
            let name = if is_virtual {
                format!("VIRTUAL-{}", name_idx + 1)
            } else {
                monitor_name(name_idx)
            };
            // Avoid duplicate output names if already connected.
            if !state.monitors.values().any(|m| m.output_name == name) {
                let x = (state.monitors.len() as i32) * 2000;
                let geom = Rect::new(x, 0, w, h);
                let work = Rect::new(x, 0, w, h.saturating_sub(24).max(1));
                let (mid, _) = if is_virtual {
                    state.on_virtual_monitor_added(name, geom, work)
                } else {
                    state.on_monitor_added(name, geom, work)
                };
                assert_eq!(state.monitors[mid].is_virtual, is_virtual);
                if is_virtual {
                    assert_eq!(state.monitors[mid].device_name, None);
                }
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
        Op::InsertReceptacle => {
            let _ = state.apply_action(CoreAction::InsertReceptacle);
        }
        Op::KillReceptacles => {
            let _ = state.apply_action(CoreAction::KillReceptacles);
        }
        Op::Swap { target, source } => {
            let _ = state.apply_action(CoreAction::Swap {
                target,
                source: resolve_choice(source, &node_ids, &window_ids),
            });
        }
        Op::Move { dir, target } => {
            let _ = state.apply_action(CoreAction::Move {
                direction: dir,
                target: resolve_choice(target, &node_ids, &window_ids),
            });
        }
        Op::Rotate { angle, target } => {
            let _ = state.apply_action(CoreAction::Rotate {
                angle,
                target: resolve_choice(target, &node_ids, &window_ids),
            });
        }
        Op::Flip { axis, target } => {
            let _ = state.apply_action(CoreAction::Flip {
                axis,
                target: resolve_choice(target, &node_ids, &window_ids),
            });
        }
        Op::Balance { target } => {
            let _ = state.apply_action(CoreAction::Balance {
                target: resolve_choice(target, &node_ids, &window_ids),
            });
        }
        Op::Equalize { target } => {
            let _ = state.apply_action(CoreAction::Equalize {
                target: resolve_choice(target, &node_ids, &window_ids),
            });
        }
        Op::Resize { dir, delta, target } => {
            let _ = state.apply_action(CoreAction::Resize {
                direction: dir,
                delta_px: delta,
                target: resolve_choice(target, &node_ids, &window_ids),
            });
        }
        Op::SetSplitDivider {
            idx,
            divider_index,
            ratio,
        } => {
            if !node_ids.is_empty() {
                let nid = node_ids[idx % node_ids.len()];
                let _ = state.apply_action(CoreAction::SetSplitDividers {
                    primary: SplitDividerUpdate {
                        split_id: nid,
                        divider_index,
                        ratio,
                    },
                    secondary: None,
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
        Op::MoveFloating { idx, dx, dy } => {
            if !window_ids.is_empty() {
                let window_id = window_ids[idx % window_ids.len()];
                let _ = state.apply_action(CoreAction::MoveFloating { window_id, dx, dy });
            }
        }
        Op::SetFloatingRect { idx, x, y, w, h } => {
            if !window_ids.is_empty() {
                let window_id = window_ids[idx % window_ids.len()];
                let _ = state.apply_action(CoreAction::SetFloatingRect {
                    window_id,
                    rect: Rect::new(x, y, w, h),
                });
            }
        }
        Op::Close { target } => {
            let _ = state.apply_action(CoreAction::Close {
                target: resolve_choice(target, &node_ids, &window_ids),
            });
        }
        Op::ToggleFloating { target } => {
            let _ = state.apply_action(CoreAction::ToggleFloating {
                target: resolve_choice(target, &node_ids, &window_ids),
            });
        }
        Op::ToggleFullscreen { target } => {
            let _ = state.apply_action(CoreAction::ToggleFullscreen {
                target: resolve_choice(target, &node_ids, &window_ids),
            });
        }
        Op::FocusWorkspace { name_idx } => {
            let _ = state.apply_action(CoreAction::FocusWorkspace {
                name: ws_name(name_idx),
            });
        }
        Op::FocusWorkspaceNext => {
            let _ = state.apply_action(CoreAction::FocusWorkspaceNext);
        }
        Op::FocusWorkspacePrev => {
            let _ = state.apply_action(CoreAction::FocusWorkspacePrev);
        }
        Op::MoveToWorkspace { name_idx, target } => {
            let _ = state.apply_action(CoreAction::MoveToWorkspace {
                name: ws_name(name_idx),
                target: resolve_choice(target, &node_ids, &window_ids),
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
            fullscreen,
            focus,
            ring,
            hud,
            ws_idx,
            target_receptacle_idx,
            floating_rect,
        } => {
            let target_receptacle = target_receptacle_idx.and_then(|idx| {
                let recs: Vec<_> = state
                    .nodes
                    .iter()
                    .filter_map(|(nid, n)| n.is_receptacle().then_some(nid))
                    .collect();
                if !recs.is_empty() {
                    Some(recs[idx % recs.len()])
                } else if !node_ids.is_empty() {
                    Some(node_ids[idx % node_ids.len()])
                } else {
                    None
                }
            });
            let _ = state.apply_action(CoreAction::AddOneShotRule {
                rule: WindowRule {
                    matcher: RuleMatcher::default(),
                    action: RuleAction {
                        floating,
                        fullscreen,
                        focus,
                        ring,
                        hud,
                        workspace: ws_idx.map(ws_name),
                        target_receptacle,
                        floating_rect: floating_rect.map(|(x, y, w, h)| Rect::new(x, y, w, h)),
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
                static_rules: state.static_rules().to_vec(),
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
        Op::RingToggle => {
            let _ = state.apply_action(CoreAction::RingToggle);
        }
        Op::RingToggleWindow { target } => {
            let _ = state.apply_action(CoreAction::RingToggleWindow {
                target: resolve_choice(target, &node_ids, &window_ids),
            });
        }
        Op::RingPrev => {
            let _ = state.apply_action(CoreAction::RingPrev);
        }
        Op::RingNext => {
            let _ = state.apply_action(CoreAction::RingNext);
        }
        Op::HudToggle => {
            let _ = state.apply_action(CoreAction::HudToggle);
        }
        Op::HudToggleWindow { target } => {
            let _ = state.apply_action(CoreAction::HudToggleWindow {
                target: resolve_choice(target, &node_ids, &window_ids),
            });
        }
        Op::SetHudOutput {
            idx,
            output_idx,
            x,
            y,
            w,
            h,
        } => {
            if !window_ids.is_empty() {
                let window_id = window_ids[idx % window_ids.len()];
                let _ = state.apply_action(CoreAction::SetHudOutput {
                    window_id,
                    output_name: monitor_name(output_idx),
                    rect: Rect::new(x, y, w, h),
                });
            }
        }
        Op::WindowUrgencyChanged { idx, urgent } => {
            if !window_ids.is_empty() {
                let wid = window_ids[idx % window_ids.len()];
                state.apply_event(CoreEvent::WindowUrgencyChanged {
                    window_id: wid,
                    urgent,
                });
            }
        }
        Op::WindowMetaUpdated {
            idx,
            app_idx,
            title_idx,
        } => {
            if !window_ids.is_empty() {
                let wid = window_ids[idx % window_ids.len()];
                let mut meta = state.windows[wid].meta.clone();
                meta.app_id = Some(format!("app-{app_idx}"));
                meta.title = Some(format!("title-{title_idx}"));
                state.apply_event(CoreEvent::WindowMetaUpdated {
                    window_id: wid,
                    meta,
                });
            }
        }
        Op::WorkspacePreferredOutputUpdated {
            name_idx,
            output_idx,
        } => {
            state.apply_event(CoreEvent::WorkspacePreferredOutputUpdated {
                name: ws_name(name_idx),
                preferred_output: output_idx.map(monitor_name),
            });
        }
        Op::RestoreLayout {
            target_ws_idx,
            replace,
        } => {
            let active_ws_name = state.workspaces[state.active_or_fallback_workspace()]
                .name
                .clone();
            if let Ok(tpl) = state.export_layout(Some(&active_ws_name)) {
                let target_ws = target_ws_idx.map(ws_name);
                let _ = state.restore_layout(&tpl, target_ws.as_deref(), replace);
            }
        }
        Op::FocusUrgent => {
            let _ = state.apply_action(CoreAction::FocusUrgent);
        }
        Op::MoveWorkspaceToOutput { idx } => {
            let target = match idx {
                0 => MonitorTarget::Next,
                1 => MonitorTarget::Prev,
                2 => MonitorTarget::Direction(Direction::East),
                3 => MonitorTarget::Direction(Direction::West),
                _ => MonitorTarget::Name(monitor_name(idx - 4)),
            };
            let _ = state.apply_action(CoreAction::MoveWorkspaceToOutput { target });
        }
        Op::WindowSizeHintsChanged {
            idx,
            min_w,
            min_h,
            max_w,
            max_h,
        } => {
            if !window_ids.is_empty() {
                let wid = window_ids[idx % window_ids.len()];
                state.apply_event(CoreEvent::WindowSizeHintsChanged {
                    window_id: wid,
                    min_size: Some(Size::new(min_w, min_h)),
                    max_size: Some(Size::new(max_w, max_h)),
                });
            }
        }
        Op::WindowAboveChanged { idx, above } => {
            if !window_ids.is_empty() {
                let wid = window_ids[idx % window_ids.len()];
                state.apply_event(CoreEvent::WindowAboveChanged {
                    window_id: wid,
                    above,
                });
            }
        }
        Op::FloatingReorder {
            idx,
            kind,
            sibling_idx,
        } => {
            if !window_ids.is_empty() {
                let wid = window_ids[idx % window_ids.len()];
                let sib = window_ids[sibling_idx % window_ids.len()];
                let reorder = match kind {
                    0 => FloatingReorder::Top,
                    1 => FloatingReorder::Bottom,
                    2 => FloatingReorder::Above(sib),
                    _ => FloatingReorder::Below(sib),
                };
                state.apply_event(CoreEvent::FloatingReorder {
                    window_id: wid,
                    reorder,
                });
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

    #[test]
    fn layout_generation_cache_matches_uncached_compute_layout(
        ops in collection::vec(arb_op(), 1..80)
    ) {
        use std::collections::HashMap;
        use leaf_core::{MonitorId, WorkspaceLayout, compute_layout};

        let mut state = State::new(CoreConfig {
            inner_gap: 4,
            outer_gap: 8,
            border_width: 2,
            ..Default::default()
        });
        let mut cached_gen = state.layout_generation();
        let mut cache: HashMap<MonitorId, WorkspaceLayout> = HashMap::new();

        for (step, op) in ops.into_iter().enumerate() {
            let prev_gen = state.layout_generation();
            apply_op(&mut state, op.clone());

            // Also exercise combined H+V SetSplitDividers whenever >= 2 splits exist.
            let split_ids: Vec<_> = state
                .nodes
                .iter()
                .filter_map(|(nid, n)| n.is_split().then_some(nid))
                .collect();
            if split_ids.len() >= 2 {
                let _ = state.apply_action(CoreAction::SetSplitDividers {
                    primary: SplitDividerUpdate {
                        split_id: split_ids[0],
                        divider_index: 0,
                        ratio: 0.35,
                    },
                    secondary: Some(SplitDividerUpdate {
                        split_id: split_ids[1],
                        divider_index: 0,
                        ratio: 0.65,
                    }),
                });
            }

            let cur_gen = state.layout_generation();
            prop_assert!(
                cur_gen >= prev_gen,
                "layout_generation decreased at step {step}: {prev_gen} -> {cur_gen}"
            );
            if cur_gen != cached_gen {
                cache.clear();
                cached_gen = cur_gen;
            }

            for mid in state.monitors.keys() {
                let uncached = compute_layout(&state, mid).unwrap();
                let cached = cache
                    .entry(mid)
                    .or_insert_with(|| compute_layout(&state, mid).unwrap());
                prop_assert_eq!(
                    cached,
                    &uncached,
                    "stale layout cache at step {} after {:?} (gen={})",
                    step,
                    op,
                    cur_gen
                );
            }
        }
    }
}
