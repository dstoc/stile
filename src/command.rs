use std::fmt;
use wayland_client::protocol::wl_output::Transform;

use serde::{Deserialize, Deserializer, Serialize};

pub const IPC_PROTOCOL_VERSION: u32 = 1;

// Wayland geometry travels as named integer components on the IPC and configuration wires.
macro_rules! geometry {
    ($( $name:ident($($field:ident),+); )+) => {$(
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct $name { $(pub $field: i32),+ }
        impl $name {
            pub const fn new($($field: i32),+) -> Self { Self { $($field),+ } }
        }
    )+};
}

geometry! {
    Point(x, y);
    Rect(x, y, width, height);
    OutputModeSpec(width, height, refresh_mhz);
}

impl Rect {
    pub const fn is_empty(self) -> bool {
        self.width <= 0 || self.height <= 0
    }

    pub const fn center(self) -> Point {
        Point::new(self.x + self.width / 2, self.y + self.height / 2)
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

// One vocabulary can be a Clap argument, a serialized name, or a protocol code.
// A declared alias is accepted in textual input. Serialization always uses the canonical name.
macro_rules! keywords {
    ($($(#[$extra:meta])* $vis:vis $name:ident $(default $default:ident)?:
        $($variant:ident $(as $wire:literal)? $([$($alias:literal),+])?
          $(= $code:expr $(=> $constant:ident)?)?),+ $(,)?;)+) => { $(
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, clap::ValueEnum)]
        #[serde(rename_all = "snake_case")]
        $(#[$extra])*
        $vis enum $name {
            $(
                $(#[serde(rename = $wire)] #[value(name = $wire)])?
                $($(#[serde(alias = $alias)] #[value(alias = $alias)])+)?
                $variant $(= $code)?,
            )+
        }
        $(impl Default for $name { fn default() -> Self { Self::$default } })?
        $($($(pub const $constant: u32 = $name::$variant as u32;)?)?)+
    )+ };
}
pub(crate) use keywords;

keywords! {
    pub Direction: Left, Right, Up, Down;
    pub Axis: Horizontal, Vertical;
    pub SplitOp: Horizontal, Vertical, Toggle;
    pub ToggleMode default Toggle: Toggle, On, Off;
    pub LayerTarget: Tiled, Floating, Other;
    pub FloatsOp default Toggle: Toggle, Stash, Restore;
    pub PowerMode: On, Off;
    pub WarpTarget default Focused: Focused;

    pub QueryKind: State, Windows, Workspaces, Outputs, Tree, Focused, Floats, Config, Capabilities;
    #[derive(PartialOrd, Ord)]
    pub SubscribeTopic: Focus, Workspace, Output, Window, Modifiers, Lock, Passthrough, Config;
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
        keywords! { pub OutputTransform: $($name as $wire),+; }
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

/// The untagged envelope gives malformed trees the same diagnostic at every nesting depth.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TreeNodeSpec {
    Weighted {
        #[serde(flatten)]
        kind: TreeKind<Vec<TreeNodeSpec>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        weight: Option<f64>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum TreeKind<Children> {
    Leaf { window: String },
    Split { axis: Axis, children: Children },
}

bitflags::bitflags! {
    struct CommandPolicy: u8 {
        const WHILE_LOCKED = 1;
        const KEYBOARD_WARP = 2;
        const CLEAR_DEFER = 4;
        const RAISE_FOCUSED = 8;
        const ACTIVATE = Self::KEYBOARD_WARP.bits() | Self::CLEAR_DEFER.bits();
        const FOCUS = Self::ACTIVATE.bits() | Self::RAISE_FOCUSED.bits();
    }
}

// Fields define the serialized command, its seat policy, and the optional model operation.
macro_rules! command_catalog {
    (|$desktop:ident| $($(#[$doc:meta])* $name:ident $([$cli:ident])? $(($policy:ident))?
        { $($(#[$attr:meta])* $(--$option:ident)? $($field:ident)?: $ty:ty $(= $default:ident)?),* $(,)? } $(=> $execute:expr)?),* $(,)?) => {
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, clap::Subcommand)]
        #[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
        pub enum Command {
            $($(#[$doc])* $(#[command($cli)])? $name { $(
                $(#[$attr])* $(#[serde(default)] #[arg(value_enum, default_value_t = <$ty>::$default())])?
                $(#[arg(long)] $option)? $($field)?: $ty
            ),* }),*
        }
        impl Command {
            pub(crate) fn apply_to(&self, $desktop: &mut crate::model::DesktopState) -> Result<bool, String> {
                Ok(match self {
                    $(command_catalog!(@pattern $name {$($($option)? $($field)?),*} [$($execute)?])
                        => command_catalog!(@apply $($execute)?)),*
                })
            }

            fn policy(&self) -> CommandPolicy {
                match self { $(Self::$name { .. } => command_catalog!(@policy $($policy)?)),* }
            }
        }
    };
    (@pattern $name:ident $fields:tt []) => { Command::$name { .. } };
    (@pattern $name:ident $fields:tt [$execute:expr]) => { Command::$name $fields };
    (@apply $execute:expr) => { $execute };
    (@apply) => { false };
    (@policy $policy:ident) => { CommandPolicy::$policy };
    (@policy) => { CommandPolicy::empty() };
}

command_catalog! { |desktop|
    /// Query current window manager state as JSON.
    Get (WHILE_LOCKED) { what: QueryKind },
    Focus [skip] (FOCUS) { direction: Direction } => desktop.focus_direction(*direction).is_some(),
    FocusWindow [skip] (FOCUS) { window: String } => desktop.focus_window_by_id(window)?,
    FocusLayer [skip] (FOCUS) { layer: LayerTarget } => desktop.focus_layer(*layer).is_some(),
    /// Move the focused window in a direction.
    Move (FOCUS) { direction: Direction } => desktop.move_direction(*direction)?,
    Split [skip] (KEYBOARD_WARP) { axis: SplitOp } => desktop.split_op(*axis).is_some(),
    SplitNext [skip] (KEYBOARD_WARP) { axis: Axis } => {
        desktop.next_split_axis = Some(*axis);
        true
    },
    /// Control floating state.
    Floating (ACTIVATE) { mode: ToggleMode = default, --window: Option<String> }
        => desktop.set_window_floating(&desktop.command_window(window)?, *mode)?,
    /// Control fullscreen state.
    Fullscreen (ACTIVATE) { mode: ToggleMode = default, --window: Option<String> }
        => desktop.set_window_fullscreen(&desktop.command_window(window)?, *mode)?,
    /// Close the focused or specified window.
    Close (KEYBOARD_WARP) { --window: Option<String> },
    Workspace [skip] (ACTIVATE) { target: WorkspaceTarget } => desktop.switch_workspace(*target)?,
    MoveToWorkspace [skip] (ACTIVATE) {
        target: WorkspaceTarget,
        #[serde(default)]
        follow: bool,
    } => desktop.move_focused_to_workspace(*target, *follow)?,
    WorkspaceMoveToOutput [skip] (ACTIVATE) {
        output: Option<String>,
        direction: Option<Direction>,
    } => desktop.move_workspace_to_output(output.as_deref(), *direction)?,
    OutputFocus [skip] (ACTIVATE) { direction: Direction }
        => desktop.focus_output_direction(*direction),
    OutputsSwapWorkspaces [skip] (ACTIVATE) { outputs: Option<[String; 2]> }
        => desktop.swap_outputs_workspaces(outputs.as_ref())?,
    OutputPower [skip] (WHILE_LOCKED) {
        mode: PowerMode,
        output: Option<String>,
    },
    OutputConfigure [skip] { output: OutputConfigPatch },
    OutputsConfigure [skip] { outputs: Vec<OutputConfigPatch> },
    /// Toggle, stash, or restore the global floating stash.
    Floats [skip] (ACTIVATE) { mode: FloatsOp = default } => desktop.floats_op(*mode).is_some(),
    RestoreFloat [skip] (ACTIVATE) {
        window: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instance: Option<String>,
    } => desktop.restore_float(window, instance.as_deref())?,
    CursorWarp [skip] (ACTIVATE) { target: WarpTarget = default },
    WindowGeometry [skip] (KEYBOARD_WARP) { window: String, rect: Rect }
        => desktop.set_window_geometry(window, *rect)?,
    TreeSet [skip] (KEYBOARD_WARP) {
        workspace: Option<u32>,
        root: TreeNodeSpec,
    } => desktop.set_workspace_tree(*workspace, root)?,
    BindingsPassthrough [skip] { mode: ToggleMode = default } => {
        let next = mode.resolve(desktop.passthrough);
        std::mem::replace(&mut desktop.passthrough, next) != next
    },
    Spawn [skip] { argv: Vec<String> },
    /// Subscribe to ordered revisioned state events.
    Subscribe (WHILE_LOCKED) { topics: Vec<SubscribeTopic> },
    /// Reload configuration live.
    Reload {},
    Restart [skip] {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binary: Option<String>,
    },
    /// Exit the River Wayland session cleanly.
    Exit {},
}

impl Command {
    pub fn is_allowed_when_locked(&self) -> bool {
        self.policy().contains(CommandPolicy::WHILE_LOCKED)
    }

    pub fn default_keyboard_warp(&self) -> bool {
        self.policy().contains(CommandPolicy::KEYBOARD_WARP)
    }

    pub(crate) fn raises_focused(&self) -> bool {
        self.policy().contains(CommandPolicy::RAISE_FOCUSED)
    }

    pub fn clears_layer_defer(&self) -> bool {
        self.policy().contains(CommandPolicy::CLEAR_DEFER)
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
pub struct ErrorBody<S = String> {
    pub code: S,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResponseEnvelope<S = String> {
    pub version: u32,
    pub id: u64,
    pub ok: bool,
    pub instance: S,
    pub revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorBody<S>>,
}

pub type CommandResult = Result<serde_json::Value, (&'static str, String)>;

#[derive(Clone, Copy)]
pub struct Revision<'a> {
    pub instance: &'a str,
    pub number: u64,
}

impl<'a> Revision<'a> {
    pub fn reply(self, id: u64, outcome: CommandResult) -> ResponseEnvelope<&'a str> {
        let (result, error) = match outcome {
            Ok(value) => (Some(value), None),
            Err((code, message)) => (None, Some(ErrorBody { code, message })),
        };
        ResponseEnvelope {
            version: IPC_PROTOCOL_VERSION,
            id,
            ok: error.is_none(),
            instance: self.instance,
            revision: self.number,
            result,
            error,
        }
    }

    pub fn event(self, name: &'a str, data: serde_json::Value) -> EventEnvelope<&'a str> {
        EventEnvelope {
            version: IPC_PROTOCOL_VERSION,
            instance: self.instance,
            revision: self.number,
            event: name,
            data,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope<S = String> {
    pub version: u32,
    pub instance: S,
    pub revision: u64,
    pub event: S,
    pub data: serde_json::Value,
}
