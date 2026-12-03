//! `zwlr_layer_shell_v1` handler (`waybar`, `mako`, `wob`, `tofi`, `swaybg`).

use leaf_core::{MonitorId, Rect};
use smithay::desktop::{self, LayerSurface as DesktopLayerSurface, PopupKind, WindowSurfaceType};
use smithay::output::Output;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle, Size};
use smithay::wayland::compositor;
use smithay::wayland::shell::wlr_layer::{
    Anchor, ExclusiveZone, Layer, LayerSurface, LayerSurfaceCachedState, LayerSurfaceData,
    WlrLayerShellHandler, WlrLayerShellState,
};
use smithay::wayland::shell::xdg::PopupSurface;
use tracing::{debug, warn};

use crate::handlers::xdg_shell;
use crate::state::LeafState;

impl WlrLayerShellHandler for LeafState {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: LayerSurface,
        wl_output: Option<WlOutput>,
        layer: Layer,
        namespace: String,
    ) {
        let target = resolve_layer_output(self, wl_output.as_ref());
        let Some((monitor_id, output)) = target else {
            warn!("no output available for layer surface '{namespace}'; closing");
            surface.send_close();
            return;
        };

        debug!(
            "new layer surface namespace='{namespace}' layer={layer:?} on output='{}'",
            output.name()
        );

        let wl_surface = surface.wl_surface().clone();
        let desktop_layer = DesktopLayerSurface::new(surface, namespace);
        {
            let mut map = desktop::layer_map_for_output(&output);
            if let Err(err) = map.map_layer(&desktop_layer) {
                warn!("failed to map layer surface: {err}");
                return;
            }
        }

        self.sync_surface_output(&wl_surface, Some(monitor_id));
    }

    fn layer_destroyed(&mut self, surface: LayerSurface) {
        let wl_surface = surface.wl_surface();
        self.layer_geometries.remove(&wl_surface.id());
        let mut affected_monitor = None;

        for (&mid, output) in &self.outputs {
            let mut map = desktop::layer_map_for_output(output);
            let found = map.layers().find(|l| l.wl_surface() == wl_surface).cloned();
            if let Some(layer) = found {
                map.unmap_layer(&layer);
                affected_monitor = Some(mid);
                break;
            }
        }

        if self.focus_arbiter.exclusive_layer_surface.as_ref() == Some(wl_surface) {
            self.focus_arbiter.exclusive_layer_surface = None;
        }
        if self.focus_arbiter.on_demand_layer_surface.as_ref() == Some(wl_surface) {
            self.focus_arbiter.on_demand_layer_surface = None;
        }

        if let Some(mid) = affected_monitor {
            let _ = arrange_output_layers(self, mid);
            self.sync_workarea_for_monitor(mid);
            self.redraw_requested.insert(mid);
        }
        self.reevaluate_focus();
    }

    fn new_popup(&mut self, _parent: LayerSurface, popup: PopupSurface) {
        let positioner = popup.with_pending_state(|state| state.positioner);
        xdg_shell::constrain_popup_geometry(self, &popup, positioner);
        if let Err(err) = self.popups.track_popup(PopupKind::Xdg(popup)) {
            warn!("failed to track layer-shell xdg_popup: {err}");
        }
    }
}

/// Handle `wl_surface.commit` for a mapped `wlr-layer-shell` surface.
///
/// Arranges the output's layer surfaces per the `zwlr_layer_surface_v1` spec, sends initial
/// or changed configures, pushes updated non-exclusive `workarea` into `leaf-core`, and
/// re-evaluates keyboard focus. Returns `Some(monitor_id)` if `surface` is a layer surface.
pub fn handle_surface_commit(state: &mut LeafState, surface: &WlSurface) -> Option<MonitorId> {
    let mut found_monitor = None;

    for (&mid, output) in &state.outputs {
        let map = desktop::layer_map_for_output(output);
        if map
            .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
            .is_some()
        {
            found_monitor = Some(mid);
            break;
        }
    }

    let mid = found_monitor?;
    let _ = arrange_output_layers(state, mid);
    state.sync_surface_output(surface, Some(mid));
    state.sync_workarea_for_monitor(mid);
    state.reevaluate_focus();
    state.redraw_requested.insert(mid);
    Some(mid)
}

/// Arrange all `wlr-layer-shell` surfaces on `monitor_id` according to the
/// `zwlr_layer_surface_v1` protocol specification and return the output-local non-exclusive
/// workarea rect.
///
/// Unlike Smithay's built-in `LayerMap::arrange`, this preserves explicit non-zero requested
/// dimensions when a client anchors to opposite edges (e.g. `tofi` with `anchor = TOP|BOTTOM|LEFT|RIGHT`
/// and `set_size(320, 480)`) and centers the surface within the available span instead of
/// stretching it to the full output size.
pub fn arrange_output_layers(state: &mut LeafState, monitor_id: MonitorId) -> Option<Rect> {
    let output = state.outputs.get(&monitor_id)?.clone();
    let monitor_geo = state.core.monitors.get(monitor_id)?.geometry;
    let output_rect = Rectangle::new(
        Point::<i32, Logical>::from((0, 0)),
        Size::<i32, Logical>::from((monitor_geo.width.max(1), monitor_geo.height.max(1))),
    );

    let layers: Vec<DesktopLayerSurface> = {
        let map = desktop::layer_map_for_output(&output);
        map.layers().cloned().collect()
    };

    let mut zone = output_rect;

    // Exclusive-zone surfaces are arranged first so they shrink `zone` for non-exclusive layers.
    let ordered =
        layers
            .iter()
            .filter(|l| matches!(l.cached_state().exclusive_zone, ExclusiveZone::Exclusive(_)))
            .chain(layers.iter().filter(|l| {
                !matches!(l.cached_state().exclusive_zone, ExclusiveZone::Exclusive(_))
            }));

    for layer in ordered {
        let data = layer.cached_state();
        let source = match data.exclusive_zone {
            ExclusiveZone::Exclusive(_) | ExclusiveZone::Neutral => zone,
            ExclusiveZone::DontCare => output_rect,
        };

        let geo = compute_layer_geometry(source, &data);

        if let ExclusiveZone::Exclusive(amount) = data.exclusive_zone {
            let amount = amount as i32;
            match effective_exclusive_edge(&data) {
                Some(Anchor::TOP) => {
                    let delta = (amount + data.margin.top).max(0).min(zone.size.h);
                    zone.loc.y += delta;
                    zone.size.h = (zone.size.h - delta).max(0);
                }
                Some(Anchor::BOTTOM) => {
                    let delta = (amount + data.margin.bottom).max(0).min(zone.size.h);
                    zone.size.h = (zone.size.h - delta).max(0);
                }
                Some(Anchor::LEFT) => {
                    let delta = (amount + data.margin.left).max(0).min(zone.size.w);
                    zone.loc.x += delta;
                    zone.size.w = (zone.size.w - delta).max(0);
                }
                Some(Anchor::RIGHT) => {
                    let delta = (amount + data.margin.right).max(0).min(zone.size.w);
                    zone.size.w = (zone.size.w - delta).max(0);
                }
                _ => {}
            }
        }

        state.layer_geometries.insert(layer.wl_surface().id(), geo);

        let initial_configure_sent = compositor::with_states(layer.wl_surface(), |states| {
            states
                .data_map
                .get::<LayerSurfaceData>()
                .map(|d| d.lock().unwrap().initial_configure_sent)
        })
        .unwrap_or(false);

        let size_changed = layer
            .layer_surface()
            .with_pending_state(|pending| pending.size.replace(geo.size) != Some(geo.size));

        if !initial_configure_sent {
            layer.layer_surface().send_configure();
        } else if size_changed {
            layer.layer_surface().send_pending_configure();
        }
    }

    let workarea = Rect::new(
        monitor_geo.x + zone.loc.x,
        monitor_geo.y + zone.loc.y,
        zone.size.w.max(1),
        zone.size.h.max(1),
    );
    state.output_workareas.insert(monitor_id, workarea);
    Some(workarea)
}

/// Compute spec-compliant output-local geometry `(loc, size)` for a single layer surface.
fn compute_layer_geometry(
    source: Rectangle<i32, Logical>,
    data: &LayerSurfaceCachedState,
) -> Rectangle<i32, Logical> {
    let anchor = data.anchor;
    let margin = data.margin;

    let (x, w) = compute_axis_geometry(
        source.loc.x,
        source.size.w,
        anchor.contains(Anchor::LEFT),
        anchor.contains(Anchor::RIGHT),
        margin.left,
        margin.right,
        data.size.w,
    );
    let (y, h) = compute_axis_geometry(
        source.loc.y,
        source.size.h,
        anchor.contains(Anchor::TOP),
        anchor.contains(Anchor::BOTTOM),
        margin.top,
        margin.bottom,
        data.size.h,
    );

    Rectangle::new((x, y).into(), (w, h).into())
}

fn compute_axis_geometry(
    origin: i32,
    span: i32,
    anchor_start: bool,
    anchor_end: bool,
    margin_start: i32,
    margin_end: i32,
    requested: i32,
) -> (i32, i32) {
    let span = span.max(0);
    if anchor_start && anchor_end {
        let avail = (span - margin_start - margin_end).max(0);
        if requested <= 0 {
            (origin + margin_start, avail)
        } else {
            let size = requested.min(avail);
            (origin + margin_start + (avail - size) / 2, size)
        }
    } else if anchor_start {
        let avail = (span - margin_start).max(0);
        let size = if requested <= 0 {
            avail / 2
        } else {
            requested.min(avail)
        };
        (origin + margin_start, size)
    } else if anchor_end {
        let avail = (span - margin_end).max(0);
        let size = if requested <= 0 {
            avail / 2
        } else {
            requested.min(avail)
        };
        (origin + span - margin_end - size, size)
    } else {
        let size = if requested <= 0 {
            span / 2
        } else {
            requested.min(span)
        };
        (origin + (span - size) / 2, size)
    }
}

/// Determine the exclusive edge for an `ExclusiveZone::Exclusive` surface per the
/// `zwlr_layer_surface_v1` spec (must be anchored to one edge, or one edge plus the two
/// perpendicular edges).
fn effective_exclusive_edge(data: &LayerSurfaceCachedState) -> Option<Anchor> {
    let anchor = data.anchor;
    if anchor == Anchor::TOP || anchor == (Anchor::TOP | Anchor::LEFT | Anchor::RIGHT) {
        Some(Anchor::TOP)
    } else if anchor == Anchor::BOTTOM || anchor == (Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT)
    {
        Some(Anchor::BOTTOM)
    } else if anchor == Anchor::LEFT || anchor == (Anchor::LEFT | Anchor::TOP | Anchor::BOTTOM) {
        Some(Anchor::LEFT)
    } else if anchor == Anchor::RIGHT || anchor == (Anchor::RIGHT | Anchor::TOP | Anchor::BOTTOM) {
        Some(Anchor::RIGHT)
    } else {
        None
    }
}

/// Resolve the target `(MonitorId, Output)` for a newly created layer surface.
fn resolve_layer_output(
    state: &LeafState,
    wl_output: Option<&WlOutput>,
) -> Option<(MonitorId, Output)> {
    if let Some(requested) = wl_output.and_then(Output::from_resource)
        && let Some((&mid, output)) = state.outputs.iter().find(|(_, out)| **out == requested)
    {
        return Some((mid, output.clone()));
    }

    if let Some(mid) = state.core.focused_monitor
        && let Some(output) = state.outputs.get(&mid)
    {
        return Some((mid, output.clone()));
    }

    state
        .outputs
        .iter()
        .next()
        .map(|(&mid, out)| (mid, out.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opposite_edge_anchor_with_nonzero_size_centers_and_keeps_size() {
        // Matches `tofi` with `anchor = center`, `width = 320`, `height = 480` on 1504x1003 logical.
        let (x, w) = compute_axis_geometry(0, 1504, true, true, 0, 0, 320);
        let (y, h) = compute_axis_geometry(0, 1003, true, true, 0, 0, 480);
        assert_eq!((w, h), (320, 480));
        assert_eq!((x, y), ((1504 - 320) / 2, (1003 - 480) / 2));
    }

    #[test]
    fn opposite_edge_anchor_with_zero_size_stretches_full_span() {
        // Matches `waybar` (width=0, LEFT|RIGHT) and `swaybg` (0x0, TOP|BOTTOM|LEFT|RIGHT).
        let (x, w) = compute_axis_geometry(0, 1504, true, true, 10, 10, 0);
        assert_eq!((x, w), (10, 1484));
    }
}
