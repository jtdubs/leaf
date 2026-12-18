//! Top-level KDL configuration block parsers (`general`, `theme`, `cursor`, `input`,
//! `output`, `workspace`, `switches`, `window-rule`, and `mode`).

use std::collections::BTreeMap;

use kdl::KdlNode;
use leaf_core::{
    AutomaticScheme, InhibitIdleRule, MonocleCycleAxis, Point, Rect, RuleAction, RuleMatcher,
    WindowBorder, WindowRule,
};
use miette::SourceSpan;

use crate::schema::{
    AccelProfile, ClickMethod, CursorConfig, DeviceInputMatcher, DeviceInputOverrides,
    DeviceInputRule, GeneralConfig, GesturesConfig, InputConfig, InputDeviceType, Keybind,
    KeyboardConfig, Modifier, OutputConfig, OutputDeviceMatch, OutputMode, OutputTarget,
    OutputTransform, PointerConfig, ScrollMethod, SwipeBinding, SwipeDirection, SwitchConfig,
    TabletConfig, TapButtonMap, ThemeConfig, TouchConfig, TouchpadConfig, VrrMode, WarpCursorMode,
    WorkspaceConfig, XWaylandConfig, XWaylandScale,
};
use crate::validate::{
    DeviceInputSpans, GestureSwipeSpans, LocatedSpan, OutputSpans, WindowRuleSpans,
};

use super::actions::{parse_binds_block, parse_single_action_block};
use super::{
    ParseCtx, entry_as_bool, entry_as_f64, entry_as_i32, entry_as_str, expect_children,
    expect_no_args, expect_single_bool, expect_single_color, expect_single_f64, expect_single_i32,
    expect_single_i64, expect_single_str, parse_size_node, parse_window_type, positional_entries,
};

pub(super) struct ParsedMode {
    pub(super) name: String,
    pub(super) one_shot: Option<bool>,
    pub(super) binds: Vec<Keybind>,
    pub(super) bind_spans: Vec<LocatedSpan>,
}

pub(super) fn parse_general(node: &KdlNode, general: &mut GeneralConfig, ctx: &mut ParseCtx) {
    expect_no_args(node, ctx);
    let Some(children) = expect_children(node, "general", ctx) else {
        return;
    };
    for child in children.nodes() {
        match child.name().value() {
            "focus-follows-mouse" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    general.focus_follows_mouse = v;
                }
            }
            "warp-cursor" => {
                if let Some((s, span)) = expect_single_str(child, ctx) {
                    match WarpCursorMode::parse(s) {
                        Some(mode) => general.warp_cursor = mode,
                        None => ctx.error_with_help(
                            format!("unknown warp-cursor mode '{s}'"),
                            "invalid warp-cursor mode",
                            span,
                            "expected \"none\", \"monitor\", or \"window\"",
                        ),
                    }
                }
            }
            "floating-modifier" => {
                if let Some((s, span)) = expect_single_str(child, ctx) {
                    match Modifier::parse(s) {
                        Some(m) => general.floating_modifier = m,
                        None => ctx.error_with_help(
                            format!("unknown floating-modifier '{s}'"),
                            "unknown modifier",
                            span,
                            "expected one of: Mod4, Super, Logo, Mod1, Alt, Ctrl, Control, Shift",
                        ),
                    }
                }
            }
            "quasi-modifier" => {
                if let Some((s, span)) = expect_single_str(child, ctx) {
                    if s.eq_ignore_ascii_case("none") {
                        general.quasi_modifier = None;
                    } else {
                        match Modifier::parse(s) {
                            Some(m) => general.quasi_modifier = Some(m),
                            None => ctx.error_with_help(
                                format!("unknown quasi-modifier '{s}'"),
                                "unknown modifier",
                                span,
                                "expected one of: Mod4, Super, Logo, Mod1, Alt, Ctrl, Control, Shift, or none",
                            ),
                        }
                    }
                }
            }
            "quasi-mode" => {
                if let Some((s, span)) = expect_single_str(child, ctx) {
                    general.quasi_mode = s.to_string();
                    ctx.spans.quasi_mode = Some(ctx.loc(span));
                }
            }
            "automatic-scheme" => {
                if let Some((s, span)) = expect_single_str(child, ctx) {
                    match s {
                        "longest-side" => general.automatic_scheme = AutomaticScheme::LongestSide,
                        "spiral" => general.automatic_scheme = AutomaticScheme::Spiral,
                        _ => ctx.error_with_help(
                            format!("unknown automatic-scheme '{s}'"),
                            "invalid automatic-scheme",
                            span,
                            "expected \"longest-side\" or \"spiral\"",
                        ),
                    }
                }
            }
            "monocle-cycle-axis" => {
                if let Some((s, span)) = expect_single_str(child, ctx) {
                    match s {
                        "both" => general.monocle_cycle_axis = MonocleCycleAxis::Both,
                        "horizontal" => general.monocle_cycle_axis = MonocleCycleAxis::Horizontal,
                        "vertical" => general.monocle_cycle_axis = MonocleCycleAxis::Vertical,
                        "none" => general.monocle_cycle_axis = MonocleCycleAxis::None,
                        _ => ctx.error_with_help(
                            format!("unknown monocle-cycle-axis '{s}'"),
                            "invalid monocle-cycle-axis",
                            span,
                            "expected \"both\", \"horizontal\", \"vertical\", or \"none\"",
                        ),
                    }
                }
            }
            "smart-borders" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    general.smart_borders = v;
                }
            }
            "smart-gaps" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    general.smart_gaps = v;
                }
            }
            "inner-gap" => {
                if let Some((v, span)) = expect_single_i32(child, ctx) {
                    general.inner_gap = v;
                    ctx.spans.inner_gap = Some(ctx.loc(span));
                }
            }
            "outer-gap" => {
                if let Some((v, span)) = expect_single_i32(child, ctx) {
                    general.outer_gap = v;
                    ctx.spans.outer_gap = Some(ctx.loc(span));
                }
            }
            "background" => {
                if let Some(color) = expect_single_color(child, ctx) {
                    general.background = color;
                }
            }
            "default-floating-size" => {
                if let Some(size) = parse_size_node(child, ctx) {
                    general.default_floating_size = size;
                    ctx.spans.default_floating_size = Some(ctx.loc(child.span()));
                }
            }
            "ring-show-on-add" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    general.ring_show_on_add = v;
                }
            }
            "hud-show-on-add" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    general.hud_show_on_add = v;
                }
            }
            "skip-cursor-only-updates-during-vrr" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    general.skip_cursor_only_updates_during_vrr = v;
                }
            }
            other => {
                ctx.error(
                    format!("unknown option '{other}' in `general` block"),
                    "unknown general option",
                    child.span(),
                );
            }
        }
    }
}

pub(super) fn parse_theme(node: &KdlNode, theme: &mut ThemeConfig, ctx: &mut ParseCtx) {
    expect_no_args(node, ctx);
    let Some(children) = expect_children(node, "theme", ctx) else {
        return;
    };
    for child in children.nodes() {
        let color_slot = match child.name().value() {
            "border-width" => {
                if let Some((v, span)) = expect_single_i32(child, ctx) {
                    theme.border_width = v;
                    ctx.spans.border_width = Some(ctx.loc(span));
                }
                continue;
            }
            "focused-border" => &mut theme.focused_border,
            "focused-inactive-border" => &mut theme.focused_inactive_border,
            "unfocused-border" => &mut theme.unfocused_border,
            "drop-preview-color" => &mut theme.drop_preview_color,
            "mark-border" => &mut theme.mark_border,
            "resize-edge-color" => &mut theme.resize_edge_color,
            "mode-layout-border" => &mut theme.mode_layout_border,
            "mode-visual-border" => &mut theme.mode_visual_border,
            "mode-resize-border" => &mut theme.mode_resize_border,
            "mode-unfocused-border" => &mut theme.mode_unfocused_border,
            "urgent-border" => &mut theme.urgent_border,
            "hud-border" => &mut theme.hud_border,
            "hud-focused-border" => &mut theme.hud_focused_border,
            other => {
                ctx.error(
                    format!("unknown option '{other}' in `theme` block"),
                    "unknown theme option",
                    child.span(),
                );
                continue;
            }
        };
        if let Some(c) = expect_single_color(child, ctx) {
            *color_slot = c;
        }
    }
}

pub(super) fn parse_cursor(node: &KdlNode, cursor: &mut CursorConfig, ctx: &mut ParseCtx) {
    expect_no_args(node, ctx);
    let Some(children) = expect_children(node, "cursor", ctx) else {
        return;
    };
    for child in children.nodes() {
        match child.name().value() {
            "theme" => {
                if let Some((s, span)) = expect_single_str(child, ctx) {
                    cursor.theme = Some(s.to_string());
                    ctx.spans.cursor_theme = Some(ctx.loc(span));
                }
            }
            "size" => {
                if let Some((v, span)) = expect_single_i32(child, ctx) {
                    if let Ok(sz) = u32::try_from(v) {
                        cursor.size = Some(sz);
                        ctx.spans.cursor_size = Some(ctx.loc(span));
                    } else {
                        ctx.error_with_help(
                            format!("cursor size must be within 8..=128 (got {v})"),
                            "expected positive integer between 8 and 128",
                            span,
                            "set a positive cursor size such as 24 or 32",
                        );
                    }
                }
            }
            "hide-when-typing" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    cursor.hide_when_typing = v;
                }
            }
            "hide-after-inactive-ms" => {
                if let Some((v, span)) = expect_single_i64(child, ctx) {
                    if v < 0 {
                        ctx.error_with_help(
                            format!(
                                "cursor hide-after-inactive-ms must be non-negative (got {v})"
                            ),
                            "expected 0 (disabled) or a positive millisecond duration",
                            span,
                            "set 0 to disable inactivity auto-hide, or a positive integer such as 3000",
                        );
                    } else if v == 0 {
                        cursor.hide_after_inactive_ms = None;
                        ctx.spans.cursor_hide_after_inactive_ms = None;
                    } else {
                        cursor.hide_after_inactive_ms = Some(v as u64);
                        ctx.spans.cursor_hide_after_inactive_ms = Some(ctx.loc(span));
                    }
                }
            }
            other => {
                ctx.error(
                    format!("unknown option '{other}' in `cursor` block"),
                    "unknown cursor option",
                    child.span(),
                );
            }
        }
    }
}

pub(super) fn parse_input(node: &KdlNode, input: &mut InputConfig, ctx: &mut ParseCtx) {
    expect_no_args(node, ctx);
    let Some(children) = expect_children(node, "input", ctx) else {
        return;
    };
    for child in children.nodes() {
        match child.name().value() {
            "keyboard" => parse_keyboard(child, &mut input.keyboard, ctx),
            "touchpad" => parse_touchpad(child, &mut input.touchpad, ctx),
            "pointer" => parse_pointer(child, "pointer", &mut input.pointer, false, ctx),
            "trackpoint" => parse_pointer(child, "trackpoint", &mut input.trackpoint, true, ctx),
            "tablet" => parse_tablet(child, &mut input.tablet, ctx),
            "touch" => parse_touch(child, &mut input.touch, ctx),
            "device" => {
                let (rule, spans) = parse_device_input(child, ctx);
                input.devices.push(rule);
                ctx.spans.input_devices.push(spans);
            }
            other => {
                ctx.error(
                    format!("unknown section '{other}' in `input` block"),
                    "unknown input section",
                    child.span(),
                );
            }
        }
    }
}

fn parse_tablet(node: &KdlNode, tablet: &mut TabletConfig, ctx: &mut ParseCtx) {
    expect_no_args(node, ctx);
    let Some(children) = expect_children(node, "tablet", ctx) else {
        return;
    };
    for child in children.nodes() {
        match child.name().value() {
            "off" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    tablet.off = v;
                }
            }
            "calibration-matrix" => {
                if let Some((matrix, span)) = parse_calibration_matrix(child, ctx) {
                    tablet.calibration_matrix = Some(matrix);
                    ctx.spans.tablet_calibration_matrix = Some(ctx.loc(span));
                }
            }
            "output" => {
                if let Some((s, span)) = expect_single_str(child, ctx) {
                    tablet.output = Some(s.to_string());
                    ctx.spans.tablet_output = Some(ctx.loc(span));
                }
            }
            other => {
                ctx.error(
                    format!("unknown option '{other}' in `input.tablet` block"),
                    "unknown tablet option",
                    child.span(),
                );
            }
        }
    }
}

fn parse_touch(node: &KdlNode, touch: &mut TouchConfig, ctx: &mut ParseCtx) {
    expect_no_args(node, ctx);
    let Some(children) = expect_children(node, "touch", ctx) else {
        return;
    };
    for child in children.nodes() {
        match child.name().value() {
            "off" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    touch.off = v;
                }
            }
            "calibration-matrix" => {
                if let Some((matrix, span)) = parse_calibration_matrix(child, ctx) {
                    touch.calibration_matrix = Some(matrix);
                    ctx.spans.touch_calibration_matrix = Some(ctx.loc(span));
                }
            }
            "output" => {
                if let Some((s, span)) = expect_single_str(child, ctx) {
                    touch.output = Some(s.to_string());
                    ctx.spans.touch_output = Some(ctx.loc(span));
                }
            }
            other => {
                ctx.error(
                    format!("unknown option '{other}' in `input.touch` block"),
                    "unknown touch option",
                    child.span(),
                );
            }
        }
    }
}

fn parse_keyboard(node: &KdlNode, kb: &mut KeyboardConfig, ctx: &mut ParseCtx) {
    expect_no_args(node, ctx);
    let Some(children) = expect_children(node, "keyboard", ctx) else {
        return;
    };
    for child in children.nodes() {
        match child.name().value() {
            "xkb-layout" => {
                if let Some((s, _)) = expect_single_str(child, ctx) {
                    kb.xkb_layout = Some(s.to_string());
                }
            }
            "xkb-variant" => {
                if let Some((s, _)) = expect_single_str(child, ctx) {
                    kb.xkb_variant = Some(s.to_string());
                }
            }
            "xkb-model" => {
                if let Some((s, _)) = expect_single_str(child, ctx) {
                    kb.xkb_model = Some(s.to_string());
                }
            }
            "xkb-options" => {
                if let Some((s, _)) = expect_single_str(child, ctx) {
                    kb.xkb_options = Some(s.to_string());
                }
            }
            "numlock" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    kb.numlock = v;
                }
            }
            "repeat-delay" => {
                if let Some((v, span)) = expect_single_i32(child, ctx) {
                    kb.repeat_delay = v;
                    ctx.spans.repeat_delay = Some(ctx.loc(span));
                }
            }
            "repeat-rate" => {
                if let Some((v, span)) = expect_single_i32(child, ctx) {
                    kb.repeat_rate = v;
                    ctx.spans.repeat_rate = Some(ctx.loc(span));
                }
            }
            other => {
                ctx.error(
                    format!("unknown option '{other}' in `input.keyboard` block"),
                    "unknown keyboard option",
                    child.span(),
                );
            }
        }
    }
}

fn parse_accel_profile(node: &KdlNode, ctx: &mut ParseCtx) -> Option<AccelProfile> {
    let (s, span) = expect_single_str(node, ctx)?;
    match AccelProfile::parse(s) {
        Some(p) => Some(p),
        None => {
            ctx.error_with_help(
                format!("unknown accel-profile '{s}'"),
                "invalid accel-profile",
                span,
                "expected \"flat\" or \"adaptive\"",
            );
            None
        }
    }
}

fn parse_click_method(node: &KdlNode, ctx: &mut ParseCtx) -> Option<ClickMethod> {
    let (s, span) = expect_single_str(node, ctx)?;
    match ClickMethod::parse(s) {
        Some(m) => Some(m),
        None => {
            ctx.error_with_help(
                format!("unknown click-method '{s}'"),
                "invalid click-method",
                span,
                "expected \"button-areas\" or \"clickfinger\"",
            );
            None
        }
    }
}

fn parse_tap_button_map(node: &KdlNode, ctx: &mut ParseCtx) -> Option<TapButtonMap> {
    let (s, span) = expect_single_str(node, ctx)?;
    match TapButtonMap::parse(s) {
        Some(m) => Some(m),
        None => {
            ctx.error_with_help(
                format!("unknown tap-button-map '{s}'"),
                "invalid tap-button-map",
                span,
                "expected \"lrm\" or \"lmr\"",
            );
            None
        }
    }
}

fn parse_scroll_method(node: &KdlNode, ctx: &mut ParseCtx) -> Option<ScrollMethod> {
    let (s, span) = expect_single_str(node, ctx)?;
    match ScrollMethod::parse(s) {
        Some(m) => Some(m),
        None => {
            ctx.error_with_help(
                format!("unknown scroll-method '{s}'"),
                "invalid scroll-method",
                span,
                "expected \"two-finger\", \"edge\", \"on-button-down\", or \"no-scroll\"",
            );
            None
        }
    }
}

fn parse_scroll_button(node: &KdlNode, ctx: &mut ParseCtx) -> Option<u32> {
    let (v, span) = expect_single_i32(node, ctx)?;
    match u32::try_from(v) {
        Ok(btn) => Some(btn),
        Err(_) => {
            ctx.error_with_help(
                format!("scroll-button must be a non-negative evdev button code (got {v})"),
                "expected non-negative integer",
                span,
                "set a non-negative Linux evdev button code such as 274 (BTN_MIDDLE)",
            );
            None
        }
    }
}

fn parse_calibration_matrix(node: &KdlNode, ctx: &mut ParseCtx) -> Option<([f32; 6], SourceSpan)> {
    let pos = positional_entries(node, ctx);
    if pos.len() != 6 {
        ctx.error_with_help(
            format!(
                "`calibration-matrix` expects exactly 6 numeric arguments (got {})",
                pos.len()
            ),
            "expected 6 numbers",
            node.span(),
            "specify 6 finite floats representing the 2x3 libinput affine calibration matrix (e.g. `calibration-matrix 1.0 0.0 0.0 0.0 1.0 0.0`)",
        );
        return None;
    }
    let mut matrix = [0.0f32; 6];
    let mut ok = true;
    for (idx, entry) in pos.iter().enumerate() {
        if let Some(v) = entry_as_f64(entry, ctx) {
            let f = v as f32;
            if !f.is_finite() {
                ctx.error(
                    format!(
                        "calibration-matrix entry {} must be finite (got {v})",
                        idx + 1
                    ),
                    "must be a finite number",
                    entry.span(),
                );
                ok = false;
            } else {
                matrix[idx] = f;
            }
        } else {
            ok = false;
        }
    }
    ok.then_some((matrix, node.span()))
}

fn parse_touchpad(node: &KdlNode, tp: &mut TouchpadConfig, ctx: &mut ParseCtx) {
    expect_no_args(node, ctx);
    let Some(children) = expect_children(node, "touchpad", ctx) else {
        return;
    };
    for child in children.nodes() {
        match child.name().value() {
            "off" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    tp.off = v;
                }
            }
            "disabled-on-external-mouse" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    tp.disabled_on_external_mouse = v;
                }
            }
            "calibration-matrix" => {
                if let Some((matrix, span)) = parse_calibration_matrix(child, ctx) {
                    tp.calibration_matrix = Some(matrix);
                    ctx.spans.touchpad_calibration_matrix = Some(ctx.loc(span));
                }
            }
            "tap" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    tp.tap = v;
                }
            }
            "dwt" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    tp.dwt = Some(v);
                }
            }
            "disable-while-trackpointing" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    tp.disable_while_trackpointing = Some(v);
                }
            }
            "tap-button-map" => {
                if let Some(m) = parse_tap_button_map(child, ctx) {
                    tp.tap_button_map = Some(m);
                }
            }
            "drag" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    tp.drag = Some(v);
                }
            }
            "drag-lock" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    tp.drag_lock = Some(v);
                }
            }
            "click-method" => {
                if let Some(m) = parse_click_method(child, ctx) {
                    tp.click_method = Some(m);
                }
            }
            "accel-profile" => {
                if let Some(p) = parse_accel_profile(child, ctx) {
                    tp.accel_profile = Some(p);
                }
            }
            "accel-speed" => {
                if let Some((v, span)) = expect_single_f64(child, ctx) {
                    tp.accel_speed = Some(v);
                    ctx.spans.accel_speed = Some(ctx.loc(span));
                }
            }
            "natural-scroll" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    tp.natural_scroll = v;
                }
            }
            "left-handed" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    tp.left_handed = v;
                }
            }
            "middle-emulation" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    tp.middle_emulation = v;
                }
            }
            "scroll-method" => {
                if let Some(m) = parse_scroll_method(child, ctx) {
                    tp.scroll_method = Some(m);
                }
            }
            "scroll-button" => {
                if let Some(btn) = parse_scroll_button(child, ctx) {
                    tp.scroll_button = Some(btn);
                }
            }
            "scroll-button-lock" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    tp.scroll_button_lock = Some(v);
                }
            }
            "scroll-factor" => {
                if let Some((v, span)) = expect_single_f64(child, ctx) {
                    tp.scroll_factor = Some(v);
                    ctx.spans.touchpad_scroll_factor = Some(ctx.loc(span));
                }
            }
            other => {
                ctx.error(
                    format!("unknown option '{other}' in `input.touchpad` block"),
                    "unknown touchpad option",
                    child.span(),
                );
            }
        }
    }
}

fn parse_pointer(
    node: &KdlNode,
    section: &str,
    ptr: &mut PointerConfig,
    is_trackpoint: bool,
    ctx: &mut ParseCtx,
) {
    expect_no_args(node, ctx);
    let Some(children) = expect_children(node, section, ctx) else {
        return;
    };
    for child in children.nodes() {
        match child.name().value() {
            "off" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    ptr.off = v;
                }
            }
            "calibration-matrix" => {
                if let Some((matrix, span)) = parse_calibration_matrix(child, ctx) {
                    ptr.calibration_matrix = Some(matrix);
                    let loc = Some(ctx.loc(span));
                    if is_trackpoint {
                        ctx.spans.trackpoint_calibration_matrix = loc;
                    } else {
                        ctx.spans.pointer_calibration_matrix = loc;
                    }
                }
            }
            "accel-profile" => {
                if let Some(p) = parse_accel_profile(child, ctx) {
                    ptr.accel_profile = Some(p);
                }
            }
            "accel-speed" => {
                if let Some((v, span)) = expect_single_f64(child, ctx) {
                    ptr.accel_speed = Some(v);
                    let loc = Some(ctx.loc(span));
                    if is_trackpoint {
                        ctx.spans.trackpoint_accel_speed = loc;
                    } else {
                        ctx.spans.pointer_accel_speed = loc;
                    }
                }
            }
            "natural-scroll" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    ptr.natural_scroll = v;
                }
            }
            "left-handed" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    ptr.left_handed = v;
                }
            }
            "middle-emulation" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    ptr.middle_emulation = v;
                }
            }
            "scroll-method" => {
                if let Some(m) = parse_scroll_method(child, ctx) {
                    ptr.scroll_method = Some(m);
                }
            }
            "scroll-button" => {
                if let Some(btn) = parse_scroll_button(child, ctx) {
                    ptr.scroll_button = Some(btn);
                }
            }
            "scroll-button-lock" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    ptr.scroll_button_lock = Some(v);
                }
            }
            "scroll-factor" => {
                if let Some((v, span)) = expect_single_f64(child, ctx) {
                    ptr.scroll_factor = Some(v);
                    let loc = Some(ctx.loc(span));
                    if is_trackpoint {
                        ctx.spans.trackpoint_scroll_factor = loc;
                    } else {
                        ctx.spans.pointer_scroll_factor = loc;
                    }
                }
            }
            other => {
                ctx.error(
                    format!("unknown option '{other}' in `input.{section}` block"),
                    "unknown pointer option",
                    child.span(),
                );
            }
        }
    }
}

fn parse_device_input(node: &KdlNode, ctx: &mut ParseCtx) -> (DeviceInputRule, DeviceInputSpans) {
    expect_no_args(node, ctx);
    let mut matcher = DeviceInputMatcher::default();
    let mut overrides = DeviceInputOverrides::default();
    let mut spans = DeviceInputSpans::new(ctx.loc(node.span()));

    if let Some(children) = expect_children(node, "device", ctx) {
        for child in children.nodes() {
            match child.name().value() {
                "match" => {
                    for entry in child.entries() {
                        match entry.name().map(|n| n.value()) {
                            Some("name") => {
                                if let Some(s) = entry_as_str(entry, ctx) {
                                    matcher.name = Some(s.to_string());
                                    spans.name = Some(ctx.loc(entry.span()));
                                }
                            }
                            Some("type") => {
                                if let Some(s) = entry_as_str(entry, ctx) {
                                    match InputDeviceType::parse(s) {
                                        Some(t) => matcher.device_type = Some(t),
                                        None => ctx.error_with_help(
                                            format!("unknown input device type '{s}'"),
                                            "invalid device type",
                                            entry.span(),
                                            "expected \"touchpad\", \"pointer\", \"trackpoint\", \"touch\", or \"tablet\"",
                                        ),
                                    }
                                }
                            }
                            Some(other) => ctx.error(
                                format!("unknown match criterion '{other}' in `input.device`"),
                                "unknown match property",
                                entry.span(),
                            ),
                            None => ctx.error(
                                "`match` expects named properties (`name=\"...\"` and/or `type=\"...\"`)",
                                "unexpected positional argument",
                                entry.span(),
                            ),
                        }
                    }
                }
                "off" => {
                    if let Some(v) = expect_single_bool(child, ctx) {
                        overrides.off = Some(v);
                    }
                }
                "disabled-on-external-mouse" => {
                    if let Some(v) = expect_single_bool(child, ctx) {
                        overrides.disabled_on_external_mouse = Some(v);
                    }
                }
                "calibration-matrix" => {
                    if let Some((matrix, span)) = parse_calibration_matrix(child, ctx) {
                        overrides.calibration_matrix = Some(matrix);
                        spans.calibration_matrix = Some(ctx.loc(span));
                    }
                }
                "tap" => {
                    if let Some(v) = expect_single_bool(child, ctx) {
                        overrides.tap = Some(v);
                    }
                }
                "dwt" => {
                    if let Some(v) = expect_single_bool(child, ctx) {
                        overrides.dwt = Some(v);
                    }
                }
                "disable-while-trackpointing" => {
                    if let Some(v) = expect_single_bool(child, ctx) {
                        overrides.disable_while_trackpointing = Some(v);
                    }
                }
                "tap-button-map" => {
                    if let Some(m) = parse_tap_button_map(child, ctx) {
                        overrides.tap_button_map = Some(m);
                    }
                }
                "drag" => {
                    if let Some(v) = expect_single_bool(child, ctx) {
                        overrides.drag = Some(v);
                    }
                }
                "drag-lock" => {
                    if let Some(v) = expect_single_bool(child, ctx) {
                        overrides.drag_lock = Some(v);
                    }
                }
                "click-method" => {
                    if let Some(m) = parse_click_method(child, ctx) {
                        overrides.click_method = Some(m);
                    }
                }
                "accel-profile" => {
                    if let Some(p) = parse_accel_profile(child, ctx) {
                        overrides.accel_profile = Some(p);
                    }
                }
                "accel-speed" => {
                    if let Some((v, span)) = expect_single_f64(child, ctx) {
                        overrides.accel_speed = Some(v);
                        spans.accel_speed = Some(ctx.loc(span));
                    }
                }
                "natural-scroll" => {
                    if let Some(v) = expect_single_bool(child, ctx) {
                        overrides.natural_scroll = Some(v);
                    }
                }
                "left-handed" => {
                    if let Some(v) = expect_single_bool(child, ctx) {
                        overrides.left_handed = Some(v);
                    }
                }
                "middle-emulation" => {
                    if let Some(v) = expect_single_bool(child, ctx) {
                        overrides.middle_emulation = Some(v);
                    }
                }
                "scroll-method" => {
                    if let Some(m) = parse_scroll_method(child, ctx) {
                        overrides.scroll_method = Some(m);
                    }
                }
                "scroll-button" => {
                    if let Some(btn) = parse_scroll_button(child, ctx) {
                        overrides.scroll_button = Some(btn);
                    }
                }
                "scroll-button-lock" => {
                    if let Some(v) = expect_single_bool(child, ctx) {
                        overrides.scroll_button_lock = Some(v);
                    }
                }
                "scroll-factor" => {
                    if let Some((v, span)) = expect_single_f64(child, ctx) {
                        overrides.scroll_factor = Some(v);
                        spans.scroll_factor = Some(ctx.loc(span));
                    }
                }
                "map-to-output" => {
                    if let Some((s, span)) = expect_single_str(child, ctx) {
                        overrides.map_to_output = Some(s.to_string());
                        spans.map_to_output = Some(ctx.loc(span));
                    }
                }
                other => {
                    ctx.error(
                        format!("unknown option '{other}' in `input.device` block"),
                        "unknown device option",
                        child.span(),
                    );
                }
            }
        }
    }

    (DeviceInputRule { matcher, overrides }, spans)
}

pub(super) fn parse_output_port(
    node: &KdlNode,
    ctx: &mut ParseCtx,
) -> Option<(OutputConfig, OutputSpans)> {
    let (name, _) = expect_single_str(node, ctx)?;
    let mut cfg = OutputConfig::new_port(name.to_string());
    let mut spans = OutputSpans {
        node: ctx.loc(node.span()),
        match_node: None,
        scale: None,
        mirror: None,
    };

    if let Some(children) = node.children() {
        for child in children.nodes() {
            parse_output_option(child, "output-port", &mut cfg, &mut spans, ctx);
        }
    }

    Some((cfg, spans))
}

pub(super) fn parse_output_virtual(
    node: &KdlNode,
    ctx: &mut ParseCtx,
) -> Option<(OutputConfig, OutputSpans)> {
    let (name, _) = expect_single_str(node, ctx)?;
    let mut cfg = OutputConfig::new_virtual(name.to_string());
    let mut spans = OutputSpans {
        node: ctx.loc(node.span()),
        match_node: None,
        scale: None,
        mirror: None,
    };

    if let Some(children) = node.children() {
        for child in children.nodes() {
            match child.name().value() {
                "vrr"
                | "allow-tearing"
                | "allow-overlay-scanout"
                | "max-render-time"
                | "mirror" => {
                    let opt = child.name().value();
                    ctx.error_with_help(
                        format!(
                            "`{opt}` is a hardware-only option and is not supported in `output-virtual`"
                        ),
                        "not supported on virtual outputs",
                        child.span(),
                        "remove this directive from the `output-virtual` block",
                    );
                }
                _ => parse_output_option(child, "output-virtual", &mut cfg, &mut spans, ctx),
            }
        }
    }

    Some((cfg, spans))
}

pub(super) fn parse_output_device(
    node: &KdlNode,
    ctx: &mut ParseCtx,
) -> Option<(OutputConfig, OutputSpans)> {
    let (name, _) = expect_single_str(node, ctx)?;
    let mut matcher = OutputDeviceMatch::default();
    let mut cfg = OutputConfig::new_device(name.to_string(), OutputDeviceMatch::default());
    let mut spans = OutputSpans {
        node: ctx.loc(node.span()),
        match_node: None,
        scale: None,
        mirror: None,
    };
    let mut saw_match = false;

    if let Some(children) = node.children() {
        for child in children.nodes() {
            if child.name().value() == "match" {
                if saw_match {
                    ctx.error(
                        "`output-device` accepts only one `match` directive",
                        "duplicate `match` directive",
                        child.span(),
                    );
                    continue;
                }
                saw_match = true;
                spans.match_node = Some(ctx.loc(child.span()));
                if child.children().is_some() {
                    ctx.error(
                        "`match` does not accept a child block",
                        "unexpected child block",
                        child.span(),
                    );
                }
                for entry in child.entries() {
                    match entry.name().map(|n| n.value()) {
                        Some("make") => {
                            if let Some(s) = entry_as_str(entry, ctx) {
                                matcher.make = Some(s.to_string());
                            }
                        }
                        Some("model") => {
                            if let Some(s) = entry_as_str(entry, ctx) {
                                matcher.model = Some(s.to_string());
                            }
                        }
                        Some("serial") => {
                            if let Some(s) = entry_as_str(entry, ctx) {
                                matcher.serial = Some(s.to_string());
                            }
                        }
                        Some("port") => {
                            if let Some(s) = entry_as_str(entry, ctx) {
                                matcher.port = Some(s.to_string());
                            }
                        }
                        Some(other) => ctx.error_with_help(
                            format!("unknown match criterion '{other}' in `output-device`"),
                            "unknown match property",
                            entry.span(),
                            "expected `make`, `model`, `serial`, or `port`",
                        ),
                        None => ctx.error(
                            "`match` expects named properties (`make=\"...\"`, `model=\"...\"`, `serial=\"...\"`, `port=\"...\"`)",
                            "unexpected positional argument",
                            entry.span(),
                        ),
                    }
                }
            } else {
                parse_output_option(child, "output-device", &mut cfg, &mut spans, ctx);
            }
        }
    }

    cfg.target = OutputTarget::Device(matcher);
    Some((cfg, spans))
}

fn parse_output_option(
    child: &KdlNode,
    block_name: &str,
    cfg: &mut OutputConfig,
    spans: &mut OutputSpans,
    ctx: &mut ParseCtx,
) {
    match child.name().value() {
        "mode" => {
            if let Some((s, span)) = expect_single_str(child, ctx) {
                match OutputMode::parse(s) {
                    Ok(mode) => cfg.mode = Some(mode),
                    Err(err) => ctx.error(err.to_string(), "invalid output mode", span),
                }
            }
        }
        "position" => {
            let mut x = None;
            let mut y = None;
            for entry in child.entries() {
                match entry.name().map(|n| n.value()) {
                    Some("x") => x = entry_as_i32(entry, ctx),
                    Some("y") => y = entry_as_i32(entry, ctx),
                    Some(other) => ctx.error(
                        format!("unknown property '{other}' on `position`"),
                        "expected `x` or `y`",
                        entry.span(),
                    ),
                    None => ctx.error(
                        "`position` expects named properties `x=<int> y=<int>`",
                        "unexpected positional argument",
                        entry.span(),
                    ),
                }
            }
            match (x, y) {
                (Some(px), Some(py)) => cfg.position = Some(Point::new(px, py)),
                _ => ctx.error(
                    "`position` requires both `x` and `y` integer properties",
                    "missing x or y",
                    child.span(),
                ),
            }
        }
        "scale" => {
            if let Some((s, span)) = expect_single_f64(child, ctx) {
                cfg.scale = Some(s);
                spans.scale = Some(ctx.loc(span));
            }
        }
        "enabled" => {
            if let Some(v) = expect_single_bool(child, ctx) {
                cfg.enabled = v;
            }
        }
        "transform" => {
            if let Some((s, span)) = expect_single_str(child, ctx) {
                match OutputTransform::parse(s) {
                    Some(t) => cfg.transform = t,
                    None => ctx.error_with_help(
                        format!("unknown output transform '{s}'"),
                        "invalid transform",
                        span,
                        "expected one of: normal, 90, 180, 270, flipped, flipped-90, flipped-180, flipped-270",
                    ),
                }
            }
        }
        "vrr" => {
            if let Some((s, span)) = expect_single_str(child, ctx) {
                match VrrMode::parse(s) {
                    Some(vrr) => cfg.vrr = vrr,
                    None => ctx.error_with_help(
                        format!("unknown output vrr mode '{s}'"),
                        "invalid vrr mode",
                        span,
                        "expected one of: off, on, on-demand",
                    ),
                }
            }
        }
        "allow-tearing" => {
            if let Some(v) = expect_single_bool(child, ctx) {
                cfg.allow_tearing = v;
            }
        }
        "allow-overlay-scanout" => {
            if let Some(v) = expect_single_bool(child, ctx) {
                cfg.allow_overlay_scanout = Some(v);
            }
        }
        "max-render-time" => {
            let mut entries = child.entries().iter().filter(|e| e.name().is_none());
            match (entries.next(), entries.next()) {
                (Some(entry), None) => {
                    if let Some(s) = entry.value().as_string() {
                        match s {
                            "auto" => cfg.max_render_time = Some(crate::MaxRenderTime::Auto),
                            "off" => cfg.max_render_time = Some(crate::MaxRenderTime::Off),
                            _ => ctx.error_with_help(
                                format!("unknown max-render-time mode '{s}'"),
                                "invalid max-render-time",
                                entry.span(),
                                "expected \"auto\", \"off\", or an integer millisecond value (1..=50)",
                            ),
                        }
                    } else if let Some(n) = entry.value().as_integer() {
                        if (1..=50).contains(&n) {
                            cfg.max_render_time = Some(crate::MaxRenderTime::FixedMs(n as u32));
                        } else {
                            ctx.error_with_help(
                                format!("max-render-time {n}ms is out of range"),
                                "out-of-range max-render-time",
                                entry.span(),
                                "expected an integer between 1 and 50 milliseconds (or \"auto\" / \"off\")",
                            );
                        }
                    } else {
                        ctx.error_with_help(
                            "`max-render-time` expects \"auto\", \"off\", or an integer in 1..=50"
                                .to_string(),
                            "invalid max-render-time",
                            entry.span(),
                            "example: max-render-time \"auto\", max-render-time \"off\", or max-render-time 3",
                        );
                    }
                }
                _ => ctx.error(
                    "`max-render-time` expects exactly one positional argument".to_string(),
                    "invalid argument count",
                    child.span(),
                ),
            }
        }
        "mirror" => {
            if let Some((s, span)) = expect_single_str(child, ctx) {
                cfg.mirror = Some(s.to_string());
                spans.mirror = Some(ctx.loc(span));
            }
        }
        other => {
            ctx.error(
                format!("unknown option '{other}' in `{block_name}` block"),
                "unknown output option",
                child.span(),
            );
        }
    }
}

pub(super) fn parse_workspace(node: &KdlNode, ctx: &mut ParseCtx) -> Option<WorkspaceConfig> {
    let mut name: Option<String> = None;
    let mut output: Option<String> = None;

    for entry in node.entries() {
        match entry.name().map(|n| n.value()) {
            None => {
                if name.is_some() {
                    ctx.error(
                        "`workspace` accepts only one positional workspace name",
                        "extra positional argument",
                        entry.span(),
                    );
                } else if let Some(s) = entry.value().as_string() {
                    name = Some(s.to_string());
                } else {
                    ctx.error(
                        "`workspace` name must be a string",
                        "expected string",
                        entry.span(),
                    );
                }
            }
            Some("output") => {
                if let Some(s) = entry.value().as_string() {
                    output = Some(s.to_string());
                } else {
                    ctx.error(
                        "`workspace` `output` property must be a string",
                        "expected string",
                        entry.span(),
                    );
                }
            }
            Some(other) => {
                ctx.error(
                    format!("unknown property '{other}' on `workspace`"),
                    "unknown property",
                    entry.span(),
                );
            }
        }
    }

    match name {
        Some(name) => Some(WorkspaceConfig { name, output }),
        None => {
            ctx.error(
                "`workspace` requires a workspace name argument",
                "missing workspace name",
                node.span(),
            );
            None
        }
    }
}

pub(super) fn parse_switches(node: &KdlNode, switches: &mut SwitchConfig, ctx: &mut ParseCtx) {
    expect_no_args(node, ctx);
    let Some(children) = expect_children(node, "switches", ctx) else {
        return;
    };
    for child in children.nodes() {
        match child.name().value() {
            "lid-close" => {
                expect_no_args(child, ctx);
                switches.lid_close = parse_single_action_block(child, "lid-close", ctx);
            }
            "lid-open" => {
                expect_no_args(child, ctx);
                switches.lid_open = parse_single_action_block(child, "lid-open", ctx);
            }
            other => {
                ctx.error(
                    format!("unknown switch '{other}' in `switches` block"),
                    "unknown switch",
                    child.span(),
                );
            }
        }
    }
}

pub(super) fn parse_gestures(node: &KdlNode, gestures: &mut GesturesConfig, ctx: &mut ParseCtx) {
    expect_no_args(node, ctx);
    let Some(children) = expect_children(node, "gestures", ctx) else {
        return;
    };
    for child in children.nodes() {
        match child.name().value() {
            "swipe-threshold" => {
                if let Some((val, span)) = expect_single_f64(child, ctx) {
                    gestures.swipe_threshold = val;
                    ctx.spans.gesture_swipe_threshold = Some(ctx.loc(span));
                }
            }
            "swipe" => {
                let mut fingers: Option<u32> = None;
                let mut fingers_span: Option<LocatedSpan> = None;
                let mut saw_fingers = false;
                let mut direction: Option<SwipeDirection> = None;
                let mut saw_direction = false;
                let mut positional = Vec::new();

                for entry in child.entries() {
                    match entry.name().map(|n| n.value()) {
                        None => positional.push(entry),
                        Some("fingers") => {
                            saw_fingers = true;
                            if let Some(n) = entry_as_i32(entry, ctx) {
                                if let Ok(f) = u32::try_from(n) {
                                    fingers = Some(f);
                                    fingers_span = Some(ctx.loc(entry.span()));
                                } else {
                                    ctx.error_with_help(
                                        format!(
                                            "swipe finger count must be between 3 and 5 (got {n})"
                                        ),
                                        "invalid finger count",
                                        entry.span(),
                                        "expected 3, 4, or 5",
                                    );
                                }
                            }
                        }
                        Some("direction") => {
                            saw_direction = true;
                            if let Some(s) = entry_as_str(entry, ctx) {
                                match SwipeDirection::parse(s) {
                                    Some(d) => direction = Some(d),
                                    None => ctx.error_with_help(
                                        format!("unknown swipe direction '{s}'"),
                                        "invalid swipe direction",
                                        entry.span(),
                                        "expected \"left\", \"right\", \"up\", or \"down\"",
                                    ),
                                }
                            }
                        }
                        Some(other) => {
                            ctx.error(
                                format!("unknown property '{other}' on `swipe`"),
                                "unknown property",
                                entry.span(),
                            );
                        }
                    }
                }

                if !positional.is_empty() {
                    if positional.len() == 2 && !saw_fingers && !saw_direction {
                        saw_fingers = true;
                        saw_direction = true;
                        if let Some(n) = entry_as_i32(positional[0], ctx) {
                            if let Ok(f) = u32::try_from(n) {
                                fingers = Some(f);
                                fingers_span = Some(ctx.loc(positional[0].span()));
                            } else {
                                ctx.error_with_help(
                                    format!("swipe finger count must be between 3 and 5 (got {n})"),
                                    "invalid finger count",
                                    positional[0].span(),
                                    "expected 3, 4, or 5",
                                );
                            }
                        }
                        if let Some(s) = entry_as_str(positional[1], ctx) {
                            match SwipeDirection::parse(s) {
                                Some(d) => direction = Some(d),
                                None => ctx.error_with_help(
                                    format!("unknown swipe direction '{s}'"),
                                    "invalid swipe direction",
                                    positional[1].span(),
                                    "expected \"left\", \"right\", \"up\", or \"down\"",
                                ),
                            }
                        }
                    } else {
                        ctx.error(
                            "`swipe` expects `fingers=<3..=5> direction=\"<left|right|up|down>\"` or `<fingers> \"<direction>\"`",
                            "invalid swipe arguments",
                            child.span(),
                        );
                    }
                }

                let action = parse_single_action_block(child, "swipe", ctx);
                if !saw_fingers && positional.is_empty() {
                    ctx.error(
                        "`swipe` requires `fingers=<3..=5>`",
                        "missing fingers",
                        child.span(),
                    );
                }
                if !saw_direction && positional.is_empty() {
                    ctx.error(
                        "`swipe` requires `direction=\"<left|right|up|down>\"`",
                        "missing direction",
                        child.span(),
                    );
                }

                if let (Some(fingers), Some(direction), Some(action)) = (fingers, direction, action)
                {
                    gestures.swipes.push(SwipeBinding {
                        fingers,
                        direction,
                        action,
                    });
                    ctx.spans.gesture_swipes.push(GestureSwipeSpans {
                        node: ctx.loc(child.span()),
                        fingers: fingers_span,
                    });
                }
            }
            other => {
                ctx.error(
                    format!("unknown option '{other}' in `gestures` block"),
                    "unknown gestures option",
                    child.span(),
                );
            }
        }
    }
}

pub(super) fn parse_window_rule(
    node: &KdlNode,
    ctx: &mut ParseCtx,
) -> (WindowRule, WindowRuleSpans) {
    expect_no_args(node, ctx);
    let mut matcher = RuleMatcher::default();
    let mut action = RuleAction::default();
    let mut spans = WindowRuleSpans::new(ctx.loc(node.span()));

    if let Some(children) = expect_children(node, "window-rule", ctx) {
        for child in children.nodes() {
            match child.name().value() {
                "match" => {
                    for entry in child.entries() {
                        match entry.name().map(|n| n.value()) {
                            Some("app-id") => {
                                if let Some(s) = entry_as_str(entry, ctx) {
                                    matcher.app_id = Some(s.to_string());
                                    spans.app_id = Some(ctx.loc(entry.span()));
                                }
                            }
                            Some("title") => {
                                if let Some(s) = entry_as_str(entry, ctx) {
                                    matcher.title = Some(s.to_string());
                                    spans.title = Some(ctx.loc(entry.span()));
                                }
                            }
                            Some("class") => {
                                if let Some(s) = entry_as_str(entry, ctx) {
                                    matcher.class = Some(s.to_string());
                                    spans.class = Some(ctx.loc(entry.span()));
                                }
                            }
                            Some("instance") => {
                                if let Some(s) = entry_as_str(entry, ctx) {
                                    matcher.instance = Some(s.to_string());
                                    spans.instance = Some(ctx.loc(entry.span()));
                                }
                            }
                            Some("role") => {
                                if let Some(s) = entry_as_str(entry, ctx) {
                                    matcher.role = Some(s.to_string());
                                    spans.role = Some(ctx.loc(entry.span()));
                                }
                            }
                            Some("tag") => {
                                if let Some(s) = entry_as_str(entry, ctx) {
                                    matcher.tag = Some(s.to_string());
                                    spans.tag = Some(ctx.loc(entry.span()));
                                }
                            }
                            Some("window-type") => {
                                if let Some(s) = entry_as_str(entry, ctx) {
                                    match parse_window_type(s) {
                                        Some(wt) => matcher.window_type = Some(wt),
                                        None => ctx.error_with_help(
                                            format!("unknown window-type '{s}'"),
                                            "invalid window-type",
                                            entry.span(),
                                            "expected one of: normal, dialog, utility, popup, splash, toolbar",
                                        ),
                                    }
                                }
                            }
                            Some("is-xwayland") => {
                                if let Some(b) = entry_as_bool(entry, ctx) {
                                    matcher.is_xwayland = Some(b);
                                }
                            }
                            Some(other) => ctx.error(
                                format!("unknown match criterion '{other}'"),
                                "unknown match property",
                                entry.span(),
                            ),
                            None => ctx.error(
                                "`match` expects named properties (e.g. `app-id=\"...\"`)",
                                "unexpected positional argument",
                                entry.span(),
                            ),
                        }
                    }
                }
                "floating" => {
                    if let Some(v) = expect_single_bool(child, ctx) {
                        action.floating = Some(v);
                    }
                }
                "fullscreen" => {
                    if let Some(v) = expect_single_bool(child, ctx) {
                        action.fullscreen = Some(v);
                    }
                }
                "focus" => {
                    if let Some(v) = expect_single_bool(child, ctx) {
                        action.focus = Some(v);
                    }
                }
                "ring" => {
                    if let Some(v) = expect_single_bool(child, ctx) {
                        action.ring = Some(v);
                    }
                }
                "hud" => {
                    if let Some(v) = expect_single_bool(child, ctx) {
                        action.hud = Some(v);
                        spans.hud = Some(ctx.loc(child.span()));
                    }
                }
                "workspace" => {
                    if let Some((s, span)) = expect_single_str(child, ctx) {
                        action.workspace = Some(s.to_string());
                        spans.workspace = Some(ctx.loc(span));
                    }
                }
                "size" => {
                    if let Some(size) = parse_size_node(child, ctx) {
                        action.size = Some(size);
                        spans.size = Some(ctx.loc(child.span()));
                    }
                }
                "floating-rect" => {
                    if let Some(rect) = parse_floating_rect_node(child, ctx) {
                        action.floating_rect = Some(rect);
                        spans.floating_rect = Some(ctx.loc(child.span()));
                    }
                }
                "border" => {
                    if let Some(border) = parse_window_border_node(child, ctx) {
                        action.border = Some(border);
                        spans.border = Some(ctx.loc(child.span()));
                    }
                }
                "inhibit-idle" => {
                    if let Some(rule) = parse_inhibit_idle_node(child, ctx) {
                        action.inhibit_idle = Some(rule);
                    }
                }
                other => {
                    ctx.error(
                        format!("unknown directive '{other}' in `window-rule` block"),
                        "unknown window-rule directive",
                        child.span(),
                    );
                }
            }
        }
    }

    (
        WindowRule {
            matcher,
            action,
            one_shot: false,
        },
        spans,
    )
}

fn parse_floating_rect_node(node: &KdlNode, ctx: &mut ParseCtx) -> Option<Rect> {
    if node.children().is_some() {
        ctx.error(
            "`floating-rect` does not accept a child block",
            "unexpected child block",
            node.span(),
        );
        return None;
    }
    let mut x = None;
    let mut y = None;
    let mut width = None;
    let mut height = None;
    for entry in node.entries() {
        match entry.name().map(|n| n.value()) {
            Some("x") => x = entry_as_i32(entry, ctx),
            Some("y") => y = entry_as_i32(entry, ctx),
            Some("width") => width = entry_as_i32(entry, ctx),
            Some("height") => height = entry_as_i32(entry, ctx),
            Some(other) => ctx.error(
                format!("unknown property '{other}' on `floating-rect`"),
                "unknown property",
                entry.span(),
            ),
            None => ctx.error(
                "`floating-rect` expects named properties `x=<i32> y=<i32> width=<i32> height=<i32>`",
                "unexpected positional argument",
                entry.span(),
            ),
        }
    }
    match (x, y, width, height) {
        (Some(x), Some(y), Some(width), Some(height)) => Some(Rect::new(x, y, width, height)),
        _ => {
            ctx.error_with_help(
                "`floating-rect` requires `x`, `y`, `width`, and `height` integer properties",
                "missing floating-rect properties",
                node.span(),
                "example: `floating-rect x=100 y=50 width=800 height=600`",
            );
            None
        }
    }
}

fn parse_window_border_node(node: &KdlNode, ctx: &mut ParseCtx) -> Option<WindowBorder> {
    if node.children().is_some() {
        ctx.error(
            "`border` does not accept a child block",
            "unexpected child block",
            node.span(),
        );
        return None;
    }
    let pos = positional_entries(node, ctx);
    match pos.as_slice() {
        [entry] => {
            if let Some(s) = entry.value().as_string() {
                if s == "none" {
                    Some(WindowBorder::None)
                } else {
                    ctx.error_with_help(
                        format!("unknown border style '{s}'"),
                        "invalid border style",
                        entry.span(),
                        "expected `border \"none\"`, `border \"pixel\" <width>`, or `border <width>`",
                    );
                    None
                }
            } else if let Some(n) = entry.value().as_integer() {
                match i32::try_from(n) {
                    Ok(w) => Some(WindowBorder::Pixel(w)),
                    Err(_) => {
                        ctx.error(
                            format!("border width {n} is out of range for i32"),
                            "integer out of range",
                            entry.span(),
                        );
                        None
                    }
                }
            } else {
                ctx.error_with_help(
                    "`border` expects \"none\", `\"pixel\" <width>`, or an integer width",
                    "invalid border argument",
                    entry.span(),
                    "example: `border \"none\"`, `border \"pixel\" 4`, or `border 0`",
                );
                None
            }
        }
        [style_entry, width_entry] => {
            let style = entry_as_str(style_entry, ctx)?;
            if style != "pixel" {
                ctx.error_with_help(
                    format!("unknown border style '{style}' (only \"pixel\" takes a width)"),
                    "invalid border style",
                    style_entry.span(),
                    "expected `border \"pixel\" <width>`",
                );
                return None;
            }
            let width = entry_as_i32(width_entry, ctx)?;
            Some(WindowBorder::Pixel(width))
        }
        _ => {
            ctx.error_with_help(
                "`border` expects \"none\", `\"pixel\" <width>`, or `<width>`",
                "invalid number of arguments",
                node.span(),
                "example: `border \"none\"`, `border \"pixel\" 4`, or `border 0`",
            );
            None
        }
    }
}

fn parse_inhibit_idle_node(node: &KdlNode, ctx: &mut ParseCtx) -> Option<InhibitIdleRule> {
    if node.children().is_some() {
        ctx.error(
            "`inhibit-idle` does not accept a child block",
            "unexpected child block",
            node.span(),
        );
        return None;
    }
    let pos = positional_entries(node, ctx);
    if pos.len() != 1 {
        ctx.error_with_help(
            "`inhibit-idle` expects a single mode string or boolean",
            "expected 1 argument",
            node.span(),
            "expected \"none\", \"visible\", \"focus\", \"fullscreen\", \"open\", #true, or #false",
        );
        return None;
    }
    let entry = pos[0];
    if let Some(b) = entry.value().as_bool() {
        return Some(if b {
            InhibitIdleRule::Visible
        } else {
            InhibitIdleRule::None
        });
    }
    if let Some(s) = entry.value().as_string() {
        return match s {
            "none" => Some(InhibitIdleRule::None),
            "visible" => Some(InhibitIdleRule::Visible),
            "focus" => Some(InhibitIdleRule::Focus),
            "fullscreen" => Some(InhibitIdleRule::Fullscreen),
            "open" => Some(InhibitIdleRule::Open),
            other => {
                ctx.error_with_help(
                    format!("unknown inhibit-idle mode '{other}'"),
                    "invalid inhibit-idle mode",
                    entry.span(),
                    "expected \"none\", \"visible\", \"focus\", \"fullscreen\", \"open\", #true, or #false",
                );
                None
            }
        };
    }
    ctx.error_with_help(
        "`inhibit-idle` must be a mode string or boolean",
        "expected string or boolean",
        entry.span(),
        "expected \"none\", \"visible\", \"focus\", \"fullscreen\", \"open\", #true, or #false",
    );
    None
}

pub(super) fn parse_mode(node: &KdlNode, ctx: &mut ParseCtx) -> Option<ParsedMode> {
    let mut name: Option<String> = None;
    let mut one_shot: Option<bool> = None;

    for entry in node.entries() {
        match entry.name().map(|n| n.value()) {
            None => {
                if name.is_some() {
                    ctx.error(
                        "`mode` accepts only one positional mode name",
                        "extra positional argument",
                        entry.span(),
                    );
                } else if let Some(s) = entry.value().as_string() {
                    name = Some(s.to_string());
                } else {
                    ctx.error(
                        "`mode` name must be a string",
                        "expected string",
                        entry.span(),
                    );
                }
            }
            Some("one-shot") => {
                if let Some(b) = entry_as_bool(entry, ctx) {
                    one_shot = Some(b);
                }
            }
            Some(other) => {
                ctx.error(
                    format!("unknown property '{other}' on `mode`"),
                    "unknown property",
                    entry.span(),
                );
            }
        }
    }

    let Some(name) = name else {
        ctx.error(
            "`mode` requires a mode name",
            "missing mode name",
            node.span(),
        );
        return None;
    };
    if name.trim().is_empty() {
        ctx.error(
            "`mode` name cannot be empty",
            "empty mode name",
            node.span(),
        );
        return None;
    }

    let (binds, bind_spans) = parse_binds_block(node, ctx);
    Some(ParsedMode {
        name,
        one_shot,
        binds,
        bind_spans,
    })
}

pub(super) fn parse_environment(
    node: &KdlNode,
    env_map: &mut BTreeMap<String, Option<String>>,
    ctx: &mut ParseCtx,
) {
    expect_no_args(node, ctx);
    let Some(children) = expect_children(node, "environment", ctx) else {
        return;
    };
    for child in children.nodes() {
        let key = child.name().value();
        if child.children().is_some() {
            ctx.error(
                format!("environment variable '{key}' does not accept a child block"),
                "unexpected child block",
                child.span(),
            );
            continue;
        }
        let pos = positional_entries(child, ctx);
        if pos.len() != 1 {
            ctx.error_with_help(
                format!("environment variable '{key}' expects a single string or #null value"),
                "expected 1 argument",
                child.span(),
                "example: `QT_QPA_PLATFORM \"wayland\"` or `DISPLAY #null`",
            );
            continue;
        }
        let entry = pos[0];
        let val = entry.value();
        if let Some(s) = val.as_string() {
            env_map.insert(key.to_string(), Some(s.to_string()));
            ctx.spans
                .environment
                .insert(key.to_string(), ctx.loc(child.span()));
        } else if val.is_null() {
            env_map.insert(key.to_string(), None);
            ctx.spans
                .environment
                .insert(key.to_string(), ctx.loc(child.span()));
        } else {
            ctx.error_with_help(
                format!("environment variable '{key}' value must be a string or #null"),
                "expected string or #null",
                entry.span(),
                "quote string values (e.g. \"1\") or use #null to unset the variable",
            );
        }
    }
}

pub(super) fn parse_xwayland(node: &KdlNode, xwayland: &mut XWaylandConfig, ctx: &mut ParseCtx) {
    expect_no_args(node, ctx);
    let Some(children) = expect_children(node, "xwayland", ctx) else {
        return;
    };
    for child in children.nodes() {
        match child.name().value() {
            "enabled" => {
                if child.children().is_some() {
                    ctx.error(
                        "`enabled` in `xwayland` does not accept a child block",
                        "unexpected child block",
                        child.span(),
                    );
                    continue;
                }
                if let Some(v) = expect_single_bool(child, ctx) {
                    xwayland.enabled = v;
                }
            }
            "scale" => {
                if child.children().is_some() {
                    ctx.error(
                        "`scale` in `xwayland` does not accept a child block",
                        "unexpected child block",
                        child.span(),
                    );
                    continue;
                }
                let entries: Vec<_> = child.entries().iter().collect();
                if entries.len() != 1 || entries[0].name().is_some() {
                    ctx.error_with_help(
                        "`scale` in `xwayland` expects a single positional value",
                        "expected one positional argument",
                        child.span(),
                        "use \"auto\", \"integer\", \"none\", or a positive number (e.g. 1.0, 1.5, 2.0)",
                    );
                    continue;
                }
                let entry = entries[0];
                let val = entry.value();
                if let Some(s) = val.as_string() {
                    match s {
                        "auto" => {
                            xwayland.scale = XWaylandScale::Auto;
                            ctx.spans.xwayland_scale = Some(ctx.loc(entry.span()));
                        }
                        "integer" => {
                            xwayland.scale = XWaylandScale::Integer;
                            ctx.spans.xwayland_scale = Some(ctx.loc(entry.span()));
                        }
                        "none" => {
                            xwayland.scale = XWaylandScale::Fixed(1.0);
                            ctx.spans.xwayland_scale = Some(ctx.loc(entry.span()));
                        }
                        other => {
                            ctx.error_with_help(
                                format!("unknown xwayland scale mode '{other}'"),
                                "invalid xwayland scale",
                                entry.span(),
                                "expected \"auto\", \"integer\", \"none\", or a positive number (e.g. 1.0, 1.5, 2.0)",
                            );
                        }
                    }
                } else if let Some(f) = val.as_float() {
                    xwayland.scale = XWaylandScale::Fixed(f);
                    ctx.spans.xwayland_scale = Some(ctx.loc(entry.span()));
                } else if let Some(i) = val.as_integer() {
                    xwayland.scale = XWaylandScale::Fixed(i as f64);
                    ctx.spans.xwayland_scale = Some(ctx.loc(entry.span()));
                } else {
                    ctx.error_with_help(
                        "`scale` in `xwayland` must be \"auto\", \"integer\", \"none\", or a positive number",
                        "expected string or number",
                        entry.span(),
                        "use \"auto\", \"integer\", \"none\", or a positive number (e.g. 1.0, 1.5, 2.0)",
                    );
                }
            }
            other => {
                ctx.error(
                    format!("unknown option '{other}' in `xwayland` block"),
                    "unknown xwayland option",
                    child.span(),
                );
            }
        }
    }
}
