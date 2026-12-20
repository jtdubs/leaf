//! `zwp_text_input_v3` and `zwp_input_method_v2` handlers and IME candidate popup placement.

use leaf_core::{MonitorId, Rect};
use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle};
use smithay::wayland::compositor::{self, SubsurfaceCachedState};
use smithay::wayland::input_method::{InputMethodHandler, PopupSurface as ImePopupSurface};
use smithay::wayland::text_input::TextInputActivation;
use tracing::debug;

use crate::state::{LeafState, ManagedWindow, root_surface_of};

/// Walk up subsurface parents to find the root `WlSurface` and accumulate
/// `SubsurfaceCachedState::location` offsets from `surface` up to the root.
fn root_and_subsurface_offset(surface: &WlSurface) -> (WlSurface, Point<i32, Logical>) {
    let mut offset = Point::<i32, Logical>::from((0, 0));
    let mut cur = surface.clone();
    while let Some(parent) = compositor::get_parent(&cur) {
        let loc = compositor::with_states(&cur, |states| {
            states
                .cached_state
                .get::<SubsurfaceCachedState>()
                .current()
                .location
        });
        offset += loc;
        cur = parent;
    }
    (cur, offset)
}

impl TextInputActivation for LeafState {}

impl InputMethodHandler for LeafState {
    fn new_popup(&mut self, surface: ImePopupSurface) {
        self.surface_topology_generation = self.surface_topology_generation.wrapping_add(1);
        self.ime_popups.retain(|p| p.alive() && p != &surface);

        let monitor_id = surface
            .get_parent()
            .and_then(|parent| self.monitor_for_surface(&parent.surface))
            .or(self.core.focused_monitor);

        debug!(
            "IME popup created: {:?} (monitor={monitor_id:?})",
            surface.wl_surface().id()
        );

        self.sync_surface_output(surface.wl_surface(), monitor_id);
        self.ime_popups.push(surface);
        request_ime_redraw(self, monitor_id);
    }

    fn dismiss_popup(&mut self, surface: ImePopupSurface) {
        let monitor_id = surface
            .get_parent()
            .and_then(|parent| self.monitor_for_surface(&parent.surface))
            .or_else(|| self.monitor_for_surface(surface.wl_surface()));

        debug!(
            "IME popup dismissed: {:?} (monitor={monitor_id:?})",
            surface.wl_surface().id()
        );

        self.ime_popups.retain(|p| p.alive() && p != &surface);
        request_ime_redraw(self, monitor_id);
    }

    fn popup_repositioned(&mut self, surface: ImePopupSurface) {
        self.ime_popups.retain(ImePopupSurface::alive);
        if let Some(existing) = self.ime_popups.iter_mut().find(|p| **p == surface) {
            *existing = surface.clone();
        } else if surface.alive() && surface.get_parent().is_some() {
            self.ime_popups.push(surface.clone());
        }

        let monitor_id = surface
            .get_parent()
            .and_then(|parent| self.monitor_for_surface(&parent.surface))
            .or(self.core.focused_monitor);

        self.sync_surface_output(surface.wl_surface(), monitor_id);
        request_ime_redraw(self, monitor_id);
    }

    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        let (root, sub_offset) = root_and_subsurface_offset(parent);
        let Some((_monitor_geo, content_rect)) = self.monitor_and_window_rect_for_surface(&root)
        else {
            return Rectangle::default();
        };
        let win_geo_loc = self
            .surface_to_window
            .get(&root.id())
            .and_then(|wid| self.mapped_windows.get(wid))
            .map_or(Point::from((0, 0)), ManagedWindow::geometry_loc);
        Rectangle::new(
            Point::from((
                content_rect.x - win_geo_loc.x + sub_offset.x,
                content_rect.y - win_geo_loc.y + sub_offset.y,
            )),
            (content_rect.width, content_rect.height).into(),
        )
    }
}

fn request_ime_redraw(state: &mut LeafState, monitor_id: Option<MonitorId>) {
    if state.is_session_locked() {
        return;
    }
    if let Some(mid) = monitor_id {
        state.redraw_requested.insert(mid);
    } else {
        for &mid in state.outputs.keys() {
            state.redraw_requested.insert(mid);
        }
    }
}

/// Read the committed logical size of an IME popup surface, defaulting to `(0, 0)`.
#[must_use]
pub fn popup_surface_size(surface: &WlSurface) -> (i32, i32) {
    compositor::with_states(surface, |states| {
        states
            .data_map
            .get::<RendererSurfaceStateUserData>()
            .and_then(|data| data.lock().ok()?.surface_size())
            .map_or((0, 0), |size| (size.w.max(0), size.h.max(0)))
    })
}

/// Compute the output-clamped global logical origin for an IME candidate popup.
///
/// Places the popup directly below `cursor_rect` (which is surface-local relative to
/// `parent_origin`). If that would overflow `monitor_geometry.bottom()`, flips the popup
/// above `cursor_rect`, then clamps both axes inside `monitor_geometry`.
#[must_use]
pub fn compute_ime_popup_position(
    parent_origin: (i32, i32),
    cursor_rect: Rectangle<i32, Logical>,
    popup_size: (i32, i32),
    monitor_geometry: Rect,
) -> Point<i32, Logical> {
    let cursor_x = parent_origin.0 + cursor_rect.loc.x;
    let cursor_y = parent_origin.1 + cursor_rect.loc.y;
    let cursor_h = cursor_rect.size.h.max(0);
    let popup_w = popup_size.0.max(0);
    let popup_h = popup_size.1.max(0);

    let mut y = cursor_y + cursor_h;
    if y + popup_h > monitor_geometry.bottom() {
        y = cursor_y - popup_h;
    }

    let max_x = (monitor_geometry.right() - popup_w).max(monitor_geometry.x);
    let max_y = (monitor_geometry.bottom() - popup_h).max(monitor_geometry.y);
    let clamped_x = cursor_x.clamp(monitor_geometry.x, max_x);
    let clamped_y = y.clamp(monitor_geometry.y, max_y);

    Point::from((clamped_x, clamped_y))
}

/// Resolve the clamped global logical origin of `popup` on `monitor_id` if it is alive,
/// unlocked, and its parent surface is currently visible on `monitor_id`.
#[must_use]
pub fn resolve_ime_popup_placement(
    state: &LeafState,
    popup: &ImePopupSurface,
    monitor_id: MonitorId,
) -> Option<Point<i32, Logical>> {
    if state.is_session_locked() || !popup.alive() {
        return None;
    }
    let parent = popup.get_parent()?;
    if !state.is_surface_visible(&parent.surface) {
        return None;
    }
    if state.monitor_for_surface(&parent.surface) != Some(monitor_id) {
        return None;
    }

    let (root, sub_offset) = root_and_subsurface_offset(&parent.surface);
    let (monitor_geo, parent_origin) =
        if let Some((mon_geo, content_rect)) = state.monitor_and_window_rect_for_surface(&root) {
            let win_geo_loc = state
                .surface_to_window
                .get(&root.id())
                .and_then(|wid| state.mapped_windows.get(wid))
                .map_or(Point::from((0, 0)), ManagedWindow::geometry_loc);
            (
                mon_geo,
                (
                    content_rect.x - win_geo_loc.x + sub_offset.x,
                    content_rect.y - win_geo_loc.y + sub_offset.y,
                ),
            )
        } else {
            let mon_geo = state.core.monitors.get(monitor_id)?.geometry;
            (mon_geo, (parent.location.loc.x, parent.location.loc.y))
        };

    let popup_size = popup_surface_size(popup.wl_surface());
    Some(compute_ime_popup_position(
        parent_origin,
        popup.text_input_rectangle(),
        popup_size,
        monitor_geo,
    ))
}

/// Handle `wl_surface.commit` for an active IME popup surface (or one of its subsurfaces).
///
/// Returns `true` if `surface` belongs to a tracked IME popup.
pub fn handle_surface_commit(state: &mut LeafState, surface: &WlSurface) -> bool {
    if state.ime_popups.is_empty() {
        return false;
    }
    let root = root_surface_of(surface);
    let matched_monitor = state
        .ime_popups
        .iter()
        .find(|p| p.alive() && (p.wl_surface() == surface || p.wl_surface() == &root))
        .map(|p| {
            p.get_parent()
                .and_then(|parent| state.monitor_for_surface(&parent.surface))
                .or(state.core.focused_monitor)
        });

    let Some(monitor_id) = matched_monitor else {
        return false;
    };

    state.sync_surface_output(surface, monitor_id);
    request_ime_redraw(state, monitor_id);
    true
}

#[cfg(test)]
mod tests {
    use leaf_core::Rect;
    use smithay::utils::{Point, Rectangle};

    use super::compute_ime_popup_position;

    #[test]
    fn places_popup_below_cursor_when_space_permits() {
        let monitor = Rect::new(0, 0, 800, 600);
        let cursor = Rectangle::new((50, 40).into(), (2, 20).into());
        let pos = compute_ime_popup_position((10, 10), cursor, (120, 40), monitor);
        assert_eq!(pos, Point::from((60, 70)));
    }

    #[test]
    fn flips_popup_above_cursor_near_bottom_edge() {
        let monitor = Rect::new(0, 0, 800, 600);
        let cursor = Rectangle::new((50, 560).into(), (2, 20).into());
        let pos = compute_ime_popup_position((10, 10), cursor, (120, 40), monitor);
        // cursor global y = 570; below would be 590..630 (> 600), so flip above to 570 - 40 = 530.
        assert_eq!(pos, Point::from((60, 530)));
    }

    #[test]
    fn clamps_popup_horizontally_and_vertically_to_monitor_bounds() {
        let monitor = Rect::new(1920, 0, 800, 600);
        let cursor = Rectangle::new((750, 5).into(), (2, 20).into());
        let pos = compute_ime_popup_position((1920, 0), cursor, (120, 40), monitor);
        // Right edge: 1920 + 800 - 120 = 2600.
        assert_eq!(pos, Point::from((2600, 25)));
    }
}
