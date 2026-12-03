//! XCursor theme loading, `MemoryRenderBuffer` caching, built-in crisp bitmap fallback,
//! and cursor render element assembly (`Named`, `Surface`, `Hidden`) with `Kind::Cursor`
//! so `DrmCompositor` can promote cursors to DRM hardware planes or composite in software.

use std::collections::HashMap;
use std::{env, fs};

use leaf_core::{MonitorId, Rect};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::element::surface::{
    WaylandSurfaceRenderElement, render_elements_from_surface_tree,
};
use smithay::backend::renderer::{ImportAll, ImportMem, Renderer};
use smithay::input::pointer::{CursorIcon, CursorImageStatus, CursorImageSurfaceData};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{
    Buffer, IsAlive, Logical, Physical, Point, Rectangle, Scale, Size, Transform,
};
use smithay::wayland::compositor;
use tracing::{info, warn};
use xcursor::CursorTheme;
use xcursor::parser::Image as XCursorImage;

use crate::render::LeafRenderElement;
use crate::render::geometry::sanitize_scale;
use crate::state::LeafState;

/// Default logical cursor size in pixels when `XCURSOR_SIZE` is unset or invalid.
pub const DEFAULT_CURSOR_SIZE: u32 = 24;

/// Built-in 16x16 crisp arrow cursor bitmap (`#` = opaque black outline, `W` = opaque white fill,
/// `.` = transparent). Hotspot is `(0, 0)` (top-left tip).
const FALLBACK_CURSOR_DIM: u32 = 16;
const FALLBACK_CURSOR_BITMAP: [&str; 16] = [
    "#...............",
    "##..............",
    "#W#.............",
    "#WW#............",
    "#WWW#...........",
    "#WWWW#..........",
    "#WWWWW#.........",
    "#WWWWWW#........",
    "#WWWWWWW#.......",
    "#WWWWWWWW#......",
    "#WWWWW####......",
    "#WW#WW#.........",
    "#W#.#WW#........",
    "##..#WW#........",
    "....#WW#........",
    ".....##.........",
];

/// Built-in 16x16 horizontal resize cursor bitmap (`↔`, hotspot `(7, 7)`).
const FALLBACK_EW_RESIZE_BITMAP: [&str; 16] = [
    "................",
    "................",
    "................",
    "....#......#....",
    "...##......##...",
    "..#W#......#W#..",
    ".#WW########WW#.",
    "#WWWWWWWWWWWWWW#",
    ".#WW########WW#.",
    "..#W#......#W#..",
    "...##......##...",
    "....#......#....",
    "................",
    "................",
    "................",
    "................",
];

/// Built-in 16x16 vertical resize cursor bitmap (`↕`, hotspot `(7, 7)`).
const FALLBACK_NS_RESIZE_BITMAP: [&str; 16] = [
    ".......#........",
    "......#W#.......",
    ".....#WWW#......",
    "....#WWWWW#.....",
    "...#WWWWWWW#....",
    ".....##W##......",
    "......#W#.......",
    "......#W#.......",
    "......#W#.......",
    "......#W#.......",
    ".....##W##......",
    "...#WWWWWWW#....",
    "....#WWWWW#.....",
    ".....#WWW#......",
    "......#W#.......",
    ".......#........",
];

/// Cached GPU-uploadable cursor image and logical hotspot metadata.
#[derive(Debug, Clone)]
pub struct CachedCursorImage {
    pub buffer: MemoryRenderBuffer,
    pub src_size: Size<i32, Buffer>,
    pub logical_size: Size<i32, Logical>,
    pub hotspot_logical: Point<f64, Logical>,
}

/// Loads and caches `MemoryRenderBuffer` cursor textures per `(CursorIcon, target_px)`.
pub struct CursorThemeCache {
    theme: Option<CursorTheme>,
    base_size: u32,
    cache: HashMap<(CursorIcon, u32), CachedCursorImage>,
}

impl CursorThemeCache {
    /// Initialize from `XCURSOR_THEME` (default `"default"`, falling back to `"Adwaita"` /
    /// `"Yaru"` if the configured theme cannot resolve a default cursor) and `XCURSOR_SIZE`
    /// (default `24`).
    #[must_use]
    pub fn from_env() -> Self {
        let env_theme = env::var("XCURSOR_THEME")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let base_size = env::var("XCURSOR_SIZE")
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .map_or(DEFAULT_CURSOR_SIZE, |s| s.clamp(8, 128));

        let mut candidate_themes: Vec<String> = Vec::new();
        if let Some(name) = env_theme {
            candidate_themes.push(name);
        }
        for fallback in ["default", "Adwaita", "Yaru"] {
            if !candidate_themes.iter().any(|t| t == fallback) {
                candidate_themes.push(fallback.to_string());
            }
        }

        let mut resolved: Option<(String, CursorTheme, String)> = None;
        for theme_name in &candidate_themes {
            let theme = CursorTheme::load(theme_name);
            if let Some(path) = theme
                .load_icon("default")
                .or_else(|| theme.load_icon("left_ptr"))
                && let Ok(bytes) = fs::read(&path)
                && xcursor::parser::parse_xcursor(&bytes).is_some()
            {
                resolved = Some((
                    theme_name.clone(),
                    theme,
                    path.to_string_lossy().into_owned(),
                ));
                break;
            }
        }

        let theme = if let Some((name, theme, sample_path)) = resolved {
            info!(
                "initialized xcursor theme '{name}' (base_size={base_size}, sample={sample_path})"
            );
            Some(theme)
        } else {
            warn!(
                "no usable xcursor theme found (tried {candidate_themes:?}); \
                 using built-in fallback cursor bitmaps"
            );
            None
        };

        Self {
            theme,
            base_size,
            cache: HashMap::new(),
        }
    }

    /// Create a deterministic cache that always uses the built-in crisp bitmap fallback
    /// (independent of host `XCURSOR_THEME` installation; used by offscreen pixel tests).
    #[must_use]
    pub fn with_fallback_only(base_size: u32) -> Self {
        Self {
            theme: None,
            base_size: base_size.clamp(8, 128),
            cache: HashMap::new(),
        }
    }

    /// Return the configured base logical cursor size in pixels.
    #[must_use]
    pub const fn base_size(&self) -> u32 {
        self.base_size
    }

    /// Compute the target physical pixel size for `scale`.
    #[must_use]
    pub fn target_pixel_size(&self, scale: f64) -> u32 {
        (f64::from(self.base_size) * sanitize_scale(scale))
            .round()
            .clamp(8.0, 256.0) as u32
    }

    /// Fetch or load & cache the [`CachedCursorImage`] for `(icon, scale)`.
    pub fn get_or_load(&mut self, icon: CursorIcon, scale: f64) -> &CachedCursorImage {
        let target_px = self.target_pixel_size(scale);
        let key = (icon, target_px);
        if !self.cache.contains_key(&key) {
            let loaded = self
                .load_from_theme(icon, target_px)
                .unwrap_or_else(|| build_fallback_cursor_for_icon(icon, self.base_size));
            self.cache.insert(key, loaded);
        }
        self.cache
            .get(&key)
            .expect("cached cursor image must exist after insertion")
    }

    fn load_from_theme(&self, icon: CursorIcon, target_px: u32) -> Option<CachedCursorImage> {
        let theme = self.theme.as_ref()?;
        let mut candidates: Vec<&str> = Vec::with_capacity(4 + icon.alt_names().len());
        candidates.push(icon.name());
        candidates.extend_from_slice(icon.alt_names());
        if icon != CursorIcon::Default {
            candidates.push(CursorIcon::Default.name());
        }
        candidates.push("left_ptr");

        for name in candidates {
            let Some(path) = theme.load_icon(name) else {
                continue;
            };
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            let Some(images) = xcursor::parser::parse_xcursor(&bytes) else {
                continue;
            };
            if let Some(best) = select_best_image(&images, target_px)
                && let Some(cached) = cached_from_xcursor(best, self.base_size)
            {
                return Some(cached);
            }
        }
        None
    }
}

/// Select the `xcursor` image whose nominal `size` is closest to `target_px` (with valid pixel data).
fn select_best_image(images: &[XCursorImage], target_px: u32) -> Option<&XCursorImage> {
    images
        .iter()
        .filter(|img| {
            img.width > 0
                && img.height > 0
                && img.pixels_rgba.len() == (img.width as usize) * (img.height as usize) * 4
        })
        .min_by_key(|img| img.size.abs_diff(target_px))
}

/// Build a [`CachedCursorImage`] from a parsed [`XCursorImage`].
///
/// `xcursor` reads raw little-endian ARGB8888 (`[B, G, R, A]` premultiplied) bytes into
/// `pixels_rgba`, which matches `Fourcc::Argb8888` directly for both GL and DRM cursor planes.
fn cached_from_xcursor(img: &XCursorImage, base_size: u32) -> Option<CachedCursorImage> {
    let w = i32::try_from(img.width).ok()?;
    let h = i32::try_from(img.height).ok()?;
    if w <= 0 || h <= 0 {
        return None;
    }

    let nominal = f64::from(img.size.max(1));
    let scale_to_logical = f64::from(base_size) / nominal;
    let logical_w = (f64::from(img.width) * scale_to_logical).round().max(1.0) as i32;
    let logical_h = (f64::from(img.height) * scale_to_logical).round().max(1.0) as i32;

    let hotspot_x = f64::from(img.xhot) * (f64::from(logical_w) / f64::from(img.width));
    let hotspot_y = f64::from(img.yhot) * (f64::from(logical_h) / f64::from(img.height));

    let buffer = MemoryRenderBuffer::from_slice(
        &img.pixels_rgba,
        Fourcc::Argb8888,
        (w, h),
        1,
        Transform::Normal,
        None,
    );

    Some(CachedCursorImage {
        buffer,
        src_size: Size::from((w, h)),
        logical_size: Size::from((logical_w, logical_h)),
        hotspot_logical: Point::from((hotspot_x, hotspot_y)),
    })
}

/// Generate the built-in crisp 16x16 arrow cursor (`Fourcc::Argb8888`, hotspot `(0, 0)`).
#[must_use]
pub fn build_fallback_cursor(base_size: u32) -> CachedCursorImage {
    build_fallback_cursor_for_icon(CursorIcon::Default, base_size)
}

/// Generate a built-in crisp 16x16 fallback cursor matching `icon` (`Fourcc::Argb8888`).
#[must_use]
pub fn build_fallback_cursor_for_icon(icon: CursorIcon, base_size: u32) -> CachedCursorImage {
    let (bitmap, hot_px) = match icon {
        CursorIcon::EwResize
        | CursorIcon::ColResize
        | CursorIcon::EResize
        | CursorIcon::WResize => (&FALLBACK_EW_RESIZE_BITMAP, (7.0, 7.0)),
        CursorIcon::NsResize
        | CursorIcon::RowResize
        | CursorIcon::NResize
        | CursorIcon::SResize => (&FALLBACK_NS_RESIZE_BITMAP, (7.0, 7.0)),
        _ => (&FALLBACK_CURSOR_BITMAP, (0.0, 0.0)),
    };

    let dim = FALLBACK_CURSOR_DIM as usize;
    let mut pixels = vec![0u8; dim * dim * 4];

    for (y, row) in bitmap.iter().enumerate() {
        for (x, ch) in row.bytes().enumerate() {
            let idx = (y * dim + x) * 4;
            match ch {
                b'#' => {
                    // Opaque black in ARGB8888 little-endian: [B=0, G=0, R=0, A=255]
                    pixels[idx] = 0;
                    pixels[idx + 1] = 0;
                    pixels[idx + 2] = 0;
                    pixels[idx + 3] = 255;
                }
                b'W' => {
                    // Opaque white in ARGB8888 little-endian: [B=255, G=255, R=255, A=255]
                    pixels[idx] = 255;
                    pixels[idx + 1] = 255;
                    pixels[idx + 2] = 255;
                    pixels[idx + 3] = 255;
                }
                _ => {}
            }
        }
    }

    let dim_i32 = FALLBACK_CURSOR_DIM as i32;
    let logical_dim = base_size.clamp(8, 128) as i32;
    let scale = f64::from(logical_dim) / f64::from(dim_i32);
    let buffer = MemoryRenderBuffer::from_slice(
        &pixels,
        Fourcc::Argb8888,
        (dim_i32, dim_i32),
        1,
        Transform::Normal,
        None,
    );

    CachedCursorImage {
        buffer,
        src_size: Size::from((dim_i32, dim_i32)),
        logical_size: Size::from((logical_dim, logical_dim)),
        hotspot_logical: Point::from((hot_px.0 * scale, hot_px.1 * scale)),
    }
}

/// Returns `true` if `pointer_loc` lies strictly within `monitor_geometry`.
///
/// Unlike `pointer::monitor_at`, this does NOT fall back to `focused_monitor` so adjacent
/// monitors never display a ghost cursor when the pointer moves onto another output.
#[must_use]
pub fn pointer_in_monitor(monitor_geometry: Rect, pointer_loc: Point<f64, Logical>) -> bool {
    let x = f64::from(monitor_geometry.x);
    let y = f64::from(monitor_geometry.y);
    let right = f64::from(monitor_geometry.right());
    let bottom = f64::from(monitor_geometry.bottom());
    pointer_loc.x >= x && pointer_loc.x < right && pointer_loc.y >= y && pointer_loc.y < bottom
}

/// Read the logical cursor hotspot committed via `wl_pointer.set_cursor` on `surface`.
#[must_use]
pub fn surface_cursor_hotspot(surface: &WlSurface) -> Point<i32, Logical> {
    compositor::with_states(surface, |states| {
        states
            .data_map
            .get::<CursorImageSurfaceData>()
            .and_then(|data| data.lock().ok().map(|attrs| attrs.hotspot))
            .unwrap_or_else(|| Point::from((0, 0)))
    })
}

/// Assemble front-most (`Kind::Cursor`) render elements for `monitor_id`.
///
/// Returns an empty vector when the pointer is outside `monitor_id` or when
/// `state.cursor_status` is [`CursorImageStatus::Hidden`].
pub fn assemble_cursor_elements<R>(
    renderer: &mut R,
    state: &LeafState,
    monitor_id: MonitorId,
    cursor_cache: &mut CursorThemeCache,
) -> Vec<LeafRenderElement<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    let Some(monitor) = state.core.monitors.get(monitor_id) else {
        return Vec::new();
    };
    let Some(output) = state.outputs.get(&monitor_id) else {
        return Vec::new();
    };

    let pointer_loc = state.pointer.location;
    if !pointer_in_monitor(monitor.geometry, pointer_loc) {
        return Vec::new();
    }

    let scale = sanitize_scale(output.current_scale().fractional_scale());
    let output_origin = (monitor.geometry.x, monitor.geometry.y);

    match &state.cursor_status {
        CursorImageStatus::Hidden => Vec::new(),
        CursorImageStatus::Named(icon) => render_named_cursor(
            renderer,
            cursor_cache,
            *icon,
            pointer_loc,
            output_origin,
            scale,
        ),
        CursorImageStatus::Surface(surface) => {
            if !surface.alive() {
                return render_named_cursor(
                    renderer,
                    cursor_cache,
                    CursorIcon::Default,
                    pointer_loc,
                    output_origin,
                    scale,
                );
            }
            let hotspot = surface_cursor_hotspot(surface);
            let rel_x = pointer_loc.x - f64::from(output_origin.0) - f64::from(hotspot.x);
            let rel_y = pointer_loc.y - f64::from(output_origin.1) - f64::from(hotspot.y);
            let phys_loc = Point::<i32, Physical>::from((
                (rel_x * scale).round() as i32,
                (rel_y * scale).round() as i32,
            ));

            let elements: Vec<WaylandSurfaceRenderElement<R>> = render_elements_from_surface_tree(
                renderer,
                surface,
                phys_loc,
                Scale::from(scale),
                1.0,
                Kind::Cursor,
            );
            elements
                .into_iter()
                .map(LeafRenderElement::Surface)
                .collect()
        }
    }
}

fn render_named_cursor<R>(
    renderer: &mut R,
    cursor_cache: &mut CursorThemeCache,
    icon: CursorIcon,
    pointer_loc: Point<f64, Logical>,
    output_origin: (i32, i32),
    scale: f64,
) -> Vec<LeafRenderElement<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    let cached = cursor_cache.get_or_load(icon, scale);
    let rel_x = pointer_loc.x - f64::from(output_origin.0) - cached.hotspot_logical.x;
    let rel_y = pointer_loc.y - f64::from(output_origin.1) - cached.hotspot_logical.y;
    let phys_loc = Point::<f64, Physical>::from((rel_x * scale, rel_y * scale));
    let src = Rectangle::from_size(Size::from((
        f64::from(cached.src_size.w),
        f64::from(cached.src_size.h),
    )));

    match MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        phys_loc,
        &cached.buffer,
        Some(1.0),
        Some(src),
        Some(cached.logical_size),
        Kind::Cursor,
    ) {
        Ok(elem) => vec![LeafRenderElement::Memory(elem)],
        Err(err) => {
            warn!("failed to create cursor MemoryRenderBufferRenderElement: {err}");
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_cursor_dimensions_and_hotspot() {
        let img = build_fallback_cursor(24);
        assert_eq!(img.src_size, Size::from((16, 16)));
        assert_eq!(img.logical_size, Size::from((24, 24)));
        assert_eq!(img.hotspot_logical, Point::from((0.0, 0.0)));
    }

    #[test]
    fn cache_keys_by_icon_and_scaled_pixel_size() {
        let mut cache = CursorThemeCache::with_fallback_only(24);
        assert_eq!(cache.target_pixel_size(1.0), 24);
        assert_eq!(cache.target_pixel_size(1.5), 36);
        assert_eq!(cache.target_pixel_size(2.0), 48);

        let _ = cache.get_or_load(CursorIcon::Default, 1.0);
        let _ = cache.get_or_load(CursorIcon::Default, 1.0);
        assert_eq!(cache.cache.len(), 1);

        let _ = cache.get_or_load(CursorIcon::Default, 1.5);
        assert_eq!(cache.cache.len(), 2);

        let _ = cache.get_or_load(CursorIcon::ColResize, 1.5);
        assert_eq!(cache.cache.len(), 3);
    }

    #[test]
    fn fallback_resize_cursors_have_centered_hotspots() {
        let ew = build_fallback_cursor_for_icon(CursorIcon::EwResize, 24);
        assert_eq!(ew.src_size, Size::from((16, 16)));
        assert_eq!(ew.logical_size, Size::from((24, 24)));
        assert!((ew.hotspot_logical.x - 10.5).abs() < 0.01);
        assert!((ew.hotspot_logical.y - 10.5).abs() < 0.01);

        let ns = build_fallback_cursor_for_icon(CursorIcon::NsResize, 24);
        assert_eq!(ns.src_size, Size::from((16, 16)));
        assert_eq!(ns.logical_size, Size::from((24, 24)));
        assert!((ns.hotspot_logical.x - 10.5).abs() < 0.01);
        assert!((ns.hotspot_logical.y - 10.5).abs() < 0.01);
    }

    #[test]
    fn pointer_in_monitor_excludes_adjacent_monitors() {
        let left = Rect::new(0, 0, 1920, 1080);
        let right = Rect::new(1920, 0, 1920, 1080);

        assert!(pointer_in_monitor(left, Point::from((0.0, 0.0))));
        assert!(pointer_in_monitor(left, Point::from((1919.9, 1079.9))));
        assert!(!pointer_in_monitor(left, Point::from((1920.0, 500.0))));
        assert!(pointer_in_monitor(right, Point::from((1920.0, 500.0))));
        assert!(!pointer_in_monitor(right, Point::from((1919.9, 500.0))));
    }
}
