//! CLI integration tests for `leaf --generate-man` and the static `leaf-config(5)` man page.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn temp_dir(prefix: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("leaf-cli-man-{prefix}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn leaf_generate_man_succeeds_in_empty_env_without_logging_or_hardware() {
    let dir = temp_dir("empty-env");
    let _guard = TempDirGuard(dir.clone());
    let out_dir = dir.join("out").join("man");

    // Run with a completely empty environment (no XDG_RUNTIME_DIR, HOME, WAYLAND_DISPLAY, DISPLAY).
    let output = Command::new(env!("CARGO_BIN_EXE_leaf"))
        .env_clear()
        .args(["--generate-man", out_dir.to_str().expect("utf8 path")])
        .output()
        .expect("failed to execute leaf --generate-man");

    assert!(
        output.status.success(),
        "leaf --generate-man failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );

    let man_path = out_dir.join("leaf.1");
    let content = fs::read_to_string(&man_path).expect("leaf.1 should be generated");
    assert!(!content.trim().is_empty(), "leaf.1 must be non-empty");
    assert!(
        content.contains(".TH leaf 1"),
        "leaf.1 must contain valid .TH header; got:\n{}",
        &content[..content.len().min(300)]
    );
    assert!(content.contains(".SH NAME"));
    assert!(content.contains(".SH SYNOPSIS"));
    assert!(content.contains("generate-man") || content.contains("generate\\-man"));

    // Verify no leaf.log was created in the sandbox directory.
    assert!(!dir.join("leaf.log").exists());
    assert!(!out_dir.join("leaf.log").exists());
}

#[test]
fn leaf_version_flag_outputs_full_version_string() {
    let output = Command::new(env!("CARGO_BIN_EXE_leaf"))
        .env_clear()
        .arg("--version")
        .output()
        .expect("failed to execute leaf --version");

    assert!(
        output.status.success(),
        "leaf --version failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(stdout.trim(), format!("leaf {}", leaf_ipc::VERSION_STRING));
}

#[test]
fn leaf_config_5_man_page_is_valid_roff_and_documents_all_blocks() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let man_path = manifest_dir
        .join("..")
        .join("..")
        .join("docs")
        .join("man")
        .join("leaf-config.5");

    let content = fs::read_to_string(&man_path).expect("docs/man/leaf-config.5 should exist");
    assert!(
        !content.trim().is_empty(),
        "leaf-config.5 must be non-empty"
    );
    assert!(
        content.starts_with(".TH LEAF-CONFIG 5"),
        "leaf-config.5 must start with .TH LEAF-CONFIG 5"
    );
    assert!(content.contains(".SH NAME"));
    assert!(content.contains(".SH DESCRIPTION"));
    assert!(content.contains(".SH SEE ALSO"));

    for block in [
        "include",
        "general",
        "theme",
        "cursor",
        "input",
        "gestures",
        "output",
        "workspace",
        "xwayland",
        "spawn\\-at\\-startup",
        "switches",
        "window\\-rule",
        "binds",
        "mode",
        "allow\\-tearing",
    ] {
        assert!(
            content.contains(block),
            "leaf-config.5 should document `{block}`"
        );
    }
}
