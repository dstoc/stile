use std::io::{self, Read};
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::command::{
    Axis, Command, Direction, DropEdge, FloatsOp, LayerTarget, OutputConfigPatch, PowerMode,
    QueryKind, Rect, SplitOp, SubscribeTopic, ToggleMode, WarpTarget, WorkspaceTarget,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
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
        if self.warp {
            Some(true)
        } else if self.no_warp {
            Some(false)
        } else {
            None
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum RootSubcommand {
    /// Run the Stile window manager client against River.
    Run {
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = SessionMode::Desktop)]
        session: SessionMode,
    },
    /// Run the hidden-Waybar modifier-watch adapter.
    BarAdapter {
        #[arg(long)]
        pid: Option<u32>,
        #[arg(long)]
        unit: Option<String>,
    },
    /// Query current window manager state as JSON.
    Get { what: QueryKind },
    /// Focus a direction, layer, parent, child, or explicit window ID.
    Focus(FocusArgs),
    /// Move the selected tiled subtree or focused floating window in a direction.
    Move { direction: Direction },
    /// Manage split orientation or resize split dividers.
    Split(SplitArgs),
    /// Control floating state.
    Floating {
        #[arg(value_enum, default_value_t = ToggleMode::Toggle)]
        mode: ToggleMode,
        #[arg(long)]
        window: Option<String>,
    },
    /// Control fullscreen state.
    Fullscreen {
        #[arg(value_enum, default_value_t = ToggleMode::Toggle)]
        mode: ToggleMode,
        #[arg(long)]
        window: Option<String>,
    },
    /// Close the focused or specified window.
    Close {
        #[arg(long)]
        window: Option<String>,
    },
    /// Switch workspaces or move the current workspace to another output.
    Workspace(WorkspaceArgs),
    /// Move the selected container or floating window to a workspace.
    MoveToWorkspace {
        target: String,
        #[arg(long)]
        follow: bool,
    },
    /// Focus, power, or configure a single output.
    Output(OutputArgs),
    /// Swap visible workspaces or configure multiple outputs in one batch.
    Outputs(OutputsArgs),
    /// Toggle, stash, or restore the global floating stash.
    Floats {
        #[arg(value_enum, default_value_t = FloatsOp::Toggle)]
        mode: FloatsOp,
    },
    /// Warp the cursor to a target.
    Cursor {
        #[command(subcommand)]
        cmd: CursorSubcommand,
    },
    /// Window operations (such as floating geometry override).
    Window {
        #[command(subcommand)]
        cmd: WindowSubcommand,
    },
    /// Place a node beside a target node.
    Place {
        #[arg(long)]
        json: String,
    },
    /// Execute a raw JSON command object.
    Request {
        #[arg(long)]
        json: String,
    },
    /// Subscribe to ordered revisioned state events.
    Subscribe { topics: Vec<SubscribeTopic> },
    /// Manage keyboard/mouse binding passthrough mode.
    Bindings {
        #[command(subcommand)]
        cmd: BindingsSubcommand,
    },
    /// Offline config validation.
    Config {
        #[command(subcommand)]
        cmd: ConfigSubcommand,
    },
    /// Reload configuration live.
    Reload,
    /// Exit the River Wayland session cleanly.
    Exit,
}

#[derive(Debug, Args)]
pub struct FocusArgs {
    #[arg(long)]
    pub window: Option<String>,
    pub target: Option<String>,
    pub extra: Option<String>,
}

#[derive(Debug, Args)]
pub struct SplitArgs {
    pub action: String,
    pub axis: Option<Axis>,
    #[arg(long)]
    pub node: Option<u64>,
    #[arg(long)]
    pub after: Option<u64>,
    #[arg(long, allow_hyphen_values = true)]
    pub delta: Option<i32>,
}

#[derive(Debug, Args)]
pub struct WorkspaceArgs {
    pub action: String,
    pub dest: Option<String>,
    #[arg(long)]
    pub direction: Option<Direction>,
}

#[derive(Debug, Args)]
pub struct OutputArgs {
    #[command(subcommand)]
    pub cmd: OutputSubcommand,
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

#[derive(Debug, Args)]
pub struct OutputsArgs {
    #[command(subcommand)]
    pub cmd: OutputsSubcommand,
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
        #[arg(default_value = "focused")]
        target: String,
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

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PlaceInput {
    node: u64,
    target: u64,
    edge: DropEdge,
}

fn read_json_arg(arg: &str) -> Result<String, String> {
    if arg == "-" {
        let mut s = String::new();
        io::stdin()
            .read_to_string(&mut s)
            .map_err(|e| format!("failed to read JSON from stdin: {e}"))?;
        Ok(s)
    } else {
        Ok(arg.to_owned())
    }
}

fn parse_ws_target(s: &str) -> Result<WorkspaceTarget, String> {
    match s {
        "next-on-output" | "next_on_output" => Ok(WorkspaceTarget::NextOnOutput),
        "prev-on-output" | "prev_on_output" => Ok(WorkspaceTarget::PrevOnOutput),
        _ => {
            let n: u32 = s
                .parse()
                .map_err(|_| format!("invalid workspace target '{s}'"))?;
            if n == 0 {
                return Err("workspace number must be >= 1".into());
            }
            Ok(WorkspaceTarget::Number(n))
        }
    }
}

pub fn to_command(sub: RootSubcommand) -> Result<Command, String> {
    Ok(match sub {
        RootSubcommand::Get { what } => Command::Get { what },
        RootSubcommand::Focus(args) => {
            if let Some(window) = args.window {
                Command::FocusWindow { window }
            } else {
                match args.target.as_deref() {
                    Some("left") => Command::Focus {
                        direction: Direction::Left,
                    },
                    Some("right") => Command::Focus {
                        direction: Direction::Right,
                    },
                    Some("up") => Command::Focus {
                        direction: Direction::Up,
                    },
                    Some("down") => Command::Focus {
                        direction: Direction::Down,
                    },
                    Some("parent") => Command::FocusParent {},
                    Some("child") => Command::FocusChild {},
                    Some("layer") => {
                        let layer = match args.extra.as_deref() {
                            Some("tiled") => LayerTarget::Tiled,
                            Some("floating") => LayerTarget::Floating,
                            Some("other") => LayerTarget::Other,
                            _ => return Err("focus layer requires tiled|floating|other".into()),
                        };
                        Command::FocusLayer { layer }
                    }
                    _ => return Err("invalid focus target".into()),
                }
            }
        }
        RootSubcommand::Move { direction } => Command::Move { direction },
        RootSubcommand::Split(args) => match args.action.as_str() {
            "horizontal" => Command::Split {
                axis: SplitOp::Horizontal,
            },
            "vertical" => Command::Split {
                axis: SplitOp::Vertical,
            },
            "toggle" => Command::Split {
                axis: SplitOp::Toggle,
            },
            "next" => Command::SplitNext {
                axis: args
                    .axis
                    .ok_or("split next requires horizontal or vertical")?,
            },
            "resize" => Command::SplitResize {
                node: args.node.ok_or("split resize requires --node")?,
                after: args.after.ok_or("split resize requires --after")?,
                delta: args.delta.ok_or("split resize requires --delta")?,
            },
            other => return Err(format!("unknown split subcommand '{other}'")),
        },
        RootSubcommand::Floating { mode, window } => Command::Floating { mode, window },
        RootSubcommand::Fullscreen { mode, window } => Command::Fullscreen { mode, window },
        RootSubcommand::Close { window } => Command::Close { window },
        RootSubcommand::Workspace(args) => {
            if args.action == "move-to-output" {
                Command::WorkspaceMoveToOutput {
                    output: args.dest,
                    direction: args.direction,
                }
            } else {
                Command::Workspace {
                    target: parse_ws_target(&args.action)?,
                }
            }
        }
        RootSubcommand::MoveToWorkspace { target, follow } => Command::MoveToWorkspace {
            target: parse_ws_target(&target)?,
            follow,
        },
        RootSubcommand::Output(args) => match args.cmd {
            OutputSubcommand::Focus { direction } => Command::OutputFocus { direction },
            OutputSubcommand::Power { mode, output } => Command::OutputPower { mode, output },
            OutputSubcommand::Configure { json } => {
                let text = read_json_arg(&json)?;
                let output: OutputConfigPatch =
                    serde_json::from_str(&text).map_err(|e| format!("invalid output JSON: {e}"))?;
                Command::OutputConfigure { output }
            }
        },
        RootSubcommand::Outputs(args) => match args.cmd {
            OutputsSubcommand::SwapWorkspaces { outputs } => {
                let pair = match outputs.len() {
                    0 => None,
                    2 => Some([outputs[0].clone(), outputs[1].clone()]),
                    _ => return Err("swap-workspaces takes either 0 or 2 output names".into()),
                };
                Command::OutputsSwapWorkspaces { outputs: pair }
            }
            OutputsSubcommand::Configure { json } => {
                let text = read_json_arg(&json)?;
                let outputs: Vec<OutputConfigPatch> = serde_json::from_str(&text)
                    .map_err(|e| format!("invalid outputs JSON: {e}"))?;
                Command::OutputsConfigure { outputs }
            }
        },
        RootSubcommand::Floats { mode } => Command::Floats { mode },
        RootSubcommand::Cursor {
            cmd: CursorSubcommand::Warp { target },
        } => {
            if target != "focused" {
                return Err(format!("unknown cursor warp target '{target}'"));
            }
            Command::CursorWarp {
                target: WarpTarget::Focused,
            }
        }
        RootSubcommand::Window {
            cmd: WindowSubcommand::Geometry { window, json },
        } => {
            let text = read_json_arg(&json)?;
            let rect: Rect =
                serde_json::from_str(&text).map_err(|e| format!("invalid rect JSON: {e}"))?;
            Command::WindowGeometry { window, rect }
        }
        RootSubcommand::Place { json } => {
            let text = read_json_arg(&json)?;
            let p: PlaceInput =
                serde_json::from_str(&text).map_err(|e| format!("invalid place JSON: {e}"))?;
            Command::Place {
                node: p.node,
                target: p.target,
                edge: p.edge,
            }
        }
        RootSubcommand::Request { json } => {
            let text = read_json_arg(&json)?;
            serde_json::from_str(&text).map_err(|e| format!("invalid command JSON: {e}"))?
        }
        RootSubcommand::Subscribe { topics } => Command::Subscribe { topics },
        RootSubcommand::Bindings {
            cmd: BindingsSubcommand::Passthrough { mode },
        } => Command::BindingsPassthrough { mode },
        RootSubcommand::Reload => Command::Reload {},
        RootSubcommand::Exit => Command::Exit {},
        RootSubcommand::Run { .. }
        | RootSubcommand::BarAdapter { .. }
        | RootSubcommand::Config { .. } => {
            return Err("internal subcommand does not serialize to IPC Command".into());
        }
    })
}
