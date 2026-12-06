//! `zwlr_output_manager_v1` (`kanshi`, `wdisplays`) and `zwlr_output_power_management_v1`
//! (`swayidle`, `wlopm`) Wayland protocol handlers.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use smithay::output::{Output, PhysicalProperties, Subpixel};
use smithay::reexports::wayland_protocols_wlr::output_management::v1::server::zwlr_output_configuration_head_v1::{
    self, ZwlrOutputConfigurationHeadV1,
};
use smithay::reexports::wayland_protocols_wlr::output_management::v1::server::zwlr_output_configuration_v1::{
    self, ZwlrOutputConfigurationV1,
};
use smithay::reexports::wayland_protocols_wlr::output_management::v1::server::zwlr_output_head_v1::{
    self, AdaptiveSyncState, ZwlrOutputHeadV1,
};
use smithay::reexports::wayland_protocols_wlr::output_management::v1::server::zwlr_output_manager_v1::{
    self, ZwlrOutputManagerV1,
};
use smithay::reexports::wayland_protocols_wlr::output_management::v1::server::zwlr_output_mode_v1::{
    self, ZwlrOutputModeV1,
};
use smithay::reexports::wayland_protocols_wlr::output_power_management::v1::server::zwlr_output_power_manager_v1::{
    self, ZwlrOutputPowerManagerV1,
};
use smithay::reexports::wayland_protocols_wlr::output_power_management::v1::server::zwlr_output_power_v1::{
    self, Mode as OutputPowerMode, ZwlrOutputPowerV1,
};
use smithay::reexports::wayland_server::backend::GlobalId;
use smithay::reexports::wayland_server::protocol::wl_output::Transform as WlTransform;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
};
use smithay::utils::Transform;
use tracing::{debug, info, warn};

use crate::backend::output_config::{ConnectorMode, RuntimeOutputOverride};
use crate::state::LeafState;

const OUTPUT_MANAGER_VERSION: u32 = 4;
const OUTPUT_POWER_MANAGER_VERSION: u32 = 1;

/// Minimum and maximum logical scale accepted by `zwlr_output_manager_v1`.
const MIN_OUTPUT_SCALE: f64 = 0.25;
const MAX_OUTPUT_SCALE: f64 = 10.0;

/// Maximum refresh-rate tolerance (mHz) when matching a `set_custom_mode` against advertised
/// connector modes.
const CUSTOM_MODE_REFRESH_TOLERANCE_MHZ: i32 = 500;

/// Complete state of a connected output head advertised via `zwlr_output_manager_v1`.
///
/// Heads remain tracked even while disabled (`enabled == false`) so clients such as `kanshi`
/// and `wdisplays` can re-enable them.
#[derive(Debug, Clone)]
pub struct OutputHeadState {
    pub name: String,
    pub description: String,
    pub make: Option<String>,
    pub model: Option<String>,
    pub serial_number: Option<String>,
    pub physical_size_mm: Option<(i32, i32)>,
    pub physical_properties: PhysicalProperties,
    pub modes: Vec<ConnectorMode>,
    pub enabled: bool,
    pub current_mode: Option<ConnectorMode>,
    pub position: (i32, i32),
    pub transform: Transform,
    pub scale: f64,
}

impl PartialEq for OutputHeadState {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.description == other.description
            && self.make == other.make
            && self.model == other.model
            && self.serial_number == other.serial_number
            && self.physical_size_mm == other.physical_size_mm
            && self.modes == other.modes
            && self.enabled == other.enabled
            && self.current_mode == other.current_mode
            && self.position == other.position
            && self.transform == other.transform
            && (self.scale - other.scale).abs() <= 1e-6
    }
}

impl OutputHeadState {
    /// Construct an [`OutputHeadState`] from basic output metadata and available modes.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn from_properties(
        name: String,
        physical_properties: PhysicalProperties,
        modes: Vec<ConnectorMode>,
        enabled: bool,
        current_mode: Option<ConnectorMode>,
        position: (i32, i32),
        transform: Transform,
        scale: f64,
    ) -> Self {
        let make = non_empty_metadata(&physical_properties.make);
        let model = non_empty_metadata(&physical_properties.model);
        let serial_number = non_empty_metadata(&physical_properties.serial_number);
        let description = match (&make, &model) {
            (Some(mk), Some(md)) if md != &name => format!("{mk} {md} ({name})"),
            (Some(mk), _) => format!("{mk} {name}"),
            (None, Some(md)) if md != &name => format!("{md} ({name})"),
            _ => name.clone(),
        };
        let physical_size_mm = (physical_properties.size.w > 0 && physical_properties.size.h > 0)
            .then_some((physical_properties.size.w, physical_properties.size.h));

        Self {
            name,
            description,
            make,
            model,
            serial_number,
            physical_size_mm,
            physical_properties,
            modes,
            enabled,
            current_mode,
            position,
            transform,
            scale,
        }
    }
}

fn non_empty_metadata(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("unknown") {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// A validated per-head configuration requested via `zwlr_output_configuration_v1`.
#[derive(Debug, Clone)]
pub struct RequestedHeadConfig {
    pub name: String,
    pub enabled: bool,
    pub mode: Option<ConnectorMode>,
    pub scale: Option<f64>,
    pub transform: Option<Transform>,
    pub position: Option<(i32, i32)>,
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

struct ClientHeadHandle {
    resource: ZwlrOutputHeadV1,
    modes: Vec<(ConnectorMode, ZwlrOutputModeV1)>,
    last_sent: OutputHeadState,
}

struct TrackedManager {
    resource: ZwlrOutputManagerV1,
    heads: HashMap<String, ClientHeadHandle>,
}

/// Registered `zwlr_output_manager_v1` Wayland global and connected-head registry.
pub struct OutputManagementState {
    global: GlobalId,
    serial: u32,
    heads: BTreeMap<String, OutputHeadState>,
    managers: Vec<TrackedManager>,
}

impl OutputManagementState {
    /// Register the `zwlr_output_manager_v1` global on `display`.
    #[must_use]
    pub fn new(display: &DisplayHandle) -> Self {
        let global =
            display.create_global::<LeafState, ZwlrOutputManagerV1, _>(OUTPUT_MANAGER_VERSION, ());
        Self {
            global,
            serial: 1,
            heads: BTreeMap::new(),
            managers: Vec::new(),
        }
    }

    #[must_use]
    pub fn global(&self) -> GlobalId {
        self.global.clone()
    }

    #[must_use]
    pub const fn serial(&self) -> u32 {
        self.serial
    }

    #[must_use]
    pub fn heads(&self) -> &BTreeMap<String, OutputHeadState> {
        &self.heads
    }

    #[must_use]
    pub fn head(&self, name: &str) -> Option<&OutputHeadState> {
        self.heads.get(name)
    }
}

/// User data attached to each `zwlr_output_head_v1` resource.
#[derive(Debug, Clone)]
pub struct OutputHeadData {
    pub name: String,
}

/// User data attached to each `zwlr_output_mode_v1` resource.
#[derive(Debug, Clone)]
pub struct OutputModeData {
    pub head_name: String,
    pub mode: ConnectorMode,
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
struct OutputConfigInner {
    used: bool,
    stale: bool,
    heads: HashMap<String, HeadConfigChanges>,
}

/// User data attached to each `zwlr_output_configuration_v1` resource.
#[derive(Debug)]
pub struct OutputConfigData {
    serial: u32,
    inner: Arc<Mutex<OutputConfigInner>>,
}

/// User data attached to each `zwlr_output_configuration_head_v1` resource.
#[derive(Debug)]
pub struct OutputConfigHeadData {
    head_name: String,
    inner: Arc<Mutex<OutputConfigInner>>,
}

/// Registered `zwlr_output_power_manager_v1` Wayland global and active power-control handles.
pub struct OutputPowerManagerState {
    global: GlobalId,
    controls: HashMap<String, Vec<ZwlrOutputPowerV1>>,
}

impl OutputPowerManagerState {
    /// Register the `zwlr_output_power_manager_v1` global on `display`.
    #[must_use]
    pub fn new(display: &DisplayHandle) -> Self {
        let global = display.create_global::<LeafState, ZwlrOutputPowerManagerV1, _>(
            OUTPUT_POWER_MANAGER_VERSION,
            (),
        );
        Self {
            global,
            controls: HashMap::new(),
        }
    }

    #[must_use]
    pub fn global(&self) -> GlobalId {
        self.global.clone()
    }
}

/// User data attached to each `zwlr_output_power_v1` resource.
#[derive(Debug, Clone)]
pub struct OutputPowerData {
    pub output_name: Option<String>,
}

/// Synchronize the complete set of connected output heads (e.g. from `DrmManager`) and
/// broadcast incremental `zwlr_output_head_v1` updates + `zwlr_output_manager_v1.done(serial)`
/// to all bound managers whenever any head was added, removed, or modified.
pub fn sync_heads(state: &mut LeafState, new_heads: BTreeMap<String, OutputHeadState>) {
    if state.output_management_state.heads == new_heads {
        return;
    }

    state.output_management_state.serial =
        state.output_management_state.serial.wrapping_add(1).max(1);
    let serial = state.output_management_state.serial;
    state.output_management_state.heads = new_heads.clone();

    let display = state.display_handle.clone();
    state
        .output_management_state
        .managers
        .retain(|m| m.resource.is_alive());

    for manager in &mut state.output_management_state.managers {
        let Some(client) = manager.resource.client() else {
            continue;
        };

        // 1. Finish removed heads.
        let removed_names: Vec<String> = manager
            .heads
            .keys()
            .filter(|name| !new_heads.contains_key(*name))
            .cloned()
            .collect();
        for name in removed_names {
            if let Some(handle) = manager.heads.remove(&name) {
                for (_, mode_res) in handle.modes {
                    if mode_res.is_alive() {
                        mode_res.finished();
                    }
                }
                if handle.resource.is_alive() {
                    handle.resource.finished();
                }
            }
        }

        // 2. Introduce new heads or send incremental diffs for existing heads.
        for (name, head_state) in &new_heads {
            if let Some(handle) = manager.heads.get_mut(name) {
                if handle.last_sent != *head_state {
                    send_head_diff(&display, &client, handle, head_state);
                }
            } else if let Some(handle) =
                introduce_head(&display, &client, &manager.resource, head_state)
            {
                manager.heads.insert(name.clone(), handle);
            }
        }

        manager.resource.done(serial);
    }
}

/// Update `output_management_state` when a virtual/non-udev output is added.
#[allow(clippy::too_many_arguments)]
pub fn on_non_udev_output_added(
    state: &mut LeafState,
    name: String,
    physical_size: (i32, i32),
    refresh_mhz: i32,
    scale: f64,
    position: (i32, i32),
    transform: Transform,
    physical_properties: PhysicalProperties,
) {
    let mode = ConnectorMode {
        width: physical_size.0.max(1),
        height: physical_size.1.max(1),
        refresh_mhz: refresh_mhz.max(1),
        preferred: true,
    };

    let mut heads = state.output_management_state.heads.clone();
    let modes = heads
        .get(&name)
        .map(|existing| {
            let mut m = existing.modes.clone();
            if !m.iter().any(|cm| {
                cm.width == mode.width
                    && cm.height == mode.height
                    && cm.refresh_mhz == mode.refresh_mhz
            }) {
                m.push(mode);
            }
            m
        })
        .unwrap_or_else(|| vec![mode]);

    let head = OutputHeadState::from_properties(
        name.clone(),
        physical_properties,
        modes,
        true,
        Some(mode),
        position,
        transform,
        scale,
    );
    heads.insert(name, head);
    sync_heads(state, heads);
}

/// Update `output_management_state` when a virtual/non-udev output's geometry/mode changes.
pub fn on_non_udev_output_updated(
    state: &mut LeafState,
    name: &str,
    physical_size: (i32, i32),
    refresh_mhz: i32,
    scale: f64,
    position: (i32, i32),
    transform: Transform,
) {
    let mut heads = state.output_management_state.heads.clone();
    let Some(head) = heads.get_mut(name) else {
        return;
    };
    let matching_mode = head
        .modes
        .iter()
        .copied()
        .find(|m| {
            m.width == physical_size.0
                && m.height == physical_size.1
                && m.refresh_mhz == refresh_mhz
        })
        .unwrap_or(ConnectorMode {
            width: physical_size.0.max(1),
            height: physical_size.1.max(1),
            refresh_mhz: refresh_mhz.max(1),
            preferred: head.modes.is_empty(),
        });
    if !head.modes.contains(&matching_mode) {
        head.modes.push(matching_mode);
    }
    head.enabled = true;
    head.current_mode = Some(matching_mode);
    head.scale = scale;
    head.position = position;
    head.transform = transform;
    sync_heads(state, heads);
}

/// Update `output_management_state` when a virtual/non-udev output is physically removed.
pub fn on_non_udev_output_removed(state: &mut LeafState, name: &str) {
    let mut heads = state.output_management_state.heads.clone();
    if heads.remove(name).is_some() {
        sync_heads(state, heads);
    }
}

/// Replace the advertised mode list for a named output head (primarily used by headless
/// integration tests to simulate multi-mode displays).
pub fn set_head_modes(state: &mut LeafState, name: &str, modes: Vec<ConnectorMode>) {
    let mut heads = state.output_management_state.heads.clone();
    let Some(head) = heads.get_mut(name) else {
        return;
    };
    head.modes = modes;
    if let Some(current) = head.current_mode
        && !head.modes.iter().any(|m| {
            m.width == current.width
                && m.height == current.height
                && m.refresh_mhz == current.refresh_mhz
        })
    {
        head.modes.insert(0, current);
    }
    sync_heads(state, heads);
}

/// Broadcast a power-mode update to all live `zwlr_output_power_v1` handles for `output_name`.
pub fn broadcast_output_power_mode(state: &mut LeafState, output_name: &str, powered_on: bool) {
    let mode = if powered_on {
        OutputPowerMode::On
    } else {
        OutputPowerMode::Off
    };
    if let Some(controls) = state
        .output_power_manager_state
        .controls
        .get_mut(output_name)
    {
        controls.retain(Resource::is_alive);
        for control in controls.iter() {
            control.mode(mode);
        }
    }
}

/// Notify all `zwlr_output_power_v1` handles for `output_name` that the output disappeared.
pub fn notify_output_power_removed(state: &mut LeafState, output_name: &str) {
    if let Some(controls) = state
        .output_power_manager_state
        .controls
        .remove(output_name)
    {
        for control in controls {
            if control.is_alive() {
                control.failed();
            }
        }
    }
}

fn introduce_head(
    display: &DisplayHandle,
    client: &Client,
    manager: &ZwlrOutputManagerV1,
    head_state: &OutputHeadState,
) -> Option<ClientHeadHandle> {
    let version = manager.version();
    let head_res = match client.create_resource::<ZwlrOutputHeadV1, _, LeafState>(
        display,
        version,
        OutputHeadData {
            name: head_state.name.clone(),
        },
    ) {
        Ok(res) => res,
        Err(err) => {
            warn!(
                "failed to create zwlr_output_head_v1 for '{}': {err}",
                head_state.name
            );
            return None;
        }
    };

    manager.head(&head_res);
    head_res.name(head_state.name.clone());
    head_res.description(head_state.description.clone());
    if let Some((w_mm, h_mm)) = head_state.physical_size_mm {
        head_res.physical_size(w_mm, h_mm);
    }
    if version >= 2 {
        if let Some(ref make) = head_state.make {
            head_res.make(make.clone());
        }
        if let Some(ref model) = head_state.model {
            head_res.model(model.clone());
        }
        if let Some(ref serial) = head_state.serial_number {
            head_res.serial_number(serial.clone());
        }
    }

    let mut modes = Vec::with_capacity(head_state.modes.len());
    for &mode in &head_state.modes {
        if let Some(mode_res) = introduce_mode(display, client, &head_res, &head_state.name, mode) {
            modes.push((mode, mode_res));
        }
    }

    head_res.enabled(i32::from(head_state.enabled));
    if head_state.enabled {
        if let Some(current) = head_state.current_mode
            && let Some((_, mode_res)) = find_mode_resource(&modes, current)
        {
            head_res.current_mode(mode_res);
        }
        head_res.position(head_state.position.0, head_state.position.1);
        head_res.transform(smithay_transform_to_wl(head_state.transform));
        head_res.scale(head_state.scale);
        if version >= 4 {
            head_res.adaptive_sync(AdaptiveSyncState::Disabled);
        }
    }

    Some(ClientHeadHandle {
        resource: head_res,
        modes,
        last_sent: head_state.clone(),
    })
}

fn introduce_mode(
    display: &DisplayHandle,
    client: &Client,
    head: &ZwlrOutputHeadV1,
    head_name: &str,
    mode: ConnectorMode,
) -> Option<ZwlrOutputModeV1> {
    let mode_version = head.version().min(3);
    let mode_res = match client.create_resource::<ZwlrOutputModeV1, _, LeafState>(
        display,
        mode_version,
        OutputModeData {
            head_name: head_name.to_string(),
            mode,
        },
    ) {
        Ok(res) => res,
        Err(err) => {
            warn!("failed to create zwlr_output_mode_v1 for '{head_name}': {err}");
            return None;
        }
    };

    head.mode(&mode_res);
    mode_res.size(mode.width, mode.height);
    if mode.refresh_mhz > 0 {
        mode_res.refresh(mode.refresh_mhz);
    }
    if mode.preferred {
        mode_res.preferred();
    }
    Some(mode_res)
}

fn send_head_diff(
    display: &DisplayHandle,
    client: &Client,
    handle: &mut ClientHeadHandle,
    new_state: &OutputHeadState,
) {
    if !handle.resource.is_alive() {
        return;
    }

    // Reconcile mode list if modes changed.
    if handle.last_sent.modes != new_state.modes {
        let mut remaining = Vec::new();
        for (old_mode, mode_res) in handle.modes.drain(..) {
            if new_state.modes.contains(&old_mode) && mode_res.is_alive() {
                remaining.push((old_mode, mode_res));
            } else if mode_res.is_alive() {
                mode_res.finished();
            }
        }
        for &mode in &new_state.modes {
            if !remaining.iter().any(|(m, _)| *m == mode)
                && let Some(mode_res) =
                    introduce_mode(display, client, &handle.resource, &new_state.name, mode)
            {
                remaining.push((mode, mode_res));
            }
        }
        handle.modes = remaining;
    }

    let was_enabled = handle.last_sent.enabled;
    if was_enabled != new_state.enabled {
        handle.resource.enabled(i32::from(new_state.enabled));
    }

    if new_state.enabled {
        let just_enabled = !was_enabled;
        if (just_enabled || handle.last_sent.current_mode != new_state.current_mode)
            && let Some(current) = new_state.current_mode
            && let Some((_, mode_res)) = find_mode_resource(&handle.modes, current)
        {
            handle.resource.current_mode(mode_res);
        }
        if just_enabled || handle.last_sent.position != new_state.position {
            handle
                .resource
                .position(new_state.position.0, new_state.position.1);
        }
        if just_enabled || handle.last_sent.transform != new_state.transform {
            handle
                .resource
                .transform(smithay_transform_to_wl(new_state.transform));
        }
        if just_enabled || (handle.last_sent.scale - new_state.scale).abs() > 1e-6 {
            handle.resource.scale(new_state.scale);
        }
        if just_enabled && handle.resource.version() >= 4 {
            handle.resource.adaptive_sync(AdaptiveSyncState::Disabled);
        }
    }

    handle.last_sent = new_state.clone();
}

fn find_mode_resource(
    modes: &[(ConnectorMode, ZwlrOutputModeV1)],
    target: ConnectorMode,
) -> Option<&(ConnectorMode, ZwlrOutputModeV1)> {
    modes
        .iter()
        .find(|(m, res)| {
            res.is_alive()
                && m.width == target.width
                && m.height == target.height
                && m.refresh_mhz == target.refresh_mhz
        })
        .or_else(|| {
            modes.iter().find(|(m, res)| {
                res.is_alive() && m.width == target.width && m.height == target.height
            })
        })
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
                            && (m.refresh_mhz - refresh).abs() <= CUSTOM_MODE_REFRESH_TOLERANCE_MHZ
                    })
                    .min_by_key(|m| (m.refresh_mhz - refresh).abs())
            };
            let Some(mode) = matched else {
                return Err(ConfigValidationError::Failed);
            };
            mode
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

        if changes.adaptive_sync == Some(true) {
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
        });
    }

    Ok(requests)
}

fn apply_configuration_non_udev(state: &mut LeafState, requests: &[RequestedHeadConfig]) {
    let mut new_heads = state.output_management_state.heads.clone();

    for req in requests {
        state.output_enabled_overrides.remove(&req.name);
        state.wlr_output_overrides.insert(
            req.name.clone(),
            RuntimeOutputOverride {
                enabled: req.enabled,
                mode: req.mode,
                scale: req.scale,
                transform: req.transform,
                position: req.position,
            },
        );

        let existing_mid = state
            .outputs
            .iter()
            .find(|(_, out)| out.name() == req.name)
            .map(|(&mid, _)| mid);

        if !req.enabled {
            if let Some(mid) = existing_mid {
                // Remove wl_output + core monitor without deleting the head from output_management.
                state.remove_output_keep_head(mid);
            }
            if let Some(head) = new_heads.get_mut(&req.name) {
                head.enabled = false;
                head.current_mode = None;
            }
            continue;
        }

        let Some(mode) = req.mode else {
            continue;
        };
        let scale = req.scale.unwrap_or(1.0);
        let transform = req.transform.unwrap_or(Transform::Normal);
        let position = req.position.unwrap_or((0, 0));

        if let Some(mid) = existing_mid {
            state.update_output_geometry_without_head_sync(
                mid,
                (mode.width, mode.height),
                mode.refresh_mhz,
                scale,
                position,
                transform,
            );
        } else {
            let props = new_heads
                .get(&req.name)
                .map(|h| h.physical_properties.clone())
                .unwrap_or(PhysicalProperties {
                    size: (0, 0).into(),
                    subpixel: Subpixel::Unknown,
                    make: "leaf".into(),
                    model: "virtual".into(),
                    serial_number: "unknown".into(),
                });
            state.add_output_without_head_sync(
                req.name.clone(),
                (mode.width, mode.height),
                mode.refresh_mhz,
                scale,
                position,
                transform,
                props,
            );
        }

        if let Some(head) = new_heads.get_mut(&req.name) {
            head.enabled = true;
            head.current_mode = Some(mode);
            head.scale = scale;
            head.transform = transform;
            head.position = position;
        }
    }

    sync_heads(state, new_heads);
}

#[must_use]
const fn smithay_transform_to_wl(transform: Transform) -> WlTransform {
    match transform {
        Transform::Normal => WlTransform::Normal,
        Transform::_90 => WlTransform::_90,
        Transform::_180 => WlTransform::_180,
        Transform::_270 => WlTransform::_270,
        Transform::Flipped => WlTransform::Flipped,
        Transform::Flipped90 => WlTransform::Flipped90,
        Transform::Flipped180 => WlTransform::Flipped180,
        Transform::Flipped270 => WlTransform::Flipped270,
    }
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

// ============================================================================
// `zwlr_output_manager_v1` protocol dispatch implementations
// ============================================================================

impl GlobalDispatch<ZwlrOutputManagerV1, ()> for LeafState {
    fn bind(
        state: &mut Self,
        display: &DisplayHandle,
        client: &Client,
        resource: New<ZwlrOutputManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        let mut client_heads = HashMap::new();
        for (name, head_state) in &state.output_management_state.heads {
            if let Some(handle) = introduce_head(display, client, &manager, head_state) {
                client_heads.insert(name.clone(), handle);
            }
        }
        manager.done(state.output_management_state.serial);
        state
            .output_management_state
            .managers
            .retain(|m| m.resource.is_alive());
        state.output_management_state.managers.push(TrackedManager {
            resource: manager,
            heads: client_heads,
        });
    }
}

impl Dispatch<ZwlrOutputManagerV1, ()> for LeafState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrOutputManagerV1,
        request: zwlr_output_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_output_manager_v1::Request::CreateConfiguration { id, serial } => {
                data_init.init(
                    id,
                    OutputConfigData {
                        serial,
                        inner: Arc::new(Mutex::new(OutputConfigInner::default())),
                    },
                );
            }
            zwlr_output_manager_v1::Request::Stop => {
                state
                    .output_management_state
                    .managers
                    .retain(|m| m.resource != *resource);
                resource.finished();
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputHeadV1, OutputHeadData> for LeafState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwlrOutputHeadV1,
        request: zwlr_output_head_v1::Request,
        _data: &OutputHeadData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwlr_output_head_v1::Request::Release = request {
            // Destructor handled by wayland-server.
        }
    }
}

impl Dispatch<ZwlrOutputModeV1, OutputModeData> for LeafState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwlrOutputModeV1,
        request: zwlr_output_mode_v1::Request,
        _data: &OutputModeData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwlr_output_mode_v1::Request::Release = request {
            // Destructor handled by wayland-server.
        }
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

// ============================================================================
// `zwlr_output_power_management_v1` protocol dispatch implementations
// ============================================================================

impl GlobalDispatch<ZwlrOutputPowerManagerV1, ()> for LeafState {
    fn bind(
        _state: &mut Self,
        _display: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrOutputPowerManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrOutputPowerManagerV1, ()> for LeafState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrOutputPowerManagerV1,
        request: zwlr_output_power_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_output_power_manager_v1::Request::GetOutputPower { id, output } => {
                let output_name = Output::from_resource(&output)
                    .filter(|out| state.outputs.values().any(|tracked| tracked == out))
                    .map(|out| out.name());

                let power_res = data_init.init(
                    id,
                    OutputPowerData {
                        output_name: output_name.clone(),
                    },
                );

                if let Some(name) = output_name {
                    let powered_on = state.is_output_powered_on(&name);
                    let mode = if powered_on {
                        OutputPowerMode::On
                    } else {
                        OutputPowerMode::Off
                    };
                    let controls = state
                        .output_power_manager_state
                        .controls
                        .entry(name)
                        .or_default();
                    controls.retain(Resource::is_alive);
                    controls.push(power_res.clone());
                    power_res.mode(mode);
                } else {
                    power_res.failed();
                }
            }
            zwlr_output_power_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputPowerV1, OutputPowerData> for LeafState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrOutputPowerV1,
        request: zwlr_output_power_v1::Request,
        data: &OutputPowerData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_output_power_v1::Request::SetMode { mode } => {
                let powered_on = match mode {
                    WEnum::Value(OutputPowerMode::On) => true,
                    WEnum::Value(OutputPowerMode::Off) => false,
                    WEnum::Value(_) | WEnum::Unknown(_) => {
                        resource.post_error(
                            zwlr_output_power_v1::Error::InvalidMode,
                            "invalid output power mode",
                        );
                        return;
                    }
                };

                let Some(ref output_name) = data.output_name else {
                    resource.failed();
                    return;
                };

                if !state.set_output_power(output_name, powered_on) {
                    resource.failed();
                }
            }
            zwlr_output_power_v1::Request::Destroy => {
                if let Some(ref output_name) = data.output_name
                    && let Some(controls) = state
                        .output_power_manager_state
                        .controls
                        .get_mut(output_name)
                {
                    controls.retain(|c| c != resource && c.is_alive());
                }
            }
            _ => {}
        }
    }
}
