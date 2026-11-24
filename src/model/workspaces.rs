use crate::command::{Direction, Rect, WorkspaceTarget};
use crate::model::{DesktopState, OutputId, OutputState, Placement, WorkspaceState};

impl DesktopState {
    pub fn add_output(&mut self, id: OutputId, name: String, full_rect: Rect, usable_rect: Rect) {
        let was_empty = self.outputs.is_empty();
        let focused_ws = self.focused_workspace_num();

        let mut returned_inactive = Vec::new();
        for (&ws_num, ws) in &self.workspaces {
            if ws.evacuated_from.as_deref() == Some(name.as_str()) {
                let is_focused_ws = focused_ws == Some(ws_num);
                let is_visible_elsewhere =
                    self.outputs.values().any(|o| o.visible_workspace == ws_num);
                if !is_focused_ws && (!is_visible_elsewhere || was_empty) {
                    returned_inactive.push(ws_num);
                }
            }
        }

        // Reattach all parked unassigned workspaces if transitioning from 0 -> 1 outputs.
        let mut parked_visible = None;
        if was_empty {
            for (&ws_num, ws) in &mut self.workspaces {
                ws.assigned_output = Some(id);
                if ws.was_visible_when_parked && parked_visible.is_none() {
                    parked_visible = Some(ws_num);
                }
                ws.was_visible_when_parked = false;
            }
        }

        for &ws_num in &returned_inactive {
            if let Some(ws) = self.workspaces.get_mut(&ws_num) {
                ws.assigned_output = Some(id);
                ws.evacuated_from = None;
            }
        }

        let chosen_ws = returned_inactive
            .iter()
            .copied()
            .max_by_key(|ws_num| self.mru_rank(*ws_num))
            .or(parked_visible)
            .or_else(|| {
                self.workspaces
                    .iter()
                    .find(|(_, ws)| ws.assigned_output == Some(id))
                    .map(|(&n, _)| n)
            })
            .unwrap_or_else(|| {
                let n = self.lowest_unused_workspace_number();
                self.workspaces.insert(n, WorkspaceState::new(n, Some(id)));
                n
            });

        self.outputs.insert(
            id,
            OutputState {
                id,
                name,
                full_rect,
                usable_rect,
                visible_workspace: chosen_ws,
            },
        );
        self.touch_workspace_mru(chosen_ws);
        if self.focused_output.is_none() {
            self.focused_output = Some(id);
        }
        self.repair_focus_after_change();
        self.prune_empty_workspaces();
    }

    pub fn update_output_geometry(&mut self, id: OutputId, full_rect: Rect, usable_rect: Rect) {
        if let Some(out) = self.outputs.get_mut(&id) {
            out.full_rect = full_rect;
            out.usable_rect = usable_rect;
        }
    }

    pub fn remove_output(&mut self, id: OutputId) {
        let Some(removed) = self.outputs.remove(&id) else {
            return;
        };

        if self.pending_warp.as_ref().is_some_and(
            |w| matches!(w.goal, crate::model::WarpGoal::OutputCenter(oid) if oid == id),
        ) {
            self.pending_warp = None;
        }

        let fallback_id = if self.focused_output == Some(id) {
            self.first_output_by_name()
        } else {
            self.focused_output.or_else(|| self.first_output_by_name())
        };

        if let Some(fb) = fallback_id {
            for ws in self.workspaces.values_mut() {
                if ws.assigned_output == Some(id) {
                    ws.evacuated_from = Some(removed.name.clone());
                    ws.assigned_output = Some(fb);
                }
            }
            if self.focused_output == Some(id) {
                self.focused_output = Some(fb);
                // Keep global focus on the same window if the removed output held focus.
                let removed_had_focused = self
                    .focused_window
                    .as_ref()
                    .and_then(|wid| self.windows.get(wid))
                    .and_then(|r| r.workspace())
                    == Some(removed.visible_workspace);
                if removed_had_focused && let Some(fb_out) = self.outputs.get_mut(&fb) {
                    fb_out.visible_workspace = removed.visible_workspace;
                }
            }
        } else {
            // Last output removed: park all workspaces.
            self.focused_output = None;
            for (&ws_num, ws) in &mut self.workspaces {
                if ws.assigned_output == Some(id) {
                    ws.evacuated_from = Some(removed.name.clone());
                    ws.assigned_output = None;
                }
                if ws_num == removed.visible_workspace {
                    ws.was_visible_when_parked = true;
                }
            }
            self.focused_window = None;
            self.selected_node = None;
        }

        self.repair_focus_after_change();
        self.prune_empty_workspaces();
    }

    pub(crate) fn first_output_by_name(&self) -> Option<OutputId> {
        self.outputs
            .values()
            .min_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)))
            .map(|o| o.id)
    }

    pub(crate) fn lowest_unused_workspace_number(&self) -> u32 {
        let mut n = 1u32;
        while self.workspaces.contains_key(&n) {
            n += 1;
        }
        n
    }

    pub(crate) fn touch_workspace_mru(&mut self, ws_num: u32) {
        self.workspace_mru.retain(|&n| n != ws_num);
        self.workspace_mru.push(ws_num);
    }

    fn mru_rank(&self, ws_num: u32) -> usize {
        self.workspace_mru
            .iter()
            .position(|&n| n == ws_num)
            .unwrap_or(0)
    }

    pub(crate) fn output_workspaces_sorted(&self, oid: OutputId) -> Vec<u32> {
        self.workspaces
            .iter()
            .filter(|(_, ws)| ws.assigned_output == Some(oid))
            .map(|(&n, _)| n)
            .collect()
    }

    pub(crate) fn replacement_workspace_for_output(&mut self, oid: OutputId, leaving: u32) -> u32 {
        let candidates: Vec<u32> = self
            .workspaces
            .iter()
            .filter(|&(&n, ws)| n != leaving && ws.assigned_output == Some(oid))
            .map(|(&n, _)| n)
            .collect();

        if let Some(best) = candidates.into_iter().max_by_key(|&n| self.mru_rank(n)) {
            return best;
        }
        let n = self.lowest_unused_workspace_number();
        self.workspaces.insert(n, WorkspaceState::new(n, Some(oid)));
        n
    }

    pub fn resolve_workspace_target(
        &self,
        oid: OutputId,
        current_ws: u32,
        target: WorkspaceTarget,
    ) -> Option<u32> {
        match target {
            WorkspaceTarget::Number(n) => (n >= 1).then_some(n),
            WorkspaceTarget::NextOnOutput | WorkspaceTarget::PrevOnOutput => {
                let list = self.output_workspaces_sorted(oid);
                if list.len() <= 1 {
                    return None;
                }
                let pos = list.iter().position(|&n| n == current_ws)?;
                let next_idx = if target == WorkspaceTarget::NextOnOutput {
                    (pos + 1) % list.len()
                } else {
                    (pos + list.len() - 1) % list.len()
                };
                Some(list[next_idx])
            }
        }
    }

    pub fn switch_workspace(&mut self, target: WorkspaceTarget) -> Result<bool, String> {
        let Some(fout) = self.focused_output else {
            return Err("no active output".into());
        };
        let cur_ws = self.outputs[&fout].visible_workspace;
        let Some(dest_num) = self.resolve_workspace_target(fout, cur_ws, target) else {
            return Ok(false);
        };

        if dest_num == cur_ws {
            if let Some(ws) = self.workspaces.get_mut(&dest_num) {
                ws.evacuated_from = None;
            }
            return Ok(false);
        }

        let dest_oid = if let Some(ws) = self.workspaces.get_mut(&dest_num) {
            ws.evacuated_from = None;
            ws.assigned_output.unwrap_or(fout)
        } else {
            self.workspaces
                .insert(dest_num, WorkspaceState::new(dest_num, Some(fout)));
            fout
        };

        if let Some(out) = self.outputs.get_mut(&dest_oid) {
            out.visible_workspace = dest_num;
        }
        self.focused_output = Some(dest_oid);
        self.touch_workspace_mru(dest_num);
        self.focus_workspace_mru(dest_num);
        self.prune_empty_workspaces();
        Ok(true)
    }

    pub fn move_selected_to_workspace(
        &mut self,
        target: WorkspaceTarget,
        follow: bool,
    ) -> Result<bool, String> {
        let Some(fout) = self.focused_output else {
            return Err("no active output".into());
        };
        let Some(fwin) = self.focused_window.clone() else {
            return Ok(false);
        };
        let src_ws = self.windows[&fwin].workspace().ok_or("window stashed")?;
        let src_oid = self.workspaces[&src_ws].assigned_output.unwrap_or(fout);
        let Some(dest_num) = self.resolve_workspace_target(src_oid, src_ws, target) else {
            return Ok(false);
        };
        if dest_num == src_ws {
            return Ok(false);
        }

        let dest_oid = if let Some(ws) = self.workspaces.get_mut(&dest_num) {
            ws.evacuated_from = None;
            ws.assigned_output.unwrap_or(src_oid)
        } else {
            self.workspaces
                .insert(dest_num, WorkspaceState::new(dest_num, Some(src_oid)));
            src_oid
        };

        match self.windows[&fwin].placement {
            Placement::Tiled { .. } => {
                let sel = self.selected_node.unwrap_or_else(|| {
                    let Placement::Tiled { node, .. } = self.windows[&fwin].placement else {
                        unreachable!()
                    };
                    node
                });
                self.move_tiled_subtree_to_workspace(src_ws, sel, dest_num)?;
            }
            Placement::Floating { .. } => {
                self.move_floating_family_to_workspace(&fwin, src_ws, dest_num, dest_oid)?;
            }
            Placement::Stashed => return Ok(false),
        }

        if follow {
            if let Some(out) = self.outputs.get_mut(&dest_oid) {
                out.visible_workspace = dest_num;
            }
            self.focused_output = Some(dest_oid);
            self.touch_workspace_mru(dest_num);
            self.focus_window_direct(&fwin);
        } else {
            self.repair_focus_after_change();
        }
        self.prune_empty_workspaces();
        Ok(true)
    }

    pub fn move_workspace_to_output(
        &mut self,
        output_name: Option<&str>,
        direction: Option<Direction>,
    ) -> Result<bool, String> {
        let Some(src_oid) = self.focused_output else {
            return Err("no active output".into());
        };
        let dest_oid = match (output_name, direction) {
            (Some(name), None) => self
                .outputs
                .values()
                .find(|o| o.name == name)
                .map(|o| o.id)
                .ok_or_else(|| format!("output '{name}' not found"))?,
            (None, Some(dir)) => match self.neighbor_output_in_direction(src_oid, dir) {
                Some(oid) => oid,
                None => return Ok(false),
            },
            _ => {
                return Err(
                    "workspace_move_to_output requires exactly one of output or direction".into(),
                );
            }
        };

        if dest_oid == src_oid {
            return Ok(false);
        }

        let moved_ws = self.outputs[&src_oid].visible_workspace;
        let replacement = self.replacement_workspace_for_output(src_oid, moved_ws);

        if let Some(ws) = self.workspaces.get_mut(&moved_ws) {
            ws.assigned_output = Some(dest_oid);
            ws.evacuated_from = None;
        }

        let dest_usable = self.outputs[&dest_oid].usable_rect;
        let float_ids: Vec<String> = self.workspaces[&moved_ws].floats.clone();
        for wid in float_ids {
            if let Some(rec) = self.windows.get_mut(&wid)
                && let Some(rect) = rec.float_rect
            {
                rec.float_rect = Some(clamp_rect_to_usable(rect, dest_usable));
            }
        }

        self.outputs.get_mut(&src_oid).unwrap().visible_workspace = replacement;
        self.outputs.get_mut(&dest_oid).unwrap().visible_workspace = moved_ws;
        self.focused_output = Some(dest_oid);
        self.touch_workspace_mru(moved_ws);
        self.touch_workspace_mru(replacement);
        self.repair_focus_after_change();
        self.prune_empty_workspaces();
        Ok(true)
    }

    pub fn focus_output_direction(&mut self, dir: Direction) -> Result<bool, String> {
        let Some(src_oid) = self.focused_output else {
            return Ok(false);
        };
        let Some(dest_oid) = self.neighbor_output_in_direction(src_oid, dir) else {
            return Ok(false);
        };
        if dest_oid == src_oid {
            return Ok(false);
        }
        self.focused_output = Some(dest_oid);
        let dest_ws = self.outputs[&dest_oid].visible_workspace;
        self.touch_workspace_mru(dest_ws);
        self.focus_workspace_mru(dest_ws);
        Ok(true)
    }

    pub fn swap_outputs_workspaces(
        &mut self,
        pair: Option<&[String; 2]>,
    ) -> Result<(bool, Option<OutputId>), String> {
        let (oid_a, oid_b) = match pair {
            Some([a, b]) => {
                let oa = self
                    .outputs
                    .values()
                    .find(|o| o.name == *a)
                    .map(|o| o.id)
                    .ok_or_else(|| format!("output '{a}' not found"))?;
                let ob = self
                    .outputs
                    .values()
                    .find(|o| o.name == *b)
                    .map(|o| o.id)
                    .ok_or_else(|| format!("output '{b}' not found"))?;
                if oa == ob {
                    return Ok((false, self.focused_output));
                }
                (oa, ob)
            }
            None => {
                if self.outputs.len() < 2 {
                    return Ok((false, self.focused_output));
                }
                if self.outputs.len() > 2 {
                    return Err(
                        "more than two active outputs: specify two output names explicitly".into(),
                    );
                }
                let mut ids = self.outputs.keys().copied();
                (ids.next().unwrap(), ids.next().unwrap())
            }
        };

        let ws_a = self.outputs[&oid_a].visible_workspace;
        let ws_b = self.outputs[&oid_b].visible_workspace;
        let usable_a = self.outputs[&oid_a].usable_rect;
        let usable_b = self.outputs[&oid_b].usable_rect;

        self.outputs.get_mut(&oid_a).unwrap().visible_workspace = ws_b;
        self.outputs.get_mut(&oid_b).unwrap().visible_workspace = ws_a;
        if let Some(wsa) = self.workspaces.get_mut(&ws_a) {
            wsa.assigned_output = Some(oid_b);
            wsa.evacuated_from = None;
            for wid in wsa.floats.clone() {
                if let Some(rec) = self.windows.get_mut(&wid)
                    && let Some(r) = rec.float_rect
                {
                    rec.float_rect = Some(clamp_rect_to_usable(r, usable_b));
                }
            }
        }
        if let Some(wsb) = self.workspaces.get_mut(&ws_b) {
            wsb.assigned_output = Some(oid_a);
            wsb.evacuated_from = None;
            for wid in wsb.floats.clone() {
                if let Some(rec) = self.windows.get_mut(&wid)
                    && let Some(r) = rec.float_rect
                {
                    rec.float_rect = Some(clamp_rect_to_usable(r, usable_a));
                }
            }
        }

        if self.focused_output == Some(oid_a) {
            self.focused_output = Some(oid_b);
        } else if self.focused_output == Some(oid_b) {
            self.focused_output = Some(oid_a);
        }

        self.repair_focus_after_change();
        self.prune_empty_workspaces();
        Ok((true, self.focused_output))
    }

    pub fn neighbor_output_in_direction(
        &self,
        src_oid: OutputId,
        dir: Direction,
    ) -> Option<OutputId> {
        let src = self.outputs.get(&src_oid)?.full_rect;
        let candidates: Vec<(OutputId, Rect)> = self
            .outputs
            .values()
            .filter(|o| o.id != src_oid)
            .map(|o| (o.id, o.full_rect))
            .collect();
        pick_directional_rect(src, dir, &candidates, |id| id.to_string())
    }

    pub(crate) fn prune_empty_workspaces(&mut self) {
        let visible = self.visible_workspaces();
        let no_outputs = self.outputs.is_empty();
        self.workspaces.retain(|ws_num, ws| {
            !ws.is_empty() || visible.contains(ws_num) || (no_outputs && ws.was_visible_when_parked)
        });
        self.workspace_mru
            .retain(|ws_num| self.workspaces.contains_key(ws_num));
    }
}

pub(crate) fn clamp_rect_to_usable(r: Rect, usable: Rect) -> Rect {
    let w = r.width.max(1).min(usable.width.max(1));
    let h = r.height.max(1).min(usable.height.max(1));
    let max_x = (usable.right() - w).max(usable.x);
    let max_y = (usable.bottom() - h).max(usable.y);
    let x = r.x.clamp(usable.x, max_x);
    let y = r.y.clamp(usable.y, max_y);
    Rect::new(x, y, w, h)
}

pub(crate) fn centered_float_rect(usable: Rect) -> Rect {
    let w = (usable.width * 3 / 5).clamp(240.min(usable.width.max(1)), usable.width.max(1));
    let h = (usable.height * 2 / 3).clamp(180.min(usable.height.max(1)), usable.height.max(1));
    let x = usable.x + (usable.width - w).max(0) / 2;
    let y = usable.y + (usable.height - h).max(0) / 2;
    Rect::new(x, y, w, h)
}

pub(crate) fn pick_directional_rect<K: Copy>(
    src: Rect,
    dir: Direction,
    candidates: &[(K, Rect)],
    tie_key: impl Fn(K) -> String,
) -> Option<K> {
    let sc = src.center();
    let mut best: Option<((u8, i32, i32, String), K)> = None;

    for &(key, r) in candidates {
        let rc = r.center();
        let in_dir = match dir {
            Direction::Left => rc.x < sc.x && r.x < src.x,
            Direction::Right => rc.x > sc.x && r.right() > src.right(),
            Direction::Up => rc.y < sc.y && r.y < src.y,
            Direction::Down => rc.y > sc.y && r.bottom() > src.bottom(),
        };
        if !in_dir {
            continue;
        }
        let edge_dist = match dir {
            Direction::Left => (src.x - r.right()).max(0),
            Direction::Right => (r.x - src.right()).max(0),
            Direction::Up => (src.y - r.bottom()).max(0),
            Direction::Down => (r.y - src.bottom()).max(0),
        };
        let (s0, s1, c0, c1) = match dir.axis() {
            crate::command::Axis::Horizontal => (src.y, src.bottom(), r.y, r.bottom()),
            crate::command::Axis::Vertical => (src.x, src.right(), r.x, r.right()),
        };
        let overlaps = s0 < c1 && c0 < s1;
        let overlap_rank = if overlaps { 0u8 } else { 1u8 };
        let perp_dist = if overlaps {
            0
        } else {
            (c0 - s1).max(s0 - c1).max(0)
        };
        let rank = (overlap_rank, edge_dist, perp_dist, tie_key(key));
        if best.as_ref().is_none_or(|(b, _)| rank < *b) {
            best = Some((rank, key));
        }
    }

    best.map(|(_, k)| k)
}
