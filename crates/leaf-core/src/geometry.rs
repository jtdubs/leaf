//! Logical coordinate geometry and exact integer BSP rectangle partitioning.

use serde::{Deserialize, Serialize};

/// Minimum allowed split ratio (inclusive).
pub const MIN_RATIO: f32 = 0.05;
/// Maximum allowed split ratio (inclusive).
pub const MAX_RATIO: f32 = 0.95;

/// Clamp a split ratio into `[MIN_RATIO, MAX_RATIO]`, falling back to `0.5` for non-finite values.
#[must_use]
pub fn clamp_ratio(ratio: f32) -> f32 {
    if !ratio.is_finite() {
        return 0.5;
    }
    ratio.clamp(MIN_RATIO, MAX_RATIO)
}

/// 2D point in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    #[must_use]
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

/// 2D dimensions in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
pub struct Size {
    pub width: i32,
    pub height: i32,
}

impl Size {
    #[must_use]
    pub const fn new(width: i32, height: i32) -> Self {
        Self { width, height }
    }
}

/// Axis-aligned rectangle in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    #[must_use]
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[must_use]
    pub const fn from_origin_size(origin: Point, size: Size) -> Self {
        Self {
            x: origin.x,
            y: origin.y,
            width: size.width,
            height: size.height,
        }
    }

    #[must_use]
    pub const fn origin(self) -> Point {
        Point::new(self.x, self.y)
    }

    #[must_use]
    pub const fn size(self) -> Size {
        Size::new(self.width, self.height)
    }

    #[must_use]
    pub const fn right(self) -> i32 {
        self.x.saturating_add(self.width)
    }

    #[must_use]
    pub const fn bottom(self) -> i32 {
        self.y.saturating_add(self.height)
    }

    #[must_use]
    pub const fn center(self) -> Point {
        Point::new(self.x + self.width / 2, self.y + self.height / 2)
    }

    #[must_use]
    pub const fn area(self) -> i64 {
        let w = if self.width > 0 { self.width as i64 } else { 0 };
        let h = if self.height > 0 {
            self.height as i64
        } else {
            0
        };
        w * h
    }

    #[must_use]
    pub const fn contains_point(self, point: Point) -> bool {
        point.x >= self.x && point.x < self.right() && point.y >= self.y && point.y < self.bottom()
    }

    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        self.x < other.right()
            && self.right() > other.x
            && self.y < other.bottom()
            && self.bottom() > other.y
    }

    /// Ensure `width >= 1 && height >= 1` for Wayland `xdg_toplevel.configure` safety.
    #[must_use]
    pub const fn clamp_min_one(self) -> Self {
        Self {
            x: self.x,
            y: self.y,
            width: if self.width < 1 { 1 } else { self.width },
            height: if self.height < 1 { 1 } else { self.height },
        }
    }

    /// Inset the rectangle on all four sides, clamping effective inset so `width >= 1 && height >= 1`.
    #[must_use]
    pub fn inset_clamped(self, margin: i32) -> Self {
        let m = margin.max(0);
        let max_mx = ((self.width - 1) / 2).max(0);
        let max_my = ((self.height - 1) / 2).max(0);
        let mx = m.min(max_mx);
        let my = m.min(max_my);
        Self {
            x: self.x + mx,
            y: self.y + my,
            width: (self.width - 2 * mx).max(1),
            height: (self.height - 2 * my).max(1),
        }
    }

    /// Inset each side independently, clamping so resulting width and height are `>= 1`.
    #[must_use]
    pub fn inset_sides_clamped(self, left: i32, top: i32, right: i32, bottom: i32) -> Self {
        let l = left.max(0);
        let r = right.max(0);
        let t = top.max(0);
        let b = bottom.max(0);

        let (eff_l, eff_r) = if l + r < self.width {
            (l, r)
        } else {
            let avail = (self.width - 1).max(0);
            let half = avail / 2;
            (half, avail - half)
        };

        let (eff_t, eff_b) = if t + b < self.height {
            (t, b)
        } else {
            let avail = (self.height - 1).max(0);
            let half = avail / 2;
            (half, avail - half)
        };

        Self {
            x: self.x + eff_l,
            y: self.y + eff_t,
            width: (self.width - eff_l - eff_r).max(1),
            height: (self.height - eff_t - eff_b).max(1),
        }
    }

    /// Partition horizontally (`left | right`) with exact integer arithmetic:
    /// `first.width + second.width == self.width`.
    #[must_use]
    pub fn split_horizontal(self, ratio: f32) -> (Self, Self) {
        let r = clamp_ratio(ratio);
        let w = self.width.max(0);
        let first_w = ((w as f32) * r).round() as i32;
        let first_w = if w >= 2 {
            first_w.clamp(1, w - 1)
        } else {
            first_w.clamp(0, w)
        };
        let second_w = w - first_w;
        (
            Self::new(self.x, self.y, first_w, self.height),
            Self::new(self.x + first_w, self.y, second_w, self.height),
        )
    }

    /// Partition vertically (`top / bottom`) with exact integer arithmetic:
    /// `first.height + second.height == self.height`.
    #[must_use]
    pub fn split_vertical(self, ratio: f32) -> (Self, Self) {
        let r = clamp_ratio(ratio);
        let h = self.height.max(0);
        let first_h = ((h as f32) * r).round() as i32;
        let first_h = if h >= 2 {
            first_h.clamp(1, h - 1)
        } else {
            first_h.clamp(0, h)
        };
        let second_h = h - first_h;
        (
            Self::new(self.x, self.y, self.width, first_h),
            Self::new(self.x, self.y + first_h, self.width, second_h),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_ratio_handles_bounds_and_nan() {
        assert_eq!(clamp_ratio(0.0), MIN_RATIO);
        assert_eq!(clamp_ratio(1.5), MAX_RATIO);
        assert_eq!(clamp_ratio(0.5), 0.5);
        assert_eq!(clamp_ratio(f32::NAN), 0.5);
        assert_eq!(clamp_ratio(f32::INFINITY), 0.5);
    }

    #[test]
    fn exact_integer_splits() {
        let parent = Rect::new(10, 20, 1921, 1081);
        let (a, b) = parent.split_horizontal(0.5);
        assert_eq!(a.width + b.width, parent.width);
        assert_eq!(a.right(), b.x);
        assert_eq!(b.right(), parent.right());

        let (t, bot) = parent.split_vertical(0.333);
        assert_eq!(t.height + bot.height, parent.height);
        assert_eq!(t.bottom(), bot.y);
        assert_eq!(bot.bottom(), parent.bottom());
    }

    #[test]
    fn inset_clamped_never_zero() {
        let tiny = Rect::new(0, 0, 4, 4);
        let inset = tiny.inset_clamped(100);
        assert!(inset.width >= 1 && inset.height >= 1);
    }
}
