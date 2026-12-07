//! `GlesRenderer` render element assembly, borders, CSD alignment, clipping,
//! preselection/split overlays, and unclipped `xdg_popup` passes.

pub mod cursor;
pub mod geometry;

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use leaf_config::{Color, GeneralConfig, ThemeConfig};
use leaf_core::{
    Direction, FocusTarget, LayoutMode, LeafContent, MonitorId, Node, NodeId, PreselectTarget,
    Rect, State, WindowId, WorkspaceId, WorkspaceLayout, compute_layout,
};
use smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement;
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::surface::{
    WaylandSurfaceRenderElement, render_elements_from_surface_tree,
};
use smithay::backend::renderer::element::utils::CropRenderElement;
use smithay::backend::renderer::element::{Id, Kind};
use smithay::backend::renderer::utils::CommitCounter;
use smithay::backend::renderer::{Color32F, ImportAll, ImportMem, Renderer};
use smithay::desktop::utils::send_frames_surface_tree;
use smithay::desktop::{self, PopupManager};
use smithay::input::pointer::CursorImageStatus;
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, Logical, Physical, Point, Rectangle, Scale, Size};
use smithay::wayland::compositor;
use smithay::wayland::shell::wlr_layer::Layer as WlrLayer;
use smithay::wayland::shell::xdg::SurfaceCachedState;

use crate::render::cursor::CursorThemeCache;
use crate::render::geometry::{
    PhysicalWindowFrame, rects_intersect, round_rect_edges_in_output, sanitize_scale,
    surface_render_location,
};
use crate::state::{LeafState, ManagedWindow};

smithay::backend::renderer::element::render_elements! {
    /// Unified render element enum for `leaf` compositor outputs.
    pub LeafRenderElement<R> where R: ImportAll + ImportMem;
    Surface = WaylandSurfaceRenderElement<R>,
    CroppedSurface = CropRenderElement<WaylandSurfaceRenderElement<R>>,
    Solid = SolidColorRenderElement,
    Memory = MemoryRenderBufferRenderElement<R>,
}

/// Edge index for a 4-strip rectangular border.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BorderEdge {
    Top,
    Bottom,
    Left,
    Right,
}

const BORDER_EDGES: [BorderEdge; 4] = [
    BorderEdge::Top,
    BorderEdge::Bottom,
    BorderEdge::Left,
    BorderEdge::Right,
];

/// Overlay category on a monitor for stable solid-element damage caching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverlayKind {
    SessionLock,
    FloatingResizeEdge,
    TiledResizeEdge,
    MarkBorder(BorderEdge),
    DropPreview,
    MarqueePreview,
    Preselect,
    SelectedSplit,
    FocusedReceptacle,
}

/// Stable cache key for a solid-color render element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SolidElementKey {
    WindowBorder(WindowId, BorderEdge),
    ReceptacleBorder(NodeId, BorderEdge),
    Overlay(MonitorId, OverlayKind),
}

#[derive(Debug, Clone)]
struct CachedSolidEntry {
    id: Id,
    commit: CommitCounter,
    rect: Rectangle<i32, Physical>,
    color_bits: [u32; 4],
}

/// Cache of stable [`Id`] + [`CommitCounter`] entries for solid-color render elements
/// (window borders, receptacle borders, and monitor overlays).
///
/// Only increments an entry's [`CommitCounter`] when its physical rect or premultiplied
/// color actually changes so Smithay's `OutputDamageTracker` sees zero damage on unchanged
/// idle frames.
#[derive(Debug, Default)]
pub struct SolidElementCache {
    entries: HashMap<SolidElementKey, CachedSolidEntry>,
    receptacle_entries: usize,
}

impl SolidElementCache {
    /// Fetch or update a cached [`SolidColorRenderElement`] for `key`.
    pub fn element(
        &mut self,
        key: SolidElementKey,
        rect: Rectangle<i32, Physical>,
        color: Color32F,
    ) -> SolidColorRenderElement {
        let color_bits = [
            color.r().to_bits(),
            color.g().to_bits(),
            color.b().to_bits(),
            color.a().to_bits(),
        ];
        let is_receptacle = matches!(key, SolidElementKey::ReceptacleBorder(_, _));
        let entry = self.entries.entry(key).or_insert_with(|| {
            if is_receptacle {
                self.receptacle_entries += 1;
            }
            CachedSolidEntry {
                id: Id::new(),
                commit: CommitCounter::default(),
                rect,
                color_bits,
            }
        });
        if entry.rect != rect || entry.color_bits != color_bits {
            entry.rect = rect;
            entry.color_bits = color_bits;
            entry.commit.increment();
        }
        SolidColorRenderElement::new(
            entry.id.clone(),
            rect,
            entry.commit,
            color,
            Kind::Unspecified,
        )
    }

    /// Remove all cached border entries for an unmapped window.
    pub fn prune_window(&mut self, window_id: WindowId) {
        self.entries.retain(
            |key, _| !matches!(key, SolidElementKey::WindowBorder(wid, _) if *wid == window_id),
        );
    }

    /// Remove all cached overlay entries for a removed monitor.
    pub fn prune_monitor(&mut self, monitor_id: MonitorId) {
        self.entries.retain(
            |key, _| !matches!(key, SolidElementKey::Overlay(mid, _) if *mid == monitor_id),
        );
    }

    /// Prune cached receptacle border entries whose `NodeId` is no longer present in `core`.
    ///
    /// Fast O(1) no-op when no receptacle border entries are cached.
    pub fn prune_stale_receptacles(&mut self, core: &State) {
        if self.receptacle_entries == 0 {
            return;
        }
        let mut remaining = 0usize;
        self.entries.retain(|key, _| match key {
            SolidElementKey::ReceptacleBorder(nid, _) => {
                let keep = core.nodes.contains_key(*nid);
                if keep {
                    remaining += 1;
                }
                keep
            }
            _ => true,
        });
        self.receptacle_entries = remaining;
    }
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
    let ws_focused_window = state.core.derived_focused_window_in_workspace(ws_id);
    let ws_focused_target = state
        .core
        .workspaces
        .get(ws_id)
        .and_then(|ws| ws.focused_target);

    // Case A: Fullscreen window active on this workspace.
    if let Some((fs_wid, fs_rect)) = layout.fullscreen {
        let above_fs: Vec<_> = layout
            .floating
            .iter()
            .filter(|f| f.above_fullscreen)
            .collect();

        // 1. `Overlay` layer surfaces and their popups (above fullscreen & transients).
        push_layer_elements(renderer, &output, WlrLayer::Overlay, scale, elements);

        // 1.5 X11 override-redirect popups/menus above fullscreen & floating windows.
        push_override_redirect_elements(renderer, state, monitor_geometry, scale, elements);

        // 2. Unclipped popups for `above_fullscreen` transient dialogs (topmost first).
        for fl in above_fs.iter().rev() {
            let frame = PhysicalWindowFrame::from_logical(
                fl.frame_rect,
                output_origin,
                output_phys_bounds,
                fl.border_width,
                scale,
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

        // 3. `above_fullscreen` transient dialogs (topmost first).
        for fl in above_fs.iter().rev() {
            let frame = PhysicalWindowFrame::from_logical(
                fl.frame_rect,
                output_origin,
                output_phys_bounds,
                fl.border_width,
                scale,
            );
            let border_color = window_border_color(
                &state.config.theme,
                fl.window_id,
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
        let fs_frame =
            PhysicalWindowFrame::from_logical(fs_rect, output_origin, output_phys_bounds, 0, scale);
        push_window_popups(
            renderer,
            state,
            fs_wid,
            fs_frame.content_phys.loc,
            scale,
            elements,
        );

        // 5. Fullscreen window surface (borderless, clipped to output bounds).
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

        // 6. `Top`, `Bottom`, and `Background` layers sit behind the fullscreen window.
        push_layer_elements(renderer, &output, WlrLayer::Top, scale, elements);
        push_layer_elements(renderer, &output, WlrLayer::Bottom, scale, elements);
        push_layer_elements(renderer, &output, WlrLayer::Background, scale, elements);

        return;
    }

    // Case B: Normal (non-fullscreen) composition.

    // 1. `Overlay` layer, X11 override-redirect popups/menus, and `Top` layer above workspace windows.
    push_layer_elements(renderer, &output, WlrLayer::Overlay, scale, elements);
    push_override_redirect_elements(renderer, state, monitor_geometry, scale, elements);
    push_layer_elements(renderer, &output, WlrLayer::Top, scale, elements);

    // 2. Unclipped popups for floating windows (topmost floating window first).
    for fl in layout.floating.iter().rev() {
        let frame = PhysicalWindowFrame::from_logical(
            fl.frame_rect,
            output_origin,
            output_phys_bounds,
            fl.border_width,
            scale,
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

    // 1.5 Active Resize edge highlight bar for a focused FLOATING window (rendered above floating windows).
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

    let active_mode = state.keybinds.current_mode();
    let in_interaction_mode = active_mode != "default";
    let mode_overlay_bw = state.config.theme.border_width.max(2);

    // 2. Floating windows (topmost floating window first).
    for fl in layout.floating.iter().rev() {
        let frame = PhysicalWindowFrame::from_logical(
            fl.frame_rect,
            output_origin,
            output_phys_bounds,
            fl.border_width,
            scale,
        );
        let border_color = window_border_color(
            &state.config.theme,
            fl.window_id,
            ws_focused_window,
            is_focused_monitor,
            active_mode,
        );
        if in_interaction_mode
            && fl.border_width == 0
            && let Some(color) = border_color
        {
            let overlay_frame = PhysicalWindowFrame::from_logical(
                fl.frame_rect,
                output_origin,
                output_phys_bounds,
                mode_overlay_bw,
                scale,
            );
            push_border_strips(
                &mut state.solid_elements,
                |edge| SolidElementKey::WindowBorder(fl.window_id, edge),
                &overlay_frame,
                output_phys_bounds,
                color,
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
            FocusTarget::TiledNode(nid) => state
                .core
                .target_raw_rect(ws_id, PreselectTarget::Node(nid)),
            FocusTarget::TiledSlice { parent, start, end } => state
                .core
                .target_raw_rect(ws_id, PreselectTarget::Slice { parent, start, end }),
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
        let mark_rect = if let Some((monocle_wid, _)) = layout.monocle_window {
            match mark.target {
                PreselectTarget::Node(nid)
                    if state.core.nodes.get(nid).and_then(Node::window_id) == Some(monocle_wid) =>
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
            color_to_premultiplied_f32(state.config.theme.preselect_color),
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

    // 4. Translucent preselection preview overlay (above tiled/monocle windows).
    if let Some(presel_rect) = layout.preselect_rect {
        push_solid_overlay(
            &mut state.solid_elements,
            SolidElementKey::Overlay(monitor_id, OverlayKind::Preselect),
            presel_rect,
            output_origin,
            output_phys_bounds,
            scale,
            color_to_premultiplied_f32(state.config.theme.preselect_color),
            elements,
        );
    }

    // 5. Translucent internal-Split / TiledSlice selection bounding-box highlight.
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
    if let Some((monocle_wid, _monocle_content_rect)) = layout.monocle_window {
        let monocle_border = if state.core.config.smart_borders {
            0
        } else {
            state.core.config.border_width.max(0)
        };
        let frame = PhysicalWindowFrame::from_logical(
            monitor_workarea,
            output_origin,
            output_phys_bounds,
            monocle_border,
            scale,
        );

        push_window_popups(
            renderer,
            state,
            monocle_wid,
            frame.content_phys.loc,
            scale,
            elements,
        );

        let border_color = window_border_color(
            &state.config.theme,
            monocle_wid,
            ws_focused_window,
            is_focused_monitor,
            active_mode,
        );
        if in_interaction_mode
            && monocle_border == 0
            && let Some(color) = border_color
        {
            let overlay_frame = PhysicalWindowFrame::from_logical(
                monitor_workarea,
                output_origin,
                output_phys_bounds,
                mode_overlay_bw,
                scale,
            );
            push_border_strips(
                &mut state.solid_elements,
                |edge| SolidElementKey::WindowBorder(monocle_wid, edge),
                &overlay_frame,
                output_phys_bounds,
                color,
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
        for leaf in &layout.leaves {
            if let LeafContent::Window(wid) = leaf.content {
                let frame = PhysicalWindowFrame::from_logical(
                    leaf.frame_rect,
                    output_origin,
                    output_phys_bounds,
                    leaf.border_width,
                    scale,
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

        // Tiled windows and receptacles.
        for leaf in &layout.leaves {
            let frame = PhysicalWindowFrame::from_logical(
                leaf.frame_rect,
                output_origin,
                output_phys_bounds,
                leaf.border_width,
                scale,
            );
            match leaf.content {
                LeafContent::Window(wid) => {
                    let border_color = window_border_color(
                        &state.config.theme,
                        wid,
                        ws_focused_window,
                        is_focused_monitor,
                        active_mode,
                    );
                    if in_interaction_mode
                        && leaf.border_width == 0
                        && let Some(color) = border_color
                    {
                        let overlay_frame = PhysicalWindowFrame::from_logical(
                            leaf.frame_rect,
                            output_origin,
                            output_phys_bounds,
                            mode_overlay_bw,
                            scale,
                        );
                        push_border_strips(
                            &mut state.solid_elements,
                            |edge| SolidElementKey::WindowBorder(wid, edge),
                            &overlay_frame,
                            output_phys_bounds,
                            color,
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
                        active_mode,
                    );
                    let receptacle_frame = if in_interaction_mode && leaf.border_width == 0 {
                        PhysicalWindowFrame::from_logical(
                            leaf.frame_rect,
                            output_origin,
                            output_phys_bounds,
                            mode_overlay_bw,
                            scale,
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
    push_layer_elements(renderer, &output, WlrLayer::Bottom, scale, elements);
    push_layer_elements(renderer, &output, WlrLayer::Background, scale, elements);
}

/// Invoke `f` for every window ID currently visible in `layout` (excluding windows occluded
/// by fullscreen or monocle mode).
fn for_each_visible_window(layout: &WorkspaceLayout, mut f: impl FnMut(WindowId)) {
    if let Some((fs_wid, _)) = layout.fullscreen {
        f(fs_wid);
        for fl in &layout.floating {
            if fl.above_fullscreen {
                f(fl.window_id);
            }
        }
    } else {
        for fl in &layout.floating {
            f(fl.window_id);
        }
        if let Some((monocle_wid, _)) = layout.monocle_window {
            f(monocle_wid);
        } else {
            for leaf in &layout.leaves {
                if let LeafContent::Window(wid) = leaf.content {
                    f(wid);
                }
            }
        }
    }
}

/// Returns `true` if any mapped window is currently occluded (by fullscreen or monocle),
/// on an unviewed workspace, or on a monitor that is not actively scanning out (e.g. DPMS-off).
///
/// Zero-allocation check used to gate the ~60 Hz fallback frame callback timer so idle
/// sessions with all windows visible sleep completely without 60 Hz wakeups.
#[must_use]
pub fn has_occluded_or_unviewed_windows(
    state: &LeafState,
    is_monitor_active: impl Fn(MonitorId) -> bool,
) -> bool {
    if state.mapped_windows.is_empty() {
        return false;
    }

    for &wid in state.mapped_windows.keys() {
        let Some(win) = state.core.windows.get(wid) else {
            continue;
        };
        let ws_id = win.workspace;
        let active_mon = state
            .core
            .monitors
            .iter()
            .find(|&(mid, m)| m.active_workspace == ws_id && is_monitor_active(mid));
        if active_mon.is_none() {
            return true;
        }
        let Some(ws) = state.core.workspaces.get(ws_id) else {
            continue;
        };
        if let Some(fs_wid) = ws.fullscreen {
            let above_fs = win.floating && win.meta.transient_for == Some(fs_wid);
            if wid != fs_wid && !above_fs {
                return true;
            }
        } else if !win.floating
            && ws.layout == LayoutMode::Monocle
            && state.core.derived_monocle_window(ws_id) != Some(wid)
        {
            return true;
        }
    }
    false
}

/// Send `wl_surface.frame` callbacks to all visible windows, mapped layer-shell surfaces
/// (and their popups), and any active client cursor surface on `monitor_id`.
///
/// When session-locked, only the output's active `lock_surface` and cursor surface receive
/// frame callbacks.
pub fn send_output_frame_callbacks(
    state: &LeafState,
    monitor_id: MonitorId,
    layout: Option<&WorkspaceLayout>,
    elapsed: Duration,
) {
    let Some(output) = state.outputs.get(&monitor_id) else {
        return;
    };

    if state.is_session_locked() {
        if let Some(lock_surface) = state.lock_surface_for_output(output) {
            send_frames_surface_tree(
                lock_surface.wl_surface(),
                output,
                elapsed,
                Some(Duration::ZERO),
                |_, _| Some(output.clone()),
            );
        }
        if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status
            && cursor_surface.alive()
            && let Some(monitor) = state.core.monitors.get(monitor_id)
            && cursor::pointer_in_monitor(monitor.geometry, state.pointer.location)
        {
            send_frames_surface_tree(
                cursor_surface,
                output,
                elapsed,
                Some(Duration::ZERO),
                |_, _| Some(output.clone()),
            );
        }
        return;
    }

    if let Some(layout) = layout {
        for_each_visible_window(layout, |wid| {
            if let Some(window) = state.mapped_windows.get(&wid) {
                send_window_frames(window, output, elapsed);
            }
        });
    }

    if let Some(monitor) = state.core.monitors.get(monitor_id) {
        let monitor_geometry = monitor.geometry;
        for x11 in &state.override_redirect_windows {
            if !x11.alive() || !x11.is_mapped() {
                continue;
            }
            let geo = x11.geometry();
            let x11_rect = Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h);
            if !rects_intersect(x11_rect, monitor_geometry) {
                continue;
            }
            if let Some(surface) = x11.wl_surface() {
                send_frames_surface_tree(
                    &surface,
                    output,
                    elapsed,
                    Some(Duration::ZERO),
                    |_, _| Some(output.clone()),
                );
            }
        }
    }

    {
        let map = desktop::layer_map_for_output(output);
        for layer in map.layers() {
            layer.send_frame(output, elapsed, Some(Duration::ZERO), |_, _| {
                Some(output.clone())
            });
        }
    }

    if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status
        && cursor_surface.alive()
        && let Some(monitor) = state.core.monitors.get(monitor_id)
        && cursor::pointer_in_monitor(monitor.geometry, state.pointer.location)
    {
        send_frames_surface_tree(
            cursor_surface,
            output,
            elapsed,
            Some(Duration::ZERO),
            |_, _| Some(output.clone()),
        );
    }
}

/// Fallback frame callback delivery (~60Hz) for occluded windows, unviewed workspaces, or
/// DPMS-off/disabled outputs so Wayland clients never stall waiting for `wl_surface.frame`.
///
/// Windows currently visible on an active scanout monitor (`active_monitors`) are driven by
/// that monitor's vblank loop and are only given a fallback callback if overdue by >= 100ms.
pub fn send_fallback_frame_callbacks(
    state: &LeafState,
    active_monitors: &HashSet<MonitorId>,
    fallback_output: &Output,
    elapsed: Duration,
) {
    let mut visible_on_active: HashSet<WindowId> = HashSet::new();
    for &mid in active_monitors {
        if let Some(layout) = compute_layout(&state.core, mid) {
            for_each_visible_window(&layout, |wid| {
                visible_on_active.insert(wid);
            });
        }
    }

    for (&wid, window) in &state.mapped_windows {
        let throttle = if visible_on_active.contains(&wid) {
            Duration::from_millis(100)
        } else {
            Duration::from_millis(16)
        };
        send_window_frames_throttled(window, fallback_output, elapsed, throttle);
    }
}

fn send_window_frames(window: &ManagedWindow, output: &Output, elapsed: Duration) {
    let Some(surface) = window.wl_surface() else {
        return;
    };
    send_frames_surface_tree(&surface, output, elapsed, Some(Duration::ZERO), |_, _| {
        Some(output.clone())
    });
    if window.toplevel().is_some() {
        for (popup, _) in PopupManager::popups_for_surface(&surface) {
            send_frames_surface_tree(
                popup.wl_surface(),
                output,
                elapsed,
                Some(Duration::ZERO),
                |_, _| Some(output.clone()),
            );
        }
    }
}

fn send_window_frames_throttled(
    window: &ManagedWindow,
    output: &Output,
    elapsed: Duration,
    throttle: Duration,
) {
    let Some(surface) = window.wl_surface() else {
        return;
    };
    send_frames_surface_tree(&surface, output, elapsed, Some(throttle), |_, _| None);
    if window.toplevel().is_some() {
        for (popup, _) in PopupManager::popups_for_surface(&surface) {
            send_frames_surface_tree(
                popup.wl_surface(),
                output,
                elapsed,
                Some(throttle),
                |_, _| None,
            );
        }
    }
}

fn window_border_color(
    theme: &ThemeConfig,
    wid: WindowId,
    ws_focused_window: Option<WindowId>,
    is_focused_monitor: bool,
    active_mode: &str,
) -> Option<Color32F> {
    let is_ws_focused = ws_focused_window == Some(wid);
    Some(border_color_for_focus(
        theme,
        is_ws_focused,
        is_focused_monitor,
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
    active_mode: &str,
) -> Color32F {
    let color = if is_ws_focused && is_focused_monitor {
        mode_accent_color(theme, active_mode)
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
        let geo = x11.geometry();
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
                1.0,
                Kind::Unspecified,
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
    out: &mut Vec<LeafRenderElement<R>>,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    let map = desktop::layer_map_for_output(output);
    let layers: Vec<_> = map
        .layers_on(layer_kind)
        .rev()
        .filter_map(|layer| {
            let geo = map.layer_geometry(layer)?;
            Some((layer.wl_surface().clone(), geo.loc))
        })
        .collect();
    drop(map);

    // Emit popups for all layer surfaces on this layer first (front-most).
    for (surface, loc) in &layers {
        let render_loc = Point::from((
            (f64::from(loc.x) * scale).round() as i32,
            (f64::from(loc.y) * scale).round() as i32,
        ));
        push_surface_popups(renderer, surface, render_loc, scale, out);
    }

    // Emit layer surfaces (most recently mapped first).
    for (surface, loc) in &layers {
        let render_loc = Point::from((
            (f64::from(loc.x) * scale).round() as i32,
            (f64::from(loc.y) * scale).round() as i32,
        ));
        let surface_elements: Vec<WaylandSurfaceRenderElement<R>> =
            render_elements_from_surface_tree(
                renderer,
                surface,
                render_loc,
                Scale::from(scale),
                1.0,
                Kind::Unspecified,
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
