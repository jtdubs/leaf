//! `zwlr_output_manager_v1` (`kanshi`, `wdisplays`) Wayland protocol handlers.

mod config;
mod heads;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use smithay::reexports::wayland_protocols_wlr::output_management::v1::server::zwlr_output_head_v1::{
    self, ZwlrOutputHeadV1,
};
use smithay::reexports::wayland_protocols_wlr::output_management::v1::server::zwlr_output_manager_v1::{
    self, ZwlrOutputManagerV1,
};
use smithay::reexports::wayland_protocols_wlr::output_management::v1::server::zwlr_output_mode_v1::{
    self, ZwlrOutputModeV1,
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};

use crate::backend::output_config::ConnectorMode;
use crate::state::{ClientState, LeafState};

pub use self::config::{
    OutputConfigData, OutputConfigHeadData, PendingOutputConfig, RequestedHeadConfig,
};
pub use self::heads::{
    OutputHeadState, on_non_udev_output_added, on_non_udev_output_removed,
    on_non_udev_output_updated, set_head_modes, set_head_vrr_capable, sync_heads,
    vrr_mode_to_adaptive_sync,
};

use self::config::OutputConfigInner;
use self::heads::introduce_head;

const OUTPUT_MANAGER_VERSION: u32 = 4;

pub(super) struct ClientHeadHandle {
    pub(super) resource: ZwlrOutputHeadV1,
    pub(super) modes: Vec<(ConnectorMode, ZwlrOutputModeV1)>,
    pub(super) last_sent: OutputHeadState,
}

pub(super) struct TrackedManager {
    pub(super) resource: ZwlrOutputManagerV1,
    pub(super) heads: HashMap<String, ClientHeadHandle>,
}

/// Registered `zwlr_output_manager_v1` Wayland global and connected-head registry.
pub struct OutputManagementState {
    global: GlobalId,
    pub(super) serial: u32,
    pub(super) heads: BTreeMap<String, OutputHeadState>,
    pub(super) managers: Vec<TrackedManager>,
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

    /// Number of currently tracked `zwlr_output_manager_v1` client instances.
    #[must_use]
    pub fn manager_count(&self) -> usize {
        self.managers.len()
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

impl GlobalDispatch<ZwlrOutputManagerV1, ()> for LeafState {
    fn can_view(client: Client, _global_data: &()) -> bool {
        !ClientState::is_client_sandboxed(&client)
    }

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

    fn destroyed(state: &mut Self, _client: ClientId, resource: &ZwlrOutputManagerV1, _data: &()) {
        state
            .output_management_state
            .managers
            .retain(|m| m.resource != *resource);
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
