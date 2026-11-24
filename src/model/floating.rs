use crate::command::{Axis, FloatsOp, Rect, ToggleMode};
use crate::model::tree::{NodeId, NodeKind, SplitTree, WindowId};
use crate::model::workspaces::{centered_float_rect, clamp_rect_to_usable};
use crate::model::{DesktopState, OutputId, Placement, TilingAnchor};

impl DesktopState {
    pub(crate) fn move_floating_family_to_workspace(
        &mut self,
        root_wid: &str,
        src_ws: u32,
        dest_ws: u32,
        dest_oid: OutputId,
    ) -> Result<(), String> {
        let family = self.collect_floating_family(src_ws, root_wid);
        let dest_usable = self
            .outputs
            .get(&dest_oid)
            .map(|o| o.usable_rect)
            .unwrap_or_else(|| self.workspace_usable_rect(dest_ws));

        for wid in family {
            if let Some(ws) = self.workspaces.get_mut(&src_ws) {
                ws.floats.retain(|w| w != &wid);
                ws.focus_history.retain(|w| w != &wid);
            }
            self.workspaces
                .get_mut(&dest_ws)
                .unwrap()
                .floats
                .push(wid.clone());
            self.workspaces
                .get_mut(&dest_ws)
                .unwrap()
                .focus_history
                .push(wid.clone());
            if let Some(rec) = self.windows.get_mut(&wid) {
                rec.placement = Placement::Floating { workspace: dest_ws };
                if let Some(r) = rec.float_rect {
                    rec.float_rect = Some(clamp_rect_to_usable(r, dest_usable));
                }
            }
        }
        Ok(())
    }

    fn collect_floating_family(&self, ws_num: u32, root_wid: &str) -> Vec<WindowId> {
        let mut family = Vec::new();
        for wid in &self.workspaces[&ws_num].floats {
            if wid == root_wid || self.is_descendant_of(wid, root_wid) {
                family.push(wid.clone());
            }
        }
        family
    }

    pub(crate) fn set_window_floating(
        &mut self,
        wid: &str,
        mode: ToggleMode,
    ) -> Result<bool, String> {
        let rec = self
            .windows
            .get(wid)
            .ok_or_else(|| format!("window '{wid}' not found"))?
            .clone();
        let ws_num = rec
            .workspace()
            .ok_or_else(|| format!("window '{wid}' is stashed"))?;
        let cur_float = rec.is_floating();
        let want_float = match mode {
            ToggleMode::Toggle => !cur_float,
            ToggleMode::On => true,
            ToggleMode::Off => false,
        };
        if want_float == cur_float {
            return Ok(false);
        }

        if want_float {
            let Placement::Tiled { node, .. } = rec.placement else {
                unreachable!()
            };
            let tree = &mut self.workspaces.get_mut(&ws_num).unwrap().tree;
            let parent_id = tree.node(node).and_then(|n| n.parent);
            let parent_axis = parent_id.and_then(|pid| match &tree.nodes[&pid].kind {
                NodeKind::Split { axis, .. } => Some(*axis),
                _ => None,
            });
            let (_, fallback) = tree.detach_subtree(node)?;
            let sibling_window = fallback.and_then(|fid| {
                self.workspaces[&ws_num]
                    .tree
                    .first_leaf_under(fid)
                    .and_then(
                        |lid| match &self.workspaces[&ws_num].tree.nodes[&lid].kind {
                            NodeKind::Leaf { window } => Some(window.clone()),
                            _ => None,
                        },
                    )
            });

            let usable = self.workspace_usable_rect(ws_num);
            let float_rect = rec
                .float_rect
                .map(|r| clamp_rect_to_usable(r, usable))
                .unwrap_or_else(|| centered_float_rect(usable));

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
            if self.focused_window.as_deref() == Some(wid) {
                self.selected_node = None;
            }
        } else {
            self.workspaces
                .get_mut(&ws_num)
                .unwrap()
                .floats
                .retain(|w| w != wid);

            let anchor_target = rec.tiling_anchor.as_ref().and_then(|a| {
                if a.workspace != ws_num {
                    return None;
                }
                a.sibling_window.as_ref().and_then(|sw| {
                    match self.windows.get(sw).map(|r| &r.placement) {
                        Some(Placement::Tiled { workspace, node }) if *workspace == ws_num => {
                            Some((*node, a.axis.unwrap_or(Axis::Horizontal)))
                        }
                        _ => None,
                    }
                })
            });

            let nid = self.alloc_node_id();
            if let Some((target, axis)) = anchor_target {
                let mut sub = SplitTree::default();
                sub.insert_root_leaf(nid, wid.to_owned());
                let mut next_id = self.next_node_id;
                let mut alloc = || {
                    let id = NodeId(next_id);
                    next_id += 1;
                    id
                };
                self.workspaces
                    .get_mut(&ws_num)
                    .unwrap()
                    .tree
                    .attach_subtree_beside(target, axis, true, false, sub, &mut alloc)?;
                self.next_node_id = next_id;
            } else if let Some(target) = self.workspaces[&ws_num].tree.first_leaf() {
                let mut sub = SplitTree::default();
                sub.insert_root_leaf(nid, wid.to_owned());
                let mut next_id = self.next_node_id;
                let mut alloc = || {
                    let id = NodeId(next_id);
                    next_id += 1;
                    id
                };
                self.workspaces
                    .get_mut(&ws_num)
                    .unwrap()
                    .tree
                    .attach_subtree_beside(
                        target,
                        Axis::Horizontal,
                        true,
                        false,
                        sub,
                        &mut alloc,
                    )?;
                self.next_node_id = next_id;
            } else {
                self.workspaces
                    .get_mut(&ws_num)
                    .unwrap()
                    .tree
                    .insert_root_leaf(nid, wid.to_owned());
            }

            let wrec = self.windows.get_mut(wid).unwrap();
            wrec.placement = Placement::Tiled {
                workspace: ws_num,
                node: nid,
            };
            if self.focused_window.as_deref() == Some(wid) {
                self.selected_node = Some(nid);
            }
        }
        Ok(true)
    }

    pub fn set_window_fullscreen(&mut self, wid: &str, mode: ToggleMode) -> Result<bool, String> {
        let cur = self
            .windows
            .get(wid)
            .ok_or_else(|| format!("window '{wid}' not found"))?
            .desired_fullscreen;
        if self.windows[wid].is_stashed() {
            return Err(format!("window '{wid}' is stashed"));
        }
        let next = match mode {
            ToggleMode::Toggle => !cur,
            ToggleMode::On => true,
            ToggleMode::Off => false,
        };
        if next == cur {
            return Ok(false);
        }
        if next && let Some(ws_num) = self.windows[wid].workspace() {
            let others: Vec<WindowId> = self
                .windows
                .values()
                .filter(|w| w.workspace() == Some(ws_num) && w.desired_fullscreen && w.id != wid)
                .map(|w| w.id.clone())
                .collect();
            for o in others {
                self.windows.get_mut(&o).unwrap().desired_fullscreen = false;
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
        let has_floats = !self.workspaces[&ws_num].floats.is_empty();
        let do_stash = match op {
            FloatsOp::Toggle => has_floats,
            FloatsOp::Stash => true,
            FloatsOp::Restore => false,
        };

        if do_stash {
            if !has_floats {
                return false;
            }
            let floats = self.workspaces[&ws_num].floats.clone();
            for wid in floats {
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
            let mut last_restored = None;
            for wid in restored {
                if let Some(rec) = self.windows.get_mut(&wid) {
                    rec.placement = Placement::Floating { workspace: ws_num };
                    let rect = rec
                        .float_rect
                        .map(|r| clamp_rect_to_usable(r, usable))
                        .unwrap_or_else(|| centered_float_rect(usable));
                    rec.float_rect = Some(rect);
                    self.workspaces
                        .get_mut(&ws_num)
                        .unwrap()
                        .floats
                        .push(wid.clone());
                    self.workspaces
                        .get_mut(&ws_num)
                        .unwrap()
                        .focus_history
                        .push(wid.clone());
                    last_restored = Some(wid);
                }
            }
            if let Some(mru) = last_restored {
                self.focus_window_direct(&mru);
            }
            self.prune_empty_workspaces();
            true
        }
    }

    pub(crate) fn stash_window_and_family(&mut self, wid: &str) {
        let Some(rec) = self.windows.get(wid).cloned() else {
            return;
        };
        let mut to_stash = vec![wid.to_owned()];
        if let Some(ws_num) = rec.workspace() {
            for fw in &self.workspaces[&ws_num].floats {
                if fw != wid && self.is_descendant_of(fw, wid) {
                    to_stash.push(fw.clone());
                }
            }
        }
        for target in to_stash {
            let Some(trec) = self.windows.get(&target).cloned() else {
                continue;
            };
            if trec.is_stashed() {
                continue;
            }
            if let Some(ws_num) = trec.workspace()
                && let Some(ws) = self.workspaces.get_mut(&ws_num)
            {
                ws.floats.retain(|w| w != &target);
                ws.focus_history.retain(|w| w != &target);
            }
            let mrec = self.windows.get_mut(&target).unwrap();
            mrec.placement = Placement::Stashed;
            mrec.desired_fullscreen = false;
            if self.focused_window.as_deref() == Some(target.as_str()) {
                self.focused_window = None;
                self.selected_node = None;
            }
            if !self.stash.contains(&target) {
                self.stash.push(target);
            }
        }
    }
}
