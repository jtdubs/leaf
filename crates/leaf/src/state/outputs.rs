//! Output registration, removal, geometry reconciliation, DPMS power, and layer workarea sync.

use std::collections::HashSet;

use leaf_core::{CoreEvent, MonitorId, Rect, WindowId};
use smithay::desktop::{self, LayerMap, PopupManager};
use smithay::input::pointer::CursorImageStatus;
use smithay::output::{Mode, Output, PhysicalProperties, Scale};
use smithay::reexports::wayland_protocols_wlr::export_dmabuf::v1::server::zwlr_export_dmabuf_frame_v1::CancelReason;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::Transform;
use smithay::wayland::compositor::{self, SurfaceData, TraversalAction};
use smithay::wayland::fractional_scale;

use crate::backend::output_config;
use crate::handlers::export_dmabuf;
use crate::handlers::gamma_control::GammaLut;
use crate::handlers::image_capture;
use crate::handlers::output_management;
use crate::handlers::output_power;
use crate::handlers::screencopy;
use crate::handlers::xwayland;
use crate::input::pointer;
use crate::state::{LeafState, SessionLockState, root_surface_of};

impl LeafState {
    /// Publish or update the hardware CRTC gamma LUT size for `monitor_id`.
    pub fn set_output_gamma_size(&mut self, monitor_id: MonitorId, gamma_size: u32) {
        self.gamma_control_state
            .set_output_gamma_size(monitor_id, gamma_size);
    }

    /// Return the hardware CRTC gamma LUT size for `monitor_id` (`0` if unsupported).
    #[must_use]
    pub fn output_gamma_size(&self, monitor_id: MonitorId) -> u32 {
        self.gamma_control_state.gamma_size(monitor_id)
    }

    /// Return the active custom gamma LUT for `monitor_id`, or `None` if at linear identity.
    #[must_use]
    pub fn output_gamma_lut(&self, monitor_id: MonitorId) -> Option<&GammaLut> {
        self.gamma_control_state.active_lut(monitor_id)
    }

    /// Return the effective gamma LUT to upload for `monitor_id` (custom LUT or linear identity),
    /// or `None` if `gamma_size == 0`.
    #[must_use]
    pub fn effective_gamma_lut(&self, monitor_id: MonitorId) -> Option<GammaLut> {
        self.gamma_control_state.effective_lut(monitor_id)
    }

    /// Whether any output has a pending gamma LUT update or identity reset for the backend.
    #[must_use]
    pub fn has_dirty_gamma(&self) -> bool {
        self.gamma_control_state.has_dirty()
    }

    /// Whether `monitor_id` has a pending gamma LUT update or identity reset.
    #[must_use]
    pub fn is_gamma_dirty(&self, monitor_id: MonitorId) -> bool {
        self.gamma_control_state.is_dirty(monitor_id)
    }

    /// Mark `monitor_id` as requiring a hardware gamma LUT upload (if `gamma_size > 0`).
    pub fn mark_gamma_dirty(&mut self, monitor_id: MonitorId) {
        self.gamma_control_state.mark_dirty(monitor_id);
    }

    /// Drain all monitor IDs with pending gamma LUT updates.
    pub fn take_dirty_gamma_monitors(&mut self) -> HashSet<MonitorId> {
        self.gamma_control_state.take_dirty()
    }

    /// Set the DPMS power mode (`On` / `Off`) for an active output by name, broadcasting the
    /// updated mode to all bound `zwlr_output_power_v1` clients and flagging backend DPMS
    /// reconciliation.
    ///
    /// Returns `false` if no active output with `output_name` exists.
    pub fn set_output_power(&mut self, output_name: &str, powered_on: bool) -> bool {
        let monitor_id = self
            .outputs
            .iter()
            .find(|(_, out)| out.name() == output_name)
            .map(|(&mid, _)| mid);
        let Some(monitor_id) = monitor_id else {
            return false;
        };

        let prev = self.is_output_powered_on(output_name);
        self.output_power_modes
            .insert(output_name.to_string(), powered_on);
        if prev != powered_on {
            self.output_power_dirty = true;
            if powered_on {
                self.redraw_requested.insert(monitor_id);
            }
            self.update_idle_inhibit_state();
            self.reconcile_suspended_states();
        }
        output_power::broadcast_output_power_mode(self, output_name, powered_on);
        true
    }

    /// Return the sorted list of connector names currently mirroring `source_name`.
    #[must_use]
    pub fn mirrors_for_source(&self, source_name: &str) -> Vec<String> {
        let mut mirrors: Vec<String> = self
            .active_mirrors
            .iter()
            .filter(|&(_, source)| source == source_name)
            .map(|(mirror, _)| mirror.clone())
            .collect();
        mirrors.sort();
        mirrors
    }

    /// Resolve the active independent [`MonitorId`] for an output reference (`output-device`
    /// friendly name first, falling back to connector name), if connected.
    #[must_use]
    pub fn monitor_id_by_name(&self, output_name: &str) -> Option<MonitorId> {
        self.core.monitor_by_name(output_name)
    }

    /// Resolve an output reference (`output-device` friendly name first, falling back to
    /// connector name) to the live connector name of a connected output.
    #[must_use]
    pub fn resolve_output_connector(&self, name: &str) -> Option<String> {
        if let Some(mid) = self.core.monitor_by_name(name)
            && let Some(mon) = self.core.monitors.get(mid)
        {
            return Some(mon.output_name.clone());
        }
        // Also check non-independent heads (e.g. mirrored or currently disabled outputs)
        // in `output_management_state.heads`.
        for (connector, head) in self.output_management_state.heads() {
            let cfg = leaf_config::resolve_output_config(
                &self.config.outputs,
                connector,
                head.make.as_deref(),
                head.model.as_deref(),
                head.serial_number.as_deref(),
                false,
            );
            if cfg.and_then(|c| c.device_name()) == Some(name) {
                return Some(connector.clone());
            }
        }
        self.output_management_state
            .heads()
            .contains_key(name)
            .then(|| name.to_string())
    }

    /// Return the matched `output-device` friendly name for `connector`, if any.
    #[must_use]
    pub fn matched_device_name_for_connector(&self, connector: &str) -> Option<String> {
        if let Some(mon) = self
            .core
            .monitors
            .values()
            .find(|m| m.output_name == connector)
        {
            return mon.device_name.clone();
        }
        if let Some(head) = self.output_management_state.heads().get(connector) {
            return leaf_config::resolve_output_config(
                &self.config.outputs,
                connector,
                head.make.as_deref(),
                head.model.as_deref(),
                head.serial_number.as_deref(),
                false,
            )
            .and_then(|c| c.device_name().map(str::to_string));
        }
        None
    }

    /// Clear `connector` and any matched `output-device` alias from `output_enabled_overrides`.
    pub fn clear_output_enabled_override(&mut self, connector: &str) {
        self.output_enabled_overrides.remove(connector);
        if let Some(dev) = self.matched_device_name_for_connector(connector) {
            self.output_enabled_overrides.remove(&dev);
        }
    }

    /// Set a runtime `output-enable` / `output-disable` override for `name` (friendly device name
    /// or connector name), clearing any conflicting alias so device and connector commands never
    /// shadow each other.
    pub fn set_output_enabled_override(&mut self, name: &str, enabled: bool) {
        let resolved = self
            .resolve_output_connector(name)
            .unwrap_or_else(|| name.to_string());
        self.clear_output_enabled_override(&resolved);
        self.output_enabled_overrides.remove(name);
        self.output_enabled_overrides.insert(resolved, enabled);
        self.output_config_dirty = true;
    }

    /// Re-evaluate matched `output-device` friendly names for all connected monitors against the
    /// current `self.config.outputs` (e.g. after live config reload).
    pub fn sync_output_device_names(&mut self) {
        let updates: Vec<(MonitorId, Option<String>)> = self
            .outputs
            .iter()
            .map(|(&mid, output)| {
                let props = output.physical_properties();
                let make = output_config::non_empty_metadata(&props.make);
                let model = output_config::non_empty_metadata(&props.model);
                let serial = output_config::non_empty_metadata(&props.serial_number);
                let is_virtual = self.core.monitors.get(mid).is_some_and(|m| m.is_virtual);
                let device_name = leaf_config::resolve_output_config(
                    &self.config.outputs,
                    &output.name(),
                    make,
                    model,
                    serial,
                    is_virtual,
                )
                .and_then(|cfg| cfg.device_name().map(str::to_string));
                (mid, device_name)
            })
            .collect();
        for (mid, device_name) in updates {
            self.core.set_monitor_device_name(mid, device_name);
        }
    }

    /// Register a Wayland output (`wl_output` global) and connect it in `leaf-core`.
    #[allow(clippy::too_many_arguments)]
    pub fn add_output(
        &mut self,
        name: String,
        physical_size: (i32, i32),
        refresh_mhz: i32,
        scale: f64,
        position: (i32, i32),
        transform: Transform,
        physical_properties: PhysicalProperties,
    ) -> MonitorId {
        let monitor_id = self.add_output_without_head_sync(
            name.clone(),
            physical_size,
            refresh_mhz,
            scale,
            position,
            transform,
            physical_properties.clone(),
        );
        if !self.udev_backend_active {
            output_management::on_non_udev_output_added(
                self,
                name,
                physical_size,
                refresh_mhz,
                scale,
                position,
                transform,
                physical_properties,
            );
        }
        monitor_id
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn add_output_without_head_sync(
        &mut self,
        name: String,
        physical_size: (i32, i32),
        refresh_mhz: i32,
        scale: f64,
        position: (i32, i32),
        transform: Transform,
        physical_properties: PhysicalProperties,
    ) -> MonitorId {
        let make = output_config::non_empty_metadata(&physical_properties.make);
        let model = output_config::non_empty_metadata(&physical_properties.model);
        let serial = output_config::non_empty_metadata(&physical_properties.serial_number);
        let device_name = leaf_config::resolve_output_config(
            &self.config.outputs,
            &name,
            make,
            model,
            serial,
            false,
        )
        .and_then(|cfg| cfg.device_name().map(str::to_string));

        let output = Output::new(name.clone(), physical_properties);
        let mode = Mode {
            size: (physical_size.0.max(1), physical_size.1.max(1)).into(),
            refresh: refresh_mhz.max(1),
        };
        output.change_current_state(
            Some(mode),
            Some(transform),
            Some(Scale::Fractional(scale)),
            Some(position.into()),
        );
        output.set_preferred(mode);
        let global_id = output.create_global::<Self>(&self.display_handle);

        let transformed_phys = output_config::transformed_physical_size(physical_size, transform);
        let (logical_w, logical_h) = Self::logical_output_size(transformed_phys, scale);
        let geometry = Rect::new(position.0, position.1, logical_w, logical_h);

        self.output_power_modes.insert(name.clone(), true);
        let (monitor_id, effects) =
            self.core
                .on_monitor_added_with_device(name, device_name, geometry, geometry);
        self.outputs.insert(monitor_id, output);
        self.output_globals.insert(monitor_id, global_id);
        self.execute_effects(effects);
        if self.is_session_locked() {
            // New output has no lock surface yet; ensure it renders opaque black immediately.
            self.redraw_requested.insert(monitor_id);
            self.reevaluate_focus();
        }
        xwayland::sync_xwayland_scale_and_dpi(self, false);
        xwayland::sync_xwayland_primary_output(self);
        monitor_id
    }

    /// Disconnect a Wayland output (removing its `wl_output` global) and detach it from `leaf-core`.
    pub fn remove_output(&mut self, monitor_id: MonitorId) -> bool {
        let output_name = self.outputs.get(&monitor_id).map(Output::name);
        let removed = self.remove_output_keep_head(monitor_id);
        if removed
            && !self.udev_backend_active
            && let Some(name) = output_name
        {
            output_management::on_non_udev_output_removed(self, &name);
        }
        removed
    }

    /// Remove a Wayland output and `leaf-core` monitor while leaving its `zwlr_output_head_v1`
    /// tracked (used when a head is disabled rather than physically unplugged).
    pub(crate) fn remove_output_keep_head(&mut self, monitor_id: MonitorId) -> bool {
        let removed_output = self.outputs.remove(&monitor_id);
        if let Some(global_id) = self.output_globals.remove(&monitor_id) {
            self.display_handle.remove_global::<Self>(global_id);
        }
        let Some(output) = removed_output else {
            return false;
        };
        let output_name = output.name();
        self.output_power_modes.remove(&output_name);
        output_power::notify_output_power_removed(self, &output_name);
        self.gamma_control_state.notify_output_removed(monitor_id);
        screencopy::fail_pending_screencopies(self, monitor_id);
        image_capture::stop_sessions_for_output(self, monitor_id);
        export_dmabuf::cancel_pending_for_output(self, monitor_id, CancelReason::Permanent);
        if let SessionLockState::Locked { surfaces, .. } = &mut self.session_lock {
            surfaces.remove(&output);
        }
        {
            let map = desktop::layer_map_for_output(&output);
            for layer in map.layers() {
                layer.layer_surface().send_close();
            }
        }
        self.layer_surface_to_monitor
            .retain(|_, meta| meta.monitor_id != monitor_id);
        self.unmapped_layer_surfaces.retain(|_, (mid, layer)| {
            if *mid == monitor_id {
                layer.layer_surface().send_close();
                false
            } else {
                true
            }
        });
        self.window_synced_output
            .retain(|_, (mid, _, _)| *mid != Some(monitor_id));
        pointer::cancel_geometry_dependent_grab_for_monitor(self, monitor_id);
        self.apply_core_event(CoreEvent::MonitorRemoved { monitor_id });
        pointer::cancel_grab_if_invalidated(self);
        self.pointer.location = pointer::clamp_pointer_to_outputs(self, self.pointer.location);
        xwayland::sync_xwayland_scale_and_dpi(self, false);
        self.reevaluate_focus();
        xwayland::sync_xwayland_primary_output(self);
        true
    }

    /// Update an existing output's mode, refresh rate, scale, position, or transform and
    /// re-configure its workspace, mapped layer-shell surfaces, and active lock surface.
    #[allow(clippy::too_many_arguments)]
    pub fn update_output_geometry(
        &mut self,
        monitor_id: MonitorId,
        physical_size: (i32, i32),
        refresh_mhz: i32,
        scale: f64,
        position: (i32, i32),
        transform: Transform,
    ) {
        let output_name = self.outputs.get(&monitor_id).map(Output::name);
        self.update_output_geometry_without_head_sync(
            monitor_id,
            physical_size,
            refresh_mhz,
            scale,
            position,
            transform,
        );
        if !self.udev_backend_active
            && let Some(name) = output_name
        {
            output_management::on_non_udev_output_updated(
                self,
                &name,
                physical_size,
                refresh_mhz,
                scale,
                position,
                transform,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update_output_geometry_without_head_sync(
        &mut self,
        monitor_id: MonitorId,
        physical_size: (i32, i32),
        refresh_mhz: i32,
        scale: f64,
        position: (i32, i32),
        transform: Transform,
    ) {
        let prev_mode_size = self
            .outputs
            .get(&monitor_id)
            .and_then(|out| out.current_mode().map(|m| m.size));
        let prev_scale_and_transform = self.outputs.get(&monitor_id).map(|out| {
            (
                out.current_scale().fractional_scale().to_bits(),
                out.current_transform(),
            )
        });
        let new_mode_size = (physical_size.0.max(1), physical_size.1.max(1)).into();
        if let Some(output) = self.outputs.get(&monitor_id) {
            let mode = Mode {
                size: new_mode_size,
                refresh: refresh_mhz.max(1),
            };
            output.change_current_state(
                Some(mode),
                Some(transform),
                Some(Scale::Fractional(scale)),
                Some(position.into()),
            );
            output.set_preferred(mode);
        }
        if prev_mode_size != Some(new_mode_size) {
            image_capture::refresh_output_constraints(self, monitor_id);
            export_dmabuf::cancel_pending_for_output(self, monitor_id, CancelReason::Resizing);
        }
        let transformed_phys = output_config::transformed_physical_size(physical_size, transform);
        let (logical_w, logical_h) = Self::logical_output_size(transformed_phys, scale);
        let geometry = Rect::new(position.0, position.1, logical_w, logical_h);
        let (workarea, layer_surfaces) = self
            .outputs
            .get(&monitor_id)
            .map(|output| {
                let mut map = desktop::layer_map_for_output(output);
                map.arrange();
                let surfaces: Vec<WlSurface> =
                    map.layers().map(|l| l.wl_surface().clone()).collect();
                (compute_workarea_from_layer_map(&map, geometry), surfaces)
            })
            .unwrap_or((geometry, Vec::new()));
        for surface in &layer_surfaces {
            self.sync_surface_output(surface, Some(monitor_id));
        }
        let lock_surface = self
            .outputs
            .get(&monitor_id)
            .and_then(|out| self.lock_surface_for_output(out))
            .cloned();
        if let Some(lock_surface) = lock_surface {
            lock_surface.with_pending_state(|state| {
                state.size = Some((logical_w.max(1) as u32, logical_h.max(1) as u32).into());
            });
            lock_surface.send_configure();
            self.sync_surface_output(lock_surface.wl_surface(), Some(monitor_id));
        }
        let effects = self.core.apply_event(CoreEvent::MonitorGeometryChanged {
            monitor_id,
            geometry,
            workarea,
        });
        self.execute_effects(effects);
        pointer::cancel_geometry_dependent_grab_for_monitor(self, monitor_id);
        self.pointer.location = pointer::clamp_pointer_to_outputs(self, self.pointer.location);

        let scale_or_transform_changed =
            prev_scale_and_transform != Some((scale.to_bits(), transform));
        if scale_or_transform_changed {
            let sync_key = (Some(monitor_id), scale.to_bits(), transform);
            let windows_on_monitor: Vec<(WindowId, WlSurface)> = self
                .mapped_windows
                .iter()
                .filter_map(|(&wid, win)| {
                    (self.core.monitor_for_window(wid) == Some(monitor_id))
                        .then(|| win.wl_surface().map(|s| (wid, s)))
                        .flatten()
                })
                .collect();
            for (wid, surface) in windows_on_monitor {
                if self.window_synced_output.get(&wid) != Some(&sync_key) {
                    self.sync_surface_output(&surface, Some(monitor_id));
                    self.window_synced_output.insert(wid, sync_key);
                }
            }
            if let CursorImageStatus::Surface(ref cursor_surface) = self.client_cursor_status
                && pointer::monitor_at(self, self.pointer.location) == Some(monitor_id)
            {
                self.sync_surface_output(cursor_surface, Some(monitor_id));
            }
            if let Some(ref dnd_icon) = self.dnd_icon
                && pointer::monitor_at(self, self.pointer.location) == Some(monitor_id)
            {
                self.sync_surface_output(&dnd_icon.surface, Some(monitor_id));
            }
            xwayland::sync_xwayland_scale_and_dpi(self, false);
        }

        self.reevaluate_focus();
    }

    /// Push the current non-exclusive `workarea` from `layer_map_for_output` into `leaf-core`
    /// if it changed since the last arrangement.
    pub fn sync_workarea_for_monitor(&mut self, monitor_id: MonitorId) {
        let Some(monitor) = self.core.monitors.get(monitor_id) else {
            return;
        };
        let geometry = monitor.geometry;
        let current_workarea = monitor.workarea;
        let Some(output) = self.outputs.get(&monitor_id) else {
            return;
        };
        let new_workarea = {
            let map = desktop::layer_map_for_output(output);
            compute_workarea_from_layer_map(&map, geometry)
        };
        if new_workarea != current_workarea {
            let effects = self.core.apply_event(CoreEvent::MonitorGeometryChanged {
                monitor_id,
                geometry,
                workarea: new_workarea,
            });
            self.execute_effects(effects);
        }
    }

    /// Look up the [`MonitorId`] hosting a `wlr-layer-shell` surface (or its popup/subsurface)
    /// in O(1) via `layer_surface_to_monitor`.
    #[must_use]
    pub fn monitor_for_layer_surface(&self, surface: &WlSurface) -> Option<MonitorId> {
        if let Some(meta) = self.layer_surface_to_monitor.get(&surface.id()) {
            return Some(meta.monitor_id);
        }
        if compositor::get_parent(surface).is_some() {
            let root = root_surface_of(surface);
            if let Some(meta) = self.layer_surface_to_monitor.get(&root.id()) {
                return Some(meta.monitor_id);
            }
        }
        if self.has_active_popups()
            && let Some(popup) = self.popups.find_popup(surface)
            && let Ok(popup_root) = desktop::find_popup_root_surface(&popup)
            && let Some(meta) = self.layer_surface_to_monitor.get(&popup_root.id())
        {
            return Some(meta.monitor_id);
        }
        None
    }

    /// Resolve the host [`MonitorId`] for any Wayland surface (toplevel window, lock surface,
    /// layer surface, `xdg_popup`, subsurface, or client cursor surface).
    #[must_use]
    pub fn monitor_for_surface(&self, surface: &WlSurface) -> Option<MonitorId> {
        let root = root_surface_of(surface);
        if let Some(&wid) = self.surface_to_window.get(&root.id()) {
            return self.core.monitor_for_window(wid);
        }
        if let Some(mid) = self.monitor_for_lock_surface(&root) {
            return Some(mid);
        }
        if let Some(mid) = self.monitor_for_layer_surface(&root) {
            return Some(mid);
        }
        if self.has_active_popups()
            && let Some(popup) = self.popups.find_popup(&root)
            && let Ok(popup_root) = desktop::find_popup_root_surface(&popup)
        {
            if let Some(&wid) = self.surface_to_window.get(&popup_root.id()) {
                return self.core.monitor_for_window(wid);
            }
            if let Some(mid) = self.monitor_for_layer_surface(&popup_root) {
                return Some(mid);
            }
            if let Some(mid) = self.monitor_for_lock_surface(&popup_root) {
                return Some(mid);
            }
        }
        if !self.ime_popups.is_empty()
            && let Some(popup) = self
                .ime_popups
                .iter()
                .find(|p| p.alive() && p.wl_surface() == &root)
            && let Some(parent) = popup.get_parent()
        {
            return self.monitor_for_surface(&parent.surface);
        }
        let is_cursor_or_dnd_surface = matches!(
            &self.client_cursor_status,
            CursorImageStatus::Surface(s) if s == surface || s == &root
        ) || matches!(
            &self.cursor_status,
            CursorImageStatus::Surface(s) if s == surface || s == &root
        ) || self
            .dnd_icon
            .as_ref()
            .is_some_and(|icon| &icon.surface == surface || icon.surface == root);
        if is_cursor_or_dnd_surface {
            return pointer::monitor_at(self, self.pointer.location)
                .or(self.pointer.last_cursor_monitor);
        }
        None
    }

    fn sync_single_surface_output(
        &self,
        surface: &WlSurface,
        states: &SurfaceData,
        monitor_id: Option<MonitorId>,
    ) {
        for (&mid, output) in &self.outputs {
            if Some(mid) == monitor_id {
                output.enter(surface);
                let scale = output.current_scale();
                fractional_scale::with_fractional_scale(states, |fs| {
                    fs.set_preferred_scale(scale.fractional_scale());
                });
                compositor::send_surface_state(
                    surface,
                    states,
                    scale.integer_scale(),
                    output.current_transform(),
                );
            } else {
                output.leave(surface);
            }
        }
    }

    fn sync_surface_tree_output(&self, root: &WlSurface, monitor_id: Option<MonitorId>) {
        compositor::with_surface_tree_downward(
            root,
            (),
            |_, _, &()| TraversalAction::DoChildren(()),
            |surface, states, &()| {
                self.sync_single_surface_output(surface, states, monitor_id);
            },
            |_, _, &()| true,
        );
    }

    /// Update `wl_surface.enter`/`leave`, `wp_fractional_scale_v1`, and `wl_surface` v6
    /// preferred buffer scale/transform for `surface`, its subsurface tree, and any tracked
    /// `xdg_popup`s or IME popups rooted at `surface`.
    pub fn sync_surface_output(&self, surface: &WlSurface, monitor_id: Option<MonitorId>) {
        self.sync_surface_tree_output(surface, monitor_id);
        if self.has_active_popups() {
            for (popup, _) in PopupManager::popups_for_surface(surface) {
                self.sync_surface_tree_output(popup.wl_surface(), monitor_id);
            }
        }
        if !self.ime_popups.is_empty() {
            for popup in &self.ime_popups {
                if popup.alive()
                    && popup
                        .get_parent()
                        .is_some_and(|parent| &parent.surface == surface)
                {
                    self.sync_surface_tree_output(popup.wl_surface(), monitor_id);
                }
            }
        }
    }
}

/// Convert a Smithay `LayerMap`'s output-local `non_exclusive_zone()` into global logical
/// `workarea` coordinates clamped inside `monitor_geometry`.
fn compute_workarea_from_layer_map(map: &LayerMap, monitor_geometry: Rect) -> Rect {
    if map.layers().next().is_none() {
        return monitor_geometry;
    }
    let zone = map.non_exclusive_zone();
    let x = (monitor_geometry.x + zone.loc.x).clamp(monitor_geometry.x, monitor_geometry.right());
    let y = (monitor_geometry.y + zone.loc.y).clamp(monitor_geometry.y, monitor_geometry.bottom());
    let right = (monitor_geometry.x + zone.loc.x + zone.size.w).clamp(x, monitor_geometry.right());
    let bottom =
        (monitor_geometry.y + zone.loc.y + zone.size.h).clamp(y, monitor_geometry.bottom());
    Rect::new(x, y, (right - x).max(1), (bottom - y).max(1))
}
