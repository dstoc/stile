use std::collections::BTreeMap;

use crate::command::{Axis, Direction, LayerTarget, Rect, SplitOp, TreeNodeSpec};
use crate::model::tree::{NodeId, SplitTree, WindowId};
use crate::model::workspaces::{centered_float_rect, clamp_rect_to_usable, pick_directional_rect};
use crate::model::{DesktopState, OutputState, Placement};

/// A center drop swaps leaves on one workspace; an edge inserts before or after the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TileDrop {
    pub node: NodeId,
    pub side: Option<(Axis, bool)>,
}

const FLOAT_MOVE_STEP: i32 = 40;

impl DesktopState {
    pub fn focus_window_direct(&mut self, wid: &str) {
        let Some(ws_num) = self.windows.get(wid).and_then(|w| w.workspace()) else {
            return;
        };
        let ws = self.workspaces.get_mut(&ws_num).expect("placed workspace");
        if let Some(oid) = ws.assigned_output {
            self.focused_output = Some(oid);
            self.outputs.get_mut(&oid).unwrap().visible_workspace = ws_num;
        }
        self.focused_window = Some(wid.to_owned());
        ws.focus_history.retain(|w| w != wid);
        ws.focus_history.push(wid.to_owned());
        self.touch_workspace_mru(ws_num);
    }

    pub(crate) fn focus_window_by_id(&mut self, wid: &str) -> Result<bool, String> {
        let (_, ws_num) = self.placed_window(wid)?;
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
        ws.preferred_window(ws.floats.iter().rev(), eligible)
    }

    fn focus_candidate(&mut self, candidate: Option<WindowId>) -> bool {
        candidate.is_some_and(|wid| {
            self.focus_window_direct(&wid);
            true
        })
    }

    pub(crate) fn focus_workspace_mru(&mut self, ws_num: u32) {
        if !self.focus_candidate(self.pick_workspace_mru(ws_num, None)) {
            self.focused_window = None;
        }
    }

    pub(crate) fn repair_focus_after_change(&mut self) {
        if self
            .focused_window
            .as_deref()
            .is_some_and(|w| self.is_window_eligible_for_focus(w))
        {
            return;
        }
        self.focused_window = None;
        if let Some(ws) = self.focused_workspace_num() {
            self.focus_workspace_mru(ws);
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
        self.focus_candidate(self.pick_workspace_mru(ws_num, Some(want_float)))
    }

    /// Tiled and floating candidates use their ordinary geometry even in a fullscreen group.
    fn focusable_layer<'a>(
        &'a self,
        out: &OutputState,
        floating: bool,
    ) -> impl Iterator<Item = (&'a str, Rect)> {
        let ws = &self.workspaces[&out.visible_workspace];
        let usable = out.usable_rect;
        let rects: Box<dyn Iterator<Item = (&str, Rect)>> = if floating {
            Box::new(ws.floats.iter().map(move |w| {
                (
                    w.as_str(),
                    self.windows[w]
                        .float_rect
                        .unwrap_or_else(|| centered_float_rect(usable)),
                )
            }))
        } else {
            Box::new(ws.tree.leaf_rects(usable).map(|(_, w, r)| (w, r)))
        };
        let full = self.active_fullscreen_on_workspace(ws.number);
        rects.filter(move |(w, r)| {
            (floating || !r.is_empty())
                && full
                    .as_deref()
                    .is_none_or(|root| root == *w || self.is_descendant_of(w, root))
        })
    }

    pub fn is_window_eligible_for_focus(&self, wid: &str) -> bool {
        let Some(rec) = self.windows.get(wid) else {
            return false;
        };
        self.outputs
            .values()
            .find(|o| Some(o.visible_workspace) == rec.workspace())
            .is_some_and(|out| {
                self.focusable_layer(out, rec.is_floating())
                    .any(|(w, _)| w == wid)
            })
    }

    pub(crate) fn focus_direction(&mut self, dir: Direction) -> bool {
        let Some(fout) = self.focused_output else {
            return false;
        };
        let out = &self.outputs[&fout];
        let Some(fwin) = self.focused_window.as_deref() else {
            let Some(next) = self.neighbor_output_in_direction(fout, dir) else {
                return false;
            };
            self.focused_output = Some(next);
            self.focus_workspace_mru(self.outputs[&next].visible_workspace);
            return true;
        };

        let floating = self.windows[fwin].is_floating();
        let mut local: Vec<_> = self.focusable_layer(out, floating).collect();
        let Some(index) = local.iter().position(|(w, _)| *w == fwin) else {
            return false;
        };
        let (_, src) = local.swap_remove(index);
        let pick = |origin| pick_directional_rect(origin, dir, local.iter().copied(), |w| *w);
        let target = pick(src)
            .or_else(|| {
                let next = self.neighbor_output_in_direction(fout, dir)?;
                pick_directional_rect(
                    src,
                    dir,
                    self.focusable_layer(&self.outputs[&next], floating),
                    |w| *w,
                )
            })
            .or_else(|| {
                let axis = dir.axis();
                let bounds = axis.orient(out.usable_rect);
                let mut wrapped = axis.orient(src);
                wrapped.x = if dir.is_positive() {
                    bounds.x - wrapped.width - 1
                } else {
                    bounds.right() + 1
                };
                pick(axis.orient(wrapped))
            })
            .map(str::to_owned);
        self.focus_candidate(target)
    }

    pub(crate) fn move_direction(&mut self, dir: Direction) -> Result<bool, String> {
        let Some(fwin) = self.focused_window.clone() else {
            return Ok(false);
        };
        let (rec, ws_num) = self.placed_window(&fwin)?;
        let usable = self.workspace_usable_rect(ws_num);
        let Placement::Tiled(_, leaf) = rec.placement else {
            let cur = rec
                .float_rect
                .unwrap_or_else(|| centered_float_rect(usable));
            let axis = dir.axis();
            let mut moved = axis.orient(cur);
            moved.x += if dir.is_positive() {
                FLOAT_MOVE_STEP
            } else {
                -FLOAT_MOVE_STEP
            };
            let clamped = clamp_rect_to_usable(axis.orient(moved), usable);
            if cur != clamped {
                self.windows.get_mut(&fwin).unwrap().float_rect = Some(clamped);
            }
            return Ok(cur != clamped);
        };

        let ws = self.workspaces.get_mut(&ws_num).unwrap();
        if ws.tree.move_sibling(leaf, dir) {
            return Ok(true);
        }
        let cells: Vec<_> = ws.tree.leaf_rects(usable).collect();
        let Some(&(_, _, src_rect)) = cells.iter().find(|(n, _, _)| *n == leaf) else {
            return Ok(false);
        };
        let eligible = cells.into_iter().map(|(n, w, r)| ((n, w), r));

        if let Some((target_node, _)) =
            pick_directional_rect(src_rect, dir, eligible, |(_, wid)| *wid)
        {
            return self.move_tile(
                ws_num,
                leaf,
                ws_num,
                Some(TileDrop {
                    node: target_node,
                    side: Some((dir.axis(), !dir.is_positive())),
                }),
            );
        }

        let Some(dest_oid) = ws
            .assigned_output
            .and_then(|o| self.neighbor_output_in_direction(o, dir))
        else {
            return Ok(false);
        };
        let dest_ws = self.outputs[&dest_oid].visible_workspace;
        self.move_tile(ws_num, leaf, dest_ws, None)?;
        self.focused_output = Some(dest_oid);
        self.focus_window_direct(&fwin);
        self.prune_empty_workspaces();
        Ok(true)
    }

    pub(crate) fn move_tile(
        &mut self,
        src: u32,
        node: NodeId,
        dst: u32,
        drop: Option<TileDrop>,
    ) -> Result<bool, String> {
        if src == dst && drop.is_none_or(|target| node == target.node) {
            return Ok(false);
        }
        let ws = self
            .workspaces
            .get_mut(&dst)
            .ok_or_else(|| format!("workspace {dst} not found"))?;
        let (axis, after) = drop
            .and_then(|d| d.side)
            .unwrap_or((Axis::Horizontal, true));
        let anchor = if let Some(target) = drop {
            if ws.tree.node(target.node).and_then(|n| n.window()).is_none() {
                return Err(format!("node {} is not a leaf", target.node.0));
            }
            if src == dst && target.side.is_none() {
                return Ok(ws.tree.swap_leaves(node, target.node).is_some());
            }
            Some(target.node)
        } else {
            ws.tree.first_leaf()
        };
        let source = self
            .workspaces
            .get_mut(&src)
            .ok_or_else(|| format!("workspace {src} not found"))?;
        let (wid, _) = source.tree.remove_leaf(node)?;
        if src != dst {
            source.focus_history.retain(|w| w != &wid);
        }
        self.insert_tile(
            dst,
            (node, wid.clone()),
            anchor.map(|n| (n, axis)),
            after,
            false,
        )?;
        if src != dst {
            self.windows.get_mut(&wid).unwrap().placement = Placement::Tiled(dst, node);
            self.workspaces
                .get_mut(&dst)
                .unwrap()
                .focus_history
                .push(wid);
        }
        Ok(true)
    }

    pub(crate) fn split_op(&mut self, op: SplitOp) -> bool {
        let Some(fwin) = &self.focused_window else {
            return false;
        };
        let Placement::Tiled(workspace, node) = self.windows[fwin].placement else {
            return false;
        };
        let tree = &mut self.workspaces.get_mut(&workspace).unwrap().tree;
        let Some(axis) = tree.parent_axis_mut(node) else {
            let cur = self.next_split_axis.unwrap_or(Axis::Horizontal);
            self.next_split_axis = Some(apply_split_op(op, cur));
            return true;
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
            &mut || super::next_node(&mut next_id),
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
