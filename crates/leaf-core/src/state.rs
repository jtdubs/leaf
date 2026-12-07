//! Top-level deterministic `State` machine, command/event dispatch, effect generation, and invariant checker.

use std::collections::{HashMap, HashSet};

use slotmap::{SecondaryMap, SlotMap};

use crate::action::{CoreAction, CoreError, CoreEvent, CoreMessage, NodeSelector};
use crate::effect::{CoreIpcEvent, Effect};
use crate::geometry::{MAX_RATIO, MIN_RATIO, Rect};
use crate::id::{MonitorId, NodeId, WindowId, WorkspaceId};
use crate::layout::{compute_layout, compute_workspace_layout};
use crate::monitor::Monitor;
use crate::rules::{WindowRule, evaluate_rules};
use crate::tree::{
    LeafContent, Node, NodeKind, PreselectTarget, is_ancestor, is_valid_canonical_slice,
};
use crate::types::{CoreConfig, FocusTarget, LayoutMode, Mark, SplitAxis, WindowMeta, WindowType};
use crate::window::{Window, WindowLifecycle};
use crate::workspace::Workspace;

/// Deterministic, 100% pure window-management state machine.
#[derive(Debug, Clone)]
pub struct State {
    pub monitors: SlotMap<MonitorId, Monitor>,
    pub workspaces: SlotMap<WorkspaceId, Workspace>,
    /// Preserves workspace creation / config order for deterministic preference resolution.
    pub workspace_order: Vec<WorkspaceId>,
    pub nodes: SlotMap<NodeId, Node>,
    pub windows: SlotMap<WindowId, Window>,
    /// O(1) reverse index from tiled `WindowId` to its `NodeKind::Leaf(LeafContent::Window)` node.
    pub window_nodes: SecondaryMap<WindowId, NodeId>,
    pub focused_monitor: Option<MonitorId>,
    pub last_workspace_by_output: HashMap<String, WorkspaceId>,
    /// Persistent secondary selection (single tiled node or canonical `TiledSlice`).
    pub mark: Option<Mark>,
    pub static_rules: Vec<WindowRule>,
    pub one_shot_rules: Vec<WindowRule>,
    pub config: CoreConfig,
}

impl Default for State {
    fn default() -> Self {
        Self::new(CoreConfig::default())
    }
}

impl State {
    /// Construct a fresh `State` with a persistent workspace `"1"` so the global pool
    /// is never empty (including in 0-monitor mode).
    #[must_use]
    pub fn new(config: CoreConfig) -> Self {
        let mut state = Self {
            monitors: SlotMap::with_key(),
            workspaces: SlotMap::with_key(),
            workspace_order: Vec::new(),
            nodes: SlotMap::with_key(),
            windows: SlotMap::with_key(),
            window_nodes: SecondaryMap::new(),
            focused_monitor: None,
            last_workspace_by_output: HashMap::new(),
            mark: None,
            static_rules: Vec::new(),
            one_shot_rules: Vec::new(),
            config,
        };
        state.create_workspace("1".to_string(), true, None);
        state
    }

    /// O(1) lookup of the tiling tree `NodeId` holding `win_id` (or `None` if floating/unknown).
    #[must_use]
    pub fn window_node(&self, win_id: WindowId) -> Option<NodeId> {
        self.window_nodes.get(win_id).copied()
    }

    #[cfg(debug_assertions)]
    pub(crate) fn assert_invariants(&self) {
        if let Err(err) = self.check_invariants() {
            panic!("leaf-core invariant violated: {err}");
        }
    }

    #[cfg(not(debug_assertions))]
    #[inline]
    pub(crate) fn assert_invariants(&self) {}

    /// Unified state transition entrypoint (`State + CoreMessage -> Result<Vec<Effect>, CoreError>`).
    pub fn apply(&mut self, msg: impl Into<CoreMessage>) -> Result<Vec<Effect>, CoreError> {
        let res = match msg.into() {
            CoreMessage::Action(action) => self.apply_action(action),
            CoreMessage::Event(event) => Ok(self.apply_event(event)),
        };
        self.assert_invariants();
        res
    }

    /// Connect a monitor and return both its newly assigned [`MonitorId`] and emitted effects.
    pub fn on_monitor_added(
        &mut self,
        output_name: String,
        geometry: Rect,
        workarea: Rect,
    ) -> (MonitorId, Vec<Effect>) {
        let mid = self.add_monitor(output_name, geometry, workarea);
        let ws_id = self.monitors[mid].active_workspace;
        let mut effects = Vec::new();
        self.emit_workspace_configures(ws_id, &mut effects);
        effects.push(Effect::ReevaluateFocus);
        effects.push(Effect::EmitIpcEvent(CoreIpcEvent::MonitorChanged {
            monitor_id: mid,
        }));
        effects.push(self.focus_changed_event());
        effects.push(Effect::RequestRedraw { monitor_id: mid });
        self.assert_invariants();
        (mid, effects)
    }

    /// Stage 1 of the two-stage `xdg_toplevel` lifecycle: register a `Pending` window,
    /// evaluate window rules once, place it into its target workspace, and emit its initial
    /// `ConfigureWindow` without stealing focus.
    pub fn on_window_pending(&mut self, meta: WindowMeta) -> (WindowId, Vec<Effect>) {
        let resolved = evaluate_rules(&meta, &mut self.one_shot_rules, &self.static_rules);

        let target_ws = match resolved.workspace {
            Some(ref name) => self.get_or_create_workspace(name),
            None => self.active_or_fallback_workspace(),
        };

        let is_floating = resolved.floating.unwrap_or(matches!(
            meta.window_type,
            WindowType::Dialog | WindowType::Utility
        ));
        let focus_on_activate = resolved.focus.unwrap_or(true);
        let fullscreen_on_activate = resolved.fullscreen.unwrap_or(false);

        let win_id = self.windows.insert_with_key(|id| Window {
            id,
            meta,
            workspace: target_ws,
            lifecycle: WindowLifecycle::Pending,
            floating: is_floating,
            floating_rect: Rect::new(0, 0, 1, 1),
            last_floating_rect: None,
            requested_size: resolved.size,
            focus_on_activate,
            fullscreen_on_activate,
        });

        let float_rect = resolved
            .floating_rect
            .map(Rect::clamp_min_one)
            .unwrap_or_else(|| self.default_floating_rect_for_workspace(target_ws, win_id));
        if let Some(win) = self.windows.get_mut(win_id) {
            win.floating_rect = float_rect;
        }

        if is_floating {
            if let Some(ws) = self.workspaces.get_mut(target_ws) {
                ws.floating.push(win_id);
                if ws.focused_target.is_none() {
                    ws.focused_target = Some(FocusTarget::Floating(win_id));
                }
            }
        } else {
            let new_nid =
                self.insert_window_into_tree(target_ws, win_id, resolved.target_receptacle);
            if let Some(ws) = self.workspaces.get_mut(target_ws)
                && ws.focused_target.is_none()
            {
                ws.focused_target = Some(FocusTarget::TiledNode(new_nid));
            }
        }

        let mut effects = Vec::new();
        self.emit_workspace_configures(target_ws, &mut effects);
        if let Some(mid) = self.monitor_for_workspace(target_ws) {
            effects.push(Effect::RequestRedraw { monitor_id: mid });
        }
        self.assert_invariants();
        (win_id, effects)
    }

    /// Apply a shell lifecycle [`CoreEvent`] and return emitted [`Effect`]s.
    pub fn apply_event(&mut self, event: CoreEvent) -> Vec<Effect> {
        let mut effects = Vec::new();
        match event {
            CoreEvent::MonitorAdded {
                output_name,
                geometry,
                workarea,
            } => {
                let (_, eff) = self.on_monitor_added(output_name, geometry, workarea);
                return eff;
            }
            CoreEvent::MonitorRemoved { monitor_id } => {
                let prev_mon = self.focused_monitor;
                if self.remove_monitor(monitor_id).is_some() {
                    if prev_mon != self.focused_monitor {
                        if let Some(prev) = prev_mon
                            && let Some(prev_ws) =
                                self.monitors.get(prev).map(|m| m.active_workspace)
                        {
                            self.emit_workspace_configures(prev_ws, &mut effects);
                            effects.push(Effect::RequestRedraw { monitor_id: prev });
                        }
                        if let Some(new_mon) = self.focused_monitor
                            && let Some(new_ws) =
                                self.monitors.get(new_mon).map(|m| m.active_workspace)
                        {
                            self.emit_workspace_configures(new_ws, &mut effects);
                            effects.push(Effect::RequestRedraw {
                                monitor_id: new_mon,
                            });
                        }
                    }
                    effects.push(Effect::ReevaluateFocus);
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::MonitorChanged {
                        monitor_id,
                    }));
                    effects.push(self.focus_changed_event());
                }
            }
            CoreEvent::MonitorGeometryChanged {
                monitor_id,
                geometry,
                workarea,
            } => {
                if self.update_monitor_geometry(monitor_id, geometry, workarea) {
                    let ws_id = self.monitors[monitor_id].active_workspace;
                    self.emit_workspace_configures(ws_id, &mut effects);
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::MonitorChanged {
                        monitor_id,
                    }));
                    effects.push(Effect::RequestRedraw { monitor_id });
                }
            }
            CoreEvent::WindowPending { meta } => {
                let (_, eff) = self.on_window_pending(meta);
                return eff;
            }
            CoreEvent::WindowActivated { window_id } => {
                let Some(win) = self.windows.get_mut(window_id) else {
                    return effects;
                };
                if win.lifecycle == WindowLifecycle::Active {
                    return effects;
                }
                win.lifecycle = WindowLifecycle::Active;
                let (ws_id, focus_on_activate, fullscreen_on_activate) = (
                    win.workspace,
                    win.focus_on_activate,
                    win.fullscreen_on_activate,
                );

                if focus_on_activate {
                    self.focus_window_in_workspace(ws_id, window_id);
                } else {
                    // Still track in focus_history (at back/oldest if not stealing focus, or just push if empty).
                    if let Some(ws) = self.workspaces.get_mut(ws_id)
                        && !ws.focus_history.contains(&window_id)
                    {
                        ws.focus_history.insert(0, window_id);
                    }
                }
                if fullscreen_on_activate && let Some(ws) = self.workspaces.get_mut(ws_id) {
                    ws.fullscreen = Some(window_id);
                }

                self.emit_workspace_configures(ws_id, &mut effects);
                effects.push(Effect::ReevaluateFocus);
                effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
                    window_id,
                }));
                effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
                    workspace_id: ws_id,
                }));
                effects.push(self.focus_changed_event());
                if let Some(mid) = self.monitor_for_workspace(ws_id) {
                    effects.push(Effect::RequestRedraw { monitor_id: mid });
                }
            }
            CoreEvent::WindowUnmapped { window_id } => {
                let Some(win) = self.windows.remove(window_id) else {
                    return effects;
                };
                let ws_id = win.workspace;
                if win.floating {
                    self.detach_floating_window(ws_id, window_id);
                } else if let Some(nid) = self.window_node(window_id) {
                    self.remove_tiled_leaf(ws_id, nid);
                }
                self.window_nodes.remove(window_id);
                self.gc_workspace_if_eligible(ws_id);
                if self.workspaces.contains_key(ws_id) {
                    self.emit_workspace_configures(ws_id, &mut effects);
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
                        workspace_id: ws_id,
                    }));
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
                effects.push(Effect::ReevaluateFocus);
                effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
                    window_id,
                }));
                effects.push(self.focus_changed_event());
            }
            CoreEvent::WindowMetaUpdated { window_id, meta } => {
                if let Some(win) = self.windows.get_mut(window_id) {
                    win.meta = meta;
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
                        window_id,
                    }));
                }
            }
            CoreEvent::PointerFocusWindow { window_id } => {
                let Some(ws_id) = self.windows.get(window_id).map(|w| w.workspace) else {
                    return effects;
                };
                let prev_mon = self.focused_monitor;
                if let Some(mid) = self.monitor_for_workspace(ws_id) {
                    self.focused_monitor = Some(mid);
                }
                let monitor_changed = prev_mon != self.focused_monitor;
                let window_focused = self.focus_window_in_workspace(ws_id, window_id);
                if monitor_changed || window_focused {
                    if monitor_changed
                        && let Some(prev) = prev_mon
                        && let Some(prev_ws) = self.monitors.get(prev).map(|m| m.active_workspace)
                        && prev_ws != ws_id
                    {
                        self.emit_workspace_configures(prev_ws, &mut effects);
                        effects.push(Effect::RequestRedraw { monitor_id: prev });
                    }
                    self.emit_workspace_configures(ws_id, &mut effects);
                    effects.push(Effect::ReevaluateFocus);
                    effects.push(self.focus_changed_event());
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreEvent::ConfigUpdated {
                config,
                static_rules,
            } => {
                self.config = config;
                self.static_rules = static_rules;
                let viewed: Vec<(MonitorId, WorkspaceId)> = self
                    .monitors
                    .iter()
                    .map(|(mid, m)| (mid, m.active_workspace))
                    .collect();
                for (mid, ws_id) in viewed {
                    self.emit_workspace_configures(ws_id, &mut effects);
                    effects.push(Effect::RequestRedraw { monitor_id: mid });
                }
            }
            CoreEvent::WorkspacePreferredOutputUpdated {
                name,
                preferred_output,
            } => {
                if let Some(ws_id) = self.workspace_by_name(&name) {
                    if let Some(ws) = self.workspaces.get_mut(ws_id) {
                        ws.preferred_output = preferred_output;
                        ws.persistent = true;
                    }
                } else {
                    self.create_workspace(name, true, preferred_output);
                }
            }
        }
        effects
    }

    /// Apply a user/IPC [`CoreAction`] and return emitted [`Effect`]s.
    pub fn apply_action(&mut self, action: CoreAction) -> Result<Vec<Effect>, CoreError> {
        let mut effects = Vec::new();
        match action {
            CoreAction::Focus { direction } => {
                let ws_id = self.active_or_fallback_workspace();
                if self.navigate_focus(ws_id, direction) {
                    self.emit_workspace_configures(ws_id, &mut effects);
                    effects.push(Effect::ReevaluateFocus);
                    effects.push(self.focus_changed_event());
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::SelectExtend { direction } => {
                let ws_id = self.active_or_fallback_workspace();
                if self.select_extend(ws_id, direction) {
                    self.emit_workspace_configures(ws_id, &mut effects);
                    effects.push(Effect::ReevaluateFocus);
                    effects.push(self.focus_changed_event());
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::SelectShrink => {
                let ws_id = self.active_or_fallback_workspace();
                if self.select_shrink(ws_id) {
                    self.emit_workspace_configures(ws_id, &mut effects);
                    effects.push(Effect::ReevaluateFocus);
                    effects.push(self.focus_changed_event());
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::Preselect {
                direction,
                ratio,
                target,
            } => {
                if let Some((ws_id, ft)) = self.resolve_target(target)?
                    && let Some(pt) = focus_target_to_preselect_target(ft)
                    && self.set_preselect(ws_id, pt, direction, ratio)
                    && let Some(mid) = self.monitor_for_workspace(ws_id)
                {
                    effects.push(Effect::RequestRedraw { monitor_id: mid });
                }
            }
            CoreAction::PreselectCancel => {
                let ws_id = self.active_or_fallback_workspace();
                if self.cancel_preselect(ws_id)
                    && let Some(mid) = self.monitor_for_workspace(ws_id)
                {
                    effects.push(Effect::RequestRedraw { monitor_id: mid });
                }
            }
            CoreAction::InsertReceptacle => {
                let ws_id = self.active_or_fallback_workspace();
                self.insert_receptacle_in_workspace(ws_id);
                self.emit_workspace_configures(ws_id, &mut effects);
                effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
                    workspace_id: ws_id,
                }));
                if let Some(mid) = self.monitor_for_workspace(ws_id) {
                    effects.push(Effect::RequestRedraw { monitor_id: mid });
                }
            }
            CoreAction::KillReceptacles => {
                let ws_id = self.active_or_fallback_workspace();
                if self.kill_receptacles_in_workspace(ws_id) > 0 {
                    self.emit_workspace_configures(ws_id, &mut effects);
                    effects.push(Effect::ReevaluateFocus);
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
                        workspace_id: ws_id,
                    }));
                    effects.push(self.focus_changed_event());
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::Swap { target, source } => {
                if let Some((ws_id, FocusTarget::TiledNode(nid))) = self.resolve_target(source)?
                    && self.swap_with_target(ws_id, nid, target)?
                {
                    self.emit_workspace_configures(ws_id, &mut effects);
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::Move { direction, target } => {
                if let Some((ws_id, FocusTarget::TiledNode(nid))) = self.resolve_target(target)?
                    && self.move_leaf_in_direction(ws_id, nid, direction)
                {
                    self.emit_workspace_configures(ws_id, &mut effects);
                    effects.push(Effect::ReevaluateFocus);
                    effects.push(self.focus_changed_event());
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::Rotate { angle, target } => {
                if let Some((ws_id, ft)) = self.resolve_target(target)?
                    && let Some(pt) = focus_target_to_preselect_target(ft)
                    && self.rotate_subtree(ws_id, pt, angle)
                {
                    self.emit_workspace_configures(ws_id, &mut effects);
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::Flip { axis, target } => {
                if let Some((ws_id, ft)) = self.resolve_target(target)?
                    && let Some(pt) = focus_target_to_preselect_target(ft)
                    && self.flip_subtree(ws_id, pt, axis)
                {
                    self.emit_workspace_configures(ws_id, &mut effects);
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::Balance { target } => {
                if let Some((ws_id, ft)) = self.resolve_target(target)?
                    && let Some(pt) = focus_target_to_preselect_target(ft)
                    && self.balance_subtree(pt)
                {
                    self.emit_workspace_configures(ws_id, &mut effects);
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::Equalize { target } => {
                if let Some((ws_id, ft)) = self.resolve_target(target)?
                    && let Some(pt) = focus_target_to_preselect_target(ft)
                    && self.equalize_subtree(pt)
                {
                    self.emit_workspace_configures(ws_id, &mut effects);
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::Resize {
                direction,
                delta_px,
                target,
            } => {
                if let Some((ws_id, ft)) = self.resolve_target(target)? {
                    let changed = match ft {
                        FocusTarget::TiledNode(nid) => self.resize_tiled_edge(
                            ws_id,
                            PreselectTarget::Node(nid),
                            direction,
                            delta_px,
                        ),
                        FocusTarget::TiledSlice { parent, start, end } => self.resize_tiled_edge(
                            ws_id,
                            PreselectTarget::Slice { parent, start, end },
                            direction,
                            delta_px,
                        ),
                        FocusTarget::Floating(wid) => {
                            self.resize_floating_edge(wid, direction, delta_px)
                        }
                    };
                    if changed {
                        self.emit_workspace_configures(ws_id, &mut effects);
                        if let Some(mid) = self.monitor_for_workspace(ws_id) {
                            effects.push(Effect::RequestRedraw { monitor_id: mid });
                        }
                    }
                }
            }
            CoreAction::SetSplitDivider {
                split_id,
                divider_index,
                ratio,
            } => {
                let ws_id = self.set_split_divider(split_id, divider_index, ratio)?;
                self.emit_workspace_configures(ws_id, &mut effects);
                if let Some(mid) = self.monitor_for_workspace(ws_id) {
                    effects.push(Effect::RequestRedraw { monitor_id: mid });
                }
            }
            CoreAction::RepositionNode {
                source,
                target,
                placement,
            } => {
                let (ws_src, ws_dst) = self.reposition_node(source, target, placement)?;
                if self.workspaces.contains_key(ws_src) {
                    self.emit_workspace_configures(ws_src, &mut effects);
                    if let Some(mid) = self.monitor_for_workspace(ws_src) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
                if ws_dst != ws_src && self.workspaces.contains_key(ws_dst) {
                    self.emit_workspace_configures(ws_dst, &mut effects);
                    if let Some(mid) = self.monitor_for_workspace(ws_dst) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
                effects.push(Effect::ReevaluateFocus);
                effects.push(self.focus_changed_event());
            }
            CoreAction::MoveFloating { window_id, dx, dy } => {
                let ws_id = self
                    .windows
                    .get(window_id)
                    .map(|w| w.workspace)
                    .ok_or(CoreError::UnknownWindow(window_id))?;
                if self.move_floating_window(window_id, dx, dy)
                    && let Some(mid) = self.monitor_for_workspace(ws_id)
                {
                    effects.push(Effect::RequestRedraw { monitor_id: mid });
                }
            }
            CoreAction::SetFloatingRect { window_id, rect } => {
                let ws_id = self
                    .windows
                    .get(window_id)
                    .map(|w| w.workspace)
                    .ok_or(CoreError::UnknownWindow(window_id))?;
                if self.set_floating_rect(window_id, rect) {
                    self.emit_workspace_configures(ws_id, &mut effects);
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::Close { target } => {
                if let Some((ws_id, ft)) = self.resolve_target(target)? {
                    match ft {
                        FocusTarget::Floating(wid) => {
                            effects.push(Effect::CloseWindow { id: wid });
                        }
                        FocusTarget::TiledNode(nid) => {
                            if let Some(node) = self.nodes.get(nid) {
                                match node.kind {
                                    NodeKind::Leaf(LeafContent::Window(wid)) => {
                                        effects.push(Effect::CloseWindow { id: wid });
                                    }
                                    NodeKind::Leaf(LeafContent::Receptacle) => {
                                        self.remove_tiled_leaf(ws_id, nid);
                                        self.emit_workspace_configures(ws_id, &mut effects);
                                        effects.push(Effect::ReevaluateFocus);
                                        effects.push(self.focus_changed_event());
                                        if let Some(mid) = self.monitor_for_workspace(ws_id) {
                                            effects.push(Effect::RequestRedraw { monitor_id: mid });
                                        }
                                    }
                                    // Internal Split: explicit no-op to prevent accidental subtree loss.
                                    NodeKind::Split { .. } => {}
                                }
                            }
                        }
                        // TiledSlice: explicit no-op to prevent accidental subtree loss.
                        FocusTarget::TiledSlice { .. } => {}
                    }
                }
            }
            CoreAction::ToggleFloating { target } => {
                if let Some((ws_id, wid)) = self.resolve_concrete_window(target)?
                    && self.toggle_window_floating(wid)
                {
                    self.emit_workspace_configures(ws_id, &mut effects);
                    effects.push(Effect::ReevaluateFocus);
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
                        window_id: wid,
                    }));
                    effects.push(self.focus_changed_event());
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::ToggleFullscreen { target } => {
                if let Some((ws_id, wid)) = self.resolve_concrete_window(target)?
                    && self.toggle_window_fullscreen(wid)
                {
                    self.emit_workspace_configures(ws_id, &mut effects);
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
                        window_id: wid,
                    }));
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::FocusWorkspace { name } => {
                if let Some((ws_id, changed)) = self.focus_workspace_by_name(&name)
                    && changed
                {
                    // Reconfigure all viewed workspaces involved (in case of monitor swap).
                    let viewed: Vec<(MonitorId, WorkspaceId)> = self
                        .monitors
                        .iter()
                        .map(|(mid, m)| (mid, m.active_workspace))
                        .collect();
                    for (mid, viewed_ws) in viewed {
                        self.emit_workspace_configures(viewed_ws, &mut effects);
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                    effects.push(Effect::ReevaluateFocus);
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
                        workspace_id: ws_id,
                    }));
                    effects.push(self.focus_changed_event());
                }
            }
            CoreAction::MoveToWorkspace { name, target } => {
                if let Some((_, wid)) = self.resolve_concrete_window(target)?
                    && let Some((src_ws, dst_ws)) = self.move_window_to_workspace(wid, &name)
                {
                    if self.workspaces.contains_key(src_ws) {
                        self.emit_workspace_configures(src_ws, &mut effects);
                        effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
                            workspace_id: src_ws,
                        }));
                        if let Some(mid) = self.monitor_for_workspace(src_ws) {
                            effects.push(Effect::RequestRedraw { monitor_id: mid });
                        }
                    }
                    self.emit_workspace_configures(dst_ws, &mut effects);
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
                        workspace_id: dst_ws,
                    }));
                    if let Some(mid) = self.monitor_for_workspace(dst_ws) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                    effects.push(Effect::ReevaluateFocus);
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
                        window_id: wid,
                    }));
                    effects.push(self.focus_changed_event());
                }
            }
            CoreAction::SetLayout { selection } => {
                let ws_id = self.active_or_fallback_workspace();
                if self.set_workspace_layout(ws_id, selection) {
                    self.emit_workspace_configures(ws_id, &mut effects);
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
                        workspace_id: ws_id,
                    }));
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::FocusMonitor { target } => {
                let prev_mon = self.focused_monitor;
                if self.focus_monitor(&target) {
                    effects.push(Effect::ReevaluateFocus);
                    effects.push(self.focus_changed_event());
                    if prev_mon != self.focused_monitor {
                        if let Some(prev) = prev_mon
                            && let Some(prev_ws) =
                                self.monitors.get(prev).map(|m| m.active_workspace)
                        {
                            self.emit_workspace_configures(prev_ws, &mut effects);
                            effects.push(Effect::RequestRedraw { monitor_id: prev });
                        }
                        if let Some(mid) = self.focused_monitor {
                            let ws_id = self.monitors[mid].active_workspace;
                            self.emit_workspace_configures(ws_id, &mut effects);
                            effects.push(Effect::RequestRedraw { monitor_id: mid });
                        }
                    }
                }
            }
            CoreAction::AddOneShotRule { mut rule } => {
                rule.matcher.validate().map_err(CoreError::InvalidRule)?;
                if let Some(ref ws) = rule.action.workspace
                    && ws.trim().is_empty()
                {
                    return Err(CoreError::InvalidRule(
                        "rule workspace name cannot be empty".to_string(),
                    ));
                }
                rule.one_shot = true;
                self.one_shot_rules.push(rule);
            }
            CoreAction::ClearOneShotRules => {
                self.one_shot_rules.clear();
            }
            CoreAction::ToggleMark => {
                let prev_ws = self.mark.map(|m| m.workspace_id);
                let ws_id = self.active_or_fallback_workspace();
                if self.toggle_mark(ws_id) {
                    if let Some(pws) = prev_ws
                        && pws != ws_id
                        && let Some(mid) = self.monitor_for_workspace(pws)
                    {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::ClearMark => {
                let prev_ws = self.mark.map(|m| m.workspace_id);
                if self.clear_mark()
                    && let Some(pws) = prev_ws
                    && let Some(mid) = self.monitor_for_workspace(pws)
                {
                    effects.push(Effect::RequestRedraw { monitor_id: mid });
                }
            }
            CoreAction::SwapWithMark => {
                let ws_id = self.active_or_fallback_workspace();
                if let Some((ws_a, ws_b)) = self.swap_with_mark(ws_id) {
                    if self.workspaces.contains_key(ws_a) {
                        self.emit_workspace_configures(ws_a, &mut effects);
                        if let Some(mid) = self.monitor_for_workspace(ws_a) {
                            effects.push(Effect::RequestRedraw { monitor_id: mid });
                        }
                    }
                    if ws_b != ws_a && self.workspaces.contains_key(ws_b) {
                        self.emit_workspace_configures(ws_b, &mut effects);
                        if let Some(mid) = self.monitor_for_workspace(ws_b) {
                            effects.push(Effect::RequestRedraw { monitor_id: mid });
                        }
                    }
                    effects.push(Effect::ReevaluateFocus);
                    effects.push(self.focus_changed_event());
                }
            }
            CoreAction::MoveMarkToFocused => {
                let ws_id = self.active_or_fallback_workspace();
                if let Some((src_ws, dst_ws)) = self.move_mark_to_focused(ws_id) {
                    if self.workspaces.contains_key(src_ws) {
                        self.emit_workspace_configures(src_ws, &mut effects);
                        effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
                            workspace_id: src_ws,
                        }));
                        if let Some(mid) = self.monitor_for_workspace(src_ws) {
                            effects.push(Effect::RequestRedraw { monitor_id: mid });
                        }
                    }
                    if dst_ws != src_ws && self.workspaces.contains_key(dst_ws) {
                        self.emit_workspace_configures(dst_ws, &mut effects);
                        effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
                            workspace_id: dst_ws,
                        }));
                        if let Some(mid) = self.monitor_for_workspace(dst_ws) {
                            effects.push(Effect::RequestRedraw { monitor_id: mid });
                        }
                    }
                    effects.push(Effect::ReevaluateFocus);
                    effects.push(self.focus_changed_event());
                }
            }
            CoreAction::OpenReceptacle { direction } => {
                let ws_id = self.active_or_fallback_workspace();
                self.open_receptacle_in_workspace(ws_id, direction);
                self.emit_workspace_configures(ws_id, &mut effects);
                effects.push(Effect::ReevaluateFocus);
                effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
                    workspace_id: ws_id,
                }));
                effects.push(self.focus_changed_event());
                if let Some(mid) = self.monitor_for_workspace(ws_id) {
                    effects.push(Effect::RequestRedraw { monitor_id: mid });
                }
            }
            CoreAction::CollapseToLeaf => {
                let ws_id = self.active_or_fallback_workspace();
                if self.collapse_to_leaf(ws_id) {
                    self.emit_workspace_configures(ws_id, &mut effects);
                    effects.push(Effect::ReevaluateFocus);
                    effects.push(self.focus_changed_event());
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::FocusMru => {
                let ws_id = self.active_or_fallback_workspace();
                if self.focus_mru(ws_id) {
                    self.emit_workspace_configures(ws_id, &mut effects);
                    effects.push(Effect::ReevaluateFocus);
                    effects.push(self.focus_changed_event());
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::VisualStart => {
                let ws_id = self.active_or_fallback_workspace();
                if self.visual_start(ws_id)
                    && let Some(mid) = self.monitor_for_workspace(ws_id)
                {
                    effects.push(Effect::RequestRedraw { monitor_id: mid });
                }
            }
            CoreAction::VisualMove { direction } => {
                let ws_id = self.active_or_fallback_workspace();
                if self.visual_move(ws_id, direction) {
                    self.emit_workspace_configures(ws_id, &mut effects);
                    effects.push(Effect::ReevaluateFocus);
                    effects.push(self.focus_changed_event());
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::VisualExit => {
                let ws_id = self.active_or_fallback_workspace();
                if self.visual_exit(ws_id)
                    && let Some(mid) = self.monitor_for_workspace(ws_id)
                {
                    effects.push(Effect::RequestRedraw { monitor_id: mid });
                }
            }
            CoreAction::ResizeAutoEdge => {
                let ws_id = self.active_or_fallback_workspace();
                if self.resize_auto_edge(ws_id)
                    && let Some(mid) = self.monitor_for_workspace(ws_id)
                {
                    effects.push(Effect::RequestRedraw { monitor_id: mid });
                }
            }
            CoreAction::ResizeSelectEdge { direction } => {
                let ws_id = self.active_or_fallback_workspace();
                if self.resize_select_edge(ws_id, direction)
                    && let Some(mid) = self.monitor_for_workspace(ws_id)
                {
                    effects.push(Effect::RequestRedraw { monitor_id: mid });
                }
            }
            CoreAction::ResizePushEdge {
                direction,
                delta_px,
            } => {
                let ws_id = self.active_or_fallback_workspace();
                if self.resize_push_edge(ws_id, direction, delta_px) {
                    self.emit_workspace_configures(ws_id, &mut effects);
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::ResizeExit => {
                let ws_id = self.active_or_fallback_workspace();
                if self.resize_exit(ws_id)
                    && let Some(mid) = self.monitor_for_workspace(ws_id)
                {
                    effects.push(Effect::RequestRedraw { monitor_id: mid });
                }
            }
            CoreAction::SetFocusTarget { target } => {
                let ws_id = self.active_or_fallback_workspace();
                if self.set_focus_target(ws_id, target) {
                    let next_depth = match target {
                        FocusTarget::TiledNode(nid)
                            if self.nodes.get(nid).is_some_and(Node::is_split) =>
                        {
                            Some(self.node_depth(nid))
                        }
                        FocusTarget::TiledSlice { parent, .. } => Some(self.node_depth(parent) + 1),
                        _ => None,
                    };
                    if let Some(ws) = self.workspaces.get_mut(ws_id) {
                        ws.navigation_depth = next_depth;
                        ws.visual_anchor = None;
                    }
                    self.emit_workspace_configures(ws_id, &mut effects);
                    effects.push(Effect::ReevaluateFocus);
                    effects.push(self.focus_changed_event());
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
        }
        Ok(effects)
    }

    fn resolve_target(
        &self,
        selector: Option<NodeSelector>,
    ) -> Result<Option<(WorkspaceId, FocusTarget)>, CoreError> {
        match selector {
            None => {
                let ws_id = self.active_or_fallback_workspace();
                Ok(self
                    .workspaces
                    .get(ws_id)
                    .and_then(|ws| ws.focused_target)
                    .map(|ft| (ws_id, ft)))
            }
            Some(NodeSelector::Node(nid)) => {
                let ws_id = self
                    .workspace_for_node(nid)
                    .ok_or(CoreError::UnknownNode(nid))?;
                Ok(Some((ws_id, FocusTarget::TiledNode(nid))))
            }
            Some(NodeSelector::Window(wid)) => {
                let win = self.windows.get(wid).ok_or(CoreError::UnknownWindow(wid))?;
                let ws_id = win.workspace;
                if win.floating {
                    Ok(Some((ws_id, FocusTarget::Floating(wid))))
                } else {
                    let nid = self.window_node(wid).ok_or(CoreError::UnknownWindow(wid))?;
                    Ok(Some((ws_id, FocusTarget::TiledNode(nid))))
                }
            }
        }
    }

    /// Resolve a target only when it is a concrete window (`Leaf(Window)` or `Floating(Window)`).
    /// Receptacles, internal `Split` nodes, and `TiledSlice` selections return `Ok(None)` per the dispatch matrix.
    fn resolve_concrete_window(
        &self,
        selector: Option<NodeSelector>,
    ) -> Result<Option<(WorkspaceId, WindowId)>, CoreError> {
        let Some((ws_id, ft)) = self.resolve_target(selector)? else {
            return Ok(None);
        };
        match ft {
            FocusTarget::Floating(wid) => Ok(Some((ws_id, wid))),
            FocusTarget::TiledNode(nid) => match self.nodes.get(nid).map(|n| &n.kind) {
                Some(NodeKind::Leaf(LeafContent::Window(wid))) => Ok(Some((ws_id, *wid))),
                _ => Ok(None),
            },
            FocusTarget::TiledSlice { .. } => Ok(None),
        }
    }

    pub(crate) fn focus_changed_event(&self) -> Effect {
        let ws_id = self
            .focused_monitor
            .and_then(|mid| self.monitors.get(mid))
            .map(|m| m.active_workspace);
        Effect::EmitIpcEvent(CoreIpcEvent::FocusChanged {
            monitor_id: self.focused_monitor,
            workspace_id: ws_id,
            window_id: self.derived_focused_window(),
        })
    }

    pub(crate) fn emit_workspace_configures(&self, ws_id: WorkspaceId, effects: &mut Vec<Effect>) {
        let (geometry, workarea) = self
            .monitor_for_workspace(ws_id)
            .and_then(|mid| self.monitors.get(mid))
            .map_or(
                (Rect::new(0, 0, 1920, 1080), Rect::new(0, 0, 1920, 1080)),
                |m| (m.geometry, m.workarea),
            );
        let layout = compute_workspace_layout(self, ws_id, geometry, workarea);
        let active_wid = self.derived_focused_window();
        let fs_wid = layout.fullscreen.map(|(wid, _)| wid);
        let is_monocle = self
            .workspaces
            .get(ws_id)
            .is_some_and(|ws| ws.layout == LayoutMode::Monocle);

        for leaf in &layout.leaves {
            if let LeafContent::Window(wid) = leaf.content {
                let fullscreen = fs_wid == Some(wid);
                let rect = if fullscreen {
                    layout.fullscreen.map_or(geometry, |(_, r)| r)
                } else if is_monocle {
                    layout
                        .monocle_window
                        .filter(|&(mwid, _)| mwid == wid)
                        .map_or(leaf.content_rect, |(_, r)| r)
                } else {
                    leaf.content_rect
                };
                effects.push(Effect::ConfigureWindow {
                    id: wid,
                    rect: rect.clamp_min_one(),
                    tiled: !fullscreen,
                    fullscreen,
                    activated: active_wid == Some(wid),
                });
            }
        }

        for fl in &layout.floating {
            let fullscreen = fs_wid == Some(fl.window_id);
            let rect = if fullscreen {
                layout.fullscreen.map_or(geometry, |(_, r)| r)
            } else {
                fl.content_rect
            };
            effects.push(Effect::ConfigureWindow {
                id: fl.window_id,
                rect: rect.clamp_min_one(),
                tiled: false,
                fullscreen,
                activated: active_wid == Some(fl.window_id),
            });
        }
    }

    /// Verify all 7 core invariants from `docs/bsp-model.md#6-core-invariants-property-tested`.
    pub fn check_invariants(&self) -> Result<(), String> {
        // Invariant 7: Monitor focus.
        match self.focused_monitor {
            Some(mid) => {
                if !self.monitors.contains_key(mid) {
                    return Err(format!(
                        "Invariant 7 violated: focused_monitor {mid:?} not in monitors"
                    ));
                }
            }
            None => {
                if !self.monitors.is_empty() {
                    return Err(
                        "Invariant 7 violated: focused_monitor is None with non-empty monitors"
                            .to_string(),
                    );
                }
            }
        }

        // Invariant 5: Viewport bijection, workspace_order bijection, and last_workspace_by_output validity.
        let mut viewed_workspaces = HashSet::new();
        for (mid, mon) in &self.monitors {
            if !self.workspaces.contains_key(mon.active_workspace) {
                return Err(format!(
                    "Invariant 5 violated: monitor {mid:?} references unknown workspace {:?}",
                    mon.active_workspace
                ));
            }
            if !viewed_workspaces.insert(mon.active_workspace) {
                return Err(format!(
                    "Invariant 5 violated: workspace {:?} displayed on multiple monitors",
                    mon.active_workspace
                ));
            }
        }

        let mut order_set = HashSet::with_capacity(self.workspace_order.len());
        for &ws_id in &self.workspace_order {
            if !self.workspaces.contains_key(ws_id) {
                return Err(format!(
                    "Invariant 5 violated: workspace_order contains unknown workspace {ws_id:?}"
                ));
            }
            if !order_set.insert(ws_id) {
                return Err(format!(
                    "Invariant 5 violated: duplicate workspace {ws_id:?} in workspace_order"
                ));
            }
        }
        if order_set.len() != self.workspaces.len() {
            return Err(format!(
                "Invariant 5 violated: workspace_order len ({}) != workspaces len ({})",
                order_set.len(),
                self.workspaces.len()
            ));
        }

        for (output_name, &ws_id) in &self.last_workspace_by_output {
            if !self.workspaces.contains_key(ws_id) {
                return Err(format!(
                    "Invariant 5 violated: last_workspace_by_output[{output_name:?}] references unknown workspace {ws_id:?}"
                ));
            }
        }

        // Invariant 1 & 2: Canonical N-ary tree validity and window exclusivity.
        let mut visited_nodes = HashSet::new();
        let mut window_locations: HashMap<WindowId, (WorkspaceId, bool)> = HashMap::new();
        let mut tiled_window_nodes: HashMap<WindowId, NodeId> = HashMap::new();

        for (ws_id, ws) in &self.workspaces {
            if let Some(root) = ws.root {
                let mut stack: Vec<(NodeId, Option<NodeId>, Option<SplitAxis>)> =
                    vec![(root, None, None)];
                while let Some((nid, expected_parent, parent_axis)) = stack.pop() {
                    if !visited_nodes.insert(nid) {
                        return Err(format!(
                            "Invariant 1 violated: cycle or shared node {nid:?} in workspace {ws_id:?}"
                        ));
                    }
                    let node = self.nodes.get(nid).ok_or_else(|| {
                        format!(
                            "Invariant 1 violated: dangling node {nid:?} in workspace {ws_id:?}"
                        )
                    })?;
                    if node.parent != expected_parent {
                        return Err(format!(
                            "Invariant 1 violated: node {nid:?} parent {:?} != expected {expected_parent:?}",
                            node.parent
                        ));
                    }
                    match &node.kind {
                        NodeKind::Split { axis, children } => {
                            if children.len() < 2 {
                                return Err(format!(
                                    "Invariant 1 violated: split {nid:?} has {} children (must be >= 2)",
                                    children.len()
                                ));
                            }
                            if parent_axis == Some(*axis) {
                                return Err(format!(
                                    "Invariant 1 violated: split {nid:?} has same axis {axis:?} as parent {expected_parent:?}"
                                ));
                            }
                            for ch in children {
                                if !ch.weight.is_finite() || ch.weight <= 0.0 {
                                    return Err(format!(
                                        "Invariant 1 violated: split {nid:?} child {:?} has invalid weight {}",
                                        ch.node, ch.weight
                                    ));
                                }
                                stack.push((ch.node, Some(nid), Some(*axis)));
                            }
                        }
                        NodeKind::Leaf(LeafContent::Window(wid)) => {
                            if !self.windows.contains_key(*wid) {
                                return Err(format!(
                                    "Invariant 2 violated: leaf {nid:?} references unknown window {wid:?}"
                                ));
                            }
                            if window_locations.insert(*wid, (ws_id, false)).is_some() {
                                return Err(format!(
                                    "Invariant 2 violated: window {wid:?} appears more than once"
                                ));
                            }
                            tiled_window_nodes.insert(*wid, nid);
                        }
                        NodeKind::Leaf(LeafContent::Receptacle) => {}
                    }
                }
            }

            // Floating windows in workspace.
            for &wid in &ws.floating {
                if !self.windows.contains_key(wid) {
                    return Err(format!(
                        "Invariant 2 violated: floating list on {ws_id:?} references unknown window {wid:?}"
                    ));
                }
                if window_locations.insert(wid, (ws_id, true)).is_some() {
                    return Err(format!(
                        "Invariant 2 violated: window {wid:?} appears more than once"
                    ));
                }
            }

            // Invariant 5: Referential workspace integrity.
            let non_empty = ws.root.is_some() || !ws.floating.is_empty();
            match ws.focused_target {
                None if non_empty => {
                    return Err(format!(
                        "Invariant 5 violated: workspace {ws_id:?} is non-empty but focused_target is None"
                    ));
                }
                Some(_) if !non_empty => {
                    return Err(format!(
                        "Invariant 5 violated: workspace {ws_id:?} is empty but focused_target is Some"
                    ));
                }
                Some(FocusTarget::TiledNode(nid)) => {
                    let root = ws.root.ok_or_else(|| {
                        format!("Invariant 5 violated: TiledNode focused on {ws_id:?} with no root")
                    })?;
                    if !is_ancestor(&self.nodes, root, nid) {
                        return Err(format!(
                            "Invariant 5 violated: focused TiledNode {nid:?} not reachable from root {root:?}"
                        ));
                    }
                }
                Some(FocusTarget::TiledSlice { parent, start, end }) => {
                    let root = ws.root.ok_or_else(|| {
                        format!(
                            "Invariant 5 violated: TiledSlice focused on {ws_id:?} with no root"
                        )
                    })?;
                    if !is_ancestor(&self.nodes, root, parent)
                        || !is_valid_canonical_slice(&self.nodes, parent, start, end)
                    {
                        return Err(format!(
                            "Invariant 5 violated: focused TiledSlice ({parent:?}, {start}..{end}) invalid on {ws_id:?}"
                        ));
                    }
                }
                Some(FocusTarget::Floating(wid)) if !ws.floating.contains(&wid) => {
                    return Err(format!(
                        "Invariant 5 violated: focused Floating({wid:?}) not in ws.floating"
                    ));
                }
                Some(FocusTarget::Floating(_)) | None => {}
            }

            if let Some((presel_target, presel)) = ws.preselect {
                let root = ws.root.ok_or_else(|| {
                    format!("Invariant 5 violated: preselect set on {ws_id:?} with no root")
                })?;
                match presel_target {
                    PreselectTarget::Node(presel_nid) => {
                        if !is_ancestor(&self.nodes, root, presel_nid) {
                            return Err(format!(
                                "Invariant 5 violated: preselect node {presel_nid:?} not reachable from root {root:?}"
                            ));
                        }
                    }
                    PreselectTarget::Slice { parent, start, end } => {
                        if !is_ancestor(&self.nodes, root, parent)
                            || !is_valid_canonical_slice(&self.nodes, parent, start, end)
                        {
                            return Err(format!(
                                "Invariant 5 violated: preselect slice ({parent:?}, {start}..{end}) invalid on {ws_id:?}"
                            ));
                        }
                    }
                }
                if let Some(r) = presel.ratio
                    && (!r.is_finite() || !(MIN_RATIO..=MAX_RATIO).contains(&r))
                {
                    return Err(format!(
                        "Invariant 5 violated: preselect ratio {r} out of bounds"
                    ));
                }
            }

            if let Some(va) = ws.visual_anchor {
                let root = ws.root.ok_or_else(|| {
                    format!("Invariant 5 violated: visual_anchor set on {ws_id:?} with no root")
                })?;
                if !is_ancestor(&self.nodes, root, va.parent) {
                    return Err(format!(
                        "Invariant 5 violated: visual_anchor parent {:?} not reachable from root {root:?}",
                        va.parent
                    ));
                }
                match self.nodes.get(va.parent) {
                    Some(Node {
                        kind: NodeKind::Split { children, .. },
                        ..
                    }) if va.anchor_index < children.len() && va.head_index < children.len() => {}
                    _ => {
                        return Err(format!(
                            "Invariant 5 violated: visual_anchor {va:?} out of bounds on {ws_id:?}"
                        ));
                    }
                }
            }

            if let Some(fs_wid) = ws.fullscreen {
                match window_locations.get(&fs_wid) {
                    Some(&(w_ws, _)) if w_ws == ws_id => {}
                    _ => {
                        return Err(format!(
                            "Invariant 6 violated: fullscreen window {fs_wid:?} does not belong to {ws_id:?}"
                        ));
                    }
                }
            }

            let mut seen_hist = HashSet::new();
            for &wid in &ws.focus_history {
                if !seen_hist.insert(wid) {
                    return Err(format!(
                        "Invariant 6 violated: duplicate window {wid:?} in focus_history of {ws_id:?}"
                    ));
                }
                match window_locations.get(&wid) {
                    Some(&(w_ws, _)) if w_ws == ws_id => {}
                    _ => {
                        return Err(format!(
                            "Invariant 6 violated: focus_history window {wid:?} does not belong to {ws_id:?}"
                        ));
                    }
                }
                if !self.windows.get(wid).is_some_and(Window::is_active) {
                    return Err(format!(
                        "Invariant 6 violated: focus_history window {wid:?} on {ws_id:?} is not Active"
                    ));
                }
            }
        }

        // Check persistent mark referential integrity.
        if let Some(mark) = self.mark {
            if !self.workspaces.contains_key(mark.workspace_id) {
                return Err(format!(
                    "Invariant 5 violated: mark references unknown workspace {:?}",
                    mark.workspace_id
                ));
            }
            if !self.target_belongs_to_workspace(mark.workspace_id, mark.target) {
                return Err(format!(
                    "Invariant 5 violated: mark target {:?} invalid on workspace {:?}",
                    mark.target, mark.workspace_id
                ));
            }
        }

        // Check no orphan nodes remain in self.nodes.
        if visited_nodes.len() != self.nodes.len() {
            return Err(format!(
                "Invariant 1 violated: {} orphan node(s) in arena ({} reachable vs {} total)",
                self.nodes.len() - visited_nodes.len(),
                visited_nodes.len(),
                self.nodes.len()
            ));
        }

        // Check every window in self.windows appears in window_locations with matching metadata.
        if window_locations.len() != self.windows.len() {
            return Err(format!(
                "Invariant 2 violated: {} unplaced window(s) in windows map",
                self.windows.len() - window_locations.len()
            ));
        }
        for (wid, win) in &self.windows {
            let &(loc_ws, loc_float) = window_locations
                .get(&wid)
                .ok_or_else(|| format!("Invariant 2 violated: window {wid:?} unplaced"))?;
            if win.workspace != loc_ws || win.floating != loc_float {
                return Err(format!(
                    "Invariant 2 violated: window {wid:?} metadata (ws={:?}, floating={}) disagrees with placement (ws={loc_ws:?}, floating={loc_float})",
                    win.workspace, win.floating
                ));
            }
        }

        // Check O(1) window_nodes reverse index matches every tiled window leaf.
        if self.window_nodes.len() != tiled_window_nodes.len() {
            return Err(format!(
                "Invariant 2 violated: window_nodes len ({}) != tiled window leaves ({})",
                self.window_nodes.len(),
                tiled_window_nodes.len()
            ));
        }
        for (wid, expected_nid) in tiled_window_nodes {
            if self.window_nodes.get(wid).copied() != Some(expected_nid) {
                return Err(format!(
                    "Invariant 2 violated: window_nodes[{wid:?}] = {:?} != expected {expected_nid:?}",
                    self.window_nodes.get(wid).copied()
                ));
            }
        }

        // Invariant 4: Exact partition on every monitored workspace.
        for (mid, mon) in &self.monitors {
            let Some(layout) = compute_layout(self, mid) else {
                continue;
            };
            let workarea = mon.workarea.clamp_min_one();
            if !layout.leaves.is_empty() {
                let mut total_area: i64 = 0;
                for (i, leaf) in layout.leaves.iter().enumerate() {
                    if leaf.content_rect.width < 1 || leaf.content_rect.height < 1 {
                        return Err(format!(
                            "Invariant 4 violated: leaf {:?} has non-positive content_rect {:?}",
                            leaf.node_id, leaf.content_rect
                        ));
                    }
                    // Every raw_rect must be inside workarea.
                    if leaf.raw_rect.x < workarea.x
                        || leaf.raw_rect.y < workarea.y
                        || leaf.raw_rect.right() > workarea.right()
                        || leaf.raw_rect.bottom() > workarea.bottom()
                    {
                        return Err(format!(
                            "Invariant 4 violated: leaf {:?} raw_rect {:?} outside workarea {workarea:?}",
                            leaf.node_id, leaf.raw_rect
                        ));
                    }
                    // Zero pairwise overlap.
                    for other in &layout.leaves[i + 1..] {
                        if leaf.raw_rect.intersects(other.raw_rect) {
                            return Err(format!(
                                "Invariant 4 violated: overlapping raw rects {:?} and {:?}",
                                leaf.raw_rect, other.raw_rect
                            ));
                        }
                    }
                    total_area += leaf.raw_rect.area();
                }
                if total_area != workarea.area() {
                    return Err(format!(
                        "Invariant 4 violated: sum of leaf raw areas ({total_area}) != workarea area ({})",
                        workarea.area()
                    ));
                }
            }
            for fl in &layout.floating {
                if fl.content_rect.width < 1 || fl.content_rect.height < 1 {
                    return Err(format!(
                        "Invariant 4 violated: floating window {:?} has non-positive content_rect {:?}",
                        fl.window_id, fl.content_rect
                    ));
                }
            }
        }

        Ok(())
    }
}

const fn focus_target_to_preselect_target(ft: FocusTarget) -> Option<PreselectTarget> {
    match ft {
        FocusTarget::TiledNode(nid) => Some(PreselectTarget::Node(nid)),
        FocusTarget::TiledSlice { parent, start, end } => {
            Some(PreselectTarget::Slice { parent, start, end })
        }
        FocusTarget::Floating(_) => None,
    }
}
