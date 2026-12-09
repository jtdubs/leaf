//! In-process headless Wayland compositor harness for automated `wayland-client` tests.

use std::io;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use calloop::EventLoop;
use leaf_config::Config;
use leaf_core::MonitorId;
use smithay::output::{PhysicalProperties, Subpixel};
use smithay::reexports::wayland_server::Display;
use smithay::utils::Transform;

use crate::state::{ClientState, LeafState};

/// Default CRTC gamma LUT size advertised on virtual headless outputs.
pub const DEFAULT_HEADLESS_GAMMA_SIZE: u32 = 256;

/// Self-contained headless compositor combining `Display<LeafState>`, `EventLoop<LeafState>`,
/// and [`LeafState`] so integration tests can drive real `wayland-client` connections in-process.
pub struct HeadlessCompositor {
    event_loop: EventLoop<'static, LeafState>,
    display: Display<LeafState>,
    state: LeafState,
}

impl HeadlessCompositor {
    /// Create a fresh headless compositor with the given configuration and zero initial outputs.
    #[must_use]
    pub fn new(config: Config) -> Self {
        let event_loop = EventLoop::try_new().expect("failed to create calloop event loop");
        let display = Display::new().expect("failed to create Wayland display");
        let state = LeafState::new(display.handle(), event_loop.handle(), config)
            .expect("failed to initialize LeafState");
        Self {
            event_loop,
            display,
            state,
        }
    }

    /// Bind and start the Unix domain socket IPC server on this headless compositor's `calloop`.
    pub fn start_ipc(&mut self, socket_path: PathBuf) -> io::Result<PathBuf> {
        self.state.start_ipc(socket_path)
    }

    /// Create a `UnixStream` pair, register the server end as a new Wayland client,
    /// and return the client socket ready for `wayland_client::Connection::from_socket`.
    pub fn connect_client(&mut self) -> io::Result<UnixStream> {
        let (client_stream, server_stream) = UnixStream::pair()?;
        self.display
            .handle()
            .insert_client(server_stream, Arc::new(ClientState::default()))?;
        Ok(client_stream)
    }

    /// Add a virtual output (`wl_output` global + `leaf-core` monitor) with the default
    /// headless gamma LUT size and flush clients.
    pub fn add_output(
        &mut self,
        name: impl Into<String>,
        physical_size: (i32, i32),
        scale: f64,
        position: (i32, i32),
    ) -> MonitorId {
        let mid = self.state.add_output(
            name.into(),
            physical_size,
            60_000,
            scale,
            position,
            Transform::Normal,
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "leaf".into(),
                model: "virtual".into(),
                serial_number: "unknown".into(),
            },
        );
        self.state
            .set_output_gamma_size(mid, DEFAULT_HEADLESS_GAMMA_SIZE);
        self.state.flush_ipc_events();
        self.flush();
        mid
    }

    /// Override the advertised gamma LUT size for a virtual headless output (`0` = unsupported).
    pub fn set_output_gamma_size(&mut self, monitor_id: MonitorId, gamma_size: u32) {
        self.state.set_output_gamma_size(monitor_id, gamma_size);
        self.flush();
    }

    /// Remove a virtual output (hot-unplug) and flush clients.
    pub fn remove_output(&mut self, monitor_id: MonitorId) -> bool {
        let removed = self.state.remove_output(monitor_id);
        self.state.flush_ipc_events();
        self.flush();
        removed
    }

    /// Update an existing virtual output's mode, scale, or position and flush clients.
    pub fn update_output_geometry(
        &mut self,
        monitor_id: MonitorId,
        physical_size: (i32, i32),
        scale: f64,
        position: (i32, i32),
    ) {
        self.state.update_output_geometry(
            monitor_id,
            physical_size,
            60_000,
            scale,
            position,
            Transform::Normal,
        );
        self.state.flush_ipc_events();
        self.flush();
    }

    /// Dispatch pending Wayland client requests and calloop sources, broadcast IPC events,
    /// and flush outgoing Wayland events.
    pub fn dispatch(&mut self) {
        self.display
            .dispatch_clients(&mut self.state)
            .expect("Wayland display dispatch failed");
        self.event_loop
            .dispatch(Some(Duration::ZERO), &mut self.state)
            .expect("calloop dispatch failed");
        self.state.flush_ipc_events();
        self.flush();
    }

    /// Flush buffered Wayland events to all connected clients.
    pub fn flush(&mut self) {
        self.display
            .flush_clients()
            .expect("Wayland display flush failed");
    }

    #[must_use]
    pub fn state(&self) -> &LeafState {
        &self.state
    }

    pub fn state_mut(&mut self) -> &mut LeafState {
        &mut self.state
    }
}
