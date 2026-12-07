//! `zwlr_output_power_management_v1` (`swayidle`, `wlopm`) Wayland protocol handlers.

use std::collections::HashMap;

use smithay::output::Output;
use smithay::reexports::wayland_protocols_wlr::output_power_management::v1::server::zwlr_output_power_manager_v1::{
    self, ZwlrOutputPowerManagerV1,
};
use smithay::reexports::wayland_protocols_wlr::output_power_management::v1::server::zwlr_output_power_v1::{
    self, Mode as OutputPowerMode, ZwlrOutputPowerV1,
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
};

use crate::state::{ClientState, LeafState};

const OUTPUT_POWER_MANAGER_VERSION: u32 = 1;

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

    /// Total number of tracked `zwlr_output_power_v1` control handles across all outputs.
    #[must_use]
    pub fn control_count(&self) -> usize {
        self.controls.values().map(Vec::len).sum()
    }
}

/// User data attached to each `zwlr_output_power_v1` resource.
#[derive(Debug, Clone)]
pub struct OutputPowerData {
    pub output_name: Option<String>,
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

impl GlobalDispatch<ZwlrOutputPowerManagerV1, ()> for LeafState {
    fn can_view(client: Client, _global_data: &()) -> bool {
        !ClientState::is_client_sandboxed(&client)
    }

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

fn remove_output_power_control(
    state: &mut LeafState,
    resource: &ZwlrOutputPowerV1,
    data: &OutputPowerData,
) {
    if let Some(ref output_name) = data.output_name {
        let remove_key = if let Some(controls) = state
            .output_power_manager_state
            .controls
            .get_mut(output_name)
        {
            controls.retain(|c| c != resource && c.is_alive());
            controls.is_empty()
        } else {
            false
        };
        if remove_key {
            state
                .output_power_manager_state
                .controls
                .remove(output_name);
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
                remove_output_power_control(state, resource, data);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwlrOutputPowerV1,
        data: &OutputPowerData,
    ) {
        remove_output_power_control(state, resource, data);
    }
}
