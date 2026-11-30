use crate::command::{Axis, Direction, LayerTarget, Rect, SplitOp};
use crate::model::WindowId;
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
            .chain(ws.floats.iter().rev())
            .find(|w| eligible(w))
            .cloned()
            .or_else(|| ws.layout.tiles.iter().find(|w| eligible(w)).cloned())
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
            ws.layout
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

        let pick = |from, rects: &[(WindowId, Rect)]| {
            let candidates = rects
                .iter()
                .filter(|(w, _)| *w != fwin)
                .map(|(w, r)| (w, *r));
            pick_directional_rect(from, dir, candidates, |w| (*w).clone()).cloned()
        };
        let target = pick(src_rect, &local)
            .or_else(|| {
                let next = self.neighbor_output_in_direction(fout, dir)?;
                let remote =
                    self.layer_rects_on_workspace(self.outputs[&next].visible_workspace, floating);
                pick(src_rect, &remote)
            })
            .or_else(|| {
                let usable = self.workspace_usable_rect(ws_num);
                let mut wrapped = src_rect;
                match dir {
                    Direction::Left => wrapped.x = usable.right() + 1,
                    Direction::Right => wrapped.x = usable.x - wrapped.width - 1,
                    Direction::Up => wrapped.y = usable.bottom() + 1,
                    Direction::Down => wrapped.y = usable.y - wrapped.height - 1,
                }
                pick(wrapped, &local)
            });
        if let Some(wid) = target {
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
            let mut moved = cur;
            match dir {
                Direction::Left => moved.x -= FLOAT_MOVE_STEP,
                Direction::Right => moved.x += FLOAT_MOVE_STEP,
                Direction::Up => moved.y -= FLOAT_MOVE_STEP,
                Direction::Down => moved.y += FLOAT_MOVE_STEP,
            }
            let clamped = clamp_rect_to_usable(moved, usable);
            if clamped == cur {
                return Ok(false);
            }
            self.windows.get_mut(&fwin).unwrap().float_rect = Some(clamped);
            return Ok(true);
        }

        let candidates = self.layer_rects_on_workspace(ws_num, false);
        let Some(src) = candidates.iter().find(|(w, _)| *w == fwin).map(|(_, r)| *r) else {
            return Ok(false);
        };
        let other = pick_directional_rect(src, dir, candidates, |w| w.clone());
        if let Some(other) = other {
            let tiles = &mut self.workspaces.get_mut(&ws_num).unwrap().layout.tiles;
            let a = tiles.iter().position(|w| *w == fwin).unwrap();
            let b = tiles.iter().position(|w| *w == other).unwrap();
            tiles.swap(a, b);
            return Ok(true);
        }
        let Some(out) = self.workspaces[&ws_num]
            .assigned_output
            .and_then(|o| self.neighbor_output_in_direction(o, dir))
        else {
            return Ok(false);
        };
        self.place_tile(&fwin, self.outputs[&out].visible_workspace, None)?;
        self.focus_window_direct(&fwin);
        Ok(true)
    }

    pub fn place_tile(
        &mut self,
        wid: &str,
        dest: u32,
        before: Option<&str>,
    ) -> Result<bool, String> {
        let Some(Placement::Tiled { workspace: src }) = self.windows.get(wid).map(|r| &r.placement)
        else {
            return Err("not a tiled window".into());
        };
        let src = *src;
        let ws = self.workspaces.get(&dest).ok_or("unknown workspace")?;
        if let Some(target) = before
            && !ws.layout.tiles.iter().any(|w| w == target)
        {
            return Err("drop target is not tiled on destination".into());
        }
        if before == Some(wid) {
            return Ok(false);
        }
        let ws = self.workspaces.get_mut(&src).unwrap();
        let old = ws
            .layout
            .tiles
            .iter()
            .position(|w| w == wid)
            .ok_or("tile missing")?;
        let tile = ws.layout.tiles.remove(old);
        if src != dest {
            ws.focus_history.retain(|w| w != wid);
        }
        let ws = self.workspaces.get_mut(&dest).unwrap();
        let new = before
            .and_then(|b| ws.layout.tiles.iter().position(|w| w == b))
            .unwrap_or(ws.layout.tiles.len());
        ws.layout.tiles.insert(new, tile);
        if src != dest {
            ws.focus_history.push(wid.to_owned());
            self.windows.get_mut(wid).unwrap().placement = Placement::Tiled { workspace: dest };
            self.repair_focus_after_change();
            self.prune_empty_workspaces();
        }
        Ok(src != dest || new != old)
    }

    pub(crate) fn split_op(&mut self, op: SplitOp) -> bool {
        let Some(ws) = self
            .focused_workspace_num()
            .and_then(|n| self.workspaces.get_mut(&n))
        else {
            return false;
        };
        let current = ws.layout.axis;
        ws.layout.axis = match op {
            SplitOp::Horizontal => Axis::Horizontal,
            SplitOp::Vertical => Axis::Vertical,
            SplitOp::Toggle => current.toggled(),
        };
        current != ws.layout.axis
    }
}
