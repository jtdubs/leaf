//! Compositor backends (headless test backend, nested `winit` backend, native `udev`/DRM TTY backend)
//! and shared backend session bootstrap helpers.

pub mod headless;
pub mod output_config;
pub mod udev;
pub mod virtual_output;
pub mod winit;

use std::error::Error;
use std::mem;
use std::ptr;
use std::sync::Arc;

use calloop::generic::Generic;
use calloop::{EventLoop, Interest, Mode, PostAction};
use smithay::reexports::wayland_server::Display;
use smithay::wayland::socket::ListeningSocketSource;
use tracing::{debug, info, warn};

use crate::config_reload;
use crate::dbus::DbusBridge;
use crate::ipc;
use crate::state::{ClientState, LeafState};

/// Default per-client `libwayland-server` ring buffer capacity (`1 MiB`), preventing
/// high-polling-rate input devices and bursty clients from overflowing the default 4 KiB buffer.
const WAYLAND_DEFAULT_MAX_BUFFER_SIZE: usize = 1024 * 1024;

/// Dynamically resolve and invoke `wl_display_set_default_max_buffer_size` (added in
/// `libwayland-server` 1.23) to raise the per-client buffer cap to 1 MiB. Gracefully no-ops
/// on older `libwayland-server` versions.
pub(crate) fn set_wayland_default_max_buffer_size(display: &mut Display<LeafState>) {
    // SAFETY:
    // - `dlopen(..., RTLD_NOLOAD | RTLD_LAZY)` only inspects already-loaded shared objects
    //   without loading new libraries.
    // - `wl_display_set_default_max_buffer_size` has C ABI signature
    //   `void (*)(struct wl_display *, size_t)` in `wayland-server-core.h` (>= 1.23).
    // - `display.backend().handle().display_ptr()` is a valid non-null `struct wl_display *`
    //   for the lifetime of `display`.
    // - `dlclose` is only called on non-null handles returned by `dlopen`.
    unsafe {
        let mut sym = ptr::null_mut();
        for name in [ptr::null(), c"libwayland-server.so.0".as_ptr()] {
            let lib = libc::dlopen(name, libc::RTLD_NOLOAD | libc::RTLD_LAZY);
            if !lib.is_null() {
                sym = libc::dlsym(lib, c"wl_display_set_default_max_buffer_size".as_ptr());
                libc::dlclose(lib);
                if !sym.is_null() {
                    break;
                }
            }
        }
        if sym.is_null() {
            debug!(
                "wl_display_set_default_max_buffer_size unavailable (libwayland < 1.23); skipping"
            );
            return;
        }
        let func: unsafe extern "C" fn(*mut libc::c_void, libc::size_t) = mem::transmute(sym);
        let display_ptr = display.backend().handle().display_ptr();
        func(display_ptr.cast(), WAYLAND_DEFAULT_MAX_BUFFER_SIZE);
        debug!(
            "set libwayland-server default max buffer size to {} bytes",
            WAYLAND_DEFAULT_MAX_BUFFER_SIZE
        );
    }
}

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
    if state.manages_user_session && state.dbus.is_none() {
        state.dbus = Some(DbusBridge::start(&state.loop_handle));
    }
    config_reload::run_startup_commands(state);
}
