use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::command::{Axis, TreeNodeSpec};
use crate::model::floating::restored_float_rect;
use crate::model::tree::{Node, NodeId, NodeKind, SplitTree, WindowId};
use crate::model::{
    DesktopState, OutputId, OutputState, Placement, WindowRecord, WorkspaceState, next_node,
};

pub const CHECKPOINT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopCheckpoint<'a> {
    pub version: u32,
    pub revision: u64,
    pub outputs: Vec<Cow<'a, OutputState>>,
    pub workspaces: Vec<WorkspaceCheckpoint>,
    pub windows: Vec<Cow<'a, WindowRecord>>,
    pub stash: Vec<WindowId>,
    pub focused_output: Option<String>,
    pub focused_window: Option<WindowId>,
    pub next_split_axis: Option<Axis>,
    pub passthrough: bool,
    pub workspace_mru: Vec<u32>,
}

pub type WorkspaceCheckpoint = WorkspaceState<String, Option<TreeNodeSpec>>;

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

pub fn take_checkpoint(path: &Path) -> Option<Result<DesktopCheckpoint<'static>, String>> {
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
    pub fn to_checkpoint(&self) -> DesktopCheckpoint<'_> {
        let output_name = |oid: Option<OutputId>| {
            oid.and_then(|id| self.outputs.get(&id))
                .map(|o| o.name.clone())
        };
        let workspaces = self
            .workspaces
            .values()
            .map(|ws| WorkspaceCheckpoint {
                number: ws.number,
                assigned_output: output_name(ws.assigned_output),
                evacuated_from: ws.evacuated_from.clone(),
                was_visible_when_parked: ws.was_visible_when_parked,
                tree: ws.tree.to_spec(),
                floats: ws.floats.clone(),
                focus_history: ws.focus_history.clone(),
            })
            .collect();
        DesktopCheckpoint {
            version: CHECKPOINT_VERSION,
            revision: self.revision,
            outputs: self.outputs.values().map(Cow::Borrowed).collect(),
            workspaces,
            windows: self.windows.values().map(Cow::Borrowed).collect(),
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
        let mut outputs: Vec<_> = self
            .outputs
            .values()
            .map(|o| (o.name.clone(), o.id))
            .collect();
        outputs.sort();
        let fallback_oid = outputs.first().map(|(_, id)| *id);
        // For duplicate connector names, prefer the same highest ID as the saved name index.
        let lookup = |name: &String| {
            outputs
                .iter()
                .rev()
                .find(|(n, _)| n == name)
                .map(|(_, id)| *id)
        };
        let saved_focus = cp.focused_output.as_ref().and_then(lookup).or(fallback_oid);

        self.workspaces.clear();
        self.stash.clear();
        self.next_split_axis = cp.next_split_axis;
        self.passthrough = cp.passthrough;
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
        for mut ws in cp.workspaces {
            let workspace = ws.number;
            if workspace == 0 || self.workspaces.contains_key(&workspace) {
                continue;
            }
            let owner = ws.assigned_output.as_ref().and_then(lookup);
            if owner.is_none() {
                if fallback_oid.is_some() {
                    migrated_workspaces.insert(workspace);
                }
                ws.evacuated_from = ws.evacuated_from.or(ws.assigned_output.take());
            }
            ws.was_visible_when_parked &= self.outputs.is_empty();
            let mut members = BTreeSet::new();
            let mut claim = |id: &str, placement| {
                let kept = reclaim(id, placement);
                if kept {
                    members.insert(id.to_owned());
                }
                kept
            };
            let root = ws.tree.take().and_then(|spec| {
                restore_node(spec, &mut self.next_node_id, &mut |id, node| {
                    claim(id, Placement::Tiled(workspace, node))
                })
            });
            ws.floats
                .retain(|w| claim(w, Placement::Floating(workspace)));
            ws.focus_history.retain(|w| members.remove(w));
            self.workspaces.insert(
                workspace,
                WorkspaceState {
                    tree: SplitTree { root },
                    assigned_output: owner.or(fallback_oid),
                    number: workspace,
                    evacuated_from: ws.evacuated_from,
                    was_visible_when_parked: ws.was_visible_when_parked,
                    floats: ws.floats,
                    focus_history: ws.focus_history,
                },
            );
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
            .map(|o| (o.name.clone(), o.visible_workspace))
            .collect();
        let mut used_visible = BTreeSet::new();
        for (name, oid) in outputs {
            let preferred = cp_vis.get(&name).copied().filter(|&n| n >= 1);
            let chosen = preferred
                .filter(|n| !used_visible.contains(n))
                .or_else(|| {
                    self.assigned_workspaces(oid)
                        .find(|n| !used_visible.contains(n))
                })
                .unwrap_or_else(|| self.lowest_unused_workspace_number());
            used_visible.insert(chosen);
            self.place_workspace(chosen, oid);
        }

        for wc in cp.windows {
            if let Some(rec) = self.windows.get_mut(&wc.id) {
                rec.float_rect = wc.float_rect;
                rec.tiling_anchor = wc.tiling_anchor.clone();
                rec.desired_fullscreen = wc.desired_fullscreen && !rec.is_stashed();
            }
        }
        for ws in self.workspaces.values() {
            let usable = self.workspace_usable_rect(ws.number);
            for wid in &ws.floats {
                let rec = self.windows.get_mut(wid).unwrap();
                rec.float_rect = Some(restored_float_rect(
                    rec.float_rect,
                    usable,
                    migrated_workspaces.contains(&ws.number),
                ));
            }
        }

        self.workspace_mru = cp
            .workspace_mru
            .into_iter()
            .filter(|n| self.workspaces.contains_key(n))
            .collect();
        self.focused_window = cp
            .focused_window
            .filter(|w| self.is_window_eligible_for_focus(w));
        self.focused_output = self
            .focused_window
            .as_ref()
            .and_then(|w| self.windows[w].workspace())
            .and_then(|ws| self.workspaces[&ws].assigned_output)
            .or(saved_focus);

        // Adopt any brand-new windows that appeared during the handoff.
        for record in live_windows.into_values() {
            self.adopt_window(record);
        }

        self.repair_focus_after_change();
        self.prune_empty_workspaces();
        self.pending_warp = None;
        Ok(())
    }
}

/// Recover only surviving leaves, collapsing splits and inheriting their saved weights.
fn restore_node(
    spec: TreeNodeSpec,
    counter: &mut u64,
    claim: &mut impl FnMut(&str, NodeId) -> bool,
) -> Option<Node> {
    let weight = spec
        .weight()
        .filter(|w| w.is_finite() && *w > 0.0)
        .unwrap_or(1.0);
    let kind = match spec {
        TreeNodeSpec::Leaf { window, .. } => {
            if !claim(&window, NodeId(*counter)) {
                return None;
            }
            NodeKind::Leaf(window)
        }
        TreeNodeSpec::Split { axis, children, .. } => {
            let mut live: Vec<_> = children
                .into_iter()
                .filter_map(|c| restore_node(c, counter, claim))
                .collect();
            match live.len() {
                0 => return None,
                1 => {
                    let mut child = live.pop().unwrap();
                    child.weight = weight;
                    return Some(child);
                }
                _ => NodeKind::Split(axis, live),
            }
        }
    };
    Some(Node {
        id: next_node(counter),
        kind,
        weight,
    })
}
