use crate::command::{Axis, FloatsOp, Rect, ToggleMode};
use crate::model::tree::WindowId;
use crate::model::workspaces::{centered_float_rect, clamp_rect_to_usable};
use crate::model::{DesktopState, Placement, TilingAnchor};

impl DesktopState {
    /// Move a window between workspaces or into the stash, preserving transient stack order.
    fn relocate_float(&mut self, wid: WindowId, destination: Option<(u32, Rect)>) {
        let rec = self.windows.get_mut(&wid).unwrap();
        if let Some(source) = rec.workspace() {
            self.workspaces.get_mut(&source).unwrap().remove_member(
                &mut self.layout,
                &wid,
                &rec.placement,
            );
        }
        if let Some((number, usable)) = destination {
            rec.float_rect = if rec.is_stashed() {
                Some(restored_float_rect(rec.float_rect, usable, true))
            } else {
                rec.float_rect.map(|r| clamp_rect_to_usable(r, usable))
            };
            rec.placement = Placement::Floating(number);
            let ws = self.workspaces.get_mut(&number).unwrap();
            ws.focus_history.push(wid.clone());
            ws.floats.push(wid);
        } else {
            rec.placement = Placement::Stashed;
            rec.desired_fullscreen = false;
            if self.focused_window.as_ref() == Some(&wid) {
                self.focused_window = None;
            }
            self.stash.push(wid);
        }
    }

    pub(super) fn move_floating_family(&mut self, root: &str, source: u32, destination: u32) {
        let target = (destination, self.workspace_usable_rect(destination));
        for wid in self.collect_floating_family(source, root) {
            self.relocate_float(wid, Some(target));
        }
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
        let (rec, number) = self.placed_window(wid)?;
        if mode.resolve(rec.is_floating()) == rec.is_floating() {
            return Ok(false);
        }
        if let Placement::Tiled(_, node) = rec.placement {
            let rect =
                restored_float_rect(rec.float_rect, self.workspace_usable_rect(number), true);
            let ws = self.workspaces.get_mut(&number).unwrap();
            let axis = self.layout.parent_axis(node);
            let sibling_window = self.layout.remove_leaf(&mut ws.tree, node);
            ws.floats.push(wid.to_owned());
            let rec = self.windows.get_mut(wid).unwrap();
            rec.placement = Placement::Floating(number);
            rec.float_rect = Some(rect);
            rec.tiling_anchor = Some(TilingAnchor {
                workspace: number,
                sibling_window,
                axis,
            });
        } else {
            let anchor = rec.tiling_anchor.as_ref().and_then(|a| {
                let sibling = self.windows.get(a.sibling_window.as_ref()?)?;
                let node = sibling.tiled_node_on(number)?;
                (a.workspace == number).then_some((node, a.axis.unwrap_or(Axis::Horizontal)))
            });
            let ws = self.workspaces.get_mut(&number).unwrap();
            ws.floats.retain(|w| w != wid);
            let target = anchor.or_else(|| {
                self.layout
                    .first_leaf(ws.tree)
                    .map(|n| (n, Axis::Horizontal))
            });
            let node = self.layout.leaf(wid.to_owned());
            self.layout.insert(&mut ws.tree, node, target, true, false);
            self.windows.get_mut(wid).unwrap().placement = Placement::Tiled(number, node);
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
        require! {
            rec.is_floating() => "window geometry override is only valid for floating windows";
            !rect.is_empty() => "floating window dimensions must be > 0";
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
            let target = (ws_num, self.workspace_usable_rect(ws_num));
            let restored = std::mem::take(&mut self.stash);
            let last = restored.last().unwrap().clone();
            for wid in restored {
                self.relocate_float(wid, Some(target));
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
        self.relocate_float(wid.to_owned(), None);
        for child in family.into_iter().filter(|w| w != wid) {
            self.relocate_float(child, None);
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
    pub(crate) fn resolve(self, current: bool) -> bool {
        match self {
            Self::Toggle => !current,
            Self::On => true,
            Self::Off => false,
        }
    }
}
