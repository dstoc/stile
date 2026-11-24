use crate::command::{Axis, Direction, DropEdge, LayerTarget, Rect, SplitOp};
use crate::model::tree::{NodeId, NodeKind, WindowId};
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
        self.selected_node = match rec.placement {
            Placement::Tiled { node, .. } => Some(node),
            _ => None,
        };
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

    pub(crate) fn focus_workspace_mru(&mut self, ws_num: u32) {
        let candidate = self.workspaces.get(&ws_num).and_then(|ws| {
            ws.focus_history
                .iter()
                .rev()
                .find(|w| self.is_window_eligible_for_focus(w))
                .cloned()
                .or_else(|| {
                    ws.floats
                        .iter()
                        .rev()
                        .find(|w| self.is_window_eligible_for_focus(w))
                        .cloned()
                })
                .or_else(|| {
                    ws.tree
                        .leaves()
                        .into_iter()
                        .map(|(_, w)| w)
                        .find(|w| self.is_window_eligible_for_focus(w))
                })
        });
        if let Some(wid) = candidate {
            self.focus_window_direct(&wid);
        } else {
            self.focused_window = None;
            self.selected_node = None;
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
            self.selected_node = None;
        }
    }

    pub(crate) fn focus_parent(&mut self) -> bool {
        let (Some(snode), Some(fwin)) = (self.selected_node, &self.focused_window) else {
            return false;
        };
        let Placement::Tiled { workspace, .. } = self.windows[fwin].placement else {
            return false;
        };
        let Some(parent) = self.workspaces[&workspace]
            .tree
            .node(snode)
            .and_then(|n| n.parent)
        else {
            return false;
        };
        self.selected_node = Some(parent);
        true
    }

    pub(crate) fn focus_child(&mut self) -> bool {
        let (Some(snode), Some(fwin)) = (self.selected_node, self.focused_window.clone()) else {
            return false;
        };
        let Placement::Tiled { workspace, node } = self.windows[&fwin].placement else {
            return false;
        };
        if snode == node {
            return false;
        }
        let tree = &self.workspaces[&workspace].tree;
        let NodeKind::Split { children, .. } = &tree.nodes[&snode].kind else {
            return false;
        };
        if let Some(step) = children.iter().find(|c| tree.is_ancestor(c.node, node)) {
            self.selected_node = Some(step.node);
            return true;
        }
        false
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
        let ws = &self.workspaces[&ws_num];
        let target = ws
            .focus_history
            .iter()
            .rev()
            .find(|w| {
                self.windows[*w].is_floating() == want_float && self.is_window_eligible_for_focus(w)
            })
            .cloned()
            .or_else(|| {
                if want_float {
                    ws.floats
                        .iter()
                        .rev()
                        .find(|w| self.is_window_eligible_for_focus(w))
                        .cloned()
                } else {
                    ws.tree
                        .leaves()
                        .into_iter()
                        .map(|(_, w)| w)
                        .find(|w| self.is_window_eligible_for_focus(w))
                }
            });
        let Some(wid) = target else {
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

        let sel = self.selected_node.unwrap_or_else(|| {
            let Placement::Tiled { node, .. } = self.windows[&fwin].placement else {
                unreachable!()
            };
            node
        });

        if let Some(parent_id) = self.workspaces[&ws_num]
            .tree
            .node(sel)
            .and_then(|n| n.parent)
            && let NodeKind::Split { axis, children } =
                &self.workspaces[&ws_num].tree.nodes[&parent_id].kind
            && *axis == dir.axis()
            && let Some(pos) = children.iter().position(|c| c.node == sel)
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
                    .swap_nodes(sel, adj_node)?;
                return Ok(true);
            }
        }

        let usable = self.workspace_usable_rect(ws_num);
        let rects = self.workspaces[&ws_num].tree.node_rects(usable);
        let Some(&src_rect) = rects.get(&sel) else {
            return Ok(false);
        };
        let tree = &self.workspaces[&ws_num].tree;
        let local_leaves = tree.leaves();
        let eligible: Vec<(usize, Rect)> = local_leaves
            .iter()
            .enumerate()
            .filter(|(_, (nid, _))| !tree.is_ancestor(sel, *nid) && !tree.is_ancestor(*nid, sel))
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
            return self.place_node_beside(sel, target_node, near_edge);
        }

        let Some(src_oid) = self.workspaces[&ws_num].assigned_output else {
            return Ok(false);
        };
        let Some(dest_oid) = self.neighbor_output_in_direction(src_oid, dir) else {
            return Ok(false);
        };
        let dest_ws = self.outputs[&dest_oid].visible_workspace;
        self.move_tiled_subtree_to_workspace(ws_num, sel, dest_ws)?;
        self.focused_output = Some(dest_oid);
        self.focus_window_direct(&fwin);
        self.selected_node = Some(sel);
        self.prune_empty_workspaces();
        Ok(true)
    }

    pub fn place_node_beside(
        &mut self,
        node: NodeId,
        target: NodeId,
        edge: DropEdge,
    ) -> Result<bool, String> {
        if node == target {
            return Ok(false);
        }
        let src_ws = self
            .find_workspace_for_node(node)
            .ok_or_else(|| format!("node {} not found", node.0))?;
        let dst_ws = self
            .find_workspace_for_node(target)
            .ok_or_else(|| format!("target node {} not found", target.0))?;

        if src_ws == dst_ws {
            let tree = &self.workspaces[&src_ws].tree;
            if tree.is_ancestor(node, target) || tree.is_ancestor(target, node) {
                return Err("cannot place a subtree beside its own ancestor or descendant".into());
            }
            if edge == DropEdge::Center {
                self.workspaces
                    .get_mut(&src_ws)
                    .unwrap()
                    .tree
                    .swap_nodes(node, target)?;
                return Ok(true);
            }
        }

        let (sub, _) = self
            .workspaces
            .get_mut(&src_ws)
            .unwrap()
            .tree
            .detach_subtree(node)?;
        let moved_wins: Vec<WindowId> = sub.leaves().into_iter().map(|(_, w)| w).collect();

        let (axis, after) = match edge {
            DropEdge::Left => (Axis::Horizontal, false),
            DropEdge::Right | DropEdge::Center => (Axis::Horizontal, true),
            DropEdge::Top => (Axis::Vertical, false),
            DropEdge::Bottom => (Axis::Vertical, true),
        };
        let mut next_id = self.next_node_id;
        let mut alloc = || {
            let id = NodeId(next_id);
            next_id += 1;
            id
        };
        self.workspaces
            .get_mut(&dst_ws)
            .unwrap()
            .tree
            .attach_subtree_beside(target, axis, after, false, sub, &mut alloc)?;
        self.next_node_id = next_id;

        if src_ws != dst_ws {
            for wid in moved_wins {
                if let Some(rec) = self.windows.get_mut(&wid)
                    && let Placement::Tiled { node: nid, .. } = rec.placement
                {
                    rec.placement = Placement::Tiled {
                        workspace: dst_ws,
                        node: nid,
                    };
                }
                if let Some(ws) = self.workspaces.get_mut(&src_ws) {
                    ws.focus_history.retain(|w| w != &wid);
                }
                if let Some(ws) = self.workspaces.get_mut(&dst_ws) {
                    ws.focus_history.push(wid);
                }
            }
            self.repair_focus_after_change();
            self.prune_empty_workspaces();
        }
        Ok(true)
    }

    pub(crate) fn move_tiled_subtree_to_workspace(
        &mut self,
        src_ws: u32,
        node: NodeId,
        dest_ws: u32,
    ) -> Result<(), String> {
        if src_ws == dest_ws {
            return Ok(());
        }
        let (sub, _) = self
            .workspaces
            .get_mut(&src_ws)
            .unwrap()
            .tree
            .detach_subtree(node)?;
        let moved_wins: Vec<WindowId> = sub.leaves().into_iter().map(|(_, w)| w).collect();

        let dest_leaf = self.workspaces[&dest_ws].tree.first_leaf();
        if let Some(target) = dest_leaf {
            let mut next_id = self.next_node_id;
            let mut alloc = || {
                let id = NodeId(next_id);
                next_id += 1;
                id
            };
            self.workspaces
                .get_mut(&dest_ws)
                .unwrap()
                .tree
                .attach_subtree_beside(target, Axis::Horizontal, true, false, sub, &mut alloc)?;
            self.next_node_id = next_id;
        } else {
            self.workspaces.get_mut(&dest_ws).unwrap().tree = sub;
        }

        for wid in moved_wins {
            if let Some(rec) = self.windows.get_mut(&wid)
                && let Placement::Tiled { node: nid, .. } = rec.placement
            {
                rec.placement = Placement::Tiled {
                    workspace: dest_ws,
                    node: nid,
                };
            }
            if let Some(ws) = self.workspaces.get_mut(&src_ws) {
                ws.focus_history.retain(|w| w != &wid);
            }
            if let Some(ws) = self.workspaces.get_mut(&dest_ws) {
                ws.focus_history.push(wid);
            }
        }
        Ok(())
    }

    pub(crate) fn split_op(&mut self, op: SplitOp) -> bool {
        let Some(fwin) = &self.focused_window else {
            return false;
        };
        let Placement::Tiled { workspace, node } = self.windows[fwin].placement else {
            return false;
        };
        let target_split = self
            .selected_node
            .and_then(|s| {
                matches!(
                    self.workspaces[&workspace].tree.node(s).map(|n| &n.kind),
                    Some(NodeKind::Split { .. })
                )
                .then_some(s)
            })
            .or_else(|| {
                self.workspaces[&workspace]
                    .tree
                    .node(node)
                    .and_then(|n| n.parent)
            });

        let Some(split_id) = target_split else {
            let next = match op {
                SplitOp::Horizontal => Axis::Horizontal,
                SplitOp::Vertical => Axis::Vertical,
                SplitOp::Toggle => self.next_split_axis.unwrap_or(Axis::Horizontal).toggled(),
            };
            self.next_split_axis = Some(next);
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
        let new_axis = match op {
            SplitOp::Horizontal => Axis::Horizontal,
            SplitOp::Vertical => Axis::Vertical,
            SplitOp::Toggle => axis.toggled(),
        };
        if *axis == new_axis {
            return false;
        }
        *axis = new_axis;
        true
    }

    pub fn resize_split_node(
        &mut self,
        node: NodeId,
        after: NodeId,
        delta: i32,
    ) -> Result<bool, String> {
        let ws_num = self
            .find_workspace_for_node(node)
            .ok_or_else(|| format!("node {} not found", node.0))?;
        let usable = self.workspace_usable_rect(ws_num);
        let rects = self.workspaces[&ws_num].tree.node_rects(usable);
        let parent_rect = rects
            .get(&node)
            .copied()
            .ok_or_else(|| format!("node {} has no layout rect", node.0))?;
        self.workspaces
            .get_mut(&ws_num)
            .unwrap()
            .tree
            .adjust_divider(node, after, delta, parent_rect)
    }

    fn find_workspace_for_node(&self, nid: NodeId) -> Option<u32> {
        self.workspaces
            .iter()
            .find(|(_, ws)| ws.tree.nodes.contains_key(&nid))
            .map(|(&n, _)| n)
    }
}
