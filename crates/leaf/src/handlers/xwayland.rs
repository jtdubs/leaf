//! XWayland server lifecycle, `xwayland-shell-v1`, `X11Wm` (`XwmHandler`),
//! override-redirect popup tracking, and bidirectional X11 <-> Wayland selection sync.

use std::os::unix::io::OwnedFd;
use std::process::Stdio;
use std::time::Duration;
use std::{io, iter};

use calloop::timer::{TimeoutAction, Timer};
use leaf_core::{CoreAction, CoreEvent, NodeSelector, Rect, WindowId, WindowMeta, WindowType};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle};
use smithay::wayland::compositor::CompositorHandler;
use smithay::wayland::selection::{SelectionTarget, data_device, primary_selection};
use smithay::wayland::xwayland_shell::{XWaylandShellHandler, XWaylandShellState};
use smithay::xwayland::xwm::{
    Reorder, ResizeEdge as X11ResizeEdge, WmWindowProperty, WmWindowType, XwmId,
};
use smithay::xwayland::{X11Surface, X11Wm, XWayland, XWaylandEvent, XwmHandler};
use tracing::{debug, error, info, warn};

use crate::config_reload;
use crate::handlers::pointer_constraints;
use crate::input::pointer::{self, PointerGrab};
use crate::state::{KeyboardFocusTarget, LeafState, ManagedWindow};

/// Maximum consecutive XWayland crash-respawns before giving up until a clean startup.
const MAX_XWAYLAND_RESPAWN_ATTEMPTS: u32 = 5;

/// Delay before respawning XWayland after an unexpected exit.
const XWAYLAND_RESPAWN_DELAY: Duration = Duration::from_millis(500);

/// Explicit lifecycle state for the rootless XWayland process, ensuring at most one spawn or
/// respawn timer is ever in flight at a time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum XWaylandStatus {
    /// No XWayland process or respawn timer is active.
    #[default]
    Stopped,
    /// `XWayland::spawn` has been launched and is awaiting `XWaylandEvent::Ready`.
    Starting,
    /// `X11Wm` is attached and servicing X11 clients.
    Running,
    /// A delayed respawn timer is armed on `calloop`.
    RespawnScheduled,
}

/// Normalized X11 window properties extracted from an [`X11Surface`] (or synthetic test input).
#[derive(Debug, Clone, Default)]
pub struct X11MetaInput<'a> {
    pub class: Option<&'a str>,
    pub instance: Option<&'a str>,
    pub title: Option<&'a str>,
    pub role: Option<&'a str>,
    pub wm_window_type: Option<WmWindowType>,
    pub is_modal: bool,
    pub transient_for: Option<WindowId>,
    pub is_fixed_size: bool,
}

/// Map X11 `_NET_WM_WINDOW_TYPE` plus modal/transient/fixed-size hints to `leaf-core`'s
/// protocol-agnostic [`WindowType`].
#[must_use]
pub fn map_x11_window_type(
    wm_type: Option<WmWindowType>,
    is_modal: bool,
    has_transient_parent: bool,
    is_fixed_size: bool,
) -> WindowType {
    match wm_type {
        Some(WmWindowType::Dialog) => WindowType::Dialog,
        Some(WmWindowType::Utility) => WindowType::Utility,
        Some(
            WmWindowType::PopupMenu
            | WmWindowType::DropdownMenu
            | WmWindowType::Tooltip
            | WmWindowType::Combo
            | WmWindowType::Menu
            | WmWindowType::Notification
            | WmWindowType::Dnd,
        ) => WindowType::Popup,
        Some(WmWindowType::Splash) => WindowType::Splash,
        Some(WmWindowType::Toolbar) => WindowType::Toolbar,
        Some(WmWindowType::Normal | WmWindowType::Desktop | WmWindowType::Dock) | None => {
            if is_modal || has_transient_parent || is_fixed_size {
                WindowType::Dialog
            } else {
                WindowType::Normal
            }
        }
    }
}

/// Build a protocol-agnostic [`WindowMeta`] for an X11 window (`is_xwayland: true`),
/// normalizing empty strings to `None`.
#[must_use]
pub fn build_x11_window_meta(input: &X11MetaInput<'_>) -> WindowMeta {
    let non_empty = |s: Option<&str>| s.filter(|v| !v.is_empty()).map(str::to_owned);
    let window_type = map_x11_window_type(
        input.wm_window_type,
        input.is_modal,
        input.transient_for.is_some(),
        input.is_fixed_size,
    );

    WindowMeta {
        app_id: non_empty(input.class),
        instance: non_empty(input.instance),
        title: non_empty(input.title),
        role: non_empty(input.role),
        window_type,
        transient_for: input.transient_for,
        is_xwayland: true,
    }
}

/// Extract [`WindowMeta`] from a live [`X11Surface`].
#[must_use]
pub fn extract_x11_window_meta(state: &LeafState, surface: &X11Surface) -> WindowMeta {
    let class = surface.class();
    let instance = surface.instance();
    let title = surface.title();
    let transient_for = surface
        .is_transient_for()
        .and_then(|xid| state.x11_window_to_window.get(&xid).copied());

    let is_fixed_size = match (surface.min_size(), surface.max_size()) {
        (Some(min), Some(max)) => min.w > 0 && min.h > 0 && min == max,
        _ => false,
    };

    build_x11_window_meta(&X11MetaInput {
        class: Some(class.as_str()),
        instance: Some(instance.as_str()),
        title: Some(title.as_str()),
        // Smithay's `X11Surface` does not currently expose `WM_WINDOW_ROLE`.
        role: None,
        wm_window_type: surface.window_type(),
        is_modal: surface.is_modal(),
        transient_for,
        is_fixed_size,
    })
}

/// Convert an incoming global X11 content `ConfigureRequest` `(x, y, w, h)` into a
/// workspace-local `leaf-core` floating frame [`Rect`] relative to `workarea` with `border_width`.
#[must_use]
pub fn x11_configure_request_to_local_floating_rect(
    current_local_frame: Rect,
    workarea: Rect,
    border_width: i32,
    x: Option<i32>,
    y: Option<i32>,
    w: Option<u32>,
    h: Option<u32>,
) -> Rect {
    let border = border_width.max(0);
    let local_x = x.map_or(current_local_frame.x, |gx| gx - workarea.x - border);
    let local_y = y.map_or(current_local_frame.y, |gy| gy - workarea.y - border);
    let frame_w = w.map_or(current_local_frame.width, |gw| {
        i32::try_from(gw)
            .unwrap_or(i32::MAX)
            .max(1)
            .saturating_add(border.saturating_mul(2))
    });
    let frame_h = h.map_or(current_local_frame.height, |gh| {
        i32::try_from(gh)
            .unwrap_or(i32::MAX)
            .max(1)
            .saturating_add(border.saturating_mul(2))
    });
    Rect::new(local_x, local_y, frame_w, frame_h)
}

/// Eagerly spawn `/usr/bin/Xwayland` in rootless mode and attach its readiness source to
/// `state.loop_handle`. Returns the synchronously allocated X11 display number (e.g. `0` for `:0`).
pub fn start_xwayland(state: &mut LeafState) -> io::Result<u32> {
    match state.xwayland_status {
        XWaylandStatus::Starting | XWaylandStatus::Running => {
            if let Some(display) = state.xwayland_display {
                return Ok(display);
            }
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "XWayland is already starting or running",
            ));
        }
        XWaylandStatus::Stopped | XWaylandStatus::RespawnScheduled => {}
    }

    state.xwayland_status = XWaylandStatus::Starting;
    let (xwayland, client) = match XWayland::spawn(
        &state.display_handle,
        None,
        iter::empty::<(String, String)>(),
        iter::empty::<String>(),
        true,
        Stdio::null(),
        Stdio::null(),
        |_| (),
    ) {
        Ok(res) => res,
        Err(err) => {
            state.xwayland_status = XWaylandStatus::Stopped;
            return Err(err);
        }
    };

    let display_number = xwayland.display_number();
    state.xwayland_display = Some(display_number);
    state.xwayland_client = Some(client.clone());

    let display_handle = state.display_handle.clone();
    if let Err(err) = state
        .loop_handle
        .insert_source(xwayland, move |event, _, data| match event {
            XWaylandEvent::Ready {
                x11_socket,
                display_number,
            } => {
                data.xwayland_respawn_attempts = 0;
                data.xwayland_display = Some(display_number);
                data.xwayland_client = Some(client.clone());

                // Keep XWayland in 1.0 logical coordinate space so multi-output HiDPI
                // (`scale 1.5` / `scale 2`) and `leaf-core` global logical coordinates match 1:1.
                data.client_compositor_state(&client).set_client_scale(1.0);

                match X11Wm::start_wm(
                    data.loop_handle.clone(),
                    &display_handle,
                    x11_socket,
                    client.clone(),
                ) {
                    Ok(wm) => {
                        data.xwm = Some(wm);
                        data.xwayland_status = XWaylandStatus::Running;
                        info!("XWayland ready on DISPLAY=:{display_number}");
                        config_reload::export_session_environment(data);
                    }
                    Err(err) => {
                        error!("failed to attach X11Wm to XWayland :{display_number}: {err}");
                        cleanup_xwayland_state(data);
                        if data.xwayland_enabled && data.running {
                            schedule_xwayland_respawn(data);
                        }
                    }
                }
            }
            XWaylandEvent::Error => {
                warn!("XWayland exited with error on startup");
                cleanup_xwayland_state(data);
                if data.xwayland_enabled && data.running {
                    schedule_xwayland_respawn(data);
                }
            }
        })
    {
        cleanup_xwayland_state(state);
        return Err(io::Error::other(format!(
            "failed to register XWayland source: {err}"
        )));
    }

    info!("spawned XWayland on DISPLAY=:{display_number} (waiting for Ready)");
    Ok(display_number)
}

/// Remove all XWayland runtime state and cleanly unmap any managed X11 windows from `leaf-core`.
fn cleanup_xwayland_state(state: &mut LeafState) {
    state.xwm = None;
    state.xwayland_display = None;
    state.xwayland_client = None;
    state.xwayland_status = XWaylandStatus::Stopped;
    state.override_redirect_windows.clear();

    let x11_windows: Vec<(u32, WindowId)> = state.x11_window_to_window.drain().collect();
    for (_xid, win_id) in x11_windows {
        state.cleanup_unmapped_window(win_id);
    }
    request_redraw_all(state);
}

/// Schedule a delayed XWayland respawn after an unexpected crash/disconnect.
fn schedule_xwayland_respawn(state: &mut LeafState) {
    if state.xwayland_status != XWaylandStatus::Stopped {
        return;
    }

    state.xwayland_respawn_attempts = state.xwayland_respawn_attempts.saturating_add(1);
    if state.xwayland_respawn_attempts > MAX_XWAYLAND_RESPAWN_ATTEMPTS {
        error!(
            "XWayland crashed {} times consecutively; disabling automatic respawn",
            state.xwayland_respawn_attempts
        );
        return;
    }

    let attempt = state.xwayland_respawn_attempts;
    warn!(
        "scheduling XWayland respawn (attempt {attempt}/{MAX_XWAYLAND_RESPAWN_ATTEMPTS}) in {}ms",
        XWAYLAND_RESPAWN_DELAY.as_millis()
    );
    state.xwayland_status = XWaylandStatus::RespawnScheduled;
    if let Err(err) = state.loop_handle.insert_source(
        Timer::from_duration(XWAYLAND_RESPAWN_DELAY),
        |_, _, data| {
            if data.xwayland_status != XWaylandStatus::RespawnScheduled {
                return TimeoutAction::Drop;
            }
            data.xwayland_status = XWaylandStatus::Stopped;
            if data.xwayland_enabled
                && data.running
                && data.xwm.is_none()
                && let Err(err) = start_xwayland(data)
            {
                warn!("XWayland respawn failed: {err}");
                schedule_xwayland_respawn(data);
            }
            TimeoutAction::Drop
        },
    ) {
        state.xwayland_status = XWaylandStatus::Stopped;
        warn!("failed to schedule XWayland respawn timer: {err}");
    }
}

fn request_redraw_all(state: &mut LeafState) {
    for mid in state.outputs.keys().copied().collect::<Vec<_>>() {
        state.redraw_requested.insert(mid);
    }
}

fn unmap_managed_x11_window(state: &mut LeafState, x11_window_id: u32) {
    if let Some(win_id) = state.x11_window_to_window.remove(&x11_window_id) {
        state.cleanup_unmapped_window(win_id);
    }
}

fn current_window_slot_rect(state: &LeafState, win_id: WindowId) -> Option<Rect> {
    state.window_content_rect(win_id).map(|(_, rect)| rect)
}

impl XWaylandShellHandler for LeafState {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell_state
    }

    fn surface_associated(&mut self, _xwm: XwmId, wl_surface: WlSurface, surface: X11Surface) {
        if surface.is_override_redirect() {
            let geo = surface.last_configure();
            let mon = pointer::monitor_at(
                self,
                Point::from((f64::from(geo.loc.x), f64::from(geo.loc.y))),
            );
            self.sync_surface_output(&wl_surface, mon);
            request_redraw_all(self);
            return;
        }

        if let Some(&win_id) = self.x11_window_to_window.get(&surface.window_id()) {
            self.surface_to_window.retain(|_, &mut w| w != win_id);
            self.surface_to_window.insert(wl_surface.id(), win_id);

            let host_monitor = self
                .core
                .windows
                .get(win_id)
                .and_then(|w| w.workspace)
                .and_then(|ws| self.core.monitor_for_workspace(ws));
            self.sync_surface_output(&wl_surface, host_monitor);
            self.reevaluate_focus();

            if let Some(mid) = host_monitor {
                self.redraw_requested.insert(mid);
            } else {
                request_redraw_all(self);
            }
        }
    }
}

impl XwmHandler for LeafState {
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.xwm
            .as_mut()
            .expect("X11Wm must be present while dispatching XwmHandler")
    }

    fn new_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn new_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if window.is_override_redirect() {
            return;
        }

        let xid = window.window_id();
        if let Err(err) = window.set_mapped(true) {
            warn!("failed to map X11 window {xid}: {err}");
            return;
        }

        if let Some(&existing_id) = self.x11_window_to_window.get(&xid) {
            if let Some(rect) = current_window_slot_rect(self, existing_id) {
                let _ = window.configure(Rectangle::new(
                    (rect.x, rect.y).into(),
                    (rect.width, rect.height).into(),
                ));
            }
            return;
        }

        let meta = extract_x11_window_meta(self, &window);
        debug!(
            xid,
            app_id = ?meta.app_id,
            instance = ?meta.instance,
            title = ?meta.title,
            window_type = ?meta.window_type,
            "mapping managed X11 window"
        );

        let (win_id, pending_effects) = self.core.on_window_pending(meta);
        self.solid_elements.prune_stale_receptacles(&self.core);
        self.mapped_windows
            .insert(win_id, ManagedWindow::X11(Box::new(window.clone())));
        self.x11_window_to_window.insert(xid, win_id);
        if let Some(wl_surface) = window.wl_surface() {
            self.surface_to_window.insert(wl_surface.id(), win_id);
        }
        self.execute_effects(pending_effects);
        self.apply_core_event(CoreEvent::WindowActivated { window_id: win_id });
        if window.hints().is_some_and(|h| h.urgent) {
            self.apply_core_event(CoreEvent::WindowUrgencyChanged {
                window_id: win_id,
                urgent: true,
            });
        }

        // Honor initial `_NET_WM_STATE_FULLSCREEN` if requested before map.
        if window.is_fullscreen() {
            let already_fs = self
                .core
                .windows
                .get(win_id)
                .and_then(|w| w.workspace)
                .and_then(|ws| self.core.workspaces.get(ws))
                .is_some_and(|ws| ws.fullscreen == Some(win_id));
            if !already_fs {
                let _ = self.apply_core_action(CoreAction::ToggleFullscreen {
                    target: Some(NodeSelector::Window(win_id)),
                });
            }
        }
    }

    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let xid = window.window_id();
        if !self
            .override_redirect_windows
            .iter()
            .any(|w| w.window_id() == xid)
        {
            self.override_redirect_windows.push(window.clone());
        }
        if let Some(wl_surface) = window.wl_surface() {
            let geo = window.last_configure();
            let mon = pointer::monitor_at(
                self,
                Point::from((f64::from(geo.loc.x), f64::from(geo.loc.y))),
            );
            self.sync_surface_output(&wl_surface, mon);
        }
        request_redraw_all(self);
    }

    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let xid = window.window_id();
        if window.is_override_redirect() {
            self.override_redirect_windows
                .retain(|w| w.window_id() != xid);
            request_redraw_all(self);
            return;
        }

        let _ = window.set_mapped(false);
        unmap_managed_x11_window(self, xid);
    }

    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let xid = window.window_id();
        let before_or = self.override_redirect_windows.len();
        self.override_redirect_windows
            .retain(|w| w.window_id() != xid);
        if self.override_redirect_windows.len() != before_or {
            request_redraw_all(self);
        }
        unmap_managed_x11_window(self, xid);
    }

    fn configure_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        let xid = window.window_id();
        if let Some(&win_id) = self.x11_window_to_window.get(&xid) {
            let is_floating = self
                .core
                .windows
                .get(win_id)
                .is_some_and(|win| win.floating);

            if is_floating {
                let current_local = self
                    .core
                    .windows
                    .get(win_id)
                    .map(|win| win.floating_rect)
                    .unwrap_or_else(|| {
                        let g = window.last_configure();
                        Rect::new(g.loc.x, g.loc.y, g.size.w.max(1), g.size.h.max(1))
                    });
                let workarea = self
                    .core
                    .windows
                    .get(win_id)
                    .and_then(|win| win.workspace)
                    .and_then(|ws| self.core.monitor_for_workspace(ws))
                    .and_then(|mid| self.core.monitors.get(mid))
                    .map(|m| m.workarea);
                let border = self.core.config.border_width.max(0);
                let new_rect = match workarea {
                    Some(workarea) => x11_configure_request_to_local_floating_rect(
                        current_local,
                        workarea,
                        border,
                        x,
                        y,
                        w,
                        h,
                    ),
                    None => x11_configure_request_to_local_floating_rect(
                        current_local,
                        Rect::new(0, 0, 1, 1),
                        border,
                        None,
                        None,
                        w,
                        h,
                    ),
                };
                let _ = self.apply_core_action(CoreAction::SetFloatingRect {
                    window_id: win_id,
                    rect: new_rect,
                });
            } else {
                // Tiled/fullscreen windows stay locked to their compositor-assigned slot;
                // send synthetic ConfigureNotify with the authoritative geometry.
                if let Some(slot) = current_window_slot_rect(self, win_id) {
                    let _ = window.configure(Rectangle::new(
                        (slot.x, slot.y).into(),
                        (slot.width, slot.height).into(),
                    ));
                } else {
                    let _ = window.configure(None);
                }
            }
            return;
        }

        // Unmapped / pre-map ConfigureRequest: honor client-requested geometry.
        let mut geo = window.last_configure();
        if let Some(x) = x {
            geo.loc.x = x;
        }
        if let Some(y) = y {
            geo.loc.y = y;
        }
        if let Some(w) = w {
            geo.size.w = i32::try_from(w).unwrap_or(i32::MAX).max(1);
        }
        if let Some(h) = h {
            geo.size.h = i32::try_from(h).unwrap_or(i32::MAX).max(1);
        }
        let _ = window.configure(geo);
    }

    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        geometry: Rectangle<i32, Logical>,
        above: Option<u32>,
    ) {
        if window.is_override_redirect() {
            let xid = window.window_id();
            if let Some(pos) = self
                .override_redirect_windows
                .iter()
                .position(|w| w.window_id() == xid)
            {
                let elem = self.override_redirect_windows.remove(pos);
                match above {
                    // `XCB_NONE` (`None`) places the window at the bottom of the OR stack.
                    None => self.override_redirect_windows.insert(0, elem),
                    Some(above_xid) => {
                        if let Some(above_pos) = self
                            .override_redirect_windows
                            .iter()
                            .position(|w| w.window_id() == above_xid)
                        {
                            self.override_redirect_windows.insert(above_pos + 1, elem);
                        } else {
                            self.override_redirect_windows.push(elem);
                        }
                    }
                }
            }
            if let Some(wl_surface) = window.wl_surface() {
                let mon = pointer::monitor_at(
                    self,
                    Point::from((f64::from(geometry.loc.x), f64::from(geometry.loc.y))),
                );
                self.sync_surface_output(&wl_surface, mon);
            }
            request_redraw_all(self);
        }
    }

    fn property_notify(&mut self, _xwm: XwmId, window: X11Surface, property: WmWindowProperty) {
        if window.is_override_redirect() {
            return;
        }
        match property {
            WmWindowProperty::Hints => {
                if let Some(&win_id) = self.x11_window_to_window.get(&window.window_id()) {
                    let meta = extract_x11_window_meta(self, &window);
                    self.apply_core_event(CoreEvent::WindowMetaUpdated {
                        window_id: win_id,
                        meta,
                    });
                    let urgent = window.hints().is_some_and(|h| h.urgent);
                    self.apply_core_event(CoreEvent::WindowUrgencyChanged {
                        window_id: win_id,
                        urgent,
                    });
                }
            }
            WmWindowProperty::Title
            | WmWindowProperty::Class
            | WmWindowProperty::WindowType
            | WmWindowProperty::TransientFor
            | WmWindowProperty::NormalHints => {
                if let Some(&win_id) = self.x11_window_to_window.get(&window.window_id()) {
                    let meta = extract_x11_window_meta(self, &window);
                    self.apply_core_event(CoreEvent::WindowMetaUpdated {
                        window_id: win_id,
                        meta,
                    });
                }
            }
            _ => {}
        }
    }

    fn fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let Some(&win_id) = self.x11_window_to_window.get(&window.window_id()) else {
            return;
        };
        let already_fs = self
            .core
            .windows
            .get(win_id)
            .and_then(|w| w.workspace)
            .and_then(|ws| self.core.workspaces.get(ws))
            .is_some_and(|ws| ws.fullscreen == Some(win_id));
        if !already_fs {
            let _ = self.apply_core_action(CoreAction::ToggleFullscreen {
                target: Some(NodeSelector::Window(win_id)),
            });
        }
    }

    fn unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let Some(&win_id) = self.x11_window_to_window.get(&window.window_id()) else {
            return;
        };
        let is_fs = self
            .core
            .windows
            .get(win_id)
            .and_then(|w| w.workspace)
            .and_then(|ws| self.core.workspaces.get(ws))
            .is_some_and(|ws| ws.fullscreen == Some(win_id));
        if is_fs {
            let _ = self.apply_core_action(CoreAction::ToggleFullscreen {
                target: Some(NodeSelector::Window(win_id)),
            });
        }
    }

    fn maximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        // Tiling compositor manages slot sizing; decline client maximize cleanly and re-assert
        // the current slot geometry so the client never stalls awaiting a reply.
        let _ = window.set_maximized(false);
        if let Some(&win_id) = self.x11_window_to_window.get(&window.window_id())
            && let Some(slot) = current_window_slot_rect(self, win_id)
        {
            let _ = window.configure(Rectangle::new(
                (slot.x, slot.y).into(),
                (slot.width, slot.height).into(),
            ));
        }
    }

    fn unmaximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_maximized(false);
    }

    fn active_window_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _timestamp: u32,
        _currently_active_window: Option<X11Surface>,
    ) {
        let _ = activate_x11_window_by_xid(self, window.window_id());
    }

    fn move_request(&mut self, _xwm: XwmId, window: X11Surface, button: u32) {
        if self.is_session_locked() || self.pointer.grab.is_some() {
            return;
        }
        let Some(evdev_button) = resolve_x11_grab_button(self, button) else {
            return;
        };
        let Some(&win_id) = self.x11_window_to_window.get(&window.window_id()) else {
            return;
        };
        let is_floating = self.core.windows.get(win_id).is_some_and(|w| w.floating);
        if is_floating {
            pointer_constraints::deactivate_active_constraint(self, false);
            self.pointer.grab = Some(pointer::ActivePointerGrab {
                button: evdev_button,
                kind: PointerGrab::MoveFloating {
                    window_id: win_id,
                    start_pos: self.pointer.location,
                    last_applied_dx: 0,
                    last_applied_dy: 0,
                },
            });
        }
    }

    fn resize_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        button: u32,
        edges: X11ResizeEdge,
    ) {
        if self.is_session_locked() || self.pointer.grab.is_some() {
            return;
        }
        let Some(evdev_button) = resolve_x11_grab_button(self, button) else {
            return;
        };
        let Some(&win_id) = self.x11_window_to_window.get(&window.window_id()) else {
            return;
        };
        let Some(start_rect) = self
            .core
            .windows
            .get(win_id)
            .filter(|w| w.floating)
            .map(|w| w.floating_rect)
        else {
            return;
        };

        let resize_left = matches!(
            edges,
            X11ResizeEdge::Left | X11ResizeEdge::TopLeft | X11ResizeEdge::BottomLeft
        );
        let resize_right = matches!(
            edges,
            X11ResizeEdge::Right | X11ResizeEdge::TopRight | X11ResizeEdge::BottomRight
        );
        let resize_top = matches!(
            edges,
            X11ResizeEdge::Top | X11ResizeEdge::TopLeft | X11ResizeEdge::TopRight
        );
        let resize_bottom = matches!(
            edges,
            X11ResizeEdge::Bottom | X11ResizeEdge::BottomLeft | X11ResizeEdge::BottomRight
        );

        pointer_constraints::deactivate_active_constraint(self, false);
        self.interactive_resize_active = true;
        self.pointer.grab = Some(pointer::ActivePointerGrab {
            button: evdev_button,
            kind: PointerGrab::ResizeFloating {
                window_id: win_id,
                start_pos: self.pointer.location,
                start_rect,
                last_applied_rect: start_rect,
                resize_left,
                resize_right,
                resize_top,
                resize_bottom,
            },
        });
    }

    fn allow_selection_access(&mut self, _xwm: XwmId, _selection: SelectionTarget) -> bool {
        let Some(focus) = self.seat.get_keyboard().and_then(|kb| kb.current_focus()) else {
            return false;
        };
        match focus {
            KeyboardFocusTarget::X11(_) => true,
            KeyboardFocusTarget::Wayland(surface) => self
                .xwayland_client
                .as_ref()
                .is_some_and(|xw| surface.client().as_ref() == Some(xw)),
        }
    }

    fn send_selection(
        &mut self,
        _xwm: XwmId,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        match selection {
            SelectionTarget::Clipboard => {
                if let Err(err) =
                    data_device::request_data_device_client_selection(&self.seat, mime_type, fd)
                {
                    warn!("failed to forward Wayland clipboard selection to XWayland: {err}");
                }
            }
            SelectionTarget::Primary => {
                if let Err(err) =
                    primary_selection::request_primary_client_selection(&self.seat, mime_type, fd)
                {
                    warn!("failed to forward Wayland primary selection to XWayland: {err}");
                }
            }
        }
    }

    fn new_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        if self.is_session_locked() {
            debug!("ignoring X11 new_selection while session is locked");
            return;
        }
        match selection {
            SelectionTarget::Clipboard => {
                data_device::set_data_device_selection(
                    &self.display_handle,
                    &self.seat,
                    mime_types,
                    (),
                );
            }
            SelectionTarget::Primary => {
                primary_selection::set_primary_selection(
                    &self.display_handle,
                    &self.seat,
                    mime_types,
                    (),
                );
            }
        }
    }

    fn cleared_selection(&mut self, _xwm: XwmId, selection: SelectionTarget) {
        match selection {
            SelectionTarget::Clipboard => {
                if data_device::current_data_device_selection_userdata(&self.seat).is_some() {
                    data_device::clear_data_device_selection(&self.display_handle, &self.seat);
                }
            }
            SelectionTarget::Primary => {
                if primary_selection::current_primary_selection_userdata(&self.seat).is_some() {
                    primary_selection::clear_primary_selection(&self.display_handle, &self.seat);
                }
            }
        }
    }

    fn disconnected(&mut self, _xwm: XwmId) {
        warn!("X11Wm disconnected from XWayland");
        cleanup_xwayland_state(self);
        if self.xwayland_enabled && self.running {
            schedule_xwayland_respawn(self);
        }
    }
}

/// Activate and focus a managed X11 window by its X11 window ID (`_NET_ACTIVE_WINDOW`),
/// switching to its workspace if currently unviewed.
///
/// Returns `true` if the window was found and activated, or `false` if the session is locked
/// or `xid` is not a managed X11 window.
pub(crate) fn activate_x11_window_by_xid(state: &mut LeafState, xid: u32) -> bool {
    if state.is_session_locked() {
        debug!("ignoring X11 _NET_ACTIVE_WINDOW request while session is locked");
        return false;
    }

    let Some(&win_id) = state.x11_window_to_window.get(&xid) else {
        debug!(xid, "ignoring X11 _NET_ACTIVE_WINDOW for unmanaged window");
        return false;
    };

    if let Some(ws_id) = state.core.windows.get(win_id).and_then(|w| w.workspace) {
        if state.core.monitor_for_workspace(ws_id).is_none()
            && let Some(ws_name) = state.core.workspaces.get(ws_id).map(|w| w.name.clone())
        {
            let _ = state.apply_core_action(CoreAction::FocusWorkspace { name: ws_name });
        }

        state.focus_arbiter.on_demand_layer_surface = None;
        state.dismiss_popup_grabs_without_reevaluate();
        state.apply_core_event(CoreEvent::PointerFocusWindow { window_id: win_id });
        state.reevaluate_focus();
        true
    } else if let Some(idx) = state.core.scratchpad.iter().position(|&id| id == win_id) {
        state.focus_arbiter.on_demand_layer_surface = None;
        state.dismiss_popup_grabs_without_reevaluate();
        let _ = state.apply_core_action(CoreAction::ScratchpadShow { index: Some(idx) });
        state.reevaluate_focus();
        true
    } else {
        false
    }
}

/// Resolve the Linux evdev button code for an X11 `_NET_WM_MOVERESIZE` request, validating
/// that the button is currently pressed on the seat. When `x11_button == 0`, selects the
/// currently pressed button (preferring `BTN_LEFT`) so grab release always matches.
fn resolve_x11_grab_button(state: &LeafState, x11_button: u32) -> Option<u32> {
    if x11_button == 0 {
        if state.pointer.pressed_buttons.contains(&pointer::BTN_LEFT) {
            Some(pointer::BTN_LEFT)
        } else {
            state.pointer.pressed_buttons.iter().copied().next()
        }
    } else {
        let evdev = x11_button_to_evdev(x11_button);
        state
            .pointer
            .pressed_buttons
            .contains(&evdev)
            .then_some(evdev)
    }
}

/// Map an X11 `_NET_WM_MOVERESIZE` button index (1=left, 2=middle, 3=right) to its
/// corresponding Linux evdev button code.
fn x11_button_to_evdev(x11_button: u32) -> u32 {
    match x11_button {
        2 => pointer::BTN_MIDDLE,
        3 => pointer::BTN_RIGHT,
        _ => pointer::BTN_LEFT,
    }
}

#[cfg(test)]
mod tests {
    use leaf_config::Config;

    use super::*;
    use crate::HeadlessCompositor;

    #[test]
    fn x11_button_to_evdev_maps_standard_buttons() {
        assert_eq!(x11_button_to_evdev(1), pointer::BTN_LEFT);
        assert_eq!(x11_button_to_evdev(2), pointer::BTN_MIDDLE);
        assert_eq!(x11_button_to_evdev(3), pointer::BTN_RIGHT);
        assert_eq!(x11_button_to_evdev(0), pointer::BTN_LEFT);
        assert_eq!(x11_button_to_evdev(99), pointer::BTN_LEFT);
    }

    #[test]
    fn resolve_x11_grab_button_validates_pressed_buttons() {
        let mut comp = HeadlessCompositor::new(Config::default());
        assert_eq!(resolve_x11_grab_button(comp.state(), 0), None);
        assert_eq!(resolve_x11_grab_button(comp.state(), 1), None);

        comp.state_mut()
            .pointer
            .pressed_buttons
            .insert(pointer::BTN_RIGHT);
        assert_eq!(
            resolve_x11_grab_button(comp.state(), 0),
            Some(pointer::BTN_RIGHT)
        );
        assert_eq!(
            resolve_x11_grab_button(comp.state(), 3),
            Some(pointer::BTN_RIGHT)
        );
        assert_eq!(resolve_x11_grab_button(comp.state(), 1), None);

        // When both BTN_LEFT and BTN_RIGHT are pressed, button 0 prefers BTN_LEFT.
        comp.state_mut()
            .pointer
            .pressed_buttons
            .insert(pointer::BTN_LEFT);
        assert_eq!(
            resolve_x11_grab_button(comp.state(), 0),
            Some(pointer::BTN_LEFT)
        );
        assert_eq!(
            resolve_x11_grab_button(comp.state(), 1),
            Some(pointer::BTN_LEFT)
        );
    }

    #[test]
    fn schedule_xwayland_respawn_respects_status_and_backoff_cap() {
        let mut comp = HeadlessCompositor::new(Config::default());

        // Non-Stopped states are ignored without incrementing attempts.
        comp.state_mut().xwayland_status = XWaylandStatus::Running;
        schedule_xwayland_respawn(comp.state_mut());
        assert_eq!(comp.state().xwayland_status, XWaylandStatus::Running);
        assert_eq!(comp.state().xwayland_respawn_attempts, 0);

        // Stopped transitions to RespawnScheduled up to MAX_XWAYLAND_RESPAWN_ATTEMPTS.
        for expected_attempt in 1..=MAX_XWAYLAND_RESPAWN_ATTEMPTS {
            comp.state_mut().xwayland_status = XWaylandStatus::Stopped;
            schedule_xwayland_respawn(comp.state_mut());
            assert_eq!(
                comp.state().xwayland_status,
                XWaylandStatus::RespawnScheduled
            );
            assert_eq!(comp.state().xwayland_respawn_attempts, expected_attempt);
        }

        // Beyond the cap, status remains Stopped and no further respawn is scheduled.
        comp.state_mut().xwayland_status = XWaylandStatus::Stopped;
        schedule_xwayland_respawn(comp.state_mut());
        assert_eq!(comp.state().xwayland_status, XWaylandStatus::Stopped);
        assert_eq!(
            comp.state().xwayland_respawn_attempts,
            MAX_XWAYLAND_RESPAWN_ATTEMPTS + 1
        );
    }

    #[test]
    fn activate_x11_window_by_xid_focuses_across_workspaces_and_blocks_when_locked() {
        use crate::SessionLockState;

        let mut comp = HeadlessCompositor::new(Config::default());
        comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

        let xid: u32 = 0x0042_1337;
        let meta1 = build_x11_window_meta(&X11MetaInput {
            class: Some("Steam"),
            title: Some("Steam"),
            ..X11MetaInput::default()
        });
        let (w1, effects) = comp.state_mut().core.on_window_pending(meta1);
        comp.state_mut().execute_effects(effects);
        comp.state_mut()
            .apply_core_event(CoreEvent::WindowActivated { window_id: w1 });
        comp.state_mut().x11_window_to_window.insert(xid, w1);

        // Switch to workspace "2" and open a second window so `w1` is on an unviewed workspace.
        comp.state_mut()
            .apply_core_action(CoreAction::FocusWorkspace {
                name: "2".to_string(),
            })
            .expect("switching to workspace 2 should succeed");
        let (w2, effects) = comp
            .state_mut()
            .core
            .on_window_pending(WindowMeta::default());
        comp.state_mut().execute_effects(effects);
        comp.state_mut()
            .apply_core_event(CoreEvent::WindowActivated { window_id: w2 });
        assert_eq!(comp.state().core.derived_focused_window(), Some(w2));

        // Unknown XID is ignored cleanly.
        assert!(!activate_x11_window_by_xid(comp.state_mut(), 0xDEAD_BEEF));
        assert_eq!(comp.state().core.derived_focused_window(), Some(w2));

        // While session-locked, `_NET_ACTIVE_WINDOW` must be blocked.
        comp.state_mut().session_lock = SessionLockState::LockedClientDied;
        assert!(!activate_x11_window_by_xid(comp.state_mut(), xid));
        assert_eq!(comp.state().core.derived_focused_window(), Some(w2));

        // Once unlocked, activating `xid` switches back to workspace "1" and focuses `w1`.
        comp.state_mut().session_lock = SessionLockState::Unlocked;
        assert!(activate_x11_window_by_xid(comp.state_mut(), xid));
        assert_eq!(comp.state().core.derived_focused_window(), Some(w1));
        let ws1 = comp
            .state()
            .core
            .windows
            .get(w1)
            .unwrap()
            .workspace
            .unwrap();
        assert!(
            comp.state().core.monitor_for_workspace(ws1).is_some(),
            "activating X11 window on unviewed workspace must switch to its workspace"
        );

        // Hide `w1` in scratchpad, switch to workspace "2", then activate `xid` -> pops onto "2".
        comp.state_mut()
            .apply_core_action(CoreAction::ScratchpadMove { target: None })
            .unwrap();
        assert!(comp.state().core.scratchpad.contains(&w1));
        comp.state_mut()
            .apply_core_action(CoreAction::FocusWorkspace {
                name: "2".to_string(),
            })
            .unwrap();
        assert!(activate_x11_window_by_xid(comp.state_mut(), xid));
        assert!(comp.state().core.scratchpad.is_empty());
        assert_eq!(comp.state().core.derived_focused_window(), Some(w1));
        let ws_now = comp.state().core.windows[w1].workspace.unwrap();
        assert_eq!(comp.state().core.workspaces[ws_now].name, "2");
    }
}
