//! Connected output head state representation, incremental diffing, and `sync_heads`.

use std::collections::BTreeMap;

use leaf_config::VrrMode;
use smithay::output::PhysicalProperties;
use smithay::reexports::wayland_protocols_wlr::output_management::v1::server::zwlr_output_head_v1::{
    AdaptiveSyncState, ZwlrOutputHeadV1,
};
use smithay::reexports::wayland_protocols_wlr::output_management::v1::server::zwlr_output_manager_v1::ZwlrOutputManagerV1;
use smithay::reexports::wayland_protocols_wlr::output_management::v1::server::zwlr_output_mode_v1::ZwlrOutputModeV1;
use smithay::reexports::wayland_server::protocol::wl_output::Transform as WlTransform;
use smithay::reexports::wayland_server::{Client, DisplayHandle, Resource};
use smithay::utils::Transform;
use tracing::warn;

use crate::backend::output_config::{self, ConnectorMode};
use crate::state::LeafState;

use super::{ClientHeadHandle, OutputHeadData, OutputModeData};

/// Map leaf's 3-state [`VrrMode`] and hardware `vrr_capable` flag to the binary
/// `zwlr_output_head_v1::AdaptiveSyncState` advertised to clients.
#[must_use]
pub const fn vrr_mode_to_adaptive_sync(vrr_capable: bool, mode: VrrMode) -> AdaptiveSyncState {
    if !vrr_capable {
        return AdaptiveSyncState::Disabled;
    }
    match mode {
        VrrMode::Off => AdaptiveSyncState::Disabled,
        VrrMode::On | VrrMode::OnDemand => AdaptiveSyncState::Enabled,
    }
}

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
    pub vrr_capable: bool,
    pub adaptive_sync: AdaptiveSyncState,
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
            && self.vrr_capable == other.vrr_capable
            && self.adaptive_sync == other.adaptive_sync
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
        vrr_capable: bool,
        adaptive_sync: AdaptiveSyncState,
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
            vrr_capable,
            adaptive_sync,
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
    let vrr_capable = heads
        .get(&name)
        .is_some_and(|existing| existing.vrr_capable);
    let effective_vrr = output_config::resolve_output_vrr(
        &name,
        output_config::non_empty_metadata(&physical_properties.make),
        output_config::non_empty_metadata(&physical_properties.model),
        output_config::non_empty_metadata(&physical_properties.serial_number),
        &state.config.outputs,
        &state.wlr_output_overrides,
    );
    let adaptive_sync = vrr_mode_to_adaptive_sync(vrr_capable, effective_vrr);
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
        vrr_capable,
        adaptive_sync,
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

/// Mark a named output head as VRR-capable (or not) and refresh its advertised
/// `adaptive_sync` state from active overrides / `config.kdl` (primarily used by headless
/// integration tests).
pub fn set_head_vrr_capable(state: &mut LeafState, name: &str, vrr_capable: bool) {
    let mut heads = state.output_management_state.heads.clone();
    let Some(head) = heads.get_mut(name) else {
        return;
    };
    head.vrr_capable = vrr_capable;
    let effective_vrr = output_config::resolve_output_vrr(
        name,
        head.make.as_deref(),
        head.model.as_deref(),
        head.serial_number.as_deref(),
        &state.config.outputs,
        &state.wlr_output_overrides,
    );
    head.adaptive_sync = vrr_mode_to_adaptive_sync(vrr_capable, effective_vrr);
    sync_heads(state, heads);
}

pub(super) fn introduce_head(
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
            head_res.adaptive_sync(head_state.adaptive_sync);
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
        if handle.resource.version() >= 4
            && (just_enabled || handle.last_sent.adaptive_sync != new_state.adaptive_sync)
        {
            handle.resource.adaptive_sync(new_state.adaptive_sync);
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
