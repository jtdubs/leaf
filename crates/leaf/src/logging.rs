//! Crash-safe structured logging to stderr and `$XDG_RUNTIME_DIR/leaf.log`, plus a
//! panic hook that persists backtraces and invokes a registered TTY/session teardown callback.

use std::backtrace::Backtrace;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once};
use std::{env, panic, thread};

use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::{self, MakeWriter};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

type TeardownCallback = Box<dyn FnOnce() + Send + 'static>;

static LOG_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);
static TEARDOWN_CALLBACK: Mutex<Option<TeardownCallback>> = Mutex::new(None);
static PANIC_HOOK_INSTALLED: Once = Once::new();

/// Shared file writer used by the file `tracing_subscriber` layer.
#[derive(Clone)]
struct SharedFileWriter {
    file: Arc<Mutex<File>>,
}

struct SharedFileGuard {
    file: Arc<Mutex<File>>,
}

impl Write for SharedFileGuard {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut guard = self
            .file
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut guard = self
            .file
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.flush()
    }
}

impl<'a> MakeWriter<'a> for SharedFileWriter {
    type Writer = SharedFileGuard;

    fn make_writer(&'a self) -> Self::Writer {
        SharedFileGuard {
            file: Arc::clone(&self.file),
        }
    }
}

/// Resolve the compositor log file path (`$XDG_RUNTIME_DIR/leaf.log`) from an optional
/// `XDG_RUNTIME_DIR` value.
#[must_use]
pub fn resolve_log_path(xdg_runtime_dir: Option<&str>) -> Option<PathBuf> {
    xdg_runtime_dir
        .filter(|dir| !dir.is_empty())
        .map(|dir| PathBuf::from(dir).join("leaf.log"))
}

/// Rotate an existing `leaf.log` to `leaf.log.old` and open a fresh truncated log file so
/// long-lived sessions do not fill `$XDG_RUNTIME_DIR` tmpfs.
fn open_rotated_log(path: &Path) -> io::Result<File> {
    if path.exists() {
        let backup = path.with_extension("log.old");
        let _ = std::fs::rename(path, &backup);
    }
    OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
}

/// Initialize structured logging to stderr (respecting `RUST_LOG`, defaulting to `info`) and
/// `$XDG_RUNTIME_DIR/leaf.log` (falling back gracefully if unset or unwritable), and install
/// the crash-safe panic hook.
///
/// Returns the active log file path if file logging was successfully initialized.
pub fn init_logging() -> Option<PathBuf> {
    let runtime_dir = env::var("XDG_RUNTIME_DIR").ok();
    let log_path = resolve_log_path(runtime_dir.as_deref());

    let opened_log: Option<(PathBuf, Arc<Mutex<File>>)> =
        log_path.and_then(|path| match open_rotated_log(&path) {
            Ok(file) => Some((path, Arc::new(Mutex::new(file)))),
            Err(err) => {
                eprintln!(
                    "leaf: warning: failed to open log file '{}': {err} (continuing with stderr only)",
                    path.display()
                );
                None
            }
        });

    let active_path = opened_log.as_ref().map(|(p, _)| p.clone());
    if let Ok(mut guard) = LOG_PATH.lock() {
        *guard = active_path.clone();
    }

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let stderr_layer = fmt::layer().with_writer(io::stderr);
    let file_layer = opened_log.map(|(_, file)| {
        fmt::layer()
            .with_ansi(false)
            .with_writer(SharedFileWriter { file })
    });

    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(stderr_layer)
        .with(file_layer)
        .try_init();

    install_panic_hook();
    active_path
}

/// Register a TTY/session teardown callback to be invoked if the compositor panics,
/// ensuring bare-metal crashes do not leave the TTY or DRM session wedged.
pub fn register_teardown_callback(cb: impl FnOnce() + Send + 'static) {
    let mut guard = TEARDOWN_CALLBACK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = Some(Box::new(cb));
}

/// Clear any registered teardown callback (for clean normal shutdown).
pub fn clear_teardown_callback() {
    let mut guard = TEARDOWN_CALLBACK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = None;
}

/// Take and invoke the registered teardown callback at most once.
fn invoke_teardown_callback() {
    let cb = {
        let mut guard = TEARDOWN_CALLBACK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.take()
    };
    if let Some(teardown) = cb {
        teardown();
    }
}

/// Extract a human-readable message from a panic payload.
#[must_use]
pub fn extract_panic_payload(info: &PanicHookInfo<'_>) -> String {
    if let Some(s) = info.payload().downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

/// Format a structured panic report from raw components.
#[must_use]
pub fn format_panic_message(
    thread_name: &str,
    location: Option<(&str, u32, u32)>,
    payload: &str,
    backtrace: &str,
) -> String {
    let loc_str = match location {
        Some((file, line, col)) => format!("{file}:{line}:{col}"),
        None => "unknown location".to_string(),
    };
    format!(
        "\n=== leaf panic ===\nthread '{thread_name}' panicked at {loc_str}:\n{payload}\nbacktrace:\n{backtrace}\n==================\n"
    )
}

/// Format a panic report from a [`PanicHookInfo`] and captured [`Backtrace`].
#[must_use]
pub fn format_panic_report(info: &PanicHookInfo<'_>, backtrace: &Backtrace) -> String {
    let current = thread::current();
    let thread_name = current.name().unwrap_or("<unnamed>");
    let location = info
        .location()
        .map(|loc| (loc.file(), loc.line(), loc.column()));
    let payload = extract_panic_payload(info);
    format_panic_message(thread_name, location, &payload, &backtrace.to_string())
}

/// Append a formatted panic report to `log_path` and flush it to disk.
pub fn write_panic_to_log(log_path: &Path, report: &str) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)?;
    file.write_all(report.as_bytes())?;
    file.flush()
}

fn install_panic_hook() {
    PANIC_HOOK_INSTALLED.call_once(|| {
        panic::set_hook(Box::new(|info| {
            let backtrace = Backtrace::force_capture();
            let report = format_panic_report(info, &backtrace);

            let _ = io::stderr().write_all(report.as_bytes());
            let _ = io::stderr().flush();

            let log_path = LOG_PATH
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            if let Some(path) = log_path {
                let _ = write_panic_to_log(&path, &report);
            }

            invoke_teardown_callback();
        }));
    });
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn resolve_log_path_handles_set_empty_and_unset() {
        assert_eq!(
            resolve_log_path(Some("/run/user/1000")),
            Some(PathBuf::from("/run/user/1000/leaf.log"))
        );
        assert_eq!(resolve_log_path(Some("")), None);
        assert_eq!(resolve_log_path(None), None);
    }

    #[test]
    fn format_panic_message_includes_location_payload_and_backtrace() {
        let report = format_panic_message(
            "main",
            Some(("crates/leaf/src/main.rs", 42, 9)),
            "unexpected DRM state",
            "   0: leaf::main",
        );
        assert!(report.contains("leaf panic"));
        assert!(report.contains("thread 'main' panicked at crates/leaf/src/main.rs:42:9:"));
        assert!(report.contains("unexpected DRM state"));
        assert!(report.contains("0: leaf::main"));
    }

    #[test]
    fn write_panic_to_log_creates_file_in_temp_runtime_dir() {
        let temp_dir = env::temp_dir().join(format!("leaf-logging-test-{}", process::id()));
        fs::create_dir_all(&temp_dir).expect("create temp runtime dir");

        let log_path = resolve_log_path(Some(temp_dir.to_str().unwrap())).unwrap();
        let report = format_panic_message(
            "worker",
            Some(("crates/leaf/src/backend/udev.rs", 10, 5)),
            "simulated crash",
            "   0: test_frame",
        );
        write_panic_to_log(&log_path, &report).expect("write panic report");

        let contents = fs::read_to_string(&log_path).expect("read leaf.log");
        assert!(contents.contains("simulated crash"));
        assert!(contents.contains("crates/leaf/src/backend/udev.rs:10:5"));
        assert!(contents.contains("test_frame"));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn teardown_callback_invoked_at_most_once() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        register_teardown_callback(move || {
            hits_clone.fetch_add(1, Ordering::SeqCst);
        });

        invoke_teardown_callback();
        invoke_teardown_callback();
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        clear_teardown_callback();
    }

    #[test]
    fn open_rotated_log_rotates_existing_file_and_truncates_new() {
        let temp_dir = env::temp_dir().join(format!("leaf-log-rotate-test-{}", process::id()));
        fs::create_dir_all(&temp_dir).expect("create temp dir");
        let log_path = temp_dir.join("leaf.log");
        let old_path = temp_dir.join("leaf.log.old");

        fs::write(&log_path, "previous session logs\n").expect("seed leaf.log");
        let mut fresh = open_rotated_log(&log_path).expect("rotate and open fresh leaf.log");
        writeln!(fresh, "new session line").expect("write new session line");
        fresh.flush().expect("flush fresh log");

        assert_eq!(
            fs::read_to_string(&old_path).expect("read leaf.log.old"),
            "previous session logs\n"
        );
        assert_eq!(
            fs::read_to_string(&log_path).expect("read leaf.log"),
            "new session line\n"
        );

        let _ = fs::remove_dir_all(&temp_dir);
    }
}
