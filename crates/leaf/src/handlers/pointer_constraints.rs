//! `zwp_pointer_constraints_v1` (pointer lock & confinement) handler and lifecycle management.
//!
//! Enforces:
//! - Automatic activation when a surface has both pointer and keyboard focus and the pointer is
//!   within the requested constraint region.
//! - Automatic deactivation on keyboard/pointer focus change, window unmap, compositor pointer
//!   grab, or `SessionLockState != Unlocked`.
//! - `cursor_position_hint` warping on pointer unlock (only while unlocked and surface visible).
//! - Region clamping for `zwp_confined_pointer_v1`.

use leaf_core::{LeafContent, Rect, WindowId};
use smithay::backend::input::InputTime;
use smithay::input::pointer::{MotionEvent, PointerHandle};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use smithay::wayland::compositor::{self, RectangleKind, RegionAttributes, SubsurfaceCachedState};
use smithay::wayland::pointer_constraints::{
    ConstraintRemove, PointerConstraint, PointerConstraintsHandler, with_pointer_constraint,
};
use tracing::debug;

use crate::input::pointer;
use crate::state::{LeafState, PointerFocusTarget, root_surface_of};

/// One `wl_fixed_t` quantum (`1 / 256` logical px) used to keep clamped coordinates strictly
/// inside half-open `[min, max)` bounds without rounding up to `max` during Wayland serialization.
const WL_FIXED_EPSILON: f64 = 1.0 / 256.0;

/// Snapshot of an active pointer constraint for the currently focused pointer surface.
#[derive(Debug, Clone)]
pub enum ActiveConstraint {
    /// Pointer is locked in place; logical position stays pinned while relative motion flows.
    Locked { target: PointerFocusTarget },
    /// Pointer is confined; `clamped_local` is already clamped inside the surface's active
    /// constraint region without cloning `RegionAttributes`.
    Confined {
        target: PointerFocusTarget,
        origin: Point<f64, Logical>,
        clamped_local: Point<f64, Logical>,
    },
}

/// Marker stored in surface `data_map` so our post-commit constraint sync hook is registered once.
struct ConstraintPostCommitHookRegistered;

impl PointerConstraintsHandler for LeafState {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        debug!("new pointer constraint requested on {:?}", surface.id());
        let needs_hook = compositor::with_states(surface, |states| {
            states
                .data_map
                .insert_if_missing_threadsafe(|| ConstraintPostCommitHookRegistered)
        });
        if needs_hook {
            compositor::add_post_commit_hook::<Self, _>(surface, |state, _dh, surface| {
                let Some(pointer) = state.seat.get_pointer() else {
                    return;
                };
                if pointer
                    .current_focus()
                    .and_then(|f| f.wl_surface())
                    .as_ref()
                    != Some(surface)
                {
                    return;
                }
                if !with_pointer_constraint(surface, &pointer, |c| c.is_some()) {
                    return;
                }
                sync_pointer_constraint(state);
            });
        }
        maybe_activate_constraint(self, surface, pointer);
    }

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        _pointer: &PointerHandle<Self>,
        location: Point<f64, Logical>,
    ) {
        debug!(
            "pointer lock cursor_position_hint committed for {:?}: ({:.2}, {:.2})",
            surface.id(),
            location.x,
            location.y
        );
    }

    fn remove_constraint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        constraint_remove: ConstraintRemove,
    ) {
        if let ConstraintRemove::Destroyed(constraint) = constraint_remove
            && constraint.is_active()
            && let PointerConstraint::Locked(locked) = constraint
            && let Some(hint) = locked.cursor_position_hint()
        {
            apply_cursor_position_hint(self, surface, pointer, hint);
        }
    }
}

/// Returns `true` if the currently pointer-focused surface has an active
/// `zwp_pointer_constraints_v1` lock or confinement.
#[must_use]
pub fn has_active_constraint(state: &LeafState) -> bool {
    let Some(pointer) = state.seat.get_pointer() else {
        return false;
    };
    let Some(surface) = pointer.current_focus().and_then(|f| f.wl_surface()) else {
        return false;
    };
    with_pointer_constraint(&surface, &pointer, |constraint| {
        constraint.is_some_and(|c| c.is_active())
    })
}

/// Outcome of validating a `wp_pointer_warp_v1` request against any active
/// `zwp_pointer_constraints_v1` constraint on the currently pointer-focused surface.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum WarpConstraintOutcome {
    /// No active constraint; warp proceeds with normal surface bounds validation.
    Unconstrained,
    /// An active constraint forbids the warp (`Locked` pointer, `Confined` pointer targeting a
    /// different surface, or an empty/invalid confinement region).
    Reject,
    /// An active `Confined` constraint on the target surface permits the warp at the returned
    /// surface-local position clamped inside the confinement region.
    Confined(Point<f64, Logical>),
}

/// Validate (and, for `Confined`, region-clamp) a `wp_pointer_warp_v1` request against any
/// active pointer constraint on the currently pointer-focused surface.
///
/// Never nests `compositor::with_states` inside `with_pointer_constraint`.
#[must_use]
pub(crate) fn validate_warp_under_active_constraint(
    state: &LeafState,
    target_surface: &WlSurface,
    pos: Point<f64, Logical>,
) -> WarpConstraintOutcome {
    enum Probe {
        Unconstrained,
        Reject,
        NeedsConfinedClamp,
    }

    let Some(pointer) = state.seat.get_pointer() else {
        return WarpConstraintOutcome::Unconstrained;
    };
    let Some(focused_surface) = pointer.current_focus().and_then(|f| f.wl_surface()) else {
        return WarpConstraintOutcome::Unconstrained;
    };

    let probe = with_pointer_constraint(&focused_surface, &pointer, |constraint| {
        let Some(constraint) = constraint else {
            return Probe::Unconstrained;
        };
        if !constraint.is_active() {
            return Probe::Unconstrained;
        }
        match &*constraint {
            PointerConstraint::Locked(_) => Probe::Reject,
            PointerConstraint::Confined(_) => {
                if *target_surface == focused_surface {
                    Probe::NeedsConfinedClamp
                } else {
                    Probe::Reject
                }
            }
        }
    });

    match probe {
        Probe::Unconstrained => WarpConstraintOutcome::Unconstrained,
        Probe::Reject => WarpConstraintOutcome::Reject,
        Probe::NeedsConfinedClamp => {
            // Compute geometry outside `with_pointer_constraint` so `with_states` is never nested.
            let Some((origin, bounds)) = surface_geometry_in_global(state, &focused_surface) else {
                return WarpConstraintOutcome::Reject;
            };
            let prev_local = Point::from((
                state.pointer.location.x - origin.x,
                state.pointer.location.y - origin.y,
            ));
            with_pointer_constraint(&focused_surface, &pointer, |constraint| {
                let Some(constraint) = constraint else {
                    return WarpConstraintOutcome::Unconstrained;
                };
                if !constraint.is_active() {
                    return WarpConstraintOutcome::Unconstrained;
                }
                match &*constraint {
                    PointerConstraint::Locked(_) => WarpConstraintOutcome::Reject,
                    PointerConstraint::Confined(confined) => {
                        let clamped =
                            clamp_confined_position(pos, prev_local, bounds, confined.region());
                        if point_in_constraint_region(clamped, bounds, confined.region()) {
                            WarpConstraintOutcome::Confined(clamped)
                        } else {
                            WarpConstraintOutcome::Reject
                        }
                    }
                }
            })
        }
    }
}

/// Inspect the currently pointer-focused surface and return its active constraint if still valid.
///
/// For `zwp_confined_pointer_v1`, `candidate_location` (global logical coordinates) is clamped
/// directly inside `with_pointer_constraint` without cloning `RegionAttributes`.
///
/// If an active constraint is no longer eligible (e.g. session locked, compositor grab active,
/// keyboard focus moved away, or surface unmapped), it is immediately deactivated and `None` is
/// returned.
pub fn active_constraint(
    state: &mut LeafState,
    candidate_location: Point<f64, Logical>,
) -> Option<ActiveConstraint> {
    enum ActiveProbe {
        None,
        Resolved(ActiveConstraint),
        NeedsSubsurfaceLocked,
        NeedsConfinedClamp,
    }

    let pointer = state.seat.get_pointer()?;
    let target = pointer.current_focus()?;
    let surface = target.wl_surface()?;
    let is_root_window = state.surface_to_window.contains_key(&surface.id());

    let prev_global = state.pointer.location;
    let mut pending_hint: Option<Point<f64, Logical>> = None;

    // Single-lock fast path: covers no-constraint (99%+ of motions) and active `Locked`
    // constraints on root window surfaces without ever re-entering `compositor::with_states`.
    let probe = with_pointer_constraint(&surface, &pointer, |constraint| {
        let Some(constraint) = constraint else {
            return ActiveProbe::None;
        };
        if !constraint.is_active() {
            return ActiveProbe::None;
        }
        match &*constraint {
            PointerConstraint::Locked(locked) => {
                if !is_root_window {
                    return ActiveProbe::NeedsSubsurfaceLocked;
                }
                if is_constraint_focus_eligible(state, &surface, &surface)
                    && visible_window_content_rect(state, &surface).is_some()
                {
                    return ActiveProbe::Resolved(ActiveConstraint::Locked {
                        target: target.clone(),
                    });
                }
                pending_hint = locked.cursor_position_hint();
                constraint.deactivate();
                ActiveProbe::None
            }
            PointerConstraint::Confined(_) => ActiveProbe::NeedsConfinedClamp,
        }
    });

    let active = match probe {
        ActiveProbe::None => None,
        ActiveProbe::Resolved(c) => Some(c),
        ActiveProbe::NeedsSubsurfaceLocked => {
            let root = root_surface_of(&surface);
            let eligible = is_constraint_focus_eligible(state, &surface, &root)
                && visible_window_content_rect(state, &root).is_some();
            if eligible {
                Some(ActiveConstraint::Locked { target })
            } else {
                with_pointer_constraint(&surface, &pointer, |constraint| {
                    if let Some(constraint) = constraint
                        && constraint.is_active()
                    {
                        if let PointerConstraint::Locked(locked) = &*constraint {
                            pending_hint = locked.cursor_position_hint();
                        }
                        constraint.deactivate();
                    }
                });
                None
            }
        }
        ActiveProbe::NeedsConfinedClamp => {
            // Compute geometry outside `with_pointer_constraint` so `with_states` is never nested.
            let geo = eligible_surface_geometry_in_global(state, &surface);
            with_pointer_constraint(&surface, &pointer, |constraint| {
                let constraint = constraint?;
                if !constraint.is_active() {
                    return None;
                }
                if let Some((origin, bounds)) = geo
                    && let PointerConstraint::Confined(confined) = &*constraint
                {
                    let prev_local =
                        Point::from((prev_global.x - origin.x, prev_global.y - origin.y));
                    let cand_local = Point::from((
                        candidate_location.x - origin.x,
                        candidate_location.y - origin.y,
                    ));
                    let clamped_local =
                        clamp_confined_position(cand_local, prev_local, bounds, confined.region());
                    Some(ActiveConstraint::Confined {
                        target: target.clone(),
                        origin,
                        clamped_local,
                    })
                } else {
                    if let PointerConstraint::Locked(locked) = &*constraint {
                        pending_hint = locked.cursor_position_hint();
                    }
                    constraint.deactivate();
                    None
                }
            })
        }
    };

    if active.is_none()
        && let Some(hint) = pending_hint
    {
        apply_cursor_position_hint(state, &surface, &pointer, hint);
    }

    active
}

/// Reconcile pointer constraint activation/deactivation after focus, motion, grab, or session-lock
/// state transitions.
pub fn sync_pointer_constraint(state: &mut LeafState) {
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };
    let Some(target) = pointer.current_focus() else {
        return;
    };
    let Some(surface) = target.wl_surface() else {
        return;
    };

    // Fast path: skip eligibility checks and layout lookup when no constraint is attached.
    if !with_pointer_constraint(&surface, &pointer, |c| c.is_some()) {
        return;
    }

    // Compute eligibility + geometry outside `with_pointer_constraint` so `with_states` is never nested.
    let geo = eligible_surface_geometry_in_global(state, &surface);

    let mut pending_hint: Option<Point<f64, Logical>> = None;
    let mut should_warp_hint = false;
    let mut pending_reclamp: Option<(Point<f64, Logical>, Point<f64, Logical>)> = None;

    with_pointer_constraint(&surface, &pointer, |constraint| {
        let Some(constraint) = constraint else {
            return;
        };

        if constraint.is_active() {
            if let Some((origin, bounds)) = geo {
                if let PointerConstraint::Confined(confined) = &*constraint {
                    let local = Point::from((
                        state.pointer.location.x - origin.x,
                        state.pointer.location.y - origin.y,
                    ));
                    if !point_in_constraint_region(local, bounds, confined.region()) {
                        let clamped_local =
                            clamp_confined_position(local, local, bounds, confined.region());
                        pending_reclamp = Some((origin, clamped_local));
                    }
                }
            } else {
                if let PointerConstraint::Locked(locked) = &*constraint {
                    pending_hint = locked.cursor_position_hint();
                    should_warp_hint = !state.is_session_locked() && state.pointer.grab.is_none();
                }
                debug!(
                    "deactivating pointer constraint on {:?} (ineligible)",
                    surface.id()
                );
                constraint.deactivate();
            }
        } else if let Some((origin, bounds)) = geo {
            let local = Point::from((
                state.pointer.location.x - origin.x,
                state.pointer.location.y - origin.y,
            ));
            if point_in_constraint_region(local, bounds, constraint.region()) {
                debug!("activating pointer constraint on {:?}", surface.id());
                constraint.activate();
            }
        }
    });

    if let Some((origin, clamped_local)) = pending_reclamp {
        let target_pos = Point::from((origin.x + clamped_local.x, origin.y + clamped_local.y));
        let clamped_global = pointer::clamp_pointer_to_outputs(state, target_pos);
        state.pointer.location = clamped_global;
        state.pointer.last_absolute_location = None;
        state.request_cursor_redraw();
        let serial = SERIAL_COUNTER.next_serial();
        pointer.motion(
            state,
            Some((target, origin)),
            &MotionEvent {
                location: clamped_global,
                serial,
                time: InputTime::from_millis(0),
            },
        );
        pointer.frame(state);
    }

    if should_warp_hint && let Some(hint) = pending_hint {
        apply_cursor_position_hint(state, &surface, &pointer, hint);
    }
}

/// Immediately deactivate any active pointer constraint on the currently focused pointer surface.
///
/// Pass `apply_hint = false` when deactivating due to session lock, window unmap, or host focus
/// loss so the pointer is not warped.
pub fn deactivate_active_constraint(state: &mut LeafState, apply_hint: bool) {
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };
    let Some(surface) = pointer.current_focus().and_then(|f| f.wl_surface()) else {
        return;
    };

    let mut pending_hint: Option<Point<f64, Logical>> = None;
    with_pointer_constraint(&surface, &pointer, |constraint| {
        if let Some(constraint) = constraint
            && constraint.is_active()
        {
            if apply_hint && let PointerConstraint::Locked(locked) = &*constraint {
                pending_hint = locked.cursor_position_hint();
            }
            debug!("deactivating pointer constraint on {:?}", surface.id());
            constraint.deactivate();
        }
    });

    if apply_hint && let Some(hint) = pending_hint {
        apply_cursor_position_hint(state, &surface, &pointer, hint);
    }
}

/// Deactivate any active pointer constraint belonging to `root_surface` (or one of its
/// subsurfaces), used when a window is unmapped or destroyed.
pub fn deactivate_constraint_for_surface(state: &mut LeafState, root_surface: &WlSurface) {
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };
    let Some(focused) = pointer.current_focus().and_then(|f| f.wl_surface()) else {
        return;
    };

    if root_surface_of(&focused) == *root_surface {
        with_pointer_constraint(&focused, &pointer, |constraint| {
            if let Some(constraint) = constraint
                && constraint.is_active()
            {
                debug!(
                    "deactivating pointer constraint on {:?} (window unmapped)",
                    focused.id()
                );
                constraint.deactivate();
            }
        });
    }
}

/// Attempt to activate a newly created constraint on `surface` if it is immediately eligible.
fn maybe_activate_constraint(
    state: &mut LeafState,
    surface: &WlSurface,
    pointer: &PointerHandle<LeafState>,
) {
    if pointer
        .current_focus()
        .and_then(|f| f.wl_surface())
        .as_ref()
        != Some(surface)
    {
        return;
    }
    let Some((origin, bounds)) = eligible_surface_geometry_in_global(state, surface) else {
        return;
    };

    let local = Point::from((
        state.pointer.location.x - origin.x,
        state.pointer.location.y - origin.y,
    ));

    with_pointer_constraint(surface, pointer, |constraint| {
        if let Some(constraint) = constraint
            && !constraint.is_active()
            && point_in_constraint_region(local, bounds, constraint.region())
        {
            debug!("activating new pointer constraint on {:?}", surface.id());
            constraint.activate();
        }
    });
}

/// Check non-layout eligibility prerequisites for `surface` (unlocked session, no active
/// compositor grab, live surface, and keyboard focus on `root`).
fn is_constraint_focus_eligible(state: &LeafState, surface: &WlSurface, root: &WlSurface) -> bool {
    if state.is_session_locked()
        || state.pointer.grab.is_some()
        || !surface.is_alive()
        || !root.is_alive()
    {
        return false;
    }

    let Some(keyboard) = state.seat.get_keyboard() else {
        return false;
    };
    let kb_surface = keyboard.current_focus().and_then(|f| f.wl_surface());
    kb_surface.as_ref() == Some(root)
}

/// Combined visibility check and content-rect lookup for a managed window root surface in a
/// single `cached_layout` pass.
fn visible_window_content_rect(state: &LeafState, root: &WlSurface) -> Option<(WindowId, Rect)> {
    let &win_id = state.surface_to_window.get(&root.id())?;
    let win = state.core.windows.get(win_id)?;
    let mid = state.core.monitor_for_workspace(win.workspace?)?;
    let layout = state.cached_layout(mid)?;

    if let Some((fs_wid, fs_rect)) = layout.fullscreen {
        if win_id == fs_wid {
            return Some((win_id, fs_rect));
        }
        return layout
            .floating
            .iter()
            .find(|f| f.window_id == win_id && f.above_fullscreen)
            .map(|f| (win_id, f.content_rect));
    }
    if let Some(monocle) = layout.monocle_window {
        if win_id == monocle.window_id {
            return Some((win_id, monocle.content_rect));
        }
        return layout
            .floating
            .iter()
            .find(|f| f.window_id == win_id)
            .map(|f| (win_id, f.content_rect));
    }
    if let Some(fl) = layout.floating.iter().find(|f| f.window_id == win_id) {
        return Some((win_id, fl.content_rect));
    }
    layout
        .leaves
        .iter()
        .find(|leaf| leaf.content == LeafContent::Window(win_id))
        .map(|leaf| (win_id, leaf.content_rect))
}

/// Apply a committed `cursor_position_hint` when unlocking a `zwp_locked_pointer_v1`.
fn apply_cursor_position_hint(
    state: &mut LeafState,
    surface: &WlSurface,
    pointer_handle: &PointerHandle<LeafState>,
    hint: Point<f64, Logical>,
) {
    if state.is_session_locked() || state.pointer.grab.is_some() || !surface.is_alive() {
        return;
    }
    let Some((origin, bounds)) = surface_geometry_in_global(state, surface) else {
        return;
    };

    let clamped_hint = clamp_point_to_rect(hint, bounds);
    let target_pos = Point::from((origin.x + clamped_hint.x, origin.y + clamped_hint.y));
    let warped = pointer::clamp_pointer_to_outputs(state, target_pos);
    state.pointer.location = warped;
    state.pointer.last_absolute_location = None;
    state.request_cursor_redraw();

    if let Some(target) = pointer_handle.current_focus()
        && target.wl_surface().as_ref() == Some(surface)
    {
        let serial = SERIAL_COUNTER.next_serial();
        pointer_handle.motion(
            state,
            Some((target, origin)),
            &MotionEvent {
                location: warped,
                serial,
                time: InputTime::from_millis(0),
            },
        );
        pointer_handle.frame(state);
    }
}

/// Check eligibility and resolve the global logical origin and surface-local bounds of `surface`
/// in a single subsurface walk and single layout lookup.
fn eligible_surface_geometry_in_global(
    state: &LeafState,
    surface: &WlSurface,
) -> Option<(Point<f64, Logical>, Rect)> {
    let (root, sub_offset) = root_and_subsurface_offset(surface);
    if !is_constraint_focus_eligible(state, surface, &root) {
        return None;
    }
    let (win_id, content_rect) = visible_window_content_rect(state, &root)?;
    let window = state.mapped_windows.get(&win_id)?;
    let (root_origin, geo_loc) = pointer::window_surface_origin(window, &root, content_rect);

    let origin = Point::from((
        root_origin.x + f64::from(sub_offset.x),
        root_origin.y + f64::from(sub_offset.y),
    ));
    let bounds = Rect::new(
        geo_loc.x - sub_offset.x,
        geo_loc.y - sub_offset.y,
        content_rect.width.max(1),
        content_rect.height.max(1),
    );
    Some((origin, bounds))
}

/// Resolve the global logical origin and surface-local bounds of a visible `surface`.
pub(crate) fn surface_geometry_in_global(
    state: &LeafState,
    surface: &WlSurface,
) -> Option<(Point<f64, Logical>, Rect)> {
    let (root, sub_offset) = root_and_subsurface_offset(surface);
    if !root.is_alive() {
        return None;
    }
    let (win_id, content_rect) = visible_window_content_rect(state, &root)?;
    let window = state.mapped_windows.get(&win_id)?;
    let (root_origin, geo_loc) = pointer::window_surface_origin(window, &root, content_rect);

    let origin = Point::from((
        root_origin.x + f64::from(sub_offset.x),
        root_origin.y + f64::from(sub_offset.y),
    ));
    let bounds = Rect::new(
        geo_loc.x - sub_offset.x,
        geo_loc.y - sub_offset.y,
        content_rect.width.max(1),
        content_rect.height.max(1),
    );
    Some((origin, bounds))
}

pub(crate) fn root_and_subsurface_offset(surface: &WlSurface) -> (WlSurface, Point<i32, Logical>) {
    let mut sub_offset = Point::<i32, Logical>::from((0, 0));
    let mut cur = surface.clone();
    while let Some(parent) = compositor::get_parent(&cur) {
        let loc = compositor::with_states(&cur, |states| {
            states
                .cached_state
                .get::<SubsurfaceCachedState>()
                .current()
                .location
        });
        sub_offset += loc;
        cur = parent;
    }
    (cur, sub_offset)
}

/// Returns `true` if surface-local `point` falls inside `bounds` and (if specified) `region`.
#[must_use]
pub fn point_in_constraint_region(
    point: Point<f64, Logical>,
    bounds: Rect,
    region: Option<&RegionAttributes>,
) -> bool {
    let in_bounds = point.x >= f64::from(bounds.x)
        && point.x < f64::from(bounds.right())
        && point.y >= f64::from(bounds.y)
        && point.y < f64::from(bounds.bottom());
    if !in_bounds {
        return false;
    }
    match region {
        None => true,
        Some(region) => {
            let pt_i32 = Point::from((point.x.floor() as i32, point.y.floor() as i32));
            region.contains(pt_i32)
        }
    }
}

/// Clamp a candidate surface-local pointer position to `bounds` and (if specified) `region`.
///
/// Uses a `1 / 256` logical-pixel inset on right/bottom edges so the resulting coordinate stays
/// strictly inside half-open `[min, max)` rectangles even after Wayland `wl_fixed_t` rounding.
#[must_use]
pub fn clamp_confined_position(
    candidate_local: Point<f64, Logical>,
    previous_local: Point<f64, Logical>,
    bounds: Rect,
    region: Option<&RegionAttributes>,
) -> Point<f64, Logical> {
    let bounds_clamped = clamp_point_to_rect(candidate_local, bounds);

    let Some(region) = region else {
        return bounds_clamped;
    };

    if point_in_constraint_region(bounds_clamped, bounds, Some(region)) {
        return bounds_clamped;
    }

    let mut best: Option<(f64, Point<f64, Logical>)> = None;
    for (kind, rect) in &region.rects {
        if !matches!(kind, RectangleKind::Add) {
            continue;
        }
        let Some(clipped) = intersect_rects(
            bounds,
            Rect::new(rect.loc.x, rect.loc.y, rect.size.w, rect.size.h),
        ) else {
            continue;
        };
        let clamped = clamp_point_to_rect(candidate_local, clipped);
        let pt_i32 = Point::from((clamped.x.floor() as i32, clamped.y.floor() as i32));
        if !region.contains(pt_i32) {
            continue;
        }
        let dx = clamped.x - candidate_local.x;
        let dy = clamped.y - candidate_local.y;
        let dist_sq = dx * dx + dy * dy;
        if best.is_none_or(|(best_dist, _)| dist_sq < best_dist) {
            best = Some((dist_sq, clamped));
        }
    }

    best.map_or_else(|| clamp_point_to_rect(previous_local, bounds), |(_, pt)| pt)
}

fn clamp_point_to_rect(point: Point<f64, Logical>, rect: Rect) -> Point<f64, Logical> {
    let min_x = f64::from(rect.x);
    let max_x = (f64::from(rect.right()) - WL_FIXED_EPSILON).max(min_x);
    let min_y = f64::from(rect.y);
    let max_y = (f64::from(rect.bottom()) - WL_FIXED_EPSILON).max(min_y);
    Point::from((point.x.clamp(min_x, max_x), point.y.clamp(min_y, max_y)))
}

fn intersect_rects(a: Rect, b: Rect) -> Option<Rect> {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let right = a.right().min(b.right());
    let bottom = a.bottom().min(b.bottom());
    if right > x && bottom > y {
        Some(Rect::new(x, y, right - x, bottom - y))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use smithay::utils::Rectangle;

    use super::*;

    #[test]
    fn clamp_without_region_stays_strictly_inside_bounds() {
        let bounds = Rect::new(0, 0, 800, 600);
        let clamped = clamp_confined_position(
            Point::from((950.0, -25.0)),
            Point::from((400.0, 300.0)),
            bounds,
            None,
        );
        assert!(clamped.x >= 0.0 && clamped.x < 800.0);
        assert!((clamped.y - 0.0).abs() < f64::EPSILON);
        assert!(point_in_constraint_region(clamped, bounds, None));
    }

    #[test]
    fn clamp_with_subregion_clamps_to_subregion() {
        let bounds = Rect::new(0, 0, 800, 600);
        let region = RegionAttributes {
            rects: vec![(
                RectangleKind::Add,
                Rectangle::new((100, 50).into(), (200, 150).into()),
            )],
        };
        let clamped = clamp_confined_position(
            Point::from((500.0, 10.0)),
            Point::from((150.0, 100.0)),
            bounds,
            Some(&region),
        );
        assert!(clamped.x >= 100.0 && clamped.x < 300.0);
        assert!((clamped.y - 50.0).abs() < f64::EPSILON);
        assert!(point_in_constraint_region(clamped, bounds, Some(&region)));
    }

    #[test]
    fn clamp_with_empty_region_falls_back_to_previous() {
        let bounds = Rect::new(0, 0, 800, 600);
        let region = RegionAttributes { rects: vec![] };
        let prev = Point::from((120.0, 80.0));
        let clamped =
            clamp_confined_position(Point::from((500.0, 400.0)), prev, bounds, Some(&region));
        assert_eq!(clamped, prev);
    }
}
