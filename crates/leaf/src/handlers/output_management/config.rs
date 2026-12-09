//! `zwlr_output_configuration_v1` validation, non-udev application, and protocol dispatch.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use leaf_config::VrrMode;
use smithay::output::{PhysicalProperties, Subpixel};
use smithay::reexports::wayland_protocols_wlr::output_management::v1::server::zwlr_output_configuration_head_v1::{
    self, ZwlrOutputConfigurationHeadV1,
};
use smithay::reexports::wayland_protocols_wlr::output_management::v1::server::zwlr_output_configuration_v1::{
    self, ZwlrOutputConfigurationV1,
};
use smithay::reexports::wayland_protocols_wlr::output_management::v1::server::zwlr_output_head_v1::AdaptiveSyncState;
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_output::Transform as WlTransform;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, Resource, WEnum,
};
use smithay::utils::Transform;
use tracing::{debug, info};

use crate::backend::output_config::{self, ConnectorMode, RuntimeOutputOverride};
use crate::state::LeafState;

use super::heads::{sync_heads, vrr_mode_to_adaptive_sync};
use super::{OutputHeadData, OutputModeData};

/// Minimum and maximum logical scale accepted by `zwlr_output_manager_v1`.
const MIN_OUTPUT_SCALE: f64 = 0.25;
const MAX_OUTPUT_SCALE: f64 = 10.0;

/// Maximum refresh-rate tolerance (mHz) when matching a `set_custom_mode` against advertised
/// connector modes.
const CUSTOM_MODE_REFRESH_TOLERANCE_MHZ: i32 = 500;

/// A validated per-head configuration requested via `zwlr_output_configuration_v1`.
#[derive(Debug, Clone)]
pub struct RequestedHeadConfig {
    pub name: String,
    pub enabled: bool,
    pub mode: Option<ConnectorMode>,
    pub scale: Option<f64>,
    pub transform: Option<Transform>,
    pub position: Option<(i32, i32)>,
    pub adaptive_sync: Option<bool>,
}

/// Queued `zwlr_output_configuration_v1` `test` or `apply` request awaiting backend execution
/// in `udev` DRM mode.
#[derive(Debug)]
pub struct PendingOutputConfig {
    pub config: ZwlrOutputConfigurationV1,
    pub serial: u32,
    pub is_apply: bool,
    pub heads: Vec<RequestedHeadConfig>,
}

#[derive(Debug, Default)]
struct HeadConfigChanges {
    enabled: bool,
    mode: Option<ConnectorMode>,
    custom_mode: Option<(i32, i32, i32)>,
    position: Option<(i32, i32)>,
    transform: Option<Transform>,
    scale: Option<f64>,
    adaptive_sync: Option<bool>,
}

#[derive(Debug, Default)]
pub(super) struct OutputConfigInner {
    used: bool,
    stale: bool,
    heads: HashMap<String, HeadConfigChanges>,
}

/// User data attached to each `zwlr_output_configuration_v1` resource.
#[derive(Debug)]
pub struct OutputConfigData {
    pub(super) serial: u32,
    pub(super) inner: Arc<Mutex<OutputConfigInner>>,
}

/// User data attached to each `zwlr_output_configuration_head_v1` resource.
#[derive(Debug)]
pub struct OutputConfigHeadData {
    head_name: String,
    inner: Arc<Mutex<OutputConfigInner>>,
}

enum ConfigValidationError {
    Cancelled,
    Failed,
    ProtocolError,
}

fn validate_configuration(
    state: &LeafState,
    config_res: &ZwlrOutputConfigurationV1,
    serial: u32,
    inner: &OutputConfigInner,
) -> Result<Vec<RequestedHeadConfig>, ConfigValidationError> {
    if inner.stale || serial != state.output_management_state.serial {
        return Err(ConfigValidationError::Cancelled);
    }

    for head_name in state.output_management_state.heads.keys() {
        if !inner.heads.contains_key(head_name) {
            config_res.post_error(
                zwlr_output_configuration_v1::Error::UnconfiguredHead,
                format!("head '{head_name}' was not configured"),
            );
            return Err(ConfigValidationError::ProtocolError);
        }
    }

    let mut requests = Vec::with_capacity(inner.heads.len());
    for (name, changes) in &inner.heads {
        let Some(head) = state.output_management_state.heads.get(name) else {
            return Err(ConfigValidationError::Cancelled);
        };

        if !changes.enabled {
            requests.push(RequestedHeadConfig {
                name: name.clone(),
                enabled: false,
                mode: None,
                scale: None,
                transform: None,
                position: None,
                adaptive_sync: None,
            });
            continue;
        }

        let resolved_mode = if let Some(mode) = changes.mode {
            if !head.modes.iter().any(|m| {
                m.width == mode.width
                    && m.height == mode.height
                    && m.refresh_mhz == mode.refresh_mhz
            }) {
                return Err(ConfigValidationError::Failed);
            }
            mode
        } else if let Some((w, h, refresh)) = changes.custom_mode {
            if state.is_virtual_output(name) {
                let Some(mode) = output_config::custom_virtual_mode(w, h, refresh) else {
                    return Err(ConfigValidationError::Failed);
                };
                mode
            } else {
                let matched = if refresh == 0 {
                    head.modes
                        .iter()
                        .copied()
                        .filter(|m| m.width == w && m.height == h)
                        .max_by_key(|m| (m.refresh_mhz, m.preferred))
                } else {
                    head.modes
                        .iter()
                        .copied()
                        .filter(|m| {
                            m.width == w
                                && m.height == h
                                && (m.refresh_mhz - refresh).abs()
                                    <= CUSTOM_MODE_REFRESH_TOLERANCE_MHZ
                        })
                        .min_by_key(|m| (m.refresh_mhz - refresh).abs())
                };
                let Some(mode) = matched else {
                    return Err(ConfigValidationError::Failed);
                };
                mode
            }
        } else {
            let Some(mode) = head
                .current_mode
                .or_else(|| head.modes.iter().copied().find(|m| m.preferred))
                .or_else(|| head.modes.first().copied())
            else {
                return Err(ConfigValidationError::Failed);
            };
            mode
        };

        if changes.adaptive_sync == Some(true) && !head.vrr_capable {
            return Err(ConfigValidationError::Failed);
        }

        let scale = changes.scale.unwrap_or(head.scale);
        if !scale.is_finite() || !(MIN_OUTPUT_SCALE..=MAX_OUTPUT_SCALE).contains(&scale) {
            return Err(ConfigValidationError::Failed);
        }

        let transform = changes.transform.unwrap_or(head.transform);
        let position = changes.position.unwrap_or(head.position);

        requests.push(RequestedHeadConfig {
            name: name.clone(),
            enabled: true,
            mode: Some(resolved_mode),
            scale: Some(scale),
            transform: Some(transform),
            position: Some(position),
            adaptive_sync: changes.adaptive_sync,
        });
    }

    Ok(requests)
}

fn apply_configuration_non_udev(state: &mut LeafState, requests: &[RequestedHeadConfig]) {
    let mut new_heads = state.output_management_state.heads.clone();
    let prev_wlr_overrides = state.wlr_output_overrides.clone();

    for req in requests {
        let is_virtual = state.is_virtual_output(&req.name);
        let vrr = match req.adaptive_sync {
            Some(true) => Some(VrrMode::On),
            Some(false) => Some(VrrMode::Off),
            None => prev_wlr_overrides.get(&req.name).and_then(|o| o.vrr),
        };
        state.clear_output_enabled_override(&req.name);
        state.wlr_output_overrides.insert(
            req.name.clone(),
            RuntimeOutputOverride {
                enabled: req.enabled,
                mode: req.mode,
                scale: req.scale,
                transform: req.transform,
                position: req.position,
                vrr,
            },
        );

        let existing_mid = state
            .outputs
            .iter()
            .find(|(_, out)| out.name() == req.name)
            .map(|(&mid, _)| mid);

        if !req.enabled {
            if let Some(mid) = existing_mid {
                state.redraw_requested.remove(&mid);
                // Remove wl_output + core monitor without deleting the head from output_management.
                state.remove_output_keep_head(mid);
            }
            if let Some(rec) = state.virtual_outputs.get_mut(&req.name) {
                rec.monitor_id = None;
                rec.enabled = false;
            }
            if let Some(head) = new_heads.get_mut(&req.name) {
                head.enabled = false;
                head.current_mode = None;
                let effective_vrr = output_config::resolve_output_vrr(
                    &req.name,
                    head.make.as_deref(),
                    head.model.as_deref(),
                    head.serial_number.as_deref(),
                    &state.config.outputs,
                    &state.wlr_output_overrides,
                );
                head.adaptive_sync = vrr_mode_to_adaptive_sync(head.vrr_capable, effective_vrr);
            }
            continue;
        }

        let Some(mode) = req.mode else {
            continue;
        };
        let scale = req.scale.unwrap_or(1.0);
        let transform = req.transform.unwrap_or(Transform::Normal);
        let position = req.position.unwrap_or((0, 0));

        let active_mid = if let Some(mid) = existing_mid {
            state.update_output_geometry_without_head_sync(
                mid,
                (mode.width, mode.height),
                mode.refresh_mhz,
                scale,
                position,
                transform,
            );
            mid
        } else {
            let props = new_heads
                .get(&req.name)
                .map(|h| h.physical_properties.clone())
                .unwrap_or(PhysicalProperties {
                    size: (0, 0).into(),
                    subpixel: Subpixel::Unknown,
                    make: "leaf".into(),
                    model: "virtual".into(),
                    serial_number: String::new(),
                });
            state.add_output_without_head_sync(
                req.name.clone(),
                (mode.width, mode.height),
                mode.refresh_mhz,
                scale,
                position,
                transform,
                props,
                is_virtual,
            )
        };
        state.redraw_requested.insert(active_mid);

        if let Some(rec) = state.virtual_outputs.get_mut(&req.name) {
            rec.monitor_id = Some(active_mid);
            rec.enabled = true;
            rec.mode = mode;
            rec.scale = scale;
            rec.transform = transform;
            rec.position = position;
        }

        if let Some(head) = new_heads.get_mut(&req.name) {
            if !head.modes.iter().any(|m| {
                m.width == mode.width
                    && m.height == mode.height
                    && m.refresh_mhz == mode.refresh_mhz
            }) {
                head.modes.push(mode);
            }
            head.enabled = true;
            head.current_mode = Some(mode);
            head.scale = scale;
            head.transform = transform;
            head.position = position;
            let effective_vrr = output_config::resolve_output_vrr(
                &req.name,
                head.make.as_deref(),
                head.model.as_deref(),
                head.serial_number.as_deref(),
                &state.config.outputs,
                &state.wlr_output_overrides,
            );
            head.adaptive_sync = vrr_mode_to_adaptive_sync(head.vrr_capable, effective_vrr);
        }
    }

    sync_heads(state, new_heads);
}

#[must_use]
const fn wl_transform_to_smithay(transform: WlTransform) -> Transform {
    match transform {
        WlTransform::Normal => Transform::Normal,
        WlTransform::_90 => Transform::_90,
        WlTransform::_180 => Transform::_180,
        WlTransform::_270 => Transform::_270,
        WlTransform::Flipped => Transform::Flipped,
        WlTransform::Flipped90 => Transform::Flipped90,
        WlTransform::Flipped180 => Transform::Flipped180,
        WlTransform::Flipped270 => Transform::Flipped270,
        _ => Transform::Normal,
    }
}

impl Dispatch<ZwlrOutputConfigurationV1, OutputConfigData> for LeafState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrOutputConfigurationV1,
        request: zwlr_output_configuration_v1::Request,
        data: &OutputConfigData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_output_configuration_v1::Request::EnableHead { id, head } => {
                let head_name = head
                    .data::<OutputHeadData>()
                    .map(|d| d.name.clone())
                    .unwrap_or_default();
                let mut inner = data.inner.lock().unwrap_or_else(PoisonError::into_inner);
                if inner.used {
                    resource.post_error(
                        zwlr_output_configuration_v1::Error::AlreadyUsed,
                        "configuration has already been applied or tested",
                    );
                    data_init.init(
                        id,
                        OutputConfigHeadData {
                            head_name,
                            inner: Arc::clone(&data.inner),
                        },
                    );
                    return;
                }
                if inner.heads.contains_key(&head_name) {
                    resource.post_error(
                        zwlr_output_configuration_v1::Error::AlreadyConfiguredHead,
                        format!("head '{head_name}' has already been configured"),
                    );
                    data_init.init(
                        id,
                        OutputConfigHeadData {
                            head_name,
                            inner: Arc::clone(&data.inner),
                        },
                    );
                    return;
                }
                if !state.output_management_state.heads.contains_key(&head_name) {
                    inner.stale = true;
                }
                inner.heads.insert(
                    head_name.clone(),
                    HeadConfigChanges {
                        enabled: true,
                        ..HeadConfigChanges::default()
                    },
                );
                drop(inner);
                data_init.init(
                    id,
                    OutputConfigHeadData {
                        head_name,
                        inner: Arc::clone(&data.inner),
                    },
                );
            }
            zwlr_output_configuration_v1::Request::DisableHead { head } => {
                let head_name = head
                    .data::<OutputHeadData>()
                    .map(|d| d.name.clone())
                    .unwrap_or_default();
                let mut inner = data.inner.lock().unwrap_or_else(PoisonError::into_inner);
                if inner.used {
                    resource.post_error(
                        zwlr_output_configuration_v1::Error::AlreadyUsed,
                        "configuration has already been applied or tested",
                    );
                    return;
                }
                if inner.heads.contains_key(&head_name) {
                    resource.post_error(
                        zwlr_output_configuration_v1::Error::AlreadyConfiguredHead,
                        format!("head '{head_name}' has already been configured"),
                    );
                    return;
                }
                if !state.output_management_state.heads.contains_key(&head_name) {
                    inner.stale = true;
                }
                inner.heads.insert(
                    head_name,
                    HeadConfigChanges {
                        enabled: false,
                        ..HeadConfigChanges::default()
                    },
                );
            }
            zwlr_output_configuration_v1::Request::Test
            | zwlr_output_configuration_v1::Request::Apply => {
                let is_apply = matches!(request, zwlr_output_configuration_v1::Request::Apply);
                let requests = {
                    let mut inner = data.inner.lock().unwrap_or_else(PoisonError::into_inner);
                    if inner.used {
                        resource.post_error(
                            zwlr_output_configuration_v1::Error::AlreadyUsed,
                            "configuration has already been applied or tested",
                        );
                        return;
                    }
                    inner.used = true;
                    validate_configuration(state, resource, data.serial, &inner)
                };

                let requests = match requests {
                    Ok(reqs) => reqs,
                    Err(ConfigValidationError::Cancelled) => {
                        debug!(
                            "cancelling stale zwlr_output_configuration_v1 (serial={}, current={})",
                            data.serial, state.output_management_state.serial
                        );
                        resource.cancelled();
                        return;
                    }
                    Err(ConfigValidationError::Failed) => {
                        debug!("rejecting invalid zwlr_output_configuration_v1");
                        resource.failed();
                        return;
                    }
                    Err(ConfigValidationError::ProtocolError) => return,
                };

                if state.udev_backend_active {
                    state.pending_output_configs.push(PendingOutputConfig {
                        config: resource.clone(),
                        serial: data.serial,
                        is_apply,
                        heads: requests,
                    });
                } else if is_apply {
                    info!(
                        "applying zwlr_output_configuration_v1 ({} head(s))",
                        requests.len()
                    );
                    apply_configuration_non_udev(state, &requests);
                    resource.succeeded();
                } else {
                    resource.succeeded();
                }
            }
            zwlr_output_configuration_v1::Request::Destroy => {
                state
                    .pending_output_configs
                    .retain(|pending| pending.config != *resource);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwlrOutputConfigurationV1,
        _data: &OutputConfigData,
    ) {
        state
            .pending_output_configs
            .retain(|pending| pending.config != *resource);
    }
}

impl Dispatch<ZwlrOutputConfigurationHeadV1, OutputConfigHeadData> for LeafState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &ZwlrOutputConfigurationHeadV1,
        request: zwlr_output_configuration_head_v1::Request,
        data: &OutputConfigHeadData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let mut inner = data.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if inner.used {
            return;
        }
        let Some(head_cfg) = inner.heads.get_mut(&data.head_name) else {
            return;
        };

        match request {
            zwlr_output_configuration_head_v1::Request::SetMode { mode } => {
                if head_cfg.mode.is_some() || head_cfg.custom_mode.is_some() {
                    resource.post_error(
                        zwlr_output_configuration_head_v1::Error::AlreadySet,
                        "mode already set on head configuration",
                    );
                    return;
                }
                let Some(mode_data) = mode.data::<OutputModeData>() else {
                    resource.post_error(
                        zwlr_output_configuration_head_v1::Error::InvalidMode,
                        "mode has no associated head",
                    );
                    return;
                };
                if mode_data.head_name != data.head_name {
                    resource.post_error(
                        zwlr_output_configuration_head_v1::Error::InvalidMode,
                        format!(
                            "mode belongs to '{}', not '{}'",
                            mode_data.head_name, data.head_name
                        ),
                    );
                    return;
                }
                head_cfg.mode = Some(mode_data.mode);
            }
            zwlr_output_configuration_head_v1::Request::SetCustomMode {
                width,
                height,
                refresh,
            } => {
                if head_cfg.mode.is_some() || head_cfg.custom_mode.is_some() {
                    resource.post_error(
                        zwlr_output_configuration_head_v1::Error::AlreadySet,
                        "mode already set on head configuration",
                    );
                    return;
                }
                if width <= 0 || height <= 0 || refresh < 0 {
                    resource.post_error(
                        zwlr_output_configuration_head_v1::Error::InvalidCustomMode,
                        format!("invalid custom mode {width}x{height}@{refresh}mHz"),
                    );
                    return;
                }
                head_cfg.custom_mode = Some((width, height, refresh));
            }
            zwlr_output_configuration_head_v1::Request::SetPosition { x, y } => {
                if head_cfg.position.is_some() {
                    resource.post_error(
                        zwlr_output_configuration_head_v1::Error::AlreadySet,
                        "position already set on head configuration",
                    );
                    return;
                }
                head_cfg.position = Some((x, y));
            }
            zwlr_output_configuration_head_v1::Request::SetTransform { transform } => {
                if head_cfg.transform.is_some() {
                    resource.post_error(
                        zwlr_output_configuration_head_v1::Error::AlreadySet,
                        "transform already set on head configuration",
                    );
                    return;
                }
                let WEnum::Value(wl_transform) = transform else {
                    resource.post_error(
                        zwlr_output_configuration_head_v1::Error::InvalidTransform,
                        "unknown wl_output transform value",
                    );
                    return;
                };
                head_cfg.transform = Some(wl_transform_to_smithay(wl_transform));
            }
            zwlr_output_configuration_head_v1::Request::SetScale { scale } => {
                if head_cfg.scale.is_some() {
                    resource.post_error(
                        zwlr_output_configuration_head_v1::Error::AlreadySet,
                        "scale already set on head configuration",
                    );
                    return;
                }
                if !scale.is_finite() || scale <= 0.0 {
                    resource.post_error(
                        zwlr_output_configuration_head_v1::Error::InvalidScale,
                        format!("scale must be positive, got {scale}"),
                    );
                    return;
                }
                head_cfg.scale = Some(scale);
            }
            zwlr_output_configuration_head_v1::Request::SetAdaptiveSync { state } => {
                if head_cfg.adaptive_sync.is_some() {
                    resource.post_error(
                        zwlr_output_configuration_head_v1::Error::AlreadySet,
                        "adaptive_sync already set on head configuration",
                    );
                    return;
                }
                let WEnum::Value(sync_state) = state else {
                    resource.post_error(
                        zwlr_output_configuration_head_v1::Error::InvalidAdaptiveSyncState,
                        "unknown adaptive_sync state",
                    );
                    return;
                };
                head_cfg.adaptive_sync = Some(matches!(sync_state, AdaptiveSyncState::Enabled));
            }
            _ => {}
        }
    }
}
