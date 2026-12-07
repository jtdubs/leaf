//! Pure serializable layout templates for `leafctl layout save` / `restore`.
//!
//! Zero IO lives in `leaf-core`: the Smithay shell (`leaf`) optionally enriches
//! `spawn`/`cwd` fields on export via [`State::export_layout_with`] and executes
//! returned [`SpawnEntry`] items on restore.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::action::CoreError;
use crate::effect::{CoreIpcEvent, Effect};
use crate::geometry::{Rect, Size};
use crate::id::{MonitorId, NodeId, WindowId, WorkspaceId};
use crate::rules::{RuleAction, RuleMatcher, WindowRule};
use crate::state::State;
use crate::tree::{
    LeafContent, Node, NodeKind, SplitChild, collect_leaves, collect_subtree, collect_window_leaves,
};
use crate::types::{FocusTarget, LayoutMode, SplitAxis};

/// Current [`LayoutTemplate`] schema version.
pub const LAYOUT_TEMPLATE_VERSION: u32 = 1;

/// Maximum allowed nesting depth for a [`TreeNodeTemplate`].
pub const MAX_TEMPLATE_DEPTH: usize = 64;

const fn default_layout_version() -> u32 {
    LAYOUT_TEMPLATE_VERSION
}

/// Serializable snapshot of one or more workspace layouts (canonical N-ary trees,
/// floating rects, and optional app metadata/spawn commands).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayoutTemplate {
    /// Schema version (currently [`LAYOUT_TEMPLATE_VERSION`]).
    #[serde(default = "default_layout_version")]
    pub version: u32,
    /// Name of the focused workspace at export time, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_workspace: Option<String>,
    /// Exported workspaces in deterministic order.
    pub workspaces: Vec<WorkspaceTemplate>,
}

/// Serializable template for a single workspace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceTemplate {
    pub name: String,
    #[serde(default)]
    pub layout: LayoutMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<TreeNodeTemplate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub floating: Vec<FloatingTemplate>,
}

/// A weighted child inside a [`TreeNodeTemplate::Split`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SplitChildTemplate {
    pub weight: f32,
    pub node: TreeNodeTemplate,
}

/// Serializable N-ary tiling tree node template.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum TreeNodeTemplate {
    Split {
        axis: SplitAxis,
        children: Vec<SplitChildTemplate>,
    },
    Leaf {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        spawn: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
    Receptacle,
}

/// Serializable template for a floating window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FloatingTemplate {
    pub rect: Rect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawn: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// A process invocation to spawn when restoring a layout with `--spawn`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnEntry {
    pub cmdline: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// Result of [`State::restore_layout`]: effects for the shell to execute plus recorded app spawns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestorePlan {
    pub effects: Vec<Effect>,
    pub spawns: Vec<SpawnEntry>,
    pub armed_rules: usize,
    pub created_receptacles: usize,
}

impl State {
    /// Export a single named workspace (`Some(name)`) or all workspaces (`None`) as a pure
    /// [`LayoutTemplate`] without process `spawn`/`cwd` metadata.
    pub fn export_layout(&self, workspace: Option<&str>) -> Result<LayoutTemplate, CoreError> {
        self.export_layout_with(workspace, |_| (None, None))
    }

    /// Export workspace layout(s), invoking `resolve_app(window_id)` to optionally attach
    /// `(spawn, cwd)` metadata to each concrete window leaf and floating window.
    pub fn export_layout_with<F>(
        &self,
        workspace: Option<&str>,
        mut resolve_app: F,
    ) -> Result<LayoutTemplate, CoreError>
    where
        F: FnMut(WindowId) -> (Option<Vec<String>>, Option<String>),
    {
        let ws_ids: Vec<WorkspaceId> = match workspace {
            Some(name) => {
                let id = self
                    .workspace_by_name(name)
                    .ok_or_else(|| CoreError::UnknownWorkspace(name.to_string()))?;
                vec![id]
            }
            None => self
                .workspace_order
                .iter()
                .copied()
                .filter(|id| self.workspaces.contains_key(*id))
                .collect(),
        };

        let active_ws_id = self.active_or_fallback_workspace();
        let focused_workspace = if ws_ids.contains(&active_ws_id) {
            self.workspaces.get(active_ws_id).map(|ws| ws.name.clone())
        } else {
            None
        };

        let mut workspaces = Vec::with_capacity(ws_ids.len());
        for ws_id in ws_ids {
            let Some(ws) = self.workspaces.get(ws_id) else {
                continue;
            };
            let root = ws
                .root
                .and_then(|root_id| self.export_tree_node(root_id, &mut resolve_app));
            let floating = ws
                .floating
                .iter()
                .filter_map(|&wid| {
                    let win = self.windows.get(wid)?;
                    let (spawn, cwd) = resolve_app(wid);
                    Some(FloatingTemplate {
                        rect: win.floating_rect,
                        app_id: win.meta.app_id.clone(),
                        title: win.meta.title.clone(),
                        spawn,
                        cwd,
                    })
                })
                .collect();

            workspaces.push(WorkspaceTemplate {
                name: ws.name.clone(),
                layout: ws.layout,
                root,
                floating,
            });
        }

        Ok(LayoutTemplate {
            version: LAYOUT_TEMPLATE_VERSION,
            focused_workspace,
            workspaces,
        })
    }

    fn export_tree_node<F>(&self, nid: NodeId, resolve_app: &mut F) -> Option<TreeNodeTemplate>
    where
        F: FnMut(WindowId) -> (Option<Vec<String>>, Option<String>),
    {
        let node = self.nodes.get(nid)?;
        match &node.kind {
            NodeKind::Split { axis, children } => {
                let exported_children: Vec<SplitChildTemplate> = children
                    .iter()
                    .filter_map(|ch| {
                        Some(SplitChildTemplate {
                            weight: ch.weight,
                            node: self.export_tree_node(ch.node, resolve_app)?,
                        })
                    })
                    .collect();
                Some(TreeNodeTemplate::Split {
                    axis: *axis,
                    children: exported_children,
                })
            }
            NodeKind::Leaf(LeafContent::Window(wid)) => {
                let win = self.windows.get(*wid);
                let (spawn, cwd) = resolve_app(*wid);
                Some(TreeNodeTemplate::Leaf {
                    app_id: win.and_then(|w| w.meta.app_id.clone()),
                    title: win.and_then(|w| w.meta.title.clone()),
                    spawn,
                    cwd,
                })
            }
            NodeKind::Leaf(LeafContent::Receptacle) => Some(TreeNodeTemplate::Receptacle),
        }
    }

    /// Atomically validate and restore `template` into target workspace(s).
    ///
    /// - Validates schema version, split weights (`> 0.0` and finite), non-empty splits,
    ///   floating rects, and target workspace occupancy **before** mutating live state.
    /// - Rejects non-empty target workspaces unless `replace == true`.
    /// - When `replace == true`, clears existing receptacles and detaches existing windows
    ///   (emitting [`Effect::CloseWindow`] so the shell requests graceful close while keeping
    ///   all core invariants intact immediately).
    /// - Builds the canonical normalized N-ary tree of `Receptacle`s, restores [`LayoutMode`],
    ///   arms FIFO one-shot [`WindowRule`]s targeting each created receptacle or floating rect,
    ///   and returns the list of [`SpawnEntry`] items to launch.
    pub fn restore_layout(
        &mut self,
        template: &LayoutTemplate,
        target_workspace: Option<&str>,
        replace: bool,
    ) -> Result<RestorePlan, CoreError> {
        // Phase 1: Full upfront validation (zero state mutation on error).
        if template.version != LAYOUT_TEMPLATE_VERSION {
            return Err(CoreError::InvalidLayout(format!(
                "unsupported layout template version {} (expected {LAYOUT_TEMPLATE_VERSION})",
                template.version
            )));
        }
        if template.workspaces.is_empty() {
            return Err(CoreError::InvalidLayout(
                "layout template contains no workspaces".to_string(),
            ));
        }
        if target_workspace.is_some() && template.workspaces.len() > 1 {
            return Err(CoreError::InvalidLayout(
                "cannot override target workspace when template contains multiple workspaces"
                    .to_string(),
            ));
        }

        let mut seen_names = HashSet::new();
        let mut resolved_targets: Vec<(&WorkspaceTemplate, String)> =
            Vec::with_capacity(template.workspaces.len());

        for ws_tpl in &template.workspaces {
            let resolved_name = target_workspace.unwrap_or(&ws_tpl.name).to_string();
            if resolved_name.trim().is_empty() {
                return Err(CoreError::InvalidLayout(
                    "workspace name must not be empty".to_string(),
                ));
            }
            if !seen_names.insert(resolved_name.clone()) {
                return Err(CoreError::InvalidLayout(format!(
                    "duplicate workspace '{resolved_name}' in layout template"
                )));
            }
            if let Some(ref root_tpl) = ws_tpl.root {
                validate_tree_template(root_tpl, 0)?;
            }
            for fl in &ws_tpl.floating {
                if fl.rect.width <= 0 || fl.rect.height <= 0 {
                    return Err(CoreError::InvalidLayout(format!(
                        "floating window rect must have positive dimensions (got {}x{})",
                        fl.rect.width, fl.rect.height
                    )));
                }
            }
            if !replace
                && let Some(ws_id) = self.workspace_by_name(&resolved_name)
                && self.workspaces.get(ws_id).is_some_and(|ws| !ws.is_empty())
            {
                return Err(CoreError::WorkspaceNotEmpty(resolved_name));
            }
            resolved_targets.push((ws_tpl, resolved_name));
        }

        // Phase 2: Mutate state atomically.
        let mut effects = Vec::new();
        let mut spawns = Vec::new();
        let mut armed_rules = 0usize;
        let mut created_receptacles = 0usize;
        let mut restored_ws_ids = Vec::with_capacity(resolved_targets.len());
        let mut restored_names = HashSet::with_capacity(resolved_targets.len());

        for (ws_tpl, resolved_name) in resolved_targets {
            let ws_id = self.get_or_create_workspace(&resolved_name);
            restored_ws_ids.push(ws_id);
            restored_names.insert(resolved_name.clone());

            if replace && self.workspaces.get(ws_id).is_some_and(|ws| !ws.is_empty()) {
                self.clear_workspace_for_replace(ws_id, &mut effects);
            }

            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.layout = ws_tpl.layout;
            }

            if let Some(ref root_tpl) = ws_tpl.root {
                let mut leaf_bindings = Vec::new();
                let root_id = self.materialize_tree_template(root_tpl, None, &mut leaf_bindings);
                created_receptacles += leaf_bindings.len();

                if let Some(ws) = self.workspaces.get_mut(ws_id) {
                    ws.root = Some(root_id);
                }
                self.normalize_workspace(ws_id);

                // Focus the leftmost receptacle leaf in the restored tree.
                let first_leaf = self
                    .workspaces
                    .get(ws_id)
                    .and_then(|ws| ws.root)
                    .and_then(|r| collect_leaves(&self.nodes, r).into_iter().next());
                if let Some(ws) = self.workspaces.get_mut(ws_id) {
                    ws.focused_target = first_leaf.map(FocusTarget::TiledNode);
                }

                for binding in leaf_bindings {
                    if let Some(matcher) =
                        build_exact_matcher(binding.app_id.as_deref(), binding.title.as_deref())
                    {
                        self.push_one_shot_rule(WindowRule {
                            matcher,
                            action: RuleAction {
                                floating: Some(false),
                                workspace: Some(resolved_name.clone()),
                                target_receptacle: Some(binding.node_id),
                                ..Default::default()
                            },
                            one_shot: true,
                        });
                        armed_rules += 1;
                    }
                    if let Some(cmdline) = binding.spawn
                        && !cmdline.is_empty()
                    {
                        spawns.push(SpawnEntry {
                            cmdline,
                            cwd: binding.cwd,
                        });
                    }
                }
            }

            for fl in &ws_tpl.floating {
                if let Some(matcher) =
                    build_exact_matcher(fl.app_id.as_deref(), fl.title.as_deref())
                {
                    let rect = fl.rect.clamp_min_one();
                    self.push_one_shot_rule(WindowRule {
                        matcher,
                        action: RuleAction {
                            floating: Some(true),
                            workspace: Some(resolved_name.clone()),
                            size: Some(Size::new(rect.width, rect.height)),
                            floating_rect: Some(rect),
                            ..Default::default()
                        },
                        one_shot: true,
                    });
                    armed_rules += 1;
                }
                if let Some(ref cmdline) = fl.spawn
                    && !cmdline.is_empty()
                {
                    spawns.push(SpawnEntry {
                        cmdline: cmdline.clone(),
                        cwd: fl.cwd.clone(),
                    });
                }
            }
        }

        // Restore focused workspace when importing a multi/default layout without explicit target override.
        if target_workspace.is_none()
            && let Some(ref focus_ws) = template.focused_workspace
            && restored_names.contains(focus_ws)
        {
            let _ = self.focus_workspace_by_name(focus_ws);
        }

        // Emit configures, IPC notifications, and redraws for all restored & viewed workspaces.
        let mut notified_ws = HashSet::new();
        let mut redraw_monitors = HashSet::new();
        for ws_id in restored_ws_ids {
            if self.workspaces.contains_key(ws_id) && notified_ws.insert(ws_id) {
                self.emit_workspace_configures(ws_id, &mut effects);
                effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
                    workspace_id: ws_id,
                }));
                if let Some(mid) = self.monitor_for_workspace(ws_id) {
                    redraw_monitors.insert(mid);
                }
            }
        }
        let viewed: Vec<(MonitorId, WorkspaceId)> = self
            .monitors
            .iter()
            .map(|(mid, m)| (mid, m.active_workspace))
            .collect();
        for (mid, ws_id) in viewed {
            if notified_ws.insert(ws_id) {
                self.emit_workspace_configures(ws_id, &mut effects);
            }
            redraw_monitors.insert(mid);
        }
        for mid in redraw_monitors {
            effects.push(Effect::RequestRedraw { monitor_id: mid });
        }
        effects.push(Effect::ReevaluateFocus);
        effects.push(self.focus_changed_event());

        self.bump_layout_generation();
        self.assert_invariants();

        Ok(RestorePlan {
            effects,
            spawns,
            armed_rules,
            created_receptacles,
        })
    }

    fn clear_workspace_for_replace(&mut self, ws_id: WorkspaceId, effects: &mut Vec<Effect>) {
        let mut removed_nodes = HashSet::new();
        let mut removed_windows = Vec::new();

        if let Some(root) = self.workspaces.get(ws_id).and_then(|ws| ws.root) {
            for (_, wid) in collect_window_leaves(&self.nodes, root) {
                removed_windows.push(wid);
            }
            for nid in collect_subtree(&self.nodes, root) {
                self.nodes.remove(nid);
                removed_nodes.insert(nid);
            }
        }

        let ws_name = self.workspaces.get(ws_id).map(|ws| ws.name.clone());

        if let Some(ws) = self.workspaces.get_mut(ws_id) {
            removed_windows.append(&mut ws.floating);
            ws.root = None;
            ws.fullscreen = None;
            ws.preselect = None;
            ws.focused_target = None;
            ws.navigation_depth = None;
            ws.visual_anchor = None;
            ws.resize_edge = None;
            ws.focus_history.clear();
        }
        if self.mark.is_some_and(|m| m.workspace_id == ws_id) {
            self.mark = None;
        }

        for wid in removed_windows {
            self.windows.remove(wid);
            self.window_nodes.remove(wid);
            effects.push(Effect::CloseWindow { id: wid });
            effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
                window_id: wid,
            }));
        }

        // Drop any stale one-shot rules targeting removed receptacles or floating slots on this workspace.
        self.retain_one_shot_rules(|rule| {
            let stale_receptacle = rule
                .action
                .target_receptacle
                .is_some_and(|nid| removed_nodes.contains(&nid));
            let stale_floating = ws_name.as_deref().is_some_and(|name| {
                rule.action.floating == Some(true)
                    && rule.action.floating_rect.is_some()
                    && rule.action.workspace.as_deref() == Some(name)
            });
            !stale_receptacle && !stale_floating
        });
    }

    fn materialize_tree_template(
        &mut self,
        tpl: &TreeNodeTemplate,
        parent: Option<NodeId>,
        leaf_bindings: &mut Vec<RestoredLeafBinding>,
    ) -> NodeId {
        match tpl {
            TreeNodeTemplate::Split { axis, children } => {
                let split_id = self.nodes.insert(Node {
                    parent,
                    kind: NodeKind::Split {
                        axis: *axis,
                        children: Vec::with_capacity(children.len()),
                    },
                });
                let mut built_children = Vec::with_capacity(children.len());
                for ch in children {
                    let child_id =
                        self.materialize_tree_template(&ch.node, Some(split_id), leaf_bindings);
                    built_children.push(SplitChild {
                        node: child_id,
                        weight: ch.weight,
                    });
                }
                if let Some(Node {
                    kind:
                        NodeKind::Split {
                            children: slot_children,
                            ..
                        },
                    ..
                }) = self.nodes.get_mut(split_id)
                {
                    *slot_children = built_children;
                }
                split_id
            }
            TreeNodeTemplate::Leaf {
                app_id,
                title,
                spawn,
                cwd,
            } => {
                let nid = self.nodes.insert(Node {
                    parent,
                    kind: NodeKind::Leaf(LeafContent::Receptacle),
                });
                leaf_bindings.push(RestoredLeafBinding {
                    node_id: nid,
                    app_id: app_id.clone(),
                    title: title.clone(),
                    spawn: spawn.clone(),
                    cwd: cwd.clone(),
                });
                nid
            }
            TreeNodeTemplate::Receptacle => {
                let nid = self.nodes.insert(Node {
                    parent,
                    kind: NodeKind::Leaf(LeafContent::Receptacle),
                });
                leaf_bindings.push(RestoredLeafBinding {
                    node_id: nid,
                    app_id: None,
                    title: None,
                    spawn: None,
                    cwd: None,
                });
                nid
            }
        }
    }
}

struct RestoredLeafBinding {
    node_id: NodeId,
    app_id: Option<String>,
    title: Option<String>,
    spawn: Option<Vec<String>>,
    cwd: Option<String>,
}

fn validate_tree_template(node: &TreeNodeTemplate, depth: usize) -> Result<(), CoreError> {
    if depth > MAX_TEMPLATE_DEPTH {
        return Err(CoreError::InvalidLayout(format!(
            "layout tree exceeds maximum nesting depth of {MAX_TEMPLATE_DEPTH}"
        )));
    }
    match node {
        TreeNodeTemplate::Split { children, .. } => {
            if children.is_empty() {
                return Err(CoreError::InvalidLayout(
                    "split node must have at least one child".to_string(),
                ));
            }
            for ch in children {
                if !ch.weight.is_finite() || ch.weight <= 0.0 {
                    return Err(CoreError::InvalidLayout(format!(
                        "split child weight must be finite and > 0.0 (got {})",
                        ch.weight
                    )));
                }
                validate_tree_template(&ch.node, depth + 1)?;
            }
            Ok(())
        }
        TreeNodeTemplate::Leaf { .. } | TreeNodeTemplate::Receptacle => Ok(()),
    }
}

/// Build an anchored exact-match [`RuleMatcher`] preferring `app_id` (which is stable across
/// app relaunches) and falling back to `title` if `app_id` is absent.
fn build_exact_matcher(app_id: Option<&str>, title: Option<&str>) -> Option<RuleMatcher> {
    if let Some(app) = app_id.filter(|s| !s.is_empty()) {
        return Some(RuleMatcher {
            app_id: Some(format!("^{}$", regex::escape(app))),
            ..Default::default()
        });
    }
    if let Some(t) = title.filter(|s| !s.is_empty()) {
        return Some(RuleMatcher {
            title: Some(format!("^{}$", regex::escape(t))),
            ..Default::default()
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::action::{CoreAction, CoreEvent, NodeSelector};
    use crate::types::{CoreConfig, Direction, WindowMeta};

    fn state_with_monitor() -> State {
        let mut state = State::new(CoreConfig::default());
        state.on_monitor_added(
            "DP-1".to_string(),
            Rect::new(0, 0, 1920, 1080),
            Rect::new(0, 0, 1920, 1080),
        );
        state
    }

    fn spawn_window(state: &mut State, app_id: &str, title: &str) -> WindowId {
        let (wid, _) = state.on_window_pending(WindowMeta {
            app_id: Some(app_id.to_string()),
            title: Some(title.to_string()),
            ..Default::default()
        });
        state
            .apply(CoreEvent::WindowActivated { window_id: wid })
            .unwrap();
        wid
    }

    #[test]
    fn export_and_restore_nested_nary_and_floating_roundtrip() {
        let mut state = state_with_monitor();
        let w1 = spawn_window(&mut state, "alacritty", "editor");
        let w2 = spawn_window(&mut state, "firefox", "docs");
        state
            .apply(CoreAction::Preselect {
                direction: Direction::South,
                ratio: Some(0.35),
                target: None,
            })
            .unwrap();
        let _w3 = spawn_window(&mut state, "foot", "logs");

        // Add a floating window with custom rect.
        let w4 = spawn_window(&mut state, "pavucontrol", "Volume");
        state
            .apply(CoreAction::ToggleFloating {
                target: Some(NodeSelector::Window(w4)),
            })
            .unwrap();
        state
            .apply(CoreAction::SetFloatingRect {
                window_id: w4,
                rect: Rect::new(120, 80, 640, 480),
            })
            .unwrap();

        let exported = state
            .export_layout_with(Some("1"), |wid| {
                if wid == w1 {
                    (
                        Some(vec![
                            "alacritty".to_string(),
                            "-e".to_string(),
                            "nvim".to_string(),
                        ]),
                        Some("/tmp".to_string()),
                    )
                } else if wid == w2 {
                    (Some(vec!["firefox".to_string()]), None)
                } else {
                    (None, None)
                }
            })
            .unwrap();

        assert_eq!(exported.version, LAYOUT_TEMPLATE_VERSION);
        assert_eq!(exported.focused_workspace.as_deref(), Some("1"));
        assert_eq!(exported.workspaces.len(), 1);
        assert_eq!(exported.workspaces[0].floating.len(), 1);
        assert_eq!(
            exported.workspaces[0].floating[0].rect,
            Rect::new(120, 80, 640, 480)
        );

        // JSON roundtrip.
        let json = serde_json::to_string_pretty(&exported).unwrap();
        let decoded: LayoutTemplate = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, exported);

        // Restore into a fresh state on workspace "2".
        let mut fresh = state_with_monitor();
        let plan = fresh.restore_layout(&decoded, Some("2"), false).unwrap();
        assert!(fresh.check_invariants().is_ok());
        assert_eq!(plan.created_receptacles, 3);
        assert_eq!(plan.armed_rules, 4); // 3 tiled + 1 floating
        assert_eq!(plan.spawns.len(), 2);
        assert_eq!(plan.spawns[0].cmdline, vec!["alacritty", "-e", "nvim"]);
        assert_eq!(plan.spawns[0].cwd.as_deref(), Some("/tmp"));

        // Spawning matching windows fills exact receptacles and floating rect!
        let nw1 = spawn_window(&mut fresh, "alacritty", "different-title");
        let nw2 = spawn_window(&mut fresh, "firefox", "new-tab");
        let nw3 = spawn_window(&mut fresh, "foot", "shell");
        let nw4 = spawn_window(&mut fresh, "pavucontrol", "Volume Control");

        assert!(fresh.check_invariants().is_ok());
        assert!(fresh.one_shot_rules().is_empty());

        let ws2 = fresh.workspace_by_name("2").unwrap();
        assert_eq!(fresh.windows[nw1].workspace, Some(ws2));
        assert_eq!(fresh.windows[nw2].workspace, Some(ws2));
        assert_eq!(fresh.windows[nw3].workspace, Some(ws2));
        assert_eq!(fresh.windows[nw4].workspace, Some(ws2));
        assert!(fresh.windows[nw4].floating);
        assert_eq!(
            fresh.windows[nw4].floating_rect,
            Rect::new(120, 80, 640, 480)
        );

        // Verify normalized tree shapes match!
        let re_exported = fresh.export_layout(Some("2")).unwrap();
        assert_eq!(
            strip_titles_and_spawns(exported.workspaces[0].root.as_ref().unwrap()),
            strip_titles_and_spawns(re_exported.workspaces[0].root.as_ref().unwrap())
        );
    }

    #[test]
    fn restore_rejects_non_empty_without_replace_and_succeeds_with_replace() {
        let mut state = state_with_monitor();
        let existing = spawn_window(&mut state, "alacritty", "old");
        let tpl = state.export_layout(Some("1")).unwrap();

        // Without replace: error, state untouched.
        let err = state.restore_layout(&tpl, None, false).unwrap_err();
        assert!(matches!(err, CoreError::WorkspaceNotEmpty(ref n) if n == "1"));
        assert!(state.windows.contains_key(existing));

        // With replace: emits CloseWindow for old window and builds receptacles cleanly.
        let plan = state.restore_layout(&tpl, None, true).unwrap();
        assert!(state.check_invariants().is_ok());
        assert!(!state.windows.contains_key(existing));
        assert!(
            plan.effects
                .iter()
                .any(|e| matches!(e, Effect::CloseWindow { id } if *id == existing))
        );
        assert_eq!(plan.created_receptacles, 1);
    }

    #[test]
    fn restore_rejects_invalid_templates_atomically() {
        let mut state = state_with_monitor();
        let before_ws_count = state.workspaces.len();

        let bad_templates = vec![
            // Empty workspaces
            LayoutTemplate {
                version: 1,
                focused_workspace: None,
                workspaces: vec![],
            },
            // Unsupported version
            LayoutTemplate {
                version: 99,
                focused_workspace: None,
                workspaces: vec![WorkspaceTemplate {
                    name: "1".to_string(),
                    layout: LayoutMode::Tiled,
                    root: None,
                    floating: vec![],
                }],
            },
            // Empty split
            LayoutTemplate {
                version: 1,
                focused_workspace: None,
                workspaces: vec![WorkspaceTemplate {
                    name: "2".to_string(),
                    layout: LayoutMode::Tiled,
                    root: Some(TreeNodeTemplate::Split {
                        axis: SplitAxis::Horizontal,
                        children: vec![],
                    }),
                    floating: vec![],
                }],
            },
            // Zero weight
            LayoutTemplate {
                version: 1,
                focused_workspace: None,
                workspaces: vec![WorkspaceTemplate {
                    name: "2".to_string(),
                    layout: LayoutMode::Tiled,
                    root: Some(TreeNodeTemplate::Split {
                        axis: SplitAxis::Horizontal,
                        children: vec![
                            SplitChildTemplate {
                                weight: 0.0,
                                node: TreeNodeTemplate::Receptacle,
                            },
                            SplitChildTemplate {
                                weight: 1.0,
                                node: TreeNodeTemplate::Receptacle,
                            },
                        ],
                    }),
                    floating: vec![],
                }],
            },
            // NaN weight
            LayoutTemplate {
                version: 1,
                focused_workspace: None,
                workspaces: vec![WorkspaceTemplate {
                    name: "2".to_string(),
                    layout: LayoutMode::Tiled,
                    root: Some(TreeNodeTemplate::Split {
                        axis: SplitAxis::Horizontal,
                        children: vec![
                            SplitChildTemplate {
                                weight: f32::NAN,
                                node: TreeNodeTemplate::Receptacle,
                            },
                            SplitChildTemplate {
                                weight: 1.0,
                                node: TreeNodeTemplate::Receptacle,
                            },
                        ],
                    }),
                    floating: vec![],
                }],
            },
            // Negative floating rect dimension
            LayoutTemplate {
                version: 1,
                focused_workspace: None,
                workspaces: vec![WorkspaceTemplate {
                    name: "2".to_string(),
                    layout: LayoutMode::Tiled,
                    root: None,
                    floating: vec![FloatingTemplate {
                        rect: Rect::new(0, 0, -10, 100),
                        app_id: Some("foo".to_string()),
                        title: None,
                        spawn: None,
                        cwd: None,
                    }],
                }],
            },
        ];

        for bad in bad_templates {
            assert!(state.restore_layout(&bad, None, true).is_err());
            assert_eq!(state.workspaces.len(), before_ws_count);
            assert!(state.check_invariants().is_ok());
        }
    }

    #[test]
    fn restore_normalizes_same_axis_nested_splits() {
        let mut state = state_with_monitor();
        let tpl = LayoutTemplate {
            version: 1,
            focused_workspace: Some("1".to_string()),
            workspaces: vec![WorkspaceTemplate {
                name: "1".to_string(),
                layout: LayoutMode::Monocle,
                root: Some(TreeNodeTemplate::Split {
                    axis: SplitAxis::Horizontal,
                    children: vec![
                        SplitChildTemplate {
                            weight: 1.0,
                            node: TreeNodeTemplate::Split {
                                axis: SplitAxis::Horizontal,
                                children: vec![
                                    SplitChildTemplate {
                                        weight: 1.0,
                                        node: TreeNodeTemplate::Leaf {
                                            app_id: Some("a".to_string()),
                                            title: None,
                                            spawn: None,
                                            cwd: None,
                                        },
                                    },
                                    SplitChildTemplate {
                                        weight: 1.0,
                                        node: TreeNodeTemplate::Leaf {
                                            app_id: Some("b".to_string()),
                                            title: None,
                                            spawn: None,
                                            cwd: None,
                                        },
                                    },
                                ],
                            },
                        },
                        SplitChildTemplate {
                            weight: 1.0,
                            node: TreeNodeTemplate::Leaf {
                                app_id: Some("c".to_string()),
                                title: None,
                                spawn: None,
                                cwd: None,
                            },
                        },
                    ],
                }),
                floating: vec![],
            }],
        };

        let plan = state.restore_layout(&tpl, None, false).unwrap();
        assert!(state.check_invariants().is_ok());
        assert_eq!(plan.created_receptacles, 3);
        let ws1 = state.workspace_by_name("1").unwrap();
        assert_eq!(state.workspaces[ws1].layout, LayoutMode::Monocle);
        let root = state.workspaces[ws1].root.unwrap();
        match &state.nodes[root].kind {
            NodeKind::Split { axis, children } => {
                assert_eq!(*axis, SplitAxis::Horizontal);
                assert_eq!(children.len(), 3);
                // Spliced weights: 0.5, 0.5, 1.0
                assert!((children[0].weight - 0.5).abs() < 1e-4);
                assert!((children[1].weight - 0.5).abs() < 1e-4);
                assert!((children[2].weight - 1.0).abs() < 1e-4);
            }
            NodeKind::Leaf(_) => panic!("expected normalized 3-child split"),
        }
    }

    fn strip_titles_and_spawns(node: &TreeNodeTemplate) -> TreeNodeTemplate {
        match node {
            TreeNodeTemplate::Split { axis, children } => TreeNodeTemplate::Split {
                axis: *axis,
                children: children
                    .iter()
                    .map(|ch| SplitChildTemplate {
                        weight: (ch.weight * 1000.0).round() / 1000.0,
                        node: strip_titles_and_spawns(&ch.node),
                    })
                    .collect(),
            },
            TreeNodeTemplate::Leaf { app_id, .. } => TreeNodeTemplate::Leaf {
                app_id: app_id.clone(),
                title: None,
                spawn: None,
                cwd: None,
            },
            TreeNodeTemplate::Receptacle => TreeNodeTemplate::Receptacle,
        }
    }

    fn arb_tree_template(depth: u32) -> BoxedStrategy<TreeNodeTemplate> {
        let leaf = prop_oneof![
            Just(TreeNodeTemplate::Receptacle),
            "[a-z]{1,6}".prop_map(|app| TreeNodeTemplate::Leaf {
                app_id: Some(app),
                title: None,
                spawn: None,
                cwd: None,
            }),
        ];
        if depth == 0 {
            return leaf.boxed();
        }
        let child = (0.1f32..10.0f32, arb_tree_template(depth - 1))
            .prop_map(|(weight, node)| SplitChildTemplate { weight, node });
        prop_oneof![
            leaf,
            (
                prop_oneof![Just(SplitAxis::Horizontal), Just(SplitAxis::Vertical)],
                prop::collection::vec(child, 1..=4),
            )
                .prop_map(|(axis, children)| TreeNodeTemplate::Split { axis, children }),
        ]
        .boxed()
    }

    proptest! {
        #[test]
        fn proptest_export_restore_roundtrip_preserves_invariants_and_normalized_tree(
            root in arb_tree_template(3),
            monocle in any::<bool>(),
        ) {
            let layout_mode = if monocle { LayoutMode::Monocle } else { LayoutMode::Tiled };
            let tpl = LayoutTemplate {
                version: LAYOUT_TEMPLATE_VERSION,
                focused_workspace: Some("1".to_string()),
                workspaces: vec![WorkspaceTemplate {
                    name: "1".to_string(),
                    layout: layout_mode,
                    root: Some(root),
                    floating: vec![],
                }],
            };

            let mut s1 = state_with_monitor();
            let plan1 = s1.restore_layout(&tpl, None, false).unwrap();
            prop_assert!(s1.check_invariants().is_ok());

            let exported1 = s1.export_layout(Some("1")).unwrap();
            prop_assert_eq!(exported1.workspaces[0].layout, layout_mode);

            // Second restore of the already-normalized export must produce identical structure.
            let mut s2 = state_with_monitor();
            let plan2 = s2.restore_layout(&exported1, None, false).unwrap();
            prop_assert!(s2.check_invariants().is_ok());
            prop_assert_eq!(plan1.created_receptacles, plan2.created_receptacles);

            let exported2 = s2.export_layout(Some("1")).unwrap();
            prop_assert_eq!(exported1, exported2);
        }
    }

    #[test]
    fn restore_layout_rejects_excessive_nesting_depth() {
        let mut state = state_with_monitor();
        // Build a tree nested deeper than MAX_TEMPLATE_DEPTH.
        let mut node = TreeNodeTemplate::Receptacle;
        for depth in 0..=MAX_TEMPLATE_DEPTH {
            let axis = if depth % 2 == 0 {
                SplitAxis::Horizontal
            } else {
                SplitAxis::Vertical
            };
            node = TreeNodeTemplate::Split {
                axis,
                children: vec![SplitChildTemplate { weight: 1.0, node }],
            };
        }
        let tpl = LayoutTemplate {
            version: LAYOUT_TEMPLATE_VERSION,
            focused_workspace: None,
            workspaces: vec![WorkspaceTemplate {
                name: "deep".to_string(),
                layout: LayoutMode::Tiled,
                root: Some(node),
                floating: vec![],
            }],
        };
        let err = state.restore_layout(&tpl, None, false).unwrap_err();
        assert!(matches!(err, CoreError::InvalidLayout(msg) if msg.contains("nesting depth")));
        assert!(state.workspace_by_name("deep").is_none());
        state.check_invariants().unwrap();
    }

    #[test]
    fn restore_layout_skips_workspace_changed_for_pruned_adhoc_workspace() {
        let mut state = state_with_monitor();
        // Switch focused monitor to an empty ad-hoc workspace "ephemeral".
        state
            .apply(CoreAction::FocusWorkspace {
                name: "ephemeral".to_string(),
            })
            .unwrap();
        let ephemeral_id = state.workspace_by_name("ephemeral").unwrap();

        // Restore a template containing both "ephemeral" (empty) and "target" (with a receptacle),
        // with focused_workspace = "target". Switching focus to "target" prunes "ephemeral".
        let tpl = LayoutTemplate {
            version: LAYOUT_TEMPLATE_VERSION,
            focused_workspace: Some("target".to_string()),
            workspaces: vec![
                WorkspaceTemplate {
                    name: "ephemeral".to_string(),
                    layout: LayoutMode::Tiled,
                    root: None,
                    floating: vec![],
                },
                WorkspaceTemplate {
                    name: "target".to_string(),
                    layout: LayoutMode::Tiled,
                    root: Some(TreeNodeTemplate::Receptacle),
                    floating: vec![],
                },
            ],
        };

        let plan = state.restore_layout(&tpl, None, true).unwrap();
        assert!(state.workspace_by_name("ephemeral").is_none());
        assert!(
            !plan
                .effects
                .contains(&Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
                    workspace_id: ephemeral_id,
                })),
            "must not emit WorkspaceChanged for pruned ad-hoc workspace"
        );
        state.check_invariants().unwrap();
    }
}
