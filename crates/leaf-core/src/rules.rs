//! Static and one-shot window rules evaluated once at initial window placement.

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::geometry::{Rect, Size};
use crate::id::NodeId;
use crate::types::{WindowMeta, WindowType};

/// Criteria matched against a window's normalized [`WindowMeta`].
/// All specified (`Some`) fields must match. String fields are treated as regular expressions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleMatcher {
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub class: Option<String>,
    pub instance: Option<String>,
    pub role: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    pub window_type: Option<WindowType>,
    pub is_xwayland: Option<bool>,
}

impl RuleMatcher {
    /// Validate that all regex pattern fields compile cleanly.
    pub fn validate(&self) -> Result<(), String> {
        let fields = [
            ("app_id", self.app_id.as_deref()),
            ("title", self.title.as_deref()),
            ("class", self.class.as_deref()),
            ("instance", self.instance.as_deref()),
            ("role", self.role.as_deref()),
            ("tag", self.tag.as_deref()),
        ];
        for (name, pat) in fields {
            if let Some(pattern) = pat
                && let Err(err) = Regex::new(pattern)
            {
                return Err(format!("invalid regex for '{name}': {err}"));
            }
        }
        Ok(())
    }
}

/// Per-window border override set by a `window-rule`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "style", content = "width", rename_all = "kebab-case")]
pub enum WindowBorder {
    /// Hide borders completely (`border_width = 0`).
    None,
    /// Explicit border width in logical pixels (`>= 0`).
    Pixel(i32),
}

impl WindowBorder {
    /// Resolve the effective non-negative logical pixel width.
    #[must_use]
    pub fn width(self) -> i32 {
        match self {
            Self::None => 0,
            Self::Pixel(w) => w.max(0),
        }
    }
}

/// Per-window idle-inhibition policy set by a `window-rule`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InhibitIdleRule {
    /// Never inhibit idle via window rule.
    None,
    /// Inhibit idle whenever the window is visible on a DPMS-on output.
    Visible,
    /// Inhibit idle whenever the window is focused and visible on a DPMS-on output.
    Focus,
    /// Inhibit idle whenever the window is fullscreen and visible on a DPMS-on output.
    Fullscreen,
    /// Inhibit idle whenever the window is active/open (mapped, regardless of workspace visibility).
    Open,
}

/// Placement overrides applied when a [`WindowRule`] matches.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleAction {
    pub floating: Option<bool>,
    pub workspace: Option<String>,
    pub focus: Option<bool>,
    pub fullscreen: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ring: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hud: Option<bool>,
    pub size: Option<Size>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floating_rect: Option<Rect>,
    pub target_receptacle: Option<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border: Option<WindowBorder>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inhibit_idle: Option<InhibitIdleRule>,
}

impl RuleAction {
    /// Overlay fields from `other` that are not already set on `self`.
    pub fn merge_fallback(&mut self, other: &Self) {
        if self.floating.is_none() {
            self.floating = other.floating;
        }
        if self.workspace.is_none() {
            self.workspace.clone_from(&other.workspace);
        }
        if self.focus.is_none() {
            self.focus = other.focus;
        }
        if self.fullscreen.is_none() {
            self.fullscreen = other.fullscreen;
        }
        if self.ring.is_none() {
            self.ring = other.ring;
        }
        if self.hud.is_none() {
            self.hud = other.hud;
        }
        if self.size.is_none() {
            self.size = other.size;
        }
        if self.floating_rect.is_none() {
            self.floating_rect = other.floating_rect;
        }
        if self.target_receptacle.is_none() {
            self.target_receptacle = other.target_receptacle;
        }
        if self.border.is_none() {
            self.border = other.border;
        }
        if self.inhibit_idle.is_none() {
            self.inhibit_idle = other.inhibit_idle;
        }
    }
}

/// A static or ephemeral one-shot window rule.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowRule {
    pub matcher: RuleMatcher,
    pub action: RuleAction,
    pub one_shot: bool,
}

/// A pre-compiled pattern from a [`RuleMatcher`] field.
#[derive(Debug, Clone)]
enum CompiledPattern {
    Regex(Regex),
    Literal(String),
}

impl CompiledPattern {
    fn compile(pattern: &str) -> Self {
        match Regex::new(pattern) {
            Ok(re) => Self::Regex(re),
            Err(_) => Self::Literal(pattern.to_string()),
        }
    }

    fn is_match(&self, value: Option<&str>) -> bool {
        let Some(val) = value else {
            return false;
        };
        match self {
            Self::Regex(re) => re.is_match(val),
            Self::Literal(lit) => val == lit,
        }
    }
}

/// Pre-compiled representation of [`RuleMatcher`] that avoids recompiling regular expressions
/// on every `WindowPending` evaluation.
#[derive(Debug, Clone)]
pub struct CompiledRuleMatcher {
    app_id: Option<CompiledPattern>,
    title: Option<CompiledPattern>,
    class: Option<CompiledPattern>,
    instance: Option<CompiledPattern>,
    role: Option<CompiledPattern>,
    tag: Option<CompiledPattern>,
    window_type: Option<WindowType>,
    is_xwayland: Option<bool>,
}

impl CompiledRuleMatcher {
    /// Pre-compile all regex fields from `matcher`.
    #[must_use]
    pub fn compile(matcher: &RuleMatcher) -> Self {
        Self {
            app_id: matcher.app_id.as_deref().map(CompiledPattern::compile),
            title: matcher.title.as_deref().map(CompiledPattern::compile),
            class: matcher.class.as_deref().map(CompiledPattern::compile),
            instance: matcher.instance.as_deref().map(CompiledPattern::compile),
            role: matcher.role.as_deref().map(CompiledPattern::compile),
            tag: matcher.tag.as_deref().map(CompiledPattern::compile),
            window_type: matcher.window_type,
            is_xwayland: matcher.is_xwayland,
        }
    }

    /// Returns `true` if all specified criteria match `meta`.
    #[must_use]
    pub fn matches(&self, meta: &WindowMeta) -> bool {
        if let Some(pat) = &self.app_id
            && !pat.is_match(meta.app_id.as_deref())
        {
            return false;
        }
        if let Some(pat) = &self.class
            && !pat.is_match(meta.app_id.as_deref())
        {
            return false;
        }
        if let Some(pat) = &self.title
            && !pat.is_match(meta.title.as_deref())
        {
            return false;
        }
        if let Some(pat) = &self.instance
            && !pat.is_match(meta.instance.as_deref())
        {
            return false;
        }
        if let Some(pat) = &self.role
            && !pat.is_match(meta.role.as_deref())
        {
            return false;
        }
        if let Some(pat) = &self.tag
            && !pat.is_match(meta.tag.as_deref())
        {
            return false;
        }
        if let Some(wt) = self.window_type
            && meta.window_type != wt
        {
            return false;
        }
        if let Some(xwayland) = self.is_xwayland
            && meta.is_xwayland != xwayland
        {
            return false;
        }
        true
    }
}

/// Evaluate pre-compiled one-shot rules first (consuming the first matching one-shot rule),
/// then pre-compiled static rules.
pub fn evaluate_compiled_rules(
    meta: &WindowMeta,
    one_shot_rules: &mut Vec<WindowRule>,
    compiled_one_shot: &mut Vec<CompiledRuleMatcher>,
    static_rules: &[WindowRule],
    compiled_static: &[CompiledRuleMatcher],
) -> RuleAction {
    debug_assert_eq!(one_shot_rules.len(), compiled_one_shot.len());
    debug_assert_eq!(static_rules.len(), compiled_static.len());

    let mut resolved = RuleAction::default();

    if let Some(idx) = compiled_one_shot.iter().position(|m| m.matches(meta)) {
        let rule = one_shot_rules.remove(idx);
        compiled_one_shot.remove(idx);
        resolved.merge_fallback(&rule.action);
    }

    for (rule, compiled) in static_rules.iter().zip(compiled_static.iter()) {
        if compiled.matches(meta) {
            resolved.merge_fallback(&rule.action);
        }
    }

    resolved
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::{CoreAction, CoreEvent};
    use crate::state::State;
    use crate::types::CoreConfig;

    #[test]
    fn one_shot_rule_wins_and_is_consumed() {
        let mut one_shot = vec![WindowRule {
            matcher: RuleMatcher {
                app_id: Some("^alacritty$".to_string()),
                ..Default::default()
            },
            action: RuleAction {
                floating: Some(true),
                workspace: Some("3".to_string()),
                ..Default::default()
            },
            one_shot: true,
        }];
        let mut compiled_one_shot: Vec<_> = one_shot
            .iter()
            .map(|r| CompiledRuleMatcher::compile(&r.matcher))
            .collect();
        let statics = vec![WindowRule {
            matcher: RuleMatcher {
                app_id: Some("alacritty".to_string()),
                ..Default::default()
            },
            action: RuleAction {
                floating: Some(false),
                focus: Some(false),
                ..Default::default()
            },
            one_shot: false,
        }];
        let compiled_statics: Vec<_> = statics
            .iter()
            .map(|r| CompiledRuleMatcher::compile(&r.matcher))
            .collect();
        let meta = WindowMeta {
            app_id: Some("alacritty".to_string()),
            ..Default::default()
        };

        let first = evaluate_compiled_rules(
            &meta,
            &mut one_shot,
            &mut compiled_one_shot,
            &statics,
            &compiled_statics,
        );
        assert!(one_shot.is_empty());
        assert!(compiled_one_shot.is_empty());
        assert_eq!(first.floating, Some(true));
        assert_eq!(first.workspace.as_deref(), Some("3"));
        assert_eq!(first.focus, Some(false));

        let second = evaluate_compiled_rules(
            &meta,
            &mut one_shot,
            &mut compiled_one_shot,
            &statics,
            &compiled_statics,
        );
        assert_eq!(second.floating, Some(false));
        assert_eq!(second.workspace, None);
        assert_eq!(second.focus, Some(false));
    }

    #[test]
    fn compiled_rule_matcher_matches_all_regex_fields_and_state_updates() {
        let full_matcher = RuleMatcher {
            app_id: Some("^org\\.example\\.App$".to_string()),
            class: Some("example\\.App".to_string()),
            title: Some("^Editor - .*\\.rs$".to_string()),
            instance: Some("^main-inst$".to_string()),
            role: Some("^browser-window$".to_string()),
            tag: Some("^main-editor$".to_string()),
            window_type: Some(WindowType::Normal),
            is_xwayland: Some(false),
        };
        let compiled = CompiledRuleMatcher::compile(&full_matcher);

        let matching_meta = WindowMeta {
            app_id: Some("org.example.App".to_string()),
            title: Some("Editor - main.rs".to_string()),
            instance: Some("main-inst".to_string()),
            role: Some("browser-window".to_string()),
            tag: Some("main-editor".to_string()),
            window_type: WindowType::Normal,
            is_xwayland: false,
            transient_for: None,
        };
        assert!(compiled.matches(&matching_meta));

        let mut mismatch_title = matching_meta.clone();
        mismatch_title.title = Some("Editor - main.txt".to_string());
        assert!(!compiled.matches(&mismatch_title));

        let mut mismatch_instance = matching_meta.clone();
        mismatch_instance.instance = Some("other".to_string());
        assert!(!compiled.matches(&mismatch_instance));

        let mut mismatch_role = matching_meta.clone();
        mismatch_role.role = Some("dialog".to_string());
        assert!(!compiled.matches(&mismatch_role));

        let mut mismatch_tag = matching_meta.clone();
        mismatch_tag.tag = Some("settings".to_string());
        assert!(!compiled.matches(&mismatch_tag));

        // Verify ConfigUpdated and AddOneShotRule pre-compile and apply rules in State.
        let mut state = State::new(CoreConfig::default());
        state.apply_event(CoreEvent::ConfigUpdated {
            config: CoreConfig::default(),
            static_rules: vec![WindowRule {
                matcher: full_matcher,
                action: RuleAction {
                    workspace: Some("code".to_string()),
                    floating: Some(false),
                    focus: Some(false),
                    ..Default::default()
                },
                one_shot: false,
            }],
        });

        state
            .apply(CoreAction::AddOneShotRule {
                rule: WindowRule {
                    matcher: RuleMatcher {
                        title: Some("main\\.rs$".to_string()),
                        ..Default::default()
                    },
                    action: RuleAction {
                        floating: Some(true),
                        ..Default::default()
                    },
                    one_shot: true,
                },
            })
            .expect("add one-shot rule");

        let (win1, _) = state.on_window_pending(matching_meta.clone());
        assert!(state.one_shot_rules().is_empty());
        assert!(state.windows[win1].floating);
        assert!(!state.windows[win1].focus_on_activate);
        assert_eq!(
            state.workspaces[state.windows[win1].workspace.unwrap()].name,
            "code"
        );

        // Second matching window uses only the compiled static rule.
        let (win2, _) = state.on_window_pending(matching_meta);
        assert!(!state.windows[win2].floating);
        assert!(!state.windows[win2].focus_on_activate);
        assert_eq!(
            state.workspaces[state.windows[win2].workspace.unwrap()].name,
            "code"
        );
    }

    #[test]
    fn tag_matcher_validates_and_matches_combined_criteria() {
        let valid = RuleMatcher {
            app_id: Some("^org\\.mozilla\\.Thunderbird$".to_string()),
            tag: Some("^e-mail composer$".to_string()),
            ..Default::default()
        };
        assert!(valid.validate().is_ok());

        let invalid = RuleMatcher {
            tag: Some("[unclosed".to_string()),
            ..Default::default()
        };
        let err = invalid.validate().unwrap_err();
        assert!(
            err.contains("tag"),
            "expected error mentioning 'tag', got: {err}"
        );

        let compiled = CompiledRuleMatcher::compile(&valid);

        let matching = WindowMeta {
            app_id: Some("org.mozilla.Thunderbird".to_string()),
            tag: Some("e-mail composer".to_string()),
            ..Default::default()
        };
        assert!(compiled.matches(&matching));

        // Missing tag (None) does not match.
        let no_tag = WindowMeta {
            app_id: Some("org.mozilla.Thunderbird".to_string()),
            tag: None,
            ..Default::default()
        };
        assert!(!compiled.matches(&no_tag));

        // Wrong tag does not match.
        let wrong_tag = WindowMeta {
            app_id: Some("org.mozilla.Thunderbird".to_string()),
            tag: Some("settings".to_string()),
            ..Default::default()
        };
        assert!(!compiled.matches(&wrong_tag));

        // Matching tag with wrong app_id does not match combined criteria.
        let wrong_app = WindowMeta {
            app_id: Some("org.gnome.Evolution".to_string()),
            tag: Some("e-mail composer".to_string()),
            ..Default::default()
        };
        assert!(!compiled.matches(&wrong_app));
    }
}
