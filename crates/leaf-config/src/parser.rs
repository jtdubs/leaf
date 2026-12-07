//! Declarative KDL parser mapping `config.kdl` into [`Config`] with source-span tracking.

use std::fs;
use std::path::Path;

use kdl::{KdlDocument, KdlEntry, KdlNode};
use leaf_core::{
    AutomaticScheme, CoreAction, Direction, FlipAxis, FocusDirection, LayoutSelection,
    MonitorTarget, Point, RotationAngle, RuleAction, RuleMatcher, Size, SwapTarget, WindowRule,
    WindowType,
};
use leaf_ipc::ShellAction;
use miette::{NamedSource, SourceSpan};

use crate::schema::{
    Color, Config, CursorConfig, GeneralConfig, InputConfig, KeyChord, Keybind, KeyboardConfig,
    ModeConfig, Modifier, OutputConfig, OutputMode, OutputTransform, SwitchConfig, ThemeConfig,
    TouchpadConfig, VrrMode, WorkspaceConfig,
};
use crate::validate::{
    ConfigError, OutputSpans, SpanTable, ValidationIssue, WindowRuleSpans, validate_config,
};

/// Parse and semantically validate a KDL configuration string.
pub fn parse_and_validate(source_name: &str, input: &str) -> Result<Config, ConfigError> {
    let doc = KdlDocument::parse(input)?;
    let mut ctx = ParseCtx::default();
    let config = parse_document(&doc, &mut ctx);

    let mut issues = ctx.issues;
    issues.extend(validate_config(&config, &ctx.spans));

    if issues.is_empty() {
        Ok(config)
    } else {
        let src = NamedSource::new(source_name, input.to_string());
        let errors = issues
            .into_iter()
            .map(|issue| issue.into_diagnostic(src.clone()))
            .collect::<Vec<_>>();
        Err(ConfigError::Validation {
            count: errors.len(),
            errors,
        })
    }
}

/// Read, parse, and semantically validate a KDL configuration file from disk.
pub fn load_from_path(path: &Path) -> Result<Config, ConfigError> {
    let contents = fs::read_to_string(path).map_err(|source| ConfigError::Io {
        path: path.display().to_string(),
        source,
    })?;
    parse_and_validate(&path.display().to_string(), &contents)
}

#[derive(Default)]
struct ParseCtx {
    spans: SpanTable,
    issues: Vec<ValidationIssue>,
}

impl ParseCtx {
    fn error(&mut self, message: impl Into<String>, label: impl Into<String>, span: SourceSpan) {
        self.issues
            .push(ValidationIssue::new(message, label, span, None));
    }

    fn error_with_help(
        &mut self,
        message: impl Into<String>,
        label: impl Into<String>,
        span: SourceSpan,
        help: impl Into<String>,
    ) {
        self.issues.push(ValidationIssue::new(
            message,
            label,
            span,
            Some(help.into()),
        ));
    }
}

fn parse_document(doc: &KdlDocument, ctx: &mut ParseCtx) -> Config {
    let mut config = Config::default();

    for node in doc.nodes() {
        match node.name().value() {
            "general" => parse_general(node, &mut config.general, ctx),
            "theme" => parse_theme(node, &mut config.theme, ctx),
            "cursor" => parse_cursor(node, &mut config.cursor, ctx),
            "input" => parse_input(node, &mut config.input, ctx),
            "output" => {
                if let Some((out_cfg, out_spans)) = parse_output(node, ctx) {
                    config.outputs.push(out_cfg);
                    ctx.spans.outputs.push(out_spans);
                }
            }
            "workspace" => {
                if let Some(ws_cfg) = parse_workspace(node, ctx) {
                    config.workspaces.push(ws_cfg);
                    ctx.spans.workspaces.push(node.span());
                }
            }
            "spawn-at-startup" => {
                let argv = parse_string_args(node, "spawn-at-startup", ctx);
                config.spawn_at_startup.push(argv);
                ctx.spans.spawn_at_startup.push(node.span());
            }
            "switches" => parse_switches(node, &mut config.switches, ctx),
            "window-rule" => {
                let (rule, rule_spans) = parse_window_rule(node, ctx);
                config.window_rules.push(rule);
                ctx.spans.window_rules.push(rule_spans);
            }
            "binds" => {
                let (binds, bind_spans) = parse_binds_block(node, ctx);
                let default_mode = config
                    .modes
                    .entry("default".to_string())
                    .or_insert_with(|| ModeConfig {
                        name: "default".to_string(),
                        one_shot: false,
                        binds: Vec::new(),
                    });
                default_mode.binds.extend(binds);
                ctx.spans
                    .mode_bind_spans
                    .entry("default".to_string())
                    .or_default()
                    .extend(bind_spans);
            }
            "mode" => {
                if let Some((mode_cfg, bind_spans)) = parse_mode(node, ctx) {
                    if mode_cfg.name != "default" && config.modes.contains_key(&mode_cfg.name) {
                        ctx.error(
                            format!("duplicate mode block '{}'", mode_cfg.name),
                            "duplicate mode declaration",
                            node.span(),
                        );
                    } else if mode_cfg.name == "default" {
                        let entry =
                            config
                                .modes
                                .entry("default".to_string())
                                .or_insert_with(|| ModeConfig {
                                    name: "default".to_string(),
                                    one_shot: false,
                                    binds: Vec::new(),
                                });
                        entry.one_shot = mode_cfg.one_shot;
                        entry.binds.extend(mode_cfg.binds);
                        ctx.spans
                            .mode_bind_spans
                            .entry("default".to_string())
                            .or_default()
                            .extend(bind_spans);
                    } else {
                        ctx.spans
                            .mode_bind_spans
                            .insert(mode_cfg.name.clone(), bind_spans);
                        config.modes.insert(mode_cfg.name.clone(), mode_cfg);
                    }
                }
            }
            other => {
                ctx.error(
                    format!("unknown top-level configuration block '{other}'"),
                    "unknown block",
                    node.span(),
                );
            }
        }
    }

    config
}

fn parse_general(node: &KdlNode, general: &mut GeneralConfig, ctx: &mut ParseCtx) {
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
                    ctx.spans.quasi_mode = Some(span);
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
                    ctx.spans.inner_gap = Some(span);
                }
            }
            "outer-gap" => {
                if let Some((v, span)) = expect_single_i32(child, ctx) {
                    general.outer_gap = v;
                    ctx.spans.outer_gap = Some(span);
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
                    ctx.spans.default_floating_size = Some(child.span());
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

fn parse_theme(node: &KdlNode, theme: &mut ThemeConfig, ctx: &mut ParseCtx) {
    let Some(children) = expect_children(node, "theme", ctx) else {
        return;
    };
    for child in children.nodes() {
        match child.name().value() {
            "border-width" => {
                if let Some((v, span)) = expect_single_i32(child, ctx) {
                    theme.border_width = v;
                    ctx.spans.border_width = Some(span);
                }
            }
            "focused-border" => {
                if let Some(c) = expect_single_color(child, ctx) {
                    theme.focused_border = c;
                }
            }
            "focused-inactive-border" => {
                if let Some(c) = expect_single_color(child, ctx) {
                    theme.focused_inactive_border = c;
                }
            }
            "unfocused-border" => {
                if let Some(c) = expect_single_color(child, ctx) {
                    theme.unfocused_border = c;
                }
            }
            "preselect-color" => {
                if let Some(c) = expect_single_color(child, ctx) {
                    theme.preselect_color = c;
                }
            }
            "mark-border" => {
                if let Some(c) = expect_single_color(child, ctx) {
                    theme.mark_border = c;
                }
            }
            "resize-edge-color" => {
                if let Some(c) = expect_single_color(child, ctx) {
                    theme.resize_edge_color = c;
                }
            }
            "mode-layout-border" => {
                if let Some(c) = expect_single_color(child, ctx) {
                    theme.mode_layout_border = c;
                }
            }
            "mode-visual-border" => {
                if let Some(c) = expect_single_color(child, ctx) {
                    theme.mode_visual_border = c;
                }
            }
            "mode-resize-border" => {
                if let Some(c) = expect_single_color(child, ctx) {
                    theme.mode_resize_border = c;
                }
            }
            "mode-unfocused-border" => {
                if let Some(c) = expect_single_color(child, ctx) {
                    theme.mode_unfocused_border = c;
                }
            }
            other => {
                ctx.error(
                    format!("unknown option '{other}' in `theme` block"),
                    "unknown theme option",
                    child.span(),
                );
            }
        }
    }
}

fn parse_cursor(node: &KdlNode, cursor: &mut CursorConfig, ctx: &mut ParseCtx) {
    let Some(children) = expect_children(node, "cursor", ctx) else {
        return;
    };
    for child in children.nodes() {
        match child.name().value() {
            "theme" => {
                if let Some((s, span)) = expect_single_str(child, ctx) {
                    cursor.theme = Some(s.to_string());
                    ctx.spans.cursor_theme = Some(span);
                }
            }
            "size" => {
                if let Some((v, span)) = expect_single_i32(child, ctx) {
                    if let Ok(sz) = u32::try_from(v) {
                        cursor.size = Some(sz);
                        ctx.spans.cursor_size = Some(span);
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

fn parse_input(node: &KdlNode, input: &mut InputConfig, ctx: &mut ParseCtx) {
    let Some(children) = expect_children(node, "input", ctx) else {
        return;
    };
    for child in children.nodes() {
        match child.name().value() {
            "keyboard" => parse_keyboard(child, &mut input.keyboard, ctx),
            "touchpad" => parse_touchpad(child, &mut input.touchpad, ctx),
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

fn parse_keyboard(node: &KdlNode, kb: &mut KeyboardConfig, ctx: &mut ParseCtx) {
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
                    ctx.spans.repeat_delay = Some(span);
                }
            }
            "repeat-rate" => {
                if let Some((v, span)) = expect_single_i32(child, ctx) {
                    kb.repeat_rate = v;
                    ctx.spans.repeat_rate = Some(span);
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

fn parse_touchpad(node: &KdlNode, tp: &mut TouchpadConfig, ctx: &mut ParseCtx) {
    let Some(children) = expect_children(node, "touchpad", ctx) else {
        return;
    };
    for child in children.nodes() {
        match child.name().value() {
            "tap" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    tp.tap = v;
                }
            }
            "dwt" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    tp.dwt = v;
                }
            }
            "natural-scroll" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    tp.natural_scroll = v;
                }
            }
            "accel-speed" => {
                if let Some((v, span)) = expect_single_f64(child, ctx) {
                    tp.accel_speed = Some(v);
                    ctx.spans.accel_speed = Some(span);
                }
            }
            "middle-emulation" => {
                if let Some(v) = expect_single_bool(child, ctx) {
                    tp.middle_emulation = v;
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

fn parse_output(node: &KdlNode, ctx: &mut ParseCtx) -> Option<(OutputConfig, OutputSpans)> {
    let (name, _) = expect_single_str(node, ctx)?;
    let mut cfg = OutputConfig::new(name.to_string());
    let mut spans = OutputSpans {
        node: node.span(),
        scale: None,
    };

    if let Some(children) = node.children() {
        for child in children.nodes() {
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
                        spans.scale = Some(span);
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
                other => {
                    ctx.error(
                        format!("unknown option '{other}' in `output` block"),
                        "unknown output option",
                        child.span(),
                    );
                }
            }
        }
    }

    Some((cfg, spans))
}

fn parse_workspace(node: &KdlNode, ctx: &mut ParseCtx) -> Option<WorkspaceConfig> {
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

fn parse_switches(node: &KdlNode, switches: &mut SwitchConfig, ctx: &mut ParseCtx) {
    let Some(children) = expect_children(node, "switches", ctx) else {
        return;
    };
    for child in children.nodes() {
        match child.name().value() {
            "lid-close" => {
                switches.lid_close = parse_single_action_block(child, "lid-close", ctx);
            }
            "lid-open" => {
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

fn parse_window_rule(node: &KdlNode, ctx: &mut ParseCtx) -> (WindowRule, WindowRuleSpans) {
    let mut matcher = RuleMatcher::default();
    let mut action = RuleAction::default();
    let mut spans = WindowRuleSpans::new(node.span());

    if let Some(children) = expect_children(node, "window-rule", ctx) {
        for child in children.nodes() {
            match child.name().value() {
                "match" => {
                    for entry in child.entries() {
                        match entry.name().map(|n| n.value()) {
                            Some("app-id") => {
                                if let Some(s) = entry_as_str(entry, ctx) {
                                    matcher.app_id = Some(s.to_string());
                                    spans.app_id = Some(entry.span());
                                }
                            }
                            Some("title") => {
                                if let Some(s) = entry_as_str(entry, ctx) {
                                    matcher.title = Some(s.to_string());
                                    spans.title = Some(entry.span());
                                }
                            }
                            Some("class") => {
                                if let Some(s) = entry_as_str(entry, ctx) {
                                    matcher.class = Some(s.to_string());
                                    spans.class = Some(entry.span());
                                }
                            }
                            Some("instance") => {
                                if let Some(s) = entry_as_str(entry, ctx) {
                                    matcher.instance = Some(s.to_string());
                                    spans.instance = Some(entry.span());
                                }
                            }
                            Some("role") => {
                                if let Some(s) = entry_as_str(entry, ctx) {
                                    matcher.role = Some(s.to_string());
                                    spans.role = Some(entry.span());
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
                "workspace" => {
                    if let Some((s, span)) = expect_single_str(child, ctx) {
                        action.workspace = Some(s.to_string());
                        spans.workspace = Some(span);
                    }
                }
                "size" => {
                    if let Some(size) = parse_size_node(child, ctx) {
                        action.size = Some(size);
                        spans.size = Some(child.span());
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

fn parse_mode(node: &KdlNode, ctx: &mut ParseCtx) -> Option<(ModeConfig, Vec<SourceSpan>)> {
    let mut name: Option<String> = None;
    let mut one_shot = false;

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
                    one_shot = b;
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
    Some((
        ModeConfig {
            name,
            one_shot,
            binds,
        },
        bind_spans,
    ))
}

fn parse_binds_block(node: &KdlNode, ctx: &mut ParseCtx) -> (Vec<Keybind>, Vec<SourceSpan>) {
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
        for entry in bind_node.entries() {
            match entry.name().map(|n| n.value()) {
                Some("allow-when-locked") => {
                    if let Some(b) = entry_as_bool(entry, ctx) {
                        allow_when_locked = b;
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
            });
            spans.push(bind_node.span());
        }
    }

    (binds, spans)
}

fn parse_single_action_block(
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

fn parse_action_node(node: &KdlNode, ctx: &mut ParseCtx) -> Option<ShellAction> {
    match node.name().value() {
        "spawn" => {
            let argv = parse_string_args(node, "spawn", ctx);
            ctx.spans.spawns.push((argv.clone(), node.span()));
            Some(ShellAction::Spawn { argv })
        }
        "close-window" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::Close { target: None }))
        }
        "toggle-fullscreen" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::ToggleFullscreen {
                target: None,
            }))
        }
        "toggle-monocle" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::SetLayout {
                selection: LayoutSelection::Toggle,
            }))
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
        "toggle-floating" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::ToggleFloating {
                target: None,
            }))
        }
        "focus-layer-toggle" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::Focus {
                direction: FocusDirection::ToggleLayer,
            }))
        }
        "reload-config" => {
            expect_no_args(node, ctx);
            Some(ShellAction::ReloadConfig)
        }
        "exit" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Exit)
        }
        "enter-mode" => {
            let (name, span) = expect_single_str(node, ctx)?;
            ctx.spans.mode_references.push((name.to_string(), span));
            Some(ShellAction::EnterMode {
                name: name.to_string(),
            })
        }
        "output-enable" => {
            let (name, span) = expect_single_str(node, ctx)?;
            ctx.spans
                .non_empty_action_args
                .push(("output-enable", name.to_string(), span));
            Some(ShellAction::OutputEnable {
                name: name.to_string(),
            })
        }
        "output-disable" => {
            let (name, span) = expect_single_str(node, ctx)?;
            ctx.spans
                .non_empty_action_args
                .push(("output-disable", name.to_string(), span));
            Some(ShellAction::OutputDisable {
                name: name.to_string(),
            })
        }
        "focus-direction" => {
            let (s, span) = expect_single_str(node, ctx)?;
            let dir = match parse_direction(s) {
                Some(Direction::North) => FocusDirection::North,
                Some(Direction::South) => FocusDirection::South,
                Some(Direction::East) => FocusDirection::East,
                Some(Direction::West) => FocusDirection::West,
                None => {
                    ctx.error_with_help(
                        format!("unknown focus direction '{s}'"),
                        "invalid direction",
                        span,
                        "expected \"west\", \"south\", \"north\", or \"east\"",
                    );
                    return None;
                }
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
        "focus-parent" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::Focus {
                direction: FocusDirection::Parent,
            }))
        }
        "focus-child" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::Focus {
                direction: FocusDirection::Child,
            }))
        }
        "select-extend" => {
            let (s, span) = expect_single_str(node, ctx)?;
            let Some(direction) = parse_direction(s) else {
                ctx.error_with_help(
                    format!("unknown select-extend direction '{s}'"),
                    "invalid direction",
                    span,
                    "expected \"west\", \"south\", \"north\", or \"east\"",
                );
                return None;
            };
            Some(ShellAction::Core(CoreAction::SelectExtend { direction }))
        }
        "select-shrink" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::SelectShrink))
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
                            ctx.spans.preselect_ratios.push((r32, entry.span()));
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
        "preselect-cancel" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::PreselectCancel))
        }
        "insert-receptacle" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::InsertReceptacle))
        }
        "kill-receptacles" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::KillReceptacles))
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
            let (s, span) = expect_single_str(node, ctx)?;
            let Some(direction) = parse_direction(s) else {
                ctx.error_with_help(
                    format!("unknown move direction '{s}'"),
                    "invalid direction",
                    span,
                    "expected west, south, north, or east",
                );
                return None;
            };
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
        "balance" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::Balance { target: None }))
        }
        "equalize" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::Equalize { target: None }))
        }
        "resize" => {
            let pos = positional_entries(node, ctx);
            if pos.len() != 2 {
                ctx.error(
                    "`resize` expects `<direction> <delta-px>`",
                    "expected 2 arguments",
                    node.span(),
                );
                return None;
            }
            let dir_str = entry_as_str(pos[0], ctx)?;
            let Some(direction) = parse_direction(dir_str) else {
                ctx.error(
                    format!("unknown resize direction '{dir_str}'"),
                    "expected west, south, north, or east",
                    pos[0].span(),
                );
                return None;
            };
            let delta_px = entry_as_i32(pos[1], ctx)?;
            Some(ShellAction::Core(CoreAction::Resize {
                direction,
                delta_px,
                target: None,
            }))
        }
        "workspace" => {
            let (name, span) = expect_single_str(node, ctx)?;
            ctx.spans
                .non_empty_action_args
                .push(("workspace", name.to_string(), span));
            Some(ShellAction::Core(CoreAction::FocusWorkspace {
                name: name.to_string(),
            }))
        }
        "move-to-workspace" => {
            let (name, span) = expect_single_str(node, ctx)?;
            ctx.spans
                .non_empty_action_args
                .push(("move-to-workspace", name.to_string(), span));
            Some(ShellAction::Core(CoreAction::MoveToWorkspace {
                name: name.to_string(),
                target: None,
            }))
        }
        "focus-monitor" => {
            let mut target = None;
            for entry in node.entries() {
                match entry.name().map(|n| n.value()) {
                    None => {
                        if target.is_some() {
                            ctx.error(
                                "`focus-monitor` accepts only one target",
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
                                "`focus-monitor` accepts only one target",
                                "duplicate target",
                                entry.span(),
                            );
                        } else if let Some(s) = entry_as_str(entry, ctx) {
                            target = Some(MonitorTarget::Name(s.to_string()));
                        }
                    }
                    Some(other) => ctx.error(
                        format!("unknown property '{other}' on `focus-monitor`"),
                        "unknown property",
                        entry.span(),
                    ),
                }
            }
            match target {
                Some(target) => Some(ShellAction::Core(CoreAction::FocusMonitor { target })),
                None => {
                    ctx.error(
                        "`focus-monitor` requires a direction, \"next\", \"prev\", or output name",
                        "missing monitor target",
                        node.span(),
                    );
                    None
                }
            }
        }
        "toggle-mark" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::ToggleMark))
        }
        "clear-mark" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::ClearMark))
        }
        "swap-mark" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::SwapWithMark))
        }
        "move-mark" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::MoveMarkToFocused))
        }
        "open-receptacle" => {
            let (s, span) = expect_single_str(node, ctx)?;
            let Some(direction) = parse_direction(s) else {
                ctx.error_with_help(
                    format!("unknown open-receptacle direction '{s}'"),
                    "invalid direction",
                    span,
                    "expected \"west\", \"south\", \"north\", or \"east\"",
                );
                return None;
            };
            Some(ShellAction::Core(CoreAction::OpenReceptacle { direction }))
        }
        "collapse-to-leaf" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::CollapseToLeaf))
        }
        "focus-mru" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::FocusMru))
        }
        "visual-start" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::VisualStart))
        }
        "visual-move" => {
            let (s, span) = expect_single_str(node, ctx)?;
            let Some(direction) = parse_direction(s) else {
                ctx.error_with_help(
                    format!("unknown visual-move direction '{s}'"),
                    "invalid direction",
                    span,
                    "expected \"west\", \"south\", \"north\", or \"east\"",
                );
                return None;
            };
            Some(ShellAction::Core(CoreAction::VisualMove { direction }))
        }
        "visual-exit" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::VisualExit))
        }
        "resize-auto-edge" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::ResizeAutoEdge))
        }
        "resize-select-edge" => {
            let (s, span) = expect_single_str(node, ctx)?;
            let Some(direction) = parse_direction(s) else {
                ctx.error_with_help(
                    format!("unknown resize-select-edge direction '{s}'"),
                    "invalid direction",
                    span,
                    "expected \"west\", \"south\", \"north\", or \"east\"",
                );
                return None;
            };
            Some(ShellAction::Core(CoreAction::ResizeSelectEdge {
                direction,
            }))
        }
        "resize-push-edge" => {
            let entries = positional_entries(node, ctx);
            if entries.len() != 2 {
                ctx.error(
                    "`resize-push-edge` expects 2 arguments: <direction> <delta_px>",
                    "expected direction and pixel delta",
                    node.span(),
                );
                return None;
            }
            let dir_str = entry_as_str(entries[0], ctx)?;
            let Some(direction) = parse_direction(dir_str) else {
                ctx.error_with_help(
                    format!("unknown resize-push-edge direction '{dir_str}'"),
                    "invalid direction",
                    entries[0].span(),
                    "expected \"west\", \"south\", \"north\", or \"east\"",
                );
                return None;
            };
            let delta_px = entry_as_i32(entries[1], ctx)?;
            Some(ShellAction::Core(CoreAction::ResizePushEdge {
                direction,
                delta_px,
            }))
        }
        "resize-exit" => {
            expect_no_args(node, ctx);
            Some(ShellAction::Core(CoreAction::ResizeExit))
        }
        "latch-normal" => {
            expect_no_args(node, ctx);
            Some(ShellAction::LatchNormal)
        }
        "step-back-mode" => {
            expect_no_args(node, ctx);
            Some(ShellAction::StepBackMode)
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

fn parse_size_node(node: &KdlNode, ctx: &mut ParseCtx) -> Option<Size> {
    let mut width = None;
    let mut height = None;
    let mut positional = Vec::new();

    for entry in node.entries() {
        match entry.name().map(|n| n.value()) {
            None => positional.push(entry),
            Some("width") => width = entry_as_i32(entry, ctx),
            Some("height") => height = entry_as_i32(entry, ctx),
            Some(other) => ctx.error(
                format!("unknown property '{other}' on `{}`", node.name().value()),
                "expected `width` or `height`",
                entry.span(),
            ),
        }
    }

    if !positional.is_empty() {
        if positional.len() == 2 && width.is_none() && height.is_none() {
            width = entry_as_i32(positional[0], ctx);
            height = entry_as_i32(positional[1], ctx);
        } else {
            ctx.error(
                format!(
                    "`{}` expects either `<width> <height>` or `width=<int> height=<int>`",
                    node.name().value()
                ),
                "invalid size arguments",
                node.span(),
            );
            return None;
        }
    }

    match (width, height) {
        (Some(w), Some(h)) => Some(Size::new(w, h)),
        _ => {
            ctx.error(
                format!("`{}` requires both width and height", node.name().value()),
                "missing width or height",
                node.span(),
            );
            None
        }
    }
}

fn parse_direction(s: &str) -> Option<Direction> {
    match s {
        "north" | "up" => Some(Direction::North),
        "south" | "down" => Some(Direction::South),
        "east" | "right" => Some(Direction::East),
        "west" | "left" => Some(Direction::West),
        _ => None,
    }
}

fn parse_focus_direction(s: &str) -> Option<FocusDirection> {
    match s {
        "north" | "up" => Some(FocusDirection::North),
        "south" | "down" => Some(FocusDirection::South),
        "east" | "right" => Some(FocusDirection::East),
        "west" | "left" => Some(FocusDirection::West),
        "next" => Some(FocusDirection::Next),
        "prev" => Some(FocusDirection::Prev),
        "parent" => Some(FocusDirection::Parent),
        "child" => Some(FocusDirection::Child),
        "tiled" => Some(FocusDirection::Tiled),
        "floating" => Some(FocusDirection::Floating),
        "toggle-layer" => Some(FocusDirection::ToggleLayer),
        _ => None,
    }
}

fn parse_window_type(s: &str) -> Option<WindowType> {
    match s {
        "normal" => Some(WindowType::Normal),
        "dialog" => Some(WindowType::Dialog),
        "utility" => Some(WindowType::Utility),
        "popup" => Some(WindowType::Popup),
        "splash" => Some(WindowType::Splash),
        "toolbar" => Some(WindowType::Toolbar),
        _ => None,
    }
}

fn expect_children<'a>(
    node: &'a KdlNode,
    name: &str,
    ctx: &mut ParseCtx,
) -> Option<&'a KdlDocument> {
    match node.children() {
        Some(children) => Some(children),
        None => {
            ctx.error(
                format!("`{name}` requires a child block `{{ ... }}`"),
                "missing child block",
                node.span(),
            );
            None
        }
    }
}

fn expect_no_args(node: &KdlNode, ctx: &mut ParseCtx) {
    if !node.entries().is_empty() {
        ctx.error(
            format!("`{}` does not accept arguments", node.name().value()),
            "unexpected argument(s)",
            node.span(),
        );
    }
}

fn positional_entries<'a>(node: &'a KdlNode, ctx: &mut ParseCtx) -> Vec<&'a KdlEntry> {
    let mut out = Vec::new();
    for entry in node.entries() {
        if let Some(prop) = entry.name() {
            ctx.error(
                format!(
                    "unexpected property '{}' on `{}`",
                    prop.value(),
                    node.name().value()
                ),
                "unexpected property",
                entry.span(),
            );
        } else {
            out.push(entry);
        }
    }
    out
}

fn parse_string_args(node: &KdlNode, name: &str, ctx: &mut ParseCtx) -> Vec<String> {
    let pos = positional_entries(node, ctx);
    let mut args = Vec::with_capacity(pos.len());
    for entry in pos {
        if let Some(s) = entry.value().as_string() {
            args.push(s.to_string());
        } else {
            ctx.error(
                format!("`{name}` arguments must be strings"),
                "expected string",
                entry.span(),
            );
        }
    }
    args
}

fn expect_single_str<'a>(node: &'a KdlNode, ctx: &mut ParseCtx) -> Option<(&'a str, SourceSpan)> {
    let pos = positional_entries(node, ctx);
    if pos.len() != 1 {
        ctx.error(
            format!("`{}` expects a single string argument", node.name().value()),
            "expected 1 string argument",
            node.span(),
        );
        return None;
    }
    let entry = pos[0];
    match entry.value().as_string() {
        Some(s) => Some((s, entry.span())),
        None => {
            ctx.error(
                format!("`{}` expects a string value", node.name().value()),
                "expected string",
                entry.span(),
            );
            None
        }
    }
}

fn expect_single_bool(node: &KdlNode, ctx: &mut ParseCtx) -> Option<bool> {
    let pos = positional_entries(node, ctx);
    if pos.len() != 1 {
        ctx.error(
            format!(
                "`{}` expects a single boolean argument",
                node.name().value()
            ),
            "expected 1 boolean argument",
            node.span(),
        );
        return None;
    }
    entry_as_bool(pos[0], ctx)
}

fn expect_single_i32(node: &KdlNode, ctx: &mut ParseCtx) -> Option<(i32, SourceSpan)> {
    let pos = positional_entries(node, ctx);
    if pos.len() != 1 {
        ctx.error(
            format!(
                "`{}` expects a single integer argument",
                node.name().value()
            ),
            "expected 1 integer argument",
            node.span(),
        );
        return None;
    }
    let v = entry_as_i32(pos[0], ctx)?;
    Some((v, pos[0].span()))
}

fn expect_single_f64(node: &KdlNode, ctx: &mut ParseCtx) -> Option<(f64, SourceSpan)> {
    let pos = positional_entries(node, ctx);
    if pos.len() != 1 {
        ctx.error(
            format!(
                "`{}` expects a single numeric argument",
                node.name().value()
            ),
            "expected 1 number",
            node.span(),
        );
        return None;
    }
    let v = entry_as_f64(pos[0], ctx)?;
    Some((v, pos[0].span()))
}

fn expect_single_color(node: &KdlNode, ctx: &mut ParseCtx) -> Option<Color> {
    let (s, span) = expect_single_str(node, ctx)?;
    match Color::parse_hex(s) {
        Ok(c) => Some(c),
        Err(err) => {
            ctx.error(err.to_string(), "invalid hex color", span);
            None
        }
    }
}

fn entry_as_str<'a>(entry: &'a KdlEntry, ctx: &mut ParseCtx) -> Option<&'a str> {
    match entry.value().as_string() {
        Some(s) => Some(s),
        None => {
            ctx.error("expected string value", "expected string", entry.span());
            None
        }
    }
}

fn entry_as_bool(entry: &KdlEntry, ctx: &mut ParseCtx) -> Option<bool> {
    match entry.value().as_bool() {
        Some(b) => Some(b),
        None => {
            ctx.error(
                "expected boolean value",
                "expected #true or #false",
                entry.span(),
            );
            None
        }
    }
}

fn entry_as_i32(entry: &KdlEntry, ctx: &mut ParseCtx) -> Option<i32> {
    match entry.value().as_integer() {
        Some(v) => match i32::try_from(v) {
            Ok(n) => Some(n),
            Err(_) => {
                ctx.error(
                    format!("integer {v} out of 32-bit range"),
                    "out of range",
                    entry.span(),
                );
                None
            }
        },
        None => {
            ctx.error("expected integer value", "expected integer", entry.span());
            None
        }
    }
}

fn entry_as_f64(entry: &KdlEntry, ctx: &mut ParseCtx) -> Option<f64> {
    if let Some(f) = entry.value().as_float() {
        Some(f)
    } else if let Some(i) = entry.value().as_integer() {
        Some(i as f64)
    } else {
        ctx.error("expected numeric value", "expected number", entry.span());
        None
    }
}
