//! `zwlr_layer_shell_v1` handler (`waybar`, `mako`, `wob`, `tofi`, `swaybg`).

use leaf_core::MonitorId;
use smithay::desktop::{self, LayerSurface as DesktopLayerSurface, PopupKind, WindowSurfaceType};
use smithay::output::Output;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor;
use smithay::wayland::shell::wlr_layer::{
    KeyboardInteractivity, Layer, LayerSurface, LayerSurfaceData, WlrLayerShellHandler,
    WlrLayerShellState,
};
use smithay::wayland::shell::xdg::PopupSurface;
use tracing::{debug, warn};

use crate::handlers::xdg_shell;
use crate::state::{LayerSurfaceMeta, LeafState};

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
        let cached = desktop_layer.cached_state();
        self.surface_topology_generation = self.surface_topology_generation.wrapping_add(1);
        self.layer_surface_to_monitor.insert(
            wl_surface.id(),
            LayerSurfaceMeta {
                monitor_id,
                keyboard_interactivity: cached.keyboard_interactivity,
                layer: cached.layer,
                has_committed_buffer: false,
            },
        );

        self.sync_surface_output(&wl_surface, Some(monitor_id));
    }

    fn layer_destroyed(&mut self, surface: LayerSurface) {
        let wl_surface = surface.wl_surface();
        let surface_id = wl_surface.id();
        let affected_meta = self.layer_surface_to_monitor.remove(&surface_id);
        self.unmapped_layer_surfaces.remove(&surface_id);

        if let Some(meta) = affected_meta
            && let Some(output) = self.outputs.get(&meta.monitor_id)
        {
            let mut map = desktop::layer_map_for_output(output);
            let found = map.layers().find(|l| l.wl_surface() == wl_surface).cloned();
            if let Some(layer) = found {
                map.unmap_layer(&layer);
            }
        }

        if self.focus_arbiter.exclusive_layer_surface.as_ref() == Some(wl_surface) {
            self.focus_arbiter.exclusive_layer_surface = None;
        }
        if self.focus_arbiter.on_demand_layer_surface.as_ref() == Some(wl_surface) {
            self.focus_arbiter.on_demand_layer_surface = None;
        }
        self.dismiss_popup_grabs_for_root(wl_surface);

        if let Some(meta) = affected_meta {
            self.sync_workarea_for_monitor(meta.monitor_id);
            self.request_layer_redraw(meta.monitor_id, meta.layer);
        }
        self.reevaluate_focus();
    }

    fn new_popup(&mut self, parent: LayerSurface, popup: PopupSurface) {
        self.surface_topology_generation = self.surface_topology_generation.wrapping_add(1);
        let positioner = popup.with_pending_state(|state| state.positioner);
        xdg_shell::constrain_popup_geometry(self, &popup, positioner);
        let popup_surface = popup.wl_surface().clone();
        let popup_id = popup_surface.id();
        match self.popups.track_popup(PopupKind::Xdg(popup)) {
            Ok(()) => {
                self.tracked_popups.insert(popup_id);
                let mid = self
                    .monitor_for_layer_surface(parent.wl_surface())
                    .or_else(|| self.monitor_for_surface(&popup_surface));
                if let Some(mid) = mid {
                    self.sync_surface_output(&popup_surface, Some(mid));
                }
            }
            Err(err) => {
                warn!("failed to track layer-shell xdg_popup: {err}");
            }
        }
    }
}

/// Handle `wl_surface.commit` for a mapped `wlr-layer-shell` surface on `monitor_id`.
///
/// Handles null-buffer unmap (`BufferCommit::Removed`), arranges the output's `LayerMap`,
/// sends the initial configure if not yet sent, pushes updated non-exclusive `workarea`
/// into `leaf-core` only when geometry changed, and re-evaluates keyboard focus only on
/// initial configure, unmap/re-map, or interactivity/layer change.
pub fn handle_surface_commit(
    state: &mut LeafState,
    surface: &WlSurface,
    monitor_id: MonitorId,
    buffer_commit: xdg_shell::BufferCommit,
    force_focus_reevaluate: bool,
) {
    let Some(output) = state.outputs.get(&monitor_id) else {
        return;
    };

    let initial_configure_sent = compositor::with_states(surface, |states| {
        states
            .data_map
            .get::<LayerSurfaceData>()
            .and_then(|data| data.lock().ok().map(|guard| guard.initial_configure_sent))
    })
    .unwrap_or(false);

    if initial_configure_sent && buffer_commit == xdg_shell::BufferCommit::Removed {
        let unmapped = {
            let mut map = desktop::layer_map_for_output(output);
            let found = map
                .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
                .cloned();
            if let Some(layer) = found {
                map.unmap_layer(&layer);
                map.arrange();
                Some(layer)
            } else {
                None
            }
        };
        if let Some(layer) = unmapped {
            let surface_id = surface.id();
            let removed_meta = state.layer_surface_to_monitor.remove(&surface_id);
            state
                .unmapped_layer_surfaces
                .insert(surface_id, (monitor_id, layer));
            if state.focus_arbiter.exclusive_layer_surface.as_ref() == Some(surface) {
                state.focus_arbiter.exclusive_layer_surface = None;
            }
            if state.focus_arbiter.on_demand_layer_surface.as_ref() == Some(surface) {
                state.focus_arbiter.on_demand_layer_surface = None;
            }
            state.dismiss_popup_grabs_for_root(surface);
            state.sync_workarea_for_monitor(monitor_id);
            state.reevaluate_focus();
            if !state.is_session_locked() {
                let effective_layer = removed_meta.map_or(Layer::Overlay, |meta| meta.layer);
                state.request_layer_redraw(monitor_id, effective_layer);
            }
        }
        return;
    }

    let (zone_or_geo_changed, cur_interactivity, cur_layer) = {
        let mut map = desktop::layer_map_for_output(output);
        let Some(layer) = map
            .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
            .cloned()
        else {
            return;
        };
        let prev_zone = map.non_exclusive_zone();
        let prev_geo = map.layer_geometry(&layer);
        map.arrange();
        let new_zone = map.non_exclusive_zone();
        let new_geo = map.layer_geometry(&layer);
        if !initial_configure_sent
            || (force_focus_reevaluate && buffer_commit == xdg_shell::BufferCommit::None)
        {
            layer.layer_surface().send_configure();
        }
        let cached = layer.cached_state();
        (
            prev_zone != new_zone || prev_geo != new_geo,
            cached.keyboard_interactivity,
            cached.layer,
        )
    };

    let (was_mapped, focus_meta_changed, prev_layer) = if let Some(meta) =
        state.layer_surface_to_monitor.get_mut(&surface.id())
    {
        let was_mapped = meta.has_committed_buffer;
        if buffer_commit == xdg_shell::BufferCommit::NewBuffer {
            meta.has_committed_buffer = true;
        }
        let prev = meta.layer;
        let changed = meta.keyboard_interactivity != cur_interactivity || meta.layer != cur_layer;
        meta.keyboard_interactivity = cur_interactivity;
        meta.layer = cur_layer;
        (was_mapped, changed, prev)
    } else {
        (false, true, cur_layer)
    };

    let newly_mapped_on_demand = !was_mapped
        && buffer_commit == xdg_shell::BufferCommit::NewBuffer
        && cur_interactivity == KeyboardInteractivity::OnDemand
        && !state.is_session_locked();
    if newly_mapped_on_demand {
        state.focus_arbiter.or_keyboard_focus_stack.clear();
        state.focus_arbiter.on_demand_layer_surface = Some(surface.clone());
    }

    if !initial_configure_sent || force_focus_reevaluate {
        state.sync_surface_output(surface, Some(monitor_id));
    }
    if !initial_configure_sent || force_focus_reevaluate || zone_or_geo_changed {
        state.sync_workarea_for_monitor(monitor_id);
    }
    if zone_or_geo_changed {
        xdg_shell::update_reactive_popups(state, surface);
    }
    if !initial_configure_sent
        || force_focus_reevaluate
        || focus_meta_changed
        || newly_mapped_on_demand
    {
        state.reevaluate_focus();
    }
    if !state.is_session_locked() {
        let effective_layer = if prev_layer == Layer::Overlay || cur_layer == Layer::Overlay {
            Layer::Overlay
        } else {
            cur_layer
        };
        state.request_layer_redraw(monitor_id, effective_layer);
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
