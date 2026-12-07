//! Unix domain socket NDJSON IPC client for `leafctl`.

use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{env, fs};

use leaf_ipc::{EventKind, IpcEvent, ProtocolError, Request, Response};
use thiserror::Error;

/// Default socket read/write timeout for one-shot IPC requests.
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Errors returned by the `leafctl` IPC client.
#[derive(Debug, Error)]
pub enum ClientError {
    #[error(
        "could not locate leaf IPC socket: set $LEAF_SOCKET, pass --socket <path>, or ensure $WAYLAND_DISPLAY is set"
    )]
    SocketNotFound,
    #[error("failed to connect to leaf IPC socket at {path}: {source}")]
    Connect {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("IPC I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("IPC protocol error: {0}")]
    Protocol(#[from] ProtocolError),
    #[error("compositor closed IPC connection without sending a response")]
    UnexpectedEof,
    #[error("{0}")]
    Remote(String),
}

/// Resolve the IPC Unix socket path using:
/// 1. Explicit `--socket <path>` override
/// 2. `$LEAF_SOCKET`
/// 3. `$XDG_RUNTIME_DIR/leaf-$WAYLAND_DISPLAY.sock` (or `$TMPDIR/leaf-<uid>/leaf-$WAYLAND_DISPLAY.sock`
///    when `XDG_RUNTIME_DIR` is unset or empty)
pub fn resolve_socket_path(explicit: Option<&Path>) -> Result<PathBuf, ClientError> {
    let leaf_socket = env::var("LEAF_SOCKET").ok();
    let xdg_runtime_dir = env::var("XDG_RUNTIME_DIR").ok();
    let wayland_display = env::var("WAYLAND_DISPLAY").ok();

    resolve_socket_path_from(
        explicit,
        leaf_socket.as_deref(),
        xdg_runtime_dir.as_deref(),
        wayland_display.as_deref(),
    )
}

/// Pure helper for socket path resolution (for deterministic unit testing).
pub fn resolve_socket_path_from(
    explicit: Option<&Path>,
    leaf_socket: Option<&str>,
    xdg_runtime_dir: Option<&str>,
    wayland_display: Option<&str>,
) -> Result<PathBuf, ClientError> {
    if let Some(path) = explicit {
        return Ok(path.to_path_buf());
    }
    if let Some(sock) = leaf_socket.filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(sock));
    }
    if let Some(display) = wayland_display.filter(|s| !s.is_empty()) {
        let base = match xdg_runtime_dir.filter(|s| !s.is_empty()) {
            Some(runtime_dir) => PathBuf::from(runtime_dir),
            None => {
                let uid = fs::metadata("/proc/self")
                    .map(|m| m.uid())
                    .map_err(|_| ClientError::SocketNotFound)?;
                env::temp_dir().join(format!("leaf-{uid}"))
            }
        };
        return Ok(base.join(format!("leaf-{display}.sock")));
    }
    Err(ClientError::SocketNotFound)
}

/// Send a single NDJSON [`Request`] over the Unix domain socket and decode one [`Response`].
pub fn send_request(socket_path: &Path, request: &Request) -> Result<Response, ClientError> {
    let mut stream = UnixStream::connect(socket_path).map_err(|source| ClientError::Connect {
        path: socket_path.to_path_buf(),
        source,
    })?;
    stream.set_read_timeout(Some(DEFAULT_REQUEST_TIMEOUT))?;
    stream.set_write_timeout(Some(DEFAULT_REQUEST_TIMEOUT))?;

    let encoded = leaf_ipc::encode_line(request)?;
    stream.write_all(encoded.as_bytes())?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let bytes = reader.read_line(&mut line)?;
    if bytes == 0 {
        return Err(ClientError::UnexpectedEof);
    }

    let response: Response = leaf_ipc::decode_line(&line)?;
    Ok(response)
}

/// Subscribe to a stream of [`IpcEvent`]s.
///
/// Sends `Request::Subscribe(events)`, verifies the initial `{ "ok": true }` acknowledgment line,
/// and invokes `on_event` for each subsequent NDJSON event until EOF or a broken pipe on stdout.
pub fn subscribe<F>(
    socket_path: &Path,
    events: Vec<EventKind>,
    mut on_event: F,
) -> Result<(), ClientError>
where
    F: FnMut(IpcEvent) -> io::Result<()>,
{
    let mut stream = UnixStream::connect(socket_path).map_err(|source| ClientError::Connect {
        path: socket_path.to_path_buf(),
        source,
    })?;

    let req = Request::Subscribe(events);
    let encoded = leaf_ipc::encode_line(&req)?;
    stream.write_all(encoded.as_bytes())?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut ack_line = String::new();
    let ack_bytes = reader.read_line(&mut ack_line)?;
    if ack_bytes == 0 {
        return Err(ClientError::UnexpectedEof);
    }

    let ack: Response = leaf_ipc::decode_line(&ack_line)?;
    if !ack.is_ok() {
        return Err(ClientError::Remote(ack.error.unwrap_or_else(|| {
            "subscribe request rejected by compositor".to_string()
        })));
    }

    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        let event: IpcEvent = leaf_ipc::decode_line(&line)?;
        match on_event(event) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::BrokenPipe => break,
            Err(err) => return Err(ClientError::Io(err)),
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_path_resolution_priority() {
        let explicit = PathBuf::from("/tmp/custom.sock");
        assert_eq!(
            resolve_socket_path_from(
                Some(&explicit),
                Some("/tmp/env.sock"),
                Some("/run/user/1000"),
                Some("wayland-1"),
            )
            .unwrap(),
            explicit
        );

        assert_eq!(
            resolve_socket_path_from(
                None,
                Some("/tmp/env.sock"),
                Some("/run/user/1000"),
                Some("wayland-1"),
            )
            .unwrap(),
            PathBuf::from("/tmp/env.sock")
        );

        assert_eq!(
            resolve_socket_path_from(None, Some(""), Some("/run/user/1000"), Some("wayland-1"))
                .unwrap(),
            PathBuf::from("/run/user/1000/leaf-wayland-1.sock")
        );

        assert!(matches!(
            resolve_socket_path_from(None, None, Some("/run/user/1000"), None),
            Err(ClientError::SocketNotFound)
        ));
    }
}
