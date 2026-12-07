//! Unix domain socket NDJSON IPC server and event subscription broadcaster.

pub mod server;

use std::env;
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use smithay::reexports::rustix::process as rustix_process;

pub use server::{
    DEFAULT_MAX_SUBSCRIBER_QUEUE_BYTES, DEFAULT_MAX_SUBSCRIBER_QUEUE_ITEMS, IpcClientId, IpcServer,
    MAX_IPC_CLIENTS, broadcast_events, start_server,
};

/// Resolve the default IPC socket path for a running Wayland display:
/// `$XDG_RUNTIME_DIR/leaf-<wayland-display>.sock` (falling back to a `0o700` per-UID
/// `$TMPDIR/leaf-<uid>` directory if `XDG_RUNTIME_DIR` is unset or empty).
#[must_use]
pub fn default_socket_path(wayland_display: &str) -> PathBuf {
    let base = match env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|dir| !dir.is_empty())
    {
        Some(dir) => PathBuf::from(dir),
        None => {
            let uid = rustix_process::geteuid().as_raw();
            let dir = env::temp_dir().join(format!("leaf-{uid}"));
            let _ = fs::create_dir_all(&dir);
            let _ = fs::set_permissions(&dir, Permissions::from_mode(0o700));
            dir
        }
    };
    base.join(format!("leaf-{wayland_display}.sock"))
}
