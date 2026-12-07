//! `zwlr_output_manager_v1` head synchronization and atomic DRM configuration validation/rollback.

use std::collections::{BTreeMap, HashMap};
use std::mem;

use smithay::backend::drm::DrmNode;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::Transform;
use tracing::{info, warn};

use crate::backend::output_config::{ActiveOutputSnapshot, ConnectorMode, RuntimeOutputOverride};
use crate::handlers::output_management::{self, OutputHeadState, PendingOutputConfig};
use crate::state::LeafState;

use super::DrmManager;
use super::connector::{ScannedConnector, can_assign_crtcs, find_matching_drm_mode};

impl DrmManager {
    /// Build the complete `zwlr_output_manager_v1` head table from all connected DRM connectors
    /// (both enabled and disabled) and broadcast incremental updates + `done` to clients.
    pub fn sync_output_management_heads(&self, state: &mut LeafState) {
        let mut active_by_name: HashMap<&str, ActiveOutputSnapshot> = HashMap::new();
        for gpu in self.devices.values() {
            for surface in gpu.surfaces.values() {
                active_by_name.insert(surface.connector_name.as_str(), surface.snapshot.clone());
            }
        }

        let mut heads = BTreeMap::new();
        for gpu in self.devices.values() {
            for (name, conn) in &gpu.scanned_connectors {
                if conn.modes.is_empty() {
                    continue;
                }
                let modes: Vec<ConnectorMode> = conn.modes.iter().map(|(cm, _)| *cm).collect();
                let (enabled, current_mode, position, transform, scale) =
                    if let Some(snap) = active_by_name.get(name.as_str()) {
                        (
                            true,
                            Some(snap.mode),
                            snap.position,
                            snap.transform,
                            snap.scale,
                        )
                    } else {
                        (false, None, (0, 0), Transform::Normal, 1.0)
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
                    ),
                );
            }
        }

        output_management::sync_heads(state, heads);
    }

    /// Validate and execute any queued `zwlr_output_configuration_v1` `test` or `apply` requests
    /// atomically against live DRM connectors and CRTCs.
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

        // Validate every enabled head has a matching DRM mode and a feasible CRTC assignment.
        let mut requested_per_gpu: HashMap<DrmNode, Vec<&ScannedConnector>> = HashMap::new();
        for head in &req.heads {
            if !head.enabled {
                continue;
            }
            let Some(target_mode) = head.mode else {
                req.config.failed();
                return;
            };
            let found = self.devices.iter().find_map(|(&node, gpu)| {
                gpu.scanned_connectors
                    .get(&head.name)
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
            requested_per_gpu.entry(node).or_default().push(conn);
        }

        for conns in requested_per_gpu.values() {
            if can_assign_crtcs(conns).is_none() {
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
            state.output_enabled_overrides.remove(&head.name);
            state.wlr_output_overrides.insert(
                head.name.clone(),
                RuntimeOutputOverride {
                    enabled: head.enabled,
                    mode: head.mode,
                    scale: head.scale,
                    transform: head.transform,
                    position: head.position,
                },
            );
        }

        self.reconcile_outputs_inner(state);

        // Verify all requested enabled heads are actually active on a CRTC with the requested mode.
        let all_enabled_applied = req.heads.iter().filter(|h| h.enabled).all(|h| {
            self.devices.values().any(|gpu| {
                gpu.surfaces.values().any(|s| {
                    s.connector_name == h.name
                        && h.mode.is_none_or(|m| {
                            s.snapshot.mode.width == m.width
                                && s.snapshot.mode.height == m.height
                                && s.snapshot.mode.refresh_mhz == m.refresh_mhz
                        })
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
