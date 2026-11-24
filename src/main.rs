use std::process::ExitCode;

use clap::Parser;
use serde_json::json;

use stile::cli::{Cli, ConfigSubcommand, RootSubcommand, to_command};
use stile::command::{Command, IPC_PROTOCOL_VERSION, RequestEnvelope};
use stile::config::{load_and_validate, resolve_config_path};
use stile::ipc::{resolve_socket_path, send_request, subscribe_stream, transport_error_json};

fn main() -> ExitCode {
    let cli = Cli::parse();
    let socket_override = cli.socket.clone();
    let warp_override = cli.warp_override();

    match cli.subcommand {
        RootSubcommand::Config {
            cmd: ConfigSubcommand::Check { config },
        } => match resolve_config_path(config.as_deref())
            .and_then(|p| load_and_validate(&p).map(|cfg| (p, cfg)))
        {
            Ok((path, cfg)) => {
                println!(
                    "{}",
                    json!({
                        "ok": true,
                        "config": path,
                        "version": cfg.raw.version,
                        "press_bindings": cfg.press_bindings.len(),
                        "release_bindings": cfg.release_bindings.len(),
                        "window_rules": cfg.raw.window_rules.len(),
                        "outputs": cfg.raw.outputs.len(),
                        "keymap_compiled": cfg.compiled_keymap.is_some(),
                    })
                );
                ExitCode::SUCCESS
            }
            Err(err) => {
                println!(
                    "{}",
                    json!({ "ok": false, "error": { "code": "invalid_config", "message": err } })
                );
                ExitCode::FAILURE
            }
        },
        RootSubcommand::Run { config, session } => {
            if let Err(err) = stile::river::RiverApp::run(config, session) {
                eprintln!("stile run failed: {err}");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        RootSubcommand::BarAdapter { pid, unit } => {
            if let Err(err) = stile::session::run_bar_adapter(pid, unit, socket_override) {
                eprintln!("stile bar-adapter failed: {err}");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        other => {
            let cmd = match to_command(other) {
                Ok(c) => c,
                Err(msg) => {
                    println!("{}", transport_error_json(1, "invalid_arguments", &msg));
                    return ExitCode::FAILURE;
                }
            };
            let socket = match resolve_socket_path(socket_override.as_deref()) {
                Ok(p) => p,
                Err(msg) => {
                    println!("{}", transport_error_json(1, "no_socket", &msg));
                    return ExitCode::FAILURE;
                }
            };

            if let Command::Subscribe { topics } = cmd {
                return match subscribe_stream(&socket, topics, |line| {
                    println!("{line}");
                    true
                }) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(msg) => {
                        println!("{}", transport_error_json(1, "transport_error", &msg));
                        ExitCode::FAILURE
                    }
                };
            }

            let req = RequestEnvelope {
                version: IPC_PROTOCOL_VERSION,
                id: 1,
                command: cmd,
                warp: warp_override,
            };
            match send_request(&socket, &req) {
                Ok(resp) => {
                    println!(
                        "{}",
                        serde_json::to_string(&resp).unwrap_or_else(|_| "{}".to_owned())
                    );
                    if resp.ok {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::FAILURE
                    }
                }
                Err(msg) => {
                    println!("{}", transport_error_json(req.id, "transport_error", &msg));
                    ExitCode::FAILURE
                }
            }
        }
    }
}
