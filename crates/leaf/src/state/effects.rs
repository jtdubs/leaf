//! `leaf-core` action/event dispatch, `Effect` execution, and interactive-resize configure coalescing.

use std::collections::HashSet;

use leaf_core::{
    CoreAction, CoreError, CoreEvent, CoreIpcEvent, Effect, LeafContent, MonitorId, Rect,
    Size as CoreSize, WindowId,
};
use leaf_ipc::IpcEvent;
use smithay::desktop::utils as desktop_utils;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::Transform;
use smithay::wayland::compositor;
use smithay::wayland::shell::xdg::{Configure, SurfaceCachedState, ToplevelSurface};
use smithay::xwayland::X11Surface;
use tracing::warn;

use crate::handlers::{ext_workspace, foreign_toplevel, xdg_shell, xwayland};
use crate::input::pointer;
use crate::state::{LeafState, ManagedWindow, PendingConfigure};

impl LeafState {
    /// Apply a pure `CoreAction`, execute all resulting shell effects, and return whether
    /// `leaf-core` state mutated (`true`) or the action was a non-fatal boundary no-op (`false`).
    pub fn apply_core_action(&mut self, action: CoreAction) -> Result<bool, CoreError> {
        let may_remove_receptacle = matches!(
            action,
            CoreAction::KillReceptacles
                | CoreAction::Close { .. }
                | CoreAction::MoveMarkToFocused
                | CoreAction::Move { .. }
                | CoreAction::ToggleFloating { .. }
                | CoreAction::MoveToWorkspace { .. }
        );
        let may_hide_window = matches!(
            action,
            CoreAction::RingToggle
                | CoreAction::RingToggleWindow { .. }
                | CoreAction::RingPrev
                | CoreAction::RingNext
                | CoreAction::HudToggle
                | CoreAction::HudToggleWindow { .. }
        );
        let moved_floating_window = match action {
            CoreAction::MoveFloating { window_id, .. } => Some(window_id),
            _ => None,
        };
        let outcome = self.core.apply_action(action)?;
        if may_remove_receptacle {
            self.solid_elements.prune_stale_receptacles(&self.core);
        }
        if may_hide_window && self.pointer.grab.is_some() {
            pointer::cancel_grab_if_invalidated(self);
        }
        self.execute_effects(outcome.effects);
        if outcome.changed
            && let Some(win_id) = moved_floating_window
            && let Some(ManagedWindow::Wayland(toplevel)) = self.mapped_windows.get(&win_id)
        {
            let surface = toplevel.wl_surface().clone();
            xdg_shell::update_reactive_popups(self, &surface);
        }
        Ok(outcome.changed)
    }

    /// Apply a pure `CoreEvent` and execute all resulting shell effects.
    pub fn apply_core_event(&mut self, event: CoreEvent) {
        let may_remove_receptacle = matches!(
            event,
            CoreEvent::WindowPending { .. }
                | CoreEvent::WindowActivated { .. }
                | CoreEvent::WindowUnmapped { .. }
        );
        match &event {
            CoreEvent::WindowUnmapped { window_id } => {
                self.solid_elements.prune_window(*window_id);
            }
            CoreEvent::MonitorRemoved { monitor_id } => {
                self.solid_elements.prune_monitor(*monitor_id);
            }
            _ => {}
        }
        let effects = self.core.apply_event(event);
        if may_remove_receptacle {
            self.solid_elements.prune_stale_receptacles(&self.core);
        }
        self.execute_effects(effects);
    }

    /// Translate synchronous `leaf-core` [`Effect`]s into Smithay protocol operations.
    pub fn execute_effects(&mut self, effects: Vec<Effect>) {
        let mut sync_workspaces = false;
        let mut sync_toplevels = false;
        for effect in effects {
            match effect {
                Effect::ConfigureWindow {
                    id,
                    rect,
                    tiled,
                    fullscreen,
                    activated,
                } => {
                    self.configure_window(id, rect, tiled, fullscreen, activated);
                    sync_toplevels = true;
                }
                Effect::CloseWindow { id } => {
                    if let Some(window) = self.mapped_windows.get(&id) {
                        window.send_close();
                    }
                }
                Effect::ReevaluateFocus => {
                    self.focus_arbiter.clear_ephemeral_focus();
                    self.reevaluate_focus();
                }
                Effect::EmitIpcEvent(event) => {
                    match &event {
                        CoreIpcEvent::WorkspaceChanged { .. }
                        | CoreIpcEvent::MonitorChanged { .. } => {
                            sync_workspaces = true;
                            sync_toplevels = true;
                        }
                        CoreIpcEvent::WindowChanged { .. } => {
                            sync_toplevels = true;
                        }
                        CoreIpcEvent::FocusChanged { workspace_id, .. } => {
                            self.focus_arbiter.or_keyboard_focus_stack.clear();
                            sync_toplevels = true;
                            if self.last_ext_workspace_focus != *workspace_id {
                                self.last_ext_workspace_focus = *workspace_id;
                                sync_workspaces = true;
                            }
                        }
                    }
                    self.ipc_events.push(IpcEvent::from(event));
                }
                Effect::RequestRedraw { monitor_id } => {
                    self.redraw_requested.insert(monitor_id);
                    self.perf_metrics.clear_cursor_only_pending(monitor_id);
                }
            }
        }
        if sync_workspaces {
            ext_workspace::sync_ext_workspaces(self);
        }
        if sync_toplevels {
            foreign_toplevel::sync_foreign_toplevels(self);
        }
        self.reconcile_suspended_states();
        self.update_idle_inhibit_state();
        self.sync_x11_stacking_order();
    }

    /// Synchronize X11's internal window stacking order (`_NET_CLIENT_LIST_STACKING` and X11
    /// sibling stacking) with `leaf`'s authoritative visual z-order (bottom → top).
    ///
    /// Hidden, off-workspace, and non-active monocle mapped X11 windows are explicitly placed at
    /// the bottom of the slice so Smithay lowers them below active visible windows.
    pub(crate) fn sync_x11_stacking_order(&mut self) {
        if self.xwm.is_none() {
            return;
        }

        let mut all_x11: Vec<(WindowId, u32)> = self
            .mapped_windows
            .iter()
            .filter_map(|(&wid, win)| match win {
                ManagedWindow::X11(x11) if x11.alive() && x11.is_mapped() => {
                    Some((wid, x11.window_id()))
                }
                _ => None,
            })
            .collect();
        if all_x11.is_empty() {
            self.last_x11_stacking_order.clear();
            return;
        }
        all_x11.sort_by_key(|&(_, xid)| xid);

        let focused_monitor = self.core.focused_monitor;
        let mut monitor_ids: Vec<(MonitorId, String)> = self
            .core
            .monitors
            .iter()
            .map(|(mid, m)| (mid, m.output_name.clone()))
            .collect();
        monitor_ids.sort_by(|(a_id, a_name), (b_id, b_name)| {
            let a_focused = Some(*a_id) == focused_monitor;
            let b_focused = Some(*b_id) == focused_monitor;
            a_focused.cmp(&b_focused).then_with(|| a_name.cmp(b_name))
        });

        let mut visible_tiled = Vec::new();
        let mut visible_normal_floating = Vec::new();
        let mut visible_above_floating = Vec::new();
        let mut visible_fullscreen = Vec::new();
        let mut visible_above_fullscreen = Vec::new();
        let mut seen = HashSet::new();

        let is_mapped_x11 = |wid: WindowId| -> bool {
            matches!(
                self.mapped_windows.get(&wid),
                Some(ManagedWindow::X11(x11)) if x11.alive() && x11.is_mapped()
            )
        };

        for (mid, _) in monitor_ids {
            let Some(layout) = self.cached_layout(mid) else {
                continue;
            };
            let fs_wid = layout.fullscreen.map(|(wid, _)| wid);

            // Active visible tiled windows (including the active monocle window).
            if let Some(monocle) = layout.monocle_window {
                let wid = monocle.window_id;
                if fs_wid != Some(wid) && is_mapped_x11(wid) && seen.insert(wid) {
                    visible_tiled.push(wid);
                }
            } else {
                for leaf in &layout.leaves {
                    if let LeafContent::Window(wid) = leaf.content
                        && fs_wid != Some(wid)
                        && is_mapped_x11(wid)
                        && seen.insert(wid)
                    {
                        visible_tiled.push(wid);
                    }
                }
            }

            // Normal floating windows followed by always-on-top (`above`) floating windows.
            for fl in &layout.floating {
                let wid = fl.window_id;
                if fl.above_fullscreen || fs_wid == Some(wid) {
                    continue;
                }
                if is_mapped_x11(wid) && seen.insert(wid) {
                    let is_above = self.core.windows.get(wid).is_some_and(|w| w.always_above);
                    if is_above {
                        visible_above_floating.push(wid);
                    } else {
                        visible_normal_floating.push(wid);
                    }
                }
            }

            // Fullscreen window.
            if let Some(wid) = fs_wid
                && is_mapped_x11(wid)
                && seen.insert(wid)
            {
                visible_fullscreen.push(wid);
            }

            // Above-fullscreen floating windows (fullscreen transient dialogs & active Ring).
            for fl in &layout.floating {
                let wid = fl.window_id;
                if !fl.above_fullscreen {
                    continue;
                }
                if is_mapped_x11(wid) && seen.insert(wid) {
                    visible_above_fullscreen.push(wid);
                }
            }
        }

        // Hidden / off-workspace / non-active monocle mapped X11 windows sit at the bottom.
        let mut ordered_wids = Vec::with_capacity(all_x11.len());
        for (wid, _) in &all_x11 {
            if !seen.contains(wid) {
                ordered_wids.push(*wid);
            }
        }
        ordered_wids.extend(visible_tiled);
        ordered_wids.extend(visible_normal_floating);
        ordered_wids.extend(visible_above_floating);
        ordered_wids.extend(visible_fullscreen);
        ordered_wids.extend(visible_above_fullscreen);

        let xids: Vec<u32> = ordered_wids
            .iter()
            .filter_map(|wid| match self.mapped_windows.get(wid) {
                Some(ManagedWindow::X11(x11)) => Some(x11.window_id()),
                _ => None,
            })
            .collect();

        if xids == self.last_x11_stacking_order {
            return;
        }

        if let Some(xwm) = self.xwm.as_mut() {
            let surfaces: Vec<&X11Surface> = ordered_wids
                .iter()
                .filter_map(|wid| match self.mapped_windows.get(wid) {
                    Some(ManagedWindow::X11(x11)) => Some(x11.as_ref()),
                    _ => None,
                })
                .collect();
            match xwm.update_stacking_order_upwards(surfaces.iter().copied()) {
                Ok(()) => self.last_x11_stacking_order = xids,
                Err(err) => {
                    self.last_x11_stacking_order.clear();
                    warn!("failed to sync X11 stacking order: {err}");
                }
            }
        }
    }

    /// Forward committed client `(min_size, max_size)` hints for `win_id` into `leaf-core`
    /// whenever they change, so keyboard floating resize clamps identically to pointer resize.
    pub fn sync_window_size_hints(&mut self, win_id: WindowId) {
        let Some((min_size, max_size)) = self
            .mapped_windows
            .get(&win_id)
            .map(ManagedWindow::size_hints)
        else {
            return;
        };
        let to_core = |s: smithay::utils::Size<i32, smithay::utils::Logical>| {
            let w = s.w.max(0);
            let h = s.h.max(0);
            (w > 0 || h > 0).then_some(leaf_core::Size::new(w, h))
        };
        let min_opt = to_core(min_size);
        let max_opt = to_core(max_size);
        let unchanged = self
            .core
            .windows
            .get(win_id)
            .is_some_and(|w| w.min_size == min_opt && w.max_size == max_opt);
        if !unchanged {
            self.apply_core_event(CoreEvent::WindowSizeHintsChanged {
                window_id: win_id,
                min_size: min_opt,
                max_size: max_opt,
            });
        }
    }

    /// Synchronize a floating Wayland toplevel's committed logical content size back into
    /// `leaf-core`'s `floating_rect` once its latest configure has been acknowledged (and
    /// outside interactive pointer resize). This keeps borders, hit-testing, and IPC queries
    /// flush when clients round floating sizes (e.g. terminals snapping to character cells).
    pub fn sync_floating_committed_size(&mut self, win_id: WindowId) {
        if self.interactive_resize_active || self.unacked_configure_serial.contains_key(&win_id) {
            return;
        }
        let is_floating_non_fs = self.core.windows.get(win_id).is_some_and(|win| {
            win.floating
                && !win
                    .workspace
                    .and_then(|ws_id| self.core.workspaces.get(ws_id))
                    .is_some_and(|ws| ws.fullscreen == Some(win_id))
        });
        if !is_floating_non_fs {
            return;
        }
        let Some(ManagedWindow::Wayland(toplevel)) = self.mapped_windows.get(&win_id) else {
            return;
        };
        let surface = toplevel.wl_surface();
        let geo_size = compositor::with_states(surface, |states| {
            states
                .cached_state
                .get::<SurfaceCachedState>()
                .current()
                .geometry
                .map(|g| g.size)
        });
        let committed_size = if let Some(size) = geo_size
            && size.w > 0
            && size.h > 0
        {
            Some(size)
        } else {
            let bbox = desktop_utils::bbox_from_surface_tree(surface, (0, 0));
            (bbox.size.w > 0 && bbox.size.h > 0).then_some(bbox.size)
        };
        if let Some(size) = committed_size {
            self.apply_core_event(CoreEvent::FloatingSizeCommitted {
                window_id: win_id,
                content_size: CoreSize::new(size.w, size.h),
            });
        }
    }

    /// Reconcile `xdg_toplevel::State::Suspended` for all mapped `xdg_toplevel` v6+ windows
    /// whose visibility changed since their last sent configure.
    ///
    /// Computes the set of visible managed windows once in O(N) across active powered-on monitors
    /// rather than scanning layouts per window. Pre-v6 (`version() < 6`) clients are skipped so
    /// `has_pending_changes()` never emits redundant no-op configures, and windows that have not
    /// yet received their initial configure are never sent an early configure.
    pub fn reconcile_suspended_states(&mut self) {
        let mut visible_windows: HashSet<WindowId> = HashSet::new();
        if !self.is_session_locked() {
            for &mid in self.outputs.keys() {
                if !self.is_monitor_powered_on(mid) {
                    continue;
                }
                let Some(layout) = self.cached_layout(mid) else {
                    continue;
                };
                if let Some((fs_wid, _)) = layout.fullscreen {
                    visible_windows.insert(fs_wid);
                    for fl in &layout.floating {
                        if fl.above_fullscreen {
                            visible_windows.insert(fl.window_id);
                        }
                    }
                } else if let Some(monocle) = layout.monocle_window {
                    visible_windows.insert(monocle.window_id);
                    for fl in &layout.floating {
                        visible_windows.insert(fl.window_id);
                    }
                } else {
                    for leaf in &layout.leaves {
                        if let LeafContent::Window(wid) = leaf.content {
                            visible_windows.insert(wid);
                        }
                    }
                    for fl in &layout.floating {
                        visible_windows.insert(fl.window_id);
                    }
                }
            }
        }

        let candidates: Vec<(WindowId, ToplevelSurface, bool)> = self
            .mapped_windows
            .iter()
            .filter_map(|(&id, window)| {
                let ManagedWindow::Wayland(toplevel) = window else {
                    return None;
                };
                if !toplevel.is_initial_configure_sent() || toplevel.xdg_toplevel().version() < 6 {
                    return None;
                }
                let visible = toplevel.wl_surface().is_alive() && visible_windows.contains(&id);
                let suspended = !visible;
                if self.window_suspended_state.get(&id) == Some(&suspended) {
                    return None;
                }
                Some((id, toplevel.clone(), suspended))
            })
            .collect();

        for (id, toplevel, suspended) in candidates {
            toplevel.with_pending_state(|state| {
                if suspended {
                    state.states.set(xdg_toplevel::State::Suspended);
                } else {
                    state.states.unset(xdg_toplevel::State::Suspended);
                }
            });
            toplevel.send_pending_configure();
            self.window_suspended_state.insert(id, suspended);
        }
    }

    /// Apply a `ConfigureWindow` effect to the corresponding managed window, coalescing
    /// intermediate configures during interactive pointer resize so Wayland toplevels have at
    /// most one configure in flight and X11 windows are frame-coalesced.
    fn configure_window(
        &mut self,
        id: WindowId,
        rect: Rect,
        tiled: bool,
        fullscreen: bool,
        activated: bool,
    ) {
        let cfg = PendingConfigure {
            rect,
            tiled,
            fullscreen,
            activated,
        };
        if self.interactive_resize_active {
            let is_x11 = self
                .mapped_windows
                .get(&id)
                .is_some_and(ManagedWindow::is_x11);
            if is_x11 || self.in_flight_configures.contains_key(&id) {
                self.coalesced_configures.insert(id, cfg);
                return;
            }
        }
        self.send_window_configure(id, cfg);
    }

    /// Send a configure immediately to a Wayland `xdg_toplevel` or XWayland `X11Surface`.
    fn send_window_configure(&mut self, id: WindowId, cfg: PendingConfigure) {
        let Some(window) = self.mapped_windows.get(&id).cloned() else {
            return;
        };

        let host_monitor = self.core.monitor_for_window(id);
        let bounds = host_monitor
            .and_then(|mid| self.core.monitors.get(mid))
            .map(|m| m.workarea.clamp_min_one());

        let (scale_bits, transform) = host_monitor.and_then(|mid| self.outputs.get(&mid)).map_or(
            (0u64, Transform::Normal),
            |out| {
                (
                    out.current_scale().fractional_scale().to_bits(),
                    out.current_transform(),
                )
            },
        );
        let sync_key = (host_monitor, scale_bits, transform);
        let needs_output_sync = self.window_synced_output.get(&id) != Some(&sync_key);

        let clamped = cfg.rect.clamp_min_one();
        let (target_w, target_h) = if !cfg.tiled && !cfg.fullscreen {
            let (min_size, max_size) = window.size_hints();
            (
                xdg_shell::clamp_dim(clamped.width, min_size.w, max_size.w),
                xdg_shell::clamp_dim(clamped.height, min_size.h, max_size.h),
            )
        } else {
            (clamped.width, clamped.height)
        };

        match window {
            ManagedWindow::Wayland(toplevel) => {
                // Sync output membership, fractional scale, and v6 preferred buffer state only
                // when the host monitor, fractional scale, or output transform changed.
                if needs_output_sync {
                    self.sync_surface_output(toplevel.wl_surface(), host_monitor);
                    self.window_synced_output.insert(id, sync_key);
                }

                let supports_suspended = toplevel.xdg_toplevel().version() >= 6;
                let suspended =
                    supports_suspended && !self.is_surface_visible(toplevel.wl_surface());

                toplevel.with_pending_state(|state| {
                    state.size = Some((target_w, target_h).into());
                    state.bounds = bounds.map(|b| (b.width, b.height).into());
                    if state.decoration_mode.is_none() {
                        state.decoration_mode = Some(zxdg_toplevel_decoration_v1::Mode::ServerSide);
                    }
                    if cfg.tiled {
                        state.states.set(xdg_toplevel::State::TiledLeft);
                        state.states.set(xdg_toplevel::State::TiledRight);
                        state.states.set(xdg_toplevel::State::TiledTop);
                        state.states.set(xdg_toplevel::State::TiledBottom);
                    } else {
                        state.states.unset(xdg_toplevel::State::TiledLeft);
                        state.states.unset(xdg_toplevel::State::TiledRight);
                        state.states.unset(xdg_toplevel::State::TiledTop);
                        state.states.unset(xdg_toplevel::State::TiledBottom);
                    }
                    if cfg.fullscreen {
                        state.states.set(xdg_toplevel::State::Fullscreen);
                    } else {
                        state.states.unset(xdg_toplevel::State::Fullscreen);
                    }
                    if cfg.activated {
                        state.states.set(xdg_toplevel::State::Activated);
                    } else {
                        state.states.unset(xdg_toplevel::State::Activated);
                    }
                    if supports_suspended {
                        if suspended {
                            state.states.set(xdg_toplevel::State::Suspended);
                        } else {
                            state.states.unset(xdg_toplevel::State::Suspended);
                        }
                    }
                });

                let force_configure = !toplevel.is_initial_configure_sent()
                    || self
                        .pending_toplevels
                        .contains_key(&toplevel.wl_surface().id());
                let sent_serial = if force_configure {
                    Some(toplevel.send_configure())
                } else {
                    toplevel.send_pending_configure()
                };

                if supports_suspended {
                    self.window_suspended_state.insert(id, suspended);
                }

                if let Some(serial) = sent_serial {
                    self.unacked_configure_serial.insert(id, serial);
                    if self.interactive_resize_active {
                        self.in_flight_configures.insert(id, serial);
                    }
                }
                xdg_shell::update_reactive_popups(self, toplevel.wl_surface());
            }
            ManagedWindow::X11(x11) => {
                if needs_output_sync && let Some(surface) = x11.wl_surface() {
                    self.sync_surface_output(&surface, host_monitor);
                    self.window_synced_output.insert(id, sync_key);
                }

                // Pass global logical coordinates expanded by `_GTK_FRAME_EXTENTS` so X11 CSD
                // content aligns flush with the slot and X11 popups/menus anchor accurately.
                let content_rect = Rect::new(clamped.x, clamped.y, target_w, target_h);
                let x11_rect = xwayland::x11_configure_rect(content_rect, x11.frame_extents());
                if let Err(err) = x11.configure(x11_rect) {
                    warn!("failed to configure X11 window {}: {err}", x11.window_id());
                }
                if x11.is_fullscreen() != cfg.fullscreen
                    && let Err(err) = x11.set_fullscreen(cfg.fullscreen)
                {
                    warn!(
                        "failed to update X11 fullscreen state for {}: {err}",
                        x11.window_id()
                    );
                }
                if x11.is_activated() != cfg.activated
                    && let Err(err) = x11.set_activated(cfg.activated)
                {
                    warn!(
                        "failed to update X11 activated state for {}: {err}",
                        x11.window_id()
                    );
                }
                if cfg.activated
                    && x11.demands_attention()
                    && let Err(err) = x11.set_demands_attention(false)
                {
                    warn!(
                        "failed to clear X11 demands_attention state for {}: {err}",
                        x11.window_id()
                    );
                }
            }
        }
    }

    /// Handle client `xdg_surface.ack_configure`: clear in-flight tracking and send any
    /// coalesced interactive-resize configure waiting for this window.
    pub fn on_ack_configure(&mut self, surface: &WlSurface, configure: Configure) {
        let Configure::Toplevel(toplevel_cfg) = configure else {
            return;
        };
        let Some(&win_id) = self.surface_to_window.get(&surface.id()) else {
            return;
        };

        let acked_latest = self
            .unacked_configure_serial
            .get(&win_id)
            .is_some_and(|&sent| toplevel_cfg.serial >= sent);
        if acked_latest {
            self.unacked_configure_serial.remove(&win_id);
        }

        let acked_in_flight = self
            .in_flight_configures
            .get(&win_id)
            .is_some_and(|&sent| toplevel_cfg.serial >= sent);
        if acked_in_flight {
            self.in_flight_configures.remove(&win_id);
            if let Some(coalesced) = self.coalesced_configures.remove(&win_id) {
                self.send_window_configure(win_id, coalesced);
            }
        }
    }

    /// Flush all coalesced configures and clear in-flight tracking (called when an
    /// interactive resize gesture finishes or is cancelled).
    pub fn flush_coalesced_configures(&mut self) {
        self.in_flight_configures.clear();
        let pending: Vec<(WindowId, PendingConfigure)> =
            self.coalesced_configures.drain().collect();
        for (id, cfg) in pending {
            self.send_window_configure(id, cfg);
        }
    }

    /// Flush any frame-coalesced `ManagedWindow::X11` configures (called once per output frame
    /// tick during interactive resize so X11 windows receive at most one configure per frame).
    pub fn flush_x11_coalesced_configures(&mut self) {
        if self.coalesced_configures.is_empty() {
            return;
        }
        let x11_ids: Vec<WindowId> = self
            .coalesced_configures
            .keys()
            .copied()
            .filter(|id| {
                self.mapped_windows
                    .get(id)
                    .is_some_and(ManagedWindow::is_x11)
            })
            .collect();
        for id in x11_ids {
            if let Some(cfg) = self.coalesced_configures.remove(&id) {
                self.send_window_configure(id, cfg);
            }
        }
    }
}
