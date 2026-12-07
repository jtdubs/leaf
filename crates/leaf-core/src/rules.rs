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
    pub window_type: Option<WindowType>,
    pub is_xwayland: Option<bool>,
}

impl RuleMatcher {
    /// Returns `true` if all specified criteria match `meta`.
    #[must_use]
    pub fn matches(&self, meta: &WindowMeta) -> bool {
        if let Some(pat) = &self.app_id
            && !matches_opt_regex(pat, meta.app_id.as_deref())
        {
            return false;
        }
        if let Some(pat) = &self.class
            && !matches_opt_regex(pat, meta.app_id.as_deref())
        {
            return false;
        }
        if let Some(pat) = &self.title
            && !matches_opt_regex(pat, meta.title.as_deref())
        {
            return false;
        }
        if let Some(pat) = &self.instance
            && !matches_opt_regex(pat, meta.instance.as_deref())
        {
            return false;
        }
        if let Some(pat) = &self.role
            && !matches_opt_regex(pat, meta.role.as_deref())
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

    /// Validate that all regex pattern fields compile cleanly.
    pub fn validate(&self) -> Result<(), String> {
        let fields = [
            ("app_id", self.app_id.as_deref()),
            ("title", self.title.as_deref()),
            ("class", self.class.as_deref()),
            ("instance", self.instance.as_deref()),
            ("role", self.role.as_deref()),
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

fn matches_opt_regex(pattern: &str, value: Option<&str>) -> bool {
    let Some(val) = value else {
        return false;
    };
    match Regex::new(pattern) {
        Ok(re) => re.is_match(val),
        Err(_) => val == pattern,
    }
}

/// Placement overrides applied when a [`WindowRule`] matches.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleAction {
    pub floating: Option<bool>,
    pub workspace: Option<String>,
    pub focus: Option<bool>,
    pub fullscreen: Option<bool>,
    pub size: Option<Size>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floating_rect: Option<Rect>,
    pub target_receptacle: Option<NodeId>,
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
        if self.size.is_none() {
            self.size = other.size;
        }
        if self.floating_rect.is_none() {
            self.floating_rect = other.floating_rect;
        }
        if self.target_receptacle.is_none() {
            self.target_receptacle = other.target_receptacle;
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

/// Evaluate one-shot rules first (consuming the first matching one-shot rule), then static rules.
pub fn evaluate_rules(
    meta: &WindowMeta,
    one_shot_rules: &mut Vec<WindowRule>,
    static_rules: &[WindowRule],
) -> RuleAction {
    let mut resolved = RuleAction::default();

    if let Some(idx) = one_shot_rules.iter().position(|r| r.matcher.matches(meta)) {
        let rule = one_shot_rules.remove(idx);
        resolved.merge_fallback(&rule.action);
    }

    for rule in static_rules {
        if rule.matcher.matches(meta) {
            resolved.merge_fallback(&rule.action);
        }
    }

    resolved
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let meta = WindowMeta {
            app_id: Some("alacritty".to_string()),
            ..Default::default()
        };

        let first = evaluate_rules(&meta, &mut one_shot, &statics);
        assert!(one_shot.is_empty());
        assert_eq!(first.floating, Some(true));
        assert_eq!(first.workspace.as_deref(), Some("3"));
        assert_eq!(first.focus, Some(false));

        let second = evaluate_rules(&meta, &mut one_shot, &statics);
        assert_eq!(second.floating, Some(false));
        assert_eq!(second.workspace, None);
        assert_eq!(second.focus, Some(false));
    }
}
