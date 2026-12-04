pub mod checkpoint;
pub mod floating;
pub mod navigation;
pub mod policy;
pub mod query;
pub mod tree;
pub mod workspaces;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::command::{Axis, Point, Rect};
use crate::config::ValidatedConfig;
use tree::{Layout, NodeId, WindowId};

pub type OutputId = u64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TilingAnchor {
    pub workspace: u32,
    pub sibling_window: Option<WindowId>,
    pub axis: Option<Axis>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum Placement {
    Tiled(u32, NodeId),
    Floating(u32),
    #[default]
    Stashed,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct WindowRecord {
    pub id: WindowId,
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub parent: Option<WindowId>,
    pub placement: Placement,
    pub float_rect: Option<Rect>,
    pub tiling_anchor: Option<TilingAnchor>,
    pub desired_fullscreen: bool,
    pub observed_dimensions: Option<(i32, i32)>,
    pub min_size: (i32, i32),
    pub max_size: (i32, i32),
    /// Keep explicit or restored placement when late metadata arrives.
    pub placement_overridden: bool,
    /// Session-local stacking position across workspaces, separate from focus.
    pub float_stack_rank: u64,
}

impl WindowRecord {
    pub fn workspace(&self) -> Option<u32> {
        match self.placement {
            Placement::Tiled(workspace, _) | Placement::Floating(workspace) => Some(workspace),
            Placement::Stashed => None,
        }
    }

    pub(crate) fn tiled_node_on(&self, ws: u32) -> Option<NodeId> {
        match self.placement {
            Placement::Tiled(workspace, node) if ws == workspace => Some(node),
            _ => None,
        }
    }

    pub fn is_floating(&self) -> bool {
        matches!(self.placement, Placement::Floating(..))
    }

    pub fn is_stashed(&self) -> bool {
        matches!(self.placement, Placement::Stashed)
    }
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceState<Output = OutputId, Tree = Option<NodeId>, Order = Vec<WindowId>> {
    pub assigned_output: Option<Output>,
    pub evacuated_from: Option<String>,
    pub was_visible_when_parked: bool,
    #[serde(rename = "root")]
    pub tree: Tree,
    /// Bottom-to-top stacking order of floating windows on this workspace.
    pub floats: Order,
    /// Least-to-most-recent focus history of windows on this workspace.
    pub focus_history: Order,
}

/// Make an item most recent, removing older occurrences as restart data may contain duplicates.
fn promote<T: PartialEq>(order: &mut Vec<T>, item: T) -> bool {
    let changed = order.last() != Some(&item);
    order.retain(|v| v != &item);
    order.push(item);
    changed
}

impl WorkspaceState {
    fn remove_member(&mut self, layout: &mut Layout, wid: &str, placement: &Placement) {
        self.focus_history.retain(|w| w != wid);
        match placement {
            Placement::Tiled(_, node) => {
                layout.remove_leaf(&mut self.tree, *node);
            }
            Placement::Floating(..) => self.floats.retain(|w| w != wid),
            Placement::Stashed => {}
        }
    }

    /// Try recent focus first, then floats in the caller's stack order, then tree order.
    fn preferred_window<'a>(
        &'a self,
        layout: &'a Layout,
        floats: impl Iterator<Item = &'a WindowId>,
        matches: impl Fn(&str) -> bool,
    ) -> Option<WindowId> {
        let stacked = self
            .focus_history
            .iter()
            .rev()
            .chain(floats)
            .map(String::as_str);
        let tiled = layout.leaves(self.tree).map(|(_, wid)| wid);
        stacked.chain(tiled).find(|w| matches(w)).map(str::to_owned)
    }

    pub fn is_empty(&self) -> bool {
        self.tree.is_none() && self.floats.is_empty()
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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HoverState {
    pub last_pointer_pos: Option<Point>,
    pub entered_window: Option<WindowId>,
    pub expected_warp_pos: Option<Point>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DesiredWindowPresentation {
    pub window: WindowId,
    pub visible: bool,
    pub rect: Rect,
    pub tiled_edges: bool,
    pub native_fullscreen_output: Option<OutputId>,
    pub inform_fullscreen: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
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
    pub next_split_axis: Option<Axis>,
    pub locked: bool,
    pub passthrough: bool,
    pub exclusive_layer_focus: bool,
    pub grab_active: bool,
    pub active_modifiers: u32,
    pub hover: HoverState,
    pub pending_warp: Option<WarpGoal>,
    pub revision: u64,
    pub layout: Layout,
    workspace_mru: Vec<u32>,
    float_stack_rank: u64,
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
            next_split_axis: None,
            locked: false,
            passthrough: false,
            exclusive_layer_focus: false,
            grab_active: false,
            active_modifiers: 0,
            hover: HoverState::default(),
            pending_warp: None,
            revision: 0,
            layout: Layout::default(),
            workspace_mru: Vec::new(),
            float_stack_rank: 0,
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
