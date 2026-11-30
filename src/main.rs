use std::{io::Read, path::PathBuf, process::ExitCode};

use clap::{Parser, Subcommand};
use stile::{
    command::{Command, IPC_PROTOCOL_VERSION, QueryKind, RequestEnvelope, SubscribeTopic},
    config::{load_and_validate, resolve_config_path},
    ipc::{resolve_socket_path, send_request, subscribe_stream, transport_error_json},
    river::RiverApp,
};

#[derive(Parser)]
struct Cli {
    #[arg(long)]
    socket: Option<PathBuf>,
    #[arg(long, action = clap::ArgAction::Set)]
    warp: Option<bool>,
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    Run {
        #[arg(long)]
        config: Option<PathBuf>,
    },
    Check {
        #[arg(long)]
        config: Option<PathBuf>,
    },
    Get {
        what: QueryKind,
    },
    Subscribe {
        topics: Vec<SubscribeTopic>,
    },
    Request {
        #[arg(long)]
        json: String,
    },
    Reload,
    Exit,
}

fn run(cli: Cli) -> Result<bool, String> {
    let command = match cli.action {
        Action::Run { config } => return RiverApp::run(config).map(|()| true),
        Action::Check { config } => {
            load_and_validate(&resolve_config_path(config.as_deref())?)?;
            println!("{}", serde_json::json!({"ok": true}));
            return Ok(true);
        }
        Action::Get { what } => Command::Get { what },
        Action::Subscribe { topics } => Command::Subscribe { topics },
        Action::Request { json } => {
            let mut input = json;
            if input == "-" {
                input.clear();
                std::io::stdin()
                    .read_to_string(&mut input)
                    .map_err(|e| e.to_string())?;
            }
            serde_json::from_str(&input).map_err(|e| e.to_string())?
        }
        Action::Reload => Command::Reload {},
        Action::Exit => Command::Exit {},
    };
    let socket = resolve_socket_path(cli.socket.as_deref())?;
    if let Command::Subscribe { topics } = command {
        subscribe_stream(&socket, topics, |line| {
            println!("{line}");
            true
        })?;
        return Ok(true);
    }
    let response = send_request(
        &socket,
        &RequestEnvelope {
            version: IPC_PROTOCOL_VERSION,
            id: 1,
            command,
            warp: cli.warp,
        },
    )?;
    println!(
        "{}",
        serde_json::to_string(&response).map_err(|e| e.to_string())?
    );
    Ok(response.ok)
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(err) => {
            println!("{}", transport_error_json(1, "error", &err));
            ExitCode::FAILURE
        }
    }
}
