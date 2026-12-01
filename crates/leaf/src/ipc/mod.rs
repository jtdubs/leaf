//! Unix domain socket NDJSON IPC server and event subscription broadcaster.

pub mod server;

use std::env;
use std::path::PathBuf;

pub use server::{
    DEFAULT_MAX_SUBSCRIBER_QUEUE_BYTES, DEFAULT_MAX_SUBSCRIBER_QUEUE_ITEMS, IpcClientId, IpcServer,
    broadcast_events, start_server,
};

/// Resolve the default IPC socket path for a running Wayland display:
/// `$XDG_RUNTIME_DIR/leaf-<wayland-display>.sock` (falling back to `$TMPDIR` if
/// `XDG_RUNTIME_DIR` is unset or empty).
#[must_use]
pub fn default_socket_path(wayland_display: &str) -> PathBuf {
    let base = env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|dir| !dir.is_empty())
        .map_or_else(env::temp_dir, PathBuf::from);
    base.join(format!("leaf-{wayland_display}.sock"))
}
