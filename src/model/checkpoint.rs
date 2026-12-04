use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::command::{Axis, Rect, TreeNodeSpec};
use crate::model::tree::WindowId;
use crate::model::{DesktopState, OutputId, Placement, TilingAnchor, WorkspaceState};

pub const CHECKPOINT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopCheckpoint<'a> {
    pub version: u32,
    pub revision: u64,
    pub outputs: Vec<OutputCheckpoint<'a>>,
    pub workspaces: Vec<WorkspaceCheckpoint<'a>>,
    pub windows: Vec<WindowCheckpoint<'a>>,
    pub stash: Cow<'a, [WindowId]>,
    pub focused_output: Option<String>,
    pub focused_window: Option<WindowId>,
    pub next_split_axis: Option<Axis>,
    pub passthrough: bool,
    pub workspace_mru: Cow<'a, [u32]>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputCheckpoint<'a> {
    pub name: Cow<'a, str>,
    pub visible_workspace: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowCheckpoint<'a> {
    pub id: Cow<'a, str>,
    pub float_rect: Option<Rect>,
    pub tiling_anchor: Option<Cow<'a, TilingAnchor>>,
    pub desired_fullscreen: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceCheckpoint<'a> {
    pub number: u32,
    #[serde(flatten)]
    pub layout: WorkspaceState<String, Option<TreeNodeSpec>, Cow<'a, [WindowId]>>,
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
            .iter()
            .map(|(&number, ws)| WorkspaceCheckpoint {
                number,
                layout: WorkspaceState {
                    assigned_output: output_name(ws.assigned_output),
                    evacuated_from: ws.evacuated_from.clone(),
                    was_visible_when_parked: ws.was_visible_when_parked,
                    tree: self.layout.to_spec(ws.tree),
                    floats: Cow::Borrowed(&ws.floats),
                    focus_history: Cow::Borrowed(&ws.focus_history),
                },
            })
            .collect();
        DesktopCheckpoint {
            version: CHECKPOINT_VERSION,
            revision: self.revision,
            outputs: self
                .outputs
                .values()
                .map(|o| OutputCheckpoint {
                    name: Cow::Borrowed(&o.name),
                    visible_workspace: o.visible_workspace,
                })
                .collect(),
            workspaces,
            windows: self
                .windows
                .values()
                .map(|w| WindowCheckpoint {
                    id: Cow::Borrowed(&w.id),
                    float_rect: w.float_rect,
                    tiling_anchor: w.tiling_anchor.as_ref().map(Cow::Borrowed),
                    desired_fullscreen: w.desired_fullscreen,
                })
                .collect(),
            stash: Cow::Borrowed(&self.stash),
            focused_output: output_name(self.focused_output),
            focused_window: self.focused_window.clone(),
            next_split_axis: self.next_split_axis,
            passthrough: self.passthrough,
            workspace_mru: Cow::Borrowed(&self.workspace_mru),
        }
    }

    pub fn restore_checkpoint(&mut self, cp: DesktopCheckpoint) -> Result<(), String> {
        if cp.version != CHECKPOINT_VERSION {
            return Err(format!("unsupported checkpoint version {}", cp.version));
        }

        let mut live_windows = std::mem::take(&mut self.windows);
        let mut outputs: Vec<_> = self.outputs.keys().copied().collect();
        outputs.sort_by_key(|id| &self.outputs[id].name);
        let fallback_oid = outputs.first().copied();
        // For duplicate connector names, prefer the same highest ID as the saved name index.
        let lookup = |name: &String| {
            self.outputs
                .values()
                .rfind(|o| &o.name == name)
                .map(|o| o.id)
        };
        let saved_focus = cp.focused_output.as_ref().and_then(lookup).or(fallback_oid);

        for root in self.workspaces.values().filter_map(|ws| ws.tree) {
            root.remove_subtree(&mut self.layout.0);
        }
        self.workspaces.clear();
        self.next_split_axis = cp.next_split_axis;
        self.passthrough = cp.passthrough;
        self.revision = cp.revision;
        self.float_stack_rank = 0;

        // Removing a live record claims it exactly once, even if a stale checkpoint lists it twice.
        let mut reclaim = |wid: &str, placement| {
            let Some(mut rec) = live_windows.remove(wid) else {
                return false;
            };
            rec.placement = placement;
            rec.float_stack_rank = 0;
            rec.placement_overridden = true;
            self.windows.insert(rec.id.clone(), rec);
            true
        };
        let mut migrated_workspaces = BTreeSet::new();
        for WorkspaceCheckpoint {
            number: workspace,
            layout: mut ws,
        } in cp.workspaces
        {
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
            let root = ws.tree.take().and_then(|spec| {
                self.layout.build(spec, &mut |layout, wid| {
                    let id = layout.leaf(wid.clone());
                    if reclaim(&wid, Placement::Tiled(workspace, id)) {
                        return Some(id);
                    }
                    id.remove(&mut layout.0);
                    None
                })
            });
            let mut floats = ws.floats.into_owned();
            floats.retain(|w| reclaim(w, Placement::Floating(workspace)));
            let mut members: BTreeSet<&str> = self
                .layout
                .leaves(root)
                .map(|(_, w)| w)
                .chain(floats.iter().map(String::as_str))
                .collect();
            let mut focus_history = ws.focus_history.into_owned();
            focus_history.retain(|w| members.remove(w.as_str()));
            self.workspaces.insert(
                workspace,
                WorkspaceState {
                    tree: root,
                    assigned_output: owner.or(fallback_oid),
                    evacuated_from: ws.evacuated_from,
                    was_visible_when_parked: ws.was_visible_when_parked,
                    floats,
                    focus_history,
                },
            );
        }

        self.stash = cp.stash.into_owned();
        self.stash.retain(|w| reclaim(w, Placement::Stashed));

        // Assign a distinct visible_workspace to every live output in deterministic name order.
        let cp_vis: BTreeMap<_, _> = cp
            .outputs
            .into_iter()
            .map(|o| (o.name, o.visible_workspace))
            .collect();
        let mut used_visible = BTreeSet::new();
        for oid in outputs {
            let preferred = cp_vis
                .get(self.outputs[&oid].name.as_str())
                .copied()
                .filter(|n| *n > 0 && !used_visible.contains(n));
            let shown = self.show_workspace(oid, preferred);
            used_visible.insert(shown);
            self.workspaces.get_mut(&shown).unwrap().evacuated_from = None;
        }

        for wc in cp.windows {
            if let Some(rec) = self.windows.get_mut(wc.id.as_ref()) {
                rec.float_rect = wc.float_rect;
                rec.tiling_anchor = wc.tiling_anchor.map(Cow::into_owned);
                rec.desired_fullscreen = wc.desired_fullscreen && !rec.is_stashed();
            }
        }
        for (&number, ws) in &self.workspaces {
            let usable = self.workspace_usable_rect(number);
            for wid in &ws.floats {
                let rec = self.windows.get_mut(wid).unwrap();
                rec.float_rect =
                    Some(rec.float_rect_on(usable, migrated_workspaces.contains(&number)));
            }
        }

        self.workspace_mru = cp.workspace_mru.into_owned();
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
            self.adopt_window(record, None);
        }

        self.settle_workspaces();
        self.pending_warp = None;
        Ok(())
    }
}
