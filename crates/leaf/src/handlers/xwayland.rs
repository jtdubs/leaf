//! XWayland server lifecycle, `xwayland-shell-v1`, `X11Wm` (`XwmHandler`),
//! override-redirect popup tracking, and bidirectional X11 <-> Wayland selection sync.

use std::collections::HashMap;
use std::os::unix::io::OwnedFd;
use std::process::Stdio;
use std::sync::mpsc;
use std::time::Duration;
use std::{io, iter, thread};

use calloop::timer::{TimeoutAction, Timer};
use leaf_config::XWaylandScale;
use leaf_core::{
    CoreAction, CoreEvent, Effect, FloatingReorder, NodeSelector, Rect, Size as CoreSize, WindowId,
    WindowMeta, WindowType,
};
use smithay::input::pointer::CursorIcon;
use smithay::output::Output;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{FrameExtents, Logical, Point, Rectangle, Size};
use smithay::wayland::compositor::CompositorHandler;
use smithay::wayland::selection::{SelectionTarget, data_device, primary_selection};
use smithay::wayland::xwayland_shell::{XWaylandShellHandler, XWaylandShellState};
use smithay::xwayland::xwm::settings::Value as XSettingsValue;
use smithay::xwayland::xwm::{
    Reorder, ResizeEdge as X11ResizeEdge, WmInputModel, WmWindowProperty, WmWindowType, XwmId,
};
use smithay::xwayland::{X11Surface, X11Wm, XWayland, XWaylandEvent, XwmHandler};
use tracing::{debug, error, info, warn};
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, PropMode};
use x11rb::wrapper::ConnectionExt as _;

use crate::config_reload;
use crate::handlers::{desktop_protocols, pointer_constraints};
use crate::input::pointer::{self, PointerGrab};
use crate::render::cursor;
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
        tag: None,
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

/// Convert X11 `_GTK_FRAME_EXTENTS` into the logical top-left content offset `(left, top)`
/// inside the X11 surface buffer, matching Wayland `xdg_surface.window_geometry.loc`.
#[must_use]
pub fn x11_frame_extents_offset(extents: FrameExtents<i32, Logical>) -> Point<i32, Logical> {
    Point::from((extents.left.max(0), extents.top.max(0)))
}

/// Expand a logical visible `content_rect` outward by X11 `_GTK_FRAME_EXTENTS` so the
/// client's visible content area aligns flush with `content_rect` while transparent CSD
/// drop shadows extend outside the slot and are clipped during rendering.
#[must_use]
pub fn x11_configure_rect(
    content_rect: Rect,
    extents: FrameExtents<i32, Logical>,
) -> Rectangle<i32, Logical> {
    let left = extents.left.max(0);
    let right = extents.right.max(0);
    let top = extents.top.max(0);
    let bottom = extents.bottom.max(0);
    Rectangle::new(
        Point::from((
            content_rect.x.saturating_sub(left),
            content_rect.y.saturating_sub(top),
        )),
        Size::from((
            content_rect
                .width
                .saturating_add(left)
                .saturating_add(right)
                .max(1),
            content_rect
                .height
                .saturating_add(top)
                .saturating_add(bottom)
                .max(1),
        )),
    )
}

/// Strip X11 `_GTK_FRAME_EXTENTS` from an outer X11 window `ConfigureNotify` size to recover
/// the logical visible content size for `leaf-core`.
#[must_use]
pub fn x11_content_size_from_outer(
    outer_size: Size<i32, Logical>,
    extents: FrameExtents<i32, Logical>,
) -> CoreSize {
    let h_pad = extents.left.max(0).saturating_add(extents.right.max(0));
    let v_pad = extents.top.max(0).saturating_add(extents.bottom.max(0));
    CoreSize::new(
        outer_size.w.saturating_sub(h_pad).max(1),
        outer_size.h.saturating_sub(v_pad).max(1),
    )
}

/// Strip X11 `_GTK_FRAME_EXTENTS` from an outer `WM_NORMAL_HINTS` `min_size`/`max_size` hint.
/// Preserves `0` (unconstrained) on each axis and clamps positive hints to `>= 1`.
#[must_use]
pub fn x11_size_hint_from_outer(
    outer_hint: Size<i32, Logical>,
    extents: FrameExtents<i32, Logical>,
) -> Size<i32, Logical> {
    let h_pad = extents.left.max(0).saturating_add(extents.right.max(0));
    let v_pad = extents.top.max(0).saturating_add(extents.bottom.max(0));
    let w = if outer_hint.w > 0 {
        outer_hint.w.saturating_sub(h_pad).max(1)
    } else {
        0
    };
    let h = if outer_hint.h > 0 {
        outer_hint.h.saturating_sub(v_pad).max(1)
    } else {
        0
    };
    Size::from((w, h))
}

/// Convert an incoming X11 outer-window `ConfigureRequest` `(x, y, w, h)` into visible
/// content coordinates by stripping `_GTK_FRAME_EXTENTS`.
#[must_use]
pub fn x11_strip_frame_extents_from_request(
    x: Option<i32>,
    y: Option<i32>,
    w: Option<u32>,
    h: Option<u32>,
    extents: FrameExtents<i32, Logical>,
) -> (Option<i32>, Option<i32>, Option<u32>, Option<u32>) {
    let left = extents.left.max(0);
    let right = extents.right.max(0);
    let top = extents.top.max(0);
    let bottom = extents.bottom.max(0);
    let h_pad = u32::try_from(left.saturating_add(right)).unwrap_or(0);
    let v_pad = u32::try_from(top.saturating_add(bottom)).unwrap_or(0);
    (
        x.map(|gx| gx.saturating_add(left)),
        y.map(|gy| gy.saturating_add(top)),
        w.map(|gw| gw.saturating_sub(h_pad).max(1)),
        h.map(|gh| gh.saturating_sub(v_pad).max(1)),
    )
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
    let local_x = x.map_or(current_local_frame.x, |gx| {
        gx.saturating_sub(workarea.x).saturating_sub(border)
    });
    let local_y = y.map_or(current_local_frame.y, |gy| {
        gy.saturating_sub(workarea.y).saturating_sub(border)
    });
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

/// Convert an X11 window's initial global logical `(global_x, global_y)` into a workspace-local
/// floating frame [`Rect`] keeping `current_frame`'s size and clamping the origin so the window
/// stays within `workarea`.
#[must_use]
pub fn x11_initial_floating_rect(
    current_frame: Rect,
    workarea: Rect,
    border_width: i32,
    global_x: i32,
    global_y: i32,
) -> Rect {
    let border = border_width.max(0);
    let max_x = workarea.width.saturating_sub(current_frame.width).max(0);
    let max_y = workarea.height.saturating_sub(current_frame.height).max(0);
    let local_x = global_x
        .saturating_sub(workarea.x)
        .saturating_sub(border)
        .clamp(0, max_x);
    let local_y = global_y
        .saturating_sub(workarea.y)
        .saturating_sub(border)
        .clamp(0, max_y);
    Rect::new(local_x, local_y, current_frame.width, current_frame.height)
}

/// Computed X11 DPI and scaling hints derived from an effective XWayland `client_scale`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XWaylandDpiSettings {
    /// Logical DPI value written to root-window `RESOURCE_MANAGER` (`Xft.dpi`, e.g. `96`, `144`, `192`).
    pub resource_dpi: u32,
    /// `Xft/DPI` XSETTINGS value in 1/1024th DPI units (`round(96 * scale * 1024)`).
    pub xft_dpi: i32,
    /// `Gdk/WindowScalingFactor` XSETTINGS integer scale (`floor(scale).max(1)`).
    pub gdk_window_scaling_factor: i32,
    /// `Gdk/UnscaledDPI` XSETTINGS value in 1/1024th DPI units (`round(xft_dpi / window_scale)`).
    pub gdk_unscaled_dpi: i32,
}

/// Resolve the effective XWayland `client_scale` from the configured [`XWaylandScale`] policy
/// and the active output scale factors.
///
/// - [`XWaylandScale::Auto`]: maximum active output scale, clamped to `>= 1.0` (defaults to `1.0`
///   when no outputs are connected).
/// - [`XWaylandScale::Integer`]: `ceil(max_active_output_scale)`, clamped to `>= 1.0`.
/// - [`XWaylandScale::Fixed`]: explicit positive finite scale factor (falls back to `1.0` if
///   non-finite or `<= 0.0`).
#[must_use]
pub fn resolve_xwayland_scale(
    policy: XWaylandScale,
    output_scales: impl IntoIterator<Item = f64>,
) -> f64 {
    let max_output_scale = output_scales
        .into_iter()
        .filter(|s| s.is_finite() && *s > 0.0)
        .fold(1.0_f64, f64::max);
    match policy {
        XWaylandScale::Auto => max_output_scale.max(1.0),
        XWaylandScale::Integer => max_output_scale.ceil().max(1.0),
        XWaylandScale::Fixed(scale) => {
            if scale.is_finite() && scale > 0.0 {
                scale
            } else {
                1.0
            }
        }
    }
}

/// Compute `Xft/DPI`, `Gdk/WindowScalingFactor`, `Gdk/UnscaledDPI`, and `RESOURCE_MANAGER`
/// `Xft.dpi` values for an effective XWayland `scale`.
#[must_use]
pub fn compute_xsettings_dpi(scale: f64) -> XWaylandDpiSettings {
    let safe_scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let resource_dpi = (96.0 * safe_scale).round().max(1.0) as u32;
    let xft_dpi = (96.0 * safe_scale * 1024.0).round().max(1024.0) as i32;
    let gdk_window_scaling_factor = safe_scale.floor().max(1.0) as i32;
    let gdk_unscaled_dpi = (f64::from(xft_dpi) / f64::from(gdk_window_scaling_factor))
        .round()
        .max(1024.0) as i32;
    XWaylandDpiSettings {
        resource_dpi,
        xft_dpi,
        gdk_window_scaling_factor,
        gdk_unscaled_dpi,
    }
}

/// Payload sent to the background `leaf-x11-xrdb` worker thread to update X11 root-window
/// `RESOURCE_MANAGER` properties (`Xft.dpi`, `Xcursor.size`, and optional `Xcursor.theme`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct X11ResourceManagerUpdate {
    pub display_number: u32,
    pub dpi: u32,
    pub cursor_theme: Option<String>,
    pub cursor_size: u32,
}

/// Update or insert `Xft.dpi`, `Xcursor.size`, and (when `Some`) `Xcursor.theme` in an X11
/// root-window `RESOURCE_MANAGER` string while preserving unrelated keys and comments verbatim.
#[must_use]
pub fn merge_resource_manager_xwayland_props(
    existing: &str,
    dpi: u32,
    cursor_theme: Option<&str>,
    cursor_size: u32,
) -> String {
    let mut out = String::with_capacity(existing.len() + 64);
    let mut replaced_dpi = false;
    let mut replaced_cursor_size = false;
    let mut replaced_cursor_theme = false;

    for line in existing.lines() {
        let key = line.trim_start().split_once(':').map(|(k, _)| k.trim());
        match key {
            Some("Xft.dpi") => {
                if !replaced_dpi {
                    out.push_str(&format!("Xft.dpi:\t{dpi}\n"));
                    replaced_dpi = true;
                }
            }
            Some("Xcursor.size") => {
                if !replaced_cursor_size {
                    out.push_str(&format!("Xcursor.size:\t{cursor_size}\n"));
                    replaced_cursor_size = true;
                }
            }
            Some("Xcursor.theme") if cursor_theme.is_some() => {
                if !replaced_cursor_theme && let Some(theme) = cursor_theme {
                    out.push_str(&format!("Xcursor.theme:\t{theme}\n"));
                    replaced_cursor_theme = true;
                }
            }
            _ => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    if !replaced_dpi {
        out.push_str(&format!("Xft.dpi:\t{dpi}\n"));
    }
    if !replaced_cursor_size {
        out.push_str(&format!("Xcursor.size:\t{cursor_size}\n"));
    }
    if !replaced_cursor_theme && let Some(theme) = cursor_theme {
        out.push_str(&format!("Xcursor.theme:\t{theme}\n"));
    }
    out
}

/// Compute the effective XWayland scale from `state.config.xwayland.scale` and active outputs.
#[must_use]
pub fn compute_effective_xwayland_scale(state: &LeafState) -> f64 {
    resolve_xwayland_scale(
        state.config.xwayland.scale,
        state
            .outputs
            .values()
            .map(|out| out.current_scale().fractional_scale()),
    )
}

/// Enqueue an asynchronous root-window `RESOURCE_MANAGER` update on a dedicated background thread
/// so the main Wayland `calloop` thread can never deadlock waiting on synchronous X11 replies.
fn enqueue_x11_resource_manager_update(state: &mut LeafState, update: X11ResourceManagerUpdate) {
    if let Some(ref tx) = state.xwayland_xrdb_tx
        && tx.send(update.clone()).is_ok()
    {
        return;
    }

    let (tx, rx) = mpsc::channel::<X11ResourceManagerUpdate>();
    if let Err(err) = thread::Builder::new()
        .name("leaf-x11-xrdb".into())
        .spawn(move || {
            while let Ok(mut latest) = rx.recv() {
                // Coalesce rapid scale/output/cursor updates to the latest payload.
                while let Ok(newer) = rx.try_recv() {
                    latest = newer;
                }
                if let Err(err) = apply_resource_manager_update(&latest) {
                    debug!(
                        "best-effort X11 RESOURCE_MANAGER update for :{} (Xft.dpi={}, Xcursor.size={}) failed: {err}",
                        latest.display_number, latest.dpi, latest.cursor_size
                    );
                }
            }
        })
    {
        warn!("failed to spawn leaf-x11-xrdb worker thread: {err}");
        return;
    }

    let _ = tx.send(update);
    state.xwayland_xrdb_tx = Some(tx);
}

fn apply_resource_manager_update(update: &X11ResourceManagerUpdate) -> Result<(), String> {
    let display_name = format!(":{}", update.display_number);
    let (conn, screen_num) = x11rb::connect(Some(&display_name))
        .map_err(|err| format!("failed to connect to X11 {display_name}: {err}"))?;
    let root = conn.setup().roots[screen_num].root;
    let reply = conn
        .get_property(
            false,
            root,
            AtomEnum::RESOURCE_MANAGER,
            AtomEnum::STRING,
            0,
            u32::MAX / 4,
        )
        .map_err(|err| format!("get_property(RESOURCE_MANAGER) send failed: {err}"))?
        .reply()
        .map_err(|err| format!("get_property(RESOURCE_MANAGER) reply failed: {err}"))?;
    let existing = String::from_utf8_lossy(&reply.value);
    let updated = merge_resource_manager_xwayland_props(
        &existing,
        update.dpi,
        update.cursor_theme.as_deref(),
        update.cursor_size,
    );
    conn.change_property8(
        PropMode::REPLACE,
        root,
        AtomEnum::RESOURCE_MANAGER,
        AtomEnum::STRING,
        updated.as_bytes(),
    )
    .map_err(|err| format!("change_property8(RESOURCE_MANAGER) failed: {err}"))?;
    conn.flush()
        .map_err(|err| format!("X11 flush failed: {err}"))?;
    // Roundtrip sync so Xwayland commits the property update before this helper connection closes.
    let _ = conn
        .get_input_focus()
        .map_err(|err| format!("X11 sync send failed: {err}"))?
        .reply()
        .map_err(|err| format!("X11 sync reply failed: {err}"))?;
    Ok(())
}

/// Synchronize XWayland `client_scale`, `wl_output`/`xdg_output` client-scaled geometry,
/// mapped `X11Surface` configures, `XSettings`, and off-thread `RESOURCE_MANAGER` `Xft.dpi`
/// whenever outputs change scale/hotplug, config reloads, or XWayland becomes ready.
pub fn sync_xwayland_scale_and_dpi(state: &mut LeafState, force: bool) {
    let new_scale = compute_effective_xwayland_scale(state);
    let prev_effective = state.xwayland_effective_scale;
    state.xwayland_effective_scale = new_scale;

    let mut scale_changed = (prev_effective - new_scale).abs() > f64::EPSILON;

    if let Some(client) = state.xwayland_client.clone() {
        let prev_client_scale = state.client_compositor_state(&client).client_scale();
        if (prev_client_scale - new_scale).abs() > f64::EPSILON {
            scale_changed = true;
            state
                .client_compositor_state(&client)
                .set_client_scale(new_scale);
        }

        if force || scale_changed {
            // Re-notify active `wl_output` / `xdg_output` globals so Smithay sends updated
            // client-scaled logical sizes, positions, and output scales to XWayland.
            for output in state.outputs.values() {
                output.change_current_state(None, None, None, None);
            }
        }
    }

    if !force && !scale_changed {
        return;
    }

    if scale_changed {
        // Re-configure mapped X11 windows so they receive updated client-scaled dimensions.
        let x11_windows: Vec<(WindowId, X11Surface)> = state
            .mapped_windows
            .iter()
            .filter_map(|(&wid, win)| match win {
                ManagedWindow::X11(x11) => Some((wid, (**x11).clone())),
                ManagedWindow::Wayland(_) => None,
            })
            .collect();
        for (wid, x11) in x11_windows {
            if let Some((_, rect)) = state.window_content_rect(wid) {
                let _ = x11.configure(x11_configure_rect(rect, x11.frame_extents()));
            }
        }
        request_redraw_all(state);
    }

    let dpi = compute_xsettings_dpi(new_scale);
    let (cursor_theme, base_cursor_size) = cursor::effective_cursor_env(&state.config.cursor);
    let x11_cursor_size = (f64::from(base_cursor_size) * new_scale)
        .round()
        .clamp(8.0, 256.0) as u32;
    let root_cursor = cursor::load_x11_default_cursor(&state.config.cursor, new_scale);

    if let Some(xwm) = state.xwm.as_mut() {
        let mut settings = vec![
            ("Xft/DPI".to_string(), XSettingsValue::Integer(dpi.xft_dpi)),
            (
                "Gdk/WindowScalingFactor".to_string(),
                XSettingsValue::Integer(dpi.gdk_window_scaling_factor),
            ),
            (
                "Gdk/UnscaledDPI".to_string(),
                XSettingsValue::Integer(dpi.gdk_unscaled_dpi),
            ),
            (
                "Gtk/CursorThemeSize".to_string(),
                XSettingsValue::Integer(x11_cursor_size as i32),
            ),
        ];
        if let Some(ref theme) = cursor_theme {
            settings.push((
                "Gtk/CursorThemeName".to_string(),
                XSettingsValue::String(theme.clone()),
            ));
        }
        if let Err(err) = xwm.set_xsettings(settings.into_iter()) {
            warn!("failed to update XWayland XSETTINGS for scale {new_scale}: {err}");
        }
        if let Some((pixels, w, h, hx, hy)) = root_cursor
            && let Err(err) = xwm.set_cursor(&pixels, (w, h).into(), (hx, hy).into())
        {
            warn!("failed to update XWayland root cursor for scale {new_scale}: {err}");
        }
    }

    if let Some(display_number) = state.xwayland_display
        && state.xwayland_status == XWaylandStatus::Running
    {
        enqueue_x11_resource_manager_update(
            state,
            X11ResourceManagerUpdate {
                display_number,
                dpi: dpi.resource_dpi,
                cursor_theme,
                cursor_size: x11_cursor_size,
            },
        );
    }

    if force {
        sync_xwayland_primary_output(state);
    }
}

/// Keep XWayland's RandR primary output synchronized with the focused (or first active) output.
pub fn sync_xwayland_primary_output(state: &mut LeafState) {
    if state.xwm.is_none() {
        return;
    }

    let desired_output: Option<Output> = state
        .core
        .focused_monitor
        .and_then(|mid| state.outputs.get(&mid).cloned())
        .or_else(|| state.outputs.values().min_by_key(|out| out.name()).cloned());
    let desired_name = desired_output.as_ref().map(Output::name);
    if state.xwayland_primary_output == desired_name {
        return;
    }

    let _ = state.display_handle.flush_clients();
    if let Some(xwm) = state.xwm.as_mut() {
        match xwm.set_randr_primary_output(desired_output.as_ref()) {
            Ok(()) => {
                debug!("updated XWayland RandR primary output to {desired_name:?}");
                state.xwayland_primary_output = desired_name;
            }
            Err(err) => {
                debug!("deferred XWayland RandR primary output sync to {desired_name:?}: {err}");
            }
        }
    }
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

    let initial_scale = compute_effective_xwayland_scale(state);
    state.xwayland_effective_scale = initial_scale;
    state
        .client_compositor_state(&client)
        .set_client_scale(initial_scale);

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

                let effective_scale = compute_effective_xwayland_scale(data);
                data.xwayland_effective_scale = effective_scale;
                data.client_compositor_state(&client)
                    .set_client_scale(effective_scale);

                match X11Wm::start_wm(
                    data.loop_handle.clone(),
                    &display_handle,
                    x11_socket,
                    client.clone(),
                ) {
                    Ok(wm) => {
                        data.xwm = Some(wm);
                        data.xwayland_status = XWaylandStatus::Running;
                        sync_xwayland_scale_and_dpi(data, true);
                        info!(
                            "XWayland ready on DISPLAY=:{display_number} (scale={effective_scale})"
                        );
                        config_reload::export_session_environment(data);
                    }
                    Err(err) => {
                        error!("failed to attach X11Wm to XWayland :{display_number}: {err}");
                        cleanup_xwayland_state(data);
                        if data.xwayland_enabled && data.config.xwayland.enabled && data.running {
                            schedule_xwayland_respawn(data);
                        }
                    }
                }
            }
            XWaylandEvent::Error => {
                warn!("XWayland exited with error on startup");
                cleanup_xwayland_state(data);
                if data.xwayland_enabled && data.config.xwayland.enabled && data.running {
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

/// Determine whether an X11 override-redirect window wants keyboard focus based on its
/// ICCCM input model, opacity, and EWMH `_NET_WM_WINDOW_TYPE` (matching `wlroots`/`sway`'s
/// `wlr_xwayland_surface_override_redirect_wants_focus` policy).
///
/// Menu/dropdown/combo/utility OR popups (such as Chrome `<select>` menus under X11 Ozone)
/// must NOT steal X11 keyboard focus from their parent window, or the toolkit interprets
/// `FocusOut` on the parent as a deactivation and immediately dismisses the popup.
#[must_use]
pub(crate) fn or_window_wants_focus(
    input_model: WmInputModel,
    opacity: Option<u32>,
    window_type: Option<WmWindowType>,
) -> bool {
    if input_model == WmInputModel::None || opacity == Some(0) {
        return false;
    }
    !matches!(
        window_type,
        Some(
            WmWindowType::Combo
                | WmWindowType::Desktop
                | WmWindowType::Dnd
                | WmWindowType::Dock
                | WmWindowType::DropdownMenu
                | WmWindowType::Menu
                | WmWindowType::Notification
                | WmWindowType::PopupMenu
                | WmWindowType::Splash
                | WmWindowType::Tooltip
                | WmWindowType::Utility
        )
    )
}

/// Determine whether an [`X11Surface`] override-redirect window wants keyboard focus.
#[must_use]
pub(crate) fn or_wants_focus(window: &X11Surface) -> bool {
    or_window_wants_focus(window.input_model(), window.opacity(), window.window_type())
}

/// Remove all XWayland runtime state and cleanly unmap any managed X11 windows from `leaf-core`.
fn cleanup_xwayland_state(state: &mut LeafState) {
    state.xwm = None;
    state.xwayland_display = None;
    state.xwayland_client = None;
    state.xwayland_status = XWaylandStatus::Stopped;
    state.xwayland_primary_output = None;
    state.override_redirect_windows.clear();
    state.override_redirect_rects.clear();
    state.last_x11_stacking_order.clear();
    let had_or_focus = !state.focus_arbiter.or_keyboard_focus_stack.is_empty();
    state.focus_arbiter.or_keyboard_focus_stack.clear();

    let x11_windows: Vec<(u32, WindowId)> = state.x11_window_to_window.drain().collect();
    for (_xid, win_id) in x11_windows {
        state.cleanup_unmapped_window(win_id);
    }
    if had_or_focus {
        state.reevaluate_focus();
    }
    request_redraw_all(state);
}

/// Schedule a delayed XWayland respawn after an unexpected crash/disconnect.
fn schedule_xwayland_respawn(state: &mut LeafState) {
    if !state.config.xwayland.enabled || state.xwayland_status != XWaylandStatus::Stopped {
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
                && data.config.xwayland.enabled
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
        state.sync_x11_stacking_order();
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
            let rect = Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h);
            let mon = pointer::monitor_at(
                self,
                Point::from((f64::from(geo.loc.x), f64::from(geo.loc.y))),
            );
            self.sync_surface_output(&wl_surface, mon);
            let prev = self
                .override_redirect_rects
                .insert(surface.window_id(), rect);
            if let Some(prev_rect) = prev
                && prev_rect != rect
            {
                self.request_redraw_for_rect(prev_rect);
            }
            self.request_redraw_for_rect(rect);
            if !self.focus_arbiter.or_keyboard_focus_stack.is_empty() {
                self.reevaluate_focus();
            }
            return;
        }

        if let Some(&win_id) = self.x11_window_to_window.get(&surface.window_id()) {
            self.surface_to_window.retain(|_, &mut w| w != win_id);
            self.surface_to_window.insert(wl_surface.id(), win_id);

            let host_monitor = self.core.monitor_for_window(win_id);
            self.sync_surface_output(&wl_surface, host_monitor);
            self.reevaluate_focus();
            self.sync_x11_stacking_order();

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
            self.surface_topology_generation = self.surface_topology_generation.wrapping_add(1);
            return;
        }

        let xid = window.window_id();
        // Tiling compositor does not support minimized/iconic windows; clear any initial
        // `_NET_WM_STATE_HIDDEN` (e.g. from `WM_HINTS.initial_state = IconicState`) so
        // `set_mapped(true)` publishes `WM_STATE = NormalState`.
        if window.is_hidden() {
            debug!(
                xid,
                "clearing initial Iconic/Hidden state before mapping X11 window"
            );
            let _ = window.set_hidden(false);
        }
        if let Err(err) = window.set_mapped(true) {
            warn!("failed to map X11 window {xid}: {err}");
            return;
        }

        if let Some(&existing_id) = self.x11_window_to_window.get(&xid) {
            if let Some(rect) = current_window_slot_rect(self, existing_id) {
                let _ = window.configure(x11_configure_rect(rect, window.frame_extents()));
            }
            self.sync_x11_stacking_order();
            return;
        }

        let initial_geo = window.last_configure();
        let meta = extract_x11_window_meta(self, &window);
        debug!(
            xid,
            app_id = ?meta.app_id,
            instance = ?meta.instance,
            title = ?meta.title,
            window_type = ?meta.window_type,
            "mapping managed X11 window"
        );

        let startup_ws = window
            .startup_id()
            .as_deref()
            .and_then(|raw| desktop_protocols::consume_startup_activation_token(self, raw));
        let (win_id, pending_effects) = self.core.on_window_pending_in_workspace(meta, startup_ws);
        // ICCCM §4.1.7 "No Input" windows (`WM_HINTS.input = False` without `WM_TAKE_FOCUS`)
        // never accept keyboard focus and must not steal focus on initial map.
        if window.input_model() == WmInputModel::None
            && let Some(win) = self.core.windows.get_mut(win_id)
        {
            win.focus_on_activate = false;
        }
        self.solid_elements.prune_stale_receptacles(&self.core);
        self.mapped_windows
            .insert(win_id, ManagedWindow::X11(Box::new(window.clone())));
        self.x11_window_to_window.insert(xid, win_id);
        if let Some(wl_surface) = window.wl_surface() {
            self.surface_to_window.insert(wl_surface.id(), win_id);
        }
        self.execute_effects(pending_effects);
        self.sync_window_size_hints(win_id);
        if (initial_geo.loc.x != 0 || initial_geo.loc.y != 0)
            && let Some((current_frame, workarea)) = self.core.windows.get(win_id).and_then(|win| {
                (win.floating && win.workspace.is_some() && !win.explicit_floating_rect_rule)
                    .then_some(win.floating_rect)
                    .and_then(|rect| {
                        self.core
                            .monitor_for_window(win_id)
                            .and_then(|mid| self.core.monitors.get(mid))
                            .map(|mon| (rect, mon.workarea))
                    })
            })
        {
            let border = self.core.effective_floating_border_width(win_id);
            let extents = window.frame_extents();
            let positioned = x11_initial_floating_rect(
                current_frame,
                workarea,
                border,
                initial_geo.loc.x.saturating_add(extents.left.max(0)),
                initial_geo.loc.y.saturating_add(extents.top.max(0)),
            );
            if positioned != current_frame {
                let _ = self.apply_core_action(CoreAction::SetFloatingRect {
                    window_id: win_id,
                    rect: positioned,
                });
            }
        }
        self.apply_core_event(CoreEvent::WindowActivated { window_id: win_id });

        // Honor initial `_NET_WM_STATE_ABOVE` if requested before map.
        if window.is_above() {
            self.apply_core_event(CoreEvent::WindowAboveChanged {
                window_id: win_id,
                above: true,
            });
        }

        let initial_demands_attention = window.demands_attention();
        if window.hints().is_some_and(|h| h.urgent) || initial_demands_attention {
            if self.core.derived_focused_window() == Some(win_id) {
                if initial_demands_attention {
                    let _ = window.set_demands_attention(false);
                }
            } else {
                self.apply_core_event(CoreEvent::WindowUrgencyChanged {
                    window_id: win_id,
                    urgent: true,
                });
            }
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

    fn map_window_notify(&mut self, _xwm: XwmId, _window: X11Surface) {
        self.last_x11_stacking_order.clear();
        self.sync_x11_stacking_order();
    }

    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let xid = window.window_id();
        if !self
            .override_redirect_windows
            .iter()
            .any(|w| w.window_id() == xid)
        {
            self.override_redirect_windows.push(window.clone());
            self.surface_topology_generation = self.surface_topology_generation.wrapping_add(1);
        }
        let geo = window.last_configure();
        let rect = Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h);
        if let Some(wl_surface) = window.wl_surface() {
            let mon = pointer::monitor_at(
                self,
                Point::from((f64::from(geo.loc.x), f64::from(geo.loc.y))),
            );
            self.sync_surface_output(&wl_surface, mon);
        }
        let prev = self.override_redirect_rects.insert(xid, rect);
        if let Some(prev_rect) = prev
            && prev_rect != rect
        {
            self.request_redraw_for_rect(prev_rect);
        }
        self.request_redraw_for_rect(rect);
        if !self.is_session_locked() && or_wants_focus(&window) {
            self.focus_arbiter.push_or_keyboard_focus(window);
            self.reevaluate_focus();
        }
    }

    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let xid = window.window_id();
        if window.is_override_redirect() {
            self.surface_topology_generation = self.surface_topology_generation.wrapping_add(1);
            let prev_rect = self.override_redirect_rects.remove(&xid);
            self.override_redirect_windows
                .retain(|w| w.window_id() != xid);
            let geo = window.last_configure();
            let cur_rect = Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h);
            if let Some(prev) = prev_rect {
                self.request_redraw_for_rect(prev);
            }
            if prev_rect != Some(cur_rect) {
                self.request_redraw_for_rect(cur_rect);
            }
            if self.focus_arbiter.remove_or_keyboard_focus(xid) {
                self.reevaluate_focus();
            }
            return;
        }

        let _ = window.set_mapped(false);
        unmap_managed_x11_window(self, xid);
    }

    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let xid = window.window_id();
        let prev_rect = self.override_redirect_rects.remove(&xid);
        let before_or = self.override_redirect_windows.len();
        self.override_redirect_windows
            .retain(|w| w.window_id() != xid);
        if self.override_redirect_windows.len() != before_or || prev_rect.is_some() {
            let geo = window.last_configure();
            let cur_rect = Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h);
            if let Some(prev) = prev_rect {
                self.request_redraw_for_rect(prev);
            }
            if prev_rect != Some(cur_rect) {
                self.request_redraw_for_rect(cur_rect);
            }
        }
        if self.focus_arbiter.remove_or_keyboard_focus(xid) {
            self.reevaluate_focus();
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
        reorder: Option<Reorder>,
    ) {
        let xid = window.window_id();
        if let Some(&win_id) = self.x11_window_to_window.get(&xid) {
            let is_floating = self
                .core
                .windows
                .get(win_id)
                .is_some_and(|win| win.floating);
            let is_fullscreen = self
                .core
                .windows
                .get(win_id)
                .and_then(|w| w.workspace)
                .and_then(|ws| self.core.workspaces.get(ws))
                .is_some_and(|ws| ws.fullscreen == Some(win_id));

            if is_floating && !is_fullscreen {
                let mut sent_configure = false;
                if x.is_some() || y.is_some() || w.is_some() || h.is_some() {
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
                        .monitor_for_window(win_id)
                        .and_then(|mid| self.core.monitors.get(mid))
                        .map(|m| m.workarea);
                    let border = self.core.effective_floating_border_width(win_id);
                    let (cx, cy, cw, ch) =
                        x11_strip_frame_extents_from_request(x, y, w, h, window.frame_extents());
                    let new_rect = match workarea {
                        Some(workarea) => x11_configure_request_to_local_floating_rect(
                            current_local,
                            workarea,
                            border,
                            cx,
                            cy,
                            cw,
                            ch,
                        ),
                        None => x11_configure_request_to_local_floating_rect(
                            current_local,
                            Rect::new(0, 0, 1, 1),
                            border,
                            None,
                            None,
                            cw,
                            ch,
                        ),
                    };
                    if let Ok(effects) = self.core.apply(CoreAction::SetFloatingRect {
                        window_id: win_id,
                        rect: new_rect,
                    }) {
                        sent_configure = effects.iter().any(
                            |e| matches!(e, Effect::ConfigureWindow { id, .. } if *id == win_id),
                        );
                        self.execute_effects(effects);
                    }
                }
                if let Some(reorder) = reorder {
                    let _ = apply_x11_floating_reorder(self, xid, reorder);
                }
                if !sent_configure {
                    let _ = window.configure(None);
                }
            } else {
                // Tiled/fullscreen windows stay locked to their compositor-assigned slot;
                // send synthetic ConfigureNotify with the authoritative geometry.
                if let Some(slot) = current_window_slot_rect(self, win_id) {
                    let _ = window.configure(x11_configure_rect(slot, window.frame_extents()));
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
            self.surface_topology_generation = self.surface_topology_generation.wrapping_add(1);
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
            let new_rect = Rect::new(
                geometry.loc.x,
                geometry.loc.y,
                geometry.size.w,
                geometry.size.h,
            );
            let prev_rect = self.override_redirect_rects.insert(xid, new_rect);
            if let Some(prev) = prev_rect {
                self.request_redraw_for_rect(prev);
            }
            if prev_rect != Some(new_rect) {
                self.request_redraw_for_rect(new_rect);
            }
            return;
        }

        if !self.interactive_resize_active
            && geometry.size.w > 0
            && geometry.size.h > 0
            && let Some(&win_id) = self.x11_window_to_window.get(&window.window_id())
        {
            self.apply_core_event(CoreEvent::FloatingSizeCommitted {
                window_id: win_id,
                content_size: x11_content_size_from_outer(geometry.size, window.frame_extents()),
            });
        }
    }

    fn property_notify(&mut self, _xwm: XwmId, window: X11Surface, property: WmWindowProperty) {
        if window.is_override_redirect() {
            self.surface_topology_generation = self.surface_topology_generation.wrapping_add(1);
            if property == WmWindowProperty::Opacity {
                let xid = window.window_id();
                let rect = self
                    .override_redirect_rects
                    .get(&xid)
                    .copied()
                    .unwrap_or_else(|| {
                        let geo = window.last_configure();
                        Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h)
                    });
                self.request_redraw_for_rect(rect);
            }
            if matches!(
                property,
                WmWindowProperty::Opacity
                    | WmWindowProperty::Hints
                    | WmWindowProperty::Protocols
                    | WmWindowProperty::WindowType
            ) && !or_wants_focus(&window)
                && self
                    .focus_arbiter
                    .remove_or_keyboard_focus(window.window_id())
            {
                self.reevaluate_focus();
            }
            return;
        }
        match property {
            WmWindowProperty::Opacity => {
                if let Some(&win_id) = self.x11_window_to_window.get(&window.window_id())
                    && let Some(mid) = self.core.monitor_for_window(win_id)
                {
                    self.redraw_requested.insert(mid);
                }
            }
            WmWindowProperty::Hints => {
                if let Some(&win_id) = self.x11_window_to_window.get(&window.window_id()) {
                    if let Some(win) = self.core.windows.get_mut(win_id) {
                        win.focus_on_activate = window.input_model() != WmInputModel::None;
                    }
                    let meta = extract_x11_window_meta(self, &window);
                    self.apply_core_event(CoreEvent::WindowMetaUpdated {
                        window_id: win_id,
                        meta,
                    });
                    let urgent =
                        window.hints().is_some_and(|h| h.urgent) || window.demands_attention();
                    self.apply_core_event(CoreEvent::WindowUrgencyChanged {
                        window_id: win_id,
                        urgent,
                    });
                }
            }
            WmWindowProperty::Protocols => {
                if let Some(&win_id) = self.x11_window_to_window.get(&window.window_id())
                    && let Some(win) = self.core.windows.get_mut(win_id)
                {
                    win.focus_on_activate = window.input_model() != WmInputModel::None;
                }
            }
            WmWindowProperty::StartupId => {
                if let Some(&win_id) = self.x11_window_to_window.get(&window.window_id())
                    && let Some(raw_token) = window.startup_id()
                {
                    let _ = apply_x11_startup_id_to_mapped_window(self, win_id, &raw_token);
                }
            }
            WmWindowProperty::NormalHints => {
                if let Some(&win_id) = self.x11_window_to_window.get(&window.window_id()) {
                    let meta = extract_x11_window_meta(self, &window);
                    self.apply_core_event(CoreEvent::WindowMetaUpdated {
                        window_id: win_id,
                        meta,
                    });
                    self.sync_window_size_hints(win_id);
                }
            }
            WmWindowProperty::FrameExtents => {
                if let Some(&win_id) = self.x11_window_to_window.get(&window.window_id()) {
                    self.sync_window_size_hints(win_id);
                    if let Some(slot) = current_window_slot_rect(self, win_id)
                        && let Err(err) =
                            window.configure(x11_configure_rect(slot, window.frame_extents()))
                    {
                        warn!(
                            "failed to reconfigure X11 window {} after _GTK_FRAME_EXTENTS update: {err}",
                            window.window_id()
                        );
                    }
                    if let Some(mid) = self.core.monitor_for_window(win_id) {
                        self.redraw_requested.insert(mid);
                    }
                }
            }
            WmWindowProperty::Title
            | WmWindowProperty::Class
            | WmWindowProperty::WindowType
            | WmWindowProperty::TransientFor => {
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
        if self.is_session_locked() {
            debug!("ignoring X11 fullscreen_request while session is locked");
            return;
        }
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
        if self.is_session_locked() {
            debug!("ignoring X11 unfullscreen_request while session is locked");
            return;
        }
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
            let _ = window.configure(x11_configure_rect(slot, window.frame_extents()));
        }
    }

    fn unmaximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_maximized(false);
    }

    fn minimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        // Tiling compositor does not minimize windows; re-assert `WM_STATE = NormalState`
        // so clients awaiting a `PropertyNotify(WM_STATE)` (e.g. Wine) clear their pending
        // WM_STATE transition and continue accepting `WM_TAKE_FOCUS`.
        debug!(
            xid = window.window_id(),
            "declining X11 minimize_request; re-asserting NormalState"
        );
        let _ = window.set_hidden(false);
    }

    fn unminimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        debug!(
            xid = window.window_id(),
            "acknowledging X11 unminimize_request with NormalState"
        );
        let _ = window.set_hidden(false);
    }

    fn above_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if self.is_session_locked() {
            debug!("ignoring X11 above_request while session is locked");
            return;
        }
        if let Err(err) = window.set_above(true) {
            warn!(
                "failed to set X11 above state for {}: {err}",
                window.window_id()
            );
        }
        let _ = apply_x11_above(self, window.window_id(), true);
    }

    fn unabove_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if self.is_session_locked() {
            debug!("ignoring X11 unabove_request while session is locked");
            return;
        }
        if let Err(err) = window.set_above(false) {
            warn!(
                "failed to clear X11 above state for {}: {err}",
                window.window_id()
            );
        }
        let _ = apply_x11_above(self, window.window_id(), false);
    }

    fn demands_attention_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if self.is_session_locked() {
            debug!("ignoring X11 demands_attention_request while session is locked");
            return;
        }
        let xid = window.window_id();
        if let Some(&win_id) = self.x11_window_to_window.get(&xid)
            && self.core.derived_focused_window() == Some(win_id)
        {
            let _ = window.set_demands_attention(false);
            return;
        }
        if let Err(err) = window.set_demands_attention(true) {
            warn!("failed to set X11 demands_attention state for {xid}: {err}");
        }
        let _ = apply_x11_demands_attention(self, xid, true);
    }

    fn undemands_attention_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if self.is_session_locked() {
            debug!("ignoring X11 undemands_attention_request while session is locked");
            return;
        }
        let xid = window.window_id();
        if let Err(err) = window.set_demands_attention(false) {
            warn!("failed to clear X11 demands_attention state for {xid}: {err}");
        }
        let _ = apply_x11_demands_attention(self, xid, false);
    }

    fn active_window_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _timestamp: u32,
        _currently_active_window: Option<X11Surface>,
    ) {
        if window.input_model() == WmInputModel::None {
            debug!(
                xid = window.window_id(),
                "ignoring X11 active_window_request for ICCCM No-Input window"
            );
            return;
        }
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
            self.dismiss_popup_grabs();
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
            pointer::set_compositor_cursor(self, CursorIcon::Grabbing);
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

        let (resize_left, resize_right, resize_top, resize_bottom, cursor_icon) = match edges {
            X11ResizeEdge::Top => (false, false, true, false, CursorIcon::NsResize),
            X11ResizeEdge::Bottom => (false, false, false, true, CursorIcon::NsResize),
            X11ResizeEdge::Left => (true, false, false, false, CursorIcon::EwResize),
            X11ResizeEdge::Right => (false, true, false, false, CursorIcon::EwResize),
            X11ResizeEdge::TopLeft => (true, false, true, false, CursorIcon::NwseResize),
            X11ResizeEdge::BottomRight => (false, true, false, true, CursorIcon::NwseResize),
            X11ResizeEdge::TopRight => (false, true, true, false, CursorIcon::NeswResize),
            X11ResizeEdge::BottomLeft => (true, false, false, true, CursorIcon::NeswResize),
        };

        self.dismiss_popup_grabs();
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
        pointer::set_compositor_cursor(self, cursor_icon);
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
        if self.xwayland_enabled && self.config.xwayland.enabled && self.running {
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

        state.focus_arbiter.clear_ephemeral_focus();
        state.dismiss_popup_grabs_without_reevaluate();
        state.apply_core_event(CoreEvent::PointerFocusWindow { window_id: win_id });
        state.reevaluate_focus();
        true
    } else if state.core.is_in_ring(win_id) {
        state.focus_arbiter.clear_ephemeral_focus();
        state.dismiss_popup_grabs_without_reevaluate();
        let effects = state.core.activate_ring_window(win_id);
        state.execute_effects(effects);
        state.reevaluate_focus();
        true
    } else if state.core.is_hud_window(win_id) {
        state.focus_arbiter.clear_ephemeral_focus();
        state.dismiss_popup_grabs_without_reevaluate();
        let effects = state.core.activate_hud_window(win_id);
        state.execute_effects(effects);
        state.reevaluate_focus();
        true
    } else {
        false
    }
}

/// Apply a late `_NET_STARTUP_ID` property update to an already-mapped X11 window.
///
/// Consumes a matching live startup token from both `startup_activation_tokens` and
/// `xdg_activation_state`, moving the window to its originating workspace unless an explicit
/// `window-rule` `workspace`, `ring`, or `hud` directive takes precedence (or the session is locked).
pub(crate) fn apply_x11_startup_id_to_mapped_window(
    state: &mut LeafState,
    win_id: WindowId,
    raw_token: &str,
) -> bool {
    if state.is_session_locked() {
        debug!("ignoring X11 _NET_STARTUP_ID update while session is locked");
        return false;
    }
    let Some(target_ws) = desktop_protocols::consume_startup_activation_token(state, raw_token)
    else {
        return false;
    };
    let Some(win) = state.core.windows.get(win_id) else {
        return false;
    };
    if !state.core.is_in_ring(win_id)
        && !state.core.is_hud_window(win_id)
        && !win.explicit_workspace_rule
        && win.workspace != Some(target_ws)
        && let Some(ws_name) = state.core.workspaces.get(target_ws).map(|w| w.name.clone())
    {
        let _ = state.apply_core_action(CoreAction::MoveToWorkspace {
            name: ws_name,
            target: Some(NodeSelector::Window(win_id)),
        });
    }
    true
}

/// Apply an X11 `_NET_WM_STATE_DEMANDS_ATTENTION` transition to a managed window by XID.
///
/// Returns `false` while session-locked or when `xid` is not a managed window.
pub(crate) fn apply_x11_demands_attention(state: &mut LeafState, xid: u32, urgent: bool) -> bool {
    if state.is_session_locked() {
        debug!("ignoring X11 _NET_WM_STATE_DEMANDS_ATTENTION while session is locked");
        return false;
    }
    let Some(&win_id) = state.x11_window_to_window.get(&xid) else {
        return false;
    };
    state.apply_core_event(CoreEvent::WindowUrgencyChanged {
        window_id: win_id,
        urgent,
    });
    true
}

/// Apply an X11 `_NET_WM_STATE_ABOVE` transition to a managed window by XID.
///
/// Returns `false` while session-locked or when `xid` is not a managed window.
pub(crate) fn apply_x11_above(state: &mut LeafState, xid: u32, above: bool) -> bool {
    if state.is_session_locked() {
        debug!("ignoring X11 _NET_WM_STATE_ABOVE while session is locked");
        return false;
    }
    let Some(&win_id) = state.x11_window_to_window.get(&xid) else {
        return false;
    };
    state.apply_core_event(CoreEvent::WindowAboveChanged {
        window_id: win_id,
        above,
    });
    true
}

/// Map a Smithay X11 `ConfigureRequest` [`Reorder`] directive to `leaf-core`'s
/// protocol-agnostic [`FloatingReorder`], resolving sibling X11 window IDs via `x11_to_window`.
#[must_use]
pub(crate) fn map_x11_reorder(
    reorder: Reorder,
    x11_to_window: &HashMap<u32, WindowId>,
) -> Option<FloatingReorder> {
    match reorder {
        Reorder::Top => Some(FloatingReorder::Top),
        Reorder::Bottom => Some(FloatingReorder::Bottom),
        Reorder::Above(xid) => x11_to_window.get(&xid).copied().map(FloatingReorder::Above),
        Reorder::Below(xid) => x11_to_window.get(&xid).copied().map(FloatingReorder::Below),
    }
}

/// Apply an X11 `ConfigureRequest` stacking [`Reorder`] to a managed floating window by XID.
///
/// Returns `false` while session-locked, when `xid` is unmanaged/tiled, or when a sibling XID
/// does not resolve to a managed window.
pub(crate) fn apply_x11_floating_reorder(
    state: &mut LeafState,
    xid: u32,
    reorder: Reorder,
) -> bool {
    if state.is_session_locked() {
        debug!("ignoring X11 ConfigureRequest reorder while session is locked");
        return false;
    }
    let Some(&win_id) = state.x11_window_to_window.get(&xid) else {
        return false;
    };
    if !state
        .core
        .windows
        .get(win_id)
        .is_some_and(|win| win.floating)
    {
        return false;
    }
    let Some(core_reorder) = map_x11_reorder(reorder, &state.x11_window_to_window) else {
        return false;
    };
    state.apply_core_event(CoreEvent::FloatingReorder {
        window_id: win_id,
        reorder: core_reorder,
    });
    state.sync_x11_stacking_order();
    true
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

        // Hide `w1` in the Ring, switch to workspace "2", then activate `xid` -> reveals on "2".
        comp.state_mut()
            .apply_core_action(CoreAction::RingToggleWindow { target: None })
            .unwrap();
        assert!(comp.state().core.is_in_ring(w1));
        assert!(comp.state().core.ring_monitor.is_none());
        comp.state_mut()
            .apply_core_action(CoreAction::FocusWorkspace {
                name: "2".to_string(),
            })
            .unwrap();
        assert!(activate_x11_window_by_xid(comp.state_mut(), xid));
        assert!(comp.state().core.is_in_ring(w1));
        assert_eq!(
            comp.state().core.ring_monitor,
            comp.state().core.focused_monitor
        );
        assert_eq!(comp.state().core.derived_focused_window(), Some(w1));
        assert!(comp.state().core.windows[w1].workspace.is_none());
    }

    #[test]
    fn resolve_xwayland_scale_policies() {
        // Empty output list defaults to 1.0 for Auto and Integer.
        assert_eq!(resolve_xwayland_scale(XWaylandScale::Auto, []), 1.0);
        assert_eq!(resolve_xwayland_scale(XWaylandScale::Integer, []), 1.0);
        assert_eq!(resolve_xwayland_scale(XWaylandScale::Fixed(1.5), []), 1.5);

        // Single 1.0x output remains 1.0.
        assert_eq!(resolve_xwayland_scale(XWaylandScale::Auto, [1.0]), 1.0);
        assert_eq!(resolve_xwayland_scale(XWaylandScale::Integer, [1.0]), 1.0);

        // Mixed 1.0x + 1.5x outputs: Auto picks max (1.5), Integer ceils to 2.0.
        assert_eq!(resolve_xwayland_scale(XWaylandScale::Auto, [1.0, 1.5]), 1.5);
        assert_eq!(
            resolve_xwayland_scale(XWaylandScale::Integer, [1.0, 1.5]),
            2.0
        );

        // Mixed 1.25x + 2.0x outputs.
        assert_eq!(
            resolve_xwayland_scale(XWaylandScale::Auto, [1.25, 2.0]),
            2.0
        );
        assert_eq!(
            resolve_xwayland_scale(XWaylandScale::Integer, [1.25, 2.0]),
            2.0
        );

        // Sub-1.0 output scale is clamped to 1.0.
        assert_eq!(resolve_xwayland_scale(XWaylandScale::Auto, [0.5]), 1.0);
        assert_eq!(resolve_xwayland_scale(XWaylandScale::Integer, [0.5]), 1.0);

        // Fixed overrides output scales; invalid Fixed falls back to 1.0.
        assert_eq!(
            resolve_xwayland_scale(XWaylandScale::Fixed(1.0), [2.0]),
            1.0
        );
        assert_eq!(
            resolve_xwayland_scale(XWaylandScale::Fixed(1.75), [1.0]),
            1.75
        );
        assert_eq!(
            resolve_xwayland_scale(XWaylandScale::Fixed(0.0), [2.0]),
            1.0
        );
        assert_eq!(
            resolve_xwayland_scale(XWaylandScale::Fixed(f64::NAN), [2.0]),
            1.0
        );
    }

    #[test]
    fn compute_xsettings_dpi_values() {
        let s1 = compute_xsettings_dpi(1.0);
        assert_eq!(s1.resource_dpi, 96);
        assert_eq!(s1.xft_dpi, 98_304);
        assert_eq!(s1.gdk_window_scaling_factor, 1);
        assert_eq!(s1.gdk_unscaled_dpi, 98_304);

        let s15 = compute_xsettings_dpi(1.5);
        assert_eq!(s15.resource_dpi, 144);
        assert_eq!(s15.xft_dpi, 147_456);
        assert_eq!(s15.gdk_window_scaling_factor, 1);
        assert_eq!(s15.gdk_unscaled_dpi, 147_456);

        let s2 = compute_xsettings_dpi(2.0);
        assert_eq!(s2.resource_dpi, 192);
        assert_eq!(s2.xft_dpi, 196_608);
        assert_eq!(s2.gdk_window_scaling_factor, 2);
        assert_eq!(s2.gdk_unscaled_dpi, 98_304);

        // Non-finite or non-positive falls back cleanly to 1.0 (96 DPI).
        assert_eq!(compute_xsettings_dpi(0.0), s1);
        assert_eq!(compute_xsettings_dpi(f64::NAN), s1);
    }

    #[test]
    fn merge_resource_manager_xwayland_props_preserves_unrelated_keys() {
        assert_eq!(
            merge_resource_manager_xwayland_props("", 144, Some("Adwaita"), 36),
            "Xft.dpi:\t144\nXcursor.size:\t36\nXcursor.theme:\tAdwaita\n"
        );

        let existing = "! comment\nXcursor.theme:\tAdwaita\n*background:\t#161920\n";
        let merged = merge_resource_manager_xwayland_props(existing, 192, None, 48);
        assert_eq!(
            merged,
            "! comment\nXcursor.theme:\tAdwaita\n*background:\t#161920\nXft.dpi:\t192\nXcursor.size:\t48\n"
        );

        // Replaces in-place and deduplicates duplicate Xft.dpi / Xcursor.size / Xcursor.theme entries.
        let with_dup = "Xcursor.size: 16\nXft.dpi: 96\nXft.antialias: 1\n  Xft.dpi :\t120\nXcursor.theme: Old\nXcursor.size: 24\n";
        let replaced = merge_resource_manager_xwayland_props(with_dup, 144, Some("Yaru"), 36);
        assert_eq!(
            replaced,
            "Xcursor.size:\t36\nXft.dpi:\t144\nXft.antialias: 1\nXcursor.theme:\tYaru\n"
        );
    }

    #[test]
    fn spawn_exports_desktop_startup_id_matching_xdg_activation_token_and_clears_when_locked() {
        use std::time::Instant;
        use std::{env, fs, process};

        use crate::SessionLockState;
        use crate::input;

        let mut comp = HeadlessCompositor::new(Config::default());
        comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

        // Even if user config tries to override DESKTOP_STARTUP_ID, compositor-minted token wins.
        comp.state_mut().config.environment.insert(
            "DESKTOP_STARTUP_ID".to_string(),
            Some("stale-user-token".to_string()),
        );

        let out_unlocked = env::temp_dir().join(format!(
            "leaf-startup-id-unlocked-{}-{:?}.txt",
            process::id(),
            thread::current().id()
        ));
        let _ = fs::remove_file(&out_unlocked);
        let script = format!(
            "printf '%s\\n%s\\n' \"$XDG_ACTIVATION_TOKEN\" \"$DESKTOP_STARTUP_ID\" > '{}'",
            out_unlocked.display()
        );
        input::spawn_command_in_dir(
            comp.state_mut(),
            &["sh".to_string(), "-c".to_string(), script],
            None,
        )
        .expect("spawn_command_in_dir should succeed");

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut contents = String::new();
        while Instant::now() < deadline {
            if let Ok(text) = fs::read_to_string(&out_unlocked)
                && text.lines().count() >= 2
            {
                contents = text;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = fs::remove_file(&out_unlocked);
        let lines: Vec<&str> = contents.lines().collect();
        assert_eq!(lines.len(), 2, "expected both startup env vars written");
        assert!(!lines[0].is_empty(), "XDG_ACTIVATION_TOKEN must be minted");
        assert_eq!(
            lines[0], lines[1],
            "DESKTOP_STARTUP_ID must match XDG_ACTIVATION_TOKEN"
        );
        assert_ne!(lines[1], "stale-user-token");

        // While session-locked, no token is minted and stale DESKTOP_STARTUP_ID is stripped.
        comp.state_mut().session_lock = SessionLockState::LockedClientDied;
        let out_locked = env::temp_dir().join(format!(
            "leaf-startup-id-locked-{}-{:?}.txt",
            process::id(),
            thread::current().id()
        ));
        let _ = fs::remove_file(&out_locked);
        let script_locked = format!(
            "printf 'XDG=%s\\nDESK=%s\\n' \"${{XDG_ACTIVATION_TOKEN:-UNSET}}\" \"${{DESKTOP_STARTUP_ID:-UNSET}}\" > '{}'",
            out_locked.display()
        );
        input::spawn_command_in_dir(
            comp.state_mut(),
            &["sh".to_string(), "-c".to_string(), script_locked],
            None,
        )
        .expect("spawn_command_in_dir should succeed while locked");

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut locked_contents = String::new();
        while Instant::now() < deadline {
            if let Ok(text) = fs::read_to_string(&out_locked)
                && text.lines().count() >= 2
            {
                locked_contents = text;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = fs::remove_file(&out_locked);
        assert_eq!(locked_contents, "XDG=UNSET\nDESK=UNSET\n");
    }

    #[test]
    fn x11_startup_id_binds_origin_workspace_consumes_both_tables_and_respects_rules() {
        use std::time::Instant;

        use leaf_core::{RuleAction, RuleMatcher, WindowRule};
        use smithay::wayland::xdg_activation::XdgActivationTokenData;

        use crate::SessionLockState;

        let mut comp = HeadlessCompositor::new(Config::default());
        comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

        let ws1 = comp.state().core.active_or_fallback_workspace();
        let token = desktop_protocols::mint_startup_activation_token(comp.state_mut())
            .expect("startup token should mint on workspace 1");

        // User switches to workspace "2" before the X11 app maps.
        comp.state_mut()
            .apply_core_action(CoreAction::FocusWorkspace {
                name: "2".to_string(),
            })
            .unwrap();
        let ws2 = comp.state().core.active_or_fallback_workspace();
        assert_ne!(ws1, ws2);

        // Consuming via `_NET_STARTUP_ID` resolves ws1 and removes from BOTH maps so a hybrid
        // client cannot consume the same token twice.
        let resolved =
            desktop_protocols::consume_startup_activation_token(comp.state_mut(), token.as_str());
        assert_eq!(resolved, Some(ws1));
        assert!(!comp.state().startup_activation_tokens.contains_key(&token));
        assert!(
            comp.state()
                .xdg_activation_state
                .data_for_token(&token)
                .is_none(),
            "consumed _NET_STARTUP_ID must also be removed from xdg_activation_state"
        );
        assert_eq!(
            desktop_protocols::consume_startup_activation_token(comp.state_mut(), token.as_str()),
            None,
            "startup token must be single-use"
        );

        // Expired startup tokens (>60s) are pruned and return None.
        let (real_expired_tok, _) =
            comp.state_mut()
                .xdg_activation_state
                .create_external_token(XdgActivationTokenData {
                    timestamp: Instant::now() - Duration::from_secs(61),
                    ..Default::default()
                });
        let real_expired_tok = real_expired_tok.clone();
        comp.state_mut()
            .startup_activation_tokens
            .insert(real_expired_tok.clone(), ws1);
        assert_eq!(
            desktop_protocols::consume_startup_activation_token(
                comp.state_mut(),
                real_expired_tok.as_str()
            ),
            None
        );
        assert!(
            !comp
                .state()
                .startup_activation_tokens
                .contains_key(&real_expired_tok)
        );

        // Late `_NET_STARTUP_ID` property update moves a mapped window to its originating workspace
        // unless blocked by session lock or explicit `window-rule` `workspace`/`ring`.
        let tok_late = desktop_protocols::mint_startup_activation_token(comp.state_mut()).unwrap();
        // tok_late is bound to ws2; switch back to ws1 and map a window there.
        comp.state_mut()
            .apply_core_action(CoreAction::FocusWorkspace {
                name: "1".to_string(),
            })
            .unwrap();
        let (w_late, effects) = comp
            .state_mut()
            .core
            .on_window_pending(WindowMeta::default());
        comp.state_mut().execute_effects(effects);
        comp.state_mut()
            .apply_core_event(CoreEvent::WindowActivated { window_id: w_late });
        assert_eq!(comp.state().core.windows[w_late].workspace, Some(ws1));

        // Blocked while session-locked (token remains unconsumed).
        comp.state_mut().session_lock = SessionLockState::LockedClientDied;
        assert!(!apply_x11_startup_id_to_mapped_window(
            comp.state_mut(),
            w_late,
            tok_late.as_str()
        ));
        assert_eq!(comp.state().core.windows[w_late].workspace, Some(ws1));

        // Unlocked: moves w_late to ws2.
        comp.state_mut().session_lock = SessionLockState::Unlocked;
        assert!(apply_x11_startup_id_to_mapped_window(
            comp.state_mut(),
            w_late,
            tok_late.as_str()
        ));
        assert_eq!(comp.state().core.windows[w_late].workspace, Some(ws2));

        // Explicit `window-rule` `workspace` takes precedence over `_NET_STARTUP_ID`.
        let tok_ruled = desktop_protocols::mint_startup_activation_token(comp.state_mut()).unwrap();
        comp.state_mut()
            .apply_core_action(CoreAction::AddOneShotRule {
                rule: WindowRule {
                    matcher: RuleMatcher {
                        app_id: Some("^PinnedX11$".to_string()),
                        ..RuleMatcher::default()
                    },
                    action: RuleAction {
                        workspace: Some("3".to_string()),
                        ..RuleAction::default()
                    },
                    one_shot: true,
                },
            })
            .unwrap();
        let meta_ruled = build_x11_window_meta(&X11MetaInput {
            class: Some("PinnedX11"),
            ..X11MetaInput::default()
        });
        let (w_ruled, effects) = comp
            .state_mut()
            .core
            .on_window_pending_in_workspace(meta_ruled, Some(ws2));
        comp.state_mut().execute_effects(effects);
        comp.state_mut()
            .apply_core_event(CoreEvent::WindowActivated { window_id: w_ruled });
        let ws_ruled = comp.state().core.windows[w_ruled].workspace.unwrap();
        assert_eq!(comp.state().core.workspaces[ws_ruled].name, "3");
        // Even a late `_NET_STARTUP_ID` update must not override `explicit_workspace_rule`.
        assert!(apply_x11_startup_id_to_mapped_window(
            comp.state_mut(),
            w_ruled,
            tok_ruled.as_str()
        ));
        assert_eq!(comp.state().core.windows[w_ruled].workspace, Some(ws_ruled));
    }

    #[test]
    fn x11_demands_attention_and_above_transitions_respect_lock_and_focus() {
        use leaf_core::compute_layout;

        use crate::SessionLockState;

        let mut comp = HeadlessCompositor::new(Config::default());
        let mid = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

        let spawn_x11_floating = |comp: &mut HeadlessCompositor, xid: u32| -> WindowId {
            let meta = build_x11_window_meta(&X11MetaInput {
                class: Some("FloatApp"),
                wm_window_type: Some(WmWindowType::Dialog),
                ..X11MetaInput::default()
            });
            let (wid, effects) = comp.state_mut().core.on_window_pending(meta);
            comp.state_mut().execute_effects(effects);
            comp.state_mut()
                .apply_core_event(CoreEvent::WindowActivated { window_id: wid });
            comp.state_mut().x11_window_to_window.insert(xid, wid);
            wid
        };

        let f1 = spawn_x11_floating(&mut comp, 0x1001);
        let f2 = spawn_x11_floating(&mut comp, 0x1002);
        // f2 is focused, f1 is unfocused.
        assert_eq!(comp.state().core.derived_focused_window(), Some(f2));

        // Demands attention on unfocused f1 sets urgent; on focused f2 does not set urgent.
        assert!(apply_x11_demands_attention(comp.state_mut(), 0x1001, true));
        assert!(comp.state().core.windows[f1].urgent);
        assert!(apply_x11_demands_attention(comp.state_mut(), 0x1002, true));
        assert!(!comp.state().core.windows[f2].urgent);

        // Blocked while session-locked.
        comp.state_mut().session_lock = SessionLockState::LockedClientDied;
        assert!(!apply_x11_demands_attention(
            comp.state_mut(),
            0x1001,
            false
        ));
        assert!(comp.state().core.windows[f1].urgent);
        assert!(!apply_x11_above(comp.state_mut(), 0x1001, true));
        assert!(!comp.state().core.windows[f1].always_above);

        // Unlocked: clear demands attention and toggle always_above.
        comp.state_mut().session_lock = SessionLockState::Unlocked;
        assert!(apply_x11_demands_attention(comp.state_mut(), 0x1001, false));
        assert!(!comp.state().core.windows[f1].urgent);

        assert!(apply_x11_above(comp.state_mut(), 0x1001, true));
        assert!(comp.state().core.windows[f1].always_above);
        let floating_order: Vec<WindowId> = compute_layout(&comp.state().core, mid)
            .unwrap()
            .floating
            .into_iter()
            .map(|fl| fl.window_id)
            .collect();
        assert_eq!(floating_order, vec![f2, f1]);

        assert!(apply_x11_above(comp.state_mut(), 0x1001, false));
        assert!(!comp.state().core.windows[f1].always_above);
    }

    #[test]
    fn x11_reorder_maps_and_reorders_floating_only() {
        use leaf_core::compute_layout;

        use crate::SessionLockState;

        let mut comp = HeadlessCompositor::new(Config::default());
        let mid = comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));

        let (tiled, effects) = comp
            .state_mut()
            .core
            .on_window_pending(WindowMeta::default());
        comp.state_mut().execute_effects(effects);
        comp.state_mut()
            .apply_core_event(CoreEvent::WindowActivated { window_id: tiled });
        comp.state_mut().x11_window_to_window.insert(0x2000, tiled);

        let spawn_x11_floating = |comp: &mut HeadlessCompositor, xid: u32| -> WindowId {
            let meta = build_x11_window_meta(&X11MetaInput {
                class: Some("FloatApp"),
                wm_window_type: Some(WmWindowType::Dialog),
                ..X11MetaInput::default()
            });
            let (wid, effects) = comp.state_mut().core.on_window_pending(meta);
            comp.state_mut().execute_effects(effects);
            comp.state_mut()
                .apply_core_event(CoreEvent::WindowActivated { window_id: wid });
            comp.state_mut().x11_window_to_window.insert(xid, wid);
            wid
        };

        let f1 = spawn_x11_floating(&mut comp, 0x2001);
        let f2 = spawn_x11_floating(&mut comp, 0x2002);
        let f3 = spawn_x11_floating(&mut comp, 0x2003);

        // Verify map_x11_reorder for all variants + unknown sibling.
        let map = &comp.state().x11_window_to_window;
        assert_eq!(
            map_x11_reorder(Reorder::Top, map),
            Some(FloatingReorder::Top)
        );
        assert_eq!(
            map_x11_reorder(Reorder::Bottom, map),
            Some(FloatingReorder::Bottom)
        );
        assert_eq!(
            map_x11_reorder(Reorder::Above(0x2002), map),
            Some(FloatingReorder::Above(f2))
        );
        assert_eq!(
            map_x11_reorder(Reorder::Below(0x2003), map),
            Some(FloatingReorder::Below(f3))
        );
        assert_eq!(map_x11_reorder(Reorder::Above(0xDEAD), map), None);

        let order = |c: &HeadlessCompositor| -> Vec<WindowId> {
            compute_layout(&c.state().core, mid)
                .unwrap()
                .floating
                .into_iter()
                .map(|fl| fl.window_id)
                .collect()
        };
        assert_eq!(order(&comp), vec![f1, f2, f3]);

        // Reorder floating windows via X11 XIDs.
        assert!(apply_x11_floating_reorder(
            comp.state_mut(),
            0x2001,
            Reorder::Top
        ));
        assert_eq!(order(&comp), vec![f2, f3, f1]);

        assert!(apply_x11_floating_reorder(
            comp.state_mut(),
            0x2001,
            Reorder::Below(0x2003)
        ));
        assert_eq!(order(&comp), vec![f2, f1, f3]);

        // Tiled window, unknown XID, unknown sibling, and session-locked are rejected.
        assert!(!apply_x11_floating_reorder(
            comp.state_mut(),
            0x2000,
            Reorder::Top
        ));
        assert!(!apply_x11_floating_reorder(
            comp.state_mut(),
            0xDEAD,
            Reorder::Top
        ));
        assert!(!apply_x11_floating_reorder(
            comp.state_mut(),
            0x2001,
            Reorder::Above(0xDEAD)
        ));

        comp.state_mut().session_lock = SessionLockState::LockedClientDied;
        assert!(!apply_x11_floating_reorder(
            comp.state_mut(),
            0x2001,
            Reorder::Bottom
        ));
        assert_eq!(order(&comp), vec![f2, f1, f3]);
    }

    #[test]
    fn x11_floating_rect_helpers_saturate_extreme_coordinates() {
        let current = Rect::new(100, 100, 400, 300);
        let workarea = Rect::new(1920, 40, 1920, 1040);

        let min_cfg = x11_configure_request_to_local_floating_rect(
            current,
            workarea,
            4,
            Some(i32::MIN),
            Some(i32::MIN),
            Some(u32::MAX),
            Some(u32::MAX),
        );
        assert_eq!(min_cfg.x, i32::MIN);
        assert_eq!(min_cfg.y, i32::MIN);
        assert_eq!(min_cfg.width, i32::MAX);
        assert_eq!(min_cfg.height, i32::MAX);

        let neg_workarea = Rect::new(-1920, -1080, 1920, 1080);
        let max_cfg = x11_configure_request_to_local_floating_rect(
            current,
            neg_workarea,
            0,
            Some(i32::MAX),
            Some(i32::MAX),
            Some(100),
            Some(100),
        );
        assert_eq!(max_cfg.x, i32::MAX);
        assert_eq!(max_cfg.y, i32::MAX);

        let init_min = x11_initial_floating_rect(current, workarea, 4, i32::MIN, i32::MIN);
        assert_eq!(init_min, Rect::new(0, 0, 400, 300));

        let init_max = x11_initial_floating_rect(current, neg_workarea, 4, i32::MAX, i32::MAX);
        assert_eq!(init_max, Rect::new(1520, 780, 400, 300));
    }

    #[test]
    fn or_window_wants_focus_policy() {
        for model in [
            WmInputModel::Passive,
            WmInputModel::LocallyActive,
            WmInputModel::GloballyActive,
        ] {
            for win_type in [
                None,
                Some(WmWindowType::Dialog),
                Some(WmWindowType::Normal),
                Some(WmWindowType::Toolbar),
            ] {
                assert!(
                    or_window_wants_focus(model, None, win_type),
                    "expected focusable for model={model:?}, type={win_type:?}"
                );
                assert!(
                    or_window_wants_focus(model, Some(u32::MAX), win_type),
                    "expected focusable with full opacity for model={model:?}, type={win_type:?}"
                );
                assert!(
                    !or_window_wants_focus(model, Some(0), win_type),
                    "zero-opacity OR window must never want focus"
                );
            }
        }

        // `WmInputModel::None` must never want focus regardless of type/opacity.
        assert!(!or_window_wants_focus(WmInputModel::None, None, None));
        assert!(!or_window_wants_focus(
            WmInputModel::None,
            Some(u32::MAX),
            Some(WmWindowType::Normal)
        ));

        // Non-focusable overlay and menu/dropdown/combo OR window types must never steal
        // keyboard focus from their parent window (matching wlroots/sway policy).
        for blocked_type in [
            WmWindowType::Combo,
            WmWindowType::Desktop,
            WmWindowType::Dnd,
            WmWindowType::Dock,
            WmWindowType::DropdownMenu,
            WmWindowType::Menu,
            WmWindowType::Notification,
            WmWindowType::PopupMenu,
            WmWindowType::Splash,
            WmWindowType::Tooltip,
            WmWindowType::Utility,
        ] {
            assert!(
                !or_window_wants_focus(WmInputModel::Passive, None, Some(blocked_type)),
                "OR window of type {blocked_type:?} must not want keyboard focus"
            );
        }
    }

    #[test]
    fn x11_frame_extents_math_round_trips_and_clamps() {
        let zero = FrameExtents::<i32, Logical>::default();
        let slot = Rect::new(2, 29, 1276, 523);
        assert_eq!(x11_frame_extents_offset(zero), Point::from((0, 0)));
        assert_eq!(
            x11_configure_rect(slot, zero),
            Rectangle::new((2, 29).into(), (1276, 523).into())
        );

        // Asymmetric Electron/Chromium extents (left=24, right=24, top=15, bottom=48).
        let extents = FrameExtents::<i32, Logical>::new(24, 24, 15, 48);
        assert_eq!(x11_frame_extents_offset(extents), Point::from((24, 15)));
        let configured = x11_configure_rect(slot, extents);
        assert_eq!(
            configured,
            Rectangle::new((-22, 14).into(), (1324, 586).into())
        );

        // ConfigureNotify outer size strips back to exact content size (no floating growth loop).
        assert_eq!(
            x11_content_size_from_outer(configured.size, extents),
            CoreSize::new(1276, 523)
        );
        // Oversized extents clamp content size to at least 1x1.
        assert_eq!(
            x11_content_size_from_outer(Size::from((10, 10)), extents),
            CoreSize::new(1, 1)
        );

        // WM_NORMAL_HINTS outer hints preserve 0 (unconstrained) and strip extents from positive axes.
        assert_eq!(
            x11_size_hint_from_outer(Size::from((0, 0)), extents),
            Size::from((0, 0))
        );
        assert_eq!(
            x11_size_hint_from_outer(Size::from((432, 312)), extents),
            Size::from((384, 249))
        );
        assert_eq!(
            x11_size_hint_from_outer(Size::from((0, 20)), extents),
            Size::from((0, 1))
        );

        // Incoming floating ConfigureRequest outer coordinates strip cleanly to content coordinates.
        let (cx, cy, cw, ch) = x11_strip_frame_extents_from_request(
            Some(configured.loc.x),
            Some(configured.loc.y),
            Some(configured.size.w as u32),
            Some(configured.size.h as u32),
            extents,
        );
        assert_eq!((cx, cy, cw, ch), (Some(2), Some(29), Some(1276), Some(523)));
    }
}
