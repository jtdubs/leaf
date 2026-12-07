//! Shell-level keyboard focus arbitration, surface visibility, and window geometry lookup.

use leaf_core::{LeafContent, MonitorId, Rect, WindowId, compute_layout};
use smithay::desktop::{self, WindowSurfaceType};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, SERIAL_COUNTER};
use smithay::wayland::compositor;
use smithay::wayland::shell::wlr_layer::{KeyboardInteractivity, Layer as WlrLayer};
use smithay::xwayland::X11Surface;
use tracing::debug;

use crate::handlers::pointer_constraints;
use crate::state::{LeafState, ManagedWindow};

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

/// Shell-level Wayland keyboard focus arbiter.
///
/// Priority order (highest first, matching `docs/architecture.md` Section 4):
/// 1. Active `ext-session-lock-v1` lock surface
/// 2. Active `xdg_popup` keyboard grab
/// 3. Highest-layer `wlr-layer-shell` surface with `Exclusive` interactivity
/// 4. Focused `wlr-layer-shell` surface with `OnDemand` interactivity
/// 5. `leaf-core`'s derived `focused_window`
#[derive(Debug, Clone, Default)]
pub struct ShellFocusArbiter {
    pub session_lock_surface: Option<WlSurface>,
    pub popup_grab_surface: Option<WlSurface>,
    pub exclusive_layer_surface: Option<WlSurface>,
    pub on_demand_layer_surface: Option<WlSurface>,
}

impl ShellFocusArbiter {
    /// Resolve the effective keyboard focus target from all shell tiers.
    #[must_use]
    pub fn resolve(
        &self,
        core_focused_target: Option<KeyboardFocusTarget>,
    ) -> Option<KeyboardFocusTarget> {
        self.session_lock_surface
            .clone()
            .or_else(|| self.popup_grab_surface.clone())
            .or_else(|| self.exclusive_layer_surface.clone())
            .or_else(|| self.on_demand_layer_surface.clone())
            .map(KeyboardFocusTarget::Wayland)
            .or(core_focused_target)
    }
}

impl LeafState {
    /// Re-evaluate Wayland keyboard focus via [`ShellFocusArbiter`].
    pub fn reevaluate_focus(&mut self) {
        self.reconcile_session_lock();
        self.update_idle_inhibit_state();

        let target = if self.is_session_locked() {
            // Suppress all layer-shell & popup focus while locked; route keyboard strictly to
            // the focused output's lock surface (or `None` when missing / `LockedClientDied`).
            self.focus_arbiter.popup_grab_surface = None;
            self.focus_arbiter.exclusive_layer_surface = None;
            self.focus_arbiter.on_demand_layer_surface = None;
            self.focus_arbiter.session_lock_surface = self
                .core
                .focused_monitor
                .and_then(|mid| self.outputs.get(&mid))
                .and_then(|output| self.lock_surface_for_output(output))
                .map(|ls| ls.wl_surface().clone());
            self.focus_arbiter
                .session_lock_surface
                .clone()
                .map(KeyboardFocusTarget::Wayland)
        } else {
            self.focus_arbiter.session_lock_surface = None;
            if let Some(ref popup_surface) = self.focus_arbiter.popup_grab_surface {
                let still_valid = popup_surface.alive()
                    && self
                        .popups
                        .find_popup(popup_surface)
                        .and_then(|popup| desktop::find_popup_root_surface(&popup).ok())
                        .is_some_and(|root| self.is_surface_visible(&root));
                if !still_valid {
                    self.focus_arbiter.popup_grab_surface = None;
                }
            }
            self.sync_layer_focus_arbiter();

            let core_focused_target = self
                .core
                .derived_focused_window()
                .and_then(|wid| self.mapped_windows.get(&wid))
                .map(|window| match window {
                    ManagedWindow::Wayland(toplevel) => {
                        KeyboardFocusTarget::Wayland(toplevel.wl_surface().clone())
                    }
                    ManagedWindow::X11(x11) => KeyboardFocusTarget::X11(x11.clone()),
                });

            self.focus_arbiter.resolve(core_focused_target)
        };

        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };

        if keyboard.current_focus() != target {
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
    }

    /// Notify `ext_idle_notifier_v1` listeners that user input activity occurred on the seat.
    pub fn notify_idle_activity(&mut self) {
        self.idle_notifier_state.notify_activity(&self.seat);
    }

    /// Return `true` if `surface` (or its root surface, for subsurfaces) is currently alive and
    /// visible on an active output.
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
            return self.monitor_for_lock_surface(&root).is_some();
        }

        if let Some(&wid) = self.surface_to_window.get(&root.id()) {
            let Some(win) = self.core.windows.get(wid) else {
                return false;
            };
            let Some(mid) = self.core.monitor_for_workspace(win.workspace) else {
                return false;
            };
            let Some(layout) = compute_layout(&self.core, mid) else {
                return false;
            };
            if let Some((fs_wid, _)) = layout.fullscreen {
                return wid == fs_wid
                    || layout
                        .floating
                        .iter()
                        .any(|f| f.window_id == wid && f.above_fullscreen);
            }
            if let Some((monocle_wid, _)) = layout.monocle_window {
                return wid == monocle_wid || layout.floating.iter().any(|f| f.window_id == wid);
            }
            return layout
                .leaves
                .iter()
                .any(|leaf| leaf.content == LeafContent::Window(wid))
                || layout.floating.iter().any(|f| f.window_id == wid);
        }

        if self
            .override_redirect_windows
            .iter()
            .any(|x11| x11.alive() && x11.is_mapped() && x11.wl_surface().as_ref() == Some(&root))
        {
            return true;
        }

        self.outputs.values().any(|output| {
            let map = desktop::layer_map_for_output(output);
            map.layers().any(|layer| layer.wl_surface() == &root)
        })
    }

    /// Reconcile `ext_idle_notifier_v1` inhibition state against live, visible inhibiting surfaces.
    pub fn update_idle_inhibit_state(&mut self) {
        self.idle_inhibiting_surfaces.retain(Resource::is_alive);
        let inhibited = self
            .idle_inhibiting_surfaces
            .iter()
            .any(|s| self.is_surface_visible(s));
        self.idle_notifier_state.set_is_inhibited(inhibited);
    }

    /// Keep `focus_arbiter.exclusive_layer_surface` (highest `Overlay` → `Top` layer surface
    /// with `KeyboardInteractivity::Exclusive` on the focused monitor) and
    /// `focus_arbiter.on_demand_layer_surface` valid against current `LayerMap` state.
    fn sync_layer_focus_arbiter(&mut self) {
        let exclusive = self
            .core
            .focused_monitor
            .and_then(|mid| self.outputs.get(&mid))
            .and_then(|output| {
                let map = desktop::layer_map_for_output(output);
                for layer_kind in [WlrLayer::Overlay, WlrLayer::Top] {
                    for layer in map.layers_on(layer_kind).rev() {
                        if layer.wl_surface().alive()
                            && layer.cached_state().keyboard_interactivity
                                == KeyboardInteractivity::Exclusive
                        {
                            return Some(layer.wl_surface().clone());
                        }
                    }
                }
                None
            });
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
        let win = self.core.windows.get(win_id)?;
        let mid = self.core.monitor_for_workspace(win.workspace)?;
        let layout = compute_layout(&self.core, mid)?;

        if let Some((fs_wid, fs_rect)) = layout.fullscreen
            && fs_wid == win_id
        {
            return Some((mid, fs_rect));
        }
        if let Some((monocle_wid, monocle_rect)) = layout.monocle_window
            && monocle_wid == win_id
        {
            return Some((mid, monocle_rect));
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
            let win = self.core.windows.get(win_id)?;
            let mid = self.core.monitor_for_workspace(win.workspace)?;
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
