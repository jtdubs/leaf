//! `GlesRenderer` render element assembly, borders, CSD alignment, clipping,
//! drop-preview/split overlays, and unclipped `xdg_popup` passes.

pub mod cursor;
mod frame_callbacks;
pub mod geometry;
mod solid_cache;

use std::collections::HashMap;

use leaf_config::{Color, GeneralConfig, ThemeConfig};
use leaf_core::{
    Direction, FocusTarget, LeafContent, MonitorId, Node, Rect, TiledTarget, WindowId, WorkspaceId,
    WorkspaceLayout,
};
use smithay::backend::allocator::dmabuf::{AsDmabuf, Dmabuf};
use smithay::backend::allocator::gbm::GbmAllocator;
use smithay::backend::allocator::{Allocator, Fourcc, Modifier};
use smithay::backend::drm::{DrmDeviceFd, DrmNode};
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement;
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::surface::{
    WaylandSurfaceRenderElement, render_elements_from_surface_tree,
};
use smithay::backend::renderer::element::texture::TextureRenderElement;
use smithay::backend::renderer::element::utils::CropRenderElement;
use smithay::backend::renderer::element::{Id, Kind};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::multigpu::gbm::GbmGlesBackend;
use smithay::backend::renderer::multigpu::{MultiRenderer, MultiTexture};
use smithay::backend::renderer::utils::{CommitCounter, DamageBag};
use smithay::backend::renderer::{
    Bind, Color32F, ImportAll, ImportDma, ImportMem, Offscreen, Renderer,
};
use smithay::desktop::{self, PopupManager};
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Size, Transform};
use smithay::wayland::compositor;
use smithay::wayland::shell::wlr_layer::Layer as WlrLayer;
use smithay::wayland::shell::xdg::SurfaceCachedState;
use tracing::warn;

use crate::handlers::input_method;
use crate::render::cursor::CursorThemeCache;
use crate::render::geometry::{
    PhysicalWindowFrame, rects_intersect, round_rect_edges_in_output, sanitize_scale,
    surface_render_location,
};
use crate::state::{LeafState, ManagedWindow};

pub use self::frame_callbacks::{
    commit_timer_timeout, has_occluded_or_unviewed_windows, next_commit_timer_deadline,
    send_fallback_frame_callbacks, send_output_dmabuf_feedback, send_output_frame_callbacks,
    signal_expired_commit_timers, signal_fallback_commit_barriers, signal_output_commit_barriers,
    take_output_presentation_feedback,
};
pub use self::solid_cache::{BorderEdge, OverlayKind, SolidElementCache, SolidElementKey};

use self::solid_cache::BORDER_EDGES;

smithay::backend::renderer::element::render_elements! {
    /// Unified render element enum for `leaf` compositor outputs.
    pub LeafRenderElement<R> where R: ImportAll + ImportMem;
    Surface = WaylandSurfaceRenderElement<R>,
    CroppedSurface = CropRenderElement<WaylandSurfaceRenderElement<R>>,
    Solid = SolidColorRenderElement,
    Memory = MemoryRenderBufferRenderElement<R>,
    Texture = TextureRenderElement<R::TextureId>,
}

/// Convert a straight-alpha [`Color`] (`#RRGGBBAA`) to Smithay's premultiplied [`Color32F`].
///
/// `GlesRenderer` blends with `(GL_ONE, GL_ONE_MINUS_SRC_ALPHA)`, so RGB channels must be
/// premultiplied by alpha.
#[must_use]
pub fn color_to_premultiplied_f32(color: Color) -> Color32F {
    let [r, g, b, a] = color.to_f32_rgba();
    Color32F::new(r * a, g * a, b * a, a)
}

/// Convert `general.background` into an opaque clear color for `OutputDamageTracker`.
#[must_use]
pub fn background_clear_color(general: &GeneralConfig) -> Color32F {
    let [r, g, b, _] = general.background.to_f32_rgba();
    Color32F::new(r, g, b, 1.0)
}

/// Compute the output clear color for `OutputDamageTracker` / `DrmCompositor`.
///
/// Uses solid opaque black when `fullscreen_black` is `true` so fullscreen direct scanout
/// is never blocked by a non-black desktop background color.
#[must_use]
pub fn output_clear_color(general: &GeneralConfig, fullscreen_black: bool) -> Color32F {
    if fullscreen_black {
        Color32F::new(0.0, 0.0, 0.0, 1.0)
    } else {
        background_clear_color(general)
    }
}

/// Translucent highlight color used for the selected internal `NodeKind::Split`,
/// `TiledSlice`, marquee preview, and focused `Receptacle` bounding box.
#[must_use]
pub fn selected_split_overlay_color(theme: &ThemeConfig, active_mode: &str) -> Color32F {
    let accent = mode_accent_color(theme, active_mode);
    color_to_premultiplied_f32(Color::from_rgba(accent.r, accent.g, accent.b, 0x66))
}

/// Read the client-committed `xdg_surface.window_geometry.loc` (defaulting to `(0, 0)`).
#[must_use]
pub fn window_geometry_loc(surface: &WlSurface) -> Point<i32, Logical> {
    compositor::with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceCachedState>()
            .current()
            .geometry
            .map_or(Point::from((0, 0)), |g| g.loc)
    })
}

/// Assemble all render elements for `monitor_id` in **front-to-back** order, prepending
/// cursor elements (`Kind::Cursor`, topmost at index 0) when the pointer is on `monitor_id`.
pub fn assemble_output_elements_with_cursor<R>(
    renderer: &mut R,
    state: &mut LeafState,
    monitor_id: MonitorId,
    layout: Option<&WorkspaceLayout>,
    cursor_cache: &mut CursorThemeCache,
) -> Vec<LeafRenderElement<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    let mut elements = Vec::with_capacity(32);
    cursor::push_cursor_elements(renderer, state, monitor_id, cursor_cache, &mut elements);
    push_output_elements(renderer, state, monitor_id, layout, &mut elements);
    elements
}

/// Assemble all render elements for `monitor_id` in **front-to-back** order
/// (index 0 is topmost, as required by Smithay's `OutputDamageTracker::render_output`).
pub fn assemble_output_elements<R>(
    renderer: &mut R,
    state: &mut LeafState,
    monitor_id: MonitorId,
    layout: Option<&WorkspaceLayout>,
) -> Vec<LeafRenderElement<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    let mut elements = Vec::with_capacity(32);
    push_output_elements(renderer, state, monitor_id, layout, &mut elements);
    elements
}

/// Assemble render elements for a single mapped toplevel window (its root surface tree and
/// subsurfaces) positioned at `(0, 0)` in its own window-geometry coordinate space and cropped
/// to `phys_size`, prepending cursor elements (`Kind::Cursor`, topmost at index 0) when the
/// pointer lies over the window's visible content rect on its host monitor.
pub fn assemble_toplevel_elements_with_cursor<R>(
    renderer: &mut R,
    state: &LeafState,
    window_id: WindowId,
    scale: f64,
    phys_size: Size<i32, Physical>,
    cursor_cache: &mut CursorThemeCache,
) -> Vec<LeafRenderElement<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    let mut elements = Vec::with_capacity(8);
    cursor::push_toplevel_cursor_elements(
        renderer,
        state,
        window_id,
        scale,
        phys_size,
        cursor_cache,
        &mut elements,
    );
    push_toplevel_surface_elements(renderer, state, window_id, scale, phys_size, &mut elements);
    elements
}

/// Assemble render elements for a single mapped toplevel window (its root surface tree and
/// subsurfaces) positioned at `(0, 0)` in its own window-geometry coordinate space and cropped
/// to `phys_size`.
pub fn assemble_toplevel_elements<R>(
    renderer: &mut R,
    state: &LeafState,
    window_id: WindowId,
    scale: f64,
    phys_size: Size<i32, Physical>,
) -> Vec<LeafRenderElement<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    let mut elements = Vec::with_capacity(8);
    push_toplevel_surface_elements(renderer, state, window_id, scale, phys_size, &mut elements);
    elements
}

fn push_toplevel_surface_elements<R>(
    renderer: &mut R,
    state: &LeafState,
    window_id: WindowId,
    scale: f64,
    phys_size: Size<i32, Physical>,
    out: &mut Vec<LeafRenderElement<R>>,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    let Some(window) = state.mapped_windows.get(&window_id) else {
        return;
    };
    let Some(surface) = window.wl_surface() else {
        return;
    };
    if phys_size.w <= 0 || phys_size.h <= 0 {
        return;
    }

    let geo_loc = if window.is_x11() {
        Point::from((0, 0))
    } else {
        window_geometry_loc(&surface)
    };
    let render_loc = surface_render_location(Point::from((0, 0)), geo_loc, scale);
    let clip_rect = Rectangle::from_size(phys_size);

    let surface_elements: Vec<WaylandSurfaceRenderElement<R>> = render_elements_from_surface_tree(
        renderer,
        &surface,
        render_loc,
        Scale::from(scale),
        1.0,
        Kind::Unspecified,
    );

    for elem in surface_elements {
        if let Some(cropped) = CropRenderElement::from_element(elem, Scale::from(scale), clip_rect)
        {
            out.push(LeafRenderElement::CroppedSurface(cropped));
        }
    }
}

/// Compute the centered, aspect-ratio-preserving destination rectangle inside `mirror_phys`
/// for scaling a source output of `source_phys` physical pixels (letterboxing or pillarboxing
/// symmetrically when aspect ratios differ).
#[must_use]
pub fn compute_mirror_dest_rect(
    source_phys: Size<i32, Physical>,
    mirror_phys: Size<i32, Physical>,
) -> Rectangle<i32, Physical> {
    let src_w = source_phys.w.max(1);
    let src_h = source_phys.h.max(1);
    let dst_max_w = mirror_phys.w.max(1);
    let dst_max_h = mirror_phys.h.max(1);

    let scale_x = f64::from(dst_max_w) / f64::from(src_w);
    let scale_y = f64::from(dst_max_h) / f64::from(src_h);
    let scale = scale_x.min(scale_y);

    let dst_w = (f64::from(src_w) * scale)
        .round()
        .clamp(1.0, f64::from(dst_max_w)) as i32;
    let dst_h = (f64::from(src_h) * scale)
        .round()
        .clamp(1.0, f64::from(dst_max_h)) as i32;
    let dst_x = (dst_max_w - dst_w) / 2;
    let dst_y = (dst_max_h - dst_h) / 2;

    Rectangle::new(Point::from((dst_x, dst_y)), Size::from((dst_w, dst_h)))
}

/// Persistent offscreen render target backing a mirrored output.
pub enum MirrorRenderTarget {
    /// Same-GPU persistent GL texture (avoids per-frame GBM BO allocation, dmabuf import,
    /// and CPU `sync.wait()`).
    GlesTexture(GlesTexture),
    /// Cross-GPU persistent primary-GPU `Dmabuf` (reallocated only when source geometry changes).
    Dmabuf(Dmabuf),
}

/// Per-mirror persistent offscreen render target and damage tracker cached on `DrmOutputSurface`.
///
/// Reallocated only when the mirrored source monitor, physical size, scale, or GPU route changes,
/// allowing incremental `age = 1` damage tracking across frames.
pub struct MirrorRenderCache {
    id: Id,
    source_monitor: MonitorId,
    source_phys: Size<i32, Physical>,
    source_scale_bits: u64,
    tracker: OutputDamageTracker,
    damage_bag: DamageBag<i32, Buffer>,
    target: MirrorRenderTarget,
    has_rendered: bool,
    last_render_had_damage: bool,
}

impl MirrorRenderCache {
    #[must_use]
    fn new(
        source_monitor: MonitorId,
        source_phys: Size<i32, Physical>,
        source_scale: f64,
        target: MirrorRenderTarget,
    ) -> Self {
        Self {
            id: Id::new(),
            source_monitor,
            source_phys,
            source_scale_bits: source_scale.to_bits(),
            tracker: OutputDamageTracker::new(
                source_phys,
                Scale::from(source_scale),
                Transform::Normal,
            ),
            damage_bag: DamageBag::default(),
            target,
            has_rendered: false,
            last_render_had_damage: false,
        }
    }

    /// Record the outcome of an offscreen `render_output` pass into `damage_bag`.
    ///
    /// Only advances the internal [`CommitCounter`] on the initial render or when the offscreen
    /// pass produced non-empty damage, so unchanged mirror frames report zero damage to the
    /// mirror output's `OutputDamageTracker`.
    fn record_render_result(&mut self, damage: Option<&Vec<Rectangle<i32, Physical>>>) {
        let was_unrendered = !self.has_rendered;
        let has_non_empty_damage = damage.is_some_and(|rects| !rects.is_empty());
        self.has_rendered = true;
        self.last_render_had_damage = has_non_empty_damage;

        if was_unrendered || has_non_empty_damage {
            let buf_size = Size::<i32, Buffer>::from((self.source_phys.w, self.source_phys.h));
            let full_buf = Rectangle::from_size(buf_size);
            let buf_damage: Vec<Rectangle<i32, Buffer>> = if was_unrendered {
                vec![full_buf]
            } else if let Some(rects) = damage {
                // `OutputDamageTracker` reports damage in top-left physical coordinates while
                // the FBO texture is sampled with `Transform::Flipped180`; pre-flip into buffer
                // space so `TextureRenderElement::damage_since` maps back to the exact physical
                // damaged regions.
                rects
                    .iter()
                    .map(|r| {
                        let r_buf = Rectangle::<i32, Buffer>::new(
                            Point::from((r.loc.x, r.loc.y)),
                            Size::from((r.size.w, r.size.h)),
                        );
                        Transform::Flipped180.transform_rect_in(r_buf, &buf_size)
                    })
                    .collect()
            } else {
                vec![full_buf]
            };
            self.damage_bag.add(buf_damage);
        }
    }

    /// Returns `true` if this cache matches the requested source monitor, size, scale, and target kind.
    #[must_use]
    pub fn matches(
        &self,
        source_monitor: MonitorId,
        source_phys: Size<i32, Physical>,
        source_scale: f64,
        want_gles_texture: bool,
    ) -> bool {
        self.source_monitor == source_monitor
            && self.source_phys == source_phys
            && self.source_scale_bits == source_scale.to_bits()
            && self.is_gles_texture() == want_gles_texture
    }

    /// Return the stable [`Id`] shared by all mirror [`TextureRenderElement`]s produced from
    /// this cache.
    #[must_use]
    pub fn element_id(&self) -> Id {
        self.id.clone()
    }

    /// Return the current [`CommitCounter`] of the mirror damage bag.
    #[must_use]
    pub fn commit_counter(&self) -> CommitCounter {
        self.damage_bag.current_commit()
    }

    /// Return the source [`MonitorId`] currently cached.
    #[must_use]
    pub const fn source_monitor(&self) -> MonitorId {
        self.source_monitor
    }

    /// Return the cached source physical size.
    #[must_use]
    pub const fn source_phys(&self) -> Size<i32, Physical> {
        self.source_phys
    }

    /// Return whether at least one frame has been rendered into the cached target (`age = 1` eligible).
    #[must_use]
    pub const fn has_rendered(&self) -> bool {
        self.has_rendered
    }

    /// Return whether the most recent offscreen render produced non-empty damage.
    #[must_use]
    pub const fn last_render_had_damage(&self) -> bool {
        self.last_render_had_damage
    }

    /// Return `true` if backed by a same-GPU [`GlesTexture`], `false` if backed by a cross-GPU [`Dmabuf`].
    #[must_use]
    pub const fn is_gles_texture(&self) -> bool {
        matches!(self.target, MirrorRenderTarget::GlesTexture(_))
    }

    /// Return the underlying OpenGL texture ID when backed by a [`GlesTexture`].
    #[must_use]
    pub fn gles_tex_id(&self) -> Option<u32> {
        match &self.target {
            MirrorRenderTarget::GlesTexture(tex) => Some(tex.tex_id()),
            MirrorRenderTarget::Dmabuf(_) => None,
        }
    }
}

/// Render `source_monitor_id`'s scene into a persistent offscreen `GlesTexture` (cached in
/// `cache` with an [`OutputDamageTracker`] for `age = 1` incremental damage) and return a single
/// aspect-ratio-preserving [`LeafRenderElement::Texture`] sized to fit `mirror_phys_size`
/// (with symmetric black letterbox/pillarbox bars provided by the mirror output's opaque black
/// clear color).
///
/// **Session-Lock Security**: When `state.is_session_locked()` is `true`, only the source
/// output's lock surface (or solid opaque black when absent / `LockedClientDied`) is rendered —
/// unlocked desktop frames are never exposed on mirrored outputs.
pub fn assemble_mirror_output_elements(
    renderer: &mut GlesRenderer,
    state: &mut LeafState,
    source_monitor_id: MonitorId,
    mirror_phys_size: Size<i32, Physical>,
    cursor_cache: &mut CursorThemeCache,
    cache: &mut Option<MirrorRenderCache>,
) -> Vec<LeafRenderElement<GlesRenderer>> {
    let Some(source_output) = state.outputs.get(&source_monitor_id).cloned() else {
        *cache = None;
        return Vec::new();
    };

    // Security invariant: when session-locked without a lock surface (including LockedClientDied),
    // drop any cached desktop framebuffer and return no elements so the mirror output clears to
    // 100% solid opaque black immediately.
    if state.is_session_locked() && state.lock_surface_for_output(&source_output).is_none() {
        *cache = None;
        return Vec::new();
    }

    let source_scale = sanitize_scale(source_output.current_scale().fractional_scale());
    let source_transform = source_output.current_transform();
    let source_phys: Size<i32, Physical> =
        source_output
            .current_mode()
            .map_or(Size::from((1, 1)), |mode| {
                let s = source_transform.transform_size(mode.size);
                Size::from((s.w.max(1), s.h.max(1)))
            });

    let layout = (!state.is_session_locked())
        .then(|| state.cached_layout(source_monitor_id))
        .flatten();
    let source_elements = assemble_output_elements_with_cursor(
        renderer,
        state,
        source_monitor_id,
        layout.as_deref(),
        cursor_cache,
    );
    let source_clear = if state.is_session_locked() {
        Color32F::new(0.0, 0.0, 0.0, 1.0)
    } else {
        let fullscreen_black = layout.as_deref().is_some_and(|l| l.fullscreen.is_some());
        output_clear_color(&state.config.general, fullscreen_black)
    };

    if !cache
        .as_ref()
        .is_some_and(|c| c.matches(source_monitor_id, source_phys, source_scale, true))
    {
        let buf_size: Size<i32, Buffer> = Size::from((source_phys.w, source_phys.h));
        let texture: GlesTexture = match renderer.create_buffer(Fourcc::Abgr8888, buf_size) {
            Ok(tex) => tex,
            Err(err) => {
                warn!("mirror offscreen texture allocation failed: {err}");
                *cache = None;
                return Vec::new();
            }
        };
        *cache = Some(MirrorRenderCache::new(
            source_monitor_id,
            source_phys,
            source_scale,
            MirrorRenderTarget::GlesTexture(texture),
        ));
    }

    let rendered = {
        let entry = cache
            .as_mut()
            .expect("mirror render cache must be initialized");
        let age = usize::from(entry.has_rendered);
        let (tex_clone, render_damage) = {
            let MirrorRenderTarget::GlesTexture(ref mut tex) = entry.target else {
                unreachable!("GlesRenderer mirror cache must hold GlesTexture");
            };
            let render_damage = match renderer.bind(tex) {
                Ok(mut fb) => match entry.tracker.render_output(
                    renderer,
                    &mut fb,
                    age,
                    &source_elements,
                    source_clear,
                ) {
                    Ok(res) => Some(res.damage.cloned()),
                    Err(err) => {
                        warn!("mirror offscreen render_output failed: {err}");
                        None
                    }
                },
                Err(err) => {
                    warn!("mirror offscreen texture bind failed: {err}");
                    None
                }
            };
            let tex_clone = render_damage.as_ref().map(|_| tex.clone());
            (tex_clone, render_damage)
        };
        match (tex_clone, render_damage) {
            (Some(texture), Some(damage)) => {
                entry.record_render_result(damage.as_ref());
                Some((texture, entry.id.clone(), entry.damage_bag.snapshot()))
            }
            _ => None,
        }
    };
    let Some((texture, elem_id, damage_snapshot)) = rendered else {
        *cache = None;
        return Vec::new();
    };

    let dest = compute_mirror_dest_rect(source_phys, mirror_phys_size);
    // `OutputDamageTracker` renders into the `GlesTexture` FBO in OpenGL bottom-up coordinates,
    // so `Transform::Flipped180` samples the mirrored texture upright.
    let elem = TextureRenderElement::from_texture_with_damage(
        elem_id,
        renderer.context_id(),
        Point::from((f64::from(dest.loc.x), f64::from(dest.loc.y))),
        texture,
        1,
        Transform::Flipped180,
        Some(1.0),
        None,
        Some(Size::from((dest.size.w, dest.size.h))),
        Some(vec![Rectangle::from_size(Size::from((
            dest.size.w,
            dest.size.h,
        )))]),
        damage_snapshot,
        Kind::Unspecified,
    );
    vec![LeafRenderElement::Texture(elem)]
}

/// Concrete [`MultiRenderer`] specialization used by the `udev` DRM/GBM backend.
pub type LeafMultiRenderer<'render, 'target> = MultiRenderer<
    'render,
    'target,
    GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
    GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
>;

/// Render `source_monitor_id`'s scene into a persistent per-mirror offscreen target cached in
/// `cache` and return a single aspect-ratio-preserving [`LeafRenderElement::Texture`] sized to
/// fit `mirror_phys_size`:
/// - **Same-GPU** (`renderer.target_as_ref().is_none()`): renders into a persistent `GlesTexture`
///   with `age = 1` incremental damage and wraps it via [`MultiTexture::from_native_texture`],
///   eliminating per-frame GBM BO allocation, `Dmabuf` export/import, and blocking CPU `sync.wait()`.
/// - **Cross-GPU** (`renderer.target_as_ref().is_some()`): renders into a persistent primary-GPU
///   `Dmabuf` (allocated via `primary_allocator` only when source size/scale changes) with
///   `age = 1` incremental damage, waits on the sync fence only when new damage was rendered, and
///   imports it into `renderer` via `ImportDma::import_dmabuf`.
///
/// **Session-Lock Security**: Matches [`assemble_mirror_output_elements`] — when
/// `state.is_session_locked()` is `true` and the source output has no lock surface, clears
/// `cache` and returns an empty element list so the mirror output clears to 100% solid opaque
/// black immediately.
#[allow(clippy::too_many_arguments)]
pub fn assemble_mirror_output_elements_multigpu<'a, 'b>(
    renderer: &mut LeafMultiRenderer<'a, 'b>,
    primary_allocator: Option<&mut GbmAllocator<DrmDeviceFd>>,
    primary_render_node: DrmNode,
    state: &mut LeafState,
    source_monitor_id: MonitorId,
    mirror_phys_size: Size<i32, Physical>,
    cursor_cache: &mut CursorThemeCache,
    cache: &mut Option<MirrorRenderCache>,
) -> Vec<LeafRenderElement<LeafMultiRenderer<'a, 'b>>> {
    let Some(source_output) = state.outputs.get(&source_monitor_id).cloned() else {
        *cache = None;
        return Vec::new();
    };

    // Security invariant: when session-locked without a lock surface (including LockedClientDied),
    // drop any cached desktop framebuffer and return no elements so the mirror output clears to
    // 100% solid opaque black immediately.
    if state.is_session_locked() && state.lock_surface_for_output(&source_output).is_none() {
        *cache = None;
        return Vec::new();
    }

    let source_scale = sanitize_scale(source_output.current_scale().fractional_scale());
    let source_transform = source_output.current_transform();
    let source_phys: Size<i32, Physical> =
        source_output
            .current_mode()
            .map_or(Size::from((1, 1)), |mode| {
                let s = source_transform.transform_size(mode.size);
                Size::from((s.w.max(1), s.h.max(1)))
            });

    let layout = (!state.is_session_locked())
        .then(|| state.cached_layout(source_monitor_id))
        .flatten();
    let source_clear = if state.is_session_locked() {
        Color32F::new(0.0, 0.0, 0.0, 1.0)
    } else {
        let fullscreen_black = layout.as_deref().is_some_and(|l| l.fullscreen.is_some());
        output_clear_color(&state.config.general, fullscreen_black)
    };

    let same_gpu = renderer.target_as_ref().is_none();

    if !cache
        .as_ref()
        .is_some_and(|c| c.matches(source_monitor_id, source_phys, source_scale, same_gpu))
    {
        let target = if same_gpu {
            let buf_size: Size<i32, Buffer> = Size::from((source_phys.w, source_phys.h));
            let primary_gles = renderer.as_mut();
            match primary_gles.create_buffer(Fourcc::Abgr8888, buf_size) {
                Ok(tex) => MirrorRenderTarget::GlesTexture(tex),
                Err(err) => {
                    warn!("same-GPU mirror offscreen texture allocation failed: {err}");
                    *cache = None;
                    return Vec::new();
                }
            }
        } else {
            let Some(allocator) = primary_allocator else {
                warn!("cross-GPU mirror rendering skipped: primary GPU GBM allocator unavailable");
                *cache = None;
                return Vec::new();
            };
            let render_modifiers: Vec<Modifier> = renderer
                .as_mut()
                .egl_context()
                .dmabuf_render_formats()
                .iter()
                .filter(|fmt| fmt.code == Fourcc::Abgr8888)
                .map(|fmt| fmt.modifier)
                .collect();
            let fallback_modifiers = [Modifier::Linear, Modifier::Invalid];
            let preferred_modifiers = if render_modifiers.is_empty() {
                fallback_modifiers.as_slice()
            } else {
                render_modifiers.as_slice()
            };

            let width = source_phys.w as u32;
            let height = source_phys.h as u32;
            let bo = match allocator.create_buffer(
                width,
                height,
                Fourcc::Abgr8888,
                preferred_modifiers,
            ) {
                Ok(bo) => bo,
                Err(first_err) => {
                    match allocator.create_buffer(
                        width,
                        height,
                        Fourcc::Abgr8888,
                        &fallback_modifiers,
                    ) {
                        Ok(bo) => bo,
                        Err(fallback_err) => {
                            warn!(
                                "cross-GPU mirror offscreen Dmabuf allocation failed ({first_err}; linear fallback: {fallback_err})"
                            );
                            *cache = None;
                            return Vec::new();
                        }
                    }
                }
            };

            let dmabuf = match bo.export() {
                Ok(dmabuf) => dmabuf,
                Err(err) => {
                    warn!("cross-GPU mirror offscreen Dmabuf export failed: {err}");
                    *cache = None;
                    return Vec::new();
                }
            };
            // Tag the exported Dmabuf with `primary_render_node` (`renderDN`) rather than `cardN`
            // so `MultiRenderer::import_dmabuf` matches the primary render node in `GpuManager`.
            dmabuf.set_node(primary_render_node);
            MirrorRenderTarget::Dmabuf(dmabuf)
        };

        *cache = Some(MirrorRenderCache::new(
            source_monitor_id,
            source_phys,
            source_scale,
            target,
        ));
    }

    let rendered = {
        let entry = cache
            .as_mut()
            .expect("mirror render cache must be initialized");
        let age = usize::from(entry.has_rendered);

        let (texture, render_damage) = match &mut entry.target {
            MirrorRenderTarget::GlesTexture(tex) => {
                let primary_gles = renderer.as_mut();
                let source_elements = assemble_output_elements_with_cursor(
                    primary_gles,
                    state,
                    source_monitor_id,
                    layout.as_deref(),
                    cursor_cache,
                );
                let render_damage = match primary_gles.bind(tex) {
                    Ok(mut fb) => match entry.tracker.render_output(
                        primary_gles,
                        &mut fb,
                        age,
                        &source_elements,
                        source_clear,
                    ) {
                        Ok(res) => Some(res.damage.cloned()),
                        Err(err) => {
                            warn!("same-GPU mirror offscreen render_output failed: {err}");
                            None
                        }
                    },
                    Err(err) => {
                        warn!("same-GPU mirror offscreen texture bind failed: {err}");
                        None
                    }
                };
                let wrapped = if render_damage.is_some() {
                    let ctx_id = primary_gles.context_id();
                    let wrapped = MultiTexture::from_native_texture::<
                        GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
                    >(&ctx_id, tex.clone());
                    if wrapped.is_none() {
                        warn!("failed to wrap persistent mirror GlesTexture into MultiTexture");
                    }
                    wrapped
                } else {
                    None
                };
                (wrapped, render_damage)
            }
            MirrorRenderTarget::Dmabuf(dmabuf) => {
                let render_damage = {
                    let primary_gles = renderer.as_mut();
                    let source_elements = assemble_output_elements_with_cursor(
                        primary_gles,
                        state,
                        source_monitor_id,
                        layout.as_deref(),
                        cursor_cache,
                    );
                    match primary_gles.bind(dmabuf) {
                        Ok(mut fb) => match entry.tracker.render_output(
                            primary_gles,
                            &mut fb,
                            age,
                            &source_elements,
                            source_clear,
                        ) {
                            Ok(res) => {
                                drop(fb);
                                let had_damage =
                                    res.damage.as_ref().is_some_and(|rects| !rects.is_empty());
                                if had_damage && let Err(err) = res.sync.wait() {
                                    warn!(
                                        "cross-GPU mirror offscreen Dmabuf sync wait interrupted: {err}"
                                    );
                                }
                                Some(res.damage.cloned())
                            }
                            Err(err) => {
                                warn!(
                                    "cross-GPU mirror offscreen Dmabuf render_output failed: {err}"
                                );
                                None
                            }
                        },
                        Err(err) => {
                            warn!("cross-GPU mirror offscreen Dmabuf bind failed: {err}");
                            None
                        }
                    }
                };
                let imported = if render_damage.is_some() {
                    match renderer.import_dmabuf(dmabuf, None) {
                        Ok(tex) => Some(tex),
                        Err(err) => {
                            warn!(
                                "cross-GPU mirror offscreen Dmabuf import into MultiRenderer failed: {err}"
                            );
                            None
                        }
                    }
                } else {
                    None
                };
                (imported, render_damage)
            }
        };

        match (texture, render_damage) {
            (Some(texture), Some(damage)) => {
                entry.record_render_result(damage.as_ref());
                Some((texture, entry.id.clone(), entry.damage_bag.snapshot()))
            }
            _ => None,
        }
    };
    let Some((texture, elem_id, damage_snapshot)) = rendered else {
        *cache = None;
        return Vec::new();
    };

    let dest = compute_mirror_dest_rect(source_phys, mirror_phys_size);
    // `OutputDamageTracker` renders into the bound FBO in OpenGL bottom-up coordinates,
    // so `Transform::Flipped180` samples the mirrored texture upright.
    let elem = TextureRenderElement::from_texture_with_damage(
        elem_id,
        renderer.context_id(),
        Point::from((f64::from(dest.loc.x), f64::from(dest.loc.y))),
        texture,
        1,
        Transform::Flipped180,
        Some(1.0),
        None,
        Some(Size::from((dest.size.w, dest.size.h))),
        Some(vec![Rectangle::from_size(Size::from((
            dest.size.w,
            dest.size.h,
        )))]),
        damage_snapshot,
        Kind::Unspecified,
    );
    vec![LeafRenderElement::Texture(elem)]
}

fn push_output_elements<R>(
    renderer: &mut R,
    state: &mut LeafState,
    monitor_id: MonitorId,
    layout: Option<&WorkspaceLayout>,
    elements: &mut Vec<LeafRenderElement<R>>,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    let Some(output) = state.outputs.get(&monitor_id).cloned() else {
        return;
    };

    let scale = sanitize_scale(output.current_scale().fractional_scale());
    let phys_size: Size<i32, Physical> = output.current_mode().map_or(Size::from((1, 1)), |mode| {
        output.current_transform().transform_size(mode.size)
    });
    let output_phys_bounds = Rectangle::from_size(phys_size);

    // Security invariant: while session-locked (including `LockedClientDied`), bypass all
    // workspace, floating, fullscreen, and layer-shell rendering completely.
    if state.is_session_locked() {
        if let Some(lock_surface) = state.lock_surface_for_output(&output) {
            let surface_elements: Vec<WaylandSurfaceRenderElement<R>> =
                render_elements_from_surface_tree(
                    renderer,
                    lock_surface.wl_surface(),
                    Point::from((0, 0)),
                    Scale::from(scale),
                    1.0,
                    Kind::Unspecified,
                );
            for elem in surface_elements {
                elements.push(LeafRenderElement::Surface(elem));
            }
        }
        // Always back the output with solid opaque black so desktop surfaces or non-black
        // clear colors can never leak through translucent or missing lock surfaces.
        elements.push(LeafRenderElement::Solid(state.solid_elements.element(
            SolidElementKey::Overlay(monitor_id, OverlayKind::SessionLock),
            output_phys_bounds,
            Color32F::new(0.0, 0.0, 0.0, 1.0),
        )));
        return;
    }

    // Active drag-and-drop icon renders above all desktop surfaces/layers and below the cursor,
    // strictly suppressed while session-locked (early return above).
    cursor::push_dnd_icon_elements(renderer, state, monitor_id, elements);

    let Some(monitor) = state.core.monitors.get(monitor_id) else {
        return;
    };
    let Some(layout) = layout else {
        return;
    };

    let monitor_geometry = monitor.geometry;
    let output_origin = (monitor_geometry.x, monitor_geometry.y);
    let monitor_workarea = monitor.workarea;
    let ws_id = monitor.active_workspace;
    let is_focused_monitor = state.core.focused_monitor == Some(monitor_id);
    let ws_focused_window =
        if state.core.ring_focused && state.core.ring_monitor == Some(monitor_id) {
            state.core.active_ring_window()
        } else if let Some(hud_wid) = state.core.hud_focused
            && state.core.hud_visible
            && state.core.effective_hud_monitor(hud_wid) == Some(monitor_id)
        {
            Some(hud_wid)
        } else {
            state.core.derived_focused_window_in_workspace(ws_id)
        };
    let ws_focused_target = state
        .core
        .workspaces
        .get(ws_id)
        .and_then(|ws| ws.focused_target);

    // IME candidate popups render in the top overlay pass (above windows, `xdg_popup`s, and
    // layer surfaces; below cursor & DnD icon), constrained to monitor bounds and strictly
    // suppressed while session-locked (early return above).
    push_ime_popup_elements(renderer, state, monitor_id, output_origin, scale, elements);

    // Case A: Fullscreen window active on this workspace.
    if let Some((fs_wid, fs_rect)) = layout.fullscreen {
        // 1. `Overlay` layer surfaces and their popups (above fullscreen & transients).
        let has_popups = state.has_active_popups();
        push_layer_elements(
            renderer,
            &output,
            WlrLayer::Overlay,
            scale,
            has_popups,
            elements,
        );

        // 1.5 X11 override-redirect popups/menus above fullscreen & floating windows.
        push_override_redirect_elements(renderer, state, monitor_geometry, scale, elements);

        // 2. Unclipped popups for `above_fullscreen` transient dialogs (topmost first).
        if has_popups {
            for fl in layout.floating.iter().rev().filter(|f| f.above_fullscreen) {
                let frame = PhysicalWindowFrame::from_logical(
                    fl.frame_rect,
                    output_origin,
                    output_phys_bounds,
                    fl.border_width,
                    scale,
                    false,
                );
                push_window_popups(
                    renderer,
                    state,
                    fl.window_id,
                    frame.content_phys.loc,
                    scale,
                    elements,
                );
            }
        }

        // 3. `above_fullscreen` transient dialogs (topmost first).
        for fl in layout.floating.iter().rev().filter(|f| f.above_fullscreen) {
            let frame = PhysicalWindowFrame::from_logical(
                fl.frame_rect,
                output_origin,
                output_phys_bounds,
                fl.border_width,
                scale,
                false,
            );
            let is_urgent = state
                .core
                .windows
                .get(fl.window_id)
                .is_some_and(|w| w.urgent);
            let is_hud = state.core.is_hud_window(fl.window_id);
            let border_color = window_border_color(
                &state.config.theme,
                fl.window_id,
                is_urgent,
                is_hud,
                ws_focused_window,
                is_focused_monitor,
                state.keybinds.current_mode(),
            );
            push_window_elements(
                renderer,
                &state.mapped_windows,
                &mut state.solid_elements,
                fl.window_id,
                &frame,
                output_phys_bounds,
                border_color,
                scale,
                elements,
            );
        }

        // 4. Unclipped popups for the fullscreen window.
        let fs_frame = PhysicalWindowFrame::from_logical(
            fs_rect,
            output_origin,
            output_phys_bounds,
            0,
            scale,
            true,
        );
        push_window_popups(
            renderer,
            state,
            fs_wid,
            fs_frame.content_phys.loc,
            scale,
            elements,
        );

        // 5. Fullscreen window surface (borderless, clipped to output bounds).
        // `Top`, `Bottom`, and `Background` layers are occluded behind fullscreen and omitted
        // so Smithay's `DrmCompositor` sees a single primary-plane element for direct scanout.
        push_window_elements(
            renderer,
            &state.mapped_windows,
            &mut state.solid_elements,
            fs_wid,
            &fs_frame,
            output_phys_bounds,
            None,
            scale,
            elements,
        );

        return;
    }

    // Case B: Normal (non-fullscreen) composition.
    // Strict front-to-back z-order:
    // Overlay -> X11 OR -> Ring (above_fullscreen) -> Top -> HUD -> Workspace Floating -> Tiled/Monocle -> Bottom -> Background.
    let has_popups = state.has_active_popups();
    let active_mode = state.keybinds.current_mode();
    let in_interaction_mode = active_mode != "default";
    let mode_overlay_bw = state.config.theme.border_width.max(2);

    // 1. `Overlay` layer and X11 override-redirect popups/menus.
    push_layer_elements(
        renderer,
        &output,
        WlrLayer::Overlay,
        scale,
        has_popups,
        elements,
    );
    push_override_redirect_elements(renderer, state, monitor_geometry, scale, elements);

    // 1.5 `above_fullscreen` floating windows (The Ring) render above `Top` layer-shell surfaces.
    if has_popups {
        for fl in layout.floating.iter().rev().filter(|f| f.above_fullscreen) {
            let frame = PhysicalWindowFrame::from_logical(
                fl.frame_rect,
                output_origin,
                output_phys_bounds,
                fl.border_width,
                scale,
                false,
            );
            push_window_popups(
                renderer,
                state,
                fl.window_id,
                frame.content_phys.loc,
                scale,
                elements,
            );
        }
    }
    for fl in layout.floating.iter().rev().filter(|f| f.above_fullscreen) {
        let frame = PhysicalWindowFrame::from_logical(
            fl.frame_rect,
            output_origin,
            output_phys_bounds,
            fl.border_width,
            scale,
            false,
        );
        let is_urgent = state
            .core
            .windows
            .get(fl.window_id)
            .is_some_and(|w| w.urgent);
        let is_hud = state.core.is_hud_window(fl.window_id);
        let border_color = window_border_color(
            &state.config.theme,
            fl.window_id,
            is_urgent,
            is_hud,
            ws_focused_window,
            is_focused_monitor,
            active_mode,
        );
        if in_interaction_mode && fl.border_width == 0 {
            push_interaction_mode_overlay_border(
                &mut state.solid_elements,
                fl.window_id,
                fl.frame_rect,
                output_origin,
                output_phys_bounds,
                mode_overlay_bw,
                scale,
                false,
                border_color,
                elements,
            );
        }
        push_window_elements(
            renderer,
            &state.mapped_windows,
            &mut state.solid_elements,
            fl.window_id,
            &frame,
            output_phys_bounds,
            border_color,
            scale,
            elements,
        );
    }

    // 2. `Top` layer surfaces (above HUD and workspace floating; below Ring and Overlay).
    push_layer_elements(
        renderer,
        &output,
        WlrLayer::Top,
        scale,
        has_popups,
        elements,
    );

    // 2.5 Unclipped popups for HUD and workspace floating windows (topmost first).
    if has_popups {
        for fl in layout.floating.iter().rev().filter(|f| !f.above_fullscreen) {
            let frame = PhysicalWindowFrame::from_logical(
                fl.frame_rect,
                output_origin,
                output_phys_bounds,
                fl.border_width,
                scale,
                false,
            );
            push_window_popups(
                renderer,
                state,
                fl.window_id,
                frame.content_phys.loc,
                scale,
                elements,
            );
        }
    }

    // 2.6 Active Resize edge highlight bar for a focused FLOATING window (rendered above floating windows).
    if let Some(ws) = state.core.workspaces.get(ws_id)
        && let Some(edge) = ws.resize_edge
        && let Some(FocusTarget::Floating(wid)) = ws.focused_target
        && let Some(fl) = layout.floating.iter().find(|f| f.window_id == wid)
    {
        let thickness = (state.config.theme.border_width * 2).max(4);
        let bar = resize_edge_bar_rect(fl.frame_rect, edge, thickness);
        push_solid_overlay(
            &mut state.solid_elements,
            SolidElementKey::Overlay(monitor_id, OverlayKind::FloatingResizeEdge),
            bar,
            output_origin,
            output_phys_bounds,
            scale,
            color_to_premultiplied_f32(state.config.theme.resize_edge_color),
            elements,
        );
    }

    // 2.7 HUD and workspace floating windows (topmost first: HUD above workspace floating).
    for fl in layout.floating.iter().rev().filter(|f| !f.above_fullscreen) {
        let frame = PhysicalWindowFrame::from_logical(
            fl.frame_rect,
            output_origin,
            output_phys_bounds,
            fl.border_width,
            scale,
            false,
        );
        let is_urgent = state
            .core
            .windows
            .get(fl.window_id)
            .is_some_and(|w| w.urgent);
        let is_hud = state.core.is_hud_window(fl.window_id);
        let border_color = window_border_color(
            &state.config.theme,
            fl.window_id,
            is_urgent,
            is_hud,
            ws_focused_window,
            is_focused_monitor,
            active_mode,
        );
        if in_interaction_mode && fl.border_width == 0 {
            push_interaction_mode_overlay_border(
                &mut state.solid_elements,
                fl.window_id,
                fl.frame_rect,
                output_origin,
                output_phys_bounds,
                mode_overlay_bw,
                scale,
                false,
                border_color,
                elements,
            );
        }
        push_window_elements(
            renderer,
            &state.mapped_windows,
            &mut state.solid_elements,
            fl.window_id,
            &frame,
            output_phys_bounds,
            border_color,
            scale,
            elements,
        );
    }

    // 2.5 Active Resize edge highlight bar for TILED targets (hidden when monocle occludes tiled splits).
    if layout.monocle_window.is_none()
        && let Some(ws) = state.core.workspaces.get(ws_id)
        && let Some(edge) = ws.resize_edge
        && let Some(ft) = ws.focused_target
    {
        let target_rect = match ft {
            FocusTarget::TiledNode(nid) => {
                state.core.target_raw_rect(ws_id, TiledTarget::Node(nid))
            }
            FocusTarget::TiledSlice { parent, start, end } => state
                .core
                .target_raw_rect(ws_id, TiledTarget::Slice { parent, start, end }),
            FocusTarget::Floating(_) => None,
        };
        if let Some(r) = target_rect {
            let thickness = (state.config.theme.border_width * 2).max(4);
            let bar = resize_edge_bar_rect(r, edge, thickness);
            push_solid_overlay(
                &mut state.solid_elements,
                SolidElementKey::Overlay(monitor_id, OverlayKind::TiledResizeEdge),
                bar,
                output_origin,
                output_phys_bounds,
                scale,
                color_to_premultiplied_f32(state.config.theme.resize_edge_color),
                elements,
            );
        }
    }

    // 2.6 Persistent `Mark` border frame (high-contrast, visible even in Passthrough mode).
    // In Monocle mode, only frame `monitor.workarea` if the active monocle window itself is marked
    // (never draw occluded tiled-tree sub-rects over the monocle window).
    if let Some(mark) = state.core.mark
        && mark.workspace_id == ws_id
    {
        let mark_rect = if let Some(monocle) = layout.monocle_window {
            match mark.target {
                TiledTarget::Node(nid)
                    if state.core.nodes.get(nid).and_then(Node::window_id)
                        == Some(monocle.window_id) =>
                {
                    Some(monitor_workarea)
                }
                _ => None,
            }
        } else {
            state.core.target_raw_rect(ws_id, mark.target)
        };
        if let Some(mark_rect) = mark_rect {
            let mark_bw = state.config.theme.border_width.max(3);
            let mark_frame = PhysicalWindowFrame::from_logical(
                mark_rect,
                output_origin,
                output_phys_bounds,
                mark_bw,
                scale,
                true,
            );
            push_border_strips(
                &mut state.solid_elements,
                |edge| SolidElementKey::Overlay(monitor_id, OverlayKind::MarkBorder(edge)),
                &mark_frame,
                output_phys_bounds,
                color_to_premultiplied_f32(state.config.theme.mark_border),
                elements,
            );
        }
    }

    // 3. Translucent drag-and-drop reposition & marquee selection preview overlays (above tiled/monocle windows).
    if let Some(drop_rect) = state.pointer.drop_preview_rect_for_monitor(monitor_id) {
        push_solid_overlay(
            &mut state.solid_elements,
            SolidElementKey::Overlay(monitor_id, OverlayKind::DropPreview),
            drop_rect,
            output_origin,
            output_phys_bounds,
            scale,
            color_to_premultiplied_f32(state.config.theme.drop_preview_color),
            elements,
        );
    }
    if let Some(marquee_rect) = state.pointer.marquee_preview_rect_for_monitor(monitor_id) {
        push_solid_overlay(
            &mut state.solid_elements,
            SolidElementKey::Overlay(monitor_id, OverlayKind::MarqueePreview),
            marquee_rect,
            output_origin,
            output_phys_bounds,
            scale,
            selected_split_overlay_color(&state.config.theme, active_mode),
            elements,
        );
    }

    // 4. Translucent internal-Split / TiledSlice selection bounding-box highlight.
    if let Some(split_rect) = layout.selected_split_rect {
        push_solid_overlay(
            &mut state.solid_elements,
            SolidElementKey::Overlay(monitor_id, OverlayKind::SelectedSplit),
            split_rect,
            output_origin,
            output_phys_bounds,
            scale,
            selected_split_overlay_color(&state.config.theme, active_mode),
            elements,
        );
    }

    // 5. Unclipped popups for tiled/monocle windows, followed by the tiled/monocle layer.
    if let Some(monocle) = layout.monocle_window {
        let monocle_wid = monocle.window_id;
        let monocle_border = monocle.border_width;
        let frame = PhysicalWindowFrame::from_logical(
            monitor_workarea,
            output_origin,
            output_phys_bounds,
            monocle_border,
            scale,
            true,
        );

        push_window_popups(
            renderer,
            state,
            monocle_wid,
            frame.content_phys.loc,
            scale,
            elements,
        );

        let is_urgent = state
            .core
            .windows
            .get(monocle_wid)
            .is_some_and(|w| w.urgent);
        let border_color = window_border_color(
            &state.config.theme,
            monocle_wid,
            is_urgent,
            false,
            ws_focused_window,
            is_focused_monitor,
            active_mode,
        );
        if in_interaction_mode && monocle_border == 0 {
            push_interaction_mode_overlay_border(
                &mut state.solid_elements,
                monocle_wid,
                monitor_workarea,
                output_origin,
                output_phys_bounds,
                mode_overlay_bw,
                scale,
                true,
                border_color,
                elements,
            );
        }
        push_window_elements(
            renderer,
            &state.mapped_windows,
            &mut state.solid_elements,
            monocle_wid,
            &frame,
            output_phys_bounds,
            border_color,
            scale,
            elements,
        );
    } else {
        // Dedicated unclipped popup pass for all tiled windows (above sibling tiled windows).
        if has_popups {
            for leaf in &layout.leaves {
                if let LeafContent::Window(wid) = leaf.content {
                    let frame = PhysicalWindowFrame::from_logical(
                        leaf.frame_rect,
                        output_origin,
                        output_phys_bounds,
                        leaf.border_width,
                        scale,
                        true,
                    );
                    push_window_popups(
                        renderer,
                        state,
                        wid,
                        frame.content_phys.loc,
                        scale,
                        elements,
                    );
                }
            }
        }

        // Tiled windows and receptacles.
        for leaf in &layout.leaves {
            let frame = PhysicalWindowFrame::from_logical(
                leaf.frame_rect,
                output_origin,
                output_phys_bounds,
                leaf.border_width,
                scale,
                true,
            );
            match leaf.content {
                LeafContent::Window(wid) => {
                    let is_urgent = state.core.windows.get(wid).is_some_and(|w| w.urgent);
                    let border_color = window_border_color(
                        &state.config.theme,
                        wid,
                        is_urgent,
                        false,
                        ws_focused_window,
                        is_focused_monitor,
                        active_mode,
                    );
                    if in_interaction_mode && leaf.border_width == 0 {
                        push_interaction_mode_overlay_border(
                            &mut state.solid_elements,
                            wid,
                            leaf.frame_rect,
                            output_origin,
                            output_phys_bounds,
                            mode_overlay_bw,
                            scale,
                            true,
                            border_color,
                            elements,
                        );
                    }
                    push_window_elements(
                        renderer,
                        &state.mapped_windows,
                        &mut state.solid_elements,
                        wid,
                        &frame,
                        output_phys_bounds,
                        border_color,
                        scale,
                        elements,
                    );
                }
                LeafContent::Receptacle => {
                    let is_ws_focused =
                        ws_focused_target == Some(FocusTarget::TiledNode(leaf.node_id));
                    let color = border_color_for_focus(
                        &state.config.theme,
                        is_ws_focused,
                        is_focused_monitor,
                        false,
                        active_mode,
                    );
                    let receptacle_frame = if in_interaction_mode && leaf.border_width == 0 {
                        PhysicalWindowFrame::from_logical(
                            leaf.frame_rect,
                            output_origin,
                            output_phys_bounds,
                            mode_overlay_bw,
                            scale,
                            true,
                        )
                    } else {
                        frame
                    };
                    push_border_strips(
                        &mut state.solid_elements,
                        |edge| SolidElementKey::ReceptacleBorder(leaf.node_id, edge),
                        &receptacle_frame,
                        output_phys_bounds,
                        color,
                        elements,
                    );
                    if is_ws_focused {
                        push_solid_overlay(
                            &mut state.solid_elements,
                            SolidElementKey::Overlay(monitor_id, OverlayKind::FocusedReceptacle),
                            leaf.content_rect,
                            output_origin,
                            output_phys_bounds,
                            scale,
                            selected_split_overlay_color(&state.config.theme, active_mode),
                            elements,
                        );
                    }
                }
            }
        }
    }

    // 6. `Bottom` and `Background` layers behind tiled/monocle windows.
    push_layer_elements(
        renderer,
        &output,
        WlrLayer::Bottom,
        scale,
        has_popups,
        elements,
    );
    push_layer_elements(
        renderer,
        &output,
        WlrLayer::Background,
        scale,
        has_popups,
        elements,
    );
}

#[allow(clippy::too_many_arguments)]
fn push_interaction_mode_overlay_border<R>(
    solid_cache: &mut SolidElementCache,
    window_id: WindowId,
    frame_rect: Rect,
    output_origin: (i32, i32),
    output_phys_bounds: Rectangle<i32, Physical>,
    mode_overlay_bw: i32,
    scale: f64,
    clamp_to_output_edges: bool,
    border_color: Option<Color32F>,
    out: &mut Vec<LeafRenderElement<R>>,
) where
    R: Renderer + ImportAll + ImportMem,
{
    let Some(color) = border_color else {
        return;
    };
    let overlay_frame = PhysicalWindowFrame::from_logical(
        frame_rect,
        output_origin,
        output_phys_bounds,
        mode_overlay_bw,
        scale,
        clamp_to_output_edges,
    );
    push_border_strips(
        solid_cache,
        |edge| SolidElementKey::WindowBorder(window_id, edge),
        &overlay_frame,
        output_phys_bounds,
        color,
        out,
    );
}

fn window_border_color(
    theme: &ThemeConfig,
    wid: WindowId,
    is_urgent: bool,
    is_hud: bool,
    ws_focused_window: Option<WindowId>,
    is_focused_monitor: bool,
    active_mode: &str,
) -> Option<Color32F> {
    let is_ws_focused = ws_focused_window == Some(wid);
    if is_hud {
        let color = if is_urgent {
            theme.urgent_border
        } else if is_ws_focused && is_focused_monitor {
            theme.hud_focused_border
        } else {
            theme.hud_border
        };
        return Some(color_to_premultiplied_f32(color));
    }
    Some(border_color_for_focus(
        theme,
        is_ws_focused,
        is_focused_monitor,
        is_urgent,
        active_mode,
    ))
}

fn mode_accent_color(theme: &ThemeConfig, active_mode: &str) -> Color {
    match active_mode {
        "default" => theme.focused_border,
        "visual" => theme.mode_visual_border,
        "resize" => theme.mode_resize_border,
        _ => theme.mode_layout_border,
    }
}

fn border_color_for_focus(
    theme: &ThemeConfig,
    is_ws_focused: bool,
    is_focused_monitor: bool,
    is_urgent: bool,
    active_mode: &str,
) -> Color32F {
    let color = if is_ws_focused && is_focused_monitor {
        mode_accent_color(theme, active_mode)
    } else if is_urgent {
        theme.urgent_border
    } else if active_mode != "default" {
        theme.mode_unfocused_border
    } else if is_ws_focused {
        theme.focused_inactive_border
    } else {
        theme.unfocused_border
    };
    color_to_premultiplied_f32(color)
}

fn resize_edge_bar_rect(rect: Rect, edge: Direction, thickness: i32) -> Rect {
    let t = thickness.max(1);
    match edge {
        Direction::West => Rect::new(rect.x, rect.y, t.min(rect.width), rect.height),
        Direction::East => Rect::new(
            (rect.right() - t).max(rect.x),
            rect.y,
            t.min(rect.width),
            rect.height,
        ),
        Direction::North => Rect::new(rect.x, rect.y, rect.width, t.min(rect.height)),
        Direction::South => Rect::new(
            rect.x,
            (rect.bottom() - t).max(rect.y),
            rect.width,
            t.min(rect.height),
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn push_window_elements<R>(
    renderer: &mut R,
    mapped_windows: &HashMap<WindowId, ManagedWindow>,
    solid_cache: &mut SolidElementCache,
    window_id: WindowId,
    frame: &PhysicalWindowFrame,
    output_phys_bounds: Rectangle<i32, Physical>,
    border_color: Option<Color32F>,
    scale: f64,
    out: &mut Vec<LeafRenderElement<R>>,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    if let Some(color) = border_color {
        push_border_strips(
            solid_cache,
            |edge| SolidElementKey::WindowBorder(window_id, edge),
            frame,
            output_phys_bounds,
            color,
            out,
        );
    }

    let Some(window) = mapped_windows.get(&window_id) else {
        return;
    };
    let Some(surface) = window.wl_surface() else {
        return;
    };
    let Some(clip_rect) = frame.content_phys.intersection(output_phys_bounds) else {
        return;
    };
    if clip_rect.is_empty() {
        return;
    }

    let alpha = match window {
        ManagedWindow::X11(x11) => x11_surface_alpha(x11.opacity()),
        ManagedWindow::Wayland(_) => 1.0,
    };
    if alpha <= 0.0 {
        return;
    }

    let geo_loc = if window.is_x11() {
        Point::from((0, 0))
    } else {
        window_geometry_loc(&surface)
    };
    let render_loc = surface_render_location(frame.content_phys.loc, geo_loc, scale);

    let surface_elements: Vec<WaylandSurfaceRenderElement<R>> = render_elements_from_surface_tree(
        renderer,
        &surface,
        render_loc,
        Scale::from(scale),
        alpha,
        Kind::ScanoutCandidate,
    );

    for elem in surface_elements {
        if let Some(cropped) = CropRenderElement::from_element(elem, Scale::from(scale), clip_rect)
        {
            out.push(LeafRenderElement::CroppedSurface(cropped));
        }
    }
}

/// Normalize an X11 `_NET_WM_WINDOW_OPACITY` cardinal (`0..=u32::MAX`) to `[0.0, 1.0]`.
#[must_use]
fn x11_surface_alpha(opacity: Option<u32>) -> f32 {
    opacity.map_or(1.0, |raw| (f64::from(raw) / f64::from(u32::MAX)) as f32)
}

/// Emit unclipped render elements for mapped X11 override-redirect windows (menus, tooltips,
/// dropdowns) intersecting `monitor_geometry` at their self-requested global logical coordinates.
fn push_override_redirect_elements<R>(
    renderer: &mut R,
    state: &LeafState,
    monitor_geometry: Rect,
    scale: f64,
    out: &mut Vec<LeafRenderElement<R>>,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    let output_origin = (monitor_geometry.x, monitor_geometry.y);
    for x11 in state.override_redirect_windows.iter().rev() {
        if !x11.alive() || !x11.is_mapped() {
            continue;
        }
        let alpha = x11_surface_alpha(x11.opacity());
        if alpha <= 0.0 {
            continue;
        }
        let geo = x11.last_configure();
        let x11_rect = Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h);
        if !rects_intersect(x11_rect, monitor_geometry) {
            continue;
        }
        let Some(surface) = x11.wl_surface() else {
            continue;
        };
        let render_loc = Point::from((
            (f64::from(geo.loc.x - output_origin.0) * scale).round() as i32,
            (f64::from(geo.loc.y - output_origin.1) * scale).round() as i32,
        ));
        let surface_elements: Vec<WaylandSurfaceRenderElement<R>> =
            render_elements_from_surface_tree(
                renderer,
                &surface,
                render_loc,
                Scale::from(scale),
                alpha,
                Kind::ScanoutCandidate,
            );
        for elem in surface_elements {
            out.push(LeafRenderElement::Surface(elem));
        }
    }
}

fn push_layer_elements<R>(
    renderer: &mut R,
    output: &Output,
    layer_kind: WlrLayer,
    scale: f64,
    has_popups: bool,
    out: &mut Vec<LeafRenderElement<R>>,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    let map = desktop::layer_map_for_output(output);

    // Emit popups for all layer surfaces on this layer first (front-most).
    if has_popups {
        for layer in map.layers_on(layer_kind).rev() {
            let Some(geo) = map.layer_geometry(layer) else {
                continue;
            };
            let render_loc = Point::from((
                (f64::from(geo.loc.x) * scale).round() as i32,
                (f64::from(geo.loc.y) * scale).round() as i32,
            ));
            push_surface_popups(renderer, layer.wl_surface(), render_loc, scale, out);
        }
    }

    // Emit layer surfaces (most recently mapped first).
    for layer in map.layers_on(layer_kind).rev() {
        let Some(geo) = map.layer_geometry(layer) else {
            continue;
        };
        let render_loc = Point::from((
            (f64::from(geo.loc.x) * scale).round() as i32,
            (f64::from(geo.loc.y) * scale).round() as i32,
        ));
        let surface_elements: Vec<WaylandSurfaceRenderElement<R>> =
            render_elements_from_surface_tree(
                renderer,
                layer.wl_surface(),
                render_loc,
                Scale::from(scale),
                1.0,
                Kind::ScanoutCandidate,
            );
        for elem in surface_elements {
            out.push(LeafRenderElement::Surface(elem));
        }
    }
}

fn push_window_popups<R>(
    renderer: &mut R,
    state: &LeafState,
    window_id: WindowId,
    parent_content_origin: Point<i32, Physical>,
    scale: f64,
    out: &mut Vec<LeafRenderElement<R>>,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    if !state.has_active_popups() {
        return;
    }
    let Some(ManagedWindow::Wayland(toplevel)) = state.mapped_windows.get(&window_id) else {
        return;
    };
    push_surface_popups(
        renderer,
        toplevel.wl_surface(),
        parent_content_origin,
        scale,
        out,
    );
}

fn push_surface_popups<R>(
    renderer: &mut R,
    parent_surface: &WlSurface,
    parent_content_origin: Point<i32, Physical>,
    scale: f64,
    out: &mut Vec<LeafRenderElement<R>>,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    // Collect popups so later (nested) popups are emitted front-most (index 0).
    let popups: Vec<_> = PopupManager::popups_for_surface(parent_surface).collect();
    for (popup, popup_rel_loc) in popups.into_iter().rev() {
        let popup_surface = popup.wl_surface();
        let popup_geo_loc = popup.geometry().loc;
        let rel_x = (f64::from(popup_rel_loc.x - popup_geo_loc.x) * scale).round() as i32;
        let rel_y = (f64::from(popup_rel_loc.y - popup_geo_loc.y) * scale).round() as i32;
        let render_loc = Point::from((
            parent_content_origin.x + rel_x,
            parent_content_origin.y + rel_y,
        ));

        // Keep transient popups composited (`Kind::Unspecified`) rather than promoting them
        // onto hardware overlay planes.
        let popup_elements: Vec<WaylandSurfaceRenderElement<R>> = render_elements_from_surface_tree(
            renderer,
            popup_surface,
            render_loc,
            Scale::from(scale),
            1.0,
            Kind::Unspecified,
        );
        for elem in popup_elements {
            out.push(LeafRenderElement::Surface(elem));
        }
    }
}

fn push_ime_popup_elements<R>(
    renderer: &mut R,
    state: &LeafState,
    monitor_id: MonitorId,
    output_origin: (i32, i32),
    scale: f64,
    out: &mut Vec<LeafRenderElement<R>>,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    if state.ime_popups.is_empty() {
        return;
    }
    for popup in state.ime_popups.iter().rev() {
        let Some(global_loc) = input_method::resolve_ime_popup_placement(state, popup, monitor_id)
        else {
            continue;
        };
        let render_loc = Point::from((
            (f64::from(global_loc.x - output_origin.0) * scale).round() as i32,
            (f64::from(global_loc.y - output_origin.1) * scale).round() as i32,
        ));
        let popup_elements: Vec<WaylandSurfaceRenderElement<R>> = render_elements_from_surface_tree(
            renderer,
            popup.wl_surface(),
            render_loc,
            Scale::from(scale),
            1.0,
            Kind::Unspecified,
        );
        for elem in popup_elements {
            out.push(LeafRenderElement::Surface(elem));
        }
    }
}

fn push_border_strips<R>(
    solid_cache: &mut SolidElementCache,
    key_for_edge: impl Fn(BorderEdge) -> SolidElementKey,
    frame: &PhysicalWindowFrame,
    output_phys_bounds: Rectangle<i32, Physical>,
    color: Color32F,
    out: &mut Vec<LeafRenderElement<R>>,
) where
    R: Renderer + ImportAll + ImportMem,
{
    for (edge, strip) in BORDER_EDGES.into_iter().zip(frame.border_strips()) {
        if let Some(strip) = strip
            && let Some(clipped) = strip.intersection(output_phys_bounds)
            && !clipped.is_empty()
        {
            out.push(LeafRenderElement::Solid(solid_cache.element(
                key_for_edge(edge),
                clipped,
                color,
            )));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_solid_overlay<R>(
    solid_cache: &mut SolidElementCache,
    key: SolidElementKey,
    rect: Rect,
    output_origin: (i32, i32),
    output_phys_bounds: Rectangle<i32, Physical>,
    scale: f64,
    color: Color32F,
    out: &mut Vec<LeafRenderElement<R>>,
) where
    R: Renderer + ImportAll + ImportMem,
{
    let phys = round_rect_edges_in_output(rect, output_origin, scale);
    if let Some(clipped) = phys.intersection(output_phys_bounds)
        && !clipped.is_empty()
    {
        out.push(LeafRenderElement::Solid(
            solid_cache.element(key, clipped, color),
        ));
    }
}

/// Helper to look up the active workspace for `monitor_id` (used by tests and backends).
#[must_use]
pub fn active_workspace_for_monitor(
    state: &LeafState,
    monitor_id: MonitorId,
) -> Option<WorkspaceId> {
    state
        .core
        .monitors
        .get(monitor_id)
        .map(|m| m.active_workspace)
}
