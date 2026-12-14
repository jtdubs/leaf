//! XCursor theme loading, `MemoryRenderBuffer` caching, built-in crisp bitmap fallback,
//! and cursor render element assembly (`Named`, `Surface`, `Hidden`) with `Kind::Cursor`
//! so `DrmCompositor` can promote cursors to DRM hardware planes or composite in software.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::{env, fs};

use leaf_config::CursorConfig;
use leaf_core::{LeafContent, MonitorId, Rect, WindowId};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::element::surface::{
    WaylandSurfaceRenderElement, render_elements_from_surface_tree,
};
use smithay::backend::renderer::element::utils::CropRenderElement;
use smithay::backend::renderer::{ImportAll, ImportMem, Renderer};
use smithay::input::pointer::{CursorIcon, CursorImageStatus, CursorImageSurfaceData};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{
    Buffer, IsAlive, Logical, Physical, Point, Rectangle, Scale, Size, Transform,
};
use smithay::wayland::compositor;
use tracing::{debug, info, warn};
use xcursor::parser::{self, Image as XCursorImage};

use crate::render::LeafRenderElement;
use crate::render::geometry::sanitize_scale;
use crate::state::LeafState;

/// Default logical cursor size in pixels when both `cursor.size` and `XCURSOR_SIZE` are unset.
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
    /// `true` when loaded from an on-disk XCursor theme file rather than the built-in 16×16 bitmap.
    pub from_xcursor_theme: bool,
}

/// Active resolved XCursor theme name and pre-flattened inheritance `cursors/` directories.
#[derive(Debug, Clone)]
struct ResolvedCursorTheme {
    name: String,
    /// Ordered list of existing `<theme>/cursors` directories across the theme's transitive
    /// `Inherits=` chain, pre-resolved once during init/reload to avoid repeated `index.theme`
    /// disk reads on cursor alias misses.
    cursor_dirs: Vec<PathBuf>,
}

impl ResolvedCursorTheme {
    /// Pre-resolve the flattened `cursors/` search directories for `name` and all transitively
    /// inherited themes (`index.theme` `Inherits=`, with cycle detection).
    fn new(name: String, search_paths: &[PathBuf]) -> Self {
        let mut cursor_dirs = Vec::new();
        let mut visited = HashSet::new();
        collect_theme_cursor_dirs(&name, search_paths, &mut visited, &mut cursor_dirs);
        Self { name, cursor_dirs }
    }

    /// Locate `icon_name` across the pre-resolved `cursors/` directory chain.
    fn load_icon(&self, icon_name: &str) -> Option<PathBuf> {
        for dir in &self.cursor_dirs {
            let icon_path = dir.join(icon_name);
            if icon_path.is_file() {
                return Some(icon_path);
            }
        }
        None
    }
}

/// Resolve the effective `(XCURSOR_THEME, XCURSOR_SIZE)` values to export to child processes
/// and `dbus-update-activation-environment`, honoring KDL `cursor` config first, then existing
/// process environment variables, then standard defaults.
#[must_use]
pub fn effective_cursor_env(config: &CursorConfig) -> (Option<String>, u32) {
    let base_size = resolve_base_size(config);
    let theme = config
        .theme
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            env::var("XCURSOR_THEME")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            let search_paths = collect_search_paths();
            find_first_usable_theme(&candidate_theme_names(config), &search_paths)
                .map(|(theme, _)| theme.name)
        });
    (theme, base_size)
}

fn resolve_base_size(config: &CursorConfig) -> u32 {
    if let Some(size) = config.size {
        return size.clamp(8, 128);
    }
    env::var("XCURSOR_SIZE")
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .map_or(DEFAULT_CURSOR_SIZE, |s| s.clamp(8, 128))
}

fn candidate_theme_names(config: &CursorConfig) -> Vec<String> {
    let mut candidates = Vec::new();
    let mut push_unique = |name: &str| {
        let trimmed = name.trim();
        if !trimmed.is_empty() && !candidates.iter().any(|existing| existing == trimmed) {
            candidates.push(trimmed.to_string());
        }
    };

    if let Some(ref cfg_theme) = config.theme {
        push_unique(cfg_theme);
    }
    if let Ok(env_theme) = env::var("XCURSOR_THEME") {
        push_unique(&env_theme);
    }
    for fallback in ["default", "Adwaita", "Yaru", "DMZ-White", "DMZ-Black"] {
        push_unique(fallback);
    }
    candidates
}

fn find_first_usable_theme(
    candidates: &[String],
    search_paths: &[PathBuf],
) -> Option<(ResolvedCursorTheme, PathBuf)> {
    for theme_name in candidates {
        let theme = ResolvedCursorTheme::new(theme_name.clone(), search_paths);
        for probe in ["default", "left_ptr", "arrow", "top_left_arrow"] {
            if let Some(path) = theme.load_icon(probe)
                && let Ok(bytes) = fs::read(&path)
                && parser::parse_xcursor(&bytes).is_some()
            {
                return Some((theme, path));
            }
        }
    }
    None
}

/// Loads and caches `MemoryRenderBuffer` cursor textures per `(CursorIcon, target_px)`.
pub struct CursorThemeCache {
    theme: Option<ResolvedCursorTheme>,
    base_size: u32,
    cache: HashMap<(CursorIcon, u32), CachedCursorImage>,
}

impl CursorThemeCache {
    /// Initialize from KDL [`CursorConfig`], falling back to `XCURSOR_THEME`/`XCURSOR_SIZE`
    /// environment variables, then `"default"` → `"Adwaita"` → `"Yaru"`.
    #[must_use]
    pub fn from_config(config: &CursorConfig) -> Self {
        Self::from_config_with_search_paths(config, collect_search_paths())
    }

    /// Initialize from [`CursorConfig`] using explicit icon `search_paths` (used by unit tests).
    #[must_use]
    pub fn from_config_with_search_paths(
        config: &CursorConfig,
        search_paths: Vec<PathBuf>,
    ) -> Self {
        let base_size = resolve_base_size(config);
        let candidate_themes = candidate_theme_names(config);

        let theme = if let Some((resolved, sample_path)) =
            find_first_usable_theme(&candidate_themes, &search_paths)
        {
            info!(
                "initialized xcursor theme '{}' (base_size={base_size}, dirs={}, sample={})",
                resolved.name,
                resolved.cursor_dirs.len(),
                sample_path.display()
            );
            Some(resolved)
        } else {
            warn!(
                "no usable xcursor theme found (tried {candidate_themes:?} in {search_paths:?}); \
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

    /// Return the resolved XCursor theme name, or `None` when using built-in fallback bitmaps.
    #[must_use]
    pub fn theme_name(&self) -> Option<&str> {
        self.theme.as_ref().map(|t| t.name.as_str())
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
        let theme = self.theme.as_ref();
        let base_size = self.base_size;
        self.cache.entry(key).or_insert_with(|| {
            load_from_theme(theme, base_size, icon, target_px).unwrap_or_else(|| {
                if let Some(theme) = theme {
                    warn!(
                        theme = %theme.name,
                        ?icon,
                        target_px,
                        "xcursor icon missing in theme; falling back to built-in bitmap"
                    );
                }
                build_fallback_cursor_for_icon(icon, base_size)
            })
        })
    }
}

fn load_from_theme(
    theme: Option<&ResolvedCursorTheme>,
    base_size: u32,
    icon: CursorIcon,
    target_px: u32,
) -> Option<CachedCursorImage> {
    let theme = theme?;
    let candidates = icon_name_candidates(icon);

    for name in candidates {
        let Some(path) = theme.load_icon(name) else {
            continue;
        };
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let Some(images) = parser::parse_xcursor(&bytes) else {
            continue;
        };
        if let Some(best) = select_best_image(&images, target_px)
            && let Some(cached) = cached_from_xcursor(best, base_size)
        {
            debug!(
                theme = %theme.name,
                ?icon,
                matched = name,
                path = %path.display(),
                target_px,
                nominal_size = best.size,
                width = best.width,
                height = best.height,
                "loaded xcursor icon"
            );
            return Some(cached);
        }
    }
    None
}

/// Load the raw RGBA pixels, `(width, height)`, and `(xhot, yhot)` for `CursorIcon::Default`
/// at `scale` from `CursorConfig` (for `X11Wm::set_cursor`).
#[must_use]
pub fn load_x11_default_cursor(
    config: &CursorConfig,
    scale: f64,
) -> Option<(Vec<u8>, u16, u16, u16, u16)> {
    let base_size = resolve_base_size(config);
    let target_px = (f64::from(base_size) * sanitize_scale(scale))
        .round()
        .clamp(8.0, 256.0) as u32;
    let search_paths = collect_search_paths();
    let candidate_themes = candidate_theme_names(config);
    let (theme, _) = find_first_usable_theme(&candidate_themes, &search_paths)?;

    for name in icon_name_candidates(CursorIcon::Default) {
        let Some(path) = theme.load_icon(name) else {
            continue;
        };
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let Some(images) = parser::parse_xcursor(&bytes) else {
            continue;
        };
        if let Some(best) = select_best_image(&images, target_px) {
            let w = u16::try_from(best.width).ok()?;
            let h = u16::try_from(best.height).ok()?;
            let hx = u16::try_from(best.xhot)
                .unwrap_or(0)
                .min(w.saturating_sub(1));
            let hy = u16::try_from(best.yhot)
                .unwrap_or(0)
                .min(h.saturating_sub(1));
            if w > 0 && h > 0 && best.pixels_rgba.len() >= usize::from(w) * usize::from(h) * 4 {
                return Some((best.pixels_rgba.clone(), w, h, hx, hy));
            }
        }
    }
    None
}

/// Build the ordered list of CSS and legacy X11 cursor icon names to probe for `icon`.
fn icon_name_candidates(icon: CursorIcon) -> Vec<&'static str> {
    let mut candidates: Vec<&'static str> = Vec::with_capacity(12);
    let mut push_unique = |name: &'static str| {
        if !candidates.contains(&name) {
            candidates.push(name);
        }
    };

    push_unique(icon.name());
    for &alt in icon.alt_names() {
        push_unique(alt);
    }

    // Extra CSS <-> X11 cursor name aliases covering themes that ship only legacy X11 names
    // or only CSS names (e.g., DMZ-White, Yaru, Adwaita).
    let extra: &[&'static str] = match icon {
        CursorIcon::Default => &["default", "left_ptr", "arrow", "top_left_arrow"],
        CursorIcon::EwResize | CursorIcon::ColResize => &[
            "ew-resize",
            "col-resize",
            "sb_h_double_arrow",
            "h_double_arrow",
            "size_hor",
            "split_h",
        ],
        CursorIcon::NsResize | CursorIcon::RowResize => &[
            "ns-resize",
            "row-resize",
            "sb_v_double_arrow",
            "v_double_arrow",
            "size_ver",
            "split_v",
        ],
        CursorIcon::NwseResize => &[
            "nwse-resize",
            "bd_double_arrow",
            "size_fdiag",
            "nw-resize",
            "se-resize",
        ],
        CursorIcon::NeswResize => &[
            "nesw-resize",
            "fd_double_arrow",
            "size_bdiag",
            "ne-resize",
            "sw-resize",
        ],
        CursorIcon::Pointer => &["pointer", "hand2", "hand", "pointing_hand"],
        CursorIcon::Text => &["text", "xterm", "ibeam"],
        CursorIcon::Grab => &["grab", "openhand", "hand1"],
        CursorIcon::Grabbing => &["grabbing", "closedhand", "dnd-none"],
        CursorIcon::Move | CursorIcon::AllScroll => {
            &["move", "fleur", "all-scroll", "all-resize", "size_all"]
        }
        CursorIcon::NotAllowed | CursorIcon::NoDrop => {
            &["not-allowed", "no-drop", "crossed_circle", "forbidden"]
        }
        _ => &[],
    };
    for &alias in extra {
        push_unique(alias);
    }

    if icon != CursorIcon::Default {
        push_unique("default");
        push_unique("left_ptr");
        push_unique("arrow");
    }

    candidates
}

/// Collect XDG and XCursor icon theme search paths, always keeping standard system directories
/// as fallbacks even when `XDG_DATA_DIRS` or `XCURSOR_PATH` omits them in a minimal TTY session.
fn collect_search_paths() -> Vec<PathBuf> {
    let home = env::var("HOME").ok().filter(|s| !s.is_empty());
    let home_dir = home.as_deref().map(Path::new);
    let mut paths = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !paths.contains(&p) {
            paths.push(p);
        }
    };

    if let Ok(xcursor_path) = env::var("XCURSOR_PATH")
        && !xcursor_path.is_empty()
    {
        for entry in xcursor_path.split(':').filter(|s| !s.is_empty()) {
            if let Some(expanded) = expand_tilde(PathBuf::from(entry), home_dir) {
                push_unique(expanded);
            }
        }
    } else {
        if let Ok(xdg_data_home) = env::var("XDG_DATA_HOME")
            && !xdg_data_home.is_empty()
        {
            if let Some(mut p) = expand_tilde(PathBuf::from(xdg_data_home), home_dir) {
                p.push("icons");
                push_unique(p);
            }
        } else if let Some(home) = home_dir {
            push_unique(home.join(".local/share/icons"));
        }

        if let Some(home) = home_dir {
            push_unique(home.join(".icons"));
        }

        if let Ok(xdg_data_dirs) = env::var("XDG_DATA_DIRS")
            && !xdg_data_dirs.is_empty()
        {
            for entry in xdg_data_dirs.split(':').filter(|s| !s.is_empty()) {
                if let Some(mut p) = expand_tilde(PathBuf::from(entry), home_dir) {
                    p.push("icons");
                    push_unique(p);
                }
            }
        }
    }

    // Always append standard system fallback paths so TTY sessions with sparse or custom
    // `XDG_DATA_DIRS` never lose `/usr/share/icons`.
    push_unique(PathBuf::from("/usr/local/share/icons"));
    push_unique(PathBuf::from("/usr/share/icons"));
    push_unique(PathBuf::from("/usr/share/pixmaps"));
    if let Some(home) = home_dir {
        push_unique(home.join(".cursors"));
    }
    push_unique(PathBuf::from("/usr/share/cursors/xorg-x11"));

    paths
}

fn expand_tilde(path: PathBuf, home_dir: Option<&Path>) -> Option<PathBuf> {
    let mut components = path.iter();
    if components.next().is_some_and(|c| c == "~") {
        let home = home_dir?;
        let mut expanded = home.to_path_buf();
        for comp in components {
            expanded.push(comp);
        }
        return Some(expanded);
    }
    Some(path)
}

/// Parse all `Inherits=` theme names from an `index.theme` file (supporting comma and semicolon
/// separators within `[Icon Theme]`, preserving theme names containing spaces).
fn parse_index_theme_inherits(content: &str) -> Vec<String> {
    let mut in_icon_theme_section = true;
    let mut inherits = Vec::new();

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_icon_theme_section = line == "[Icon Theme]";
            continue;
        }
        if !in_icon_theme_section {
            continue;
        }
        if let Some(rest) = line.strip_prefix("Inherits") {
            let trimmed = rest.trim_start();
            if let Some(values) = trimmed.strip_prefix('=') {
                for entry in values.split([',', ';']) {
                    let name = entry.trim();
                    if !name.is_empty() && !inherits.iter().any(|e| e == name) {
                        inherits.push(name.to_string());
                    }
                }
            }
        }
    }

    inherits
}

fn collect_theme_cursor_dirs(
    theme_name: &str,
    search_paths: &[PathBuf],
    visited: &mut HashSet<String>,
    out_dirs: &mut Vec<PathBuf>,
) {
    if !visited.insert(theme_name.to_string()) {
        return;
    }

    let mut inherited_themes: Vec<String> = Vec::new();

    for dir in search_paths {
        let theme_dir = dir.join(theme_name);
        if !theme_dir.is_dir() {
            continue;
        }
        let cursors_dir = theme_dir.join("cursors");
        if cursors_dir.is_dir() && !out_dirs.contains(&cursors_dir) {
            out_dirs.push(cursors_dir);
        }

        let index_path = theme_dir.join("index.theme");
        if let Ok(content) = fs::read_to_string(&index_path) {
            for parent in parse_index_theme_inherits(&content) {
                if !inherited_themes.iter().any(|existing| existing == &parent) {
                    inherited_themes.push(parent);
                }
            }
        }
    }

    if inherited_themes.is_empty() && theme_name != "default" {
        inherited_themes.push("default".to_string());
    }

    for parent in inherited_themes {
        collect_theme_cursor_dirs(&parent, search_paths, visited, out_dirs);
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
        from_xcursor_theme: true,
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
        from_xcursor_theme: false,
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

/// Push front-most (`Kind::Cursor`) render elements for `monitor_id` directly into `out`.
///
/// Pushes nothing when the pointer is outside `monitor_id` or when `state.cursor_status` is
/// [`CursorImageStatus::Hidden`].
pub fn push_cursor_elements<R>(
    renderer: &mut R,
    state: &LeafState,
    monitor_id: MonitorId,
    cursor_cache: &mut CursorThemeCache,
    out: &mut Vec<LeafRenderElement<R>>,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    let Some(monitor) = state.core.monitors.get(monitor_id) else {
        return;
    };
    let Some(output) = state.outputs.get(&monitor_id) else {
        return;
    };

    if state.cursor_auto_hidden {
        return;
    }

    let pointer_loc = state.pointer.location;
    if !pointer_in_monitor(monitor.geometry, pointer_loc) {
        return;
    }

    let scale = sanitize_scale(output.current_scale().fractional_scale());
    let output_origin = (monitor.geometry.x, monitor.geometry.y);

    match &state.cursor_status {
        CursorImageStatus::Hidden => {}
        CursorImageStatus::Named(icon) => push_named_cursor(
            renderer,
            cursor_cache,
            *icon,
            pointer_loc,
            output_origin,
            scale,
            out,
        ),
        CursorImageStatus::Surface(surface) => {
            if !surface.alive() || !state.is_cursor_surface_allowed(surface) {
                push_named_cursor(
                    renderer,
                    cursor_cache,
                    CursorIcon::Default,
                    pointer_loc,
                    output_origin,
                    scale,
                    out,
                );
                return;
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
            for elem in elements {
                out.push(LeafRenderElement::Surface(elem));
            }
        }
    }
}

/// Resolve the visible global logical content rect of `window_id` on its currently viewed
/// host monitor, or `None` when the window is unmapped, on an unviewed workspace, or hidden
/// behind monocle/fullscreen.
#[must_use]
pub fn visible_window_content_rect(state: &LeafState, window_id: WindowId) -> Option<Rect> {
    let mid = state.core.monitor_for_window(window_id)?;
    let layout = state.cached_layout(mid)?;

    if let Some((fs_wid, fs_rect)) = layout.fullscreen {
        if window_id == fs_wid {
            return Some(fs_rect);
        }
        return layout
            .floating
            .iter()
            .find(|f| f.window_id == window_id && f.above_fullscreen)
            .map(|f| f.content_rect);
    }
    if let Some(monocle) = layout.monocle_window {
        if window_id == monocle.window_id {
            return Some(monocle.content_rect);
        }
        return layout
            .floating
            .iter()
            .find(|f| f.window_id == window_id)
            .map(|f| f.content_rect);
    }
    if let Some(fl) = layout.floating.iter().find(|f| f.window_id == window_id) {
        return Some(fl.content_rect);
    }
    layout
        .leaves
        .iter()
        .find(|leaf| leaf.content == LeafContent::Window(window_id))
        .map(|leaf| leaf.content_rect)
}

/// Push front-most (`Kind::Cursor`) render elements for a single captured toplevel `window_id`
/// in toplevel-local physical coordinates (origin `(0, 0)` at the window's visible content origin,
/// cropped to `phys_size`).
///
/// Pushes nothing when the session is locked, when `window_id` is not visible on any viewed
/// monitor, when `state.pointer.location` lies outside the window's visible content rect, or
/// when `state.effective_cursor_status()` is [`CursorImageStatus::Hidden`].
pub fn push_toplevel_cursor_elements<R>(
    renderer: &mut R,
    state: &LeafState,
    window_id: WindowId,
    scale: f64,
    phys_size: Size<i32, Physical>,
    cursor_cache: &mut CursorThemeCache,
    out: &mut Vec<LeafRenderElement<R>>,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    if state.is_session_locked() || phys_size.w <= 0 || phys_size.h <= 0 {
        return;
    }

    let Some(content_rect) = visible_window_content_rect(state, window_id) else {
        return;
    };

    let pointer_loc = state.pointer.location;
    if !pointer_in_monitor(content_rect, pointer_loc) {
        return;
    }

    let scale = sanitize_scale(scale);
    let content_origin = (content_rect.x, content_rect.y);
    let clip_rect = Rectangle::from_size(phys_size);

    match state.effective_cursor_status() {
        CursorImageStatus::Hidden => {}
        CursorImageStatus::Named(icon) => push_named_cursor(
            renderer,
            cursor_cache,
            icon,
            pointer_loc,
            content_origin,
            scale,
            out,
        ),
        CursorImageStatus::Surface(surface) => {
            if !surface.alive() || !state.is_cursor_surface_allowed(&surface) {
                push_named_cursor(
                    renderer,
                    cursor_cache,
                    CursorIcon::Default,
                    pointer_loc,
                    content_origin,
                    scale,
                    out,
                );
                return;
            }
            let hotspot = surface_cursor_hotspot(&surface);
            let rel_x = pointer_loc.x - f64::from(content_origin.0) - f64::from(hotspot.x);
            let rel_y = pointer_loc.y - f64::from(content_origin.1) - f64::from(hotspot.y);
            let phys_loc = Point::<i32, Physical>::from((
                (rel_x * scale).round() as i32,
                (rel_y * scale).round() as i32,
            ));

            let elements: Vec<WaylandSurfaceRenderElement<R>> = render_elements_from_surface_tree(
                renderer,
                &surface,
                phys_loc,
                Scale::from(scale),
                1.0,
                Kind::Cursor,
            );
            for elem in elements {
                if let Some(cropped) =
                    CropRenderElement::from_element(elem, Scale::from(scale), clip_rect)
                {
                    out.push(LeafRenderElement::CroppedSurface(cropped));
                }
            }
        }
    }
}

/// Push active drag-and-drop icon surface elements anchored at `state.pointer.location`
/// (honoring accumulated `wl_surface.offset` deltas and output scale).
///
/// Strictly suppressed while `state.is_session_locked()`, when the pointer is outside
/// `monitor_id`, or when no alive `dnd_icon` is active.
pub fn push_dnd_icon_elements<R>(
    renderer: &mut R,
    state: &LeafState,
    monitor_id: MonitorId,
    out: &mut Vec<LeafRenderElement<R>>,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    if state.is_session_locked() {
        return;
    }
    let Some(ref dnd_icon) = state.dnd_icon else {
        return;
    };
    if !dnd_icon.surface.alive() {
        return;
    }
    let Some(monitor) = state.core.monitors.get(monitor_id) else {
        return;
    };
    let Some(output) = state.outputs.get(&monitor_id) else {
        return;
    };

    let pointer_loc = state.pointer.location;
    if !pointer_in_monitor(monitor.geometry, pointer_loc) {
        return;
    }

    let scale = sanitize_scale(output.current_scale().fractional_scale());
    let output_origin = (monitor.geometry.x, monitor.geometry.y);
    let rel_x = pointer_loc.x - f64::from(output_origin.0) + f64::from(dnd_icon.offset.x);
    let rel_y = pointer_loc.y - f64::from(output_origin.1) + f64::from(dnd_icon.offset.y);
    let phys_loc = Point::<i32, Physical>::from((
        (rel_x * scale).round() as i32,
        (rel_y * scale).round() as i32,
    ));

    let elements: Vec<WaylandSurfaceRenderElement<R>> = render_elements_from_surface_tree(
        renderer,
        &dnd_icon.surface,
        phys_loc,
        Scale::from(scale),
        1.0,
        Kind::Unspecified,
    );
    for elem in elements {
        out.push(LeafRenderElement::Surface(elem));
    }
}

fn push_named_cursor<R>(
    renderer: &mut R,
    cursor_cache: &mut CursorThemeCache,
    icon: CursorIcon,
    pointer_loc: Point<f64, Logical>,
    output_origin: (i32, i32),
    scale: f64,
    out: &mut Vec<LeafRenderElement<R>>,
) where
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
        Ok(elem) => out.push(LeafRenderElement::Memory(elem)),
        Err(err) => {
            warn!("failed to create cursor MemoryRenderBufferRenderElement: {err}");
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

    /// Construct a minimal valid XCursor binary containing a single `dim x dim` ARGB8888 image.
    fn make_synthetic_xcursor(dim: u32, xhot: u32, yhot: u32) -> Vec<u8> {
        let mut buf = Vec::new();
        // Header: magic "Xcur", header_size=16, version=0x10000, ntoc=1
        buf.extend_from_slice(b"Xcur");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&0x0001_0000u32.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        // TOC entry: type=0xfffd0002 (IMAGE), subtype=dim, pos=28 (16 + 12)
        buf.extend_from_slice(&0xfffd_0002u32.to_le_bytes());
        buf.extend_from_slice(&dim.to_le_bytes());
        buf.extend_from_slice(&28u32.to_le_bytes());
        // Image header: header_size=36, type=0xfffd0002, subtype=dim, version=1
        buf.extend_from_slice(&36u32.to_le_bytes());
        buf.extend_from_slice(&0xfffd_0002u32.to_le_bytes());
        buf.extend_from_slice(&dim.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        // width, height, xhot, yhot, delay
        buf.extend_from_slice(&dim.to_le_bytes());
        buf.extend_from_slice(&dim.to_le_bytes());
        buf.extend_from_slice(&xhot.to_le_bytes());
        buf.extend_from_slice(&yhot.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        // Pixel data (opaque white ARGB8888)
        buf.resize(buf.len() + (dim as usize) * (dim as usize) * 4, 0xFF);
        buf
    }

    #[test]
    fn parse_index_theme_inherits_handles_multiple_entries_and_sections() {
        let content = "\
[Icon Theme]
Name=MyTheme
Inherits = missing-first, Breeze Snow; Adwaita
[Other Section]
Inherits=ShouldBeIgnored
";
        assert_eq!(
            parse_index_theme_inherits(content),
            vec!["missing-first", "Breeze Snow", "Adwaita"]
        );
    }

    #[test]
    fn theme_inheritance_and_css_x11_alias_resolution() {
        use std::process;
        use std::time::{SystemTime, UNIX_EPOCH};

        let unique = format!(
            "leaf-cursor-test-{}-{}",
            process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let root = env::temp_dir().join(unique);
        let child_dir = root.join("child-theme");
        let parent_dir = root.join("parent-theme");
        fs::create_dir_all(child_dir.join("cursors")).unwrap();
        fs::create_dir_all(parent_dir.join("cursors")).unwrap();

        // Child inherits from a non-existent theme first, then `parent-theme` (testing multi-entry
        // Inherits= parsing which `xcursor-0.3` drops after the first entry).
        fs::write(
            child_dir.join("index.theme"),
            "[Icon Theme]\nName=Child\nInherits=nonexistent-base,parent-theme\n",
        )
        .unwrap();
        // Parent cycles back to child to verify cycle protection.
        fs::write(
            parent_dir.join("index.theme"),
            "[Icon Theme]\nName=Parent\nInherits=child-theme\n",
        )
        .unwrap();

        let xcur_24 = make_synthetic_xcursor(24, 2, 3);
        // Only legacy X11 names exist in `parent-theme`.
        fs::write(parent_dir.join("cursors").join("left_ptr"), &xcur_24).unwrap();
        fs::write(
            parent_dir.join("cursors").join("sb_h_double_arrow"),
            &xcur_24,
        )
        .unwrap();
        fs::write(
            parent_dir.join("cursors").join("sb_v_double_arrow"),
            &xcur_24,
        )
        .unwrap();

        let cfg = CursorConfig {
            theme: Some("child-theme".to_string()),
            size: Some(24),
            ..CursorConfig::default()
        };
        let mut cache = CursorThemeCache::from_config_with_search_paths(&cfg, vec![root.clone()]);
        assert_eq!(cache.theme_name(), Some("child-theme"));

        let def = cache.get_or_load(CursorIcon::Default, 1.0);
        assert!(def.from_xcursor_theme);
        assert_eq!(def.src_size, Size::from((24, 24)));

        let ew = cache.get_or_load(CursorIcon::EwResize, 1.0);
        assert!(ew.from_xcursor_theme);
        assert_eq!(ew.src_size, Size::from((24, 24)));

        let ns = cache.get_or_load(CursorIcon::NsResize, 1.0);
        assert!(ns.from_xcursor_theme);
        assert_eq!(ns.src_size, Size::from((24, 24)));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn system_xcursor_theme_loads_non_fallback_when_installed() {
        let adwaita_default = Path::new("/usr/share/icons/Adwaita/cursors/default");
        if !adwaita_default.is_file() {
            return;
        }
        let cfg = CursorConfig {
            theme: Some("Adwaita".to_string()),
            size: Some(24),
            ..CursorConfig::default()
        };
        let mut cache = CursorThemeCache::from_config(&cfg);
        assert_eq!(cache.theme_name(), Some("Adwaita"));

        for icon in [
            CursorIcon::Default,
            CursorIcon::EwResize,
            CursorIcon::NsResize,
        ] {
            let img = cache.get_or_load(icon, 1.0);
            assert!(
                img.from_xcursor_theme,
                "expected {icon:?} to load from system Adwaita theme rather than fallback bitmap"
            );
        }
    }
}
