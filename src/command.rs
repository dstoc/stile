use std::fmt;
use wayland_client::protocol::wl_output::Transform;

use serde::{Deserialize, Deserializer, Serialize};

pub const IPC_PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn is_empty(self) -> bool {
        self.width <= 0 || self.height <= 0
    }

    pub const fn center(self) -> Point {
        Point {
            x: self.x + self.width / 2,
            y: self.y + self.height / 2,
        }
    }

    pub const fn right(self) -> i32 {
        self.x + self.width
    }

    pub const fn bottom(self) -> i32 {
        self.y + self.height
    }

    pub const fn contains_point(self, p: Point) -> bool {
        p.x >= self.x && p.x < self.right() && p.y >= self.y && p.y < self.bottom()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

// These values share one naming convention in CLI arguments, IPC and config files.
macro_rules! command_keywords {
    ($( $(#[$extra:meta])* pub enum $name:ident $variants:tt )+) => {
        $(
            #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, clap::ValueEnum)]
            #[serde(rename_all = "snake_case")]
            $(#[$extra])*
            pub enum $name $variants
        )+
    };
}

command_keywords! {
    pub enum Direction {
        Left,
        Right,
        Up,
        Down,
    }

    pub enum Axis {
        Horizontal,
        Vertical,
    }

    pub enum SplitOp {
        Horizontal,
        Vertical,
        Toggle,
    }

    #[derive(Default)]
    pub enum ToggleMode {
        #[default]
        Toggle,
        On,
        Off,
    }

    pub enum LayerTarget {
        Tiled,
        Floating,
        Other,
    }

    #[derive(Default)]
    pub enum FloatsOp {
        #[default]
        Toggle,
        Stash,
        Restore,
    }

    pub enum PowerMode {
        On,
        Off,
    }

    #[derive(Default)]
    pub enum WarpTarget {
        #[default]
        Focused,
    }

    pub enum QueryKind {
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

    #[derive(PartialOrd, Ord)]
    pub enum SubscribeTopic {
        Focus,
        Workspace,
        Output,
        Window,
        Modifiers,
        Lock,
        Passthrough,
        Config,
    }
}

impl Direction {
    pub const fn axis(self) -> Axis {
        match self {
            Self::Left | Self::Right => Axis::Horizontal,
            Self::Up | Self::Down => Axis::Vertical,
        }
    }

    pub const fn is_positive(self) -> bool {
        matches!(self, Self::Right | Self::Down)
    }
}

impl Axis {
    /// Express either split axis as x. Applying the same projection restores desktop coordinates.
    pub(crate) fn orient(self, rect: Rect) -> Rect {
        match self {
            Self::Horizontal => rect,
            Self::Vertical => Rect::new(rect.y, rect.x, rect.height, rect.width),
        }
    }

    pub const fn toggled(self) -> Self {
        match self {
            Self::Horizontal => Self::Vertical,
            Self::Vertical => Self::Horizontal,
        }
    }
}

// The IPC spellings and Wayland enum variants form one bidirectional mapping.
macro_rules! output_transforms {
    ($( $name:ident = $wire:literal => $wayland:ident; )*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum OutputTransform {
            $( #[serde(rename = $wire)] $name, )*
        }
        impl From<OutputTransform> for Transform {
            fn from(value: OutputTransform) -> Self {
                match value { $(OutputTransform::$name => Self::$wayland,)* }
            }
        }
        impl From<Transform> for OutputTransform {
            fn from(value: Transform) -> Self {
                match value { $(Transform::$wayland => Self::$name,)* _ => Self::Normal }
            }
        }
    };
}

output_transforms! {
    Normal = "normal" => Normal;
    Rotate90 = "90" => _90;
    Rotate180 = "180" => _180;
    Rotate270 = "270" => _270;
    Flipped = "flipped" => Flipped;
    Flipped90 = "flipped-90" => Flipped90;
    Flipped180 = "flipped-180" => Flipped180;
    Flipped270 = "flipped-270" => Flipped270;
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkspaceTarget {
    NextOnOutput,
    PrevOnOutput,
    #[serde(untagged)]
    Number(u32),
}

impl fmt::Display for WorkspaceTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(n) => write!(f, "{n}"),
            Self::NextOnOutput => f.write_str("next-on-output"),
            Self::PrevOnOutput => f.write_str("prev-on-output"),
        }
    }
}

impl std::str::FromStr for WorkspaceTarget {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "next-on-output" | "next_on_output" => Ok(Self::NextOnOutput),
            "prev-on-output" | "prev_on_output" => Ok(Self::PrevOnOutput),
            _ => {
                let n: u32 = s
                    .parse()
                    .map_err(|_| format!("invalid workspace target '{s}'"))?;
                if n == 0 {
                    return Err("workspace number must be >= 1".into());
                }
                Ok(Self::Number(n))
            }
        }
    }
}

impl<'de> Deserialize<'de> for WorkspaceTarget {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Target {
            Number(std::num::NonZeroU32),
            Text(String),
        }
        match Target::deserialize(deserializer)? {
            Target::Number(n) => Ok(Self::Number(n.get())),
            Target::Text(s) => s.parse().map_err(serde::de::Error::custom),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputModeSpec {
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: i32,
}

macro_rules! output_properties {
    ($( $field:ident: $ty:ty = $initial:expr; )*) => {
        #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct OutputConfigPatch {
            pub name: String,
            $(
                #[serde(default, skip_serializing_if = "Option::is_none")]
                pub $field: Option<$ty>,
            )*
        }
        impl OutputConfigPatch {
            pub(crate) fn initial_head() -> Self {
                Self { name: String::new(), $( $field: $initial, )* }
            }
            pub(crate) fn inherit(&mut self, previous: &Self) {
                $( self.$field = self.$field.or(previous.$field); )*
            }
        }
    };
}

output_properties! {
    enabled: bool = Some(true);
    mode: OutputModeSpec = None;
    scale: f64 = Some(1.0);
    position: [i32; 2] = Some([0, 0]);
    transform: OutputTransform = Some(OutputTransform::Normal);
    adaptive_sync: bool = Some(false);
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum TreeNodeSpec {
    Leaf {
        window: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        weight: Option<f64>,
    },
    Split {
        axis: Axis,
        children: Vec<TreeNodeSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        weight: Option<f64>,
    },
}

impl TreeNodeSpec {
    pub fn weight(&self) -> Option<f64> {
        match self {
            Self::Leaf { weight, .. } | Self::Split { weight, .. } => *weight,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, clap::Subcommand)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    /// Query current window manager state as JSON.
    Get { what: QueryKind },
    #[command(skip)]
    Focus { direction: Direction },
    #[command(skip)]
    FocusWindow { window: String },
    #[command(skip)]
    FocusLayer { layer: LayerTarget },
    /// Move the focused window in a direction.
    Move { direction: Direction },
    #[command(skip)]
    Split { axis: SplitOp },
    #[command(skip)]
    SplitNext { axis: Axis },
    /// Control floating state.
    Floating {
        #[serde(default)]
        #[arg(value_enum, default_value_t)]
        mode: ToggleMode,
        #[arg(long)]
        window: Option<String>,
    },
    /// Control fullscreen state.
    Fullscreen {
        #[serde(default)]
        #[arg(value_enum, default_value_t)]
        mode: ToggleMode,
        #[arg(long)]
        window: Option<String>,
    },
    /// Close the focused or specified window.
    Close {
        #[arg(long)]
        window: Option<String>,
    },
    #[command(skip)]
    Workspace { target: WorkspaceTarget },
    #[command(skip)]
    MoveToWorkspace {
        target: WorkspaceTarget,
        #[serde(default)]
        follow: bool,
    },
    #[command(skip)]
    WorkspaceMoveToOutput {
        output: Option<String>,
        direction: Option<Direction>,
    },
    #[command(skip)]
    OutputFocus { direction: Direction },
    #[command(skip)]
    OutputsSwapWorkspaces { outputs: Option<[String; 2]> },
    #[command(skip)]
    OutputPower {
        mode: PowerMode,
        output: Option<String>,
    },
    #[command(skip)]
    OutputConfigure { output: OutputConfigPatch },
    #[command(skip)]
    OutputsConfigure { outputs: Vec<OutputConfigPatch> },
    /// Toggle, stash, or restore the global floating stash.
    Floats {
        #[serde(default)]
        #[arg(value_enum, default_value_t)]
        mode: FloatsOp,
    },
    #[command(skip)]
    CursorWarp {
        #[serde(default)]
        target: WarpTarget,
    },
    #[command(skip)]
    WindowGeometry { window: String, rect: Rect },
    #[command(skip)]
    TreeSet {
        workspace: Option<u32>,
        root: TreeNodeSpec,
    },
    #[command(skip)]
    BindingsPassthrough {
        #[serde(default)]
        mode: ToggleMode,
    },
    #[command(skip)]
    Spawn { argv: Vec<String> },
    /// Subscribe to ordered revisioned state events.
    Subscribe { topics: Vec<SubscribeTopic> },
    /// Reload configuration live.
    Reload {},
    #[command(skip)]
    Restart {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binary: Option<String>,
    },
    /// Exit the River Wayland session cleanly.
    Exit {},
}

impl Command {
    pub fn is_allowed_when_locked(&self) -> bool {
        matches!(
            self,
            Self::Get { .. } | Self::Subscribe { .. } | Self::OutputPower { .. }
        )
    }

    /// Default warp eligibility when executed by a keyboard binding without an explicit `warp` override.
    pub fn default_keyboard_warp(&self) -> bool {
        !matches!(
            self,
            Self::Get { .. }
                | Self::Subscribe { .. }
                | Self::Spawn { .. }
                | Self::OutputPower { .. }
                | Self::OutputConfigure { .. }
                | Self::OutputsConfigure { .. }
                | Self::BindingsPassthrough { .. }
                | Self::Reload {}
                | Self::Restart { .. }
                | Self::Exit {}
        )
    }

    pub fn validates_non_empty_argv(&self) -> Result<(), String> {
        if let Self::Spawn { argv } = self
            && (argv.is_empty() || argv[0].is_empty())
        {
            return Err("spawn.argv must contain at least a non-empty program name".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestEnvelope {
    pub version: u32,
    pub id: u64,
    pub command: Command,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warp: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResponseEnvelope {
    pub version: u32,
    pub id: u64,
    pub ok: bool,
    pub instance: String,
    pub revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorBody>,
}

pub type CommandResult = Result<serde_json::Value, (&'static str, String)>;

#[derive(Clone, Copy)]
pub struct Revision<'a> {
    pub instance: &'a str,
    pub number: u64,
}

impl Revision<'_> {
    pub fn reply(self, id: u64, outcome: CommandResult) -> ResponseEnvelope {
        let (result, error) = match outcome {
            Ok(value) => (Some(value), None),
            Err((code, message)) => (
                None,
                Some(ErrorBody {
                    code: code.into(),
                    message,
                }),
            ),
        };
        ResponseEnvelope {
            version: IPC_PROTOCOL_VERSION,
            id,
            ok: error.is_none(),
            instance: self.instance.into(),
            revision: self.number,
            result,
            error,
        }
    }

    pub fn event(self, name: &str, data: serde_json::Value) -> EventEnvelope {
        EventEnvelope {
            version: IPC_PROTOCOL_VERSION,
            instance: self.instance.into(),
            revision: self.number,
            event: name.into(),
            data,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub version: u32,
    pub instance: String,
    pub revision: u64,
    pub event: String,
    pub data: serde_json::Value,
}
