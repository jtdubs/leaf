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
use crate::tree::{LeafContent, Node, NodeKind, TiledTarget};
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
    /// Ordered circular Ring of global overlay windows (`win.workspace == None`).
    pub ring: Vec<WindowId>,
    /// Active cursor index in `self.ring` (`0` when empty, `< self.ring.len()` when non-empty).
    pub ring_index: usize,
    /// Monitor currently displaying the active Ring window (`None` when hidden).
    pub ring_monitor: Option<MonitorId>,
    /// Whether keyboard focus is currently on the visible active Ring window.
    pub ring_focused: bool,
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
            ring: Vec::new(),
            ring_index: 0,
            ring_monitor: None,
            ring_focused: false,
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

    /// Return the currently selected window in the Ring, if the Ring is non-empty.
    #[must_use]
    pub fn active_ring_window(&self) -> Option<WindowId> {
        self.ring.get(self.ring_index).copied()
    }

    /// Return the active Ring window if the Ring is currently visible on `monitor_id`.
    #[must_use]
    pub fn visible_ring_window_on(&self, monitor_id: MonitorId) -> Option<WindowId> {
        (self.ring_monitor == Some(monitor_id))
            .then(|| self.active_ring_window())
            .flatten()
    }

    /// Return `true` if `wid` is currently a member of the global Ring.
    #[must_use]
    pub fn is_in_ring(&self, wid: WindowId) -> bool {
        self.ring.contains(&wid)
    }

    /// Return the monitor currently hosting `wid`, whether via its workspace or as the currently
    /// visible active Ring window.
    #[must_use]
    pub fn monitor_for_window(&self, wid: WindowId) -> Option<MonitorId> {
        let win = self.windows.get(wid)?;
        if let Some(ws_id) = win.workspace {
            self.monitor_for_workspace(ws_id)
        } else if self.active_ring_window() == Some(wid) {
            self.ring_monitor
        } else {
            None
        }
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

    /// Returns `true` if any non-Ring window on `ws_id` currently has `urgent == true`.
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
    /// `self.ring` when matched by a `ring #true` rule), and emit its initial
    /// `ConfigureWindow` without stealing focus.
    pub fn on_window_pending(&mut self, meta: WindowMeta) -> (WindowId, Vec<Effect>) {
        self.on_window_pending_in_workspace(meta, None)
    }

    /// Stage 1 of the two-stage `xdg_toplevel` lifecycle with an optional startup-notification
    /// workspace hint.
    ///
    /// Explicit `window-rule` `ring #true` and `workspace` directives always take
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

        let start_in_ring = resolved.ring == Some(true);
        let explicit_workspace_rule = resolved.workspace.is_some();
        let focus_on_activate = resolved.focus.unwrap_or(true);
        let fullscreen_on_activate = resolved.fullscreen.unwrap_or(false);

        if start_in_ring {
            let ref_ws = self.active_or_fallback_workspace();
            let win_id = self.windows.insert_with_key(|id| Window {
                id,
                meta,
                workspace: None,
                lifecycle: WindowLifecycle::Pending,
                floating: true,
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
            self.ring.push(win_id);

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
                let was_ring_mon = self.ring_monitor == Some(monitor_id);
                let prev_ring_wid = was_ring_mon.then(|| self.active_ring_window()).flatten();
                if self.remove_monitor(monitor_id).is_some() {
                    if let Some(rwid) = prev_ring_wid
                        && let Some(rwin) = self.windows.get(rwid)
                    {
                        effects.push(Effect::ConfigureWindow {
                            id: rwid,
                            rect: rwin.floating_rect.clamp_min_one(),
                            tiled: false,
                            fullscreen: false,
                            activated: false,
                        });
                    }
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
                    if self.ring_monitor == Some(monitor_id)
                        && let Some(rwid) = self.active_ring_window()
                    {
                        self.emit_ring_configure(rwid, monitor_id, &mut effects);
                    }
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

                if let Some(ws_id) = ws_opt {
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
                } else {
                    // Window belongs to the global Ring. If it is the currently visible active
                    // Ring window, configure it and redraw its hosting monitor.
                    if let Some(rmid) = self.ring_monitor
                        && self.active_ring_window() == Some(window_id)
                    {
                        self.emit_ring_configure(window_id, rmid, &mut effects);
                        effects.push(Effect::ReevaluateFocus);
                        effects.push(self.focus_changed_event());
                        effects.push(Effect::RequestRedraw { monitor_id: rmid });
                    }
                    effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
                        window_id,
                    }));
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
                    let prev_ring_mon = self.ring_monitor;
                    let was_active = self.active_ring_window() == Some(window_id);
                    self.remove_from_ring(window_id);
                    self.window_nodes.remove(window_id);
                    if let Some(rmid) = prev_ring_mon {
                        if let Some(next_wid) = self.active_ring_window()
                            && was_active
                            && self.ring_monitor == Some(rmid)
                        {
                            let rect = self.centered_ring_rect_for_monitor(Some(rmid), next_wid);
                            if let Some(w) = self.windows.get_mut(next_wid) {
                                w.floating_rect = rect;
                            }
                            self.emit_ring_configure(next_wid, rmid, &mut effects);
                        } else if self.ring_monitor.is_none()
                            && let Some(ws_id) = self.monitors.get(rmid).map(|m| m.active_workspace)
                        {
                            self.emit_workspace_configures(ws_id, &mut effects);
                        }
                        effects.push(Effect::ReevaluateFocus);
                        effects.push(self.focus_changed_event());
                        effects.push(Effect::RequestRedraw { monitor_id: rmid });
                    }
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
                    } else if ws_opt.is_none()
                        && self.active_ring_window() == Some(window_id)
                        && let Some(rmid) = self.ring_monitor
                    {
                        effects.push(Effect::RequestRedraw { monitor_id: rmid });
                    }
                }
            }
            CoreEvent::PointerFocusWindow { window_id } => {
                let Some(ws_opt) = self.windows.get(window_id).map(|w| w.workspace) else {
                    return effects;
                };
                let Some(ws_id) = ws_opt else {
                    // Pointer focused a Ring window.
                    if self.active_ring_window() == Some(window_id)
                        && let Some(rmid) = self.ring_monitor
                    {
                        let prev_mon = self.focused_monitor;
                        let was_focused = self.ring_focused && prev_mon == Some(rmid);
                        self.focused_monitor = Some(rmid);
                        self.ring_focused = true;
                        if !was_focused {
                            if prev_mon != Some(rmid)
                                && let Some(prev) = prev_mon
                                && let Some(prev_ws) =
                                    self.monitors.get(prev).map(|m| m.active_workspace)
                            {
                                self.emit_workspace_configures(prev_ws, &mut effects);
                                effects.push(Effect::RequestRedraw { monitor_id: prev });
                            }
                            if let Some(ws_id) = self.monitors.get(rmid).map(|m| m.active_workspace)
                            {
                                self.emit_workspace_configures(ws_id, &mut effects);
                            }
                            self.emit_ring_configure(window_id, rmid, &mut effects);
                            effects.push(Effect::ReevaluateFocus);
                            effects.push(self.focus_changed_event());
                            effects.push(Effect::RequestRedraw { monitor_id: rmid });
                        }
                    }
                    return effects;
                };
                let prev_mon = self.focused_monitor;
                let was_ring_focused = self.ring_focused;
                self.ring_focused = false;
                if let Some(mid) = self.monitor_for_workspace(ws_id) {
                    self.focused_monitor = Some(mid);
                }
                let monitor_changed = prev_mon != self.focused_monitor;
                let window_focused = self.focus_window_in_workspace(ws_id, window_id);
                if was_ring_focused || monitor_changed || window_focused {
                    if was_ring_focused
                        && let Some(rmid) = self.ring_monitor
                        && let Some(rwid) = self.active_ring_window()
                    {
                        self.emit_ring_configure(rwid, rmid, &mut effects);
                        effects.push(Effect::RequestRedraw { monitor_id: rmid });
                    }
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
                    if self.ring_monitor == Some(mid)
                        && let Some(rwid) = self.active_ring_window()
                    {
                        self.emit_ring_configure(rwid, mid, &mut effects);
                    }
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
                let was_ring_focused = self.ring_focused;
                if was_ring_focused {
                    self.ring_focused = false;
                }
                if self.navigate_focus(ws_id, direction) || was_ring_focused {
                    changed = true;
                    if was_ring_focused
                        && let Some(rmid) = self.ring_monitor
                        && let Some(rwid) = self.active_ring_window()
                    {
                        self.emit_ring_configure(rwid, rmid, &mut effects);
                        effects.push(Effect::RequestRedraw { monitor_id: rmid });
                    }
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
                    && let Some(pt) = focus_target_to_tiled_target(ft)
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
                    && let Some(pt) = focus_target_to_tiled_target(ft)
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
                    && let Some(pt) = focus_target_to_tiled_target(ft)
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
                    && let Some(pt) = focus_target_to_tiled_target(ft)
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
                if target.is_none()
                    && self.ring_focused
                    && let Some(rwid) = self.active_ring_window()
                {
                    if self.resize_floating_edge(rwid, direction, delta_px) {
                        changed = true;
                        if let Some(rmid) = self.ring_monitor {
                            self.emit_ring_configure(rwid, rmid, &mut effects);
                            effects.push(Effect::RequestRedraw { monitor_id: rmid });
                        }
                    }
                } else if let Some((ws_id, ft)) = self.resolve_target(target)? {
                    let resized = match ft {
                        FocusTarget::TiledNode(nid) => self.resize_tiled_edge(
                            ws_id,
                            TiledTarget::Node(nid),
                            direction,
                            delta_px,
                        ),
                        FocusTarget::TiledSlice { parent, start, end } => self.resize_tiled_edge(
                            ws_id,
                            TiledTarget::Slice { parent, start, end },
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
                if self.move_floating_window(window_id, dx, dy) {
                    changed = true;
                    if let Some(ws_id) = ws_opt {
                        if let Some(mid) = self.monitor_for_workspace(ws_id) {
                            effects.push(Effect::RequestRedraw { monitor_id: mid });
                        }
                    } else if self.active_ring_window() == Some(window_id)
                        && let Some(rmid) = self.ring_monitor
                    {
                        effects.push(Effect::RequestRedraw { monitor_id: rmid });
                    }
                }
            }
            CoreAction::SetFloatingRect { window_id, rect } => {
                let ws_opt = self
                    .windows
                    .get(window_id)
                    .map(|w| w.workspace)
                    .ok_or(CoreError::UnknownWindow(window_id))?;
                if self.set_floating_rect(window_id, rect) {
                    changed = true;
                    if let Some(ws_id) = ws_opt {
                        self.emit_workspace_configures(ws_id, &mut effects);
                        if let Some(mid) = self.monitor_for_workspace(ws_id) {
                            effects.push(Effect::RequestRedraw { monitor_id: mid });
                        }
                    } else if self.active_ring_window() == Some(window_id)
                        && let Some(rmid) = self.ring_monitor
                    {
                        self.emit_ring_configure(window_id, rmid, &mut effects);
                        effects.push(Effect::RequestRedraw { monitor_id: rmid });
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
                } else if target.is_none()
                    && self.ring_focused
                    && let Some(rwid) = self.active_ring_window()
                {
                    changed = true;
                    effects.push(Effect::CloseWindow { id: rwid });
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
                let was_ring_focused = self.ring_focused;
                if self.focus_monitor(&target) {
                    changed = true;
                    if was_ring_focused
                        && !self.ring_focused
                        && let Some(rmid) = self.ring_monitor
                        && let Some(rwid) = self.active_ring_window()
                    {
                        self.emit_ring_configure(rwid, rmid, &mut effects);
                        effects.push(Effect::RequestRedraw { monitor_id: rmid });
                    }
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
            CoreAction::RingToggle => {
                changed = self.toggle_ring(&mut effects);
            }
            CoreAction::RingToggleWindow { target } => {
                changed = self.toggle_window_in_ring(target, &mut effects)?;
            }
            CoreAction::RingPrev => {
                changed = self.rotate_ring(false, &mut effects);
            }
            CoreAction::RingNext => {
                changed = self.rotate_ring(true, &mut effects);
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

    /// Emit a `ConfigureWindow` effect for a visible Ring window on `monitor_id`.
    fn emit_ring_configure(&self, wid: WindowId, monitor_id: MonitorId, effects: &mut Vec<Effect>) {
        let Some(win) = self.windows.get(wid) else {
            return;
        };
        let Some(monitor) = self.monitors.get(monitor_id) else {
            return;
        };
        let workarea = monitor.workarea.clamp_min_one();
        let border = self.effective_floating_border_width(wid);
        let local = Rect::new(
            win.floating_rect
                .x
                .clamp(0, (workarea.width - win.floating_rect.width).max(0)),
            win.floating_rect
                .y
                .clamp(0, (workarea.height - win.floating_rect.height).max(0)),
            win.floating_rect.width.clamp(1, workarea.width.max(1)),
            win.floating_rect.height.clamp(1, workarea.height.max(1)),
        );
        let frame_rect = Rect::new(
            workarea.x + local.x,
            workarea.y + local.y,
            local.width,
            local.height,
        )
        .clamp_min_one();
        let content_rect = frame_rect.inset_clamped(border);
        let activated = self.derived_focused_window() == Some(wid);
        effects.push(Effect::ConfigureWindow {
            id: wid,
            rect: content_rect,
            tiled: false,
            fullscreen: false,
            activated,
        });
    }

    /// Remove `wid` from `self.ring` and repair `ring_index`, `ring_monitor`, and `ring_focused`.
    fn remove_from_ring(&mut self, wid: WindowId) {
        let Some(idx) = self.ring.iter().position(|&id| id == wid) else {
            return;
        };
        self.ring.remove(idx);
        if self.ring.is_empty() {
            self.ring_index = 0;
            self.ring_monitor = None;
            self.ring_focused = false;
        } else if idx < self.ring_index {
            self.ring_index -= 1;
        } else if self.ring_index >= self.ring.len() {
            self.ring_index = 0;
        }
    }

    /// Toggle visibility of the global Ring overlay on `focused_monitor`
    /// (or summon it to `focused_monitor` if currently displayed on another monitor).
    fn toggle_ring(&mut self, effects: &mut Vec<Effect>) -> bool {
        let Some(mon_id) = self.focused_monitor else {
            return false;
        };
        let Some(active_wid) = self.active_ring_window() else {
            return false;
        };

        if self.ring_monitor == Some(mon_id) {
            // Hide the Ring on this monitor.
            self.ring_monitor = None;
            self.ring_focused = false;
            if let Some(ws_id) = self.monitors.get(mon_id).map(|m| m.active_workspace) {
                self.emit_workspace_configures(ws_id, effects);
            }
            if let Some(win) = self.windows.get(active_wid) {
                effects.push(Effect::ConfigureWindow {
                    id: active_wid,
                    rect: win.floating_rect.clamp_min_one(),
                    tiled: false,
                    fullscreen: false,
                    activated: false,
                });
            }
            effects.push(Effect::ReevaluateFocus);
            effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
                window_id: active_wid,
            }));
            effects.push(self.focus_changed_event());
            effects.push(Effect::RequestRedraw { monitor_id: mon_id });
            return true;
        }

        // Show (or summon from another monitor) onto `mon_id`.
        let prev_mon = self.ring_monitor;
        self.ring_monitor = Some(mon_id);
        self.ring_focused = true;
        if let Some(ws_id) = self.monitors.get(mon_id).map(|m| m.active_workspace) {
            self.emit_workspace_configures(ws_id, effects);
        }
        let centered = self.centered_ring_rect_for_monitor(Some(mon_id), active_wid);
        if let Some(win) = self.windows.get_mut(active_wid) {
            win.floating_rect = centered;
        }
        self.emit_ring_configure(active_wid, mon_id, effects);
        effects.push(Effect::ReevaluateFocus);
        effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
            window_id: active_wid,
        }));
        effects.push(self.focus_changed_event());
        if let Some(prev) = prev_mon
            && prev != mon_id
        {
            effects.push(Effect::RequestRedraw { monitor_id: prev });
        }
        effects.push(Effect::RequestRedraw { monitor_id: mon_id });
        true
    }

    /// Rotate the Ring forward (`forward == true`) or backward (`forward == false`) and ensure
    /// it is visible and focused on `focused_monitor`.
    fn rotate_ring(&mut self, forward: bool, effects: &mut Vec<Effect>) -> bool {
        let Some(mon_id) = self.focused_monitor else {
            return false;
        };
        let len = self.ring.len();
        if len == 0 {
            return false;
        }
        let prev_mon = self.ring_monitor;
        let prev_wid = self.active_ring_window();
        let was_focused = self.ring_focused;

        let next_idx = if forward {
            (self.ring_index + 1) % len
        } else {
            (self.ring_index + len - 1) % len
        };
        if next_idx == self.ring_index && prev_mon == Some(mon_id) && was_focused {
            return false;
        }
        self.ring_index = next_idx;
        self.ring_monitor = Some(mon_id);
        self.ring_focused = true;

        if let Some(ws_id) = self.monitors.get(mon_id).map(|m| m.active_workspace) {
            self.emit_workspace_configures(ws_id, effects);
        }
        if let Some(old_wid) = prev_wid
            && Some(old_wid) != self.active_ring_window()
            && let Some(old_win) = self.windows.get(old_wid)
        {
            effects.push(Effect::ConfigureWindow {
                id: old_wid,
                rect: old_win.floating_rect.clamp_min_one(),
                tiled: false,
                fullscreen: false,
                activated: false,
            });
            effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
                window_id: old_wid,
            }));
        }
        if let Some(new_wid) = self.active_ring_window() {
            let centered = self.centered_ring_rect_for_monitor(Some(mon_id), new_wid);
            if let Some(win) = self.windows.get_mut(new_wid) {
                win.floating_rect = centered;
            }
            self.emit_ring_configure(new_wid, mon_id, effects);
            effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
                window_id: new_wid,
            }));
        }
        effects.push(Effect::ReevaluateFocus);
        effects.push(self.focus_changed_event());
        if let Some(prev) = prev_mon
            && prev != mon_id
        {
            effects.push(Effect::RequestRedraw { monitor_id: prev });
        }
        effects.push(Effect::RequestRedraw { monitor_id: mon_id });
        true
    }

    /// Toggle membership of the target (or focused) window in the global Ring:
    /// - If already in `self.ring`, ejects it back into the active workspace's tiled tree.
    /// - Otherwise, detaches it from its workspace and inserts it into `self.ring` right after
    ///   `self.ring_index`, keeping an already-visible Ring visible (or auto-showing if
    ///   `self.config.ring_show_on_add` is enabled).
    fn toggle_window_in_ring(
        &mut self,
        target: Option<NodeSelector>,
        effects: &mut Vec<Effect>,
    ) -> Result<bool, CoreError> {
        let wid = match target {
            Some(NodeSelector::Window(w)) => {
                if !self.windows.contains_key(w) {
                    return Err(CoreError::UnknownWindow(w));
                }
                w
            }
            Some(NodeSelector::Node(nid)) => {
                let node = self.nodes.get(nid).ok_or(CoreError::UnknownNode(nid))?;
                let Some(w) = node.window_id() else {
                    return Ok(false);
                };
                w
            }
            None => {
                let Some(w) = self.derived_focused_window() else {
                    return Ok(false);
                };
                w
            }
        };

        if self.is_in_ring(wid) {
            return Ok(self.eject_window_from_ring(wid, effects));
        }
        Ok(self.add_window_to_ring(wid, effects))
    }

    /// Detach `wid` from its workspace and insert it into `self.ring` immediately after
    /// `self.ring_index`.
    fn add_window_to_ring(&mut self, wid: WindowId, effects: &mut Vec<Effect>) -> bool {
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

        let prev_active_ring = self.active_ring_window();
        let prev_ring_mon = self.ring_monitor;

        let rect = if let Some(win) = self.windows.get_mut(wid) {
            if was_floating {
                win.last_floating_rect = Some(win.floating_rect);
            }
            win.workspace = None;
            win.floating = true;
            win.floating_rect.clamp_min_one()
        } else {
            return false;
        };

        if self.ring.is_empty() {
            self.ring.push(wid);
            self.ring_index = 0;
        } else {
            let insert_pos = (self.ring_index + 1).min(self.ring.len());
            self.ring.insert(insert_pos, wid);
            self.ring_index = insert_pos;
        }

        self.gc_workspace_if_eligible(src_ws);

        // Visibility policy:
        // - If the Ring was already visible, keep it visible (on focused_monitor if any) and focus
        //   the newly added window.
        // - If the Ring was hidden, auto-show only when `config.ring_show_on_add` is true.
        let show_mon = if prev_ring_mon.is_some() {
            self.focused_monitor.or(prev_ring_mon)
        } else if self.config.ring_show_on_add {
            self.focused_monitor
        } else {
            None
        };

        if let Some(mon_id) = show_mon {
            self.ring_monitor = Some(mon_id);
            self.ring_focused = self.focused_monitor == Some(mon_id);
            if let Some(ws_id) = self.monitors.get(mon_id).map(|m| m.active_workspace)
                && ws_id != src_ws
            {
                self.emit_workspace_configures(ws_id, effects);
            }
            let centered = self.centered_ring_rect_for_monitor(Some(mon_id), wid);
            if let Some(win) = self.windows.get_mut(wid) {
                win.floating_rect = centered;
            }
            if let Some(old_wid) = prev_active_ring
                && old_wid != wid
                && let Some(old_win) = self.windows.get(old_wid)
            {
                effects.push(Effect::ConfigureWindow {
                    id: old_wid,
                    rect: old_win.floating_rect.clamp_min_one(),
                    tiled: false,
                    fullscreen: false,
                    activated: false,
                });
            }
            self.emit_ring_configure(wid, mon_id, effects);
            if let Some(prev) = prev_ring_mon
                && prev != mon_id
            {
                effects.push(Effect::RequestRedraw { monitor_id: prev });
            }
            effects.push(Effect::RequestRedraw { monitor_id: mon_id });
        } else {
            self.ring_monitor = None;
            self.ring_focused = false;
            effects.push(Effect::ConfigureWindow {
                id: wid,
                rect,
                tiled: false,
                fullscreen: false,
                activated: false,
            });
        }

        if self.workspaces.contains_key(src_ws) {
            self.emit_workspace_configures(src_ws, effects);
            effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WorkspaceChanged {
                workspace_id: src_ws,
            }));
            if let Some(mid) = self.monitor_for_workspace(src_ws) {
                effects.push(Effect::RequestRedraw { monitor_id: mid });
            }
        }
        effects.push(Effect::ReevaluateFocus);
        effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
            window_id: wid,
        }));
        effects.push(self.focus_changed_event());
        true
    }

    /// Remove `wid` from `self.ring` and insert it as a tiled window into the active workspace,
    /// focusing it.
    fn eject_window_from_ring(&mut self, wid: WindowId, effects: &mut Vec<Effect>) -> bool {
        if !self.is_in_ring(wid) {
            return false;
        }
        let prev_ring_mon = self.ring_monitor;
        self.remove_from_ring(wid);
        self.ring_focused = false;

        let ws_id = self.active_or_fallback_workspace();
        if let Some(win) = self.windows.get_mut(wid) {
            win.last_floating_rect = Some(win.floating_rect);
            win.workspace = Some(ws_id);
            win.floating = false;
        } else {
            return false;
        }

        let _nid = self.insert_window_into_tree(ws_id, wid, None);
        self.focus_window_in_workspace(ws_id, wid);

        if let Some(rmid) = prev_ring_mon {
            if let Some(next_rwid) = self.active_ring_window()
                && self.ring_monitor == Some(rmid)
            {
                let centered = self.centered_ring_rect_for_monitor(Some(rmid), next_rwid);
                if let Some(w) = self.windows.get_mut(next_rwid) {
                    w.floating_rect = centered;
                }
                self.emit_ring_configure(next_rwid, rmid, effects);
            }
            effects.push(Effect::RequestRedraw { monitor_id: rmid });
        }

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

    /// Select `wid` inside `self.ring` and surface + focus the Ring on `focused_monitor`.
    /// Used by Wayland/X11 activation protocols (`xdg_activation_v1`, `foreign-toplevel`,
    /// `_NET_ACTIVE_WINDOW`) and `focus-urgent`. Returns emitted effects (empty if `wid` is not
    /// in the Ring).
    pub fn activate_ring_window(&mut self, target_wid: WindowId) -> Vec<Effect> {
        let mut effects = Vec::new();
        let Some(idx) = self.ring.iter().position(|&id| id == target_wid) else {
            return effects;
        };
        let prev_mon = self.ring_monitor;
        let prev_wid = self.active_ring_window();
        self.ring_index = idx;
        if let Some(mon_id) = self.focused_monitor {
            self.ring_monitor = Some(mon_id);
            self.ring_focused = true;
            if let Some(ws_id) = self.monitors.get(mon_id).map(|m| m.active_workspace) {
                self.emit_workspace_configures(ws_id, &mut effects);
            }
            if let Some(old_wid) = prev_wid
                && old_wid != target_wid
                && let Some(old_win) = self.windows.get(old_wid)
            {
                effects.push(Effect::ConfigureWindow {
                    id: old_wid,
                    rect: old_win.floating_rect.clamp_min_one(),
                    tiled: false,
                    fullscreen: false,
                    activated: false,
                });
            }
            let centered = self.centered_ring_rect_for_monitor(Some(mon_id), target_wid);
            if let Some(win) = self.windows.get_mut(target_wid) {
                win.floating_rect = centered;
            }
            self.emit_ring_configure(target_wid, mon_id, &mut effects);
            effects.push(Effect::ReevaluateFocus);
            effects.push(Effect::EmitIpcEvent(CoreIpcEvent::WindowChanged {
                window_id: target_wid,
            }));
            effects.push(self.focus_changed_event());
            if let Some(prev) = prev_mon
                && prev != mon_id
            {
                effects.push(Effect::RequestRedraw { monitor_id: prev });
            }
            effects.push(Effect::RequestRedraw { monitor_id: mon_id });
        } else {
            self.clear_urgency_on_window(target_wid, &mut effects);
        }
        self.clear_urgency_on_derived_focused(&mut effects);
        if !effects.is_empty() {
            self.bump_layout_generation();
        }
        self.assert_invariants();
        effects
    }

    /// Focus the most recently urgent `Active` window across all workspaces, monitors, and the
    /// global Ring. Returns `false` when no active urgent window exists.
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
            // Urgent window is in the Ring -> select it and surface the Ring on focused_monitor.
            if !self.is_in_ring(target_wid) {
                return false;
            }
            let ring_effects = self.activate_ring_window(target_wid);
            effects.extend(ring_effects);
            return true;
        };

        let was_ring_focused = self.ring_focused;
        self.ring_focused = false;
        if was_ring_focused
            && let Some(rmid) = self.ring_monitor
            && let Some(rwid) = self.active_ring_window()
        {
            self.emit_ring_configure(rwid, rmid, effects);
            effects.push(Effect::RequestRedraw { monitor_id: rmid });
        }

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

const fn focus_target_to_tiled_target(ft: FocusTarget) -> Option<TiledTarget> {
    match ft {
        FocusTarget::TiledNode(nid) => Some(TiledTarget::Node(nid)),
        FocusTarget::TiledSlice { parent, start, end } => {
            Some(TiledTarget::Slice { parent, start, end })
        }
        FocusTarget::Floating(_) => None,
    }
}
