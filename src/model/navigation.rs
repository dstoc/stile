use std::collections::BTreeMap;

use crate::command::{Axis, Direction, DropEdge, LayerTarget, Rect, SplitOp, TreeNodeSpec};
use crate::model::tree::{NodeId, NodeKind, SplitTree, WindowId};
use crate::model::workspaces::{centered_float_rect, clamp_rect_to_usable, pick_directional_rect};
use crate::model::{DesktopState, Placement};

const FLOAT_MOVE_STEP: i32 = 40;

impl DesktopState {
    pub fn focus_window_direct(&mut self, wid: &str) {
        let Some(rec) = self.windows.get(wid) else {
            return;
        };
        let Some(ws_num) = rec.workspace() else {
            return;
        };
        if let Some(oid) = self
            .workspaces
            .get(&ws_num)
            .and_then(|ws| ws.assigned_output)
        {
            self.focused_output = Some(oid);
            if let Some(out) = self.outputs.get_mut(&oid) {
                out.visible_workspace = ws_num;
            }
        }
        self.focused_window = Some(wid.to_owned());
        if let Some(ws) = self.workspaces.get_mut(&ws_num) {
            ws.focus_history.retain(|w| w != wid);
            ws.focus_history.push(wid.to_owned());
        }
        self.touch_workspace_mru(ws_num);
    }

    pub(crate) fn focus_window_by_id(&mut self, wid: &str) -> Result<bool, String> {
        let rec = self
            .windows
            .get(wid)
            .ok_or_else(|| format!("window '{wid}' not found"))?;
        let ws_num = rec
            .workspace()
            .ok_or_else(|| format!("window '{wid}' is stashed"))?;
        let changed = self.focused_window.as_deref() != Some(wid);
        self.exit_unrelated_fullscreen_if_needed(ws_num, wid);
        self.focus_window_direct(wid);
        Ok(changed)
    }

    fn pick_workspace_mru(&self, ws_num: u32, floating_filter: Option<bool>) -> Option<WindowId> {
        let ws = self.workspaces.get(&ws_num)?;
        let eligible = |w: &WindowId| {
            self.is_window_eligible_for_focus(w)
                && floating_filter.is_none_or(|f| self.windows[w].is_floating() == f)
        };
        ws.focus_history
            .iter()
            .rev()
            .find(|w| eligible(w))
            .cloned()
            .or_else(|| {
                (floating_filter != Some(false))
                    .then(|| ws.floats.iter().rev().find(|w| eligible(w)).cloned())
                    .flatten()
            })
            .or_else(|| {
                (floating_filter != Some(true))
                    .then(|| {
                        ws.tree
                            .leaves()
                            .into_iter()
                            .map(|(_, w)| w)
                            .find(|w| eligible(w))
                    })
                    .flatten()
            })
    }

    pub(crate) fn focus_workspace_mru(&mut self, ws_num: u32) {
        if let Some(wid) = self.pick_workspace_mru(ws_num, None) {
            self.focus_window_direct(&wid);
        } else {
            self.focused_window = None;
        }
    }

    pub(crate) fn repair_focus_after_change(&mut self) {
        if let Some(fwin) = self.focused_window.clone()
            && self.is_window_eligible_for_focus(&fwin)
        {
            return;
        }
        if let Some(ws) = self.focused_workspace_num() {
            self.focus_workspace_mru(ws);
        } else {
            self.focused_window = None;
        }
    }

    pub(crate) fn focus_layer(&mut self, layer: LayerTarget) -> bool {
        let Some(ws_num) = self.focused_workspace_num() else {
            return false;
        };
        let cur_is_float = self
            .focused_window
            .as_ref()
            .is_some_and(|w| self.windows[w].is_floating());
        let want_float = match layer {
            LayerTarget::Floating => true,
            LayerTarget::Tiled => false,
            LayerTarget::Other => !cur_is_float,
        };
        if want_float == cur_is_float && self.focused_window.is_some() {
            return false;
        }
        let Some(wid) = self.pick_workspace_mru(ws_num, Some(want_float)) else {
            return false;
        };
        self.focus_window_direct(&wid);
        true
    }

    fn layer_rects_on_workspace(&self, ws_num: u32, floating: bool) -> Vec<(WindowId, Rect)> {
        let Some(ws) = self.workspaces.get(&ws_num) else {
            return Vec::new();
        };
        let usable = self.workspace_usable_rect(ws_num);
        if floating {
            ws.floats
                .iter()
                .filter(|w| self.is_window_eligible_for_focus(w))
                .map(|w| {
                    (
                        w.clone(),
                        self.windows[w]
                            .float_rect
                            .unwrap_or_else(|| centered_float_rect(usable)),
                    )
                })
                .collect()
        } else {
            ws.tree
                .compute_layout(usable)
                .into_iter()
                .filter(|(w, r)| !r.is_empty() && self.is_window_eligible_for_focus(w))
                .collect()
        }
    }

    pub(crate) fn focus_direction(&mut self, dir: Direction) -> bool {
        let Some(fout) = self.focused_output else {
            return false;
        };
        let ws_num = self.outputs[&fout].visible_workspace;
        let Some(fwin) = self.focused_window.clone() else {
            if let Some(noid) = self.neighbor_output_in_direction(fout, dir) {
                let nws = self.outputs[&noid].visible_workspace;
                self.focused_output = Some(noid);
                self.focus_workspace_mru(nws);
                return self.focused_window.is_some() || self.focused_output == Some(noid);
            }
            return false;
        };

        let floating = self.windows[&fwin].is_floating();
        let local = self.layer_rects_on_workspace(ws_num, floating);
        let Some(src_rect) = local.iter().find(|(w, _)| *w == fwin).map(|(_, r)| *r) else {
            return false;
        };

        let others: Vec<(usize, Rect)> = local
            .iter()
            .enumerate()
            .filter(|(_, (w, _))| *w != fwin)
            .map(|(i, (_, r))| (i, *r))
            .collect();

        if let Some(idx) = pick_directional_rect(src_rect, dir, &others, |i| local[i].0.clone()) {
            let wid = local[idx].0.clone();
            self.focus_window_direct(&wid);
            return true;
        }

        if let Some(noid) = self.neighbor_output_in_direction(fout, dir) {
            let nws = self.outputs[&noid].visible_workspace;
            let remote = self.layer_rects_on_workspace(nws, floating);
            let r_cands: Vec<(usize, Rect)> = remote
                .iter()
                .enumerate()
                .map(|(i, (_, r))| (i, *r))
                .collect();
            if let Some(idx) =
                pick_directional_rect(src_rect, dir, &r_cands, |i| remote[i].0.clone())
            {
                let wid = remote[idx].0.clone();
                self.focus_window_direct(&wid);
                return true;
            }
        }

        if others.is_empty() {
            return false;
        }
        let usable = self.workspace_usable_rect(ws_num);
        let virtual_src = match dir {
            Direction::Left => Rect::new(
                usable.right() + 1,
                src_rect.y,
                src_rect.width,
                src_rect.height,
            ),
            Direction::Right => Rect::new(
                usable.x - src_rect.width - 1,
                src_rect.y,
                src_rect.width,
                src_rect.height,
            ),
            Direction::Up => Rect::new(
                src_rect.x,
                usable.bottom() + 1,
                src_rect.width,
                src_rect.height,
            ),
            Direction::Down => Rect::new(
                src_rect.x,
                usable.y - src_rect.height - 1,
                src_rect.width,
                src_rect.height,
            ),
        };
        if let Some(idx) = pick_directional_rect(virtual_src, dir, &others, |i| local[i].0.clone())
        {
            let wid = local[idx].0.clone();
            self.focus_window_direct(&wid);
            return true;
        }
        false
    }

    pub(crate) fn move_direction(&mut self, dir: Direction) -> Result<bool, String> {
        let Some(fwin) = self.focused_window.clone() else {
            return Ok(false);
        };
        let ws_num = self.windows[&fwin].workspace().ok_or("window stashed")?;

        if self.windows[&fwin].is_floating() {
            let usable = self.workspace_usable_rect(ws_num);
            let cur = self.windows[&fwin]
                .float_rect
                .unwrap_or_else(|| centered_float_rect(usable));
            let moved = match dir {
                Direction::Left => Rect::new(cur.x - FLOAT_MOVE_STEP, cur.y, cur.width, cur.height),
                Direction::Right => {
                    Rect::new(cur.x + FLOAT_MOVE_STEP, cur.y, cur.width, cur.height)
                }
                Direction::Up => Rect::new(cur.x, cur.y - FLOAT_MOVE_STEP, cur.width, cur.height),
                Direction::Down => Rect::new(cur.x, cur.y + FLOAT_MOVE_STEP, cur.width, cur.height),
            };
            let clamped = clamp_rect_to_usable(moved, usable);
            if clamped == cur {
                return Ok(false);
            }
            self.windows.get_mut(&fwin).unwrap().float_rect = Some(clamped);
            return Ok(true);
        }

        let Placement::Tiled { node: leaf, .. } = self.windows[&fwin].placement else {
            unreachable!()
        };

        if let Some(parent_id) = self.workspaces[&ws_num]
            .tree
            .node(leaf)
            .and_then(|n| n.parent)
            && let NodeKind::Split { axis, children } =
                &self.workspaces[&ws_num].tree.nodes[&parent_id].kind
            && *axis == dir.axis()
            && let Some(pos) = children.iter().position(|c| c.node == leaf)
        {
            let adj = if dir.is_positive() {
                (pos + 1 < children.len()).then_some(pos + 1)
            } else {
                pos.checked_sub(1)
            };
            if let Some(adj_pos) = adj {
                let adj_node = children[adj_pos].node;
                self.workspaces
                    .get_mut(&ws_num)
                    .unwrap()
                    .tree
                    .swap_nodes(leaf, adj_node)?;
                return Ok(true);
            }
        }

        let usable = self.workspace_usable_rect(ws_num);
        let rects = self.workspaces[&ws_num].tree.node_rects(usable);
        let Some(&src_rect) = rects.get(&leaf) else {
            return Ok(false);
        };
        let local_leaves = self.workspaces[&ws_num].tree.leaves();
        let eligible: Vec<(usize, Rect)> = local_leaves
            .iter()
            .enumerate()
            .filter(|(_, (nid, _))| *nid != leaf)
            .filter_map(|(i, (nid, _))| rects.get(nid).copied().map(|r| (i, r)))
            .collect();

        let near_edge = match dir {
            Direction::Left => DropEdge::Right,
            Direction::Right => DropEdge::Left,
            Direction::Up => DropEdge::Bottom,
            Direction::Down => DropEdge::Top,
        };

        if let Some(idx) =
            pick_directional_rect(src_rect, dir, &eligible, |i| local_leaves[i].1.clone())
        {
            let target_node = local_leaves[idx].0;
            return self.place_leaf_beside(ws_num, leaf, ws_num, target_node, near_edge);
        }

        let Some(src_oid) = self.workspaces[&ws_num].assigned_output else {
            return Ok(false);
        };
        let Some(dest_oid) = self.neighbor_output_in_direction(src_oid, dir) else {
            return Ok(false);
        };
        let dest_ws = self.outputs[&dest_oid].visible_workspace;
        self.move_tiled_leaf_to_workspace(ws_num, leaf, dest_ws)?;
        self.focused_output = Some(dest_oid);
        self.focus_window_direct(&fwin);
        self.prune_empty_workspaces();
        Ok(true)
    }

    pub(crate) fn place_leaf_beside(
        &mut self,
        src_ws: u32,
        node: NodeId,
        dst_ws: u32,
        target: NodeId,
        edge: DropEdge,
    ) -> Result<bool, String> {
        if src_ws == dst_ws && node == target {
            return Ok(false);
        }
        for (ws, id) in [(src_ws, node), (dst_ws, target)] {
            let tree = &self
                .workspaces
                .get(&ws)
                .ok_or_else(|| format!("workspace {ws} not found"))?
                .tree;
            if !matches!(tree.node(id).map(|n| &n.kind), Some(NodeKind::Leaf { .. })) {
                return Err(format!("node {} is not a leaf", id.0));
            }
        }

        if src_ws == dst_ws && edge == DropEdge::Center {
            self.workspaces
                .get_mut(&src_ws)
                .unwrap()
                .tree
                .swap_nodes(node, target)?;
            return Ok(true);
        }

        let (wid, _) = self
            .workspaces
            .get_mut(&src_ws)
            .unwrap()
            .tree
            .remove_leaf(node)?;

        let (axis, after) = match edge {
            DropEdge::Left => (Axis::Horizontal, false),
            DropEdge::Right | DropEdge::Center => (Axis::Horizontal, true),
            DropEdge::Top => (Axis::Vertical, false),
            DropEdge::Bottom => (Axis::Vertical, true),
        };
        self.insert_leaf_beside_in_ws(dst_ws, target, axis, after, false, (node, wid.clone()))?;

        if src_ws != dst_ws {
            self.rehome_tiled_window(&wid, node, src_ws, dst_ws);
            self.repair_focus_after_change();
            self.prune_empty_workspaces();
        }
        Ok(true)
    }

    fn rehome_tiled_window(&mut self, wid: &str, node: NodeId, src_ws: u32, dst_ws: u32) {
        if let Some(rec) = self.windows.get_mut(wid) {
            rec.placement = Placement::Tiled {
                workspace: dst_ws,
                node,
            };
        }
        if let Some(ws) = self.workspaces.get_mut(&src_ws) {
            ws.focus_history.retain(|w| w != wid);
        }
        if let Some(ws) = self.workspaces.get_mut(&dst_ws) {
            ws.focus_history.push(wid.to_owned());
        }
    }

    pub(crate) fn move_tiled_leaf_to_workspace(
        &mut self,
        src_ws: u32,
        node: NodeId,
        dest_ws: u32,
    ) -> Result<(), String> {
        if src_ws == dest_ws {
            return Ok(());
        }
        if !self.workspaces.contains_key(&dest_ws) {
            return Err(format!("workspace {dest_ws} not found"));
        }
        let (wid, _) = self
            .workspaces
            .get_mut(&src_ws)
            .ok_or_else(|| format!("workspace {src_ws} not found"))?
            .tree
            .remove_leaf(node)?;

        let dest_leaf = self.workspaces[&dest_ws].tree.first_leaf();
        if let Some(target) = dest_leaf {
            self.insert_leaf_beside_in_ws(
                dest_ws,
                target,
                Axis::Horizontal,
                true,
                false,
                (node, wid.clone()),
            )?;
        } else {
            self.workspaces
                .get_mut(&dest_ws)
                .unwrap()
                .tree
                .insert_root_leaf(node, wid.clone());
        }

        self.rehome_tiled_window(&wid, node, src_ws, dest_ws);
        Ok(())
    }

    pub(crate) fn split_op(&mut self, op: SplitOp) -> bool {
        let Some(fwin) = &self.focused_window else {
            return false;
        };
        let Placement::Tiled { workspace, node } = self.windows[fwin].placement else {
            return false;
        };
        let Some(split_id) = self.workspaces[&workspace]
            .tree
            .node(node)
            .and_then(|n| n.parent)
        else {
            let cur = self.next_split_axis.unwrap_or(Axis::Horizontal);
            self.next_split_axis = Some(apply_split_op(op, cur));
            return true;
        };

        let NodeKind::Split { axis, .. } = &mut self
            .workspaces
            .get_mut(&workspace)
            .unwrap()
            .tree
            .nodes
            .get_mut(&split_id)
            .unwrap()
            .kind
        else {
            return false;
        };
        let new_axis = apply_split_op(op, *axis);
        if *axis == new_axis {
            return false;
        }
        *axis = new_axis;
        true
    }

    pub fn set_workspace_tree(
        &mut self,
        workspace: Option<u32>,
        root: &TreeNodeSpec,
    ) -> Result<bool, String> {
        let ws_num = workspace
            .or_else(|| self.focused_workspace_num())
            .ok_or("no active workspace")?;
        let ws = self
            .workspaces
            .get(&ws_num)
            .ok_or_else(|| format!("workspace {ws_num} not found"))?;
        let existing: BTreeMap<WindowId, NodeId> =
            ws.tree.leaves().into_iter().map(|(n, w)| (w, n)).collect();

        let mut next_id = self.next_node_id;
        let new_tree = SplitTree::from_spec(
            root,
            &existing,
            ws_num,
            |w| self.windows.contains_key(w),
            &mut || {
                let id = NodeId(next_id);
                next_id += 1;
                id
            },
        )?;
        if ws.tree.to_spec().as_ref() == new_tree.to_spec().as_ref() {
            return Ok(false);
        }
        self.next_node_id = next_id;
        self.workspaces.get_mut(&ws_num).unwrap().tree = new_tree;
        Ok(true)
    }
}

fn apply_split_op(op: SplitOp, current: Axis) -> Axis {
    match op {
        SplitOp::Horizontal => Axis::Horizontal,
        SplitOp::Vertical => Axis::Vertical,
        SplitOp::Toggle => current.toggled(),
    }
}
