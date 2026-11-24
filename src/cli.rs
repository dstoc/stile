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
    Get { what: CliQueryKind },
    /// Focus a direction, layer, parent, child, or explicit window ID.
    Focus(FocusArgs),
    /// Move the selected tiled subtree or focused floating window in a direction.
    Move { direction: CliDirection },
    /// Manage split orientation or resize split dividers.
    Split(SplitArgs),
    /// Control floating state.
    Floating {
        #[arg(value_enum, default_value_t = CliToggleMode::Toggle)]
        mode: CliToggleMode,
        #[arg(long)]
        window: Option<String>,
    },
    /// Control fullscreen state.
    Fullscreen {
        #[arg(value_enum, default_value_t = CliToggleMode::Toggle)]
        mode: CliToggleMode,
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
        #[arg(value_enum, default_value_t = CliFloatsOp::Toggle)]
        mode: CliFloatsOp,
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
    Subscribe { topics: Vec<CliSubscribeTopic> },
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
    pub axis: Option<CliAxis>,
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
    pub direction: Option<CliDirection>,
}

#[derive(Debug, Args)]
pub struct OutputArgs {
    #[command(subcommand)]
    pub cmd: OutputSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum OutputSubcommand {
    Focus {
        direction: CliDirection,
    },
    Power {
        mode: CliPowerMode,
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
        #[arg(value_enum, default_value_t = CliToggleMode::Toggle)]
        mode: CliToggleMode,
    },
}

#[derive(Debug, Subcommand)]
pub enum ConfigSubcommand {
    Check {
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliDirection {
    Left,
    Right,
    Up,
    Down,
}

impl From<CliDirection> for Direction {
    fn from(d: CliDirection) -> Self {
        match d {
            CliDirection::Left => Direction::Left,
            CliDirection::Right => Direction::Right,
            CliDirection::Up => Direction::Up,
            CliDirection::Down => Direction::Down,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliAxis {
    Horizontal,
    Vertical,
}

impl From<CliAxis> for Axis {
    fn from(a: CliAxis) -> Self {
        match a {
            CliAxis::Horizontal => Axis::Horizontal,
            CliAxis::Vertical => Axis::Vertical,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliToggleMode {
    Toggle,
    On,
    Off,
}

impl From<CliToggleMode> for ToggleMode {
    fn from(m: CliToggleMode) -> Self {
        match m {
            CliToggleMode::Toggle => ToggleMode::Toggle,
            CliToggleMode::On => ToggleMode::On,
            CliToggleMode::Off => ToggleMode::Off,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliFloatsOp {
    Toggle,
    Stash,
    Restore,
}

impl From<CliFloatsOp> for FloatsOp {
    fn from(o: CliFloatsOp) -> Self {
        match o {
            CliFloatsOp::Toggle => FloatsOp::Toggle,
            CliFloatsOp::Stash => FloatsOp::Stash,
            CliFloatsOp::Restore => FloatsOp::Restore,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliPowerMode {
    On,
    Off,
}

impl From<CliPowerMode> for PowerMode {
    fn from(m: CliPowerMode) -> Self {
        match m {
            CliPowerMode::On => PowerMode::On,
            CliPowerMode::Off => PowerMode::Off,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliQueryKind {
    State,
    Windows,
    Workspaces,
    Outputs,
    Tree,
    Focused,
    Floats,
    Config,
    Capabilities,
}

impl From<CliQueryKind> for QueryKind {
    fn from(q: CliQueryKind) -> Self {
        match q {
            CliQueryKind::State => QueryKind::State,
            CliQueryKind::Windows => QueryKind::Windows,
            CliQueryKind::Workspaces => QueryKind::Workspaces,
            CliQueryKind::Outputs => QueryKind::Outputs,
            CliQueryKind::Tree => QueryKind::Tree,
            CliQueryKind::Focused => QueryKind::Focused,
            CliQueryKind::Floats => QueryKind::Floats,
            CliQueryKind::Config => QueryKind::Config,
            CliQueryKind::Capabilities => QueryKind::Capabilities,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliSubscribeTopic {
    Focus,
    Workspace,
    Output,
    Window,
    Modifiers,
    Lock,
    Passthrough,
    Config,
}

impl From<CliSubscribeTopic> for SubscribeTopic {
    fn from(t: CliSubscribeTopic) -> Self {
        match t {
            CliSubscribeTopic::Focus => SubscribeTopic::Focus,
            CliSubscribeTopic::Workspace => SubscribeTopic::Workspace,
            CliSubscribeTopic::Output => SubscribeTopic::Output,
            CliSubscribeTopic::Window => SubscribeTopic::Window,
            CliSubscribeTopic::Modifiers => SubscribeTopic::Modifiers,
            CliSubscribeTopic::Lock => SubscribeTopic::Lock,
            CliSubscribeTopic::Passthrough => SubscribeTopic::Passthrough,
            CliSubscribeTopic::Config => SubscribeTopic::Config,
        }
    }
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
        RootSubcommand::Get { what } => Command::Get { what: what.into() },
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
        RootSubcommand::Move { direction } => Command::Move {
            direction: direction.into(),
        },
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
            "next" => {
                let axis = args
                    .axis
                    .ok_or("split next requires horizontal or vertical")?;
                Command::SplitNext { axis: axis.into() }
            }
            "resize" => Command::SplitResize {
                node: args.node.ok_or("split resize requires --node")?,
                after: args.after.ok_or("split resize requires --after")?,
                delta: args.delta.ok_or("split resize requires --delta")?,
            },
            other => return Err(format!("unknown split subcommand '{other}'")),
        },
        RootSubcommand::Floating { mode, window } => Command::Floating {
            mode: mode.into(),
            window,
        },
        RootSubcommand::Fullscreen { mode, window } => Command::Fullscreen {
            mode: mode.into(),
            window,
        },
        RootSubcommand::Close { window } => Command::Close { window },
        RootSubcommand::Workspace(args) => {
            if args.action == "move-to-output" {
                Command::WorkspaceMoveToOutput {
                    output: args.dest,
                    direction: args.direction.map(Into::into),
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
            OutputSubcommand::Focus { direction } => Command::OutputFocus {
                direction: direction.into(),
            },
            OutputSubcommand::Power { mode, output } => Command::OutputPower {
                mode: mode.into(),
                output,
            },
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
        RootSubcommand::Floats { mode } => Command::Floats { mode: mode.into() },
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
        RootSubcommand::Subscribe { topics } => Command::Subscribe {
            topics: topics.into_iter().map(Into::into).collect(),
        },
        RootSubcommand::Bindings {
            cmd: BindingsSubcommand::Passthrough { mode },
        } => Command::BindingsPassthrough { mode: mode.into() },
        RootSubcommand::Reload => Command::Reload {},
        RootSubcommand::Exit => Command::Exit {},
        RootSubcommand::Run { .. }
        | RootSubcommand::BarAdapter { .. }
        | RootSubcommand::Config { .. } => {
            return Err("internal subcommand does not serialize to IPC Command".into());
        }
    })
}
