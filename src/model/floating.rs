use crate::command::{Axis, FloatsOp, Rect, ToggleMode};
use crate::model::tree::WindowId;
use crate::model::workspaces::{centered_float_rect, clamp_rect_to_usable};
use crate::model::{DesktopState, Placement, TilingAnchor};

impl DesktopState {
    pub(crate) fn move_floating_family_to_workspace(
        &mut self,
        root_wid: &str,
        src_ws: u32,
        dest_ws: u32,
    ) {
        let usable = self.workspace_usable_rect(dest_ws);
        for wid in self.collect_floating_family(src_ws, root_wid) {
            let rec = &self.windows[&wid];
            self.workspaces
                .get_mut(&src_ws)
                .unwrap()
                .remove_member(&wid, &rec.placement);
            let rect = rec.float_rect.map(|r| clamp_rect_to_usable(r, usable));
            self.attach_float(dest_ws, wid, rect);
        }
    }

    fn attach_float(&mut self, workspace: u32, wid: WindowId, rect: Option<Rect>) {
        let rec = self.windows.get_mut(&wid).unwrap();
        rec.placement = Placement::Floating { workspace };
        rec.float_rect = rect;
        let ws = self.workspaces.get_mut(&workspace).unwrap();
        ws.focus_history.push(wid.clone());
        ws.floats.push(wid);
    }

    fn collect_floating_family(&self, ws_num: u32, root_wid: &str) -> Vec<WindowId> {
        self.workspaces[&ws_num]
            .floats
            .iter()
            .filter(|w| *w == root_wid || self.is_descendant_of(w, root_wid))
            .cloned()
            .collect()
    }

    pub(crate) fn set_window_floating(
        &mut self,
        wid: &str,
        mode: ToggleMode,
    ) -> Result<bool, String> {
        let (rec, ws_num) = self.placed_window(wid)?;
        let want_float = mode.resolve(rec.is_floating());
        if want_float == rec.is_floating() {
            return Ok(false);
        }
        let rec = rec.clone();
        if want_float {
            let Placement::Tiled { node, .. } = rec.placement else {
                unreachable!()
            };
            let tree = &mut self.workspaces.get_mut(&ws_num).unwrap().tree;
            let parent_axis = tree.parent_axis(node);
            let (_, fallback) = tree.remove_leaf(node)?;
            let sibling_window = fallback
                .and_then(|id| tree.first_leaf_under(id))
                .and_then(|id| tree.node(id)?.window())
                .map(str::to_owned);

            let usable = self.workspace_usable_rect(ws_num);
            let float_rect = restored_float_rect(rec.float_rect, usable, true);

            self.workspaces
                .get_mut(&ws_num)
                .unwrap()
                .floats
                .push(wid.to_owned());
            let wrec = self.windows.get_mut(wid).unwrap();
            wrec.placement = Placement::Floating { workspace: ws_num };
            wrec.float_rect = Some(float_rect);
            wrec.tiling_anchor = Some(TilingAnchor {
                workspace: ws_num,
                sibling_window,
                axis: parent_axis,
            });
        } else {
            self.workspaces
                .get_mut(&ws_num)
                .unwrap()
                .floats
                .retain(|w| w != wid);

            let anchor_target = rec
                .tiling_anchor
                .as_ref()
                .filter(|a| a.workspace == ws_num)
                .and_then(|a| {
                    let node = self
                        .windows
                        .get(a.sibling_window.as_ref()?)?
                        .tiled_node_on(ws_num)?;
                    Some((node, a.axis.unwrap_or(Axis::Horizontal)))
                });
            let target = anchor_target.or_else(|| {
                self.workspaces[&ws_num]
                    .tree
                    .first_leaf()
                    .map(|l| (l, Axis::Horizontal))
            });
            let nid = self.alloc_node_id();
            self.insert_tile(ws_num, (nid, wid.to_owned()), target, true, false)?;

            let wrec = self.windows.get_mut(wid).unwrap();
            wrec.placement = Placement::Tiled {
                workspace: ws_num,
                node: nid,
            };
        }
        Ok(true)
    }

    pub fn set_window_fullscreen(&mut self, wid: &str, mode: ToggleMode) -> Result<bool, String> {
        let (rec, ws_num) = self.placed_window(wid)?;
        let cur = rec.desired_fullscreen;
        let next = mode.resolve(cur);
        if next == cur {
            return Ok(false);
        }
        if next {
            for window in self
                .windows
                .values_mut()
                .filter(|w| w.workspace() == Some(ws_num))
            {
                window.desired_fullscreen = false;
            }
        }
        self.windows.get_mut(wid).unwrap().desired_fullscreen = next;
        Ok(true)
    }

    pub fn set_window_geometry(&mut self, wid: &str, rect: Rect) -> Result<bool, String> {
        let rec = self
            .windows
            .get_mut(wid)
            .ok_or_else(|| format!("window '{wid}' not found"))?;
        if !rec.is_floating() {
            return Err("window geometry override is only valid for floating windows".into());
        }
        if rect.width <= 0 || rect.height <= 0 {
            return Err("floating window dimensions must be > 0".into());
        }
        let changed = rec.float_rect != Some(rect);
        rec.float_rect = Some(rect);
        Ok(changed)
    }

    pub(crate) fn floats_op(&mut self, op: FloatsOp) -> bool {
        let Some(ws_num) = self.focused_workspace_num() else {
            return false;
        };
        let floats = &self.workspaces[&ws_num].floats;
        let do_stash = op == FloatsOp::Stash || (op == FloatsOp::Toggle && !floats.is_empty());
        if do_stash {
            if floats.is_empty() {
                return false;
            }
            for wid in floats.clone() {
                self.stash_window_and_family(&wid);
            }
            self.repair_focus_after_change();
            true
        } else {
            if self.stash.is_empty() {
                return false;
            }
            let usable = self.workspace_usable_rect(ws_num);
            let restored = std::mem::take(&mut self.stash);
            let last = restored.last().unwrap().clone();
            for wid in restored {
                let rect = restored_float_rect(self.windows[&wid].float_rect, usable, true);
                self.attach_float(ws_num, wid, Some(rect));
            }
            self.focus_window_direct(&last);
            self.prune_empty_workspaces();
            true
        }
    }

    pub(crate) fn stash_window_and_family(&mut self, wid: &str) {
        let Some(ws_num) = self.windows.get(wid).and_then(|w| w.workspace()) else {
            return;
        };
        let family = self.collect_floating_family(ws_num, wid);
        let ws = self.workspaces.get_mut(&ws_num).unwrap();
        for target in std::iter::once(wid.to_owned()).chain(family.into_iter().filter(|w| w != wid))
        {
            let mrec = self.windows.get_mut(&target).unwrap();
            ws.remove_member(&target, &mrec.placement);
            mrec.placement = Placement::Stashed;
            mrec.desired_fullscreen = false;
            if self.focused_window.as_deref() == Some(target.as_str()) {
                self.focused_window = None;
            }
            self.stash.push(target);
        }
    }
}

pub(super) fn restored_float_rect(rect: Option<Rect>, usable: Rect, clamp: bool) -> Rect {
    match rect {
        Some(r) if clamp => clamp_rect_to_usable(r, usable),
        Some(r) => r,
        None => centered_float_rect(usable),
    }
}

impl ToggleMode {
    pub(super) fn resolve(self, current: bool) -> bool {
        match self {
            Self::Toggle => !current,
            Self::On => true,
            Self::Off => false,
        }
    }
}
