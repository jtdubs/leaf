//! Declarative KDL parser mapping `config.kdl` into [`Config`] with source-span tracking.

mod actions;
mod blocks;

use std::path::{Path, PathBuf};
use std::{env, fs, io};

use kdl::{KdlDocument, KdlEntry, KdlNode};
use leaf_core::{Direction, FocusDirection, Size, WindowType};
use miette::{NamedSource, SourceSpan};

use crate::schema::{Color, Config, ModeConfig};
use crate::validate::{
    ConfigError, LocatedSpan, SourceId, SpanTable, ValidationIssue, syntax_error_from_kdl,
    validate_config,
};

use self::actions::parse_binds_block;
use self::blocks::{
    parse_cursor, parse_environment, parse_general, parse_gestures, parse_input, parse_mode,
    parse_output_device, parse_output_port, parse_output_virtual, parse_switches, parse_theme,
    parse_window_rule, parse_workspace, parse_xwayland,
};

/// Maximum allowed nesting depth for `include` directives (root file is depth 0).
pub const MAX_INCLUDE_DEPTH: usize = 16;

/// Maximum total number of `include` expansions allowed across a single config load
/// (prevents exponential diamond-DAG amplification).
pub const MAX_TOTAL_INCLUDES: usize = 256;

/// Maximum size in bytes of any single configuration file (root or `include`d) (4 MiB).
pub const MAX_CONFIG_FILE_BYTES: u64 = 4 * 1024 * 1024;

fn read_bounded_config_file(path: &Path) -> io::Result<String> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("config path '{}' is not a regular file", path.display()),
        ));
    }
    if meta.len() > MAX_CONFIG_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "config file '{}' exceeds maximum size of {} bytes (got {} bytes)",
                path.display(),
                MAX_CONFIG_FILE_BYTES,
                meta.len()
            ),
        ));
    }
    fs::read_to_string(path)
}

/// Parse and semantically validate a KDL configuration string.
pub fn parse_and_validate(source_name: &str, input: &str) -> Result<Config, ConfigError> {
    parse_and_validate_inner(source_name, input, None)
}

/// Read, parse, and semantically validate a KDL configuration file from disk, resolving any
/// top-level `include` directives relative to the including file's parent directory.
pub fn load_from_path(path: &Path) -> Result<Config, ConfigError> {
    let contents = read_bounded_config_file(path).map_err(|source| ConfigError::Io {
        path: path.display().to_string(),
        source,
    })?;
    parse_and_validate_inner(&path.display().to_string(), &contents, Some(path))
}

fn parse_and_validate_inner(
    source_name: &str,
    input: &str,
    root_path: Option<&Path>,
) -> Result<Config, ConfigError> {
    let doc = KdlDocument::parse(input)
        .map_err(|kdl_err| syntax_error_from_kdl(source_name, input, kdl_err))?;
    let mut ctx = ParseCtx::new(source_name, input, root_path);
    let mut config = Config::default();
    let base_dir = root_path.and_then(Path::parent);
    parse_document_into(&doc, base_dir, &mut config, &mut ctx)?;

    let mut issues = ctx.issues;
    issues.extend(validate_config(&config, &ctx.spans));

    if issues.is_empty() {
        Ok(config)
    } else {
        let errors = issues
            .into_iter()
            .map(|issue| issue.into_diagnostic(&ctx.sources))
            .collect::<Vec<_>>();
        Err(ConfigError::Validation {
            count: errors.len(),
            errors,
        })
    }
}

pub(super) struct ParseCtx {
    pub(super) sources: Vec<NamedSource<String>>,
    pub(super) current_source: SourceId,
    pub(super) spans: SpanTable,
    pub(super) issues: Vec<ValidationIssue>,
    pub(super) include_stack: Vec<PathBuf>,
    pub(super) include_depth: usize,
    pub(super) total_includes: usize,
}

impl ParseCtx {
    fn new(source_name: &str, input: &str, root_path: Option<&Path>) -> Self {
        let src = NamedSource::new(source_name, input.to_string());
        let mut include_stack = Vec::new();
        if let Some(path) = root_path {
            let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            include_stack.push(canonical);
        }
        Self {
            sources: vec![src],
            current_source: SourceId(0),
            spans: SpanTable::default(),
            issues: Vec::new(),
            include_stack,
            include_depth: 0,
            total_includes: 0,
        }
    }

    pub(super) fn loc(&self, span: SourceSpan) -> LocatedSpan {
        LocatedSpan::new(self.current_source, span)
    }

    pub(super) fn error(
        &mut self,
        message: impl Into<String>,
        label: impl Into<String>,
        span: SourceSpan,
    ) {
        self.issues
            .push(ValidationIssue::new(message, label, self.loc(span), None));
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
            self.loc(span),
            Some(help.into()),
        ));
    }
}

fn parse_document_into(
    doc: &KdlDocument,
    base_dir: Option<&Path>,
    config: &mut Config,
    ctx: &mut ParseCtx,
) -> Result<(), ConfigError> {
    for node in doc.nodes() {
        match node.name().value() {
            "include" => parse_include(node, base_dir, config, ctx)?,
            "general" => parse_general(node, &mut config.general, ctx),
            "theme" => parse_theme(node, &mut config.theme, ctx),
            "cursor" => parse_cursor(node, &mut config.cursor, ctx),
            "input" => parse_input(node, &mut config.input, ctx),
            "gestures" => parse_gestures(node, &mut config.gestures, ctx),
            "output-port" => {
                if let Some((out_cfg, out_spans)) = parse_output_port(node, ctx) {
                    config.outputs.push(out_cfg);
                    ctx.spans.outputs.push(out_spans);
                }
            }
            "output-device" => {
                if let Some((out_cfg, out_spans)) = parse_output_device(node, ctx) {
                    config.outputs.push(out_cfg);
                    ctx.spans.outputs.push(out_spans);
                }
            }
            "output-virtual" => {
                if let Some((out_cfg, out_spans)) = parse_output_virtual(node, ctx) {
                    config.outputs.push(out_cfg);
                    ctx.spans.outputs.push(out_spans);
                }
            }
            "workspace" => {
                if let Some(ws_cfg) = parse_workspace(node, ctx) {
                    config.workspaces.push(ws_cfg);
                    ctx.spans.workspaces.push(ctx.loc(node.span()));
                }
            }
            "xwayland" => parse_xwayland(node, &mut config.xwayland, ctx),
            "environment" => parse_environment(node, &mut config.environment, ctx),
            "spawn-at-startup" => {
                let argv = parse_string_args(node, "spawn-at-startup", ctx);
                config.spawn_at_startup.push(argv);
                ctx.spans.spawn_at_startup.push(ctx.loc(node.span()));
            }
            "spawn-on-reload" => {
                let argv = parse_string_args(node, "spawn-on-reload", ctx);
                config.spawn_on_reload.push(argv);
                ctx.spans.spawn_on_reload.push(ctx.loc(node.span()));
            }
            "switches" => parse_switches(node, &mut config.switches, ctx),
            "window-rule" => {
                let (rule, rule_spans) = parse_window_rule(node, ctx);
                config.window_rules.push(rule);
                ctx.spans.window_rules.push(rule_spans);
            }
            "binds" => {
                expect_no_args(node, ctx);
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
                if let Some(parsed) = parse_mode(node, ctx) {
                    let entry =
                        config
                            .modes
                            .entry(parsed.name.clone())
                            .or_insert_with(|| ModeConfig {
                                name: parsed.name.clone(),
                                one_shot: parsed.one_shot.unwrap_or(false),
                                binds: Vec::new(),
                            });
                    if let Some(flag) = parsed.one_shot {
                        entry.one_shot = flag;
                    }
                    entry.binds.extend(parsed.binds);
                    ctx.spans
                        .mode_bind_spans
                        .entry(parsed.name)
                        .or_default()
                        .extend(parsed.bind_spans);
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

    Ok(())
}

fn parse_include(
    node: &KdlNode,
    base_dir: Option<&Path>,
    config: &mut Config,
    ctx: &mut ParseCtx,
) -> Result<(), ConfigError> {
    if node.children().is_some() {
        ctx.error(
            "`include` does not accept a child block",
            "unexpected child block",
            node.span(),
        );
    }

    let mut raw_path: Option<(String, SourceSpan)> = None;
    let mut optional = false;

    for entry in node.entries() {
        match entry.name().map(|n| n.value()) {
            None => {
                if raw_path.is_some() {
                    ctx.error(
                        "`include` accepts only one positional path argument",
                        "extra positional argument",
                        entry.span(),
                    );
                } else if let Some(s) = entry.value().as_string() {
                    raw_path = Some((s.to_string(), entry.span()));
                } else {
                    ctx.error(
                        "`include` path must be a string",
                        "expected string",
                        entry.span(),
                    );
                }
            }
            Some("optional") => {
                if let Some(b) = entry_as_bool(entry, ctx) {
                    optional = b;
                }
            }
            Some(other) => {
                ctx.error(
                    format!("unknown property '{other}' on `include`"),
                    "unknown property",
                    entry.span(),
                );
            }
        }
    }

    let Some((raw_path, path_span)) = raw_path else {
        ctx.error(
            "`include` requires a file path argument",
            "missing include path",
            node.span(),
        );
        return Ok(());
    };
    if raw_path.trim().is_empty() {
        ctx.error(
            "`include` path cannot be empty",
            "empty include path",
            path_span,
        );
        return Ok(());
    }

    let Some(resolved) = resolve_include_path(&raw_path, base_dir, path_span, ctx) else {
        return Ok(());
    };

    if ctx.include_depth >= MAX_INCLUDE_DEPTH {
        ctx.error(
            format!(
                "maximum include depth ({MAX_INCLUDE_DEPTH}) exceeded while including '{}'",
                resolved.display()
            ),
            "include nesting too deep",
            path_span,
        );
        return Ok(());
    }

    if ctx.total_includes >= MAX_TOTAL_INCLUDES {
        ctx.error(
            format!(
                "maximum total includes ({MAX_TOTAL_INCLUDES}) exceeded while including '{}'",
                resolved.display()
            ),
            "too many includes",
            path_span,
        );
        return Ok(());
    }

    let canonical = match fs::canonicalize(&resolved) {
        Ok(c) => c,
        Err(err) if optional && err.kind() == io::ErrorKind::NotFound => {
            return Ok(());
        }
        Err(err) => {
            ctx.error(
                format!(
                    "failed to read included config file '{}': {err}",
                    resolved.display()
                ),
                "cannot read included file",
                path_span,
            );
            return Ok(());
        }
    };

    if let Some(cycle_start) = ctx.include_stack.iter().position(|p| p == &canonical) {
        let mut chain: Vec<String> = ctx.include_stack[cycle_start..]
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        chain.push(canonical.display().to_string());
        ctx.error(
            format!("include cycle detected: {}", chain.join(" -> ")),
            "cyclic include",
            path_span,
        );
        return Ok(());
    }

    let contents = match read_bounded_config_file(&canonical) {
        Ok(c) => c,
        Err(err) if optional && err.kind() == io::ErrorKind::NotFound => {
            return Ok(());
        }
        Err(err) => {
            ctx.error(
                format!(
                    "failed to read included config file '{}': {err}",
                    resolved.display()
                ),
                "cannot read included file",
                path_span,
            );
            return Ok(());
        }
    };

    let display_name = resolved.display().to_string();
    let child_doc = KdlDocument::parse(&contents)
        .map_err(|kdl_err| syntax_error_from_kdl(&display_name, &contents, kdl_err))?;

    let child_source_id = SourceId(ctx.sources.len());
    ctx.sources.push(NamedSource::new(display_name, contents));
    let prev_source = ctx.current_source;
    ctx.current_source = child_source_id;
    ctx.include_stack.push(canonical);
    ctx.include_depth += 1;
    ctx.total_includes += 1;

    let res = parse_document_into(&child_doc, resolved.parent(), config, ctx);

    ctx.include_depth -= 1;
    ctx.include_stack.pop();
    ctx.current_source = prev_source;

    res
}

fn resolve_include_path(
    raw: &str,
    base_dir: Option<&Path>,
    path_span: SourceSpan,
    ctx: &mut ParseCtx,
) -> Option<PathBuf> {
    if raw == "~" || raw.starts_with("~/") {
        let Some(home) = env::var("HOME").ok().filter(|h| !h.is_empty()) else {
            ctx.error(
                "cannot expand '~/' in `include` path because $HOME is not set",
                "$HOME is unset",
                path_span,
            );
            return None;
        };
        let rest = raw.strip_prefix("~/").unwrap_or("");
        let mut expanded = PathBuf::from(home);
        if !rest.is_empty() {
            expanded.push(rest);
        }
        return Some(expanded);
    }

    let path = PathBuf::from(raw);
    if path.is_absolute() {
        Some(path)
    } else if let Some(dir) = base_dir {
        Some(dir.join(path))
    } else {
        ctx.error(
            format!(
                "relative `include` path '{raw}' is not allowed when parsing configuration without a file path"
            ),
            "relative include requires a file path",
            path_span,
        );
        None
    }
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

pub(super) fn expect_single_i64(node: &KdlNode, ctx: &mut ParseCtx) -> Option<(i64, SourceSpan)> {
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
    let v = entry_as_i64(pos[0], ctx)?;
    Some((v, pos[0].span()))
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

pub(super) fn entry_as_i64(entry: &KdlEntry, ctx: &mut ParseCtx) -> Option<i64> {
    match entry.value().as_integer() {
        Some(v) => match i64::try_from(v) {
            Ok(n) => Some(n),
            Err(_) => {
                ctx.error(
                    format!("integer {v} out of 64-bit range"),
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
