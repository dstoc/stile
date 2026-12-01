use std::io;
use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

use crate::command::{
    Axis, Command, Direction, FloatsOp, LayerTarget, PowerMode, SplitOp, ToggleMode, WarpTarget,
};

crate::command::keywords! { pub SessionMode default Desktop: Desktop, Nested; }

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

// Long options and defaulted enum arguments use the same declarations as wire commands.
// Nested groups delegate to their leaf operation. Local commands omit the IPC conversion.
macro_rules! cli_commands {
    ($name:ident {
        $($(#[$doc:meta])* $variant:ident $(($arg:ident: $ty:ty))?
          $(: $nested:ident $group:ident $children:tt)?
          $({ $($(--$option:ident)? $($field:ident)?: $field_ty:ty $(= $default:ident)?),* $(,)? })?
          $(=> $op:expr)?),* $(,)?
    }) => {
        #[derive(Debug, Subcommand)]
        pub enum $name {
            $(
                $(#[$doc])* $(#[command($nested)])?
                $variant $(($ty))? $(($group))? $({ $(
                    $(#[arg(value_enum, default_value_t = <$field_ty>::$default())])?
                    $(#[arg(long)] $option)? $($field)?: $field_ty
                ),* })?
            ),*
        }
        impl $name {
            fn command(self) -> Result<Command, String> {
                match self {
                    $(cli_commands!(@pattern $variant $(($arg))? $([$nested])?
                        $({$($($option)? $($field)?),*})? [ $($op)? ])
                        => cli_commands!(@command $([$nested])? $($op)?)),*
                }
            }
        }
        $($(cli_commands! { $group $children })?)*
    };
    (@pattern $variant:ident [$nested:ident] []) => { Self::$variant($nested) };
    (@pattern $variant:ident $args:tt []) => { Self::$variant { .. } };
    (@pattern $variant:ident $args:tt [$op:expr]) => { Self::$variant $args };
    (@command [$nested:ident]) => { $nested.command() };
    (@command $op:expr) => { Ok($op) };
    (@command) => { Err("internal subcommand does not serialize to IPC Command".into()) };
}

cli_commands! {
    RootSubcommand {
        #[command(flatten)]
        Direct(cmd: Command) => cmd,
        /// Run the Stile window manager client against River.
        Run { --config: Option<PathBuf>, --session: SessionMode = default },
        /// Focus a direction, layer, or explicit window ID.
        Focus {
            --window: Option<String>,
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
        /// Toggle, stash, or restore floating windows. Restore accepts a window ID.
        Floats { mode: FloatsOp = default, --window: Option<String>, --instance: Option<String> }
            => match (mode, window, instance) {
                (FloatsOp::Restore, Some(window), instance) => Command::RestoreFloat { window, instance },
                (mode, None, None) => Command::Floats { mode },
                _ => return Err("targeted restore requires floats restore --window <id>".into()),
            },
        /// Switch workspaces or move the current workspace to another output.
        Workspace {
            action: String,
            dest: Option<String>,
            --direction: Option<Direction>,
        } => if action == "move-to-output" {
            Command::WorkspaceMoveToOutput { output: dest, direction }
        } else {
            Command::Workspace { target: action.parse()? }
        },
        /// Move the focused window to a workspace.
        MoveToWorkspace { target: String, --follow: bool }
            => Command::MoveToWorkspace { target: target.parse()?, follow },
        /// Focus, power, or configure a single output.
        Output: subcommand OutputSubcommand {
            Focus { direction: Direction } => Command::OutputFocus { direction },
            Power { mode: PowerMode, output: Option<String> }
                => Command::OutputPower { mode, output },
            Configure { --json: String }
                => Command::OutputConfigure { output: parse_json_arg(&json, "output")? },
        },
        /// Swap visible workspaces or configure multiple outputs in one batch.
        Outputs: subcommand OutputsSubcommand {
            SwapWorkspaces { outputs: Vec<String> } => Command::OutputsSwapWorkspaces {
                outputs: if outputs.is_empty() { None } else {
                    Some(outputs.try_into().map_err(|_| "swap-workspaces takes either 0 or 2 output names")?)
                },
            },
            Configure { --json: String }
                => Command::OutputsConfigure { outputs: parse_json_arg(&json, "outputs")? },
        },
        /// Warp the cursor to a target.
        Cursor: subcommand CursorSubcommand {
            Warp { target: WarpTarget = default } => Command::CursorWarp { target },
        },
        /// Window operations (such as floating geometry override).
        Window: subcommand WindowSubcommand {
            Geometry { --window: String, --json: String }
                => Command::WindowGeometry { window, rect: parse_json_arg(&json, "rect")? },
        },
        /// Replace a workspace's tiled layout tree atomically from JSON.
        Tree: subcommand TreeSubcommand {
            Set { --workspace: Option<u32>, --json: String }
                => Command::TreeSet { workspace, root: parse_json_arg(&json, "tree")? },
        },
        /// Execute a raw JSON command object.
        Request { --json: String } => parse_json_arg(&json, "command")?,
        /// Manage keyboard/mouse binding passthrough mode.
        Bindings: subcommand BindingsSubcommand {
            Passthrough { mode: ToggleMode = default } => Command::BindingsPassthrough { mode },
        },
        /// Offline config validation.
        Config: subcommand ConfigSubcommand {
            Check { --config: Option<PathBuf> },
        },
        /// Checkpoint layout state and re-exec Stile in place.
        Restart { --binary: Option<PathBuf> }
                => Command::Restart { binary: binary.map(absolute_binary).transpose()? },
    }
}

fn absolute_binary(mut path: PathBuf) -> Result<String, String> {
    if path.as_os_str().is_empty() {
        return Err("binary path must not be empty".into());
    }
    if path.is_relative() {
        path = std::env::current_dir()
            .map_err(|e| format!("failed to resolve binary path: {e}"))?
            .join(path);
    }
    Ok(path.to_string_lossy().into_owned())
}

fn parse_json_arg<T: serde::de::DeserializeOwned>(arg: &str, label: &str) -> Result<T, String> {
    let stdin = (arg == "-")
        .then(|| io::read_to_string(io::stdin()))
        .transpose()
        .map_err(|e| format!("failed to read JSON from stdin: {e}"))?;
    serde_json::from_str(stdin.as_deref().unwrap_or(arg))
        .map_err(|e| format!("invalid {label} JSON: {e}"))
}

pub fn to_command(sub: RootSubcommand) -> Result<Command, String> {
    sub.command()
}
