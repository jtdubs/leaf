//! Side-effect-free semantic validation with `miette` source-span diagnostics.

use std::collections::{HashMap, HashSet};
use std::io;

use leaf_core::{CoreAction, WindowBorder};
use leaf_ipc::ShellAction;
use miette::{Diagnostic, NamedSource, SourceSpan};
use regex::Regex;
use thiserror::Error;

use crate::schema::{
    Config, Modifier, OutputDeviceMatch, OutputTarget, VrrMode, XWaylandScale,
    is_valid_keysym_syntax,
};

/// Identifier for a source file in a multi-file configuration (root + `include`d files).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct SourceId(pub usize);

/// A byte span paired with the [`SourceId`] of the file it originated from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocatedSpan {
    pub source: SourceId,
    pub span: SourceSpan,
}

impl Default for LocatedSpan {
    fn default() -> Self {
        Self {
            source: SourceId(0),
            span: (0usize, 0usize).into(),
        }
    }
}

impl LocatedSpan {
    #[must_use]
    pub const fn new(source: SourceId, span: SourceSpan) -> Self {
        Self { source, span }
    }
}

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

    #[error("KDL syntax error in '{file}'")]
    Syntax {
        file: String,
        #[related]
        errors: Vec<ConfigDiagnostic>,
    },

    #[error("configuration contains {count} error(s)")]
    Validation {
        count: usize,
        #[related]
        errors: Vec<ConfigDiagnostic>,
    },
}

/// Convert a [`kdl::KdlError`] into a file-attributed [`ConfigError::Syntax`].
#[must_use]
pub(crate) fn syntax_error_from_kdl(
    source_name: &str,
    input: &str,
    kdl_err: kdl::KdlError,
) -> ConfigError {
    let src = NamedSource::new(source_name, input.to_string());
    let errors = if kdl_err.diagnostics.is_empty() {
        vec![ConfigDiagnostic {
            src,
            span: (0usize, 0usize).into(),
            message: kdl_err.to_string(),
            label: "syntax error".to_string(),
            help: None,
        }]
    } else {
        kdl_err
            .diagnostics
            .into_iter()
            .map(|diag| {
                let message = diag
                    .message
                    .or_else(|| diag.label.clone())
                    .unwrap_or_else(|| "KDL syntax error".to_string());
                let label = diag.label.unwrap_or_else(|| "syntax error".to_string());
                ConfigDiagnostic {
                    src: src.clone(),
                    span: diag.span,
                    message,
                    label,
                    help: diag.help,
                }
            })
            .collect()
    };
    ConfigError::Syntax {
        file: source_name.to_string(),
        errors,
    }
}

/// Span-carrying issue collected during parsing or semantic validation before attaching source text.
#[derive(Debug, Clone)]
pub struct ValidationIssue {
    pub message: String,
    pub label: String,
    pub span: LocatedSpan,
    pub help: Option<String>,
}

impl ValidationIssue {
    #[must_use]
    pub fn new(
        message: impl Into<String>,
        label: impl Into<String>,
        span: LocatedSpan,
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
    pub fn into_diagnostic(self, sources: &[NamedSource<String>]) -> ConfigDiagnostic {
        let src = sources
            .get(self.span.source.0)
            .cloned()
            .unwrap_or_else(|| NamedSource::new("<config>", String::new()));
        ConfigDiagnostic {
            src,
            span: self.span.span,
            message: self.message,
            label: self.label,
            help: self.help,
        }
    }
}

/// Optional source spans recorded by the parser so semantic checks can point to exact KDL tokens
/// across root and `include`d files.
#[derive(Debug, Default)]
pub struct SpanTable {
    pub inner_gap: Option<LocatedSpan>,
    pub outer_gap: Option<LocatedSpan>,
    pub quasi_mode: Option<LocatedSpan>,
    pub default_floating_size: Option<LocatedSpan>,
    pub border_width: Option<LocatedSpan>,
    pub cursor_theme: Option<LocatedSpan>,
    pub cursor_size: Option<LocatedSpan>,
    pub cursor_hide_after_inactive_ms: Option<LocatedSpan>,
    pub repeat_delay: Option<LocatedSpan>,
    pub repeat_rate: Option<LocatedSpan>,
    pub accel_speed: Option<LocatedSpan>,
    pub touchpad_scroll_factor: Option<LocatedSpan>,
    pub touchpad_calibration_matrix: Option<LocatedSpan>,
    pub pointer_accel_speed: Option<LocatedSpan>,
    pub pointer_scroll_factor: Option<LocatedSpan>,
    pub pointer_calibration_matrix: Option<LocatedSpan>,
    pub trackpoint_accel_speed: Option<LocatedSpan>,
    pub trackpoint_scroll_factor: Option<LocatedSpan>,
    pub trackpoint_calibration_matrix: Option<LocatedSpan>,
    pub tablet_output: Option<LocatedSpan>,
    pub tablet_calibration_matrix: Option<LocatedSpan>,
    pub touch_output: Option<LocatedSpan>,
    pub touch_calibration_matrix: Option<LocatedSpan>,
    pub input_devices: Vec<DeviceInputSpans>,
    pub gesture_swipe_threshold: Option<LocatedSpan>,
    pub gesture_swipes: Vec<GestureSwipeSpans>,
    pub outputs: Vec<OutputSpans>,
    pub workspaces: Vec<LocatedSpan>,
    pub xwayland_scale: Option<LocatedSpan>,
    pub environment: HashMap<String, LocatedSpan>,
    pub spawn_at_startup: Vec<LocatedSpan>,
    pub spawn_on_reload: Vec<LocatedSpan>,
    pub window_rules: Vec<WindowRuleSpans>,
    pub mode_bind_spans: HashMap<String, Vec<LocatedSpan>>,
    pub mode_references: Vec<(String, LocatedSpan)>,
    pub spawns: Vec<(Vec<String>, LocatedSpan)>,
    pub non_empty_action_args: Vec<(&'static str, String, LocatedSpan)>,
}

#[derive(Debug)]
pub struct GestureSwipeSpans {
    pub node: LocatedSpan,
    pub fingers: Option<LocatedSpan>,
}

#[derive(Debug)]
pub struct DeviceInputSpans {
    pub node: LocatedSpan,
    pub name: Option<LocatedSpan>,
    pub accel_speed: Option<LocatedSpan>,
    pub scroll_factor: Option<LocatedSpan>,
    pub map_to_output: Option<LocatedSpan>,
    pub calibration_matrix: Option<LocatedSpan>,
}

impl DeviceInputSpans {
    #[must_use]
    pub const fn new(node: LocatedSpan) -> Self {
        Self {
            node,
            name: None,
            accel_speed: None,
            scroll_factor: None,
            map_to_output: None,
            calibration_matrix: None,
        }
    }
}

#[derive(Debug)]
pub struct OutputSpans {
    pub node: LocatedSpan,
    pub match_node: Option<LocatedSpan>,
    pub scale: Option<LocatedSpan>,
    pub mirror: Option<LocatedSpan>,
}

#[derive(Debug)]
pub struct WindowRuleSpans {
    pub node: LocatedSpan,
    pub app_id: Option<LocatedSpan>,
    pub title: Option<LocatedSpan>,
    pub class: Option<LocatedSpan>,
    pub instance: Option<LocatedSpan>,
    pub role: Option<LocatedSpan>,
    pub tag: Option<LocatedSpan>,
    pub workspace: Option<LocatedSpan>,
    pub size: Option<LocatedSpan>,
    pub floating_rect: Option<LocatedSpan>,
    pub border: Option<LocatedSpan>,
    pub hud: Option<LocatedSpan>,
}

impl WindowRuleSpans {
    #[must_use]
    pub const fn new(node: LocatedSpan) -> Self {
        Self {
            node,
            app_id: None,
            title: None,
            class: None,
            instance: None,
            role: None,
            tag: None,
            workspace: None,
            size: None,
            floating_rect: None,
            border: None,
            hud: None,
        }
    }
}

/// Run side-effect-free semantic validation against a parsed [`Config`].
#[must_use]
pub fn validate_config(config: &Config, spans: &SpanTable) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    let fallback_span = LocatedSpan::default();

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
    if let Some(ms) = config.cursor.hide_after_inactive_ms
        && ms == 0
    {
        issues.push(ValidationIssue::new(
            "cursor hide-after-inactive-ms must be greater than 0 when set",
            "expected positive milliseconds",
            spans.cursor_hide_after_inactive_ms.unwrap_or(fallback_span),
            Some("set 0 in KDL (or None) to disable inactivity auto-hide".to_string()),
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
    validate_accel_speed(
        "touchpad",
        config.input.touchpad.accel_speed,
        spans.accel_speed.unwrap_or(fallback_span),
        &mut issues,
    );
    validate_scroll_factor(
        "touchpad",
        config.input.touchpad.scroll_factor,
        spans.touchpad_scroll_factor.unwrap_or(fallback_span),
        &mut issues,
    );
    validate_calibration_matrix(
        "touchpad",
        config.input.touchpad.calibration_matrix,
        spans.touchpad_calibration_matrix.unwrap_or(fallback_span),
        &mut issues,
    );
    validate_accel_speed(
        "pointer",
        config.input.pointer.accel_speed,
        spans.pointer_accel_speed.unwrap_or(fallback_span),
        &mut issues,
    );
    validate_scroll_factor(
        "pointer",
        config.input.pointer.scroll_factor,
        spans.pointer_scroll_factor.unwrap_or(fallback_span),
        &mut issues,
    );
    validate_calibration_matrix(
        "pointer",
        config.input.pointer.calibration_matrix,
        spans.pointer_calibration_matrix.unwrap_or(fallback_span),
        &mut issues,
    );
    validate_accel_speed(
        "trackpoint",
        config.input.trackpoint.accel_speed,
        spans.trackpoint_accel_speed.unwrap_or(fallback_span),
        &mut issues,
    );
    validate_scroll_factor(
        "trackpoint",
        config.input.trackpoint.scroll_factor,
        spans.trackpoint_scroll_factor.unwrap_or(fallback_span),
        &mut issues,
    );
    validate_calibration_matrix(
        "trackpoint",
        config.input.trackpoint.calibration_matrix,
        spans.trackpoint_calibration_matrix.unwrap_or(fallback_span),
        &mut issues,
    );
    if let Some(ref output) = config.input.tablet.output
        && output.trim().is_empty()
    {
        issues.push(ValidationIssue::new(
            "input.tablet output name cannot be empty",
            "empty output name",
            spans.tablet_output.unwrap_or(fallback_span),
            Some("specify an output connector name such as \"DP-1\" or omit `output`".to_string()),
        ));
    }
    validate_calibration_matrix(
        "tablet",
        config.input.tablet.calibration_matrix,
        spans.tablet_calibration_matrix.unwrap_or(fallback_span),
        &mut issues,
    );
    if let Some(ref output) = config.input.touch.output
        && output.trim().is_empty()
    {
        issues.push(ValidationIssue::new(
            "input.touch output name cannot be empty",
            "empty output name",
            spans.touch_output.unwrap_or(fallback_span),
            Some("specify an output connector name such as \"eDP-1\" or omit `output`".to_string()),
        ));
    }
    validate_calibration_matrix(
        "touch",
        config.input.touch.calibration_matrix,
        spans.touch_calibration_matrix.unwrap_or(fallback_span),
        &mut issues,
    );

    for (idx, rule) in config.input.devices.iter().enumerate() {
        let dev_spans = spans.input_devices.get(idx);
        let node_span = dev_spans.map_or(fallback_span, |s| s.node);
        if let Some(pattern) = &rule.matcher.name
            && let Err(err) = Regex::new(pattern)
        {
            issues.push(ValidationIssue::new(
                format!("invalid regex in input.device `name`: {err}"),
                "invalid regular expression",
                dev_spans.and_then(|s| s.name).unwrap_or(node_span),
                None,
            ));
        }
        validate_accel_speed(
            "device",
            rule.overrides.accel_speed,
            dev_spans.and_then(|s| s.accel_speed).unwrap_or(node_span),
            &mut issues,
        );
        validate_scroll_factor(
            "device",
            rule.overrides.scroll_factor,
            dev_spans.and_then(|s| s.scroll_factor).unwrap_or(node_span),
            &mut issues,
        );
        validate_calibration_matrix(
            "device",
            rule.overrides.calibration_matrix,
            dev_spans
                .and_then(|s| s.calibration_matrix)
                .unwrap_or(node_span),
            &mut issues,
        );
        if let Some(ref output) = rule.overrides.map_to_output
            && output.trim().is_empty()
        {
            issues.push(ValidationIssue::new(
                "input.device map-to-output name cannot be empty",
                "empty output name",
                dev_spans.and_then(|s| s.map_to_output).unwrap_or(node_span),
                Some(
                    "specify an output connector name such as \"eDP-1\" or omit `map-to-output`"
                        .to_string(),
                ),
            ));
        }
    }

    // Outputs: unique names across `output-port`, `output-device`, and `output-virtual`,
    // valid matchers, scales, and virtual-output restrictions.
    let mut seen_outputs: HashMap<&str, &'static str> = HashMap::new();
    let mut seen_device_matchers: HashSet<&OutputDeviceMatch> = HashSet::new();
    for (idx, out) in config.outputs.iter().enumerate() {
        let out_spans = spans.outputs.get(idx);
        let node_span = out_spans.map_or(fallback_span, |s| s.node);
        let kind_label = out.target_kind_label();
        if out.name.trim().is_empty() {
            issues.push(ValidationIssue::new(
                format!("{kind_label} name cannot be empty"),
                "empty output name",
                node_span,
                None,
            ));
        } else if let Some(&prev_kind) = seen_outputs.get(out.name.as_str()) {
            let (msg, help) = if prev_kind == kind_label {
                (
                    format!("duplicate `{kind_label}` block for '{}'", out.name),
                    format!("merge settings into a single `{kind_label}` block"),
                )
            } else {
                (
                    format!(
                        "`{kind_label}` name '{}' collides with an existing `{prev_kind}` block",
                        out.name
                    ),
                    "output names must be unique across `output-port`, `output-device`, and `output-virtual` blocks".to_string(),
                )
            };
            issues.push(ValidationIssue::new(
                msg,
                "duplicate output declaration",
                node_span,
                Some(help),
            ));
        } else {
            seen_outputs.insert(out.name.as_str(), kind_label);
        }

        if out.is_virtual() {
            if out.vrr != VrrMode::Off {
                issues.push(ValidationIssue::new(
                    format!(
                        "`vrr` is a hardware-only option and is not supported in `output-virtual` '{}'",
                        out.name
                    ),
                    "not supported on virtual outputs",
                    node_span,
                    Some("remove `vrr` from the `output-virtual` block".to_string()),
                ));
            }
            if out.allow_tearing {
                issues.push(ValidationIssue::new(
                    format!(
                        "`allow-tearing` is a hardware-only option and is not supported in `output-virtual` '{}'",
                        out.name
                    ),
                    "not supported on virtual outputs",
                    node_span,
                    Some("remove `allow-tearing` from the `output-virtual` block".to_string()),
                ));
            }
            if out.allow_overlay_scanout.is_some() {
                issues.push(ValidationIssue::new(
                    format!(
                        "`allow-overlay-scanout` is a hardware-only option and is not supported in `output-virtual` '{}'",
                        out.name
                    ),
                    "not supported on virtual outputs",
                    node_span,
                    Some(
                        "remove `allow-overlay-scanout` from the `output-virtual` block"
                            .to_string(),
                    ),
                ));
            }
            if out.max_render_time.is_some() {
                issues.push(ValidationIssue::new(
                    format!(
                        "`max-render-time` is a hardware-only option and is not supported in `output-virtual` '{}'",
                        out.name
                    ),
                    "not supported on virtual outputs",
                    node_span,
                    Some(
                        "remove `max-render-time` from the `output-virtual` block".to_string(),
                    ),
                ));
            }
            if out.mirror.is_some() {
                issues.push(ValidationIssue::new(
                    format!(
                        "`mirror` is a hardware-only option and is not supported in `output-virtual` '{}'",
                        out.name
                    ),
                    "not supported on virtual outputs",
                    out_spans.and_then(|s| s.mirror).unwrap_or(node_span),
                    Some("remove `mirror` from the `output-virtual` block".to_string()),
                ));
            }
        }

        if let OutputTarget::Device(ref matcher) = out.target {
            let match_span = out_spans.and_then(|s| s.match_node).unwrap_or(node_span);
            if matcher.is_empty() {
                issues.push(ValidationIssue::new(
                    format!(
                        "`output-device` '{}' requires a `match` block with at least one criterion",
                        out.name
                    ),
                    "empty or missing match criteria",
                    match_span,
                    Some(
                        "specify at least one of `make=\"...\"`, `model=\"...\"`, `serial=\"...\"`, or `port=\"...\"`"
                            .to_string(),
                    ),
                ));
            } else {
                for (field, val) in [
                    ("make", matcher.make.as_deref()),
                    ("model", matcher.model.as_deref()),
                    ("serial", matcher.serial.as_deref()),
                    ("port", matcher.port.as_deref()),
                ] {
                    if let Some(v) = val
                        && v.trim().is_empty()
                    {
                        issues.push(ValidationIssue::new(
                            format!(
                                "`output-device` '{}' `match` property `{field}` cannot be empty",
                                out.name
                            ),
                            "empty match value",
                            match_span,
                            None,
                        ));
                    }
                }
                if !seen_device_matchers.insert(matcher) {
                    issues.push(ValidationIssue::new(
                        format!("duplicate `output-device` match criteria on '{}'", out.name),
                        "duplicate device matcher",
                        match_span,
                        Some(
                            "each `output-device` block must have distinct `match` criteria"
                                .to_string(),
                        ),
                    ));
                }
            }
        }

        if let Some(scale) = out.scale
            && (!scale.is_finite() || scale <= 0.0)
        {
            issues.push(ValidationIssue::new(
                format!(
                    "{kind_label} '{}' scale must be > 0 (got {scale})",
                    out.name
                ),
                "must be a positive number",
                out_spans.and_then(|s| s.scale).unwrap_or(node_span),
                None,
            ));
        }
    }

    // XWayland scaling bounds.
    if let XWaylandScale::Fixed(scale) = config.xwayland.scale
        && (!scale.is_finite() || scale <= 0.0)
    {
        issues.push(ValidationIssue::new(
            format!("xwayland scale must be a positive finite number (got {scale})"),
            "must be > 0",
            spans.xwayland_scale.unwrap_or(fallback_span),
            Some(
                "use \"auto\", \"integer\", \"none\", or a positive scale factor such as 1.0, 1.5, or 2.0"
                    .to_string(),
            ),
        ));
    }

    // Output mirrors: reject empty targets, self-mirroring, cycles, and chains.
    let mirror_map: HashMap<&str, &str> = config
        .outputs
        .iter()
        .filter_map(|o| {
            let src = o.mirror.as_deref()?;
            if o.name.trim().is_empty() || src.trim().is_empty() {
                return None;
            }
            Some((o.name.as_str(), src))
        })
        .collect();
    for (idx, out) in config.outputs.iter().enumerate() {
        let Some(ref target) = out.mirror else {
            continue;
        };
        let out_spans = spans.outputs.get(idx);
        let node_span = out_spans.map_or(fallback_span, |s| s.node);
        let mirror_span = out_spans.and_then(|s| s.mirror).unwrap_or(node_span);

        if target.trim().is_empty() {
            issues.push(ValidationIssue::new(
                format!("output '{}' mirror target cannot be empty", out.name),
                "empty mirror target",
                mirror_span,
                Some("specify a source output connector name such as \"eDP-1\"".to_string()),
            ));
            continue;
        }
        if target == &out.name {
            issues.push(ValidationIssue::new(
                format!("output '{}' cannot mirror itself", out.name),
                "self-mirroring output",
                mirror_span,
                Some(
                    "mirror a different output connector or remove the `mirror` directive"
                        .to_string(),
                ),
            ));
            continue;
        }
        if let Some(&next_target) = mirror_map.get(target.as_str()) {
            // Walk forward to distinguish a cycle (`A -> B -> ... -> A`) from a chain (`A -> B -> C`).
            let mut visited: HashSet<&str> = HashSet::new();
            visited.insert(out.name.as_str());
            let mut cur = target.as_str();
            let mut is_cycle = false;
            while let Some(&hop) = mirror_map.get(cur) {
                if hop == out.name.as_str() {
                    is_cycle = true;
                    break;
                }
                if !visited.insert(cur) {
                    break;
                }
                cur = hop;
            }
            if is_cycle {
                issues.push(ValidationIssue::new(
                    format!(
                        "mirror cycle detected: output '{}' mirrors '{}' which forms a cycle",
                        out.name, target
                    ),
                    "mirror cycle",
                    mirror_span,
                    Some(
                        "break the cycle so at least one output is an independent source"
                            .to_string(),
                    ),
                ));
            } else {
                issues.push(ValidationIssue::new(
                    format!(
                        "chained mirror not allowed: output '{}' mirrors '{}', which already mirrors '{}'",
                        out.name, target, next_target
                    ),
                    "chained mirror",
                    mirror_span,
                    Some(format!(
                        "mirror the root source output '{}' directly instead",
                        next_target
                    )),
                ));
            }
        }
    }

    // Workspaces: non-empty unique names and non-empty optional output names.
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
        if let Some(ref output) = ws.output
            && output.trim().is_empty()
        {
            issues.push(ValidationIssue::new(
                format!("workspace '{}' output name cannot be empty", ws.name),
                "empty output name",
                span,
                Some(
                    "specify an output connector name such as \"DP-1\" or omit `output`"
                        .to_string(),
                ),
            ));
        }
    }

    // Session environment variables: non-empty keys without `=` or NUL, values without NUL.
    for (key, value) in &config.environment {
        let span = spans.environment.get(key).copied().unwrap_or(fallback_span);
        if key.is_empty() || key.contains('=') || key.contains('\0') {
            issues.push(ValidationIssue::new(
                format!(
                    "invalid environment variable name '{key}': must be non-empty and cannot contain '=' or NUL"
                ),
                "invalid environment variable name",
                span,
                None,
            ));
        }
        if let Some(val) = value
            && val.contains('\0')
        {
            issues.push(ValidationIssue::new(
                format!("environment variable '{key}' value cannot contain NUL bytes"),
                "invalid environment variable value",
                span,
                None,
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

    // Reload commands: non-empty argv.
    for (idx, argv) in config.spawn_on_reload.iter().enumerate() {
        if argv.is_empty() || argv[0].trim().is_empty() {
            let span = spans
                .spawn_on_reload
                .get(idx)
                .copied()
                .unwrap_or(fallback_span);
            issues.push(ValidationIssue::new(
                "spawn-on-reload requires a non-empty command",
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
        let regex_fields: [(&str, Option<&String>, Option<LocatedSpan>); 6] = [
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
            (
                "tag",
                rule.matcher.tag.as_ref(),
                rule_spans.and_then(|s| s.tag),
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
        if let Some(rect) = rule.action.floating_rect
            && (rect.width <= 0 || rect.height <= 0)
        {
            issues.push(ValidationIssue::new(
                format!(
                    "window-rule floating-rect must have positive dimensions (got {}x{})",
                    rect.width, rect.height
                ),
                "width and height must be >= 1",
                rule_spans
                    .and_then(|s| s.floating_rect)
                    .unwrap_or(node_span),
                None,
            ));
        }
        if let Some(WindowBorder::Pixel(width)) = rule.action.border
            && width < 0
        {
            issues.push(ValidationIssue::new(
                format!("window-rule border width must be non-negative (got {width})"),
                "must be >= 0",
                rule_spans.and_then(|s| s.border).unwrap_or(node_span),
                None,
            ));
        }
        if rule.action.ring == Some(true) && rule.action.hud == Some(true) {
            issues.push(ValidationIssue::new(
                "window-rule cannot set both `ring #true` and `hud #true`",
                "conflicting collection directives",
                rule_spans.and_then(|s| s.hud).unwrap_or(node_span),
                Some("choose either `ring #true` or `hud #true`, not both".to_string()),
            ));
        }
    }

    // Modes: valid keysym syntax and case-insensitive unique key chords per mode.
    for (mode_name, mode) in &config.modes {
        let mut seen_chords: HashSet<(&[Modifier], String)> = HashSet::new();
        let bind_spans = spans.mode_bind_spans.get(mode_name);
        for (idx, bind) in mode.binds.iter().enumerate() {
            let span = bind_spans
                .and_then(|v| v.get(idx))
                .copied()
                .unwrap_or(fallback_span);
            if !is_valid_keysym_syntax(&bind.chord.key) {
                issues.push(ValidationIssue::new(
                    format!(
                        "invalid keysym '{}' in keybinding '{}' in mode '{mode_name}'",
                        bind.chord.key, bind.chord.raw
                    ),
                    "invalid keysym syntax",
                    span,
                    Some("expected a non-empty ASCII keysym identifier ([A-Za-z0-9_])".to_string()),
                ));
                continue;
            }
            let key = (
                bind.chord.modifiers.as_slice(),
                bind.chord.key.to_ascii_lowercase(),
            );
            if !seen_chords.insert(key) {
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
    // Gestures validation: threshold > 0, fingers in 3..=5, no duplicate (fingers, direction).
    if !config.gestures.swipe_threshold.is_finite() || config.gestures.swipe_threshold <= 0.0 {
        issues.push(ValidationIssue::new(
            format!(
                "gestures swipe-threshold must be > 0 (got {})",
                config.gestures.swipe_threshold
            ),
            "expected a finite positive number",
            spans.gesture_swipe_threshold.unwrap_or(fallback_span),
            None,
        ));
    }
    let mut seen_swipes = HashSet::new();
    for (idx, binding) in config.gestures.swipes.iter().enumerate() {
        let swipe_spans = spans.gesture_swipes.get(idx);
        let node_span = swipe_spans.map_or(fallback_span, |s| s.node);
        let fingers_span = swipe_spans.and_then(|s| s.fingers).unwrap_or(node_span);
        if !(3..=5).contains(&binding.fingers) {
            issues.push(ValidationIssue::new(
                format!(
                    "swipe finger count must be between 3 and 5 (got {})",
                    binding.fingers
                ),
                "invalid finger count",
                fingers_span,
                Some("expected 3, 4, or 5".to_string()),
            ));
        }
        if !seen_swipes.insert((binding.fingers, binding.direction)) {
            issues.push(ValidationIssue::new(
                format!(
                    "duplicate swipe binding for {}-finger {:?} gesture",
                    binding.fingers, binding.direction
                ),
                "duplicate swipe binding",
                node_span,
                None,
            ));
        }
    }

    let check_spawns_fallback = spans.spawns.is_empty();
    let check_non_empty_args_fallback = spans.non_empty_action_args.is_empty();
    if check_modes_fallback || check_spawns_fallback || check_non_empty_args_fallback {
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
        for swipe in &config.gestures.swipes {
            all_actions.push(&swipe.action);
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
                ShellAction::OutputToggle { name }
                    if check_non_empty_args_fallback && name.trim().is_empty() =>
                {
                    issues.push(ValidationIssue::new(
                        "output-toggle requires a non-empty argument",
                        "empty argument",
                        fallback_span,
                        None,
                    ));
                }
                ShellAction::OutputMirror { output, source } if check_non_empty_args_fallback => {
                    if output.trim().is_empty() {
                        issues.push(ValidationIssue::new(
                            "output-mirror requires a non-empty output argument",
                            "empty argument",
                            fallback_span,
                            None,
                        ));
                    }
                    if let Some(src) = source
                        && src.trim().is_empty()
                    {
                        issues.push(ValidationIssue::new(
                            "output-mirror requires a non-empty source argument",
                            "empty argument",
                            fallback_span,
                            None,
                        ));
                    }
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

fn validate_accel_speed(
    section: &str,
    accel_speed: Option<f64>,
    span: LocatedSpan,
    issues: &mut Vec<ValidationIssue>,
) {
    if let Some(speed) = accel_speed
        && (!speed.is_finite() || !(-1.0..=1.0).contains(&speed))
    {
        issues.push(ValidationIssue::new(
            format!("{section} accel-speed must be within -1.0..=1.0 (got {speed})"),
            "expected value between -1.0 and 1.0",
            span,
            None,
        ));
    }
}

fn validate_scroll_factor(
    section: &str,
    scroll_factor: Option<f64>,
    span: LocatedSpan,
    issues: &mut Vec<ValidationIssue>,
) {
    if let Some(factor) = scroll_factor
        && (!factor.is_finite() || factor <= 0.0)
    {
        issues.push(ValidationIssue::new(
            format!("{section} scroll-factor must be > 0 (got {factor})"),
            "expected a finite positive number",
            span,
            None,
        ));
    }
}

fn validate_calibration_matrix(
    section: &str,
    calibration_matrix: Option<[f32; 6]>,
    span: LocatedSpan,
    issues: &mut Vec<ValidationIssue>,
) {
    if let Some(matrix) = calibration_matrix
        && let Some((idx, val)) = matrix.iter().enumerate().find(|&(_, v)| !v.is_finite())
    {
        issues.push(ValidationIssue::new(
            format!(
                "{section} calibration-matrix entry {} must be finite (got {val})",
                idx + 1
            ),
            "expected finite floating-point matrix entries",
            span,
            None,
        ));
    }
}
