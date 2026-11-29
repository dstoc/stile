use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::command::{Axis, Rect, TreeNodeSpec};
use crate::model::tree::{SplitTree, WindowId};
use crate::model::workspaces::{centered_float_rect, clamp_rect_to_usable};
use crate::model::{DesktopState, OutputId, Placement, TilingAnchor, WorkspaceState};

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
        let live_ids: BTreeSet<WindowId> = live_windows.keys().cloned().collect();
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

        let mut claimed = BTreeSet::new();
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
            ws.was_visible_when_parked = if self.outputs.is_empty() {
                ws_cp.was_visible_when_parked
            } else {
                false
            };

            if let Some(root_spec) = &ws_cp.root
                && let Some(pruned) = prune_spec(root_spec, &live_ids, &mut claimed)
            {
                let mut leaf_ids = BTreeMap::new();
                collect_spec_leaves(&pruned, &mut |wid| {
                    leaf_ids.insert(wid.to_owned(), self.alloc_node_id());
                });
                ws.tree = SplitTree::from_spec(
                    &pruned,
                    &leaf_ids,
                    ws_cp.number,
                    |w| live_ids.contains(w),
                    &mut || self.alloc_node_id(),
                )?;
                for (wid, nid) in leaf_ids {
                    live_windows.get_mut(&wid).unwrap().placement = Placement::Tiled {
                        workspace: ws_cp.number,
                        node: nid,
                    };
                }
            }

            let mut ws_members: BTreeSet<WindowId> =
                ws.tree.leaves().into_iter().map(|(_, w)| w).collect();
            for wid in ws_cp.floats {
                if live_ids.contains(&wid) && claimed.insert(wid.clone()) {
                    live_windows.get_mut(&wid).unwrap().placement = Placement::Floating {
                        workspace: ws_cp.number,
                    };
                    ws.floats.push(wid.clone());
                    ws_members.insert(wid);
                }
            }
            for wid in ws_cp.focus_history {
                if ws_members.contains(&wid) && !ws.focus_history.contains(&wid) {
                    ws.focus_history.push(wid);
                }
            }
            self.workspaces.insert(ws_cp.number, ws);
        }

        for wid in cp.stash {
            if live_ids.contains(&wid) && claimed.insert(wid.clone()) {
                live_windows.get_mut(&wid).unwrap().placement = Placement::Stashed;
                self.stash.push(wid);
            }
        }

        let win_meta: BTreeMap<WindowId, WindowCheckpoint> =
            cp.windows.into_iter().map(|w| (w.id.clone(), w)).collect();

        // Assign a distinct visible_workspace to every live output in deterministic name order.
        let cp_vis: BTreeMap<String, u32> = cp
            .outputs
            .into_iter()
            .map(|o| (o.name, o.visible_workspace))
            .collect();
        let mut out_order: Vec<(String, OutputId)> = self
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
            if let Some(ws) = self.workspaces.get_mut(&chosen) {
                ws.assigned_output = Some(oid);
                ws.evacuated_from = None;
            } else {
                self.workspaces
                    .insert(chosen, WorkspaceState::new(chosen, Some(oid)));
            }
        }

        for wid in &claimed {
            let mut rec = live_windows.remove(wid).unwrap();
            rec.rules_applied = true;
            if let Some(wc) = win_meta.get(wid) {
                rec.float_rect = wc.float_rect;
                rec.tiling_anchor = wc.tiling_anchor.clone();
                rec.desired_fullscreen = wc.desired_fullscreen && !rec.is_stashed();
            }
            if let Placement::Floating { workspace } = rec.placement {
                let usable = self.workspace_usable_rect(workspace);
                let migrated = migrated_workspaces.contains(&workspace);
                rec.float_rect = Some(
                    rec.float_rect
                        .map(|r| {
                            if migrated {
                                clamp_rect_to_usable(r, usable)
                            } else {
                                r
                            }
                        })
                        .unwrap_or_else(|| centered_float_rect(usable)),
                );
            }
            self.windows.insert(wid.clone(), rec);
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

fn valid_weight(w: Option<f64>) -> Option<f64> {
    w.filter(|v| v.is_finite() && *v > 0.0)
}

fn prune_spec(
    spec: &TreeNodeSpec,
    live: &BTreeSet<WindowId>,
    claimed: &mut BTreeSet<WindowId>,
) -> Option<TreeNodeSpec> {
    match spec {
        TreeNodeSpec::Leaf { window, weight } => {
            if live.contains(window) && claimed.insert(window.clone()) {
                Some(TreeNodeSpec::Leaf {
                    window: window.clone(),
                    weight: valid_weight(*weight),
                })
            } else {
                None
            }
        }
        TreeNodeSpec::Split {
            axis,
            children,
            weight,
        } => {
            let mut kept: Vec<TreeNodeSpec> = children
                .iter()
                .filter_map(|ch| prune_spec(ch, live, claimed))
                .collect();
            let w = valid_weight(*weight);
            match kept.len() {
                0 => None,
                1 => {
                    let only = kept.pop().unwrap();
                    Some(match only {
                        TreeNodeSpec::Leaf { window, .. } => {
                            TreeNodeSpec::Leaf { window, weight: w }
                        }
                        TreeNodeSpec::Split { axis, children, .. } => TreeNodeSpec::Split {
                            axis,
                            children,
                            weight: w,
                        },
                    })
                }
                _ => Some(TreeNodeSpec::Split {
                    axis: *axis,
                    children: kept,
                    weight: w,
                }),
            }
        }
    }
}

fn collect_spec_leaves<'a>(spec: &'a TreeNodeSpec, f: &mut impl FnMut(&'a str)) {
    match spec {
        TreeNodeSpec::Leaf { window, .. } => f(window),
        TreeNodeSpec::Split { children, .. } => {
            for ch in children {
                collect_spec_leaves(ch, f);
            }
        }
    }
}
