use std::collections::BTreeSet;

use crate::command::{Axis, Command, Point, Rect, ToggleMode};
use crate::model::tree::{NodeId, WindowId};
use crate::model::workspaces::centered_float_rect;
use crate::model::{
    DesiredFramePlan, DesiredWindowPresentation, DesktopState, OutputId, Placement, WarpGoal,
    WindowRecord, WorkspaceState,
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
            self.adopt_window(WindowRecord {
                id,
                app_id,
                title,
                parent,
                ..WindowRecord::default()
            });
        }
    }

    pub(super) fn adopt_window(&mut self, mut record: WindowRecord) {
        let id = record.id.clone();
        let parent = record.parent.as_deref();
        let parent_record = parent.and_then(|id| self.windows.get(id));
        let parent_stashed = parent_record.is_some_and(WindowRecord::is_stashed);
        let parent_ws = parent_record.and_then(WindowRecord::workspace);
        let target_ws = parent_ws.unwrap_or_else(|| self.default_workspace());
        let rule_float = self.should_float(record.app_id.as_deref());
        let should_float = parent.is_some() || rule_float;
        let usable = self.workspace_usable_rect(target_ws);

        record.placement = if parent_stashed {
            self.stash.push(id.clone());
            Placement::Stashed
        } else if should_float {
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
        record.rules_applied = record.app_id.is_some();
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
        parent: Option<WindowId>,
    ) {
        let first_float = self.should_float(app_id.as_deref());
        let stashed_parent = parent
            .as_ref()
            .and_then(|p| self.windows.get(p))
            .is_some_and(WindowRecord::is_stashed);
        let Some(rec) = self.windows.get_mut(id) else {
            return;
        };
        let reparented = parent.is_some() && rec.parent != parent;
        let first_app_id = app_id.is_some() && !rec.rules_applied;
        if title.is_some() {
            rec.title = title;
        }
        if parent.is_some() {
            rec.parent = parent;
        }
        if app_id.is_some() {
            rec.app_id = app_id;
            rec.rules_applied = true;
        }
        if first_app_id {
            if first_float && matches!(rec.placement, Placement::Tiled(..)) {
                let _ = self.set_window_floating(id, ToggleMode::On);
            }
        } else if reparented && stashed_parent {
            self.stash_window_and_family(id);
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
            ws.remove_member(id, &rec.placement);
        }
        if self.focused_window.as_deref() == Some(id) {
            self.focused_window = None;
        }
        if self.pending_warp == Some(WarpGoal::FocusedWindow) && self.focused_window.is_none() {
            self.pending_warp = None;
        }

        self.repair_focus_after_change();
        self.prune_empty_workspaces();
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

        let want_warp = matches!(cmd, Command::CursorWarp { .. })
            || warp_override.unwrap_or_else(|| {
                from_keyboard && self.config.raw.keyboard.warp && cmd.default_keyboard_warp()
            });

        let mut swap_target_output: Option<OutputId> = None;
        let mut changed = match cmd {
            Command::Focus { direction } => self.focus_direction(*direction),
            Command::FocusWindow { window } => self.focus_window_by_id(window)?,
            Command::FocusLayer { layer } => self.focus_layer(*layer),
            Command::Move { direction } => self.move_direction(*direction)?,
            Command::Split { axis } => self.split_op(*axis),
            Command::SplitNext { axis } => {
                self.next_split_axis = Some(*axis);
                true
            }
            Command::Floating { mode, window } | Command::Fullscreen { mode, window } => {
                let id = window
                    .as_ref()
                    .or(self.focused_window.as_ref())
                    .ok_or("no target window")?
                    .clone();
                if matches!(cmd, Command::Floating { .. }) {
                    self.set_window_floating(&id, *mode)?
                } else {
                    self.set_window_fullscreen(&id, *mode)?
                }
            }
            Command::Workspace { target } => self.switch_workspace(*target)?,
            Command::MoveToWorkspace { target, follow } => {
                self.move_focused_to_workspace(*target, *follow)?
            }
            Command::WorkspaceMoveToOutput { output, direction } => {
                self.move_workspace_to_output(output.as_deref(), *direction)?
            }
            Command::OutputFocus { direction } => self.focus_output_direction(*direction)?,
            Command::OutputsSwapWorkspaces { outputs } => {
                let (c, dst) = self.swap_outputs_workspaces(outputs.as_ref())?;
                swap_target_output = dst;
                c
            }
            Command::Floats { mode } => self.floats_op(*mode),
            Command::CursorWarp { .. } => true,
            Command::WindowGeometry { window, rect } => self.set_window_geometry(window, *rect)?,
            Command::TreeSet { workspace, root } => self.set_workspace_tree(*workspace, root)?,
            Command::BindingsPassthrough { mode } => {
                let next = mode.resolve(self.passthrough);
                std::mem::replace(&mut self.passthrough, next) != next
            }
            // The River session handles compositor, process, and IPC-only commands.
            _ => false,
        };

        if matches!(
            cmd,
            Command::Focus { .. }
                | Command::FocusWindow { .. }
                | Command::FocusLayer { .. }
                | Command::Move { .. }
        ) && let Some(wid) = self.focused_window.clone()
        {
            changed |= self.raise_floating_window(&wid);
        }

        if changed && want_warp {
            self.pending_warp =
                Some(swap_target_output.map_or(WarpGoal::FocusedWindow, WarpGoal::OutputCenter));
        }

        Ok(changed)
    }

    pub fn observe_pointer_position(&mut self, pos: Point, entered: Option<&str>) {
        let displaced = self.hover.last_pointer_pos.is_some_and(|p| p != pos);
        if displaced && self.hover.expected_warp_pos != Some(pos) {
            self.pending_warp = None;
        }

        let warp_consumed = self.hover.expected_warp_pos == Some(pos);
        if warp_consumed {
            self.hover.expected_warp_pos = None;
        }
        let entered_changed = entered != self.hover.entered_window.as_deref();
        if let Some(w) = entered {
            self.hover.entered_window = Some(w.to_owned());
        }
        self.hover.last_pointer_pos = Some(pos);

        if warp_consumed
            || !displaced
            || !entered_changed
            || !self.config.raw.mouse.focus_follows_mouse
            || self.locked
            || self.grab_active
            || self.exclusive_layer_focus
        {
            return;
        }

        if let Some(wid) = entered
            && self.is_window_eligible_for_focus(wid)
        {
            self.focus_window_direct(wid);
        }
    }

    pub fn pointer_left_window(&mut self) {
        self.hover.entered_window = None;
    }

    fn raise_floating_window(&mut self, wid: &str) -> bool {
        if let Some(Placement::Floating(workspace)) = self.windows.get(wid).map(|r| &r.placement)
            && let Some(ws) = self.workspaces.get_mut(workspace)
            && ws.floats.last().map(String::as_str) != Some(wid)
        {
            ws.floats.retain(|w| w != wid);
            ws.floats.push(wid.to_owned());
            return true;
        }
        false
    }

    /// Schedule a delayed warp to the currently focused window when eligible.
    pub fn schedule_focused_window_warp(&mut self) {
        if !self.locked && !self.grab_active && !self.exclusive_layer_focus {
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
        if self.locked || self.grab_active || self.exclusive_layer_focus {
            self.pending_warp = None;
            return None;
        }
        let goal = self.pending_warp.take()?;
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
        ws.floats.iter().map(move |wid| {
            let rect = self.windows[wid]
                .float_rect
                .unwrap_or_else(|| centered_float_rect(usable));
            (wid.as_str(), rect)
        })
    }

    pub fn compute_frame_plan(&self) -> DesiredFramePlan {
        let mut windows = Vec::with_capacity(self.windows.len());
        let mut focused_window = self.focused_window.clone();
        for (out, ws) in self.visible_layouts() {
            let floats = self.float_rects(ws, out.usable_rect);
            if let Some(full) = self.active_fullscreen_on_workspace(ws.number) {
                let mut root = DesiredWindowPresentation::shown(full.clone(), out.full_rect);
                let index = windows.len();
                root.inform_fullscreen = true;
                windows.push(root);
                let mut keeps_focus = false;
                for (wid, rect) in floats.filter(|(w, _)| self.is_descendant_of(w, &full)) {
                    keeps_focus |= self.focused_window.as_deref() == Some(wid);
                    windows.push(DesiredWindowPresentation::shown(wid.to_owned(), rect));
                }
                if windows.len() == index + 1 {
                    windows[index].native_fullscreen_output = Some(out.id);
                } else if !keeps_focus && self.focused_output == Some(out.id) {
                    focused_window = windows.last().map(|p| p.window.clone());
                }
            } else {
                windows.extend(ws.tree.leaf_rects(out.usable_rect).map(|(_, w, rect)| {
                    let mut tile = DesiredWindowPresentation::shown(w.to_owned(), rect);
                    tile.visible = !rect.is_empty();
                    tile.tiled_edges = tile.visible;
                    tile
                }));
                windows
                    .extend(floats.map(|(w, r)| DesiredWindowPresentation::shown(w.to_owned(), r)));
            }
        }
        if windows.len() != self.windows.len() {
            // Only build a membership index when some windows are off-screen.
            let mut hidden: BTreeSet<_> = self.windows.keys().collect();
            for p in &windows {
                hidden.remove(&p.window);
            }
            for w in hidden {
                let rec = &self.windows[w];
                let mut p = DesiredWindowPresentation::shown(
                    w.clone(),
                    rec.float_rect.unwrap_or(Rect::new(0, 0, 1, 1)),
                );
                p.visible = false;
                p.inform_fullscreen = rec.desired_fullscreen;
                windows.push(p);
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
        ws.preferred_window(ws.floats.iter(), |wid| {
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
        self.workspaces.insert(1, WorkspaceState::new(1, None));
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
            .or_else(|| ws.tree.first_leaf());
        let parent_axis = target.and_then(|node| ws.tree.parent_axis(node));
        let axis = forced_axis.or(parent_axis).unwrap_or(Axis::Horizontal);
        let id = self.alloc_node_id();
        self.insert_tile(
            ws_num,
            (id, wid),
            target.map(|n| (n, axis)),
            true,
            forced_axis.is_some(),
        )
        .expect("new tiled window has a valid target")
    }

    pub(crate) fn insert_tile(
        &mut self,
        ws_num: u32,
        leaf: (NodeId, WindowId),
        anchor: Option<(NodeId, Axis)>,
        after: bool,
        force_new: bool,
    ) -> Result<NodeId, String> {
        let tree = &mut self
            .workspaces
            .get_mut(&ws_num)
            .ok_or("workspace missing")?
            .tree;
        match anchor {
            Some((target, axis)) => {
                tree.insert_leaf_beside(target, axis, after, force_new, leaf, &mut || {
                    super::next_node(&mut self.next_node_id)
                })
            }
            None => Ok(tree.insert_root_leaf(leaf.0, leaf.1)),
        }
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

impl DesiredWindowPresentation {
    fn shown(window: WindowId, rect: Rect) -> Self {
        Self {
            window,
            rect,
            visible: true,
            tiled_edges: false,
            native_fullscreen_output: None,
            inform_fullscreen: false,
        }
    }
}
