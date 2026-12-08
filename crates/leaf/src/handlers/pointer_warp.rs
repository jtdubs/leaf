//! `wp_pointer_warp_v1` Wayland protocol handler.

use leaf_core::Rect;
use smithay::desktop::{self, PopupManager, WindowSurfaceType};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_pointer::WlPointer;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Serial};
use smithay::wayland::pointer_warp::PointerWarpHandler;
use smithay::wayland::seat::WaylandFocus;
use tracing::debug;

use crate::handlers::pointer_constraints::{self, WarpConstraintOutcome};
use crate::input::pointer;
use crate::state::LeafState;

/// Sub-pixel inset (`1 / 256` logical px) matching `wl_fixed_t` granularity so clamped edge
/// warps remain strictly inside half-open `[min, max)` surface rectangles.
const SUBPIXEL_INSET: f64 = 1.0 / 256.0;

impl PointerWarpHandler for LeafState {
    fn warp_pointer(
        &mut self,
        surface: WlSurface,
        pointer_res: WlPointer,
        pos: Point<f64, Logical>,
        serial: Serial,
    ) {
        if self.is_session_locked() {
            debug!("rejecting wp_pointer_warp_v1 request while session is locked");
            return;
        }

        // Reject during compositor-initiated interactive grabs and active DnD drags,
        // but intentionally do NOT gate on `seat_pointer.is_grabbed()` because client
        // implicit `ClickGrab` (e.g. 3D viewport drag-wrap) must be allowed to warp.
        if self.pointer.grab.is_some() || self.dnd_grab_active {
            debug!("rejecting wp_pointer_warp_v1 request during active compositor/DnD grab");
            return;
        }

        if !pos.x.is_finite() || !pos.y.is_finite() {
            debug!("rejecting wp_pointer_warp_v1 request with non-finite coordinates");
            return;
        }

        if !surface.is_alive() || !pointer_res.is_alive() {
            return;
        }

        if !pointer_res.id().same_client_as(&surface.id()) {
            debug!("rejecting wp_pointer_warp_v1 request with mismatched client resources");
            return;
        }

        let Some(seat_pointer) = self.seat.get_pointer() else {
            return;
        };

        if seat_pointer.last_enter() != Some(serial) {
            debug!(
                ?serial,
                last_enter = ?seat_pointer.last_enter(),
                "rejecting wp_pointer_warp_v1 request with mismatched enter serial"
            );
            return;
        }

        let Some(focused) = seat_pointer.current_focus() else {
            debug!("rejecting wp_pointer_warp_v1 request with no pointer focus");
            return;
        };
        if !focused.same_client_as(&surface.id()) {
            debug!("rejecting wp_pointer_warp_v1 request from unfocused client");
            return;
        }

        let constrained_pos =
            match pointer_constraints::validate_warp_under_active_constraint(self, &surface, pos) {
                WarpConstraintOutcome::Unconstrained => None,
                WarpConstraintOutcome::Reject => {
                    debug!("rejecting wp_pointer_warp_v1 request due to active pointer constraint");
                    return;
                }
                WarpConstraintOutcome::Confined(clamped) => Some(clamped),
            };

        let Some((origin, bounds)) = resolve_warp_surface_bounds(self, &surface) else {
            debug!("rejecting wp_pointer_warp_v1 request for unmapped/invisible surface");
            return;
        };

        // Always verify the client's requested `pos` falls within the target surface's bounds.
        let Some(unconstrained_target) = validate_and_map_warp_target(pos, origin, bounds) else {
            debug!(
                ?pos,
                ?bounds,
                "rejecting wp_pointer_warp_v1 request outside target surface bounds"
            );
            return;
        };

        let global_target = match constrained_pos {
            Some(clamped) => {
                let Some(target) = validate_and_map_warp_target(clamped, origin, bounds) else {
                    debug!(
                        ?clamped,
                        ?bounds,
                        "rejecting wp_pointer_warp_v1 request after confinement clamping"
                    );
                    return;
                };
                target
            }
            None => unconstrained_target,
        };

        pointer::warp_pointer_to(self, global_target);
    }
}

/// Validate that surface-local `pos` lies within `bounds` and map it to clamped global logical
/// coordinates relative to `origin`.
#[must_use]
pub(crate) fn validate_and_map_warp_target(
    pos: Point<f64, Logical>,
    origin: Point<f64, Logical>,
    bounds: Rect,
) -> Option<Point<f64, Logical>> {
    if !pos.x.is_finite() || !pos.y.is_finite() || bounds.width <= 0 || bounds.height <= 0 {
        return None;
    }
    let min_x = f64::from(bounds.x);
    let min_y = f64::from(bounds.y);
    let max_x_incl = f64::from(bounds.right());
    let max_y_incl = f64::from(bounds.bottom());

    if pos.x < min_x || pos.x > max_x_incl || pos.y < min_y || pos.y > max_y_incl {
        return None;
    }

    let clamp_max_x = (max_x_incl - SUBPIXEL_INSET).max(min_x);
    let clamp_max_y = (max_y_incl - SUBPIXEL_INSET).max(min_y);
    let clamped_x = pos.x.clamp(min_x, clamp_max_x);
    let clamped_y = pos.y.clamp(min_y, clamp_max_y);

    Some(Point::from((origin.x + clamped_x, origin.y + clamped_y)))
}

/// Resolve `(global_surface_origin, surface_local_bounds)` for a visible mapped toplevel,
/// subsurface, `wlr-layer-shell` surface, or `xdg_popup`.
fn resolve_warp_surface_bounds(
    state: &LeafState,
    surface: &WlSurface,
) -> Option<(Point<f64, Logical>, Rect)> {
    if let Some(geo) = pointer_constraints::surface_geometry_in_global(state, surface) {
        return Some(geo);
    }

    let (root, sub_offset) = pointer_constraints::root_and_subsurface_offset(surface);
    if !root.is_alive() {
        return None;
    }

    // Check mapped `wlr-layer-shell` surfaces.
    if let Some(meta) = state.layer_surface_to_monitor.get(&root.id())
        && let Some(output) = state.outputs.get(&meta.monitor_id)
        && let Some(monitor) = state.core.monitors.get(meta.monitor_id)
    {
        let map = desktop::layer_map_for_output(output);
        if let Some(layer) = map.layer_for_surface(&root, WindowSurfaceType::TOPLEVEL)
            && let Some(geo) = map.layer_geometry(layer)
        {
            let origin = Point::from((
                f64::from(monitor.geometry.x + geo.loc.x + sub_offset.x),
                f64::from(monitor.geometry.y + geo.loc.y + sub_offset.y),
            ));
            let bounds = Rect::new(
                -sub_offset.x,
                -sub_offset.y,
                geo.size.w.max(1),
                geo.size.h.max(1),
            );
            return Some((origin, bounds));
        }
    }

    // Check tracked `xdg_popup` surfaces using cumulative parent popup offsets and CSD
    // geometry `loc` matching `input::pointer::hit_test::hit_test_single_popup`.
    if let Some(popup_kind) = state.popups.find_popup(&root)
        && let Ok(popup_root) = desktop::find_popup_root_surface(&popup_kind)
        && let Some((_mon_geom, parent_rect)) =
            state.monitor_and_window_rect_for_surface(&popup_root)
        && let Some((popup, popup_rel_loc)) =
            PopupManager::popups_for_surface(&popup_root).find(|(p, _)| p.wl_surface() == &root)
    {
        let popup_geo = popup.geometry();
        let origin = Point::from((
            f64::from(parent_rect.x + popup_rel_loc.x - popup_geo.loc.x + sub_offset.x),
            f64::from(parent_rect.y + popup_rel_loc.y - popup_geo.loc.y + sub_offset.y),
        ));
        let bounds = Rect::new(
            popup_geo.loc.x - sub_offset.x,
            popup_geo.loc.y - sub_offset.y,
            popup_geo.size.w.max(1),
            popup_geo.size.h.max(1),
        );
        return Some((origin, bounds));
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_and_map_warp_target_respects_bounds_and_csd_offset() {
        // Window content_rect at (100, 50, 400, 300) with CSD window_geometry.loc = (12, 8):
        // surface_origin = (88, 42), surface-local bounds = (12, 8, 400, 300).
        let origin = Point::from((88.0, 42.0));
        let bounds = Rect::new(12, 8, 400, 300);

        // Inside bounds -> mapped accurately into global coordinates.
        let inside = validate_and_map_warp_target(Point::from((112.0, 108.0)), origin, bounds)
            .expect("interior point must succeed");
        assert_eq!(inside, Point::from((200.0, 150.0)));

        // Right/bottom boundary clamped by SUBPIXEL_INSET to stay inside half-open rect.
        let edge = validate_and_map_warp_target(Point::from((412.0, 308.0)), origin, bounds)
            .expect("boundary point must succeed");
        assert!(edge.x < 500.0 && edge.x > 499.9);
        assert!(edge.y < 350.0 && edge.y > 349.9);

        // Outside bounds or non-finite -> rejected.
        assert!(validate_and_map_warp_target(Point::from((11.9, 50.0)), origin, bounds).is_none());
        assert!(validate_and_map_warp_target(Point::from((412.1, 50.0)), origin, bounds).is_none());
        assert!(
            validate_and_map_warp_target(Point::from((f64::NAN, 50.0)), origin, bounds).is_none()
        );
        assert!(
            validate_and_map_warp_target(Point::from((f64::INFINITY, 50.0)), origin, bounds)
                .is_none()
        );
    }
}
