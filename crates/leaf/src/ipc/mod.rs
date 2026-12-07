//! Unix domain socket NDJSON IPC server and event subscription broadcaster.

pub mod server;

use std::env;
use std::fs::{self, DirBuilder, Permissions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use smithay::reexports::rustix::process as rustix_process;

pub use server::{
    DEFAULT_MAX_SUBSCRIBER_QUEUE_BYTES, DEFAULT_MAX_SUBSCRIBER_QUEUE_ITEMS, IpcClientId, IpcServer,
    MAX_IPC_CLIENTS, broadcast_events, start_server,
};

/// Ensure `dir` exists as a non-symlink directory owned by `expected_uid` with mode `0o700`.
pub(crate) fn ensure_owned_private_dir(dir: &Path, expected_uid: u32) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err),
    }

    let meta = fs::symlink_metadata(dir)?;
    if !meta.file_type().is_dir() {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            format!(
                "IPC fallback directory '{}' is not a regular directory",
                dir.display()
            ),
        ));
    }
    if meta.uid() != expected_uid {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            format!(
                "IPC fallback directory '{}' is owned by uid {} (expected {expected_uid})",
                dir.display(),
                meta.uid()
            ),
        ));
    }
    if (meta.mode() & 0o777) != 0o700 {
        fs::set_permissions(dir, Permissions::from_mode(0o700))?;
        let recheck = fs::symlink_metadata(dir)?;
        if !recheck.file_type().is_dir()
            || recheck.uid() != expected_uid
            || (recheck.mode() & 0o777) != 0o700
        {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                format!(
                    "failed to enforce 0o700 permissions on IPC fallback directory '{}'",
                    dir.display()
                ),
            ));
        }
    }
    Ok(())
}

/// Resolve the default IPC socket path for a running Wayland display:
/// `$XDG_RUNTIME_DIR/leaf-<wayland-display>.sock` (falling back to a verified `0o700` per-UID
/// `$TMPDIR/leaf-<uid>` directory if `XDG_RUNTIME_DIR` is unset or empty).
pub fn default_socket_path(wayland_display: &str) -> io::Result<PathBuf> {
    let base = match env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|dir| !dir.is_empty())
    {
        Some(dir) => PathBuf::from(dir),
        None => {
            let uid = rustix_process::geteuid().as_raw();
            let dir = env::temp_dir().join(format!("leaf-{uid}"));
            ensure_owned_private_dir(&dir, uid)?;
            dir
        }
    };
    Ok(base.join(format!("leaf-{wayland_display}.sock")))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn unique_tmp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        env::temp_dir().join(format!(
            "leaf-ipc-dir-test-{label}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn ensure_owned_private_dir_creates_and_enforces_0700() {
        let root = unique_tmp_dir("ok");
        fs::create_dir_all(&root).unwrap();
        let target = root.join("leaf-uid");
        let uid = rustix_process::geteuid().as_raw();

        ensure_owned_private_dir(&target, uid).expect("should create and verify dir");
        let meta = fs::symlink_metadata(&target).unwrap();
        assert!(meta.file_type().is_dir());
        assert_eq!(meta.uid(), uid);
        assert_eq!(meta.mode() & 0o777, 0o700);

        // Relax permissions and verify ensure_owned_private_dir tightens them back to 0o700.
        fs::set_permissions(&target, Permissions::from_mode(0o755)).unwrap();
        ensure_owned_private_dir(&target, uid).expect("should tighten permissions to 0o700");
        assert_eq!(fs::symlink_metadata(&target).unwrap().mode() & 0o777, 0o700);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ensure_owned_private_dir_rejects_symlink_and_wrong_uid() {
        let root = unique_tmp_dir("reject");
        fs::create_dir_all(&root).unwrap();
        let real_dir = root.join("real");
        fs::create_dir(&real_dir).unwrap();
        let link = root.join("link");
        symlink(&real_dir, &link).unwrap();

        let uid = rustix_process::geteuid().as_raw();
        let err = ensure_owned_private_dir(&link, uid).expect_err("symlink must be rejected");
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);

        let wrong_uid = uid.wrapping_add(1);
        let err = ensure_owned_private_dir(&real_dir, wrong_uid)
            .expect_err("mismatched uid must be rejected");
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);

        let _ = fs::remove_dir_all(&root);
    }
}
