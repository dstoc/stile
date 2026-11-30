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

// Each entry is a Clap subcommand followed by its IPC operation. Run and config
// stay local to the process and therefore have no operation.
macro_rules! cli_commands {
    ($($name:ident {
        $($(#[$doc:meta])* $variant:ident $(($arg:ident: $ty:ty))?
          $({ $($(#[$attr:meta])* $field:ident: $field_ty:ty),* $(,)? })?
          $(=> $op:expr)?),* $(,)?
    })+) => { $(
        #[derive(Debug, Subcommand)]
        pub enum $name {
            $($(#[$doc])* $variant $(($ty))? $({ $($(#[$attr])* $field: $field_ty),* })?),*
        }
        impl $name {
            fn command(self) -> Result<Command, String> {
                Ok(match self {
                    $(cli_commands!(@pattern $variant $(($arg))? $({$($field),*})? [ $($op)? ])
                        => cli_commands!(@command $($op)?)),*
                })
            }
        }
    )+ };
    (@pattern $variant:ident $args:tt []) => { Self::$variant { .. } };
    (@pattern $variant:ident $args:tt [$op:expr]) => { Self::$variant $args };
    (@command $op:expr) => { $op };
    (@command) => { return Err("internal subcommand does not serialize to IPC Command".into()) };
}

cli_commands! {
    RootSubcommand {
        #[command(flatten)]
        Direct(cmd: Command) => cmd,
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
        } => match (window, target.as_deref()) {
            (Some(window), _) => Command::FocusWindow { window },
            (_, Some("layer")) => Command::FocusLayer {
                layer: extra.as_deref().and_then(|s| LayerTarget::from_str(s, false).ok())
                    .ok_or("focus layer requires tiled|floating|other")?,
            },
            (_, Some(dir)) => Command::Focus {
                direction: Direction::from_str(dir, false).map_err(|_| "invalid focus target")?,
            },
            _ => return Err("invalid focus target".into()),
        },
        /// Manage split orientation.
        Split { action: String, axis: Option<Axis> } => if action == "next" {
            Command::SplitNext { axis: axis.ok_or("split next requires horizontal or vertical")? }
        } else {
            Command::Split { axis: SplitOp::from_str(&action, false)
                .map_err(|_| format!("unknown split subcommand '{action}'"))? }
        },
        /// Switch workspaces or move the current workspace to another output.
        Workspace {
            action: String,
            dest: Option<String>,
            #[arg(long)]
            direction: Option<Direction>,
        } => if action == "move-to-output" {
            Command::WorkspaceMoveToOutput { output: dest, direction }
        } else {
            Command::Workspace { target: action.parse()? }
        },
        /// Move the focused window to a workspace.
        MoveToWorkspace {
            target: String,
            #[arg(long)]
            follow: bool,
        } => Command::MoveToWorkspace { target: target.parse()?, follow },
        /// Focus, power, or configure a single output.
        #[command(subcommand)]
        Output(sub: OutputSubcommand) => sub.command()?,
        /// Swap visible workspaces or configure multiple outputs in one batch.
        #[command(subcommand)]
        Outputs(sub: OutputsSubcommand) => sub.command()?,
        /// Warp the cursor to a target.
        #[command(subcommand)]
        Cursor(sub: CursorSubcommand) => sub.command()?,
        /// Window operations (such as floating geometry override).
        #[command(subcommand)]
        Window(sub: WindowSubcommand) => sub.command()?,
        /// Replace a workspace's tiled layout tree atomically from JSON.
        #[command(subcommand)]
        Tree(sub: TreeSubcommand) => sub.command()?,
        /// Execute a raw JSON command object.
        Request {
            #[arg(long)]
            json: String,
        } => parse_json_arg(&json, "command")?,
        /// Manage keyboard/mouse binding passthrough mode.
        #[command(subcommand)]
        Bindings(sub: BindingsSubcommand) => sub.command()?,
        /// Offline config validation.
        #[command(subcommand)]
        Config(sub: ConfigSubcommand),
        /// Checkpoint layout state and re-exec Stile in place.
        Restart {
            #[arg(long)]
            binary: Option<PathBuf>,
        } => Command::Restart { binary: binary.map(absolute_binary).transpose()? },
    }

    OutputSubcommand {
        Focus { direction: Direction } => Command::OutputFocus { direction },
        Power { mode: PowerMode, output: Option<String> } => Command::OutputPower { mode, output },
        Configure {
            #[arg(long)]
            json: String,
        } => Command::OutputConfigure { output: parse_json_arg(&json, "output")? },
    }
    OutputsSubcommand {
        SwapWorkspaces { outputs: Vec<String> } => Command::OutputsSwapWorkspaces {
            outputs: if outputs.is_empty() { None } else {
                Some(outputs.try_into().map_err(|_| "swap-workspaces takes either 0 or 2 output names")?)
            },
        },
        Configure {
            #[arg(long)]
            json: String,
        } => Command::OutputsConfigure { outputs: parse_json_arg(&json, "outputs")? },
    }
    CursorSubcommand {
        Warp {
            #[arg(value_enum, default_value_t)]
            target: WarpTarget,
        } => Command::CursorWarp { target },
    }
    WindowSubcommand {
        Geometry {
            #[arg(long)]
            window: String,
            #[arg(long)]
            json: String,
        } => Command::WindowGeometry { window, rect: parse_json_arg(&json, "rect")? },
    }
    TreeSubcommand {
        Set {
            #[arg(long)]
            workspace: Option<u32>,
            #[arg(long)]
            json: String,
        } => Command::TreeSet { workspace, root: parse_json_arg(&json, "tree")? },
    }
    BindingsSubcommand {
        Passthrough {
            #[arg(value_enum, default_value_t)]
            mode: ToggleMode,
        } => Command::BindingsPassthrough { mode },
    }
}

#[derive(Debug, Subcommand)]
pub enum ConfigSubcommand {
    Check {
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

fn absolute_binary(path: PathBuf) -> Result<String, String> {
    if path.as_os_str().is_empty() {
        return Err("binary path must not be empty".into());
    }
    let path = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map_err(|e| format!("failed to resolve binary path: {e}"))?
            .join(path)
    };
    Ok(path.to_string_lossy().into_owned())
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
    sub.command()
}
