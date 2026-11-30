use std::io::{self, Read};
use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

use crate::command::{
    Axis, Command, Direction, LayerTarget, PowerMode, SplitOp, ToggleMode, WarpTarget,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionMode {
    Desktop,
    Nested,
}

#[derive(Debug, Parser)]
#[command(name = "stile", about = "Stile Wayland window manager and CLI")]
pub struct Cli {
    /// Override Stile IPC socket path.
    #[arg(long, global = true)]
    pub socket: Option<PathBuf>,

    /// Force pointer warp after this command (when applicable).
    #[arg(long, global = true, conflicts_with = "no_warp")]
    pub warp: bool,

    /// Disable pointer warp after this command.
    #[arg(long, global = true, conflicts_with = "warp")]
    pub no_warp: bool,

    #[command(subcommand)]
    pub subcommand: RootSubcommand,
}

impl Cli {
    pub fn warp_override(&self) -> Option<bool> {
        (self.warp || self.no_warp).then_some(self.warp)
    }
}

#[derive(Debug, Subcommand)]
pub enum RootSubcommand {
    #[command(flatten)]
    Direct(Command),
    /// Run the Stile window manager client against River.
    Run {
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = SessionMode::Desktop)]
        session: SessionMode,
    },
    /// Focus a direction, layer, or explicit window ID.
    Focus {
        #[arg(long)]
        window: Option<String>,
        target: Option<String>,
        extra: Option<String>,
    },
    /// Manage split orientation.
    Split { action: String, axis: Option<Axis> },
    /// Switch workspaces or move the current workspace to another output.
    Workspace {
        action: String,
        dest: Option<String>,
        #[arg(long)]
        direction: Option<Direction>,
    },
    /// Move the focused window to a workspace.
    MoveToWorkspace {
        target: String,
        #[arg(long)]
        follow: bool,
    },
    /// Focus, power, or configure a single output.
    #[command(subcommand)]
    Output(OutputSubcommand),
    /// Swap visible workspaces or configure multiple outputs in one batch.
    #[command(subcommand)]
    Outputs(OutputsSubcommand),
    /// Warp the cursor to a target.
    #[command(subcommand)]
    Cursor(CursorSubcommand),
    /// Window operations (such as floating geometry override).
    #[command(subcommand)]
    Window(WindowSubcommand),
    /// Replace a workspace's tiled layout tree atomically from JSON.
    #[command(subcommand)]
    Tree(TreeSubcommand),
    /// Execute a raw JSON command object.
    Request {
        #[arg(long)]
        json: String,
    },
    /// Manage keyboard/mouse binding passthrough mode.
    #[command(subcommand)]
    Bindings(BindingsSubcommand),
    /// Offline config validation.
    #[command(subcommand)]
    Config(ConfigSubcommand),
    /// Checkpoint layout state and re-exec Stile in place.
    Restart {
        #[arg(long)]
        binary: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub enum OutputSubcommand {
    Focus {
        direction: Direction,
    },
    Power {
        mode: PowerMode,
        output: Option<String>,
    },
    Configure {
        #[arg(long)]
        json: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum OutputsSubcommand {
    SwapWorkspaces {
        outputs: Vec<String>,
    },
    Configure {
        #[arg(long)]
        json: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum CursorSubcommand {
    Warp {
        #[arg(value_enum, default_value_t = WarpTarget::Focused)]
        target: WarpTarget,
    },
}

#[derive(Debug, Subcommand)]
pub enum WindowSubcommand {
    Geometry {
        #[arg(long)]
        window: String,
        #[arg(long)]
        json: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum BindingsSubcommand {
    Passthrough {
        #[arg(value_enum, default_value_t = ToggleMode::Toggle)]
        mode: ToggleMode,
    },
}

#[derive(Debug, Subcommand)]
pub enum ConfigSubcommand {
    Check {
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub enum TreeSubcommand {
    Set {
        #[arg(long)]
        workspace: Option<u32>,
        #[arg(long)]
        json: String,
    },
}

fn parse_json_arg<T: serde::de::DeserializeOwned>(arg: &str, label: &str) -> Result<T, String> {
    let mut buf = String::new();
    let text = if arg == "-" {
        io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("failed to read JSON from stdin: {e}"))?;
        &buf
    } else {
        arg
    };
    serde_json::from_str(text).map_err(|e| format!("invalid {label} JSON: {e}"))
}

pub fn to_command(sub: RootSubcommand) -> Result<Command, String> {
    Ok(match sub {
        RootSubcommand::Direct(cmd) => cmd,
        RootSubcommand::Focus {
            window: Some(window),
            ..
        } => Command::FocusWindow { window },
        RootSubcommand::Focus { target, extra, .. } => match target.as_deref() {
            Some("layer") => Command::FocusLayer {
                layer: extra
                    .as_deref()
                    .and_then(|s| LayerTarget::from_str(s, false).ok())
                    .ok_or("focus layer requires tiled|floating|other")?,
            },
            Some(dir) => Command::Focus {
                direction: Direction::from_str(dir, false).map_err(|_| "invalid focus target")?,
            },
            None => return Err("invalid focus target".into()),
        },
        RootSubcommand::Split { action, axis } if action == "next" => Command::SplitNext {
            axis: axis.ok_or("split next requires horizontal or vertical")?,
        },
        RootSubcommand::Split { action, .. } => Command::Split {
            axis: SplitOp::from_str(&action, false)
                .map_err(|_| format!("unknown split subcommand '{action}'"))?,
        },
        RootSubcommand::Workspace {
            action,
            dest,
            direction,
        } if action == "move-to-output" => Command::WorkspaceMoveToOutput {
            output: dest,
            direction,
        },
        RootSubcommand::Workspace { action, .. } => Command::Workspace {
            target: action.parse()?,
        },
        RootSubcommand::MoveToWorkspace { target, follow } => Command::MoveToWorkspace {
            target: target.parse()?,
            follow,
        },
        RootSubcommand::Output(cmd) => match cmd {
            OutputSubcommand::Focus { direction } => Command::OutputFocus { direction },
            OutputSubcommand::Power { mode, output } => Command::OutputPower { mode, output },
            OutputSubcommand::Configure { json } => Command::OutputConfigure {
                output: parse_json_arg(&json, "output")?,
            },
        },
        RootSubcommand::Outputs(cmd) => match cmd {
            OutputsSubcommand::SwapWorkspaces { outputs } => {
                let pair = match outputs.len() {
                    0 => None,
                    2 => Some([outputs[0].clone(), outputs[1].clone()]),
                    _ => return Err("swap-workspaces takes either 0 or 2 output names".into()),
                };
                Command::OutputsSwapWorkspaces { outputs: pair }
            }
            OutputsSubcommand::Configure { json } => Command::OutputsConfigure {
                outputs: parse_json_arg(&json, "outputs")?,
            },
        },
        RootSubcommand::Cursor(CursorSubcommand::Warp { target }) => Command::CursorWarp { target },
        RootSubcommand::Window(WindowSubcommand::Geometry { window, json }) => {
            Command::WindowGeometry {
                window,
                rect: parse_json_arg(&json, "rect")?,
            }
        }
        RootSubcommand::Tree(TreeSubcommand::Set { workspace, json }) => Command::TreeSet {
            workspace,
            root: parse_json_arg(&json, "tree")?,
        },
        RootSubcommand::Request { json } => parse_json_arg(&json, "command")?,
        RootSubcommand::Bindings(BindingsSubcommand::Passthrough { mode }) => {
            Command::BindingsPassthrough { mode }
        }
        RootSubcommand::Restart { binary } => Command::Restart {
            binary: binary
                .map(|p| {
                    if p.as_os_str().is_empty() {
                        return Err("binary path must not be empty".to_owned());
                    }
                    let path = if p.is_absolute() {
                        p
                    } else {
                        std::env::current_dir()
                            .map_err(|e| format!("failed to resolve binary path: {e}"))?
                            .join(p)
                    };
                    Ok(path.to_string_lossy().into_owned())
                })
                .transpose()?,
        },
        RootSubcommand::Run { .. } | RootSubcommand::Config(_) => {
            return Err("internal subcommand does not serialize to IPC Command".into());
        }
    })
}
