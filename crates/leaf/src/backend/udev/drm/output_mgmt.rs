//! `zwlr_output_manager_v1` head synchronization and atomic DRM configuration validation/rollback.

use std::collections::{BTreeMap, HashMap};
use std::mem;

use leaf_config::VrrMode;
use smithay::backend::drm::DrmNode;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::Transform;
use tracing::{info, warn};

use crate::backend::output_config::{
    self, ActiveOutputSnapshot, ConnectorMode, RuntimeOutputOverride,
};
use crate::handlers::output_management::{self, OutputHeadState, PendingOutputConfig};
use crate::state::LeafState;

use super::DrmManager;
use super::connector::{ScannedConnector, assign_crtcs_with_reserved, find_matching_drm_mode};

impl DrmManager {
    /// Build the complete `zwlr_output_manager_v1` head table from all connected DRM connectors
    /// (both enabled and disabled) and broadcast incremental updates + `done` to clients.
    pub fn sync_output_management_heads(&self, state: &mut LeafState) {
        let mut active_by_name: HashMap<&str, (ActiveOutputSnapshot, bool, VrrMode)> =
            HashMap::new();
        for gpu in self.devices.values() {
            for surface in gpu.surfaces.values() {
                active_by_name.insert(
                    surface.connector_name.as_str(),
                    (
                        surface.snapshot.clone(),
                        surface.vrr.is_capable(),
                        surface.vrr.mode,
                    ),
                );
            }
        }

        let mut heads = BTreeMap::new();
        for gpu in self.devices.values() {
            for (name, conn) in &gpu.scanned_connectors {
                if conn.non_desktop || conn.modes.is_empty() {
                    continue;
                }
                let modes: Vec<ConnectorMode> = conn.modes.iter().map(|(cm, _)| *cm).collect();
                let (enabled, current_mode, position, transform, scale, vrr_capable, adaptive_sync) =
                    if let Some((snap, vrr_capable, vrr_mode)) = active_by_name.get(name.as_str()) {
                        (
                            true,
                            Some(snap.mode),
                            snap.position,
                            snap.transform,
                            snap.scale,
                            *vrr_capable,
                            output_management::vrr_mode_to_adaptive_sync(*vrr_capable, *vrr_mode),
                        )
                    } else {
                        let effective_vrr = output_config::resolve_output_vrr(
                            name,
                            output_config::non_empty_metadata(&conn.physical_properties.make),
                            output_config::non_empty_metadata(&conn.physical_properties.model),
                            output_config::non_empty_metadata(
                                &conn.physical_properties.serial_number,
                            ),
                            &state.config.outputs,
                            &state.wlr_output_overrides,
                        );
                        (
                            false,
                            None,
                            (0, 0),
                            Transform::Normal,
                            1.0,
                            conn.vrr_capable,
                            output_management::vrr_mode_to_adaptive_sync(
                                conn.vrr_capable,
                                effective_vrr,
                            ),
                        )
                    };
                heads.insert(
                    name.clone(),
                    OutputHeadState::from_properties(
                        name.clone(),
                        conn.physical_properties.clone(),
                        modes,
                        enabled,
                        current_mode,
                        position,
                        transform,
                        scale,
                        vrr_capable,
                        adaptive_sync,
                    ),
                );
            }
        }

        // Merge runtime virtual output heads so DRM hotplug/reload never wipes them.
        for (name, head) in state.build_virtual_output_heads() {
            heads.entry(name).or_insert(head);
        }

        output_management::sync_heads(state, heads);
    }

    /// Validate and execute any queued `zwlr_output_configuration_v1` `test` or `apply` requests
    /// atomically against live DRM connectors, CRTCs, and runtime virtual outputs.
    pub fn process_pending_output_configs(&mut self, state: &mut LeafState) {
        if state.pending_output_configs.is_empty() {
            return;
        }
        let pending = mem::take(&mut state.pending_output_configs);
        for req in pending {
            self.handle_pending_output_config(state, req);
        }
    }

    fn handle_pending_output_config(&mut self, state: &mut LeafState, req: PendingOutputConfig) {
        if !req.config.is_alive() {
            return;
        }
        if req.serial != state.output_management_state.serial() {
            req.config.cancelled();
            return;
        }

        // Partition physical DRM heads from runtime virtual heads:
        // - Physical heads require matching DRM connector modes, VRR capability, and feasible CRTCs.
        // - Virtual heads accept any valid custom mode (`w > 0, h > 0, refresh > 0`) and reject VRR.
        let mut requested_per_gpu: HashMap<DrmNode, Vec<&ScannedConnector>> = HashMap::new();
        for head in &req.heads {
            if !head.enabled {
                continue;
            }
            let Some(target_mode) = head.mode else {
                req.config.failed();
                return;
            };
            if state.is_virtual_output(&head.name) {
                if target_mode.width <= 0
                    || target_mode.height <= 0
                    || target_mode.refresh_mhz <= 0
                    || head.adaptive_sync == Some(true)
                {
                    req.config.failed();
                    return;
                }
                continue;
            }
            let found = self.devices.iter().find_map(|(&node, gpu)| {
                gpu.scanned_connectors
                    .get(&head.name)
                    .filter(|conn| !conn.non_desktop)
                    .map(|conn| (node, conn))
            });
            let Some((node, conn)) = found else {
                req.config.cancelled();
                return;
            };
            if find_matching_drm_mode(&conn.modes, target_mode).is_none() {
                req.config.failed();
                return;
            }
            if head.adaptive_sync == Some(true) {
                let live_vrr_capable = self
                    .devices
                    .get(&node)
                    .and_then(|gpu| {
                        gpu.surfaces
                            .values()
                            .find(|s| s.connector_name == head.name)
                            .map(|s| s.vrr.is_capable())
                    })
                    .unwrap_or(conn.vrr_capable);
                if !live_vrr_capable {
                    req.config.failed();
                    return;
                }
            }
            requested_per_gpu.entry(node).or_default().push(conn);
        }

        for (&node, conns) in &requested_per_gpu {
            let reserved = state.leased_crtcs_for_node(node);
            if assign_crtcs_with_reserved(conns, &reserved).is_none() {
                warn!("rejecting zwlr_output_configuration_v1: insufficient CRTCs");
                req.config.failed();
                return;
            }
        }

        if !req.is_apply {
            req.config.succeeded();
            return;
        }

        // Snapshot previous overrides so we can roll back atomically if DRM enable fails.
        let prev_wlr_overrides = state.wlr_output_overrides.clone();
        let prev_enabled_overrides = state.output_enabled_overrides.clone();

        for head in &req.heads {
            let vrr = match head.adaptive_sync {
                Some(true) => Some(VrrMode::On),
                Some(false) => Some(VrrMode::Off),
                None => prev_wlr_overrides.get(&head.name).and_then(|o| o.vrr),
            };
            state.clear_output_enabled_override(&head.name);
            state.wlr_output_overrides.insert(
                head.name.clone(),
                RuntimeOutputOverride {
                    enabled: head.enabled,
                    mode: head.mode,
                    scale: head.scale,
                    transform: head.transform,
                    position: head.position,
                    vrr,
                },
            );
        }

        self.reconcile_outputs_inner(state);

        // Verify all requested enabled heads (physical CRTCs and virtual outputs) are active
        // with their requested mode and VRR capability.
        let all_enabled_applied = req.heads.iter().filter(|h| h.enabled).all(|h| {
            if let Some(vrec) = state.virtual_outputs.get(&h.name) {
                return vrec.enabled
                    && vrec.monitor_id.is_some()
                    && h.mode.is_none_or(|m| {
                        vrec.mode.width == m.width
                            && vrec.mode.height == m.height
                            && vrec.mode.refresh_mhz == m.refresh_mhz
                    });
            }
            self.devices.values().any(|gpu| {
                gpu.surfaces.values().any(|s| {
                    s.connector_name == h.name
                        && h.mode.is_none_or(|m| {
                            s.snapshot.mode.width == m.width
                                && s.snapshot.mode.height == m.height
                                && s.snapshot.mode.refresh_mhz == m.refresh_mhz
                        })
                        && (h.adaptive_sync != Some(true) || s.vrr.is_capable())
                })
            })
        });

        if all_enabled_applied {
            info!(
                "applied zwlr_output_configuration_v1 ({} head(s))",
                req.heads.len()
            );
            self.sync_output_management_heads(state);
            req.config.succeeded();
        } else {
            warn!(
                "zwlr_output_configuration_v1 apply failed to apply all requested heads/modes; \
                 rolling back"
            );
            state.wlr_output_overrides = prev_wlr_overrides;
            state.output_enabled_overrides = prev_enabled_overrides;
            self.reconcile_outputs_inner(state);
            self.sync_output_management_heads(state);
            req.config.failed();
        }
    }
}
