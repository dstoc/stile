pub mod floating;
pub mod layout;
pub mod navigation;
pub mod policy;
pub mod query;
pub mod workspaces;

use std::collections::{BTreeMap, BTreeSet};

use crate::command::{Point, Rect};
use crate::config::ValidatedConfig;
use layout::FlatLayout;
pub type WindowId = String;

pub type OutputId = u64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placement {
    Tiled { workspace: u32 },
    Floating { workspace: u32 },
    Stashed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowRecord {
    pub id: WindowId,
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub parent: Option<WindowId>,
    pub placement: Placement,
    pub float_rect: Option<Rect>,
    pub desired_fullscreen: bool,
    pub observed_dimensions: Option<(i32, i32)>,
    pub min_size: (i32, i32),
    pub max_size: (i32, i32),
    pub rules_applied: bool,
}

impl WindowRecord {
    pub fn new(
        id: WindowId,
        app_id: Option<String>,
        title: Option<String>,
        parent: Option<WindowId>,
        placement: Placement,
        float_rect: Option<Rect>,
    ) -> Self {
        let rules_applied = app_id.is_some();
        Self {
            id,
            app_id,
            title,
            parent,
            placement,
            float_rect,
            desired_fullscreen: false,
            observed_dimensions: None,
            min_size: (0, 0),
            max_size: (0, 0),
            rules_applied,
        }
    }

    pub fn workspace(&self) -> Option<u32> {
        match self.placement {
            Placement::Tiled { workspace, .. } | Placement::Floating { workspace } => {
                Some(workspace)
            }
            Placement::Stashed => None,
        }
    }

    pub fn is_floating(&self) -> bool {
        matches!(self.placement, Placement::Floating { .. })
    }

    pub fn is_stashed(&self) -> bool {
        matches!(self.placement, Placement::Stashed)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkspaceState {
    pub number: u32,
    pub assigned_output: Option<OutputId>,
    pub evacuated_from: Option<String>,
    pub was_visible_when_parked: bool,
    pub layout: FlatLayout,
    /// Bottom-to-top stacking order of floating windows on this workspace.
    pub floats: Vec<WindowId>,
    /// Most-recent-first focus history of windows on this workspace.
    pub focus_history: Vec<WindowId>,
}

impl WorkspaceState {
    pub fn new(number: u32, assigned_output: Option<OutputId>) -> Self {
        Self {
            number,
            assigned_output,
            evacuated_from: None,
            was_visible_when_parked: false,
            layout: FlatLayout::default(),
            floats: Vec::new(),
            focus_history: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.layout.tiles.is_empty() && self.floats.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OutputState {
    pub id: OutputId,
    pub name: String,
    pub full_rect: Rect,
    pub usable_rect: Rect,
    pub visible_workspace: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WarpGoal {
    FocusedWindow,
    OutputCenter(OutputId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingWarp {
    pub goal: WarpGoal,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HoverState {
    pub last_pointer_pos: Option<Point>,
    pub entered_window: Option<WindowId>,
    pub expected_warp_pos: Option<Point>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesiredWindowPresentation {
    pub window: WindowId,
    pub visible: bool,
    pub rect: Rect,
    pub tiled_edges: bool,
    pub native_fullscreen_output: Option<OutputId>,
    pub inform_fullscreen: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DesiredFramePlan {
    /// Bottom-to-top visible stacking order and presentation for every live window.
    pub windows: Vec<DesiredWindowPresentation>,
    pub focused_window: Option<WindowId>,
}

#[derive(Debug, Clone)]
pub struct DesktopState {
    pub instance_id: String,
    pub config: ValidatedConfig,
    pub outputs: BTreeMap<OutputId, OutputState>,
    pub workspaces: BTreeMap<u32, WorkspaceState>,
    pub windows: BTreeMap<WindowId, WindowRecord>,
    pub stash: Vec<WindowId>,
    pub focused_output: Option<OutputId>,
    pub focused_window: Option<WindowId>,
    pub locked: bool,
    pub passthrough: bool,
    pub exclusive_layer_focus: bool,
    pub grab_active: bool,
    pub active_modifiers: u32,
    pub hover: HoverState,
    pub pending_warp: Option<PendingWarp>,
    pub revision: u64,
    workspace_mru: Vec<u32>,
}

impl DesktopState {
    pub fn new(instance_id: impl Into<String>, config: ValidatedConfig) -> Self {
        Self {
            instance_id: instance_id.into(),
            config,
            outputs: BTreeMap::new(),
            workspaces: BTreeMap::new(),
            windows: BTreeMap::new(),
            stash: Vec::new(),
            focused_output: None,
            focused_window: None,
            locked: false,
            passthrough: false,
            exclusive_layer_focus: false,
            grab_active: false,
            active_modifiers: 0,
            hover: HoverState::default(),
            pending_warp: None,
            revision: 0,
            workspace_mru: Vec::new(),
        }
    }

    pub fn focused_workspace_num(&self) -> Option<u32> {
        self.focused_output
            .and_then(|oid| self.outputs.get(&oid))
            .map(|o| o.visible_workspace)
    }

    pub fn visible_workspaces(&self) -> BTreeSet<u32> {
        self.outputs.values().map(|o| o.visible_workspace).collect()
    }
}
