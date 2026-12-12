use std::collections::BTreeSet;

use crate::command::{Axis, Direction, LayerTarget, Rect, SplitOp, TreeKind, TreeNodeSpec};
use crate::model::tree::{NodeId, WindowId};
use crate::model::workspaces::{
    clamp_rect_to_usable, pick_directional_rect, pick_directional_window,
};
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
        super::promote(&mut ws.focus_history, wid.to_owned());
        super::promote(&mut self.workspace_mru, ws_num);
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
        let eligible = |w: &str| {
            self.is_window_eligible_for_focus(w)
                && floating_filter.is_none_or(|f| self.windows[w].is_floating() == f)
        };
        ws.preferred_window(&self.layout, ws.floats.iter().rev(), eligible)
    }

    pub(crate) fn focus_workspace_mru(&mut self, ws_num: u32) {
        if let Some(wid) = self.pick_workspace_mru(ws_num, None) {
            self.focus_window_direct(&wid);
        } else {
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

    pub(crate) fn focus_layer(&mut self, layer: LayerTarget) -> Option<()> {
        let ws_num = self.focused_workspace_num()?;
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
            return None;
        }
        self.focus_window_direct(&self.pick_workspace_mru(ws_num, Some(want_float))?);
        Some(())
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
            Box::new(self.float_rects(ws, usable))
        } else {
            Box::new(
                self.layout
                    .leaf_rects(ws.tree, usable)
                    .map(|(_, w, r)| (w, r)),
            )
        };
        let full = self.active_fullscreen_on_workspace(out.visible_workspace);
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

    pub(crate) fn focus_direction(&mut self, dir: Direction) -> Option<()> {
        let fout = self.focused_output?;
        let out = &self.outputs[&fout];
        let Some(fwin) = self.focused_window.as_deref() else {
            let next = self.neighbor_output_in_direction(fout, dir)?;
            self.focused_output = Some(next);
            self.focus_workspace_mru(self.outputs[&next].visible_workspace);
            return Some(());
        };

        let floating = self.windows[fwin].is_floating();
        let mut local: Vec<_> = self.focusable_layer(out, floating).collect();
        let index = local.iter().position(|(w, _)| *w == fwin)?;
        let (_, src) = local.swap_remove(index);
        // Step past the focused ID at this position before moving spatially.
        let coincident = if floating {
            let same = local
                .iter()
                .filter_map(|&(w, r)| (r.center() == src.center()).then_some(w));
            if dir.is_positive() {
                same.filter(|&w| w > fwin).min()
            } else {
                same.filter(|&w| w < fwin).max()
            }
        } else {
            None
        };
        let pick = |origin| pick_directional_window(origin, dir, &local, floating);
        let target = coincident
            .or_else(|| pick(src))
            .or_else(|| {
                let next = self.neighbor_output_in_direction(fout, dir)?;
                let remote: Vec<_> = self
                    .focusable_layer(&self.outputs[&next], floating)
                    .collect();
                pick_directional_window(src, dir, &remote, floating)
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
            .map(str::to_owned)?;
        self.focus_window_direct(&target);
        Some(())
    }

    pub(crate) fn move_direction(&mut self, dir: Direction) -> Result<bool, String> {
        let Some(fwin) = self.focused_window.clone() else {
            return Ok(false);
        };
        let (rec, ws_num) = self.placed_window(&fwin)?;
        let usable = self.workspace_usable_rect(ws_num);
        let Placement::Tiled(_, leaf) = rec.placement else {
            let cur = rec.float_rect_on(usable, false);
            let axis = dir.axis();
            let mut moved = axis.orient(cur);
            moved.x += if dir.is_positive() {
                FLOAT_MOVE_STEP
            } else {
                -FLOAT_MOVE_STEP
            };
            let clamped = clamp_rect_to_usable(axis.orient(moved), usable);
            if cur != clamped {
                let rec = self.windows.get_mut(&fwin).unwrap();
                rec.float_rect = Some(clamped);
                rec.placement_overridden = true;
            }
            return Ok(cur != clamped);
        };

        let ws = &self.workspaces[&ws_num];
        if self.layout.move_sibling(leaf, dir).is_some() {
            self.windows.get_mut(&fwin).unwrap().placement_overridden = true;
            return Ok(true);
        }
        let cells: Vec<_> = self.layout.leaf_rects(ws.tree, usable).collect();
        let Some(&(_, _, src_rect)) = cells.iter().find(|(n, _, _)| *n == leaf) else {
            return Ok(false);
        };
        let eligible = cells.into_iter().map(|(n, w, r)| ((w, n), r));
        if let Some((_, node)) = pick_directional_rect(src_rect, dir, eligible) {
            let drop = TileDrop {
                node,
                side: Some((dir.axis(), !dir.is_positive())),
            };
            return Ok(self.move_tile(&fwin, ws_num, Some(drop)).is_some());
        }

        let Some(dest_oid) = ws
            .assigned_output
            .and_then(|o| self.neighbor_output_in_direction(o, dir))
        else {
            return Ok(false);
        };
        let dest_ws = self.outputs[&dest_oid].visible_workspace;
        self.move_tile(&fwin, dest_ws, None)
            .expect("neighbor has an assigned workspace");
        self.focus_window_direct(&fwin);
        self.prune_empty_workspaces();
        Ok(true)
    }

    pub(crate) fn move_tile(&mut self, wid: &str, dst: u32, drop: Option<TileDrop>) -> Option<()> {
        let Placement::Tiled(src, node) = self.windows.get(wid)?.placement else {
            return None;
        };
        let dest = self.workspaces.get(&dst)?;
        let (axis, after) = drop
            .and_then(|d| d.side)
            .unwrap_or((Axis::Horizontal, true));
        let anchor = match drop {
            Some(target) => {
                let target_window = self.layout.node(target.node)?.window()?;
                if target.node == node
                    || self.windows[target_window].tiled_node_on(dst) != Some(target.node)
                {
                    return None;
                }
                if src == dst && target.side.is_none() {
                    self.layout.swap_leaves(node, target.node)?;
                    self.windows.get_mut(wid).unwrap().placement_overridden = true;
                    return Some(());
                }
                Some(target.node)
            }
            None if src == dst => return None,
            None => self.layout.first_leaf(dest.tree),
        };
        let source = self.workspaces.get_mut(&src).expect("placed workspace");
        self.layout.detach(&mut source.tree, node);
        let rec = self.windows.get_mut(wid).unwrap();
        rec.placement_overridden = true;
        if src != dst {
            source.focus_history.retain(|w| w != wid);
            rec.placement = Placement::Tiled(dst, node);
        }
        let dest = self.workspaces.get_mut(&dst).unwrap();
        if src != dst {
            dest.focus_history.push(wid.to_owned());
        }
        self.layout.insert(
            &mut dest.tree,
            node,
            anchor.map(|n| (n, axis)),
            after,
            false,
        );
        Some(())
    }

    pub(crate) fn split_op(&mut self, op: SplitOp) -> Option<()> {
        let Placement::Tiled(_, node) = self.windows[self.focused_window.as_ref()?].placement
        else {
            return None;
        };
        if let Some(axis) = self.layout.parent_axis_mut(node) {
            let new_axis = apply_split_op(op, *axis);
            return (new_axis != std::mem::replace(axis, new_axis)).then_some(());
        }
        self.next_split_axis = Some(apply_split_op(
            op,
            self.next_split_axis.unwrap_or(Axis::Horizontal),
        ));
        Some(())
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
            .get_mut(&ws_num)
            .ok_or_else(|| format!("workspace {ws_num} not found"))?;
        let mut remaining: BTreeSet<_> = self.layout.leaves(ws.tree).map(|(_, w)| w).collect();
        let mut spec = root.clone();
        let mut pending = vec![(&mut spec, true)];
        while let Some((TreeNodeSpec::Weighted { kind, weight }, is_root)) = pending.pop() {
            let value = weight.unwrap_or(1.0);
            require! { value.is_finite() && value > 0.0 => "invalid weight {value}: must be finite and > 0"; }
            *weight = (!is_root).then_some(value);
            match kind {
                TreeKind::Leaf { window } => {
                    if !remaining.remove(window.as_str()) {
                        return Err(match self.windows.get(window) {
                            None => format!("unknown window '{window}'"),
                            Some(w) if w.tiled_node_on(ws_num).is_some() => {
                                format!("duplicate window '{window}' in tree")
                            }
                            Some(_) => {
                                format!("window '{window}' is not tiled on workspace {ws_num}")
                            }
                        });
                    }
                }
                TreeKind::Split { children, .. } => {
                    require! { children.len() >= 2 => "split must have at least 2 children (got {})", children.len(); }
                    pending.extend(children.iter_mut().rev().map(|c| (c, false)));
                }
            };
        }
        if let Some(w) = remaining.first() {
            return Err(format!(
                "tiled window '{w}' on workspace {ws_num} is missing from tree"
            ));
        }
        if self.layout.to_spec(ws.tree).as_ref() == Some(&spec) {
            return Ok(false);
        }
        let previous = ws.tree;
        ws.tree = self
            .layout
            .build(spec, &mut |_, w| self.windows[&w].tiled_node_on(ws_num));
        for (_, window) in self.layout.leaves(ws.tree) {
            self.windows.get_mut(window).unwrap().placement_overridden = true;
        }
        // Appending a surviving leaf automatically detaches it from the old split.
        if let Some(old) = previous
            && self.layout.0[old].get().window().is_none()
        {
            old.remove_subtree(&mut self.layout.0);
        }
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
