//! Keybinding block and `ShellAction` KDL node parsers.

use kdl::KdlNode;
use leaf_core::{
    CoreAction, Direction, FlipAxis, FocusDirection, LayoutSelection, MonitorTarget, RotationAngle,
    SwapTarget,
};
use leaf_ipc::{ShellAction, XkbLayoutTarget};

use crate::schema::{KeyChord, Keybind};
use crate::validate::LocatedSpan;

use super::{
    ParseCtx, entry_as_bool, entry_as_f64, entry_as_i32, entry_as_str, expect_children,
    expect_no_args, expect_single_str, parse_direction, parse_focus_direction, parse_string_args,
    positional_entries,
};

pub(super) fn parse_binds_block(
    node: &KdlNode,
    ctx: &mut ParseCtx,
) -> (Vec<Keybind>, Vec<LocatedSpan>) {
    let Some(children) = expect_children(node, node.name().value(), ctx) else {
        return (Vec::new(), Vec::new());
    };
    let mut binds = Vec::new();
    let mut spans = Vec::new();

    for bind_node in children.nodes() {
        let raw_chord = bind_node.name().value();
        let chord = match KeyChord::parse(raw_chord) {
            Ok(c) => c,
            Err(err) => {
                ctx.error(
                    err.to_string(),
                    "invalid keybinding chord",
                    bind_node.span(),
                );
                continue;
            }
        };

        let mut allow_when_locked = false;
        let mut allow_when_inhibited = false;
        let mut repeat = false;
        for entry in bind_node.entries() {
            match entry.name().map(|n| n.value()) {
                Some("allow-when-locked") => {
                    if let Some(b) = entry_as_bool(entry, ctx) {
                        allow_when_locked = b;
                    }
                }
                Some("allow-when-inhibited") => {
                    if let Some(b) = entry_as_bool(entry, ctx) {
                        allow_when_inhibited = b;
                    }
                }
                Some("repeat") => {
                    if let Some(b) = entry_as_bool(entry, ctx) {
                        repeat = b;
                    }
                }
                Some(other) => ctx.error(
                    format!("unknown property '{other}' on keybinding '{raw_chord}'"),
                    "unknown keybinding property",
                    entry.span(),
                ),
                None => ctx.error(
                    format!("unexpected positional argument on keybinding '{raw_chord}'"),
                    "unexpected argument",
                    entry.span(),
                ),
            }
        }

        if let Some(action) = parse_single_action_block(bind_node, raw_chord, ctx) {
            binds.push(Keybind {
                chord,
                action,
                allow_when_locked,
                allow_when_inhibited,
                repeat,
            });
            spans.push(ctx.loc(bind_node.span()));
        }
    }

    (binds, spans)
}

pub(super) fn parse_single_action_block(
    node: &KdlNode,
    context_name: &str,
    ctx: &mut ParseCtx,
) -> Option<ShellAction> {
    let children = expect_children(node, context_name, ctx)?;
    let nodes = children.nodes();
    if nodes.len() != 1 {
        ctx.error(
            format!(
                "`{context_name}` must contain exactly one action (found {})",
                nodes.len()
            ),
            "expected a single action",
            node.span(),
        );
        return None;
    }
    parse_action_node(&nodes[0], ctx)
}

fn parse_zero_arg_action(name: &str) -> Option<ShellAction> {
    let action = match name {
        "close-window" => ShellAction::Core(CoreAction::Close { target: None }),
        "toggle-fullscreen" => ShellAction::Core(CoreAction::ToggleFullscreen { target: None }),
        "toggle-monocle" => ShellAction::Core(CoreAction::SetLayout {
            selection: LayoutSelection::Toggle,
        }),
        "toggle-floating" => ShellAction::Core(CoreAction::ToggleFloating { target: None }),
        "focus-layer-toggle" => ShellAction::Core(CoreAction::Focus {
            direction: FocusDirection::ToggleLayer,
        }),
        "reload-config" => ShellAction::ReloadConfig,
        "exit" => ShellAction::Exit,
        "focus-parent" => ShellAction::Core(CoreAction::Focus {
            direction: FocusDirection::Parent,
        }),
        "focus-child" => ShellAction::Core(CoreAction::Focus {
            direction: FocusDirection::Child,
        }),
        "select-shrink" => ShellAction::Core(CoreAction::SelectShrink),
        "preselect-cancel" => ShellAction::Core(CoreAction::PreselectCancel),
        "insert-receptacle" => ShellAction::Core(CoreAction::InsertReceptacle),
        "kill-receptacles" => ShellAction::Core(CoreAction::KillReceptacles),
        "balance" => ShellAction::Core(CoreAction::Balance { target: None }),
        "equalize" => ShellAction::Core(CoreAction::Equalize { target: None }),
        "toggle-mark" => ShellAction::Core(CoreAction::ToggleMark),
        "clear-mark" => ShellAction::Core(CoreAction::ClearMark),
        "swap-mark" => ShellAction::Core(CoreAction::SwapWithMark),
        "move-mark" => ShellAction::Core(CoreAction::MoveMarkToFocused),
        "collapse-to-leaf" => ShellAction::Core(CoreAction::CollapseToLeaf),
        "focus-mru" => ShellAction::Core(CoreAction::FocusMru),
        "focus-urgent" => ShellAction::Core(CoreAction::FocusUrgent),
        "visual-start" => ShellAction::Core(CoreAction::VisualStart),
        "visual-exit" => ShellAction::Core(CoreAction::VisualExit),
        "resize-auto-edge" => ShellAction::Core(CoreAction::ResizeAutoEdge),
        "resize-exit" => ShellAction::Core(CoreAction::ResizeExit),
        "latch-normal" => ShellAction::LatchNormal,
        "step-back-mode" => ShellAction::StepBackMode,
        "scratchpad-move" => ShellAction::Core(CoreAction::ScratchpadMove { target: None }),
        "scratchpad-toggle" => ShellAction::Core(CoreAction::ScratchpadToggle),
        "workspace-next" | "focus-workspace-next" => {
            ShellAction::Core(CoreAction::FocusWorkspaceNext)
        }
        "workspace-prev" | "focus-workspace-prev" => {
            ShellAction::Core(CoreAction::FocusWorkspacePrev)
        }
        _ => return None,
    };
    Some(action)
}

fn expect_single_direction(node: &KdlNode, label: &str, ctx: &mut ParseCtx) -> Option<Direction> {
    let (s, span) = expect_single_str(node, ctx)?;
    match parse_direction(s) {
        Some(dir) => Some(dir),
        None => {
            ctx.error_with_help(
                format!("unknown {label} direction '{s}'"),
                "invalid direction",
                span,
                "expected \"west\", \"south\", \"north\", or \"east\"",
            );
            None
        }
    }
}

fn parse_direction_and_delta(
    node: &KdlNode,
    label: &str,
    ctx: &mut ParseCtx,
) -> Option<(Direction, i32)> {
    let pos = positional_entries(node, ctx);
    if pos.len() != 2 {
        ctx.error(
            format!("`{label}` expects `<direction> <delta-px>`"),
            "expected 2 arguments",
            node.span(),
        );
        return None;
    }
    let dir_str = entry_as_str(pos[0], ctx)?;
    let Some(direction) = parse_direction(dir_str) else {
        ctx.error_with_help(
            format!("unknown {label} direction '{dir_str}'"),
            "invalid direction",
            pos[0].span(),
            "expected \"west\", \"south\", \"north\", or \"east\"",
        );
        return None;
    };
    let delta_px = entry_as_i32(pos[1], ctx)?;
    Some((direction, delta_px))
}

fn parse_action_node(node: &KdlNode, ctx: &mut ParseCtx) -> Option<ShellAction> {
    let name = node.name().value();
    if let Some(action) = parse_zero_arg_action(name) {
        expect_no_args(node, ctx);
        return Some(action);
    }

    match name {
        "spawn" => {
            let argv = parse_string_args(node, "spawn", ctx);
            let loc = ctx.loc(node.span());
            ctx.spans.spawns.push((argv.clone(), loc));
            Some(ShellAction::Spawn { argv })
        }
        "set-layout" => {
            let (s, span) = expect_single_str(node, ctx)?;
            let selection = match s {
                "tiled" => LayoutSelection::Tiled,
                "monocle" => LayoutSelection::Monocle,
                "toggle" => LayoutSelection::Toggle,
                _ => {
                    ctx.error_with_help(
                        format!("unknown layout '{s}'"),
                        "invalid layout",
                        span,
                        "expected \"tiled\", \"monocle\", or \"toggle\"",
                    );
                    return None;
                }
            };
            Some(ShellAction::Core(CoreAction::SetLayout { selection }))
        }
        "enter-mode" => {
            let (name, span) = expect_single_str(node, ctx)?;
            let loc = ctx.loc(span);
            ctx.spans.mode_references.push((name.to_string(), loc));
            Some(ShellAction::EnterMode {
                name: name.to_string(),
            })
        }
        "output-enable" => {
            let (name, span) = expect_single_str(node, ctx)?;
            let loc = ctx.loc(span);
            ctx.spans
                .non_empty_action_args
                .push(("output-enable", name.to_string(), loc));
            Some(ShellAction::OutputEnable {
                name: name.to_string(),
            })
        }
        "output-disable" => {
            let (name, span) = expect_single_str(node, ctx)?;
            let loc = ctx.loc(span);
            ctx.spans
                .non_empty_action_args
                .push(("output-disable", name.to_string(), loc));
            Some(ShellAction::OutputDisable {
                name: name.to_string(),
            })
        }
        "output-mirror" => {
            let pos = positional_entries(node, ctx);
            if pos.len() != 2 {
                ctx.error(
                    "`output-mirror` expects `<output> <source|off>`",
                    "expected 2 arguments",
                    node.span(),
                );
                return None;
            }
            let output = entry_as_str(pos[0], ctx)?;
            let source_raw = entry_as_str(pos[1], ctx)?;
            let out_loc = ctx.loc(pos[0].span());
            ctx.spans
                .non_empty_action_args
                .push(("output-mirror", output.to_string(), out_loc));
            let source = if source_raw == "off" {
                None
            } else {
                let src_loc = ctx.loc(pos[1].span());
                ctx.spans.non_empty_action_args.push((
                    "output-mirror",
                    source_raw.to_string(),
                    src_loc,
                ));
                Some(source_raw.to_string())
            };
            Some(ShellAction::OutputMirror {
                output: output.to_string(),
                source,
            })
        }
        "focus-direction" => {
            let dir = match expect_single_direction(node, "focus", ctx)? {
                Direction::North => FocusDirection::North,
                Direction::South => FocusDirection::South,
                Direction::East => FocusDirection::East,
                Direction::West => FocusDirection::West,
            };
            Some(ShellAction::Core(CoreAction::Focus { direction: dir }))
        }
        "focus" => {
            let (s, span) = expect_single_str(node, ctx)?;
            let direction = match parse_focus_direction(s) {
                Some(d) => d,
                None => {
                    ctx.error_with_help(
                        format!("unknown focus target '{s}'"),
                        "invalid focus target",
                        span,
                        "expected west, south, north, east, next, prev, parent, child, tiled, floating, or toggle-layer",
                    );
                    return None;
                }
            };
            Some(ShellAction::Core(CoreAction::Focus { direction }))
        }
        "select-extend" => {
            let direction = expect_single_direction(node, "select-extend", ctx)?;
            Some(ShellAction::Core(CoreAction::SelectExtend { direction }))
        }
        "preselect" => {
            let mut dir: Option<Direction> = None;
            let mut ratio: Option<f32> = None;
            for entry in node.entries() {
                match entry.name().map(|n| n.value()) {
                    None => {
                        if dir.is_some() {
                            ctx.error(
                                "`preselect` accepts only one positional direction argument",
                                "extra positional argument",
                                entry.span(),
                            );
                        } else if let Some(s) = entry_as_str(entry, ctx) {
                            match parse_direction(s) {
                                Some(d) => dir = Some(d),
                                None => ctx.error(
                                    format!("unknown preselect direction '{s}'"),
                                    "expected west, south, north, or east",
                                    entry.span(),
                                ),
                            }
                        }
                    }
                    Some("ratio") => {
                        if let Some(r) = entry_as_f64(entry, ctx) {
                            let r32 = r as f32;
                            ratio = Some(r32);
                            let loc = ctx.loc(entry.span());
                            ctx.spans.preselect_ratios.push((r32, loc));
                        }
                    }
                    Some(other) => ctx.error(
                        format!("unknown property '{other}' on `preselect`"),
                        "unknown property",
                        entry.span(),
                    ),
                }
            }
            let Some(direction) = dir else {
                ctx.error(
                    "`preselect` requires a direction argument",
                    "missing direction",
                    node.span(),
                );
                return None;
            };
            Some(ShellAction::Core(CoreAction::Preselect {
                direction,
                ratio,
                target: None,
            }))
        }
        "swap" => {
            let (s, span) = expect_single_str(node, ctx)?;
            let target = match s {
                "biggest" => SwapTarget::Biggest,
                "last" => SwapTarget::Last,
                _ => match parse_direction(s) {
                    Some(d) => SwapTarget::Direction(d),
                    None => {
                        ctx.error_with_help(
                            format!("unknown swap target '{s}'"),
                            "invalid swap target",
                            span,
                            "expected west, south, north, east, biggest, or last",
                        );
                        return None;
                    }
                },
            };
            Some(ShellAction::Core(CoreAction::Swap {
                target,
                source: None,
            }))
        }
        "move" => {
            let direction = expect_single_direction(node, "move", ctx)?;
            Some(ShellAction::Core(CoreAction::Move {
                direction,
                target: None,
            }))
        }
        "rotate" => {
            let pos = positional_entries(node, ctx);
            if pos.len() != 1 {
                ctx.error(
                    "`rotate` expects a single angle argument (90, 180, or 270)",
                    "expected 1 argument",
                    node.span(),
                );
                return None;
            }
            let entry = pos[0];
            let angle = if let Some(n) = entry.value().as_integer() {
                match n {
                    90 => Some(RotationAngle::Deg90),
                    180 => Some(RotationAngle::Deg180),
                    270 => Some(RotationAngle::Deg270),
                    _ => None,
                }
            } else if let Some(s) = entry.value().as_string() {
                match s {
                    "90" => Some(RotationAngle::Deg90),
                    "180" => Some(RotationAngle::Deg180),
                    "270" => Some(RotationAngle::Deg270),
                    _ => None,
                }
            } else {
                None
            };
            match angle {
                Some(angle) => Some(ShellAction::Core(CoreAction::Rotate {
                    angle,
                    target: None,
                })),
                None => {
                    ctx.error(
                        "invalid rotation angle: expected 90, 180, or 270",
                        "expected 90, 180, or 270",
                        entry.span(),
                    );
                    None
                }
            }
        }
        "flip" => {
            let (s, span) = expect_single_str(node, ctx)?;
            let axis = match s {
                "horizontal" => FlipAxis::Horizontal,
                "vertical" => FlipAxis::Vertical,
                _ => {
                    ctx.error_with_help(
                        format!("unknown flip axis '{s}'"),
                        "invalid flip axis",
                        span,
                        "expected \"horizontal\" or \"vertical\"",
                    );
                    return None;
                }
            };
            Some(ShellAction::Core(CoreAction::Flip { axis, target: None }))
        }
        "resize" => {
            let (direction, delta_px) = parse_direction_and_delta(node, "resize", ctx)?;
            Some(ShellAction::Core(CoreAction::Resize {
                direction,
                delta_px,
                target: None,
            }))
        }
        "workspace" => {
            let (name, span) = expect_single_str(node, ctx)?;
            let loc = ctx.loc(span);
            ctx.spans
                .non_empty_action_args
                .push(("workspace", name.to_string(), loc));
            Some(ShellAction::Core(CoreAction::FocusWorkspace {
                name: name.to_string(),
            }))
        }
        "move-to-workspace" => {
            let (name, span) = expect_single_str(node, ctx)?;
            let loc = ctx.loc(span);
            ctx.spans
                .non_empty_action_args
                .push(("move-to-workspace", name.to_string(), loc));
            Some(ShellAction::Core(CoreAction::MoveToWorkspace {
                name: name.to_string(),
                target: None,
            }))
        }
        "focus-monitor" => {
            let target = parse_monitor_target_node(node, "focus-monitor", ctx)?;
            Some(ShellAction::Core(CoreAction::FocusMonitor { target }))
        }
        "move-workspace-to-output" => {
            let target = parse_monitor_target_node(node, "move-workspace-to-output", ctx)?;
            Some(ShellAction::Core(CoreAction::MoveWorkspaceToOutput {
                target,
            }))
        }
        "open-receptacle" => {
            let direction = expect_single_direction(node, "open-receptacle", ctx)?;
            Some(ShellAction::Core(CoreAction::OpenReceptacle { direction }))
        }
        "visual-move" => {
            let direction = expect_single_direction(node, "visual-move", ctx)?;
            Some(ShellAction::Core(CoreAction::VisualMove { direction }))
        }
        "resize-select-edge" => {
            let direction = expect_single_direction(node, "resize-select-edge", ctx)?;
            Some(ShellAction::Core(CoreAction::ResizeSelectEdge {
                direction,
            }))
        }
        "resize-push-edge" => {
            let (direction, delta_px) = parse_direction_and_delta(node, "resize-push-edge", ctx)?;
            Some(ShellAction::Core(CoreAction::ResizePushEdge {
                direction,
                delta_px,
            }))
        }
        "switch-xkb-layout" => {
            let pos = positional_entries(node, ctx);
            if pos.len() != 1 {
                ctx.error(
                    "`switch-xkb-layout` expects a single target (\"next\", \"prev\", or a 0-based layout index)",
                    "expected 1 argument",
                    node.span(),
                );
                return None;
            }
            let entry = pos[0];
            let target = if let Some(n) = entry.value().as_integer() {
                u32::try_from(n).ok().map(XkbLayoutTarget::Index)
            } else if let Some(s) = entry.value().as_string() {
                match s {
                    "next" => Some(XkbLayoutTarget::Next),
                    "prev" => Some(XkbLayoutTarget::Prev),
                    other => other.parse::<u32>().ok().map(XkbLayoutTarget::Index),
                }
            } else {
                None
            };
            match target {
                Some(target) => Some(ShellAction::SwitchXkbLayout { target }),
                None => {
                    ctx.error_with_help(
                        "invalid switch-xkb-layout target",
                        "invalid XKB layout target",
                        entry.span(),
                        "expected \"next\", \"prev\", or a non-negative 0-based layout index (e.g. 0, 1)",
                    );
                    None
                }
            }
        }
        "scratchpad-show" => {
            let pos = positional_entries(node, ctx);
            match pos.as_slice() {
                [] => Some(ShellAction::Core(CoreAction::ScratchpadShow {
                    index: None,
                })),
                [entry] => match entry
                    .value()
                    .as_integer()
                    .and_then(|n| usize::try_from(n).ok())
                {
                    Some(index) => Some(ShellAction::Core(CoreAction::ScratchpadShow {
                        index: Some(index),
                    })),
                    None => {
                        ctx.error_with_help(
                            "invalid scratchpad-show index",
                            "expected non-negative integer index",
                            entry.span(),
                            "pass a 0-based scratchpad index (e.g. 0, 1) or omit the argument",
                        );
                        None
                    }
                },
                _ => {
                    ctx.error(
                        "`scratchpad-show` expects at most 1 optional index argument",
                        "too many arguments",
                        node.span(),
                    );
                    None
                }
            }
        }
        other => {
            ctx.error(
                format!("unknown action '{other}'"),
                "unknown action",
                node.span(),
            );
            None
        }
    }
}

fn parse_monitor_target_node(
    node: &KdlNode,
    action_name: &str,
    ctx: &mut ParseCtx,
) -> Option<MonitorTarget> {
    let mut target = None;
    for entry in node.entries() {
        match entry.name().map(|n| n.value()) {
            None => {
                if target.is_some() {
                    ctx.error(
                        format!("`{action_name}` accepts only one target"),
                        "extra target argument",
                        entry.span(),
                    );
                } else if let Some(s) = entry_as_str(entry, ctx) {
                    target = match s {
                        "next" => Some(MonitorTarget::Next),
                        "prev" => Some(MonitorTarget::Prev),
                        _ => match parse_direction(s) {
                            Some(d) => Some(MonitorTarget::Direction(d)),
                            None => Some(MonitorTarget::Name(s.to_string())),
                        },
                    };
                }
            }
            Some("name") => {
                if target.is_some() {
                    ctx.error(
                        format!("`{action_name}` accepts only one target"),
                        "duplicate target",
                        entry.span(),
                    );
                } else if let Some(s) = entry_as_str(entry, ctx) {
                    target = Some(MonitorTarget::Name(s.to_string()));
                }
            }
            Some(other) => ctx.error(
                format!("unknown property '{other}' on `{action_name}`"),
                "unknown property",
                entry.span(),
            ),
        }
    }
    if target.is_none() {
        ctx.error(
            format!("`{action_name}` requires a direction, \"next\", \"prev\", or output name"),
            "missing monitor target",
            node.span(),
        );
    }
    target
}
