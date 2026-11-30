use clap::{Parser, Subcommand};
use std::path::PathBuf;
use stile::command::{Command, IPC_PROTOCOL_VERSION, QueryKind, RequestEnvelope};
use stile::{config, ipc, river};
#[derive(Parser)]
struct Cli {
    #[arg(long)]
    socket: Option<PathBuf>,
    #[command(subcommand)]
    action: Action,
}
#[derive(Subcommand)]
enum Action {
    Run {
        #[arg(long)]
        config: Option<PathBuf>,
    },
    Get {
        what: QueryKind,
    },
    Request {
        #[arg(long)]
        json: String,
    },
}
fn run() -> Result<bool, String> {
    let cli = Cli::parse();
    let command = match cli.action {
        Action::Run { config: path } => {
            let config_path = config::resolve_config_path(path.as_deref())?;
            let cfg = if path.is_some() || config_path.exists() {
                config::load_and_validate(&config_path)?
            } else {
                config::ValidatedConfig::default()
            };
            river::RiverApp::run(cfg)?;
            return Ok(true);
        }
        Action::Get { what } => Command::Get { what },
        Action::Request { json } => {
            serde_json::from_str(&json).map_err(|e| format!("invalid command: {e}"))?
        }
    };
    let socket = ipc::resolve_socket_path(cli.socket.as_deref())?;
    let response = ipc::send_request(
        &socket,
        &RequestEnvelope {
            version: IPC_PROTOCOL_VERSION,
            id: 1,
            warp: None,
            command,
        },
    )?;
    println!("{}", serde_json::to_string(&response).unwrap());
    Ok(response.ok)
}
fn main() {
    match run() {
        Ok(true) => {}
        Ok(false) => std::process::exit(1),
        Err(msg) => {
            eprintln!("{msg}");
            std::process::exit(1)
        }
    }
}
