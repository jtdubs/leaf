//! Shell-level keyboard focus arbitration, surface visibility, and window geometry lookup.

use leaf_core::{InhibitIdleRule, LeafContent, MonitorId, Rect, WindowId};
use smithay::desktop::{self, PopupKind, WindowSurfaceType};
use smithay::output::Output;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, SERIAL_COUNTER, Serial};
use smithay::wayland::compositor;
use smithay::wayland::shell::wlr_layer::{KeyboardInteractivity, Layer as WlrLayer};
use smithay::wayland::shell::xdg::PopupSurface;
use smithay::xwayland::X11Surface;
use tracing::debug;

use crate::handlers::{foreign_toplevel, pointer_constraints, shortcuts_inhibit, xwayland};
use crate::state::{LeafState, ManagedWindow};

/// An active `xdg_popup` grab entry stored in [`ShellFocusArbiter::popup_grab_stack`].
#[derive(Debug, Clone)]
pub struct GrabbedPopup {
    pub popup: PopupSurface,
    pub serial: Serial,
}

/// Unified keyboard focus target bridging native Wayland surfaces and XWayland windows.
///
/// Routing X11 windows through `KeyboardFocusTarget::X11` ensures Smithay invokes
/// `KeyboardTarget<LeafState> for X11Surface`, which delivers `XSetInputFocus` / `WM_TAKE_FOCUS`
/// and schedules X11 focus release on `leave`.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyboardFocusTarget {
    Wayland(WlSurface),
    X11(Box<X11Surface>),
}

impl KeyboardFocusTarget {
    /// Return the underlying `WlSurface`, if currently associated.
    #[must_use]
    pub fn wl_surface(&self) -> Option<WlSurface> {
        match self {
            Self::Wayland(surface) => Some(surface.clone()),
            Self::X11(x11) => x11.wl_surface(),
        }
    }
}

/// Unified pointer focus target bridging native Wayland surfaces and XWayland windows.
///
/// Routing X11 windows through `PointerFocusTarget::X11` ensures Smithay invokes
/// `PointerTarget<LeafState>` and `DndFocus<LeafState>` for `X11Surface`, enabling
/// bidirectional Wayland <-> XWayland drag-and-drop via Smithay's `XWmDnd`.
#[derive(Debug, Clone, PartialEq)]
pub enum PointerFocusTarget {
    Wayland(WlSurface),
    X11(Box<X11Surface>),
}

impl PointerFocusTarget {
    /// Return the underlying `WlSurface`, if currently associated.
    #[must_use]
    pub fn wl_surface(&self) -> Option<WlSurface> {
        match self {
            Self::Wayland(surface) => Some(surface.clone()),
            Self::X11(x11) => x11.wl_surface(),
        }
    }
}

impl From<WlSurface> for PointerFocusTarget {
    fn from(surface: WlSurface) -> Self {
        Self::Wayland(surface)
    }
}

impl From<X11Surface> for PointerFocusTarget {
    fn from(surface: X11Surface) -> Self {
        Self::X11(Box::new(surface))
    }
}

/// Shell-level Wayland keyboard focus arbiter.
///
/// Priority order (highest first, matching `docs/architecture.md` Section 4):
/// 1. Active `ext-session-lock-v1` lock surface
/// 2. Active `xdg_popup` keyboard grab (top of `popup_grab_stack`)
/// 3. Highest-layer `wlr-layer-shell` surface with `Exclusive` interactivity
/// 4. Topmost alive, mapped X11 override-redirect window wanting keyboard focus
/// 5. Focused `wlr-layer-shell` surface with `OnDemand` interactivity
/// 6. `leaf-core`'s derived `focused_window`
#[derive(Debug, Clone, Default)]
pub struct ShellFocusArbiter {
    pub session_lock_surface: Option<WlSurface>,
    pub popup_grab_stack: Vec<GrabbedPopup>,
    pub exclusive_layer_surface: Option<WlSurface>,
    pub or_keyboard_focus_stack: Vec<X11Surface>,
    pub on_demand_layer_surface: Option<WlSurface>,
}

impl ShellFocusArbiter {
    /// Return the `WlSurface` of the topmost active grabbed `xdg_popup`, if any.
    #[must_use]
    pub fn top_popup_grab_surface(&self) -> Option<WlSurface> {
        self.popup_grab_stack
            .last()
            .map(|entry| entry.popup.wl_surface().clone())
    }

    /// Return the topmost alive X11 override-redirect window wanting keyboard focus whose
    /// `WlSurface` has already been associated by XWayland.
    ///
    /// Deferring focus until `wl_surface().is_some()` prevents `keyboard.set_focus` from
    /// entering the X11 target before its Wayland surface exists (which would skip
    /// `wl_keyboard.enter` on `surface_associated` because `current_focus() == target`).
    #[must_use]
    pub fn top_or_keyboard_focus(&self) -> Option<X11Surface> {
        self.or_keyboard_focus_stack
            .iter()
            .rev()
            .find(|w| w.alive() && w.wl_surface().is_some())
            .cloned()
    }

    /// Push (or promote to top) an X11 override-redirect window onto the OR keyboard focus stack.
    pub fn push_or_keyboard_focus(&mut self, window: X11Surface) {
        let xid = window.window_id();
        self.or_keyboard_focus_stack
            .retain(|w| w.window_id() != xid);
        self.or_keyboard_focus_stack.push(window);
    }

    /// Remove an X11 override-redirect window from the OR keyboard focus stack by XID.
    /// Returns `true` if a matching entry was removed.
    pub fn remove_or_keyboard_focus(&mut self, xid: u32) -> bool {
        let before = self.or_keyboard_focus_stack.len();
        self.or_keyboard_focus_stack
            .retain(|w| w.window_id() != xid);
        self.or_keyboard_focus_stack.len() != before
    }

    /// Clear both `on_demand_layer_surface` and `or_keyboard_focus_stack`.
    /// Returns `true` if either had an active target.
    pub fn clear_ephemeral_focus(&mut self) -> bool {
        let had_on_demand = self.on_demand_layer_surface.take().is_some();
        let had_or = !self.or_keyboard_focus_stack.is_empty();
        self.or_keyboard_focus_stack.clear();
        had_on_demand || had_or
    }

    /// Resolve the effective keyboard focus target from all shell tiers.
    #[must_use]
    pub fn resolve(
        &self,
        core_focused_target: Option<KeyboardFocusTarget>,
    ) -> Option<KeyboardFocusTarget> {
        self.session_lock_surface
            .clone()
            .or_else(|| self.top_popup_grab_surface())
            .or_else(|| self.exclusive_layer_surface.clone())
            .map(KeyboardFocusTarget::Wayland)
            .or_else(|| {
                self.top_or_keyboard_focus()
                    .map(|or| KeyboardFocusTarget::X11(Box::new(or)))
            })
            .or_else(|| {
                self.on_demand_layer_surface
                    .clone()
                    .map(KeyboardFocusTarget::Wayland)
            })
            .or(core_focused_target)
    }
}

impl LeafState {
    /// Dismiss all active `xdg_popup` grabs in LIFO (top-to-bottom) order, sending
    /// `xdg_popup.popup_done` to each alive popup, without calling `reevaluate_focus`.
    ///
    /// Returns `true` if at least one grab was dismissed.
    pub(crate) fn dismiss_popup_grabs_without_reevaluate(&mut self) -> bool {
        if self.focus_arbiter.popup_grab_stack.is_empty() {
            return false;
        }
        for entry in self.focus_arbiter.popup_grab_stack.drain(..).rev() {
            if entry.popup.alive() {
                entry.popup.send_popup_done();
            }
        }
        true
    }

    /// Dismiss all active `xdg_popup` grabs in LIFO order and re-evaluate keyboard focus
    /// if any grab was dismissed.
    pub fn dismiss_popup_grabs(&mut self) {
        if self.dismiss_popup_grabs_without_reevaluate() {
            self.reevaluate_focus();
        }
    }

    /// Dismiss all active `xdg_popup` grabs in LIFO order if the bottom grabbed popup is dead,
    /// has no resolvable root, or belongs to `root_surface`.
    pub fn dismiss_popup_grabs_for_root(&mut self, root_surface: &WlSurface) {
        let should_dismiss = self
            .focus_arbiter
            .popup_grab_stack
            .first()
            .is_some_and(|bottom| {
                !bottom.popup.alive()
                    || desktop::find_popup_root_surface(&PopupKind::Xdg(bottom.popup.clone()))
                        .ok()
                        .or_else(|| bottom.popup.get_parent_surface())
                        .is_none_or(|root| root == *root_surface)
            });
        if should_dismiss && self.dismiss_popup_grabs_without_reevaluate() {
            self.reevaluate_focus();
        }
    }

    /// Re-evaluate Wayland keyboard focus via [`ShellFocusArbiter`].
    pub fn reevaluate_focus(&mut self) {
        self.reconcile_session_lock();
        self.update_idle_inhibit_state();

        let target = if self.is_session_locked() {
            // Suppress all layer-shell & popup focus while locked; route keyboard to the
            // focused output's lock surface, falling back deterministically to any live lock
            // surface if the focused output lacks one (or `None` when none exist /
            // `LockedClientDied`).
            self.dismiss_popup_grabs_without_reevaluate();
            self.focus_arbiter.exclusive_layer_surface = None;
            self.focus_arbiter.or_keyboard_focus_stack.clear();
            self.focus_arbiter.on_demand_layer_surface = None;
            self.focus_arbiter.session_lock_surface = self
                .core
                .focused_monitor
                .and_then(|mid| self.outputs.get(&mid))
                .and_then(|output| self.lock_surface_for_output(output))
                .or_else(|| self.fallback_lock_surface())
                .map(|ls| ls.wl_surface().clone());
            self.focus_arbiter
                .session_lock_surface
                .clone()
                .map(KeyboardFocusTarget::Wayland)
        } else {
            self.focus_arbiter.session_lock_surface = None;
            self.focus_arbiter
                .popup_grab_stack
                .retain(|entry| entry.popup.alive());
            if let Some(bottom) = self.focus_arbiter.popup_grab_stack.first() {
                let root_visible =
                    desktop::find_popup_root_surface(&PopupKind::Xdg(bottom.popup.clone()))
                        .ok()
                        .or_else(|| bottom.popup.get_parent_surface())
                        .is_some_and(|root| self.is_surface_visible(&root));
                if !root_visible {
                    self.dismiss_popup_grabs_without_reevaluate();
                }
            }
            self.focus_arbiter.or_keyboard_focus_stack.retain(|w| {
                w.alive()
                    && xwayland::or_wants_focus(w)
                    && self
                        .override_redirect_windows
                        .iter()
                        .any(|or| or.window_id() == w.window_id())
            });
            self.sync_layer_focus_arbiter();

            let core_focused_target = self
                .core
                .derived_focused_window()
                .and_then(|wid| self.mapped_windows.get(&wid))
                .and_then(|window| match window {
                    ManagedWindow::Wayland(toplevel) => {
                        Some(KeyboardFocusTarget::Wayland(toplevel.wl_surface().clone()))
                    }
                    ManagedWindow::X11(x11) => x11
                        .wl_surface()
                        .is_some()
                        .then(|| KeyboardFocusTarget::X11(x11.clone())),
                });

            self.focus_arbiter.resolve(core_focused_target)
        };

        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };

        if keyboard.current_focus() != target {
            if !self.keybinds.is_in_repeat_dispatch() {
                self.cancel_keybind_repeat();
            }
            if let Some(KeyboardFocusTarget::X11(ref x11)) = target
                && x11.demands_attention()
            {
                let _ = x11.set_demands_attention(false);
            }
            debug!(
                "keyboard focus changed to {:?}",
                target
                    .as_ref()
                    .and_then(KeyboardFocusTarget::wl_surface)
                    .map(|s| s.id())
            );
            keyboard.set_focus(self, target, SERIAL_COUNTER.next_serial());
        }

        pointer_constraints::sync_pointer_constraint(self);
        shortcuts_inhibit::sync_shortcuts_inhibitor(self);
        foreign_toplevel::sync_foreign_toplevels(self);
        xwayland::sync_xwayland_primary_output(self);
    }

    /// Temporarily drop keyboard focus (sending `wl_keyboard::leave`) when an ungrabbed focused
    /// surface has pressed keys right before a potentially blocking DRM modeset.
    ///
    /// Returns `true` if keyboard focus was temporarily cleared (the caller should flush Wayland
    /// clients before entering the blocking DRM ioctl, then restore focus via
    /// [`Self::reevaluate_focus`] afterward). Cancelling client-side key repeat before a
    /// synchronous `ALLOW_MODESET` commit prevents a focused client (e.g. a terminal running
    /// `leafctl output toggle` on `Return` key-down) from repeating held keys while `libinput`
    /// key-release events wait behind the modeset.
    pub fn suspend_keyboard_focus_for_modeset(&mut self) -> bool {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return false;
        };
        if keyboard.is_grabbed()
            || keyboard.current_focus().is_none()
            || keyboard.pressed_keys().is_empty()
        {
            return false;
        }
        self.cancel_keybind_repeat();
        keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
        true
    }

    /// Notify `ext_idle_notifier_v1` listeners that user input activity occurred on the seat.
    pub fn notify_idle_activity(&mut self) {
        self.idle_notifier_state.notify_activity(&self.seat);
    }

    /// Returns `true` if `monitor_id` corresponds to a connected output whose DPMS mode is On.
    #[must_use]
    pub(super) fn is_monitor_powered_on(&self, monitor_id: MonitorId) -> bool {
        self.outputs
            .get(&monitor_id)
            .is_some_and(|output| self.is_output_powered_on(&output.name()))
    }

    /// Return `true` if `surface` (or its root surface, for subsurfaces) is currently alive and
    /// visible on an active, DPMS-powered-on output.
    #[must_use]
    pub fn is_surface_visible(&self, surface: &WlSurface) -> bool {
        if !surface.is_alive() {
            return false;
        }
        let root = root_surface_of(surface);
        if !root.is_alive() {
            return false;
        }

        if self.is_session_locked() {
            return self
                .monitor_for_lock_surface(&root)
                .is_some_and(|mid| self.is_monitor_powered_on(mid));
        }

        if let Some(&wid) = self.surface_to_window.get(&root.id()) {
            let Some(mid) = self.core.monitor_for_window(wid) else {
                return false;
            };
            if !self.is_monitor_powered_on(mid) {
                return false;
            }
            let Some(layout) = self.cached_layout(mid) else {
                return false;
            };
            if let Some((fs_wid, _)) = layout.fullscreen {
                return wid == fs_wid
                    || layout
                        .floating
                        .iter()
                        .any(|f| f.window_id == wid && f.above_fullscreen);
            }
            if let Some(monocle) = layout.monocle_window {
                return wid == monocle.window_id
                    || layout.floating.iter().any(|f| f.window_id == wid);
            }
            return layout
                .leaves
                .iter()
                .any(|leaf| leaf.content == LeafContent::Window(wid))
                || layout.floating.iter().any(|f| f.window_id == wid);
        }

        if let Some(x11) = self
            .override_redirect_windows
            .iter()
            .find(|x11| x11.alive() && x11.is_mapped() && x11.wl_surface().as_ref() == Some(&root))
        {
            let geo = x11.last_configure();
            let x11_rect = Rect::new(geo.loc.x, geo.loc.y, geo.size.w.max(1), geo.size.h.max(1));
            return self.outputs.iter().any(|(&mid, output)| {
                self.is_output_powered_on(&output.name())
                    && self.core.monitors.get(mid).is_some_and(|m| {
                        x11_rect.x < m.geometry.right()
                            && x11_rect.right() > m.geometry.x
                            && x11_rect.y < m.geometry.bottom()
                            && x11_rect.bottom() > m.geometry.y
                    })
            });
        }

        self.outputs.values().any(|output| {
            if !self.is_output_powered_on(&output.name()) {
                return false;
            }
            let map = desktop::layer_map_for_output(output);
            map.layers().any(|layer| layer.wl_surface() == &root)
        })
    }

    /// Compute whether `ext_idle_notifier_v1` should currently be inhibited across
    /// `zwp_idle_inhibit_manager_v1` surfaces, D-Bus `org.freedesktop.ScreenSaver` inhibitors
    /// (suppressed while session-locked), and per-window `inhibit-idle` rules.
    #[must_use]
    pub fn compute_idle_inhibited(&self) -> bool {
        let protocol_inhibited = self
            .idle_inhibiting_surfaces
            .values()
            .any(|(s, count)| s.is_alive() && *count > 0 && self.is_surface_visible(s));
        let locked = self.is_session_locked();

        if protocol_inhibited || (self.dbus_screensaver_inhibited && !locked) {
            return true;
        }

        let focused_wid = self.core.derived_focused_window();
        self.core.windows.iter().any(|(wid, win)| {
            if !win.is_active() {
                return false;
            }
            let Some(rule) = win.inhibit_idle else {
                return false;
            };
            match rule {
                InhibitIdleRule::None => false,
                InhibitIdleRule::Open => !locked,
                InhibitIdleRule::Visible => self
                    .mapped_windows
                    .get(&wid)
                    .and_then(ManagedWindow::wl_surface)
                    .is_some_and(|s| self.is_surface_visible(&s)),
                InhibitIdleRule::Focus => {
                    focused_wid == Some(wid)
                        && self
                            .mapped_windows
                            .get(&wid)
                            .and_then(ManagedWindow::wl_surface)
                            .is_some_and(|s| self.is_surface_visible(&s))
                }
                InhibitIdleRule::Fullscreen => {
                    win.workspace
                        .and_then(|ws_id| self.core.workspaces.get(ws_id))
                        .is_some_and(|ws| ws.fullscreen == Some(wid))
                        && self
                            .mapped_windows
                            .get(&wid)
                            .and_then(ManagedWindow::wl_surface)
                            .is_some_and(|s| self.is_surface_visible(&s))
                }
            }
        })
    }

    /// Reconcile `ext_idle_notifier_v1` inhibition state against live, visible protocol-level
    /// `zwp_idle_inhibit_manager_v1` surfaces, D-Bus `org.freedesktop.ScreenSaver` inhibitors,
    /// and per-window `inhibit-idle` rules.
    pub fn update_idle_inhibit_state(&mut self) {
        self.idle_inhibiting_surfaces
            .retain(|_, (s, count)| s.is_alive() && *count > 0);
        let inhibited = self.compute_idle_inhibited();
        self.idle_notifier_state.set_is_inhibited(inhibited);
    }

    /// Keep `focus_arbiter.exclusive_layer_surface` (highest `Overlay` → `Top` layer surface
    /// with `KeyboardInteractivity::Exclusive`, preferring the focused monitor and falling back
    /// deterministically across other outputs with `Overlay` before `Top`) and
    /// `focus_arbiter.on_demand_layer_surface` valid against current `LayerMap` state.
    fn sync_layer_focus_arbiter(&mut self) {
        let find_exclusive_on_output = |output: &Output, layer_kind: WlrLayer| {
            let map = desktop::layer_map_for_output(output);
            for layer in map.layers_on(layer_kind).rev() {
                if layer.wl_surface().alive()
                    && layer.cached_state().keyboard_interactivity
                        == KeyboardInteractivity::Exclusive
                {
                    return Some(layer.wl_surface().clone());
                }
            }
            None
        };

        let mut exclusive = self
            .core
            .focused_monitor
            .and_then(|mid| self.outputs.get(&mid))
            .and_then(|output| {
                find_exclusive_on_output(output, WlrLayer::Overlay)
                    .or_else(|| find_exclusive_on_output(output, WlrLayer::Top))
            });

        if exclusive.is_none() {
            let mut other_outputs: Vec<_> = self
                .outputs
                .iter()
                .filter(|&(&mid, _)| Some(mid) != self.core.focused_monitor)
                .map(|(_, output)| output)
                .collect();
            other_outputs.sort_by_key(|a| a.name());
            'outer: for layer_kind in [WlrLayer::Overlay, WlrLayer::Top] {
                for output in &other_outputs {
                    if let Some(surface) = find_exclusive_on_output(output, layer_kind) {
                        exclusive = Some(surface);
                        break 'outer;
                    }
                }
            }
        }
        self.focus_arbiter.exclusive_layer_surface = exclusive;

        if let Some(ref on_demand) = self.focus_arbiter.on_demand_layer_surface {
            let still_valid = on_demand.alive()
                && self.outputs.values().any(|output| {
                    let map = desktop::layer_map_for_output(output);
                    map.layers().any(|layer| {
                        layer.wl_surface() == on_demand
                            && layer.cached_state().keyboard_interactivity
                                == KeyboardInteractivity::OnDemand
                    })
                });
            if !still_valid {
                self.focus_arbiter.on_demand_layer_surface = None;
            }
        }
    }

    /// Resolve the host [`MonitorId`] and global logical content [`Rect`] for a managed window
    /// using consistent `fullscreen > monocle > floating > tiled` precedence.
    #[must_use]
    pub fn window_content_rect(&self, win_id: WindowId) -> Option<(MonitorId, Rect)> {
        let mid = self.core.monitor_for_window(win_id)?;
        let layout = self.cached_layout(mid)?;

        if let Some((fs_wid, fs_rect)) = layout.fullscreen
            && fs_wid == win_id
        {
            return Some((mid, fs_rect));
        }
        if let Some(monocle) = layout.monocle_window
            && monocle.window_id == win_id
        {
            return Some((mid, monocle.content_rect));
        }
        if let Some(fl) = layout.floating.iter().find(|f| f.window_id == win_id) {
            return Some((mid, fl.content_rect));
        }
        layout
            .leaves
            .iter()
            .find(|leaf| leaf.content == LeafContent::Window(win_id))
            .map(|leaf| (mid, leaf.content_rect))
    }

    /// Look up the full monitor geometry and window/layer content rect (in global logical coords)
    /// for a managed toplevel or layer surface, used to constrain `xdg_popup` positioners against
    /// the full monitor `geometry` rather than the parent's tiled slot.
    #[must_use]
    pub fn monitor_and_window_rect_for_surface(&self, surface: &WlSurface) -> Option<(Rect, Rect)> {
        if let Some(&win_id) = self.surface_to_window.get(&surface.id()) {
            if let Some((mid, content_rect)) = self.window_content_rect(win_id) {
                let monitor = self.core.monitors.get(mid)?;
                return Some((monitor.geometry, content_rect));
            }
            let mid = self.core.monitor_for_window(win_id)?;
            let monitor = self.core.monitors.get(mid)?;
            return Some((monitor.geometry, monitor.workarea));
        }

        for (&mid, output) in &self.outputs {
            let map = desktop::layer_map_for_output(output);
            if let Some(layer) = map.layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
                && let Some(geo) = map.layer_geometry(layer)
                && let Some(monitor) = self.core.monitors.get(mid)
            {
                let layer_rect = Rect::new(
                    monitor.geometry.x + geo.loc.x,
                    monitor.geometry.y + geo.loc.y,
                    geo.size.w.max(1),
                    geo.size.h.max(1),
                );
                return Some((monitor.geometry, layer_rect));
            }
        }

        None
    }
}

/// Walk up subsurface parents to find the root `WlSurface`.
#[must_use]
pub fn root_surface_of(surface: &WlSurface) -> WlSurface {
    let mut cur = surface.clone();
    while let Some(parent) = compositor::get_parent(&cur) {
        cur = parent;
    }
    cur
}
