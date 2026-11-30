use std::path::Path;
use std::process::ExitCode;

use clap::Parser;
use serde_json::{Value, json};

use stile::cli::{Cli, ConfigSubcommand, RootSubcommand, to_command};
use stile::command::{Command, IPC_PROTOCOL_VERSION, RequestEnvelope};
use stile::config::{load_and_validate, resolve_config_path};
use stile::ipc::{first_response, resolve_socket_path, responses, transport_error_json};

fn config_summary(path: Option<&Path>) -> Result<Value, String> {
    let path = resolve_config_path(path)?;
    let cfg = load_and_validate(&path)?;
    Ok(json!({
        "ok": true,
        "config": path,
        "version": cfg.raw.version,
        "press_bindings": cfg.raw.bindings.press.len(),
        "release_bindings": cfg.raw.bindings.release.len(),
        "window_rules": cfg.raw.window_rules.len(),
        "outputs": cfg.raw.outputs.len(),
        "keymap_compiled": cfg.compiled_keymap.is_some(),
    }))
}

fn send(sub: RootSubcommand, path: Option<&Path>, warp: Option<bool>) -> Result<bool, String> {
    let command = to_command(sub).map_err(|e| transport_error_json(1, "invalid_arguments", &e))?;
    let socket = resolve_socket_path(path).map_err(|e| transport_error_json(1, "no_socket", &e))?;
    let transport = |e: String| transport_error_json(1, "transport_error", &e);
    let subscribe = matches!(command, Command::Subscribe { .. });
    let req = RequestEnvelope {
        version: IPC_PROTOCOL_VERSION,
        id: 1,
        command,
        warp: if subscribe { None } else { warp },
    };
    let lines = responses(&socket, &req).map_err(transport)?;
    if subscribe {
        for line in lines {
            let line = line.map_err(|e| transport(format!("subscription read error: {e}")))?;
            let line = line.trim_end_matches('\r');
            if !line.is_empty() {
                println!("{line}");
            }
        }
        return Ok(true);
    }
    let response = first_response(lines).map_err(transport)?;
    let line = serde_json::to_string(&response).map_err(|e| transport(e.to_string()))?;
    println!("{line}");
    Ok(response.ok)
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let warp = cli.warp_override();
    let ok = match cli.subcommand {
        RootSubcommand::Config(ConfigSubcommand::Check { config }) => {
            let result = config_summary(config.as_deref()).unwrap_or_else(
                |e| json!({ "ok": false, "error": { "code": "invalid_config", "message": e } }),
            );
            println!("{result}");
            result["ok"] == true
        }
        RootSubcommand::Run { config, session } => stile::river::RiverApp::run(config, session)
            .inspect_err(|e| eprintln!("stile run failed: {e}"))
            .is_ok(),
        sub => send(sub, cli.socket.as_deref(), warp).unwrap_or_else(|error| {
            println!("{error}");
            false
        }),
    };
    ExitCode::from(u8::from(!ok))
}
