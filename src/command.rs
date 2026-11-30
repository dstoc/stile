use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub const IPC_PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    Horizontal,
    Vertical,
}

impl Axis {
    pub const fn toggled(self) -> Self {
        match self {
            Self::Horizontal => Self::Vertical,
            Self::Vertical => Self::Horizontal,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum SplitOp {
    Horizontal,
    Vertical,
    Toggle,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "snake_case")]
pub enum ToggleMode {
    #[default]
    Toggle,
    On,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum LayerTarget {
    Tiled,
    Floating,
    Other,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "snake_case")]
pub enum FloatsOp {
    #[default]
    Toggle,
    Stash,
    Restore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum PowerMode {
    On,
    Off,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "snake_case")]
pub enum WarpTarget {
    #[default]
    Focused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DropEdge {
    Center,
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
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

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    clap::ValueEnum,
)]
#[serde(rename_all = "snake_case")]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OutputTransform {
    #[serde(rename = "normal")]
    Normal,
    #[serde(rename = "90")]
    Rotate90,
    #[serde(rename = "180")]
    Rotate180,
    #[serde(rename = "270")]
    Rotate270,
    #[serde(rename = "flipped")]
    Flipped,
    #[serde(rename = "flipped-90")]
    Flipped90,
    #[serde(rename = "flipped-180")]
    Flipped180,
    #[serde(rename = "flipped-270")]
    Flipped270,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkspaceTarget {
    Number(u32),
    NextOnOutput,
    PrevOnOutput,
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

impl Serialize for WorkspaceTarget {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match *self {
            Self::Number(n) => serializer.serialize_u32(n),
            Self::NextOnOutput => serializer.serialize_str("next-on-output"),
            Self::PrevOnOutput => serializer.serialize_str("prev-on-output"),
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
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = WorkspaceTarget;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(
                    "a positive workspace number or \"next-on-output\" / \"prev-on-output\"",
                )
            }

            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
                let n = u32::try_from(v).map_err(|_| E::custom("workspace number overflow"))?;
                if n == 0 {
                    return Err(E::custom("workspace number must be >= 1"));
                }
                Ok(WorkspaceTarget::Number(n))
            }

            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
                if v <= 0 {
                    return Err(E::custom("workspace number must be >= 1"));
                }
                self.visit_u64(v as u64)
            }

            fn visit_str<E: serde::de::Error>(self, s: &str) -> Result<Self::Value, E> {
                s.parse().map_err(E::custom)
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputModeSpec {
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputConfigPatch {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<OutputModeSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<[i32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform: Option<OutputTransform>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adaptive_sync: Option<bool>,
}

impl OutputConfigPatch {
    pub(crate) fn inherit(&mut self, previous: &Self) {
        self.enabled = self.enabled.or(previous.enabled);
        self.position = self.position.or(previous.position);
        self.scale = self.scale.or(previous.scale);
        self.transform = self.transform.or(previous.transform);
        self.adaptive_sync = self.adaptive_sync.or(previous.adaptive_sync);
        if self.mode.is_none() {
            self.mode.clone_from(&previous.mode);
        }
    }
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Get {
        what: QueryKind,
    },
    Focus {
        direction: Direction,
    },
    FocusWindow {
        window: String,
    },
    FocusLayer {
        layer: LayerTarget,
    },
    Move {
        direction: Direction,
    },
    Split {
        axis: SplitOp,
    },
    SplitNext {
        axis: Axis,
    },
    Floating {
        #[serde(default)]
        mode: ToggleMode,
        #[serde(default)]
        window: Option<String>,
    },
    Fullscreen {
        #[serde(default)]
        mode: ToggleMode,
        #[serde(default)]
        window: Option<String>,
    },
    Close {
        #[serde(default)]
        window: Option<String>,
    },
    Workspace {
        target: WorkspaceTarget,
    },
    MoveToWorkspace {
        target: WorkspaceTarget,
        #[serde(default)]
        follow: bool,
    },
    WorkspaceMoveToOutput {
        #[serde(default)]
        output: Option<String>,
        #[serde(default)]
        direction: Option<Direction>,
    },
    OutputFocus {
        direction: Direction,
    },
    OutputsSwapWorkspaces {
        #[serde(default)]
        outputs: Option<[String; 2]>,
    },
    OutputPower {
        mode: PowerMode,
        #[serde(default)]
        output: Option<String>,
    },
    OutputConfigure {
        output: OutputConfigPatch,
    },
    OutputsConfigure {
        outputs: Vec<OutputConfigPatch>,
    },
    Floats {
        #[serde(default)]
        mode: FloatsOp,
    },
    CursorWarp {
        #[serde(default)]
        target: WarpTarget,
    },
    WindowGeometry {
        window: String,
        rect: Rect,
    },
    TreeSet {
        #[serde(default)]
        workspace: Option<u32>,
        root: TreeNodeSpec,
    },
    BindingsPassthrough {
        #[serde(default)]
        mode: ToggleMode,
    },
    Spawn {
        argv: Vec<String>,
    },
    Subscribe {
        topics: Vec<SubscribeTopic>,
    },
    Reload {},
    Restart {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binary: Option<String>,
    },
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

impl ResponseEnvelope {
    pub fn ok(id: u64, instance: &str, revision: u64, result: serde_json::Value) -> Self {
        Self {
            version: IPC_PROTOCOL_VERSION,
            id,
            ok: true,
            instance: instance.to_owned(),
            revision,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(
        id: u64,
        instance: &str,
        revision: u64,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            version: IPC_PROTOCOL_VERSION,
            id,
            ok: false,
            instance: instance.to_owned(),
            revision,
            result: None,
            error: Some(ErrorBody {
                code: code.into(),
                message: message.into(),
            }),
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
