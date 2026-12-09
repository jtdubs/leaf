//! `leaf` Wayland compositor binary.

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{CommandFactory, Parser, ValueEnum};
use clap_mangen::Man;
use leaf::backend::{headless, udev, winit};
use leaf::config_reload::{self, ConfigSource};
use leaf::input::keybinds::CompiledKeymap;
use leaf::logging;
use leaf_config::{Config, Modifier};
use miette::Report;
use tracing::{error, info, warn};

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
    /// Standalone display-less backend with runtime virtual outputs (GPU render-node or `llvmpipe`).
    Headless,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectedBackend {
    Winit,
    Drm,
    Headless,
}

fn resolve_backend(
    requested: BackendArg,
    wayland_display: Option<&str>,
    x11_display: Option<&str>,
) -> SelectedBackend {
    match requested {
        BackendArg::Winit => SelectedBackend::Winit,
        BackendArg::Drm => SelectedBackend::Drm,
        BackendArg::Headless => SelectedBackend::Headless,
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
#[command(
    name = "leaf",
    version = leaf_ipc::VERSION_STRING,
    about = "Wayland tiling compositor"
)]
struct Cli {
    /// Path to a KDL configuration file (defaults to $XDG_CONFIG_HOME/leaf/config.kdl,
    /// then /etc/leaf/config.kdl, then built-in fallback defaults).
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,

    /// Compositor backend to run (`auto`, `winit`, `drm`, or `headless`).
    #[arg(long, value_enum, default_value_t = BackendArg::Auto)]
    backend: BackendArg,

    /// Number of initial virtual outputs (`VIRTUAL-1..=N`) to spawn when running with
    /// `--backend headless` (default: 1; `0` is allowed). Ignored with a warning on other backends.
    #[arg(long, value_name = "N")]
    virtual_outputs: Option<usize>,

    /// Override the primary modifier in nested `winit` mode so the host compositor does not
    /// intercept `Mod4` (`alt` or `super`).
    #[arg(long, value_enum)]
    nested_mod: Option<NestedMod>,

    /// Generate the `leaf(1)` man page into `OUT_DIR` and exit without initializing logging,
    /// configuration, or graphics hardware.
    #[arg(long, value_name = "OUT_DIR")]
    generate_man: Option<PathBuf>,
}

fn generate_man_page(out_dir: &Path) -> io::Result<()> {
    fs::create_dir_all(out_dir)?;
    let man = Man::new(Cli::command());
    let mut buffer = Vec::new();
    man.render(&mut buffer)?;
    fs::write(out_dir.join("leaf.1"), buffer)
}

fn load_startup_config(
    explicit_path: Option<PathBuf>,
) -> Result<(Config, Option<ConfigSource>), Report> {
    let source = match explicit_path {
        Some(path) => ConfigSource::Explicit(path),
        None => ConfigSource::default_lookup(),
    };
    let cfg = config_reload::load_startup_config(&source).map_err(Report::new)?;
    Ok((cfg, Some(source)))
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    if let Some(out_dir) = cli.generate_man {
        return match generate_man_page(&out_dir) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!(
                    "error: failed to generate man page in '{}': {err}",
                    out_dir.display()
                );
                ExitCode::FAILURE
            }
        };
    }

    // Mask SIGCHLD, SIGTERM, SIGINT, and SIGHUP before any driver/backend threads (EGL, Mesa,
    // libseat, XWayland) spawn so every thread inherits the mask and `calloop::signals::Signals`
    // receives all child-reap and termination signals via signalfd.
    leaf::state::mask_process_signals();
    let log_path = logging::init_logging();
    if let Some(ref path) = log_path {
        info!("logging initialized (file: {})", path.display());
    }
    leaf::state::store_and_increase_nofile_rlimit();

    let (config, config_source) = match load_startup_config(cli.config) {
        Ok(res) => res,
        Err(report) => {
            eprintln!("{report:?}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(err) = CompiledKeymap::try_compile(&config.modes) {
        eprintln!("error: invalid keybinding configuration: {err}");
        return ExitCode::FAILURE;
    }

    let wayland_display = env::var("WAYLAND_DISPLAY").ok();
    let x11_display = env::var("DISPLAY").ok();
    let selected = resolve_backend(
        cli.backend,
        wayland_display.as_deref(),
        x11_display.as_deref(),
    );

    if selected != SelectedBackend::Headless
        && let Some(count) = cli.virtual_outputs
    {
        warn!("--virtual-outputs {count} is only supported with `--backend headless`; ignoring");
    }

    match selected {
        SelectedBackend::Winit => {
            let nested_mod = cli.nested_mod.map(Modifier::from);
            let result = winit::run_winit(config, config_source, nested_mod);
            match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    error!("leaf winit backend exited with error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        SelectedBackend::Drm => {
            let result = udev::run_udev(config, config_source);
            config_reload::stop_session_target();
            match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    error!("leaf DRM/udev backend exited with error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        SelectedBackend::Headless => {
            let virtual_outputs = cli.virtual_outputs.unwrap_or(1);
            let result = headless::run_headless(config, config_source, virtual_outputs);
            match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    error!("leaf headless backend exited with error: {err}");
                    ExitCode::FAILURE
                }
            }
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
        assert_eq!(
            resolve_backend(BackendArg::Headless, Some("wayland-1"), Some(":0")),
            SelectedBackend::Headless
        );
        assert_eq!(
            resolve_backend(BackendArg::Headless, None, None),
            SelectedBackend::Headless
        );
    }
}
