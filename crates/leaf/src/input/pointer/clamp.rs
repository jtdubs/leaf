//! Multi-monitor pointer seam clamping and floating-point rectangle containment helpers.

use leaf_core::Rect;
use smithay::utils::{Logical, Point};

use crate::state::LeafState;

pub(crate) fn rect_contains_f64(rect: Rect, pos: Point<f64, Logical>) -> bool {
    let x = f64::from(rect.x);
    let y = f64::from(rect.y);
    let right = f64::from(rect.right());
    let bottom = f64::from(rect.bottom());
    pos.x >= x && pos.x < right && pos.y >= y && pos.y < bottom
}

fn clamp_point_to_rect(rect: Rect, pos: Point<f64, Logical>) -> Point<f64, Logical> {
    let min_x = f64::from(rect.x);
    let min_y = f64::from(rect.y);
    let max_x = f64::from((rect.right() - 1).max(rect.x));
    let max_y = f64::from((rect.bottom() - 1).max(rect.y));
    Point::from((pos.x.clamp(min_x, max_x), pos.y.clamp(min_y, max_y)))
}

fn dist_sq(a: Point<f64, Logical>, b: Point<f64, Logical>) -> f64 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    dx * dx + dy * dy
}

/// Project `candidate` onto the union of monitor rectangles `rects`.
///
/// - If `candidate` is already inside any monitor, it is returned unchanged.
/// - When moving from `prev` across an edge of its monitor toward an adjacent monitor on that
///   side (even into a mismatched-height/mismatched-scale dead corner), `candidate` is smoothly
///   projected onto the nearest valid edge of that adjacent monitor so the cursor never catches
///   on dead corners.
/// - Otherwise, `candidate` is clamped onto the nearest valid point across all monitors so the
///   pointer can never escape into unmapped space.
#[must_use]
pub(crate) fn clamp_pointer_to_rects(
    rects: &[Rect],
    prev: Option<Point<f64, Logical>>,
    candidate: Point<f64, Logical>,
) -> Point<f64, Logical> {
    if rects.is_empty() {
        return candidate;
    }
    if rects.iter().any(|&r| rect_contains_f64(r, candidate)) {
        return candidate;
    }

    if let Some(prev_pos) = prev
        && let Some((prev_idx, &prev_rect)) = rects
            .iter()
            .enumerate()
            .find(|(_, r)| rect_contains_f64(**r, prev_pos))
    {
        let crossed_right = candidate.x >= f64::from(prev_rect.right());
        let crossed_left = candidate.x < f64::from(prev_rect.x);
        let crossed_bottom = candidate.y >= f64::from(prev_rect.bottom());
        let crossed_top = candidate.y < f64::from(prev_rect.y);

        let mut best_seam: Option<(Point<f64, Logical>, f64)> = None;
        for (idx, &rect) in rects.iter().enumerate() {
            if idx == prev_idx {
                continue;
            }
            let overlaps_y = rect.y < prev_rect.bottom() && rect.bottom() > prev_rect.y;
            let overlaps_x = rect.x < prev_rect.right() && rect.right() > prev_rect.x;
            let on_crossed_side = (overlaps_y
                && ((crossed_right && rect.x >= prev_rect.right())
                    || (crossed_left && rect.right() <= prev_rect.x)))
                || (overlaps_x
                    && ((crossed_bottom && rect.y >= prev_rect.bottom())
                        || (crossed_top && rect.bottom() <= prev_rect.y)));
            if !on_crossed_side {
                continue;
            }
            let projected = clamp_point_to_rect(rect, candidate);
            let d2 = dist_sq(projected, candidate);
            if best_seam.is_none_or(|(_, best_d2)| d2 < best_d2) {
                best_seam = Some((projected, d2));
            }
        }
        if let Some((projected, _)) = best_seam {
            return projected;
        }
        return clamp_point_to_rect(prev_rect, candidate);
    }

    let mut best = clamp_point_to_rect(rects[0], candidate);
    let mut best_d2 = dist_sq(best, candidate);
    for &rect in &rects[1..] {
        let projected = clamp_point_to_rect(rect, candidate);
        let d2 = dist_sq(projected, candidate);
        if d2 < best_d2 {
            best = projected;
            best_d2 = d2;
        }
    }
    best
}

pub(crate) fn clamp_pointer_to_outputs_from(
    state: &LeafState,
    prev: Option<Point<f64, Logical>>,
    pos: Point<f64, Logical>,
) -> Point<f64, Logical> {
    let count = state.core.monitors.len();
    if count == 0 {
        return pos;
    }
    if count <= 16 {
        let mut stack_rects = [Rect::new(0, 0, 0, 0); 16];
        let mut len = 0;
        for mon in state.core.monitors.values() {
            stack_rects[len] = mon.geometry;
            len += 1;
        }
        return clamp_pointer_to_rects(&stack_rects[..len], prev, pos);
    }
    let rects: Vec<Rect> = state
        .core
        .monitors
        .values()
        .map(|mon| mon.geometry)
        .collect();
    clamp_pointer_to_rects(&rects, prev, pos)
}

pub(crate) fn clamp_pointer_to_outputs(
    state: &LeafState,
    pos: Point<f64, Logical>,
) -> Point<f64, Logical> {
    clamp_pointer_to_outputs_from(state, None, pos)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seam_clamping_crosses_mismatched_height_outputs_without_catching() {
        // DP-1: 4K @ 2x -> 1920x1080 at (0, 0)
        // eDP-1: 2256x1504 @ 1.5x -> 1504x1003 at (1920, 0)
        let rects = [Rect::new(0, 0, 1920, 1080), Rect::new(1920, 0, 1504, 1003)];

        // Moving right from bottom-right of DP-1 (below eDP-1's bottom edge) crosses smoothly
        // onto eDP-1's bottom edge instead of catching at x=1919 or escaping into unmapped space.
        let prev = Point::from((1915.0, 1050.0));
        let crossed = clamp_pointer_to_rects(&rects, Some(prev), Point::from((1935.0, 1050.0)));
        assert_eq!(crossed, Point::from((1935.0, 1002.0)));
        assert!(rects.iter().any(|&r| rect_contains_f64(r, crossed)));

        // Moving down on eDP-1 clamps to eDP-1's bottom edge without teleporting to DP-1.
        let prev_edp = Point::from((2500.0, 1000.0));
        let clamped_bottom =
            clamp_pointer_to_rects(&rects, Some(prev_edp), Point::from((2500.0, 1020.0)));
        assert_eq!(clamped_bottom, Point::from((2500.0, 1002.0)));

        // Fast horizontal flick across eDP-1 lands on eDP-1's right edge, never escapes.
        let fast_flick = clamp_pointer_to_rects(&rects, Some(prev), Point::from((5000.0, 1050.0)));
        assert_eq!(fast_flick, Point::from((3423.0, 1002.0)));

        // Moving left from DP-1's left edge clamps to DP-1's left edge.
        let left_edge = clamp_pointer_to_rects(
            &rects,
            Some(Point::from((10.0, 500.0))),
            Point::from((-40.0, 500.0)),
        );
        assert_eq!(left_edge, Point::from((0.0, 500.0)));
    }

    #[test]
    fn seam_clamping_crosses_vertically_stacked_mismatched_width_outputs() {
        let rects = [Rect::new(0, 0, 1920, 1080), Rect::new(0, 1080, 1280, 720)];

        // Moving down from bottom-right of Top (past Bottom's right edge) projects onto Bottom.
        let prev = Point::from((1800.0, 1075.0));
        let crossed = clamp_pointer_to_rects(&rects, Some(prev), Point::from((1800.0, 1095.0)));
        assert_eq!(crossed, Point::from((1279.0, 1095.0)));
        assert!(rects.iter().any(|&r| rect_contains_f64(r, crossed)));
    }

    #[test]
    fn seam_clamping_does_not_teleport_on_l_shaped_three_monitor_layout() {
        // L-shaped layout: DP-1 left, DP-2 right, eDP-1 below DP-1 (no horizontal overlap with DP-2).
        let rects = [
            Rect::new(0, 0, 1920, 1080),
            Rect::new(1920, 0, 1920, 1080),
            Rect::new(0, 1080, 1504, 1003),
        ];

        // Touching the bottom edge of DP-2 must clamp to DP-2, never teleport left onto eDP-1.
        let prev = Point::from((3800.0, 1075.0));
        let clamped = clamp_pointer_to_rects(&rects, Some(prev), Point::from((3800.0, 1085.0)));
        assert_eq!(clamped, Point::from((3800.0, 1079.0)));
    }
}
