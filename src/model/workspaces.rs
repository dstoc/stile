use crate::command::{Direction, Rect, WorkspaceTarget};

use crate::model::{DesktopState, OutputId, OutputState};

impl DesktopState {
    pub fn add_output(&mut self, id: OutputId, name: String, full_rect: Rect, usable_rect: Rect) {
        let was_empty = self.outputs.is_empty();
        let visible = self.visible_workspaces();
        let mut returned_inactive = None;
        let mut parked_visible = None;
        for (&num, ws) in &mut self.workspaces {
            if was_empty {
                ws.assigned_output = Some(id);
                if ws.was_visible_when_parked {
                    parked_visible.get_or_insert(num);
                }
                ws.was_visible_when_parked = false;
            }
            if ws.evacuated_from.as_ref() == Some(&name) && !visible.contains(&num) {
                ws.assigned_output = Some(id);
                ws.evacuated_from = None;
                let rank = mru_rank(&self.workspace_mru, num);
                returned_inactive = returned_inactive.max(Some((rank, num)));
            }
        }
        let preferred = returned_inactive
            .map(|(_, number)| number)
            .or(parked_visible);
        self.outputs.insert(
            id,
            OutputState {
                id,
                name,
                full_rect,
                usable_rect,
                visible_workspace: 0,
            },
        );
        let shown = self.show_workspace(id, preferred);
        super::promote(&mut self.workspace_mru, shown);
        self.focused_output.get_or_insert(id);
        self.settle_workspaces();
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

        if self.pending_warp == Some(super::WarpGoal::OutputCenter(id)) {
            self.pending_warp = None;
        }

        let fallback = self
            .focused_output
            .filter(|&oid| oid != id)
            .or_else(|| self.first_output_by_name());
        for (&num, ws) in &mut self.workspaces {
            if ws.assigned_output == Some(id) {
                ws.evacuated_from = Some(removed.name.clone());
                ws.assigned_output = fallback;
            }
            if fallback.is_none() && num == removed.visible_workspace {
                ws.was_visible_when_parked = true;
            }
        }
        if self.focused_output == Some(id) {
            self.focused_output = fallback;
            if let Some(out) = fallback.and_then(|oid| self.outputs.get_mut(&oid))
                && self
                    .focused_window
                    .as_ref()
                    .and_then(|wid| self.windows.get(wid))
                    .and_then(|w| w.workspace())
                    == Some(removed.visible_workspace)
            {
                out.visible_workspace = removed.visible_workspace;
            }
        }
        self.settle_workspaces();
    }

    pub(crate) fn first_output_by_name(&self) -> Option<OutputId> {
        self.outputs
            .values()
            .min_by_key(|o| (&o.name, o.id))
            .map(|o| o.id)
    }

    pub(crate) fn lowest_unused_workspace_number(&self) -> u32 {
        (1..).find(|n| !self.workspaces.contains_key(n)).unwrap()
    }

    pub(super) fn assigned_workspaces(&self, oid: OutputId) -> impl Iterator<Item = u32> + '_ {
        self.workspaces
            .iter()
            .filter(move |(_, ws)| ws.assigned_output == Some(oid))
            .map(|(&n, _)| n)
    }

    pub(crate) fn replacement_workspace_for_output(&self, oid: OutputId, leaving: u32) -> u32 {
        self.assigned_workspaces(oid)
            .filter(|&n| n != leaving)
            .max_by_key(|&n| mru_rank(&self.workspace_mru, n))
            .unwrap_or_else(|| self.lowest_unused_workspace_number())
    }

    pub fn resolve_workspace_target(
        &self,
        oid: OutputId,
        current_ws: u32,
        target: WorkspaceTarget,
    ) -> Option<u32> {
        match target {
            WorkspaceTarget::Number(n) => (n >= 1).then_some(n),
            _ if self.workspaces.get(&current_ws)?.assigned_output != Some(oid) => None,
            WorkspaceTarget::NextOnOutput => self
                .assigned_workspaces(oid)
                .filter(|&n| n != current_ws)
                .min_by_key(|&n| (n < current_ws, n)),
            WorkspaceTarget::PrevOnOutput => self
                .assigned_workspaces(oid)
                .filter(|&n| n != current_ws)
                .max_by_key(|&n| (n < current_ws, n)),
        }
    }

    fn assign_if_new(&mut self, num: u32, fallback: OutputId) -> OutputId {
        let ws = self.workspaces.entry(num).or_default();
        ws.evacuated_from = None;
        *ws.assigned_output.get_or_insert(fallback)
    }

    /// Attach and display a workspace, choosing an existing or unused number when none is requested.
    pub(super) fn show_workspace(&mut self, oid: OutputId, preferred: Option<u32>) -> u32 {
        let number = preferred
            .or_else(|| self.assigned_workspaces(oid).next())
            .unwrap_or_else(|| self.lowest_unused_workspace_number());
        self.outputs.get_mut(&oid).unwrap().visible_workspace = number;
        self.workspaces.entry(number).or_default().assigned_output = Some(oid);
        number
    }

    fn show_on_output(&mut self, workspace: u32, oid: OutputId) {
        self.show_workspace(oid, Some(workspace));
        self.workspaces.get_mut(&workspace).unwrap().evacuated_from = None;
        let out = &self.outputs[&oid];
        let ws = &self.workspaces[&workspace];
        for wid in &ws.floats {
            if let Some(rec) = self.windows.get_mut(wid) {
                rec.float_rect = rec
                    .float_rect
                    .map(|r| clamp_rect_to_usable(r, out.usable_rect));
            }
        }
    }

    fn select_workspace(&mut self, output: OutputId, workspace: u32) {
        self.show_workspace(output, Some(workspace));
        self.focused_output = Some(output);
        super::promote(&mut self.workspace_mru, workspace);
        self.focus_workspace_mru(workspace);
    }

    fn output_named(&self, name: &str) -> Result<OutputId, String> {
        self.outputs
            .values()
            .find(|o| o.name == name)
            .map(|o| o.id)
            .ok_or_else(|| format!("output '{name}' not found"))
    }

    pub fn switch_workspace(&mut self, target: WorkspaceTarget) -> Result<bool, String> {
        let fout = self.focused_output.ok_or("no active output")?;
        let cur_ws = self.outputs[&fout].visible_workspace;
        let Some(dest_num) = self.resolve_workspace_target(fout, cur_ws, target) else {
            return Ok(false);
        };

        let dest_oid = self.assign_if_new(dest_num, fout);
        if dest_num == cur_ws {
            return Ok(false);
        }

        self.select_workspace(dest_oid, dest_num);
        self.prune_empty_workspaces();
        Ok(true)
    }

    pub fn move_focused_to_workspace(
        &mut self,
        target: WorkspaceTarget,
        follow: bool,
    ) -> Result<bool, String> {
        let fout = self.focused_output.ok_or("no active output")?;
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

        self.assign_if_new(dest_num, src_oid);

        if self.windows[&fwin].is_floating() {
            self.relocate_family(&fwin, Some(dest_num));
            self.windows.get_mut(&fwin).unwrap().placement_overridden = true;
        } else {
            self.move_tile(&fwin, dest_num, None)
                .expect("placed tile and assigned destination");
        }

        if follow {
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
        let src_oid = self.focused_output.ok_or("no active output")?;
        let dest_oid = match (output_name, direction) {
            (Some(name), None) => self.output_named(name)?,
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

        self.show_workspace(src_oid, Some(replacement));
        self.show_on_output(moved_ws, dest_oid);
        self.focused_output = Some(dest_oid);
        super::promote(&mut self.workspace_mru, moved_ws);
        super::promote(&mut self.workspace_mru, replacement);
        self.settle_workspaces();
        Ok(true)
    }

    pub fn focus_output_direction(&mut self, dir: Direction) -> bool {
        let Some(dest) = self
            .focused_output
            .and_then(|src| self.neighbor_output_in_direction(src, dir))
        else {
            return false;
        };
        self.select_workspace(dest, self.outputs[&dest].visible_workspace);
        true
    }

    pub fn swap_outputs_workspaces(&mut self, pair: Option<&[String; 2]>) -> Result<bool, String> {
        let (oid_a, oid_b) = match pair {
            Some([a, b]) => (self.output_named(a)?, self.output_named(b)?),
            None if self.outputs.len() > 2 => {
                return Err(
                    "more than two active outputs: specify two output names explicitly".into(),
                );
            }
            None => {
                let mut ids = self.outputs.keys().copied();
                let Some(pair) = ids.next().zip(ids.next()) else {
                    return Ok(false);
                };
                pair
            }
        };
        if oid_a == oid_b {
            return Ok(false);
        }

        let ws_a = self.outputs[&oid_a].visible_workspace;
        let ws_b = self.outputs[&oid_b].visible_workspace;
        self.show_on_output(ws_a, oid_b);
        self.show_on_output(ws_b, oid_a);

        if self.focused_output == Some(oid_a) {
            self.focused_output = Some(oid_b);
        } else if self.focused_output == Some(oid_b) {
            self.focused_output = Some(oid_a);
        }

        self.settle_workspaces();
        Ok(true)
    }

    pub fn neighbor_output_in_direction(
        &self,
        src_oid: OutputId,
        dir: Direction,
    ) -> Option<OutputId> {
        let src = self.outputs.get(&src_oid)?.full_rect;
        let candidates = self
            .outputs
            .values()
            .map(|o| ((o.id.to_string(), o.id), o.full_rect));
        pick_directional_rect(src, dir, candidates).map(|(_, id)| id)
    }

    pub(super) fn settle_workspaces(&mut self) {
        self.repair_focus_after_change();
        self.prune_empty_workspaces();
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

fn mru_rank(history: &[u32], number: u32) -> usize {
    history.iter().position(|&n| n == number).unwrap_or(0)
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

pub(crate) fn pick_directional_rect<K: Ord>(
    src: Rect,
    dir: Direction,
    candidates: impl IntoIterator<Item = (K, Rect)>,
) -> Option<K> {
    pick_directional_rect_with(src, dir, candidates, false)
}

/// Enter a coincident float group at the end appropriate for the direction.
pub(super) fn pick_directional_window<'a>(
    src: Rect,
    dir: Direction,
    candidates: &[(&'a str, Rect)],
    floating: bool,
) -> Option<&'a str> {
    let ordered = candidates.iter().copied();
    if !floating {
        return pick_directional_rect(src, dir, ordered);
    }
    let key = pick_directional_rect_with(src, dir, ordered, true)?;
    let center = candidates.iter().find(|(id, _)| *id == key)?.1.center();
    let coincident = candidates
        .iter()
        .filter_map(|&(id, r)| (r.center() == center).then_some(id));
    if dir.is_positive() {
        coincident.min()
    } else {
        coincident.max()
    }
}

fn pick_directional_rect_with<K: Ord>(
    src: Rect,
    dir: Direction,
    candidates: impl IntoIterator<Item = (K, Rect)>,
    floating: bool,
) -> Option<K> {
    // In axis coordinates x is the search direction; y measures perpendicular overlap.
    let axis = dir.axis();
    let src = axis.orient(src);
    candidates
        .into_iter()
        .filter_map(|(key, rect)| {
            let r = axis.orient(rect);
            let (near, far) = if dir.is_positive() {
                (src, r)
            } else {
                (r, src)
            };
            let extends = if dir.is_positive() {
                r.right() > src.right()
            } else {
                r.x < src.x
            };
            let overlaps = r.y < src.bottom() && src.y < r.bottom();
            let float_intersection = floating && overlaps && far.x < near.right();
            if !(extends || float_intersection) || far.center().x <= near.center().x {
                return None;
            }
            let gap = (far.x - near.right()).max(0);
            let cross_gap = (r.y - src.bottom()).max(src.y - r.bottom()).max(0);
            Some((!overlaps, gap, cross_gap, key))
        })
        .min()
        .map(|(_, _, _, key)| key)
}
