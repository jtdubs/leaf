//! `leaf` Wayland compositor binary.

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use leaf::backend::{udev, winit};
use leaf::logging;
use leaf_config::{Config, Modifier, load_from_path};
use miette::Report;
use tracing::{error, info};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum NestedMod {
    Alt,
    Super,
}

impl From<NestedMod> for Modifier {
    fn from(value: NestedMod) -> Self {
        match value {
            NestedMod::Alt => Modifier::Alt,
            NestedMod::Super => Modifier::Super,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
enum BackendArg {
    /// Automatically select `winit` when `WAYLAND_DISPLAY` or `DISPLAY` is set, otherwise `drm`.
    #[default]
    Auto,
    /// Nested Wayland/X11 window backend via `winit`.
    Winit,
    /// Native bare-metal TTY backend via `udev`/`drm`/`gbm`/`libseat`.
    Drm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectedBackend {
    Winit,
    Drm,
}

fn resolve_backend(
    requested: BackendArg,
    wayland_display: Option<&str>,
    x11_display: Option<&str>,
) -> SelectedBackend {
    match requested {
        BackendArg::Winit => SelectedBackend::Winit,
        BackendArg::Drm => SelectedBackend::Drm,
        BackendArg::Auto => {
            let has_wayland = wayland_display.is_some_and(|v| !v.is_empty());
            let has_x11 = x11_display.is_some_and(|v| !v.is_empty());
            if has_wayland || has_x11 {
                SelectedBackend::Winit
            } else {
                SelectedBackend::Drm
            }
        }
    }
}

#[derive(Debug, Parser)]
#[command(name = "leaf", version, about = "BSP Wayland tiling compositor")]
struct Cli {
    /// Path to a KDL configuration file (defaults to $XDG_CONFIG_HOME/leaf/config.kdl).
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,

    /// Compositor backend to run (`auto`, `winit`, or `drm`).
    #[arg(long, value_enum, default_value_t = BackendArg::Auto)]
    backend: BackendArg,

    /// Override the primary modifier in nested `winit` mode so the host compositor does not
    /// intercept `Mod4` (`alt` or `super`).
    #[arg(long, value_enum)]
    nested_mod: Option<NestedMod>,
}

fn default_config_path() -> Option<PathBuf> {
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join("leaf").join("config.kdl"));
    }
    env::var("HOME").ok().filter(|h| !h.is_empty()).map(|home| {
        PathBuf::from(home)
            .join(".config")
            .join("leaf")
            .join("config.kdl")
    })
}

fn load_startup_config(
    explicit_path: Option<PathBuf>,
) -> Result<(Config, Option<PathBuf>), Report> {
    if let Some(path) = explicit_path {
        info!("loading config from {}", path.display());
        let cfg = load_from_path(&path).map_err(Report::new)?;
        return Ok((cfg, Some(path)));
    }

    let default_path = default_config_path();
    if let Some(ref path) = default_path
        && path.exists()
    {
        info!("loading config from {}", path.display());
        let cfg = load_from_path(path).map_err(Report::new)?;
        return Ok((cfg, default_path));
    }

    info!("no config file found at default path; using built-in Config::default()");
    Ok((Config::default(), default_path))
}

fn main() -> ExitCode {
    // Mask SIGCHLD before any driver/backend threads (EGL, Mesa, libseat, XWayland) spawn so
    // every thread inherits the mask and `calloop::signals::Signals` receives all SIGCHLD events.
    leaf::state::mask_sigchld_for_process();
    let log_path = logging::init_logging();
    if let Some(ref path) = log_path {
        info!("logging initialized (file: {})", path.display());
    }

    let cli = Cli::parse();
    let (config, config_path) = match load_startup_config(cli.config) {
        Ok(res) => res,
        Err(report) => {
            eprintln!("{report:?}");
            return ExitCode::FAILURE;
        }
    };

    let wayland_display = env::var("WAYLAND_DISPLAY").ok();
    let x11_display = env::var("DISPLAY").ok();
    let selected = resolve_backend(
        cli.backend,
        wayland_display.as_deref(),
        x11_display.as_deref(),
    );

    match selected {
        SelectedBackend::Winit => {
            let nested_mod = cli.nested_mod.map(Modifier::from);
            if let Err(err) = winit::run_winit(config, config_path, nested_mod) {
                error!("leaf winit backend exited with error: {err}");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        SelectedBackend::Drm => {
            if let Err(err) = udev::run_udev(config, config_path) {
                error!("leaf DRM/udev backend exited with error: {err}");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_backend_auto_selects_winit_or_drm() {
        assert_eq!(
            resolve_backend(BackendArg::Auto, Some("wayland-1"), None),
            SelectedBackend::Winit
        );
        assert_eq!(
            resolve_backend(BackendArg::Auto, None, Some(":0")),
            SelectedBackend::Winit
        );
        assert_eq!(
            resolve_backend(BackendArg::Auto, None, None),
            SelectedBackend::Drm
        );
        assert_eq!(
            resolve_backend(BackendArg::Auto, Some(""), Some("")),
            SelectedBackend::Drm
        );
        assert_eq!(
            resolve_backend(BackendArg::Drm, Some("wayland-1"), Some(":0")),
            SelectedBackend::Drm
        );
        assert_eq!(
            resolve_backend(BackendArg::Winit, None, None),
            SelectedBackend::Winit
        );
    }
}
