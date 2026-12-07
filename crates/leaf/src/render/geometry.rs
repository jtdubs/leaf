//! Exact fractional-scale geometry math for rendering and damage tracking.
//!
//! All logical-to-physical conversions follow the rules in `docs/architecture.md`:
//! - Logical output size: `ceil(physical / scale)` (clamped to `>= 1`).
//! - Rects: round edges (`p_x0 = round(x * s)`, `p_x1 = round((x + w) * s)`, `p_w = p_x1 - p_x0`),
//!   never `(x, w)` independently — guaranteeing zero 1-physical-px seams or overlaps between
//!   adjacent tiled windows at fractional scales such as `1.5x`.
//! - Borders: snap thickness once to an integer physical pixel count
//!   `max(1, round(border_width * scale))` (or `0` if `border_width <= 0`) so all four edges
//!   have identical physical thickness.

use leaf_core::Rect;
use smithay::utils::{Logical, Physical, Point, Rectangle, Size};

/// Sanitize an output scale factor, falling back to `1.0` for non-finite or non-positive values.
#[must_use]
pub fn sanitize_scale(scale: f64) -> f64 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

/// Compute the logical output size for a physical mode and fractional scale:
/// `ceil(physical / scale)` (clamped to `>= 1`).
#[must_use]
pub fn logical_output_size(physical_size: (i32, i32), scale: f64) -> (i32, i32) {
    let s = sanitize_scale(scale);
    let w = ((f64::from(physical_size.0.max(1)) / s).ceil() as i32).max(1);
    let h = ((f64::from(physical_size.1.max(1)) / s).ceil() as i32).max(1);
    (w, h)
}

/// Convert a logical [`Rect`] to a physical [`Rectangle`] by rounding its four edges
/// (`x0`, `y0`, `x1`, `y1`) rather than rounding origin and size independently.
#[must_use]
pub fn round_rect_edges(rect: Rect, scale: f64) -> Rectangle<i32, Physical> {
    let s = sanitize_scale(scale);
    let p_x0 = (f64::from(rect.x) * s).round() as i32;
    let p_y0 = (f64::from(rect.y) * s).round() as i32;
    let p_x1 = (f64::from(rect.right()) * s).round() as i32;
    let p_y1 = (f64::from(rect.bottom()) * s).round() as i32;
    Rectangle::new(
        Point::from((p_x0, p_y0)),
        Size::from(((p_x1 - p_x0).max(0), (p_y1 - p_y0).max(0))),
    )
}

/// Convert a global logical [`Rect`] into output-local physical coordinates by subtracting
/// `output_origin` before edge-based rounding.
#[must_use]
pub fn round_rect_edges_in_output(
    rect: Rect,
    output_origin: (i32, i32),
    scale: f64,
) -> Rectangle<i32, Physical> {
    let local = Rect::new(
        rect.x - output_origin.0,
        rect.y - output_origin.1,
        rect.width,
        rect.height,
    );
    round_rect_edges(local, scale)
}

/// Snap a logical border width to a uniform physical pixel count:
/// `0` when `border_width <= 0`, otherwise `max(1, round(border_width * scale))`.
#[must_use]
pub fn snap_border_width(border_width: i32, scale: f64) -> i32 {
    if border_width <= 0 {
        return 0;
    }
    let s = sanitize_scale(scale);
    ((f64::from(border_width) * s).round() as i32).max(1)
}

/// Returns `true` if `a` and `b` have non-empty area and strictly overlap.
#[must_use]
pub const fn rects_intersect(a: Rect, b: Rect) -> bool {
    a.width > 0
        && a.height > 0
        && b.width > 0
        && b.height > 0
        && a.x < b.right()
        && a.right() > b.x
        && a.y < b.bottom()
        && a.bottom() > b.y
}

/// Physical frame, uniform border strips, and inner clipped content region for a window
/// in output-local physical coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhysicalWindowFrame {
    /// Outer frame rect (rounded edge-to-edge in output-local physical pixels, right/bottom
    /// clamped to `output_phys_bounds` so fractional-scale edge overshoot never clips borders).
    pub frame_phys: Rectangle<i32, Physical>,
    /// Uniform physical border thickness on all four edges (`>= 0`).
    pub border_phys: i32,
    /// Inner content rect (`frame_phys` inset by `border_phys` on all four sides).
    pub content_phys: Rectangle<i32, Physical>,
}

impl PhysicalWindowFrame {
    /// Compute the physical outer frame, uniform physical border thickness, and inner
    /// physical content rect for a window whose logical outer frame is `frame_rect`.
    ///
    /// When `clamp_to_output_edges` is `true` (tiled, monocle, and fullscreen windows), clamps
    /// `frame_phys`'s right and bottom edges to `output_phys_bounds` *before* computing
    /// `border_phys`, `content_phys`, and [`Self::border_strips`] so windows aligned with output
    /// edges at fractional scales (`2256×1504 @ 1.5×`, `1920×1080 @ 1.75×`) preserve uniform
    /// physical border thickness on all four sides.
    ///
    /// Pass `clamp_to_output_edges = false` for floating windows so dragging a floating window
    /// past the right/bottom monitor edge does not pull its border inward over its content.
    #[must_use]
    pub fn from_logical(
        frame_rect: Rect,
        output_origin: (i32, i32),
        output_phys_bounds: Rectangle<i32, Physical>,
        logical_border_width: i32,
        scale: f64,
        clamp_to_output_edges: bool,
    ) -> Self {
        let mut frame_phys = round_rect_edges_in_output(frame_rect, output_origin, scale);
        if clamp_to_output_edges {
            let max_right = output_phys_bounds.loc.x + output_phys_bounds.size.w;
            let max_bottom = output_phys_bounds.loc.y + output_phys_bounds.size.h;
            let clamped_right = (frame_phys.loc.x + frame_phys.size.w).min(max_right);
            let clamped_bottom = (frame_phys.loc.y + frame_phys.size.h).min(max_bottom);
            frame_phys.size.w = (clamped_right - frame_phys.loc.x).max(0);
            frame_phys.size.h = (clamped_bottom - frame_phys.loc.y).max(0);
        }

        let raw_border = snap_border_width(logical_border_width, scale);
        let max_border = (frame_phys.size.w / 2).min(frame_phys.size.h / 2).max(0);
        let border_phys = raw_border.min(max_border);

        let content_phys = Rectangle::new(
            Point::from((
                frame_phys.loc.x + border_phys,
                frame_phys.loc.y + border_phys,
            )),
            Size::from((
                (frame_phys.size.w - 2 * border_phys).max(0),
                (frame_phys.size.h - 2 * border_phys).max(0),
            )),
        );

        Self {
            frame_phys,
            border_phys,
            content_phys,
        }
    }

    /// Return the four mutually disjoint physical border strips `[top, bottom, left, right]`.
    ///
    /// Entries are `None` when `border_phys == 0` or the corresponding strip has zero area.
    #[must_use]
    pub fn border_strips(&self) -> [Option<Rectangle<i32, Physical>>; 4] {
        let b = self.border_phys;
        if b <= 0 || self.frame_phys.size.w <= 0 || self.frame_phys.size.h <= 0 {
            return [None; 4];
        }
        let fx = self.frame_phys.loc.x;
        let fy = self.frame_phys.loc.y;
        let fw = self.frame_phys.size.w;
        let fh = self.frame_phys.size.h;
        let inner_h = (fh - 2 * b).max(0);

        let top = Some(Rectangle::new(Point::from((fx, fy)), Size::from((fw, b))));
        let bottom = Some(Rectangle::new(
            Point::from((fx, fy + fh - b)),
            Size::from((fw, b)),
        ));
        let (left, right) = if inner_h > 0 {
            (
                Some(Rectangle::new(
                    Point::from((fx, fy + b)),
                    Size::from((b, inner_h)),
                )),
                Some(Rectangle::new(
                    Point::from((fx + fw - b, fy + b)),
                    Size::from((b, inner_h)),
                )),
            )
        } else {
            (None, None)
        };
        [top, bottom, left, right]
    }
}

/// Compute the physical render origin for a `wl_surface` tree so that its CSD
/// `xdg_surface.window_geometry.loc` aligns flush with `content_phys_origin`.
#[must_use]
pub fn surface_render_location(
    content_phys_origin: Point<i32, Physical>,
    window_geometry_loc: Point<i32, Logical>,
    scale: f64,
) -> Point<i32, Physical> {
    let s = sanitize_scale(scale);
    let offset_x = (f64::from(window_geometry_loc.x) * s).round() as i32;
    let offset_y = (f64::from(window_geometry_loc.y) * s).round() as i32;
    Point::from((
        content_phys_origin.x - offset_x,
        content_phys_origin.y - offset_y,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logical_output_size_fractional_and_integer() {
        // Laptop eDP-1: 2256x1504 @ 1.5x -> 1504x1003
        assert_eq!(logical_output_size((2256, 1504), 1.5), (1504, 1003));
        // 4K DP-1: 3840x2160 @ 2.0x -> 1920x1080
        assert_eq!(logical_output_size((3840, 2160), 2.0), (1920, 1080));
        // 1x identity
        assert_eq!(logical_output_size((1920, 1080), 1.0), (1920, 1080));
    }

    #[test]
    fn adjacent_rects_have_zero_seam_and_zero_overlap_at_fractional_scales() {
        for scale in [1.25, 1.5, 1.75, 2.0] {
            let (lw, lh) = logical_output_size((1500, 1000), scale);
            // Split horizontally into 3 odd-width columns covering [0, lw).
            let c0 = lw / 3;
            let c1 = (lw - c0) / 2;
            let c2 = lw - c0 - c1;

            let r0 = round_rect_edges(Rect::new(0, 0, c0, lh), scale);
            let r1 = round_rect_edges(Rect::new(c0, 0, c1, lh), scale);
            let r2 = round_rect_edges(Rect::new(c0 + c1, 0, c2, lh), scale);

            assert_eq!(r0.loc.x, 0);
            assert_eq!(r0.loc.x + r0.size.w, r1.loc.x, "seam between r0 and r1");
            assert_eq!(r1.loc.x + r1.size.w, r2.loc.x, "seam between r1 and r2");
            assert_eq!(
                r0.size.w + r1.size.w + r2.size.w,
                r2.loc.x + r2.size.w,
                "total width must match exact partition"
            );
        }
    }

    #[test]
    fn uniform_physical_border_thickness_at_1_5x_and_2_0x() {
        let bounds = Rectangle::from_size(Size::from((3840, 2160)));

        // 2 logical px @ 1.5x -> 3 physical px on all 4 edges
        let frame_15 = PhysicalWindowFrame::from_logical(
            Rect::new(11, 13, 333, 221),
            (0, 0),
            bounds,
            2,
            1.5,
            true,
        );
        assert_eq!(frame_15.border_phys, 3);
        let strips_15 = frame_15.border_strips();
        assert_eq!(strips_15[0].unwrap().size.h, 3); // top
        assert_eq!(strips_15[1].unwrap().size.h, 3); // bottom
        assert_eq!(strips_15[2].unwrap().size.w, 3); // left
        assert_eq!(strips_15[3].unwrap().size.w, 3); // right

        // 2 logical px @ 2.0x -> 4 physical px on all 4 edges
        let frame_20 = PhysicalWindowFrame::from_logical(
            Rect::new(11, 13, 333, 221),
            (0, 0),
            bounds,
            2,
            2.0,
            true,
        );
        assert_eq!(frame_20.border_phys, 4);
        let strips_20 = frame_20.border_strips();
        assert_eq!(strips_20[0].unwrap().size.h, 4);
        assert_eq!(strips_20[1].unwrap().size.h, 4);
        assert_eq!(strips_20[2].unwrap().size.w, 4);
        assert_eq!(strips_20[3].unwrap().size.w, 4);

        // 1 logical px @ 1.5x -> 2 physical px on all 4 edges
        assert_eq!(snap_border_width(1, 1.5), 2);
        // 0 logical px -> 0 physical px
        assert_eq!(snap_border_width(0, 1.5), 0);
    }

    #[test]
    fn fractional_scale_edge_clamping_preserves_uniform_borders() {
        // 2256x1504 @ 1.5x -> logical 1504x1003; un-clamped bottom rounds to 1505 (+1px overshoot).
        let (lw, lh) = logical_output_size((2256, 1504), 1.5);
        let bounds_15 = Rectangle::from_size(Size::from((2256, 1504)));
        let frame_15 = PhysicalWindowFrame::from_logical(
            Rect::new(0, 0, lw, lh),
            (0, 0),
            bounds_15,
            2,
            1.5,
            true,
        );
        assert_eq!(frame_15.frame_phys, bounds_15);
        assert_eq!(frame_15.border_phys, 3);
        let strips = frame_15.border_strips();
        for strip in strips.into_iter().flatten() {
            let clipped = strip.intersection(bounds_15).unwrap();
            assert_eq!(
                clipped, strip,
                "border strip must lie fully within output bounds"
            );
        }
        assert_eq!(strips[0].unwrap().size.h, 3);
        assert_eq!(strips[1].unwrap().size.h, 3);
        assert_eq!(strips[1].unwrap().loc.y + strips[1].unwrap().size.h, 1504);
        assert_eq!(strips[2].unwrap().size.w, 3);
        assert_eq!(strips[3].unwrap().size.w, 3);
        assert_eq!(strips[3].unwrap().loc.x + strips[3].unwrap().size.w, 2256);

        // 1920x1080 @ 1.75x -> logical 1098x618; un-clamped right/bottom round to 1922x1082 (+2px).
        let (lw, lh) = logical_output_size((1920, 1080), 1.75);
        let bounds_175 = Rectangle::from_size(Size::from((1920, 1080)));
        let frame_175 = PhysicalWindowFrame::from_logical(
            Rect::new(0, 0, lw, lh),
            (0, 0),
            bounds_175,
            2,
            1.75,
            true,
        );
        assert_eq!(frame_175.frame_phys, bounds_175);
        assert_eq!(frame_175.border_phys, 4);
        let strips = frame_175.border_strips();
        assert_eq!(strips[0].unwrap().size.h, 4);
        assert_eq!(strips[1].unwrap().size.h, 4);
        assert_eq!(strips[1].unwrap().loc.y + strips[1].unwrap().size.h, 1080);
        assert_eq!(strips[2].unwrap().size.w, 4);
        assert_eq!(strips[3].unwrap().size.w, 4);
        assert_eq!(strips[3].unwrap().loc.x + strips[3].unwrap().size.w, 1920);
    }

    #[test]
    fn floating_window_dragged_past_output_edge_does_not_clamp_border_inward() {
        // 2256x1504 @ 1.5x -> logical 1504x1003.
        let bounds_15 = Rectangle::from_size(Size::from((2256, 1504)));
        // Floating window dragged 100 logical px past both the right and bottom output edges.
        let floating_rect = Rect::new(1304, 803, 300, 300);
        let frame =
            PhysicalWindowFrame::from_logical(floating_rect, (0, 0), bounds_15, 2, 1.5, false);

        // Outer frame extends past 2256x1504 without being clamped inward.
        assert_eq!(frame.frame_phys.loc, Point::from((1956, 1205)));
        assert_eq!(frame.frame_phys.size, Size::from((450, 450)));
        assert_eq!(frame.border_phys, 3);

        // Right and bottom borders remain off-screen (outside output_phys_bounds), NOT pulled
        // inward onto the visible portion of the floating window.
        let strips = frame.border_strips();
        let bottom = strips[1].unwrap();
        let right = strips[3].unwrap();
        assert_eq!(bottom.loc.y, 1205 + 450 - 3);
        assert_eq!(right.loc.x, 1956 + 450 - 3);
        assert!(
            bottom.intersection(bounds_15).is_none(),
            "off-screen bottom border must clip away rather than pull inward"
        );
        assert!(
            right.intersection(bounds_15).is_none(),
            "off-screen right border must clip away rather than pull inward"
        );
    }

    #[test]
    fn csd_offset_aligns_window_geometry_to_content_origin() {
        let loc = surface_render_location(Point::from((30, 40)), Point::from((10, 12)), 1.5);
        assert_eq!(loc, Point::from((15, 22)));
    }
}
