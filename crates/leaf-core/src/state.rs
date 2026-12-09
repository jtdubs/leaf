//! Top-level deterministic `State` machine, command/event dispatch, and effect generation.

use std::collections::HashMap;

use slotmap::{SecondaryMap, SlotMap};

use crate::action::{CoreAction, CoreError, CoreEvent, CoreMessage, NodeSelector};
use crate::effect::{CoreIpcEvent, Effect};
use crate::geometry::{Rect, Size};
use crate::id::{MonitorId, NodeId, WindowId, WorkspaceId};
use crate::layout::compute_workspace_layout;
use crate::monitor::Monitor;
use crate::rules::{CompiledRuleMatcher, WindowBorder, WindowRule, evaluate_compiled_rules};
use crate::tree::{LeafContent, Node, NodeKind, PreselectTarget};
use crate::types::{CoreConfig, FocusTarget, LayoutMode, Mark, WindowMeta, WindowType};
use crate::window::{Window, WindowLifecycle};
use crate::workspace::Workspace;

/// Outcome of applying a [`CoreAction`] to [`State`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionOutcome {
    /// Synchronous shell effects produced by the transition.
    pub effects: Vec<Effect>,
    /// `true` if the action mutated compositor state (or initiated a close request),
    /// `false` for non-fatal boundary no-ops.
    pub changed: bool,
}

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
    /// Ordered FIFO drawer of hidden scratchpad windows (`win.workspace == None`).
    pub scratchpad: Vec<WindowId>,
    pub focused_monitor: Option<MonitorId>,
    pub last_workspace_by_output: HashMap<String, WorkspaceId>,
    /// Persistent secondary selection (single tiled node or canonical `TiledSlice`).
    pub mark: Option<Mark>,
    static_rules: Vec<WindowRule>,
    compiled_static_rules: Vec<CompiledRuleMatcher>,
    one_shot_rules: Vec<WindowRule>,
    compiled_one_shot_rules: Vec<CompiledRuleMatcher>,
    pub config: CoreConfig,
    /// Monotonic counter bumped on every viewed-monitor layout-affecting transition.
    ///
    /// Callers must mutate [`State`] through its public transition methods so cached
    /// layouts stay in sync with this generation counter.
    layout_generation: u64,
    /// Monotonic counter assigning deterministic urgency recency order (`Window.urgent_seq`).
    next_urgent_seq: u64,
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
            scratchpad: Vec::new(),
            focused_monitor: None,
            last_workspace_by_output: HashMap::new(),
            mark: None,
            static_rules: Vec::new(),
            compiled_static_rules: Vec::new(),
            one_shot_rules: Vec::new(),
            compiled_one_shot_rules: Vec::new(),
            config,
            layout_generation: 0,
            next_urgent_seq: 0,
        };
        state.create_workspace("1".to_string(), true, None);
        state
    }

    /// Resolve a window's effective border width in logical pixels, honoring any per-window
    /// `WindowBorder` override over `default_border` and clamping to `>= 0`.
    #[must_use]
    pub fn resolve_window_border(&self, wid: WindowId, default_border: i32) -> i32 {
        self.windows
            .get(wid)
            .and_then(|w| w.border)
            .map_or(default_border.max(0), WindowBorder::width)
    }

    /// Resolve the effective border width in logical pixels for a floating window.
    #[must_use]
    pub fn effective_floating_border_width(&self, wid: WindowId) -> i32 {
        self.resolve_window_border(wid, self.config.border_width)
    }

    /// Returns `true` if any non-scratchpad window on `ws_id` currently has `urgent == true`.
    #[must_use]
    pub fn workspace_has_urgent(&self, ws_id: WorkspaceId) -> bool {
        self.windows
            .values()
            .any(|w| w.workspace == Some(ws_id) && w.urgent)
    }

    /// Monotonic generation counter for viewed-monitor layout invalidation.
    ///
    /// Incremented by every public [`State`] transition that may change a viewed monitor's
    /// [`WorkspaceLayout`](crate::layout::WorkspaceLayout). External layout caches should
    /// key on this value and must mutate [`State`] only through its public transition methods.
    #[must_use]
    pub const fn layout_generation(&self) -> u64 {
        self.layout_generation
    }

    pub(crate) fn bump_layout_generation(&mut self) {
        self.layout_generation = self.layout_generation.wrapping_add(1);
    }

    /// Configured static window rules.
    #[must_use]
    pub fn static_rules(&self) -> &[WindowRule] {
        &self.static_rules
    }

    /// Pending ephemeral one-shot window rules.
    #[must_use]
    pub fn one_shot_rules(&self) -> &[WindowRule] {
        &self.one_shot_rules
    }

    /// Replace static window rules and pre-compile their regex matchers.
    pub fn set_static_rules(&mut self, rules: Vec<WindowRule>) {
        self.compiled_static_rules = rules
            .iter()
            .map(|r| CompiledRuleMatcher::compile(&r.matcher))
            .collect();
        self.static_rules = rules;
    }

    /// Append a one-shot window rule and pre-compile its regex matcher.
    pub(crate) fn push_one_shot_rule(&mut self, rule: WindowRule) {
        let compiled = CompiledRuleMatcher::compile(&rule.matcher);
        self.one_shot_rules.push(rule);
        self.compiled_one_shot_rules.push(compiled);
    }

    /// Clear all pending ephemeral one-shot window rules.
    /// Returns `true` if at least one rule was removed.
    pub(crate) fn clear_one_shot_rules(&mut self) -> bool {
        let had_rules = !self.one_shot_rules.is_empty();
        self.one_shot_rules.clear();
        self.compiled_one_shot_rules.clear();
        had_rules
    }

    /// Retain only one-shot window rules matching `keep`, keeping compiled matchers in sync.
    pub(crate) fn retain_one_shot_rules(&mut self, mut keep: impl FnMut(&WindowRule) -> bool) {
        let mut idx = 0;
        while idx < self.one_shot_rules.len() {
            if keep(&self.one_shot_rules[idx]) {
                idx += 1;
            } else {
                self.one_shot_rules.remove(idx);
                self.compiled_one_shot_rules.remove(idx);
            }
        }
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
            CoreMessage::Action(action) => self.apply_action(action).map(|outcome| outcome.effects),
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
        self.clear_urgency_on_derived_focused(&mut effects);
        self.emit_workspace_configures(ws_id, &mut effects);
        effects.push(Effect::ReevaluateFocus);
        effects.push(Effect::EmitIpcEvent(CoreIpcEvent::MonitorChanged {
            monitor_id: mid,
        }));
        effects.push(self.focus_changed_event());
        effects.push(Effect::RequestRedraw { monitor_id: mid });
        self.bump_layout_generation();
        self.assert_invariants();
        (mid, effects)
    }

    /// Stage 1 of the two-stage `xdg_toplevel` lifecycle: register a `Pending` window,
    /// evaluate window rules once, place it into its target workspace (or directly into
    /// `self.scratchpad` when matched by a `scratchpad #true` rule), and emit its initial
    /// `ConfigureWindow` without stealing focus.
    pub fn on_window_pending(&mut self, meta: WindowMeta) -> (WindowId, Vec<Effect>) {
        self.on_window_pending_in_workspace(meta, None)
    }

    /// Stage 1 of the two-stage `xdg_toplevel` lifecycle with an optional startup-notification
    /// workspace hint.
    ///
    /// Explicit `window-rule` `scratchpad #true` and `workspace` directives always take
    /// precedence over `preferred_workspace`. If `preferred_workspace` refers to a removed
    /// workspace, placement falls back to [`Self::active_or_fallback_workspace`].
    pub fn on_window_pending_in_workspace(
        &mut self,
        meta: WindowMeta,
        preferred_workspace: Option<WorkspaceId>,
    ) -> (WindowId, Vec<Effect>) {
        let resolved = evaluate_compiled_rules(
            &meta,
            &mut self.one_shot_rules,
            &mut self.compiled_one_shot_rules,
            &self.static_rules,
            &self.compiled_static_rules,
        );

        let start_in_scratchpad = resolved.scratchpad == Some(true);
        let explicit_workspace_rule = resolved.workspace.is_some();
        let focus_on_activate = resolved.focus.unwrap_or(true);
        let fullscreen_on_activate = resolved.fullscreen.unwrap_or(false);

        if start_in_scratchpad {
            let ref_ws = self.active_or_fallback_workspace();
            let win_id = self.windows.insert_with_key(|id| Window {
                id,
                meta,
                workspace: None,
                lifecycle: WindowLifecycle::Pending,
                floating: true,
                scratchpad_tagged: true,
                explicit_workspace_rule,
                urgent: false,
                urgent_seq: None,
                always_above: false,
                floating_rect: Rect::new(0, 0, 1, 1),
                last_floating_rect: None,
                requested_size: resolved.size,
                min_size: None,
                max_size: None,
                border: resolved.border,
                inhibit_idle: resolved.inhibit_idle,
                focus_on_activate,
                fullscreen_on_activate: false,
            });
            let float_rect = resolved
                .floating_rect
                .map(Rect::clamp_min_one)
                .unwrap_or_else(|| self.default_floating_rect_for_workspace(ref_ws, win_id));
            if let Some(win) = self.windows.get_mut(win_id) {
                win.floating_rect = float_rect;
            }
            self.scratchpad.push(win_id);

            let effects = vec![Effect::ConfigureWindow {
                id: win_id,
                rect: float_rect.clamp_min_one(),
                tiled: false,
                fullscreen: false,
                activated: false,
            }];
            self.bump_layout_generation();
            self.assert_invariants();
            return (win_id, effects);
        }

        let target_ws = match resolved.workspace {
            Some(ref name) => self.get_or_create_workspace(name),
            None => preferred_workspace
                .filter(|ws_id| self.workspaces.contains_key(*ws_id))
                .unwrap_or_else(|| self.active_or_fallback_workspace()),
        };

        let is_floating = resolved.floating.unwrap_or(matches!(
            meta.window_type,
            WindowType::Dialog | WindowType::Utility
        ));

        let win_id = self.windows.insert_with_key(|id| Window {
            id,
            meta,
            workspace: Some(target_ws),
            lifecycle: WindowLifecycle::Pending,
            floating: is_floating,
            scratchpad_tagged: false,
            explicit_workspace_rule,
            urgent: false,
            urgent_seq: None,
            always_above: false,
            floating_rect: Rect::new(0, 0, 1, 1),
            last_floating_rect: None,
            requested_size: resolved.size,
            min_size: None,
            max_size: None,
            border: resolved.border,
            inhibit_idle: resolved.inhibit_idle,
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
            self.partition_floating_by_above(target_ws);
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
        self.bump_layout_generation();
        self.assert_invariants();
        (win_id, effects)
    }

    /// Apply a shell lifecycle [`CoreEvent`] and return emitted [`Effect`]s.
    pub fn apply_event(&mut self, event: CoreEvent) -> Vec<Effect> {
        let is_config_update = matches!(event, CoreEvent::ConfigUpdated { .. });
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
                    if prev_mon != self.focused_monitor
                        && let Some(new_mon) = self.focused_monitor
                        && let Some(new_ws) = self.monitors.get(new_mon).map(|m| m.active_workspace)
                    {
                        self.emit_workspace_configures(new_ws, &mut effects);
                        effects.push(Effect::RequestRedraw {
                            monitor_id: new_mon,
                        });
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
                let (ws_opt, focus_on_activate, fullscreen_on_activate) = (
                    win.workspace,
                    win.focus_on_activate,
                    win.fullscreen_on_activate,
                );

                let Some(ws_id) = ws_opt else {
                    // Window is hidden in the scratchpad drawer; remain hidden until toggled.
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
                        window_id,
                    }));
                    self.bump_layout_generation();
                    return effects;
                };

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
                if let Some(ws_id) = win.workspace {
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
                } else {
                    self.scratchpad.retain(|&id| id != window_id);
                    self.window_nodes.remove(window_id);
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
                        window_id,
                    }));
                }
            }
            CoreEvent::WindowMetaUpdated { window_id, meta } => {
                if let Some(win) = self.windows.get_mut(window_id) {
                    win.meta = meta;
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
                        window_id,
                    }));
                }
            }
            CoreEvent::WindowUrgencyChanged { window_id, urgent } => {
                if urgent && self.derived_focused_window() == Some(window_id) {
                    return effects;
                }
                let Some((ws_opt, prev_urgent)) =
                    self.windows.get(window_id).map(|w| (w.workspace, w.urgent))
                else {
                    return effects;
                };
                if prev_urgent == urgent {
                    return effects;
                }
                let was_ws_urgent = ws_opt.is_some_and(|ws_id| self.workspace_has_urgent(ws_id));
                let next_seq = if urgent {
                    self.next_urgent_seq = self.next_urgent_seq.saturating_add(1);
                    Some(self.next_urgent_seq)
                } else {
                    None
                };
                if let Some(win) = self.windows.get_mut(window_id) {
                    win.urgent = urgent;
                    win.urgent_seq = next_seq;
                }
                effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
                    window_id,
                }));
                if let Some(ws_id) = ws_opt {
                    if self.workspace_has_urgent(ws_id) != was_ws_urgent {
                        effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
                            workspace_id: ws_id,
                        }));
                    }
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreEvent::WindowAboveChanged { window_id, above } => {
                if self.set_window_always_above(window_id, above) {
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
                        window_id,
                    }));
                    if let Some(win) = self.windows.get(window_id)
                        && win.floating
                        && let Some(ws_id) = win.workspace
                    {
                        self.bump_layout_generation();
                        if let Some(mid) = self.monitor_for_workspace(ws_id) {
                            effects.push(Effect::RequestRedraw { monitor_id: mid });
                        }
                    }
                }
            }
            CoreEvent::FloatingReorder { window_id, reorder } => {
                if self.reorder_floating_window(window_id, reorder) {
                    self.bump_layout_generation();
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
                        window_id,
                    }));
                    if let Some(ws_id) = self.windows.get(window_id).and_then(|w| w.workspace)
                        && let Some(mid) = self.monitor_for_workspace(ws_id)
                    {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreEvent::WindowSizeHintsChanged {
                window_id,
                min_size,
                max_size,
            } => {
                let normalize = |opt: Option<Size>| -> Option<Size> {
                    let s = opt?;
                    let w = s.width.max(0);
                    let h = s.height.max(0);
                    (w > 0 || h > 0).then_some(Size::new(w, h))
                };
                let norm_min = normalize(min_size);
                let norm_max = normalize(max_size);
                if let Some(win) = self.windows.get_mut(window_id) {
                    win.min_size = norm_min;
                    win.max_size = norm_max;
                }
            }
            CoreEvent::FloatingSizeCommitted {
                window_id,
                content_size,
            } => {
                if content_size.width <= 0 || content_size.height <= 0 {
                    return effects;
                }
                let Some((is_floating, ws_opt, border)) = self
                    .windows
                    .get(window_id)
                    .map(|w| (w.floating, w.workspace, w.border))
                else {
                    return effects;
                };
                if !is_floating {
                    return effects;
                }
                let is_fullscreen = ws_opt
                    .and_then(|ws_id| self.workspaces.get(ws_id))
                    .is_some_and(|ws| ws.fullscreen == Some(window_id));
                if is_fullscreen {
                    return effects;
                }
                let default_float_border = self.config.border_width.max(0);
                let float_border = border.map_or(default_float_border, WindowBorder::width);
                let frame_w = content_size
                    .width
                    .saturating_add(float_border.saturating_mul(2))
                    .max(1);
                let frame_h = content_size
                    .height
                    .saturating_add(float_border.saturating_mul(2))
                    .max(1);
                let changed = if let Some(win) = self.windows.get_mut(window_id) {
                    if win.floating_rect.width != frame_w || win.floating_rect.height != frame_h {
                        win.floating_rect.width = frame_w;
                        win.floating_rect.height = frame_h;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if changed {
                    self.bump_layout_generation();
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
                        window_id,
                    }));
                    if let Some(ws_id) = ws_opt
                        && let Some(mid) = self.monitor_for_workspace(ws_id)
                    {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreEvent::PointerFocusWindow { window_id } => {
                let Some(ws_id) = self.windows.get(window_id).and_then(|w| w.workspace) else {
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
                self.set_static_rules(static_rules);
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
        self.clear_urgency_on_derived_focused(&mut effects);
        if !effects.is_empty() || is_config_update {
            self.bump_layout_generation();
        }
        effects
    }

    /// Apply a user/IPC [`CoreAction`] and return both emitted [`Effect`]s and whether state
    /// actually mutated (distinguishing zero-effect mutations from non-fatal boundary no-ops).
    pub fn apply_action(&mut self, action: CoreAction) -> Result<ActionOutcome, CoreError> {
        let mut effects = Vec::new();
        let mut changed = false;
        match action {
            CoreAction::Focus { direction } => {
                let ws_id = self.active_or_fallback_workspace();
                if self.navigate_focus(ws_id, direction) {
                    changed = true;
                    self.emit_workspace_configures(ws_id, &mut effects);
                    effects.push(Effect::ReevaluateFocus);
                    effects.push(self.focus_changed_event());
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::FocusUrgent => {
                changed = self.focus_most_recent_urgent(&mut effects);
            }
            CoreAction::SelectExtend { direction } => {
                let ws_id = self.active_or_fallback_workspace();
                if self.select_extend(ws_id, direction) {
                    changed = true;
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
                    changed = true;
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
                {
                    changed = true;
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::PreselectCancel => {
                let ws_id = self.active_or_fallback_workspace();
                if self.cancel_preselect(ws_id) {
                    changed = true;
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::InsertReceptacle => {
                let ws_id = self.active_or_fallback_workspace();
                self.insert_receptacle_in_workspace(ws_id);
                changed = true;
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
                    changed = true;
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
                    changed = true;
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
                    changed = true;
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
                    changed = true;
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
                    changed = true;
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
                    changed = true;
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
                    changed = true;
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
                    let resized = match ft {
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
                    if resized {
                        changed = true;
                        self.emit_workspace_configures(ws_id, &mut effects);
                        if let Some(mid) = self.monitor_for_workspace(ws_id) {
                            effects.push(Effect::RequestRedraw { monitor_id: mid });
                        }
                    }
                }
            }
            CoreAction::SetSplitDividers { primary, secondary } => {
                let (ws_primary, ws_secondary) = self.set_split_dividers(primary, secondary)?;
                changed = true;
                self.emit_workspace_configures(ws_primary, &mut effects);
                if let Some(mid) = self.monitor_for_workspace(ws_primary) {
                    effects.push(Effect::RequestRedraw { monitor_id: mid });
                }
                if let Some(ws_sec) = ws_secondary {
                    self.emit_workspace_configures(ws_sec, &mut effects);
                    if let Some(mid) = self.monitor_for_workspace(ws_sec) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::RepositionNode {
                source,
                target,
                placement,
            } => {
                let (ws_src, ws_dst) = self.reposition_node(source, target, placement)?;
                changed = true;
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
                let ws_opt = self
                    .windows
                    .get(window_id)
                    .map(|w| w.workspace)
                    .ok_or(CoreError::UnknownWindow(window_id))?;
                if let Some(ws_id) = ws_opt
                    && self.move_floating_window(window_id, dx, dy)
                {
                    changed = true;
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::SetFloatingRect { window_id, rect } => {
                let ws_opt = self
                    .windows
                    .get(window_id)
                    .map(|w| w.workspace)
                    .ok_or(CoreError::UnknownWindow(window_id))?;
                if let Some(ws_id) = ws_opt
                    && self.set_floating_rect(window_id, rect)
                {
                    changed = true;
                    self.emit_workspace_configures(ws_id, &mut effects);
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::Close { target } => {
                if let Some(NodeSelector::Window(wid)) = target {
                    if !self.windows.contains_key(wid) {
                        return Err(CoreError::UnknownWindow(wid));
                    }
                    changed = true;
                    effects.push(Effect::CloseWindow { id: wid });
                } else if let Some((ws_id, ft)) = self.resolve_target(target)? {
                    match ft {
                        FocusTarget::Floating(wid) => {
                            changed = true;
                            effects.push(Effect::CloseWindow { id: wid });
                        }
                        FocusTarget::TiledNode(nid) => {
                            if let Some(node) = self.nodes.get(nid) {
                                match node.kind {
                                    NodeKind::Leaf(LeafContent::Window(wid)) => {
                                        changed = true;
                                        effects.push(Effect::CloseWindow { id: wid });
                                    }
                                    NodeKind::Leaf(LeafContent::Receptacle) => {
                                        changed = true;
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
                    changed = true;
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
                    changed = true;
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
                if let Some((ws_id, ws_changed, swapped_mon)) = self.focus_workspace_by_name(&name)
                    && ws_changed
                {
                    changed = true;
                    self.emit_workspace_switch_effects(ws_id, swapped_mon, &mut effects);
                }
            }
            CoreAction::FocusWorkspaceNext => {
                if let Some((ws_id, ws_changed, swapped_mon)) = self.focus_workspace_cycle(true)
                    && ws_changed
                {
                    changed = true;
                    self.emit_workspace_switch_effects(ws_id, swapped_mon, &mut effects);
                }
            }
            CoreAction::FocusWorkspacePrev => {
                if let Some((ws_id, ws_changed, swapped_mon)) = self.focus_workspace_cycle(false)
                    && ws_changed
                {
                    changed = true;
                    self.emit_workspace_switch_effects(ws_id, swapped_mon, &mut effects);
                }
            }
            CoreAction::MoveWorkspaceToOutput { target } => {
                if let Some((src_mid, dst_mid, moved_ws, swapped_ws)) =
                    self.move_workspace_to_output(&target)
                {
                    changed = true;
                    self.emit_workspace_configures(moved_ws, &mut effects);
                    self.emit_workspace_configures(swapped_ws, &mut effects);
                    effects.push(Effect::RequestRedraw {
                        monitor_id: src_mid,
                    });
                    effects.push(Effect::RequestRedraw {
                        monitor_id: dst_mid,
                    });
                    effects.push(Effect::ReevaluateFocus);
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
                        workspace_id: moved_ws,
                    }));
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
                        workspace_id: swapped_ws,
                    }));
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::MonitorChanged {
                        monitor_id: src_mid,
                    }));
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::MonitorChanged {
                        monitor_id: dst_mid,
                    }));
                    effects.push(self.focus_changed_event());
                }
            }
            CoreAction::MoveToWorkspace { name, target } => {
                if let Some((_, wid)) = self.resolve_concrete_window(target)?
                    && let Some((src_ws, dst_ws)) = self.move_window_to_workspace(wid, &name)
                {
                    changed = true;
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
                    changed = true;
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
                    changed = true;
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
                if let Some(size) = rule.action.size
                    && (size.width <= 0 || size.height <= 0)
                {
                    return Err(CoreError::InvalidRule(format!(
                        "rule size must have positive dimensions (got {}x{})",
                        size.width, size.height
                    )));
                }
                if let Some(rect) = rule.action.floating_rect
                    && (rect.width <= 0 || rect.height <= 0)
                {
                    return Err(CoreError::InvalidRule(format!(
                        "rule floating-rect must have positive dimensions (got {}x{})",
                        rect.width, rect.height
                    )));
                }
                if let Some(WindowBorder::Pixel(width)) = rule.action.border
                    && width < 0
                {
                    return Err(CoreError::InvalidRule(format!(
                        "rule border width must be non-negative (got {width})"
                    )));
                }
                rule.one_shot = true;
                self.push_one_shot_rule(rule);
                changed = true;
            }
            CoreAction::ClearOneShotRules => {
                changed = self.clear_one_shot_rules();
            }
            CoreAction::ToggleMark => {
                let prev_ws = self.mark.map(|m| m.workspace_id);
                let ws_id = self.active_or_fallback_workspace();
                if self.toggle_mark(ws_id) {
                    changed = true;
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
                if self.clear_mark() {
                    changed = true;
                    if let Some(pws) = prev_ws
                        && let Some(mid) = self.monitor_for_workspace(pws)
                    {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::SwapWithMark => {
                let ws_id = self.active_or_fallback_workspace();
                if let Some((ws_a, ws_b)) = self.swap_with_mark(ws_id) {
                    changed = true;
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
                    changed = true;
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
                changed = true;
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
                    changed = true;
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
                    changed = true;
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
                if self.visual_start(ws_id) {
                    changed = true;
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::VisualMove { direction } => {
                let ws_id = self.active_or_fallback_workspace();
                if self.visual_move(ws_id, direction) {
                    changed = true;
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
                if self.visual_exit(ws_id) {
                    changed = true;
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::ResizeAutoEdge => {
                let ws_id = self.active_or_fallback_workspace();
                if self.resize_auto_edge(ws_id) {
                    changed = true;
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::ResizeSelectEdge { direction } => {
                let ws_id = self.active_or_fallback_workspace();
                if self.resize_select_edge(ws_id, direction) {
                    changed = true;
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::ResizePushEdge {
                direction,
                delta_px,
            } => {
                let ws_id = self.active_or_fallback_workspace();
                if self.resize_push_edge(ws_id, direction, delta_px) {
                    changed = true;
                    self.emit_workspace_configures(ws_id, &mut effects);
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::ResizeExit => {
                let ws_id = self.active_or_fallback_workspace();
                if self.resize_exit(ws_id) {
                    changed = true;
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
            }
            CoreAction::SetFocusTarget { target } => {
                let ws_id = self.active_or_fallback_workspace();
                if self.set_focus_target(ws_id, target) {
                    changed = true;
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
            CoreAction::ScratchpadMove { target } => {
                if let Some((_, wid)) = self.resolve_concrete_window(target)? {
                    changed = self.move_window_to_scratchpad(wid, &mut effects);
                }
            }
            CoreAction::ScratchpadToggle => {
                if let Some((_, wid)) = self.resolve_concrete_window(None)?
                    && self.windows.get(wid).is_some_and(|w| w.scratchpad_tagged)
                {
                    changed = self.move_window_to_scratchpad(wid, &mut effects);
                } else {
                    changed = self.show_scratchpad_window(0, &mut effects);
                }
            }
            CoreAction::ScratchpadShow { index } => {
                changed = self.show_scratchpad_window(index.unwrap_or(0), &mut effects);
            }
        }
        let prev_effect_len = effects.len();
        self.clear_urgency_on_derived_focused(&mut effects);
        if effects.len() > prev_effect_len {
            changed = true;
        }
        if !effects.is_empty() {
            self.bump_layout_generation();
        }
        self.assert_invariants();
        Ok(ActionOutcome { effects, changed })
    }

    /// Detach `wid` from its current workspace and hide it in `self.scratchpad`.
    /// Returns `true` if the window was moved to the scratchpad.
    fn move_window_to_scratchpad(&mut self, wid: WindowId, effects: &mut Vec<Effect>) -> bool {
        let Some((src_ws, was_floating)) = self
            .windows
            .get(wid)
            .and_then(|w| w.workspace.map(|ws| (ws, w.floating)))
        else {
            return false;
        };

        if let Some(ws) = self.workspaces.get_mut(src_ws)
            && ws.fullscreen == Some(wid)
        {
            ws.fullscreen = None;
        }

        if was_floating {
            self.detach_floating_window(src_ws, wid);
        } else if let Some(nid) = self.window_node(wid) {
            self.remove_tiled_leaf(src_ws, nid);
        }

        let rect = if let Some(win) = self.windows.get_mut(wid) {
            if was_floating {
                win.last_floating_rect = Some(win.floating_rect);
            }
            win.workspace = None;
            win.floating = true;
            win.scratchpad_tagged = true;
            win.floating_rect.clamp_min_one()
        } else {
            return false;
        };

        self.scratchpad.push(wid);
        self.gc_workspace_if_eligible(src_ws);

        if self.workspaces.contains_key(src_ws) {
            self.emit_workspace_configures(src_ws, effects);
            effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
                workspace_id: src_ws,
            }));
            if let Some(mid) = self.monitor_for_workspace(src_ws) {
                effects.push(Effect::RequestRedraw { monitor_id: mid });
            }
        }
        effects.push(Effect::ConfigureWindow {
            id: wid,
            rect,
            tiled: false,
            fullscreen: false,
            activated: false,
        });
        effects.push(Effect::ReevaluateFocus);
        effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
            window_id: wid,
        }));
        effects.push(self.focus_changed_event());
        true
    }

    /// Pop the scratchpad window at `index` onto the active workspace as a centered floating window
    /// and focus it. Returns `true` if a scratchpad window was surfaced.
    fn show_scratchpad_window(&mut self, index: usize, effects: &mut Vec<Effect>) -> bool {
        if index >= self.scratchpad.len() {
            return false;
        }
        let wid = self.scratchpad.remove(index);
        let ws_id = self.active_or_fallback_workspace();
        let centered_rect = self.centered_scratchpad_rect_for_workspace(ws_id, wid);

        if let Some(win) = self.windows.get_mut(wid) {
            win.workspace = Some(ws_id);
            win.floating = true;
            win.scratchpad_tagged = true;
            win.floating_rect = centered_rect;
        } else {
            return false;
        }

        if let Some(ws) = self.workspaces.get_mut(ws_id) {
            ws.floating.push(wid);
        }
        self.partition_floating_by_above(ws_id);
        self.focus_window_in_workspace(ws_id, wid);

        self.emit_workspace_configures(ws_id, effects);
        effects.push(Effect::ReevaluateFocus);
        effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
            window_id: wid,
        }));
        effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
            workspace_id: ws_id,
        }));
        effects.push(self.focus_changed_event());
        if let Some(mid) = self.monitor_for_workspace(ws_id) {
            effects.push(Effect::RequestRedraw { monitor_id: mid });
        }
        true
    }

    /// Focus the most recently urgent `Active` window across all workspaces, monitors, and the
    /// scratchpad drawer. Returns `false` when no active urgent window exists.
    fn focus_most_recent_urgent(&mut self, effects: &mut Vec<Effect>) -> bool {
        let Some(target_wid) = self
            .windows
            .iter()
            .filter(|(_, w)| w.is_active() && w.urgent)
            .max_by_key(|(wid, w)| (w.urgent_seq.unwrap_or(0), wid.to_ffi()))
            .map(|(wid, _)| wid)
        else {
            return false;
        };

        let Some(target_ws) = self.windows.get(target_wid).and_then(|w| w.workspace) else {
            // Urgent window is hidden in the scratchpad drawer -> surface and focus it.
            if let Some(idx) = self.scratchpad.iter().position(|&id| id == target_wid) {
                let surfaced = self.show_scratchpad_window(idx, effects);
                if self.focused_monitor.is_none() {
                    self.clear_urgency_on_window(target_wid, effects);
                }
                return surfaced;
            }
            return false;
        };

        if let Some(target_mon) = self.monitor_for_workspace(target_ws) {
            let prev_mon = self.focused_monitor;
            self.focused_monitor = Some(target_mon);
            let _ = self.focus_window_in_workspace(target_ws, target_wid);
            if prev_mon != Some(target_mon)
                && let Some(prev) = prev_mon
                && let Some(prev_ws) = self.monitors.get(prev).map(|m| m.active_workspace)
                && prev_ws != target_ws
            {
                self.emit_workspace_configures(prev_ws, effects);
                effects.push(Effect::RequestRedraw { monitor_id: prev });
            }
            self.emit_workspace_configures(target_ws, effects);
            effects.push(Effect::ReevaluateFocus);
            effects.push(self.focus_changed_event());
            effects.push(Effect::RequestRedraw {
                monitor_id: target_mon,
            });
            true
        } else if self.focused_monitor.is_some() {
            if let Some((ws_id, ws_changed, swapped_mon)) = self.focus_workspace_by_id(target_ws) {
                let _ = self.focus_window_in_workspace(ws_id, target_wid);
                if ws_changed {
                    self.emit_workspace_switch_effects(ws_id, swapped_mon, effects);
                } else {
                    self.emit_workspace_configures(ws_id, effects);
                    effects.push(Effect::ReevaluateFocus);
                    effects.push(self.focus_changed_event());
                    if let Some(mid) = self.monitor_for_workspace(ws_id) {
                        effects.push(Effect::RequestRedraw { monitor_id: mid });
                    }
                }
                true
            } else {
                false
            }
        } else {
            // 0-monitor mode: focus inside the target workspace and clear urgency explicitly.
            let _ = self.focus_window_in_workspace(target_ws, target_wid);
            self.emit_workspace_configures(target_ws, effects);
            effects.push(Effect::ReevaluateFocus);
            effects.push(self.focus_changed_event());
            self.clear_urgency_on_window(target_wid, effects);
            true
        }
    }

    /// Clear urgency on a specific window, emitting `WindowChanged`, `WorkspaceChanged` (when
    /// the workspace's aggregate urgency clears), and `RequestRedraw`.
    fn clear_urgency_on_window(&mut self, wid: WindowId, effects: &mut Vec<Effect>) {
        let Some((ws_opt, true)) = self.windows.get(wid).map(|w| (w.workspace, w.urgent)) else {
            return;
        };
        if let Some(win) = self.windows.get_mut(wid) {
            win.urgent = false;
            win.urgent_seq = None;
        }
        let win_ev = Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged { window_id: wid });
        if !effects.contains(&win_ev) {
            effects.push(win_ev);
        }
        if let Some(ws_id) = ws_opt {
            if !self.workspace_has_urgent(ws_id) {
                let ws_ev = Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
                    workspace_id: ws_id,
                });
                if !effects.contains(&ws_ev) {
                    effects.push(ws_ev);
                }
            }
            if let Some(mid) = self.monitor_for_workspace(ws_id) {
                let redraw = Effect::RequestRedraw { monitor_id: mid };
                if !effects.contains(&redraw) {
                    effects.push(redraw);
                }
            }
        }
    }

    /// Auto-clear urgency on the currently derived focused window, emitting `WindowChanged`,
    /// `WorkspaceChanged` (when the workspace's aggregate urgency clears), and `RequestRedraw`.
    fn clear_urgency_on_derived_focused(&mut self, effects: &mut Vec<Effect>) {
        if let Some(focused_wid) = self.derived_focused_window() {
            self.clear_urgency_on_window(focused_wid, effects);
        }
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
                let Some(ws_id) = win.workspace else {
                    return Ok(None);
                };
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
                        .filter(|m| m.window_id == wid)
                        .map_or(leaf.content_rect, |m| m.content_rect)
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

    /// Emit configure, redraw, focus, and IPC effects after switching `focused_monitor` to `ws_id`.
    fn emit_workspace_switch_effects(
        &self,
        ws_id: WorkspaceId,
        swapped_monitor: Option<MonitorId>,
        effects: &mut Vec<Effect>,
    ) {
        if let Some(mid) = self.focused_monitor
            && let Some(mon) = self.monitors.get(mid)
        {
            self.emit_workspace_configures(mon.active_workspace, effects);
            effects.push(Effect::RequestRedraw { monitor_id: mid });
        }
        if let Some(other_mid) = swapped_monitor
            && Some(other_mid) != self.focused_monitor
            && let Some(mon) = self.monitors.get(other_mid)
        {
            self.emit_workspace_configures(mon.active_workspace, effects);
            effects.push(Effect::RequestRedraw {
                monitor_id: other_mid,
            });
        }
        effects.push(Effect::ReevaluateFocus);
        effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
            workspace_id: ws_id,
        }));
        effects.push(self.focus_changed_event());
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
