pub mod floating;
pub mod navigation;
pub mod policy;
pub mod query;
pub mod tree;
pub mod workspaces;

use std::collections::{BTreeMap, BTreeSet};

use crate::command::{Axis, Point, Rect};
use crate::config::ValidatedConfig;
use tree::{NodeId, SplitTree, WindowId};

pub type OutputId = u64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TilingAnchor {
    pub workspace: u32,
    pub sibling_window: Option<WindowId>,
    pub axis: Option<Axis>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placement {
    Tiled { workspace: u32, node: NodeId },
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
    pub tiling_anchor: Option<TilingAnchor>,
    pub desired_fullscreen: bool,
    pub native_fullscreen_active: bool,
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
            tiling_anchor: None,
            desired_fullscreen: false,
            native_fullscreen_active: false,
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
    pub tree: SplitTree,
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
            tree: SplitTree::default(),
            floats: Vec::new(),
            focus_history: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.tree.is_empty() && self.floats.is_empty()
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
    pub selected_node: Option<NodeId>,
    pub next_split_axis: Option<Axis>,
    pub locked: bool,
    pub passthrough: bool,
    pub exclusive_layer_focus: bool,
    pub grab_active: bool,
    pub active_modifiers: u32,
    pub hover: HoverState,
    pub pending_warp: Option<PendingWarp>,
    pub revision: u64,
    next_node_id: u64,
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
            selected_node: None,
            next_split_axis: None,
            locked: false,
            passthrough: false,
            exclusive_layer_focus: false,
            grab_active: false,
            active_modifiers: 0,
            hover: HoverState::default(),
            pending_warp: None,
            revision: 0,
            next_node_id: 1,
            workspace_mru: Vec::new(),
        }
    }

    pub(crate) fn alloc_node_id(&mut self) -> NodeId {
        let id = NodeId(self.next_node_id);
        self.next_node_id += 1;
        id
    }

    pub fn focused_workspace_num(&self) -> Option<u32> {
        self.focused_output
            .and_then(|oid| self.outputs.get(&oid))
            .map(|o| o.visible_workspace)
    }

    pub fn visible_workspaces(&self) -> BTreeSet<u32> {
        self.outputs.values().map(|o| o.visible_workspace).collect()
    }

    pub fn check_invariants(&self) -> Result<(), String> {
        let mut owned_location_count: BTreeMap<WindowId, usize> = BTreeMap::new();
        let mut visible_ws_per_output: BTreeMap<u32, usize> = BTreeMap::new();

        for out in self.outputs.values() {
            if !self.workspaces.contains_key(&out.visible_workspace) {
                return Err(format!(
                    "output '{}' references missing visible workspace {}",
                    out.name, out.visible_workspace
                ));
            }
            *visible_ws_per_output
                .entry(out.visible_workspace)
                .or_default() += 1;
        }
        for (ws_num, count) in visible_ws_per_output {
            if count > 1 {
                return Err(format!("workspace {ws_num} visible on {count} outputs"));
            }
        }

        if let Some(fout) = self.focused_output
            && !self.outputs.contains_key(&fout)
        {
            return Err(format!("focused_output {fout} does not exist"));
        }
        if self.focused_output.is_none() && !self.outputs.is_empty() {
            return Err("outputs exist but focused_output is None".into());
        }

        for (&ws_num, ws) in &self.workspaces {
            if ws.number != ws_num {
                return Err(format!("workspace key/number mismatch at {ws_num}"));
            }
            if let Some(oid) = ws.assigned_output {
                if !self.outputs.contains_key(&oid) {
                    return Err(format!(
                        "workspace {ws_num} assigned to missing output {oid}"
                    ));
                }
            } else if !self.outputs.is_empty() {
                return Err(format!(
                    "workspace {ws_num} is unassigned while outputs exist"
                ));
            }

            let tree_wins = ws.tree.check_invariants()?;
            for wid in tree_wins {
                let rec = self
                    .windows
                    .get(&wid)
                    .ok_or_else(|| format!("tree window '{wid}' missing from windows map"))?;
                match rec.placement {
                    Placement::Tiled {
                        workspace,
                        node: nid,
                    } if workspace == ws_num => {
                        if !ws.tree.nodes.contains_key(&nid) {
                            return Err(format!("tiled window '{wid}' node missing in tree"));
                        }
                    }
                    _ => return Err(format!("placement mismatch for tree window '{wid}'")),
                }
                *owned_location_count.entry(wid).or_default() += 1;
            }

            let mut ws_floats = BTreeSet::new();
            for wid in &ws.floats {
                if !ws_floats.insert(wid.clone()) {
                    return Err(format!("duplicate float '{wid}' in workspace {ws_num}"));
                }
                let rec = self
                    .windows
                    .get(wid)
                    .ok_or_else(|| format!("float '{wid}' missing from windows map"))?;
                if rec.placement != (Placement::Floating { workspace: ws_num }) {
                    return Err(format!("placement mismatch for float '{wid}'"));
                }
                *owned_location_count.entry(wid.clone()).or_default() += 1;
            }

            for wid in &ws.focus_history {
                let rec = self
                    .windows
                    .get(wid)
                    .ok_or_else(|| format!("stale focus_history window '{wid}'"))?;
                if rec.workspace() != Some(ws_num) {
                    return Err(format!("focus_history '{wid}' not on workspace {ws_num}"));
                }
            }
        }

        let mut stashed_seen = BTreeSet::new();
        for wid in &self.stash {
            if !stashed_seen.insert(wid.clone()) {
                return Err(format!("duplicate window '{wid}' in stash"));
            }
            let rec = self
                .windows
                .get(wid)
                .ok_or_else(|| format!("stashed '{wid}' missing from windows map"))?;
            if rec.placement != Placement::Stashed {
                return Err(format!("placement mismatch for stashed '{wid}'"));
            }
            *owned_location_count.entry(wid.clone()).or_default() += 1;
        }

        for wid in self.windows.keys() {
            let count = owned_location_count.get(wid).copied().unwrap_or(0);
            if count != 1 {
                return Err(format!(
                    "window '{wid}' has {count} ownership locations (expected 1)"
                ));
            }
        }

        if let Some(fwin) = &self.focused_window {
            let rec = self
                .windows
                .get(fwin)
                .ok_or_else(|| format!("focused_window '{fwin}' does not exist"))?;
            let Some(ws_num) = rec.workspace() else {
                return Err(format!("focused_window '{fwin}' is stashed"));
            };
            let vis = self.visible_workspaces();
            if !vis.contains(&ws_num) {
                return Err(format!(
                    "focused_window '{fwin}' is on non-visible workspace {ws_num}"
                ));
            }
        }

        if let Some(snode) = self.selected_node {
            let fwin = self
                .focused_window
                .as_ref()
                .ok_or("selected_node is Some while focused_window is None")?;
            let rec = &self.windows[fwin];
            match rec.placement {
                Placement::Tiled { workspace, node } => {
                    let ws = &self.workspaces[&workspace];
                    if !ws.tree.is_ancestor(snode, node) {
                        return Err(
                            "selected_node is not an ancestor of (or equal to) focused_window"
                                .into(),
                        );
                    }
                }
                _ => return Err("selected_node is Some while focused_window is not tiled".into()),
            }
        }

        Ok(())
    }
}
