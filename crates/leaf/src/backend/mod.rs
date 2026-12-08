//! Compositor backends (headless test backend, nested `winit` backend, native `udev`/DRM TTY backend)
//! and shared backend session bootstrap helpers.

pub mod headless;
pub mod output_config;
pub mod udev;
pub mod winit;

use std::error::Error;
use std::sync::Arc;

use calloop::generic::Generic;
use calloop::{EventLoop, Interest, Mode, PostAction};
use smithay::reexports::wayland_server::Display;
use smithay::wayland::socket::ListeningSocketSource;
use tracing::{info, warn};

use crate::config_reload;
use crate::ipc;
use crate::state::{ClientState, LeafState};

/// Bind the Wayland listening socket (`WAYLAND_DISPLAY`), Unix domain IPC socket
/// (`LEAF_SOCKET`), and `wl_display` `calloop` poll descriptor, returning the bound
/// Wayland socket name.
pub(crate) fn bind_wayland_and_ipc(
    event_loop: &EventLoop<'static, LeafState>,
    display: &mut Display<LeafState>,
    state: &mut LeafState,
) -> Result<String, Box<dyn Error>> {
    let socket_source = ListeningSocketSource::new_auto()?;
    let socket_name = socket_source.socket_name().to_string_lossy().into_owned();
    state.wayland_display = Some(socket_name.clone());
    info!("listening on WAYLAND_DISPLAY={socket_name}");

    let mut accept_dh = display.handle();
    event_loop
        .handle()
        .insert_source(socket_source, move |client_stream, _, _| {
            if let Err(err) =
                accept_dh.insert_client(client_stream, Arc::new(ClientState::default()))
            {
                warn!("failed to accept Wayland client: {err}");
            }
        })?;

    let ipc_socket_path = ipc::default_socket_path(&socket_name)?;
    state.start_ipc(ipc_socket_path)?;

    let display_poll_fd = display.backend().poll_fd().try_clone_to_owned()?;
    event_loop.handle().insert_source(
        Generic::new(display_poll_fd, Interest::READ, Mode::Level),
        |_, _, _| Ok(PostAction::Continue),
    )?;

    Ok(socket_name)
}

/// Start rootless XWayland (non-fatal if unavailable), export session environment variables
/// (`WAYLAND_DISPLAY`, `XDG_CURRENT_DESKTOP=leaf`, `DISPLAY`), and launch `spawn-at-startup`
/// commands once Wayland, IPC, and outputs are initialized.
pub(crate) fn start_session_services(state: &mut LeafState) {
    if state.config.xwayland.enabled {
        if let Err(err) = state.start_xwayland() {
            warn!("failed to start XWayland (continuing without X11 support): {err}");
        }
    } else {
        info!(
            "XWayland disabled by configuration (xwayland.enabled = false); running pure-Wayland session"
        );
    }
    config_reload::export_session_environment(state);
    config_reload::run_startup_commands(state);
}
