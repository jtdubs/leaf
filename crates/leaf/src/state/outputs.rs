//! Output registration, removal, geometry reconciliation, DPMS power, and layer workarea sync.

use std::collections::{BTreeMap, HashSet};

use leaf_core::{CoreEvent, MonitorId, Point, Rect, WindowId};
use leaf_ipc::{MonitorSnapshot, OutputModeSpec};
use smithay::desktop::{self, LayerMap, PopupManager};
use smithay::input::pointer::CursorImageStatus;
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::wayland_protocols_wlr::export_dmabuf::v1::server::zwlr_export_dmabuf_frame_v1::CancelReason;
use smithay::reexports::wayland_protocols_wlr::output_management::v1::server::zwlr_output_head_v1::AdaptiveSyncState;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::Transform;
use smithay::wayland::compositor::{self, SurfaceData, TraversalAction};
use smithay::wayland::fractional_scale;
use tracing::info;

use crate::backend::output_config::{self, ConnectorMode, DEFAULT_VIRTUAL_REFRESH_MHZ};
use crate::handlers::export_dmabuf;
use crate::handlers::gamma_control::GammaLut;
use crate::handlers::image_capture;
use crate::handlers::output_management::{self, OutputHeadState};
use crate::handlers::output_power;
use crate::handlers::screencopy;
use crate::handlers::xwayland;
use crate::input::pointer;
use crate::render::geometry;
use crate::state::{LeafState, SessionLockState, root_surface_of};

/// Default mode (`1920x1080@60Hz`) for newly created virtual outputs when neither CLI flags
/// nor a matching `output-virtual` KDL block specify a mode.
const DEFAULT_VIRTUAL_MODE: ConnectorMode = ConnectorMode {
    width: 1920,
    height: 1080,
    refresh_mhz: DEFAULT_VIRTUAL_REFRESH_MHZ,
    preferred: true,
};

/// Persistent runtime metadata for a dynamically created virtual output (`leafctl output create`).
///
/// Retained even while the virtual output is temporarily disabled (e.g. via `wlr-randr --off`,
/// `output-disable`, or `output-virtual ... { enabled #false }`) until explicitly destroyed via
/// `leafctl output destroy`.
#[derive(Debug, Clone)]
pub struct VirtualOutputRecord {
    pub name: String,
    /// Fallback mode used when neither `wlr-randr` nor `config.kdl` specifies a mode.
    pub default_mode: ConnectorMode,
    /// Fallback scale used when neither `wlr-randr` nor `config.kdl` specifies a scale.
    pub default_scale: f64,
    /// Fallback position used when neither `wlr-randr` nor `config.kdl` specifies a position.
    pub default_position: Option<(i32, i32)>,
    /// Active [`MonitorId`] while enabled (`None` while disabled).
    pub monitor_id: Option<MonitorId>,
    /// Current or last-active mode.
    pub mode: ConnectorMode,
    /// Current or last-active logical scale.
    pub scale: f64,
    /// Current or last-active transform.
    pub transform: Transform,
    /// Current or last-active global logical position.
    pub position: (i32, i32),
    /// Whether this virtual output is currently enabled and attached to `leaf-core`.
    pub enabled: bool,
}

#[must_use]
pub(crate) fn virtual_physical_properties() -> PhysicalProperties {
    PhysicalProperties {
        size: (0, 0).into(),
        subpixel: Subpixel::Unknown,
        make: "leaf".into(),
        model: "virtual".into(),
        serial_number: String::new(),
    }
}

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

    /// Return whether `name` (friendly `output-device` name, connector name, or virtual output
    /// name) is currently enabled, matching the reconciliation precedence:
    /// `output_enabled_overrides` > `wlr_output_overrides` > live head/monitor state >
    /// `config.kdl` > `true`.
    #[must_use]
    pub fn is_output_enabled(&self, name: &str) -> bool {
        let resolved = self
            .resolve_output_connector(name)
            .unwrap_or_else(|| name.to_string());
        let matched_dev = self.matched_device_name_for_connector(&resolved);

        if let Some(&enabled) = matched_dev
            .as_deref()
            .and_then(|dev| self.output_enabled_overrides.get(dev))
            .or_else(|| self.output_enabled_overrides.get(&resolved))
            .or_else(|| self.output_enabled_overrides.get(name))
        {
            return enabled;
        }
        if let Some(wlr) = self.wlr_output_overrides.get(&resolved) {
            return wlr.enabled;
        }
        if let Some(head) = self.output_management_state.head(&resolved) {
            return head.enabled;
        }
        if self
            .core
            .monitors
            .values()
            .any(|m| m.output_name == resolved)
            || self.active_mirrors.contains_key(&resolved)
        {
            return true;
        }
        let is_virtual = self.virtual_outputs.contains_key(&resolved);
        let cfg = if is_virtual {
            leaf_config::resolve_virtual_output_config(&self.config.outputs, &resolved)
        } else {
            leaf_config::resolve_output_config(
                &self.config.outputs,
                &resolved,
                None,
                None,
                None,
                false,
            )
            .or_else(|| {
                self.config
                    .outputs
                    .iter()
                    .find(|c| c.device_name() == Some(name))
            })
        };
        cfg.is_none_or(|c| c.enabled)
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

    /// Toggle the runtime enabled state of `name` (friendly device name, connector name, or
    /// virtual output name), returning the newly requested `enabled` state.
    pub fn toggle_output_enabled_override(&mut self, name: &str) -> bool {
        let next = !self.is_output_enabled(name);
        self.set_output_enabled_override(name, next);
        next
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
            false,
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
        is_virtual: bool,
    ) -> MonitorId {
        let make = output_config::non_empty_metadata(&physical_properties.make);
        let model = output_config::non_empty_metadata(&physical_properties.model);
        let serial = output_config::non_empty_metadata(&physical_properties.serial_number);
        let device_name = if is_virtual {
            None
        } else {
            leaf_config::resolve_output_config(
                &self.config.outputs,
                &name,
                make,
                model,
                serial,
                false,
            )
            .and_then(|cfg| cfg.device_name().map(str::to_string))
        };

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
        let (monitor_id, effects) = if is_virtual {
            self.core.on_virtual_monitor_added(name, geometry, geometry)
        } else {
            self.core
                .on_monitor_added_with_device(name, device_name, geometry, geometry)
        };
        self.outputs.insert(monitor_id, output);
        self.output_globals.insert(monitor_id, global_id);
        let output_name = self
            .outputs
            .get(&monitor_id)
            .map(Output::name)
            .unwrap_or_default();
        let refresh_mhz = u32::try_from(mode.refresh).unwrap_or(0);
        self.perf_metrics
            .ensure_output(monitor_id, &output_name, refresh_mhz);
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

    /// Return `true` if `name` is registered as a runtime virtual output (enabled or disabled).
    #[must_use]
    pub fn is_virtual_output(&self, name: &str) -> bool {
        self.virtual_outputs.contains_key(name)
    }

    /// Return `true` if `monitor_id` is currently an active runtime virtual output.
    #[must_use]
    pub fn is_virtual_monitor(&self, monitor_id: MonitorId) -> bool {
        self.core
            .monitors
            .get(monitor_id)
            .is_some_and(|m| m.is_virtual)
    }

    /// Return the [`MonitorId`]s of all currently enabled runtime virtual outputs.
    #[must_use]
    pub fn active_virtual_monitor_ids(&self) -> Vec<MonitorId> {
        self.virtual_outputs
            .values()
            .filter_map(|rec| rec.monitor_id)
            .collect()
    }

    /// Check whether `name` collides with any existing output (physical or virtual),
    /// `zwlr_output_manager_v1` head (including disabled physical outputs), or configured
    /// `output-device` friendly name.
    #[must_use]
    pub fn is_output_name_in_use(&self, name: &str) -> bool {
        self.virtual_outputs.contains_key(name)
            || self.outputs.values().any(|out| out.name() == name)
            || self.output_management_state.heads().contains_key(name)
            || self
                .config
                .outputs
                .iter()
                .any(|cfg| cfg.device_name() == Some(name))
    }

    /// Compute the default auto-placement X coordinate right of all currently active outputs
    /// (`max(x + w)`, or `0` if no outputs are attached).
    fn next_virtual_auto_position_x(&self) -> i32 {
        self.core
            .monitors
            .values()
            .map(|m| m.geometry.right())
            .max()
            .unwrap_or(0)
    }

    /// Create and attach a runtime virtual output synchronously, returning its [`MonitorSnapshot`]
    /// or a clear validation error.
    pub fn create_virtual_output(
        &mut self,
        name: Option<String>,
        mode: Option<OutputModeSpec>,
        scale: Option<f64>,
        position: Option<Point>,
    ) -> Result<MonitorSnapshot, String> {
        let resolved_name = match name {
            Some(raw) => {
                if raw.trim().is_empty() {
                    return Err("virtual output name must not be empty".to_string());
                }
                if self.virtual_outputs.contains_key(&raw)
                    || self.outputs.values().any(|out| out.name() == raw)
                    || self.output_management_state.heads().contains_key(&raw)
                {
                    return Err(format!("output '{raw}' already exists"));
                }
                if self
                    .config
                    .outputs
                    .iter()
                    .any(|cfg| cfg.device_name() == Some(raw.as_str()))
                {
                    return Err(format!(
                        "output name '{raw}' collides with a configured output-device name"
                    ));
                }
                raw
            }
            None => {
                let mut idx: u32 = 1;
                loop {
                    let candidate = format!("VIRTUAL-{idx}");
                    if !self.is_output_name_in_use(&candidate) {
                        break candidate;
                    }
                    idx = idx.saturating_add(1);
                }
            }
        };

        let explicit_mode = match mode {
            Some(spec) => {
                if spec.width == 0 || spec.height == 0 {
                    return Err(
                        "virtual output mode width and height must be greater than 0".to_string(),
                    );
                }
                let width = i32::try_from(spec.width)
                    .map_err(|_| format!("virtual output width {} out of range", spec.width))?;
                let height = i32::try_from(spec.height)
                    .map_err(|_| format!("virtual output height {} out of range", spec.height))?;
                let refresh_mhz = match spec.refresh_mhz {
                    Some(0) => {
                        return Err(
                            "virtual output refresh rate must be greater than 0".to_string()
                        );
                    }
                    Some(mhz) => i32::try_from(mhz)
                        .map_err(|_| format!("virtual output refresh rate {mhz} out of range"))?,
                    None => DEFAULT_VIRTUAL_REFRESH_MHZ,
                };
                Some(ConnectorMode {
                    width,
                    height,
                    refresh_mhz,
                    preferred: true,
                })
            }
            None => None,
        };

        let explicit_scale = match scale {
            Some(s) => {
                if !s.is_finite() || s <= 0.0 {
                    return Err(format!("invalid virtual output scale: {s}"));
                }
                Some(s)
            }
            None => None,
        };

        let explicit_position = position.map(|p| (p.x, p.y));

        // Precedence on creation: explicit flags > matching `output-virtual "<name>"` KDL > defaults.
        let cfg = leaf_config::resolve_virtual_output_config(&self.config.outputs, &resolved_name);
        let cfg_mode = cfg.and_then(|c| c.mode).and_then(|m| {
            let w = i32::try_from(m.width).ok()?;
            let h = i32::try_from(m.height).ok()?;
            let refresh = m.refresh_hz.map_or(DEFAULT_VIRTUAL_REFRESH_MHZ, |hz| {
                (hz * 1000.0).round() as i32
            });
            output_config::custom_virtual_mode(w, h, refresh).map(|mut cm| {
                cm.preferred = true;
                cm
            })
        });

        let resolved_mode = explicit_mode.or(cfg_mode).unwrap_or(DEFAULT_VIRTUAL_MODE);
        let resolved_scale = geometry::sanitize_scale(
            explicit_scale
                .or_else(|| cfg.and_then(|c| c.scale))
                .unwrap_or(1.0),
        );
        let resolved_transform = cfg.map_or(Transform::Normal, |c| {
            output_config::to_smithay_transform(c.transform)
        });
        let resolved_position = explicit_position
            .or_else(|| cfg.and_then(|c| c.position).map(|p| (p.x, p.y)))
            .unwrap_or_else(|| (self.next_virtual_auto_position_x(), 0));

        let monitor_id = self.add_output_without_head_sync(
            resolved_name.clone(),
            (resolved_mode.width, resolved_mode.height),
            resolved_mode.refresh_mhz,
            resolved_scale,
            resolved_position,
            resolved_transform,
            virtual_physical_properties(),
            true,
        );

        let record = VirtualOutputRecord {
            name: resolved_name.clone(),
            default_mode: explicit_mode.unwrap_or(DEFAULT_VIRTUAL_MODE),
            default_scale: explicit_scale.unwrap_or(1.0),
            default_position: explicit_position,
            monitor_id: Some(monitor_id),
            mode: resolved_mode,
            scale: resolved_scale,
            transform: resolved_transform,
            position: resolved_position,
            enabled: true,
        };
        self.virtual_outputs.insert(resolved_name.clone(), record);
        self.sync_virtual_output_heads();
        self.redraw_requested.insert(monitor_id);

        info!(
            output = %resolved_name,
            width = resolved_mode.width,
            height = resolved_mode.height,
            refresh_mhz = resolved_mode.refresh_mhz,
            scale = resolved_scale,
            pos_x = resolved_position.0,
            pos_y = resolved_position.1,
            "created runtime virtual output"
        );

        let mut snap = leaf_ipc::snapshot_monitors(&self.core)
            .into_iter()
            .find(|m| m.id == monitor_id)
            .ok_or_else(|| format!("failed to snapshot virtual output '{resolved_name}'"))?;
        snap.mirrors = self.mirrors_for_source(&snap.output_name);
        if let Some(output) = self.outputs.get(&monitor_id) {
            let props = output.physical_properties();
            snap.make = output_config::non_empty_metadata(&props.make).map(str::to_string);
            snap.model = output_config::non_empty_metadata(&props.model).map(str::to_string);
            snap.serial =
                output_config::non_empty_metadata(&props.serial_number).map(str::to_string);
        }
        Ok(snap)
    }

    /// Destroy a runtime virtual output by name, detaching it cleanly from `leaf-core`,
    /// removing its `wl_output` global and `zwlr_output_head_v1`, and failing/cancelling any
    /// pending capture requests.
    pub fn destroy_virtual_output(&mut self, name: &str) -> Result<(), String> {
        let Some(record) = self.virtual_outputs.remove(name) else {
            let is_known_physical = self.outputs.values().any(|out| out.name() == name)
                || self.output_management_state.heads().contains_key(name)
                || self.core.monitor_by_name(name).is_some();
            if is_known_physical {
                return Err(format!("cannot destroy non-virtual output '{name}'"));
            }
            return Err(format!("unknown output '{name}'"));
        };

        self.wlr_output_overrides.remove(name);
        self.output_enabled_overrides.remove(name);
        if let Some(mid) = record.monitor_id {
            self.redraw_requested.remove(&mid);
            self.remove_output_keep_head(mid);
        }
        output_management::on_non_udev_output_removed(self, name);
        info!(output = %name, "destroyed runtime virtual output");
        Ok(())
    }

    /// Reconcile all registered virtual outputs against `config.outputs` (`output-virtual`),
    /// `wlr_output_overrides`, and `output_enabled_overrides`.
    ///
    /// Called on live config reload (`output_config_dirty`) and from `DrmManager::reconcile_outputs_inner`.
    pub fn reconcile_virtual_outputs(&mut self) {
        if self.virtual_outputs.is_empty() {
            return;
        }

        struct PendingVirtual {
            name: String,
            enabled: bool,
            mode: ConnectorMode,
            scale: f64,
            transform: Transform,
            explicit_position: Option<(i32, i32)>,
            logical_size: (i32, i32),
        }

        let names: Vec<String> = self.virtual_outputs.keys().cloned().collect();
        let mut pending = Vec::with_capacity(names.len());

        for name in &names {
            let Some(rec) = self.virtual_outputs.get(name) else {
                continue;
            };
            let cfg = leaf_config::resolve_virtual_output_config(&self.config.outputs, name);
            let wlr = self.wlr_output_overrides.get(name);

            let enabled = self
                .output_enabled_overrides
                .get(name)
                .copied()
                .or_else(|| wlr.map(|o| o.enabled))
                .unwrap_or_else(|| cfg.is_none_or(|c| c.enabled));

            let wlr_mode = wlr
                .and_then(|o| o.mode)
                .and_then(|m| output_config::custom_virtual_mode(m.width, m.height, m.refresh_mhz));
            let cfg_mode = cfg.and_then(|c| c.mode).and_then(|m| {
                let w = i32::try_from(m.width).ok()?;
                let h = i32::try_from(m.height).ok()?;
                let refresh = m.refresh_hz.map_or(DEFAULT_VIRTUAL_REFRESH_MHZ, |hz| {
                    (hz * 1000.0).round() as i32
                });
                output_config::custom_virtual_mode(w, h, refresh)
            });
            let mode = wlr_mode.or(cfg_mode).unwrap_or(rec.default_mode);
            let scale = geometry::sanitize_scale(
                wlr.and_then(|o| o.scale)
                    .or_else(|| cfg.and_then(|c| c.scale))
                    .unwrap_or(rec.default_scale),
            );
            let transform = wlr.and_then(|o| o.transform).unwrap_or_else(|| {
                cfg.map_or(Transform::Normal, |c| {
                    output_config::to_smithay_transform(c.transform)
                })
            });
            let transformed_phys =
                output_config::transformed_physical_size((mode.width, mode.height), transform);
            let logical_size = geometry::logical_output_size(transformed_phys, scale);
            let explicit_position = wlr
                .and_then(|o| o.position)
                .or_else(|| cfg.and_then(|c| c.position).map(|p| (p.x, p.y)))
                .or(rec.default_position);

            pending.push(PendingVirtual {
                name: name.clone(),
                enabled,
                mode,
                scale,
                transform,
                explicit_position,
                logical_size,
            });
        }

        // Compute auto-position right edge from all active non-virtual monitors and explicitly
        // positioned enabled virtual outputs.
        let mut explicit_right_edge: Option<i32> = self
            .core
            .monitors
            .values()
            .filter(|m| !m.is_virtual)
            .map(|m| m.geometry.right())
            .max();
        for item in &pending {
            if item.enabled
                && let Some((px, _)) = item.explicit_position
            {
                let right = px + item.logical_size.0;
                explicit_right_edge = Some(match explicit_right_edge {
                    Some(cur) => cur.max(right),
                    None => right,
                });
            }
        }
        let mut next_x = explicit_right_edge.unwrap_or(0);

        for item in pending {
            let position = if !item.enabled {
                item.explicit_position.unwrap_or((0, 0))
            } else if let Some(pos) = item.explicit_position {
                pos
            } else {
                let pos = (next_x, 0);
                next_x += item.logical_size.0;
                pos
            };

            let current_mid = self
                .virtual_outputs
                .get(&item.name)
                .and_then(|r| r.monitor_id);

            match (item.enabled, current_mid) {
                (false, Some(mid)) => {
                    self.redraw_requested.remove(&mid);
                    self.remove_output_keep_head(mid);
                    if let Some(rec) = self.virtual_outputs.get_mut(&item.name) {
                        rec.monitor_id = None;
                        rec.enabled = false;
                        rec.mode = item.mode;
                        rec.scale = item.scale;
                        rec.transform = item.transform;
                        rec.position = position;
                    }
                }
                (false, None) => {
                    if let Some(rec) = self.virtual_outputs.get_mut(&item.name) {
                        rec.enabled = false;
                        rec.mode = item.mode;
                        rec.scale = item.scale;
                        rec.transform = item.transform;
                        rec.position = position;
                    }
                }
                (true, Some(mid)) => {
                    let changed = self.virtual_outputs.get(&item.name).is_some_and(|rec| {
                        rec.mode.width != item.mode.width
                            || rec.mode.height != item.mode.height
                            || rec.mode.refresh_mhz != item.mode.refresh_mhz
                            || (rec.scale - item.scale).abs() > 1e-6
                            || rec.transform != item.transform
                            || rec.position != position
                    });
                    if changed {
                        self.update_output_geometry_without_head_sync(
                            mid,
                            (item.mode.width, item.mode.height),
                            item.mode.refresh_mhz,
                            item.scale,
                            position,
                            item.transform,
                        );
                        self.redraw_requested.insert(mid);
                    }
                    if let Some(rec) = self.virtual_outputs.get_mut(&item.name) {
                        rec.enabled = true;
                        rec.mode = item.mode;
                        rec.scale = item.scale;
                        rec.transform = item.transform;
                        rec.position = position;
                    }
                }
                (true, None) => {
                    let mid = self.add_output_without_head_sync(
                        item.name.clone(),
                        (item.mode.width, item.mode.height),
                        item.mode.refresh_mhz,
                        item.scale,
                        position,
                        item.transform,
                        virtual_physical_properties(),
                        true,
                    );
                    self.redraw_requested.insert(mid);
                    if let Some(rec) = self.virtual_outputs.get_mut(&item.name) {
                        rec.monitor_id = Some(mid);
                        rec.enabled = true;
                        rec.mode = item.mode;
                        rec.scale = item.scale;
                        rec.transform = item.transform;
                        rec.position = position;
                    }
                }
            }
        }

        if !self.udev_backend_active {
            self.sync_virtual_output_heads();
        }
    }

    /// Build `zwlr_output_manager_v1` [`OutputHeadState`] entries for all registered virtual
    /// outputs (both enabled and disabled).
    #[must_use]
    pub fn build_virtual_output_heads(&self) -> BTreeMap<String, OutputHeadState> {
        let mut heads = BTreeMap::new();
        for (name, rec) in &self.virtual_outputs {
            let mut modes = vec![rec.default_mode];
            if !modes.iter().any(|m| {
                m.width == rec.mode.width
                    && m.height == rec.mode.height
                    && m.refresh_mhz == rec.mode.refresh_mhz
            }) {
                modes.push(rec.mode);
            }
            let current_mode = rec.enabled.then_some(rec.mode);
            heads.insert(
                name.clone(),
                OutputHeadState::from_properties(
                    name.clone(),
                    virtual_physical_properties(),
                    modes,
                    rec.enabled,
                    current_mode,
                    rec.position,
                    rec.transform,
                    rec.scale,
                    false,
                    AdaptiveSyncState::Disabled,
                ),
            );
        }
        heads
    }

    /// Merge all registered virtual output heads into `self.output_management_state` and broadcast
    /// incremental updates to bound `zwlr_output_manager_v1` clients.
    pub fn sync_virtual_output_heads(&mut self) {
        let mut heads = self.output_management_state.heads().clone();
        for (name, head) in self.build_virtual_output_heads() {
            heads.insert(name, head);
        }
        output_management::sync_heads(self, heads);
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
        self.redraw_requested.remove(&monitor_id);
        self.perf_metrics.remove_output(monitor_id);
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
