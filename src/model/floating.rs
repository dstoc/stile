use crate::command::{Axis, FloatsOp, Rect, ToggleMode};
use crate::model::tree::WindowId;
use crate::model::workspaces::{centered_float_rect, clamp_rect_to_usable};
use crate::model::{DesktopState, Placement, TilingAnchor};

impl DesktopState {
    /// Move a window between workspaces or into the stash, preserving transient stack order.
    fn relocate_float(&mut self, wid: WindowId, destination: Option<(u32, Rect)>) {
        let rank = destination.map(|_| self.next_float_stack_rank());
        let rec = self.windows.get_mut(&wid).unwrap();
        rec.float_stack_rank = rank.unwrap_or_default();
        if let Some(source) = rec.workspace() {
            self.workspaces.get_mut(&source).unwrap().remove_member(
                &mut self.layout,
                &wid,
                &rec.placement,
            );
        }
        if let Some((number, usable)) = destination {
            rec.float_rect = if !rec.is_floating() {
                Some(rec.float_rect_on(usable, true))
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

    pub(super) fn relocate_family(&mut self, root: &str, destination: Option<u32>) {
        self.relocate_family_with_offset(root, destination, None);
    }

    fn relocate_family_with_offset(
        &mut self,
        root: &str,
        destination: Option<u32>,
        offset: Option<(i32, i32)>,
    ) {
        let Some(source) = self.windows[root].workspace() else {
            return;
        };
        let target = destination.map(|n| (n, self.workspace_usable_rect(n)));
        // A tiled root has no stack position. Move it before its floating descendants.
        if target.is_none() || !self.windows[root].is_floating() {
            self.relocate_float(root.to_owned(), target);
        }
        let family: Vec<_> = self.workspaces[&source]
            .floats
            .iter()
            .filter(|w| *w == root || self.is_descendant_of(w, root))
            .cloned()
            .collect();
        for wid in family {
            if wid != root
                && let Some((dx, dy)) = offset
                && let Some(rect) = &mut self.windows.get_mut(&wid).unwrap().float_rect
            {
                rect.x = rect.x.saturating_add(dx);
                rect.y = rect.y.saturating_add(dy);
            }
            self.relocate_float(wid, target);
        }
    }

    pub(crate) fn finish_float_move(&mut self, wid: &str, initial: Rect, dropped: Rect) {
        let Some(output) = self.unique_output_at(dropped.center()) else {
            return;
        };
        let destination = output.visible_workspace;
        if self.windows[wid].workspace() == Some(destination) {
            return;
        }
        let offset = (
            dropped.x.saturating_sub(initial.x),
            dropped.y.saturating_sub(initial.y),
        );
        self.relocate_family_with_offset(wid, Some(destination), Some(offset));
        // Keep the exact drop, including deliberate overlap across the display seam.
        self.windows.get_mut(wid).unwrap().float_rect = Some(dropped);
        self.exit_unrelated_fullscreen_if_needed(destination, wid);
        self.focus_window_direct(wid);
        self.prune_empty_workspaces();
    }

    pub(crate) fn set_window_floating(
        &mut self,
        wid: &str,
        mode: ToggleMode,
    ) -> Result<bool, String> {
        let changed = self.change_window_floating(wid, mode)?;
        self.windows.get_mut(wid).unwrap().placement_overridden = true;
        Ok(changed)
    }

    pub(super) fn change_window_floating(
        &mut self,
        wid: &str,
        mode: ToggleMode,
    ) -> Result<bool, String> {
        let (rec, number) = self.placed_window(wid)?;
        if mode.resolve(rec.is_floating()) == rec.is_floating() {
            return Ok(false);
        }
        if let Placement::Tiled(_, node) = rec.placement {
            let rect = rec.float_rect_on(self.workspace_usable_rect(number), true);
            let rank = self.next_float_stack_rank();
            let ws = self.workspaces.get_mut(&number).unwrap();
            let axis = self.layout.parent_axis(node);
            let sibling_window = self.layout.remove_leaf(&mut ws.tree, node);
            ws.floats.push(wid.to_owned());
            let rec = self.windows.get_mut(wid).unwrap();
            rec.placement = Placement::Floating(number);
            rec.float_stack_rank = rank;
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
        rec.placement_overridden = true;
        Ok(rec.float_rect.replace(rect) != Some(rect))
    }

    pub(crate) fn restore_float(
        &mut self,
        wid: &str,
        instance: Option<&str>,
    ) -> Result<bool, String> {
        require! {
            instance.is_none_or(|id| id == self.instance_id) => "Stile instance changed";
            !self.exclusive_layer_focus && !self.grab_active => "keyboard focus is unavailable";
            self.windows.get(wid).is_some_and(|w| w.is_stashed()) => "target window is not stashed";
        }
        let number = self.focused_workspace_num().ok_or("no active workspace")?;
        let mut root = wid;
        // Restore a dialog with its hidden ancestors and their stashed descendants.
        let mut remaining_parents = self.windows.len();
        while let Some(parent) = self.windows[root]
            .parent
            .as_deref()
            .filter(|id| self.windows.get(*id).is_some_and(|w| w.is_stashed()))
        {
            require! { remaining_parents > 0 => "stashed window has a cyclic parent chain"; }
            remaining_parents -= 1;
            root = parent;
        }
        let stash = std::mem::take(&mut self.stash);
        let (family, remaining): (Vec<_>, Vec<_>) = stash
            .into_iter()
            .partition(|w| w == root || self.is_descendant_of(w, root));
        self.stash = remaining;
        let target = (number, self.workspace_usable_rect(number));
        for member in family {
            self.relocate_float(member, Some(target));
        }
        self.exit_unrelated_fullscreen_if_needed(number, wid);
        self.focus_window_direct(wid);
        Ok(true)
    }

    pub(crate) fn floats_op(&mut self, op: FloatsOp) -> Option<()> {
        let ws_num = self.focused_workspace_num()?;
        let floats = &self.workspaces[&ws_num].floats;
        let do_stash = op == FloatsOp::Stash || (op == FloatsOp::Toggle && !floats.is_empty());
        if do_stash {
            floats.first()?;
            for wid in floats.clone() {
                self.relocate_family(&wid, None);
            }
            self.repair_focus_after_change();
        } else {
            let last = self.stash.last()?.clone();
            let target = (ws_num, self.workspace_usable_rect(ws_num));
            for wid in std::mem::take(&mut self.stash) {
                self.relocate_float(wid, Some(target));
            }
            self.focus_window_direct(&last);
            self.prune_empty_workspaces();
        }
        Some(())
    }
}

impl super::WindowRecord {
    pub(super) fn float_rect_on(&self, usable: Rect, clamp: bool) -> Rect {
        match self.float_rect {
            Some(r) if clamp => clamp_rect_to_usable(r, usable),
            Some(r) => r,
            None => centered_float_rect(usable),
        }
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
