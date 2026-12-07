//! Side-effect-free semantic validation with `miette` source-span diagnostics.

use std::collections::{HashMap, HashSet};
use std::io;

use leaf_core::{CoreAction, MAX_RATIO, MIN_RATIO};
use leaf_ipc::ShellAction;
use miette::{Diagnostic, NamedSource, SourceSpan};
use regex::Regex;
use thiserror::Error;

use crate::schema::{Config, Modifier};

/// A single diagnostic pointing to a specific span in the KDL source.
#[derive(Debug, Error, Diagnostic)]
#[error("{message}")]
pub struct ConfigDiagnostic {
    #[source_code]
    pub src: NamedSource<String>,
    #[label("{label}")]
    pub span: SourceSpan,
    pub message: String,
    pub label: String,
    #[help]
    pub help: Option<String>,
}

/// Top-level error returned when reading, parsing, or validating a `leaf` config.
#[derive(Debug, Error, Diagnostic)]
pub enum ConfigError {
    #[error("failed to read config file '{path}': {source}")]
    Io {
        path: String,
        #[source]
        source: io::Error,
    },

    #[error("KDL syntax error in config")]
    #[diagnostic(transparent)]
    Syntax(#[from] kdl::KdlError),

    #[error("configuration contains {count} error(s)")]
    Validation {
        count: usize,
        #[related]
        errors: Vec<ConfigDiagnostic>,
    },
}

/// Span-carrying issue collected during parsing or semantic validation before attaching source text.
#[derive(Debug, Clone)]
pub struct ValidationIssue {
    pub message: String,
    pub label: String,
    pub span: SourceSpan,
    pub help: Option<String>,
}

impl ValidationIssue {
    #[must_use]
    pub fn new(
        message: impl Into<String>,
        label: impl Into<String>,
        span: SourceSpan,
        help: Option<String>,
    ) -> Self {
        Self {
            message: message.into(),
            label: label.into(),
            span,
            help,
        }
    }

    #[must_use]
    pub fn into_diagnostic(self, src: NamedSource<String>) -> ConfigDiagnostic {
        ConfigDiagnostic {
            src,
            span: self.span,
            message: self.message,
            label: self.label,
            help: self.help,
        }
    }
}

/// Optional source spans recorded by the parser so semantic checks can point to exact KDL tokens.
#[derive(Debug, Default)]
pub struct SpanTable {
    pub inner_gap: Option<SourceSpan>,
    pub outer_gap: Option<SourceSpan>,
    pub quasi_mode: Option<SourceSpan>,
    pub default_floating_size: Option<SourceSpan>,
    pub border_width: Option<SourceSpan>,
    pub cursor_theme: Option<SourceSpan>,
    pub cursor_size: Option<SourceSpan>,
    pub repeat_delay: Option<SourceSpan>,
    pub repeat_rate: Option<SourceSpan>,
    pub accel_speed: Option<SourceSpan>,
    pub outputs: Vec<OutputSpans>,
    pub workspaces: Vec<SourceSpan>,
    pub spawn_at_startup: Vec<SourceSpan>,
    pub window_rules: Vec<WindowRuleSpans>,
    pub mode_bind_spans: HashMap<String, Vec<SourceSpan>>,
    pub mode_references: Vec<(String, SourceSpan)>,
    pub preselect_ratios: Vec<(f32, SourceSpan)>,
    pub spawns: Vec<(Vec<String>, SourceSpan)>,
    pub non_empty_action_args: Vec<(&'static str, String, SourceSpan)>,
}

#[derive(Debug)]
pub struct OutputSpans {
    pub node: SourceSpan,
    pub scale: Option<SourceSpan>,
}

#[derive(Debug)]
pub struct WindowRuleSpans {
    pub node: SourceSpan,
    pub app_id: Option<SourceSpan>,
    pub title: Option<SourceSpan>,
    pub class: Option<SourceSpan>,
    pub instance: Option<SourceSpan>,
    pub role: Option<SourceSpan>,
    pub workspace: Option<SourceSpan>,
    pub size: Option<SourceSpan>,
}

impl WindowRuleSpans {
    #[must_use]
    pub const fn new(node: SourceSpan) -> Self {
        Self {
            node,
            app_id: None,
            title: None,
            class: None,
            instance: None,
            role: None,
            workspace: None,
            size: None,
        }
    }
}

/// Run side-effect-free semantic validation against a parsed [`Config`].
#[must_use]
pub fn validate_config(config: &Config, spans: &SpanTable) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    let fallback_span: SourceSpan = (0usize, 0usize).into();

    // General numeric bounds.
    if config.general.inner_gap < 0 {
        issues.push(ValidationIssue::new(
            format!(
                "inner-gap must be non-negative (got {})",
                config.general.inner_gap
            ),
            "must be >= 0",
            spans.inner_gap.unwrap_or(fallback_span),
            None,
        ));
    }
    if config.general.outer_gap < 0 {
        issues.push(ValidationIssue::new(
            format!(
                "outer-gap must be non-negative (got {})",
                config.general.outer_gap
            ),
            "must be >= 0",
            spans.outer_gap.unwrap_or(fallback_span),
            None,
        ));
    }
    if config.general.default_floating_size.width <= 0
        || config.general.default_floating_size.height <= 0
    {
        issues.push(ValidationIssue::new(
            format!(
                "default-floating-size dimensions must be positive (got {}x{})",
                config.general.default_floating_size.width,
                config.general.default_floating_size.height
            ),
            "width and height must be >= 1",
            spans.default_floating_size.unwrap_or(fallback_span),
            None,
        ));
    }

    // Theme bounds.
    if config.theme.border_width < 0 {
        issues.push(ValidationIssue::new(
            format!(
                "border-width must be non-negative (got {})",
                config.theme.border_width
            ),
            "must be >= 0",
            spans.border_width.unwrap_or(fallback_span),
            None,
        ));
    }

    // Cursor bounds.
    if let Some(theme) = &config.cursor.theme
        && theme.trim().is_empty()
    {
        issues.push(ValidationIssue::new(
            "cursor theme name cannot be empty",
            "empty cursor theme",
            spans.cursor_theme.unwrap_or(fallback_span),
            None,
        ));
    }
    if let Some(size) = config.cursor.size
        && !(8..=128).contains(&size)
    {
        issues.push(ValidationIssue::new(
            format!("cursor size must be within 8..=128 (got {size})"),
            "expected value between 8 and 128",
            spans.cursor_size.unwrap_or(fallback_span),
            None,
        ));
    }

    // Input bounds.
    if config.input.keyboard.repeat_delay < 0 {
        issues.push(ValidationIssue::new(
            format!(
                "repeat-delay must be non-negative (got {})",
                config.input.keyboard.repeat_delay
            ),
            "must be >= 0",
            spans.repeat_delay.unwrap_or(fallback_span),
            None,
        ));
    }
    if config.input.keyboard.repeat_rate < 0 {
        issues.push(ValidationIssue::new(
            format!(
                "repeat-rate must be non-negative (got {})",
                config.input.keyboard.repeat_rate
            ),
            "must be >= 0",
            spans.repeat_rate.unwrap_or(fallback_span),
            None,
        ));
    }
    if let Some(speed) = config.input.touchpad.accel_speed
        && (!speed.is_finite() || !(-1.0..=1.0).contains(&speed))
    {
        issues.push(ValidationIssue::new(
            format!("touchpad accel-speed must be within -1.0..=1.0 (got {speed})"),
            "expected value between -1.0 and 1.0",
            spans.accel_speed.unwrap_or(fallback_span),
            None,
        ));
    }

    // Outputs: unique names, valid scales, valid modes.
    let mut seen_outputs: HashSet<&str> = HashSet::new();
    for (idx, out) in config.outputs.iter().enumerate() {
        let out_spans = spans.outputs.get(idx);
        let node_span = out_spans.map_or(fallback_span, |s| s.node);
        if out.name.trim().is_empty() {
            issues.push(ValidationIssue::new(
                "output name cannot be empty",
                "empty output name",
                node_span,
                None,
            ));
        } else if !seen_outputs.insert(out.name.as_str()) {
            issues.push(ValidationIssue::new(
                format!("duplicate output block for '{}'", out.name),
                "duplicate output declaration",
                node_span,
                Some("merge settings into a single `output` block per connector".to_string()),
            ));
        }
        if let Some(scale) = out.scale
            && (!scale.is_finite() || scale <= 0.0)
        {
            issues.push(ValidationIssue::new(
                format!("output '{}' scale must be > 0 (got {scale})", out.name),
                "must be a positive number",
                out_spans.and_then(|s| s.scale).unwrap_or(node_span),
                None,
            ));
        }
    }

    // Workspaces: non-empty unique names.
    let mut seen_workspaces: HashSet<&str> = HashSet::new();
    for (idx, ws) in config.workspaces.iter().enumerate() {
        let span = spans.workspaces.get(idx).copied().unwrap_or(fallback_span);
        if ws.name.trim().is_empty() {
            issues.push(ValidationIssue::new(
                "workspace name cannot be empty",
                "empty workspace name",
                span,
                None,
            ));
        } else if !seen_workspaces.insert(ws.name.as_str()) {
            issues.push(ValidationIssue::new(
                format!("duplicate workspace block for '{}'", ws.name),
                "duplicate workspace declaration",
                span,
                Some("merge settings into a single `workspace` block per name".to_string()),
            ));
        }
    }

    // Startup commands: non-empty argv.
    for (idx, argv) in config.spawn_at_startup.iter().enumerate() {
        if argv.is_empty() || argv[0].trim().is_empty() {
            let span = spans
                .spawn_at_startup
                .get(idx)
                .copied()
                .unwrap_or(fallback_span);
            issues.push(ValidationIssue::new(
                "spawn-at-startup requires a non-empty command",
                "missing executable name",
                span,
                None,
            ));
        }
    }

    // Window rules: valid regexes, non-empty workspace name, and positive sizes.
    for (idx, rule) in config.window_rules.iter().enumerate() {
        let rule_spans = spans.window_rules.get(idx);
        let node_span = rule_spans.map_or(fallback_span, |s| s.node);
        let regex_fields: [(&str, Option<&String>, Option<SourceSpan>); 5] = [
            (
                "app-id",
                rule.matcher.app_id.as_ref(),
                rule_spans.and_then(|s| s.app_id),
            ),
            (
                "title",
                rule.matcher.title.as_ref(),
                rule_spans.and_then(|s| s.title),
            ),
            (
                "class",
                rule.matcher.class.as_ref(),
                rule_spans.and_then(|s| s.class),
            ),
            (
                "instance",
                rule.matcher.instance.as_ref(),
                rule_spans.and_then(|s| s.instance),
            ),
            (
                "role",
                rule.matcher.role.as_ref(),
                rule_spans.and_then(|s| s.role),
            ),
        ];
        for (field, pat, field_span) in regex_fields {
            if let Some(pattern) = pat
                && let Err(err) = Regex::new(pattern)
            {
                issues.push(ValidationIssue::new(
                    format!("invalid regex in window-rule `{field}`: {err}"),
                    "invalid regular expression",
                    field_span.unwrap_or(node_span),
                    None,
                ));
            }
        }
        if let Some(ws_name) = &rule.action.workspace
            && ws_name.trim().is_empty()
        {
            issues.push(ValidationIssue::new(
                "window-rule workspace name cannot be empty",
                "empty workspace name",
                rule_spans.and_then(|s| s.workspace).unwrap_or(node_span),
                None,
            ));
        }
        if let Some(size) = rule.action.size
            && (size.width <= 0 || size.height <= 0)
        {
            issues.push(ValidationIssue::new(
                format!(
                    "window-rule size must have positive dimensions (got {}x{})",
                    size.width, size.height
                ),
                "width and height must be >= 1",
                rule_spans.and_then(|s| s.size).unwrap_or(node_span),
                None,
            ));
        }
    }

    // Modes: unique key chords per mode.
    for (mode_name, mode) in &config.modes {
        let mut seen_chords: HashSet<(&[Modifier], &str)> = HashSet::new();
        let bind_spans = spans.mode_bind_spans.get(mode_name);
        for (idx, bind) in mode.binds.iter().enumerate() {
            let key = (bind.chord.modifiers.as_slice(), bind.chord.key.as_str());
            if !seen_chords.insert(key) {
                let span = bind_spans
                    .and_then(|v| v.get(idx))
                    .copied()
                    .unwrap_or(fallback_span);
                issues.push(ValidationIssue::new(
                    format!(
                        "duplicate keybinding '{}' in mode '{mode_name}'",
                        bind.chord.raw
                    ),
                    "duplicate keybinding",
                    span,
                    Some("remove or rebind one of the conflicting chords in this mode".to_string()),
                ));
            }
        }
    }

    // Mode reference validation (from KDL spans).
    for (target_mode, span) in &spans.mode_references {
        if target_mode != "default" && !config.modes.contains_key(target_mode) {
            issues.push(ValidationIssue::new(
                format!("enter-mode references unknown mode '{target_mode}'"),
                "unknown mode",
                *span,
                Some(format!("define a `mode \"{target_mode}\" {{ ... }}` block")),
            ));
        }
    }

    // Preselect ratios (from KDL spans).
    for &(ratio, span) in &spans.preselect_ratios {
        if !ratio.is_finite() || !(MIN_RATIO..=MAX_RATIO).contains(&ratio) {
            issues.push(ValidationIssue::new(
                format!("preselect ratio {ratio} out of range ({MIN_RATIO}..={MAX_RATIO})"),
                "ratio out of bounds",
                span,
                None,
            ));
        }
    }

    // Spawn commands (from KDL spans).
    for (argv, span) in &spans.spawns {
        if argv.is_empty() || argv[0].trim().is_empty() {
            issues.push(ValidationIssue::new(
                "spawn action requires a non-empty command",
                "missing executable name",
                *span,
                None,
            ));
        }
    }

    // Non-empty string arguments on actions (from KDL spans).
    for (action_name, arg, span) in &spans.non_empty_action_args {
        if arg.trim().is_empty() {
            issues.push(ValidationIssue::new(
                format!("{action_name} requires a non-empty argument"),
                "empty argument",
                *span,
                None,
            ));
        }
    }

    if config.general.quasi_modifier.is_some()
        && config.general.quasi_mode != "default"
        && !config.modes.contains_key(&config.general.quasi_mode)
    {
        issues.push(ValidationIssue::new(
            format!(
                "quasi-mode references unknown mode '{}'",
                config.general.quasi_mode
            ),
            "unknown quasi-mode",
            spans.quasi_mode.unwrap_or(fallback_span),
            Some(
                "define a matching `mode \"...\" { ... }` block or set `quasi-modifier \"none\"`"
                    .to_string(),
            ),
        ));
    }

    // Fallback action scan for any category not populated in `SpanTable` (e.g. programmatic configs).
    let check_modes_fallback = spans.mode_references.is_empty();
    let check_ratios_fallback = spans.preselect_ratios.is_empty();
    let check_spawns_fallback = spans.spawns.is_empty();
    let check_non_empty_args_fallback = spans.non_empty_action_args.is_empty();
    if check_modes_fallback
        || check_ratios_fallback
        || check_spawns_fallback
        || check_non_empty_args_fallback
    {
        let mut all_actions: Vec<&ShellAction> = Vec::new();
        for mode in config.modes.values() {
            for bind in &mode.binds {
                all_actions.push(&bind.action);
            }
        }
        if let Some(a) = &config.switches.lid_close {
            all_actions.push(a);
        }
        if let Some(a) = &config.switches.lid_open {
            all_actions.push(a);
        }
        for action in all_actions {
            match action {
                ShellAction::EnterMode { name }
                    if check_modes_fallback
                        && name != "default"
                        && !config.modes.contains_key(name) =>
                {
                    issues.push(ValidationIssue::new(
                        format!("enter-mode references unknown mode '{name}'"),
                        "unknown mode",
                        fallback_span,
                        None,
                    ));
                }
                ShellAction::Spawn { argv }
                    if check_spawns_fallback && (argv.is_empty() || argv[0].trim().is_empty()) =>
                {
                    issues.push(ValidationIssue::new(
                        "spawn action requires a non-empty command",
                        "missing executable name",
                        fallback_span,
                        None,
                    ));
                }
                ShellAction::Core(CoreAction::Preselect {
                    ratio: Some(ratio), ..
                }) if check_ratios_fallback
                    && (!ratio.is_finite() || !(MIN_RATIO..=MAX_RATIO).contains(ratio)) =>
                {
                    issues.push(ValidationIssue::new(
                        format!("preselect ratio {ratio} out of range ({MIN_RATIO}..={MAX_RATIO})"),
                        "ratio out of bounds",
                        fallback_span,
                        None,
                    ));
                }
                ShellAction::Core(CoreAction::FocusWorkspace { name })
                    if check_non_empty_args_fallback && name.trim().is_empty() =>
                {
                    issues.push(ValidationIssue::new(
                        "workspace requires a non-empty argument",
                        "empty argument",
                        fallback_span,
                        None,
                    ));
                }
                ShellAction::Core(CoreAction::MoveToWorkspace { name, .. })
                    if check_non_empty_args_fallback && name.trim().is_empty() =>
                {
                    issues.push(ValidationIssue::new(
                        "move-to-workspace requires a non-empty argument",
                        "empty argument",
                        fallback_span,
                        None,
                    ));
                }
                ShellAction::OutputEnable { name }
                    if check_non_empty_args_fallback && name.trim().is_empty() =>
                {
                    issues.push(ValidationIssue::new(
                        "output-enable requires a non-empty argument",
                        "empty argument",
                        fallback_span,
                        None,
                    ));
                }
                ShellAction::OutputDisable { name }
                    if check_non_empty_args_fallback && name.trim().is_empty() =>
                {
                    issues.push(ValidationIssue::new(
                        "output-disable requires a non-empty argument",
                        "empty argument",
                        fallback_span,
                        None,
                    ));
                }
                _ => {}
            }
        }
    }

    issues
}

/// Validate a programmatically constructed [`Config`] without KDL source spans.
pub fn validate_config_standalone(config: &Config) -> Result<(), Vec<String>> {
    let issues = validate_config(config, &SpanTable::default());
    if issues.is_empty() {
        Ok(())
    } else {
        Err(issues.into_iter().map(|i| i.message).collect())
    }
}
