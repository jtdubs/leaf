//! Declarative KDL parser mapping `config.kdl` into [`Config`] with source-span tracking.

mod actions;
mod blocks;

use std::fs;
use std::path::Path;

use kdl::{KdlDocument, KdlEntry, KdlNode};
use leaf_core::{Direction, FocusDirection, Size, WindowType};
use miette::{NamedSource, SourceSpan};

use crate::schema::{Color, Config, ModeConfig};
use crate::validate::{ConfigError, SpanTable, ValidationIssue, validate_config};

use self::actions::parse_binds_block;
use self::blocks::{
    parse_cursor, parse_general, parse_input, parse_mode, parse_output, parse_switches,
    parse_theme, parse_window_rule, parse_workspace,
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
pub(super) struct ParseCtx {
    pub(super) spans: SpanTable,
    pub(super) issues: Vec<ValidationIssue>,
}

impl ParseCtx {
    pub(super) fn error(
        &mut self,
        message: impl Into<String>,
        label: impl Into<String>,
        span: SourceSpan,
    ) {
        self.issues
            .push(ValidationIssue::new(message, label, span, None));
    }

    pub(super) fn error_with_help(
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

pub(super) fn parse_size_node(node: &KdlNode, ctx: &mut ParseCtx) -> Option<Size> {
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

pub(super) fn parse_direction(s: &str) -> Option<Direction> {
    match s {
        "north" | "up" => Some(Direction::North),
        "south" | "down" => Some(Direction::South),
        "east" | "right" => Some(Direction::East),
        "west" | "left" => Some(Direction::West),
        _ => None,
    }
}

pub(super) fn parse_focus_direction(s: &str) -> Option<FocusDirection> {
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

pub(super) fn parse_window_type(s: &str) -> Option<WindowType> {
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

pub(super) fn expect_children<'a>(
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

pub(super) fn expect_no_args(node: &KdlNode, ctx: &mut ParseCtx) {
    if !node.entries().is_empty() {
        ctx.error(
            format!("`{}` does not accept arguments", node.name().value()),
            "unexpected argument(s)",
            node.span(),
        );
    }
}

pub(super) fn positional_entries<'a>(node: &'a KdlNode, ctx: &mut ParseCtx) -> Vec<&'a KdlEntry> {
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

pub(super) fn parse_string_args(node: &KdlNode, name: &str, ctx: &mut ParseCtx) -> Vec<String> {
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

pub(super) fn expect_single_str<'a>(
    node: &'a KdlNode,
    ctx: &mut ParseCtx,
) -> Option<(&'a str, SourceSpan)> {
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

pub(super) fn expect_single_bool(node: &KdlNode, ctx: &mut ParseCtx) -> Option<bool> {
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

pub(super) fn expect_single_i32(node: &KdlNode, ctx: &mut ParseCtx) -> Option<(i32, SourceSpan)> {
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

pub(super) fn expect_single_f64(node: &KdlNode, ctx: &mut ParseCtx) -> Option<(f64, SourceSpan)> {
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

pub(super) fn expect_single_color(node: &KdlNode, ctx: &mut ParseCtx) -> Option<Color> {
    let (s, span) = expect_single_str(node, ctx)?;
    match Color::parse_hex(s) {
        Ok(c) => Some(c),
        Err(err) => {
            ctx.error(err.to_string(), "invalid hex color", span);
            None
        }
    }
}

pub(super) fn entry_as_str<'a>(entry: &'a KdlEntry, ctx: &mut ParseCtx) -> Option<&'a str> {
    match entry.value().as_string() {
        Some(s) => Some(s),
        None => {
            ctx.error("expected string value", "expected string", entry.span());
            None
        }
    }
}

pub(super) fn entry_as_bool(entry: &KdlEntry, ctx: &mut ParseCtx) -> Option<bool> {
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

pub(super) fn entry_as_i32(entry: &KdlEntry, ctx: &mut ParseCtx) -> Option<i32> {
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

pub(super) fn entry_as_f64(entry: &KdlEntry, ctx: &mut ParseCtx) -> Option<f64> {
    if let Some(f) = entry.value().as_float() {
        Some(f)
    } else if let Some(i) = entry.value().as_integer() {
        Some(i as f64)
    } else {
        ctx.error("expected numeric value", "expected number", entry.span());
        None
    }
}
