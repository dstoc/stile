use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::command::{Axis, Rect, TreeNodeSpec};
use crate::model::tree::{SplitTree, WindowId};
use crate::model::workspaces::{centered_float_rect, clamp_rect_to_usable};
use crate::model::{DesktopState, OutputId, Placement, TilingAnchor, WorkspaceState, next_node};

pub const CHECKPOINT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopCheckpoint {
    pub version: u32,
    pub revision: u64,
    pub outputs: Vec<OutputCheckpoint>,
    pub workspaces: Vec<WorkspaceCheckpoint>,
    pub windows: Vec<WindowCheckpoint>,
    pub stash: Vec<WindowId>,
    pub focused_output: Option<String>,
    pub focused_window: Option<WindowId>,
    pub next_split_axis: Option<Axis>,
    pub passthrough: bool,
    pub workspace_mru: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputCheckpoint {
    pub name: String,
    pub visible_workspace: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceCheckpoint {
    pub number: u32,
    pub assigned_output: Option<String>,
    pub evacuated_from: Option<String>,
    pub was_visible_when_parked: bool,
    pub root: Option<TreeNodeSpec>,
    pub floats: Vec<WindowId>,
    pub focus_history: Vec<WindowId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowCheckpoint {
    pub id: WindowId,
    pub float_rect: Option<Rect>,
    pub tiling_anchor: Option<TilingAnchor>,
    pub desired_fullscreen: bool,
}

pub fn checkpoint_path(socket_path: &Path) -> PathBuf {
    socket_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("restart-state.json")
}

pub fn write_checkpoint_atomic(path: &Path, cp: &DesktopCheckpoint) -> Result<(), String> {
    let payload = serde_json::to_vec(cp).map_err(|e| format!("serialize checkpoint: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    let mut f = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| format!("open {}: {e}", tmp.display()))?;
    f.write_all(&payload)
        .map_err(|e| format!("write {}: {e}", tmp.display()))?;
    f.flush()
        .map_err(|e| format!("flush {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path)
        .map_err(|e| format!("rename {} -> {}: {e}", tmp.display(), path.display()))?;
    Ok(())
}

pub fn take_checkpoint(path: &Path) -> Option<Result<DesktopCheckpoint, String>> {
    if !path.exists() {
        return None;
    }
    let read_res = fs::read(path);
    let _ = fs::remove_file(path);
    Some(match read_res {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("parse checkpoint: {e}")),
        Err(e) => Err(format!("read {}: {e}", path.display())),
    })
}

impl DesktopState {
    pub fn to_checkpoint(&self) -> DesktopCheckpoint {
        let output_name = |oid: Option<OutputId>| {
            oid.and_then(|id| self.outputs.get(&id))
                .map(|o| o.name.clone())
        };
        let outputs = self
            .outputs
            .values()
            .map(|o| OutputCheckpoint {
                name: o.name.clone(),
                visible_workspace: o.visible_workspace,
            })
            .collect();
        let workspaces = self
            .workspaces
            .values()
            .map(|ws| WorkspaceCheckpoint {
                number: ws.number,
                assigned_output: output_name(ws.assigned_output),
                evacuated_from: ws.evacuated_from.clone(),
                was_visible_when_parked: ws.was_visible_when_parked,
                root: ws.tree.to_spec(),
                floats: ws.floats.clone(),
                focus_history: ws.focus_history.clone(),
            })
            .collect();
        let windows = self
            .windows
            .values()
            .map(|w| WindowCheckpoint {
                id: w.id.clone(),
                float_rect: w.float_rect,
                tiling_anchor: w.tiling_anchor.clone(),
                desired_fullscreen: w.desired_fullscreen,
            })
            .collect();
        DesktopCheckpoint {
            version: CHECKPOINT_VERSION,
            revision: self.revision,
            outputs,
            workspaces,
            windows,
            stash: self.stash.clone(),
            focused_output: output_name(self.focused_output),
            focused_window: self.focused_window.clone(),
            next_split_axis: self.next_split_axis,
            passthrough: self.passthrough,
            workspace_mru: self.workspace_mru.clone(),
        }
    }

    pub fn restore_checkpoint(&mut self, cp: DesktopCheckpoint) -> Result<(), String> {
        if cp.version != CHECKPOINT_VERSION {
            return Err(format!("unsupported checkpoint version {}", cp.version));
        }

        let mut live_windows = std::mem::take(&mut self.windows);
        let output_by_name: BTreeMap<String, OutputId> = self
            .outputs
            .values()
            .map(|o| (o.name.clone(), o.id))
            .collect();
        let fallback_oid = self.first_output_by_name();

        self.workspaces.clear();
        self.stash.clear();
        self.workspace_mru.clear();
        self.focused_output = None;
        self.focused_window = None;
        self.next_split_axis = cp.next_split_axis;
        self.passthrough = cp.passthrough;
        self.pending_warp = None;
        self.revision = cp.revision;

        // Removing a live record claims it exactly once, even if a stale checkpoint lists it twice.
        let mut reclaim = |wid: &str, placement| {
            let Some(mut rec) = live_windows.remove(wid) else {
                return false;
            };
            rec.placement = placement;
            rec.rules_applied = true;
            self.windows.insert(rec.id.clone(), rec);
            true
        };
        let mut migrated_workspaces = BTreeSet::new();
        for ws_cp in cp.workspaces {
            if ws_cp.number == 0 || self.workspaces.contains_key(&ws_cp.number) {
                continue;
            }
            let exact_oid = ws_cp
                .assigned_output
                .as_ref()
                .and_then(|name| output_by_name.get(name).copied());
            let assigned_output = exact_oid.or(fallback_oid);
            if exact_oid.is_none() && assigned_output.is_some() {
                migrated_workspaces.insert(ws_cp.number);
            }
            let evacuated_from = if exact_oid.is_some() {
                ws_cp.evacuated_from
            } else {
                ws_cp.evacuated_from.or(ws_cp.assigned_output)
            };

            let mut ws = WorkspaceState::new(ws_cp.number, assigned_output);
            ws.evacuated_from = evacuated_from;
            ws.was_visible_when_parked = self.outputs.is_empty() && ws_cp.was_visible_when_parked;

            let workspace = ws.number;
            let mut leaf_ids = BTreeMap::new();
            let root = ws_cp.root.and_then(|root| {
                prune_spec(root, &mut |wid| {
                    let node = super::tree::NodeId(self.next_node_id);
                    if !reclaim(wid, Placement::Tiled { workspace, node }) {
                        return false;
                    }
                    leaf_ids.insert(wid.to_owned(), next_node(&mut self.next_node_id));
                    true
                })
            });
            if let Some(root) = root {
                ws.tree = SplitTree::from_spec(
                    &root,
                    &leaf_ids,
                    workspace,
                    |w| leaf_ids.contains_key(w),
                    &mut || next_node(&mut self.next_node_id),
                )?;
            }
            ws.floats = ws_cp
                .floats
                .into_iter()
                .filter(|w| reclaim(w, Placement::Floating { workspace }))
                .collect();
            let mut members: BTreeSet<_> = leaf_ids.keys().chain(&ws.floats).collect();
            ws.focus_history = ws_cp
                .focus_history
                .into_iter()
                .filter(|w| members.remove(w))
                .collect();
            self.workspaces.insert(workspace, ws);
        }

        self.stash = cp
            .stash
            .into_iter()
            .filter(|w| reclaim(w, Placement::Stashed))
            .collect();

        // Assign a distinct visible_workspace to every live output in deterministic name order.
        let cp_vis: BTreeMap<String, u32> = cp
            .outputs
            .into_iter()
            .map(|o| (o.name, o.visible_workspace))
            .collect();
        let mut out_order: Vec<_> = self
            .outputs
            .values()
            .map(|o| (o.name.clone(), o.id))
            .collect();
        out_order.sort();
        let mut used_visible = BTreeSet::new();
        for (name, oid) in out_order {
            let preferred = cp_vis.get(&name).copied().filter(|&n| n >= 1);
            let chosen = preferred
                .filter(|n| !used_visible.contains(n))
                .or_else(|| {
                    self.workspaces
                        .iter()
                        .find(|(n, ws)| {
                            ws.assigned_output == Some(oid) && !used_visible.contains(*n)
                        })
                        .map(|(&n, _)| n)
                })
                .unwrap_or_else(|| self.lowest_unused_workspace_number());
            used_visible.insert(chosen);
            self.outputs.get_mut(&oid).unwrap().visible_workspace = chosen;
            let ws = self
                .workspaces
                .entry(chosen)
                .or_insert_with(|| WorkspaceState::new(chosen, Some(oid)));
            ws.assigned_output = Some(oid);
            ws.evacuated_from = None;
        }

        for wc in cp.windows {
            if let Some(rec) = self.windows.get_mut(&wc.id) {
                rec.float_rect = wc.float_rect;
                rec.tiling_anchor = wc.tiling_anchor;
                rec.desired_fullscreen = wc.desired_fullscreen && !rec.is_stashed();
            }
        }
        for ws in self.workspaces.values() {
            let usable = self.workspace_usable_rect(ws.number);
            for wid in &ws.floats {
                let rec = self.windows.get_mut(wid).unwrap();
                let rect = rec
                    .float_rect
                    .unwrap_or_else(|| centered_float_rect(usable));
                rec.float_rect = Some(
                    if migrated_workspaces.contains(&ws.number) && rec.float_rect.is_some() {
                        clamp_rect_to_usable(rect, usable)
                    } else {
                        rect
                    },
                );
            }
        }

        self.workspace_mru = cp
            .workspace_mru
            .into_iter()
            .filter(|n| self.workspaces.contains_key(n))
            .collect();
        self.focused_output = cp
            .focused_output
            .and_then(|name| output_by_name.get(&name).copied())
            .or(fallback_oid);
        self.focused_window = cp
            .focused_window
            .filter(|w| self.is_window_eligible_for_focus(w));
        if let Some(fw) = &self.focused_window
            && let Some(ws_num) = self.windows[fw].workspace()
            && let Some(oid) = self.workspaces[&ws_num].assigned_output
        {
            self.focused_output = Some(oid);
        }

        // Adopt any brand-new windows that appeared during the handoff.
        for (_, rec) in live_windows {
            let (id, app_id, title, parent) = (rec.id, rec.app_id, rec.title, rec.parent);
            self.add_window(id.clone(), app_id, title, parent);
            if let Some(added) = self.windows.get_mut(&id) {
                added.min_size = rec.min_size;
                added.max_size = rec.max_size;
                added.observed_dimensions = rec.observed_dimensions;
            }
        }

        self.repair_focus_after_change();
        self.prune_empty_workspaces();
        self.pending_warp = None;
        Ok(())
    }
}

fn prune_spec(
    mut spec: TreeNodeSpec,
    claim: &mut impl FnMut(&str) -> bool,
) -> Option<TreeNodeSpec> {
    let valid_weight = spec.weight().filter(|w| w.is_finite() && *w > 0.0);
    match &mut spec {
        TreeNodeSpec::Leaf { window, .. } if !claim(window) => return None,
        TreeNodeSpec::Split { children, .. } => {
            *children = std::mem::take(children)
                .into_iter()
                .filter_map(|child| prune_spec(child, claim))
                .collect();
            match children.len() {
                0 => return None,
                1 => spec = children.pop().unwrap(),
                _ => {}
            }
        }
        _ => {}
    }
    match &mut spec {
        TreeNodeSpec::Leaf { weight, .. } | TreeNodeSpec::Split { weight, .. } => {
            *weight = valid_weight
        }
    }
    Some(spec)
}
