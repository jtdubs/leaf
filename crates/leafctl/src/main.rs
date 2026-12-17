//! `leafctl` — zero-Smithay IPC CLI and offline KDL config validator for `leaf`.

mod cli;
mod client;
mod format;
mod waybar;

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{env, fs};

use clap::{CommandFactory, Parser};
use clap_complete::Shell;
use clap_mangen::Man;
use leaf_core::{CoreAction, LayoutTemplate};
use leaf_ipc::{Query, Request, ResponseData, ShellAction, VersionSnapshot};
use miette::Report;

use crate::cli::{Cli, Command, LayoutCommand, RuleCommand};

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(AppError::Config(err)) => {
            eprintln!("{:?}", Report::new(err));
            ExitCode::FAILURE
        }
        Err(AppError::Message(msg)) => {
            eprintln!("error: {msg}");
            ExitCode::FAILURE
        }
    }
}

enum AppError {
    Config(leaf_config::ConfigError),
    Message(String),
}

impl From<client::ClientError> for AppError {
    fn from(err: client::ClientError) -> Self {
        Self::Message(err.to_string())
    }
}

impl From<serde_json::Error> for AppError {
    fn from(err: serde_json::Error) -> Self {
        Self::Message(format!("failed to format JSON output: {err}"))
    }
}

fn run(cli: Cli) -> Result<(), AppError> {
    match cli.command {
        Command::Validate(args) => {
            let path = resolve_config_path(args.config.as_deref())?;
            leaf_config::load_from_path(&path).map_err(AppError::Config)?;
            println!("Configuration valid: {}", path.display());
            Ok(())
        }
        Command::Version => execute_version_command(cli.socket.as_deref(), cli.json),
        Command::Completions(args) => {
            let shell = Shell::from(args.shell);
            let mut cmd = Cli::command();
            let bin_name = cmd.get_name().to_string();
            clap_complete::generate(shell, &mut cmd, bin_name, &mut io::stdout());
            Ok(())
        }
        Command::Man(args) => {
            fs::create_dir_all(&args.out_dir).map_err(|err| {
                AppError::Message(format!(
                    "failed to create man output directory '{}': {err}",
                    args.out_dir.display()
                ))
            })?;
            let man = Man::new(Cli::command());
            let mut buffer = Vec::new();
            man.render(&mut buffer).map_err(|err| {
                AppError::Message(format!("failed to render leafctl man page: {err}"))
            })?;
            let out_path = args.out_dir.join("leafctl.1");
            fs::write(&out_path, buffer).map_err(|err| {
                AppError::Message(format!(
                    "failed to write man page '{}': {err}",
                    out_path.display()
                ))
            })?;
            Ok(())
        }
        Command::Subscribe(args) => {
            let socket_path = client::resolve_socket_path(cli.socket.as_deref())?;
            let kinds = cli::expand_event_kinds(&args.events);
            let stdout = io::stdout();
            let mut handle = stdout.lock();
            client::subscribe(&socket_path, kinds, |event| {
                let line = format::format_event(&event, cli.json)
                    .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
                writeln!(handle, "{line}")?;
                handle.flush()
            })?;
            Ok(())
        }
        Command::Waybar => {
            waybar::run(cli.socket.as_deref())?;
            Ok(())
        }
        Command::Query(args) => {
            let req = Request::Query(cli::query_from_command(args.target));
            execute_query_request(cli.socket.as_deref(), &req, cli.json)
        }
        Command::Rule(args) => match args.command {
            RuleCommand::List => execute_query_request(
                cli.socket.as_deref(),
                &Request::Query(Query::Rules),
                cli.json,
            ),
            RuleCommand::Add(add) => {
                let rule = cli::rule_from_add_args(*add).map_err(AppError::Message)?;
                let req = Request::Action(ShellAction::Core(CoreAction::AddOneShotRule { rule }));
                execute_action_request(cli.socket.as_deref(), &req, cli.json)
            }
            RuleCommand::Clear => {
                let req = Request::Action(ShellAction::Core(CoreAction::ClearOneShotRules));
                execute_action_request(cli.socket.as_deref(), &req, cli.json)
            }
        },
        Command::Layout(args) => match args.command {
            LayoutCommand::Save {
                workspace,
                all,
                with_apps,
            } => {
                let req = Request::LayoutSave {
                    workspace,
                    all,
                    with_apps,
                };
                execute_query_request(cli.socket.as_deref(), &req, true)
            }
            LayoutCommand::Restore {
                workspace,
                file,
                spawn,
                replace,
            } => {
                let raw_json = match file {
                    Some(path) => fs::read_to_string(&path).map_err(|err| {
                        AppError::Message(format!(
                            "failed to read layout file '{}': {err}",
                            path.display()
                        ))
                    })?,
                    None => {
                        let mut buf = String::new();
                        io::stdin().read_to_string(&mut buf).map_err(|err| {
                            AppError::Message(format!(
                                "failed to read layout JSON from stdin: {err}"
                            ))
                        })?;
                        buf
                    }
                };
                let template: LayoutTemplate = serde_json::from_str(&raw_json)
                    .map_err(|err| AppError::Message(format!("invalid layout JSON: {err}")))?;
                let req = Request::LayoutRestore {
                    template,
                    workspace,
                    spawn,
                    replace,
                };
                execute_action_request(cli.socket.as_deref(), &req, cli.json)
            }
        },
        Command::Spawn(args) => execute_action_request(
            cli.socket.as_deref(),
            &Request::Action(ShellAction::Spawn { argv: args.argv }),
            cli.json,
        ),
        Command::Node(args) => {
            let req = cli::request_from_node(args).map_err(AppError::Message)?;
            execute_action_request(cli.socket.as_deref(), &req, cli.json)
        }
        Command::Workspace(args) => {
            let req = cli::request_from_workspace(args.command);
            execute_action_request(cli.socket.as_deref(), &req, cli.json)
        }
        Command::Ring(args) => {
            let req = cli::request_from_ring(args.command);
            execute_action_request(cli.socket.as_deref(), &req, cli.json)
        }
        Command::Hud(args) => {
            let req = cli::request_from_hud(args.command);
            execute_action_request(cli.socket.as_deref(), &req, cli.json)
        }
        Command::Monitor(args) => {
            let req = cli::request_from_monitor(args.command);
            execute_action_request(cli.socket.as_deref(), &req, cli.json)
        }
        Command::Output(args) => {
            let prints_data = matches!(args.command, cli::OutputCommand::Create { .. });
            let req = cli::request_from_output(args.command);
            if prints_data {
                execute_query_request(cli.socket.as_deref(), &req, cli.json)
            } else {
                execute_action_request(cli.socket.as_deref(), &req, cli.json)
            }
        }
        Command::Input(args) => {
            let req = cli::request_from_input(args.command).map_err(AppError::Message)?;
            execute_action_request(cli.socket.as_deref(), &req, cli.json)
        }
        Command::Reload => execute_action_request(
            cli.socket.as_deref(),
            &Request::Action(ShellAction::ReloadConfig),
            cli.json,
        ),
        Command::Exit => execute_action_request(
            cli.socket.as_deref(),
            &Request::Action(ShellAction::Exit),
            cli.json,
        ),
    }
}

fn execute_version_command(socket_override: Option<&Path>, json: bool) -> Result<(), AppError> {
    let client_version = leaf_ipc::current_version_snapshot();
    let compositor_version = match query_compositor_version(socket_override) {
        Ok(ver) => Some(ver),
        Err(err) if socket_override.is_some() => return Err(err),
        Err(_) => None,
    };
    let rendered =
        format::format_version_summary(&client_version, compositor_version.as_ref(), json)?;
    println!("{rendered}");
    Ok(())
}

fn query_compositor_version(socket_override: Option<&Path>) -> Result<VersionSnapshot, AppError> {
    let socket_path = client::resolve_socket_path(socket_override)?;
    let resp = client::send_request(&socket_path, &Request::Query(Query::Version))?;
    if !resp.is_ok() {
        return Err(AppError::Message(resp.error.unwrap_or_else(|| {
            "compositor returned an unspecified error".to_string()
        })));
    }
    match resp.data {
        Some(ResponseData::Version(ver)) => Ok(ver),
        _ => Err(AppError::Message(
            "compositor returned an unexpected response to version query".to_string(),
        )),
    }
}

fn execute_query_request(
    socket_override: Option<&Path>,
    request: &Request,
    json: bool,
) -> Result<(), AppError> {
    let socket_path = client::resolve_socket_path(socket_override)?;
    let resp = client::send_request(&socket_path, request)?;
    if !resp.is_ok() {
        return Err(AppError::Message(resp.error.unwrap_or_else(|| {
            "compositor returned an unspecified error".to_string()
        })));
    }
    if let Some(data) = resp.data {
        let rendered = format::format_response_data(&data, json)?;
        println!("{rendered}");
    }
    Ok(())
}

fn execute_action_request(
    socket_override: Option<&Path>,
    request: &Request,
    json: bool,
) -> Result<(), AppError> {
    let socket_path = client::resolve_socket_path(socket_override)?;
    let resp = client::send_request(&socket_path, request)?;
    if !resp.is_ok() {
        return Err(AppError::Message(resp.error.unwrap_or_else(|| {
            "compositor returned an unspecified error".to_string()
        })));
    }
    if json {
        println!("{}", serde_json::to_string(&resp)?);
    }
    Ok(())
}

fn resolve_config_path(explicit: Option<&Path>) -> Result<PathBuf, AppError> {
    let xdg_config_home = env::var("XDG_CONFIG_HOME").ok();
    let home = env::var("HOME").ok();
    resolve_config_path_from(explicit, xdg_config_home.as_deref(), home.as_deref())
}

fn resolve_config_path_from(
    explicit: Option<&Path>,
    xdg_config_home: Option<&str>,
    home: Option<&str>,
) -> Result<PathBuf, AppError> {
    if let Some(path) = explicit {
        return Ok(path.to_path_buf());
    }
    if let Some(dir) = xdg_config_home.filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(dir).join("leaf").join("config.kdl"));
    }
    if let Some(home_dir) = home.filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(home_dir)
            .join(".config")
            .join("leaf")
            .join("config.kdl"));
    }
    Err(AppError::Message(
        "could not determine default config path: pass --config <path> or set $XDG_CONFIG_HOME / $HOME"
            .to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_path_resolution() {
        let explicit = PathBuf::from("/etc/leaf/config.kdl");
        assert_eq!(
            resolve_config_path_from(Some(&explicit), Some("/xdg"), Some("/home/u"))
                .ok()
                .unwrap(),
            explicit
        );
        assert_eq!(
            resolve_config_path_from(None, Some("/xdg"), Some("/home/u"))
                .ok()
                .unwrap(),
            PathBuf::from("/xdg/leaf/config.kdl")
        );
        assert_eq!(
            resolve_config_path_from(None, Some(""), Some("/home/u"))
                .ok()
                .unwrap(),
            PathBuf::from("/home/u/.config/leaf/config.kdl")
        );
        assert!(resolve_config_path_from(None, None, None).is_err());
    }
}
