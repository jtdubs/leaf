use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=LEAF_GIT_SHA");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let workspace_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .unwrap_or(&manifest_dir);

    emit_vcs_rerun_hints(workspace_root);

    let pkg_version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_string());
    let git_sha = env::var("LEAF_GIT_SHA")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| git_short_sha(workspace_root))
        .or_else(|| jj_short_sha(workspace_root));

    let full_version = match &git_sha {
        Some(sha) => {
            println!("cargo:rustc-env=LEAF_BUILD_GIT_SHA={sha}");
            format!("{pkg_version} ({sha})")
        }
        None => pkg_version,
    };
    println!("cargo:rustc-env=LEAF_BUILD_VERSION_STRING={full_version}");
}

fn emit_vcs_rerun_hints(workspace_root: &Path) {
    let git_head = workspace_root.join(".git/HEAD");
    if git_head.is_file() {
        println!("cargo:rerun-if-changed={}", git_head.display());
        if let Ok(head_contents) = fs::read_to_string(&git_head)
            && let Some(ref_path) = head_contents.trim().strip_prefix("ref: ")
        {
            let full_ref = workspace_root.join(".git").join(ref_path);
            if full_ref.exists() {
                println!("cargo:rerun-if-changed={}", full_ref.display());
            } else {
                let packed_refs = workspace_root.join(".git/packed-refs");
                if packed_refs.is_file() {
                    println!("cargo:rerun-if-changed={}", packed_refs.display());
                }
            }
        }
        return;
    }

    let jj_checkout = workspace_root.join(".jj/working_copy/checkout");
    if jj_checkout.is_file() {
        println!("cargo:rerun-if-changed={}", jj_checkout.display());
    }
}

fn git_short_sha(workspace_root: &Path) -> Option<String> {
    if !workspace_root.join(".git").exists() {
        return None;
    }
    let output = Command::new("git")
        .args(["rev-parse", "--short=7", "HEAD"])
        .current_dir(workspace_root)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8(output.stdout).ok()?;
    let trimmed = sha.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn jj_short_sha(workspace_root: &Path) -> Option<String> {
    if !workspace_root.join(".jj").exists() {
        return None;
    }
    let output = Command::new("jj")
        .args([
            "log",
            "-r",
            "@",
            "-T",
            "if(empty, parents.first().commit_id().short(7), commit_id.short(7))",
            "--no-graph",
            "--no-pager",
            "--color=never",
        ])
        .current_dir(workspace_root)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8(output.stdout).ok()?;
    let trimmed = sha.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}
