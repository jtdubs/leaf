//! `leaf` Wayland compositor binary.

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use leaf::backend::winit;
use leaf_config::{Config, Modifier, load_from_path};
use miette::Report;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Clone, Copy, ValueEnum)]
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

#[derive(Debug, Parser)]
#[command(name = "leaf", version, about = "BSP Wayland tiling compositor")]
struct Cli {
    /// Path to a KDL configuration file (defaults to $XDG_CONFIG_HOME/leaf/config.kdl).
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,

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
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let cli = Cli::parse();
    let (config, config_path) = match load_startup_config(cli.config) {
        Ok(res) => res,
        Err(report) => {
            eprintln!("{report:?}");
            return ExitCode::FAILURE;
        }
    };

    let nested_mod = cli.nested_mod.map(Modifier::from);
    if let Err(err) = winit::run_winit(config, config_path, nested_mod) {
        error!("leaf winit backend exited with error: {err}");
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}
