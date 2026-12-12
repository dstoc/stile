use std::collections::BTreeSet;

use crate::command::{Axis, Command, Point, Rect, ToggleMode};
use crate::model::tree::{NodeId, WindowId};
use crate::model::workspaces::centered_float_rect;
use crate::model::{
    DesiredFramePlan, DesiredWindowPresentation, DesktopState, Placement, WarpGoal, WindowRecord,
    WorkspaceState,
};

impl DesktopState {
    pub(super) fn placed_window(&self, wid: &str) -> Result<(&WindowRecord, u32), String> {
        let rec = self
            .windows
            .get(wid)
            .ok_or_else(|| format!("window '{wid}' not found"))?;
        let ws = rec
            .workspace()
            .ok_or_else(|| format!("window '{wid}' is stashed"))?;
        Ok((rec, ws))
    }

    pub fn add_window(
        &mut self,
        id: WindowId,
        app_id: Option<String>,
        title: Option<String>,
        parent: Option<WindowId>,
    ) {
        if !self.windows.contains_key(&id) {
            self.adopt_window(
                WindowRecord {
                    id,
                    app_id,
                    title,
                    parent,
                    ..WindowRecord::default()
                },
                None,
            );
        }
    }

    pub(crate) fn pointer_placement_workspace(&self, pos: Point) -> Option<u32> {
        if !self.config.raw.mouse.focus_follows_mouse
            || !self.can_warp()
            || self.pending_warp.is_some()
        {
            return None;
        }
        let mut outputs = self
            .outputs
            .values()
            .filter(|o| o.full_rect.contains_point(pos));
        let output = outputs.next()?;
        outputs.next().is_none().then_some(output.visible_workspace)
    }

    // Floats can be drawn across outputs without leaving their workspace.
    fn transient_usable_rect(&self, parent: &WindowRecord) -> Option<Rect> {
        let ws = parent.workspace()?;
        if !parent.is_floating()
            || !self.outputs.values().any(|o| o.visible_workspace == ws)
            || self.active_fullscreen_on_workspace(ws).as_deref() == Some(parent.id.as_str())
        {
            return None;
        }
        let mut rect = parent.float_rect?;
        if let Some((width, height)) = parent.observed_dimensions
            && width > 0
            && height > 0
        {
            (rect.width, rect.height) = (width, height);
        }
        let center = rect.center();
        let mut outputs = self
            .outputs
            .values()
            .filter(|o| o.full_rect.contains_point(center));
        let output = outputs.next()?;
        (outputs.next().is_none() && output.visible_workspace != ws).then_some(output.usable_rect)
    }

    pub(crate) fn adopt_window(&mut self, mut record: WindowRecord, pointer_ws: Option<u32>) {
        let id = record.id.clone();
        let parent = record.parent.as_deref();
        let parent_record = parent.and_then(|id| self.windows.get(id));
        let parent_stashed = parent_record.is_some_and(WindowRecord::is_stashed);
        let parent_ws = parent_record.and_then(WindowRecord::workspace);
        let parent_display = parent_record.and_then(|parent| self.transient_usable_rect(parent));
        let target_ws = parent_ws
            .or(pointer_ws.filter(|_| parent.is_none()))
            .unwrap_or_else(|| self.default_workspace());
        let rule_float = self.should_float(record.app_id.as_deref());
        let should_float = parent.is_some() || rule_float;
        let usable = parent_display.unwrap_or_else(|| self.workspace_usable_rect(target_ws));

        record.placement = if parent_stashed {
            self.stash.push(id.clone());
            Placement::Stashed
        } else if should_float {
            record.float_stack_rank = self.next_float_stack_rank();
            self.workspaces
                .get_mut(&target_ws)
                .unwrap()
                .floats
                .push(id.clone());
            Placement::Floating(target_ws)
        } else {
            Placement::Tiled(
                target_ws,
                self.insert_new_tiled_window(target_ws, id.clone()),
            )
        };
        record.float_rect = should_float.then(|| centered_float_rect(usable));
        record.desired_fullscreen = false;
        record.tiling_anchor = None;
        self.windows.insert(id.clone(), record);
        if parent_stashed {
            return;
        }

        if self.visible_workspaces().contains(&target_ws)
            && !self.exclusive_layer_focus
            && !self.locked
        {
            self.exit_unrelated_fullscreen_if_needed(target_ws, &id);
            self.focus_window_direct(&id);
            if self.config.raw.cursor.warp_on_new_window {
                self.schedule_focused_window_warp();
            }
        } else {
            self.workspaces
                .get_mut(&target_ws)
                .unwrap()
                .focus_history
                .push(id);
        }
    }

    pub fn update_window_metadata(
        &mut self,
        id: &str,
        app_id: Option<String>,
        title: Option<String>,
        parent: Option<Option<WindowId>>,
    ) {
        let rule_float = self.should_float(app_id.as_deref());
        let parent_record = parent
            .as_ref()
            .and_then(Option::as_ref)
            .and_then(|p| self.windows.get(p));
        let parent_workspace = parent_record.and_then(WindowRecord::workspace);
        let parent_display = parent_record.and_then(|parent| self.transient_usable_rect(parent));
        let stashed_parent = parent_record.is_some_and(WindowRecord::is_stashed);
        let Some(rec) = self.windows.get_mut(id) else {
            return;
        };
        let reparented = parent.as_ref().is_some_and(|next| rec.parent != *next);
        let first_app_id = app_id.is_some() && rec.app_id.is_none();
        if title.is_some() {
            rec.title = title;
        }
        if let Some(parent) = parent {
            rec.parent = parent;
        }
        if app_id.is_some() {
            rec.app_id = app_id;
        }
        let Some(source) = rec.workspace() else {
            return;
        };
        // A stashed family stays hidden even when the initial app ID arrives with the parent.
        if reparented && stashed_parent {
            self.relocate_family(id, None);
            self.settle_workspaces();
        } else if !rec.placement_overridden {
            let new_parent_workspace = parent_workspace.filter(|_| reparented);
            if let Some(target) = new_parent_workspace.filter(|&target| target != source) {
                self.relocate_family(id, Some(target));
                if let Some(focused) = self.focused_window.clone()
                    && self.windows[&focused].workspace() == Some(target)
                    && self.is_window_eligible_for_focus(&focused)
                {
                    self.focus_window_direct(&focused);
                }
                self.settle_workspaces();
            } else if new_parent_workspace.is_some() || (first_app_id && rule_float) {
                let _ = self.change_window_floating(id, ToggleMode::On);
            }
            if let Some(usable) = parent_display.filter(|_| reparented) {
                self.windows.get_mut(id).unwrap().float_rect = Some(centered_float_rect(usable));
            }
        }
    }

    pub fn remove_window(&mut self, id: &str) {
        let Some(rec) = self.windows.remove(id) else {
            return;
        };
        for other in self.windows.values_mut() {
            if other.parent.as_deref() == Some(id) {
                other.parent = None;
            }
        }
        if self.hover.entered_window.as_deref() == Some(id) {
            self.hover.entered_window = None;
        }
        self.stash.retain(|w| w != id);

        if let Some(ws) = rec.workspace().and_then(|n| self.workspaces.get_mut(&n)) {
            ws.remove_member(&mut self.layout, id, &rec.placement);
        }
        if self.focused_window.as_deref() == Some(id) {
            self.focused_window = None;
        }
        if self.pending_warp == Some(WarpGoal::FocusedWindow) && self.focused_window.is_none() {
            self.pending_warp = None;
        }

        self.settle_workspaces();
    }

    pub(crate) fn command_window(&self, window: &Option<String>) -> Result<String, String> {
        window
            .as_ref()
            .or(self.focused_window.as_ref())
            .cloned()
            .ok_or_else(|| "no target window".into())
    }

    pub fn apply_command(
        &mut self,
        cmd: &Command,
        warp_override: Option<bool>,
        from_keyboard: bool,
    ) -> Result<bool, String> {
        if self.locked && !cmd.is_allowed_when_locked() {
            return Err("session is locked".into());
        }

        let explicit_warp = matches!(cmd, Command::CursorWarp { .. });
        let want_warp = explicit_warp
            || warp_override.unwrap_or_else(|| {
                from_keyboard && self.config.raw.keyboard.warp && cmd.default_keyboard_warp()
            });

        let mut changed = explicit_warp || cmd.apply_to(self)?;
        if cmd.raises_focused()
            && let Some(wid) = self.focused_window.clone()
        {
            changed |= self.raise_floating_window(&wid);
        }

        if changed && want_warp {
            let output = self
                .focused_output
                .filter(|_| matches!(cmd, Command::OutputsSwapWorkspaces { .. }));
            self.pending_warp =
                Some(output.map_or(WarpGoal::FocusedWindow, WarpGoal::OutputCenter));
        }

        Ok(changed)
    }

    pub fn observe_pointer_position(&mut self, pos: Point, entered: Option<&str>) {
        let moved = self
            .hover
            .last_pointer_pos
            .replace(pos)
            .is_some_and(|p| p != pos);
        let warped = self.hover.expected_warp_pos == Some(pos);
        if warped {
            self.hover.expected_warp_pos = None;
        } else if moved {
            self.pending_warp = None;
        }
        if let Some(wid) = entered
            && self.hover.entered_window.as_deref() != Some(wid)
        {
            self.hover.entered_window = Some(wid.to_owned());
            if moved
                && !warped
                && self.can_warp()
                && self.config.raw.mouse.focus_follows_mouse
                && self.is_window_eligible_for_focus(wid)
            {
                self.focus_window_direct(wid);
            }
        }
    }

    pub fn pointer_left_window(&mut self) {
        self.hover.entered_window = None;
    }

    pub(super) fn next_float_stack_rank(&mut self) -> u64 {
        self.float_stack_rank += 1;
        self.float_stack_rank
    }

    fn raise_floating_window(&mut self, wid: &str) -> bool {
        let Some(rec) = self.windows.get(wid) else {
            return false;
        };
        let Placement::Floating(number) = rec.placement else {
            return false;
        };
        if rec.float_stack_rank != 0 && rec.float_stack_rank == self.float_stack_rank {
            return false;
        }
        super::promote(
            &mut self.workspaces.get_mut(&number).unwrap().floats,
            wid.to_owned(),
        );
        self.windows.get_mut(wid).unwrap().float_stack_rank = self.next_float_stack_rank();
        true
    }

    fn can_warp(&self) -> bool {
        !self.locked && !self.grab_active && !self.exclusive_layer_focus
    }

    /// Schedule a delayed warp to the currently focused window when eligible.
    pub fn schedule_focused_window_warp(&mut self) {
        if self.can_warp() {
            self.pending_warp = Some(WarpGoal::FocusedWindow);
        }
    }

    pub fn handle_window_interaction(&mut self, wid: &str) -> bool {
        self.pending_warp = None;
        if self.locked || self.exclusive_layer_focus || !self.is_window_eligible_for_focus(wid) {
            return false;
        }
        let mut changed = self.focused_window.as_deref() != Some(wid);
        self.focus_window_direct(wid);
        changed |= self.raise_floating_window(wid);
        changed
    }

    pub fn take_ready_warp_target(&mut self) -> Option<Point> {
        let goal = self.pending_warp.take()?;
        if !self.can_warp() {
            return None;
        }
        let pt = match (goal, self.focused_window.as_ref()) {
            (WarpGoal::FocusedWindow, Some(w)) => {
                let frame = self
                    .compute_frame_plan()
                    .windows
                    .into_iter()
                    .find(|p| p.visible && p.window == *w)?;
                let mut r = frame.rect;
                if !self.windows[w].is_floating()
                    && let Some((width, height)) = self.windows[w].observed_dimensions
                {
                    r.width = width.min(r.width).max(1);
                    r.height = height.min(r.height).max(1);
                }
                r.center()
            }
            (WarpGoal::OutputCenter(oid), _) => self.outputs.get(&oid)?.full_rect.center(),
            (WarpGoal::FocusedWindow, None) => {
                self.outputs.get(&self.focused_output?)?.full_rect.center()
            }
        };
        self.hover.expected_warp_pos = Some(pt);
        Some(pt)
    }

    pub(crate) fn visible_layouts(
        &self,
    ) -> impl Iterator<Item = (&super::OutputState, &WorkspaceState)> {
        self.outputs
            .values()
            .filter_map(|out| Some((out, self.workspaces.get(&out.visible_workspace)?)))
    }

    pub(crate) fn float_rects<'a>(
        &'a self,
        ws: &'a WorkspaceState,
        usable: Rect,
    ) -> impl Iterator<Item = (&'a str, Rect)> {
        ws.floats
            .iter()
            .map(move |wid| (wid.as_str(), self.windows[wid].float_rect_on(usable, false)))
    }

    pub fn compute_frame_plan(&self) -> DesiredFramePlan {
        let shown = |wid: &str, rect| DesiredWindowPresentation {
            window: wid.to_owned(),
            rect,
            visible: true,
            ..Default::default()
        };
        let mut windows = Vec::with_capacity(self.windows.len());
        // River raises these windows in order across the entire scene. A floating
        // window can overlap another output even while it belongs to this workspace.
        let mut floating = Vec::new();
        let mut fullscreen = Vec::new();
        let mut focused_window = self.focused_window.clone();
        for (out, ws) in self.visible_layouts() {
            let floats = self.float_rects(ws, out.usable_rect);
            if let Some(full) = self.active_fullscreen_on_workspace(out.visible_workspace) {
                let mut root = shown(&full, out.full_rect);
                let index = fullscreen.len();
                root.inform_fullscreen = true;
                fullscreen.push(root);
                let mut keeps_focus = false;
                for (wid, rect) in floats.filter(|(w, _)| self.is_descendant_of(w, &full)) {
                    keeps_focus |= self.focused_window.as_deref() == Some(wid);
                    fullscreen.push(shown(wid, rect));
                }
                if fullscreen.len() == index + 1 {
                    fullscreen[index].native_fullscreen_output = Some(out.id);
                } else if !keeps_focus && self.focused_output == Some(out.id) {
                    focused_window = fullscreen.last().map(|p| p.window.clone());
                }
            } else {
                windows.extend(self.layout.leaf_rects(ws.tree, out.usable_rect).map(
                    |(_, w, rect)| {
                        let mut tile = shown(w, rect);
                        tile.visible = !rect.is_empty();
                        tile.tiled_edges = tile.visible;
                        tile
                    },
                ));
                floating.extend(floats.map(|(w, r)| shown(w, r)));
            }
        }
        // Stable order preserves each workspace's checkpoint order for unranked floats.
        floating.sort_by_key(|p| self.windows[&p.window].float_stack_rank);
        windows.extend(floating);
        windows.extend(fullscreen);
        if windows.len() != self.windows.len() {
            // Only build a membership index when some windows are off-screen.
            let mut hidden: BTreeSet<_> = self.windows.keys().collect();
            for p in &windows {
                hidden.remove(&p.window);
            }
            for w in hidden {
                let rec = &self.windows[w];
                windows.push(DesiredWindowPresentation {
                    window: w.clone(),
                    rect: rec.float_rect.unwrap_or(Rect::new(0, 0, 1, 1)),
                    inform_fullscreen: rec.desired_fullscreen,
                    ..Default::default()
                });
            }
        }
        DesiredFramePlan {
            windows,
            focused_window,
        }
    }

    pub(crate) fn active_fullscreen_on_workspace(&self, ws_num: u32) -> Option<WindowId> {
        let ws = self.workspaces.get(&ws_num)?;
        // Usually no window is fullscreen. Avoid walking the tree and cloning its IDs.
        if !self.windows.values().any(|w| w.desired_fullscreen) {
            return None;
        }
        ws.preferred_window(&self.layout, ws.floats.iter(), |wid| {
            self.windows
                .get(wid)
                .is_some_and(|rec| rec.desired_fullscreen && rec.workspace() == Some(ws_num))
        })
    }

    pub(crate) fn is_descendant_of<'a>(&'a self, mut wid: &'a str, ancestor: &str) -> bool {
        for _ in 0..=self.windows.len() {
            let Some(parent) = self.windows.get(wid).and_then(|w| w.parent.as_deref()) else {
                break;
            };
            if parent == ancestor {
                return true;
            }
            wid = parent;
        }
        false
    }

    fn default_workspace(&mut self) -> u32 {
        if self.focused_output.is_none() {
            self.focused_output = self.first_output_by_name();
        }
        if let Some(n) = self
            .focused_workspace_num()
            .or_else(|| self.workspaces.keys().next().copied())
        {
            return n;
        }
        self.workspaces.entry(1).or_default();
        1
    }

    pub(crate) fn workspace_usable_rect(&self, ws_num: u32) -> Rect {
        self.workspaces
            .get(&ws_num)
            .and_then(|ws| ws.assigned_output)
            .and_then(|oid| self.outputs.get(&oid))
            .map(|o| o.usable_rect)
            .unwrap_or(Rect::new(0, 0, 1280, 720))
    }

    fn should_float(&self, app_id: Option<&str>) -> bool {
        self.config
            .raw
            .window_rules
            .iter()
            .rev()
            .find(|r| Some(r.app_id.as_str()) == app_id)
            .is_some_and(|rule| rule.floating == Some(true))
    }

    fn insert_new_tiled_window(&mut self, ws_num: u32, wid: WindowId) -> NodeId {
        let forced_axis = self.next_split_axis.take();
        let ws = &self.workspaces[&ws_num];
        let target = self
            .focused_window
            .iter()
            .chain(ws.focus_history.iter().rev())
            .find_map(|w| self.windows.get(w)?.tiled_node_on(ws_num))
            .or_else(|| self.layout.first_leaf(ws.tree));
        let parent_axis = target.and_then(|node| self.layout.parent_axis(node));
        let axis = forced_axis.or(parent_axis).unwrap_or(Axis::Horizontal);
        let id = self.layout.leaf(wid);
        self.layout.insert(
            &mut self.workspaces.get_mut(&ws_num).unwrap().tree,
            id,
            target.map(|n| (n, axis)),
            true,
            forced_axis.is_some(),
        );
        id
    }

    pub(crate) fn exit_unrelated_fullscreen_if_needed(&mut self, ws_num: u32, wid: &str) {
        if let Some(fs) = self.active_fullscreen_on_workspace(ws_num)
            && fs != wid
            && !self.is_descendant_of(wid, &fs)
            && let Some(rec) = self.windows.get_mut(&fs)
        {
            rec.desired_fullscreen = false;
        }
    }
}

#[cfg(test)]
mod placement_tests {
    use super::*;
    use crate::{command::FloatsOp, config::parse_and_validate};

    fn desktop() -> DesktopState {
        let cfg = parse_and_validate("version = 1").unwrap();
        let mut desktop = DesktopState::new("placement", cfg);
        desktop.add_output(
            1,
            "left".into(),
            Rect::new(0, 0, 100, 100),
            Rect::new(0, 0, 100, 100),
        );
        desktop.add_output(
            2,
            "right".into(),
            Rect::new(100, 0, 100, 100),
            Rect::new(100, 20, 100, 80),
        );
        desktop.add_window("left".into(), None, None, None);
        desktop
    }

    #[test]
    fn pointer_over_reserved_area_selects_visible_workspace_without_changing_focus() {
        let mut desktop = desktop();
        let target = desktop.pointer_placement_workspace(Point::new(100, 10));
        assert_eq!(target, Some(desktop.outputs[&2].visible_workspace));
        assert_eq!(desktop.focused_window.as_deref(), Some("left"));
        desktop.adopt_window(
            WindowRecord {
                id: "new".into(),
                ..WindowRecord::default()
            },
            target,
        );
        assert_eq!(desktop.windows["new"].workspace(), target);
    }

    #[test]
    fn placement_keeps_parent_and_stashed_parent_precedence() {
        let mut desktop = desktop();
        let original = desktop.windows["left"].workspace();
        let hint = desktop.pointer_placement_workspace(Point::new(150, 50));
        desktop.adopt_window(
            WindowRecord {
                id: "dialog".into(),
                parent: Some("left".into()),
                ..WindowRecord::default()
            },
            hint,
        );
        assert_eq!(desktop.windows["dialog"].workspace(), original);
        desktop
            .apply_command(
                &Command::Floats {
                    mode: FloatsOp::Stash,
                },
                None,
                false,
            )
            .unwrap();
        desktop.adopt_window(
            WindowRecord {
                id: "child".into(),
                parent: Some("dialog".into()),
                ..WindowRecord::default()
            },
            hint,
        );
        assert!(desktop.windows["child"].is_stashed());
    }

    #[test]
    fn children_follow_the_display_showing_a_cross_output_float() {
        let mut desktop = desktop();
        desktop.set_window_floating("left", ToggleMode::On).unwrap();
        desktop
            .set_window_geometry("left", Rect::new(110, 0, 80, 80))
            .unwrap();
        let original = desktop.windows["left"].workspace();
        let expected = centered_float_rect(desktop.outputs[&2].usable_rect);

        desktop.add_window("early".into(), None, None, Some("left".into()));
        let right_ws = desktop.outputs[&2].visible_workspace;
        desktop.adopt_window(
            WindowRecord {
                id: "late".into(),
                ..Default::default()
            },
            Some(right_ws),
        );
        assert_eq!(desktop.windows["late"].workspace(), Some(right_ws));
        desktop.update_window_metadata("late", None, None, Some(Some("left".into())));
        for id in ["early", "late"] {
            assert_eq!(desktop.windows[id].workspace(), original);
            assert!(desktop.windows[id].is_floating());
            assert_eq!(desktop.windows[id].float_rect, Some(expected));
        }

        desktop.add_window("manual".into(), None, None, None);
        desktop
            .set_window_floating("manual", ToggleMode::On)
            .unwrap();
        let manual = Rect::new(5, 5, 40, 40);
        desktop.set_window_geometry("manual", manual).unwrap();
        desktop.update_window_metadata("manual", None, None, Some(Some("left".into())));
        assert_eq!(desktop.windows["manual"].float_rect, Some(manual));
    }

    #[test]
    fn placement_falls_back_for_ambiguous_output_or_ineligible_pointer() {
        let mut desktop = desktop();
        let point = Point::new(150, 50);
        assert!(
            desktop
                .pointer_placement_workspace(Point::new(200, 50))
                .is_none()
        );
        desktop.config.raw.mouse.focus_follows_mouse = false;
        assert_eq!(desktop.pointer_placement_workspace(point), None);
        desktop.config.raw.mouse.focus_follows_mouse = true;
        desktop.locked = true;
        assert_eq!(desktop.pointer_placement_workspace(point), None);
        desktop.locked = false;
        desktop.exclusive_layer_focus = true;
        assert_eq!(desktop.pointer_placement_workspace(point), None);
        desktop.exclusive_layer_focus = false;
        desktop.grab_active = true;
        assert_eq!(desktop.pointer_placement_workspace(point), None);
        desktop.grab_active = false;
        desktop.pending_warp = Some(WarpGoal::FocusedWindow);
        assert_eq!(desktop.pointer_placement_workspace(point), None);
        desktop.pending_warp = None;
        let overlap = Rect::new(100, 0, 100, 100);
        desktop.add_output(3, "overlap".into(), overlap, overlap);
        let hint = desktop.pointer_placement_workspace(point);
        assert_eq!(hint, None);
        let expected = desktop.windows["left"].workspace();
        desktop.adopt_window(
            WindowRecord {
                id: "new".into(),
                ..WindowRecord::default()
            },
            hint,
        );
        assert_eq!(desktop.windows["new"].workspace(), expected);
    }
}
