use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use crate::command::{Axis, Command, Point, Rect, ToggleMode, WarpTarget};
use crate::model::tree::{NodeId, NodeKind, SplitTree, WindowId};
use crate::model::workspaces::centered_float_rect;
use crate::model::{
    DesiredFramePlan, DesiredWindowPresentation, DesktopState, OutputId, PendingWarp, Placement,
    WarpGoal, WindowRecord, WorkspaceState,
};

#[derive(Debug, Clone, Default)]
pub struct CommandOutcome {
    pub changed: bool,
    pub result: Value,
    pub needs_warp_on_render: bool,
}

impl DesktopState {
    pub fn add_window(
        &mut self,
        id: WindowId,
        app_id: Option<String>,
        title: Option<String>,
        parent: Option<WindowId>,
    ) {
        if self.windows.contains_key(&id) {
            return;
        }

        let target_ws = self.initial_workspace_for_new_window(parent.as_deref());
        let parent_stashed = parent
            .as_deref()
            .and_then(|pid| self.windows.get(pid))
            .is_some_and(|p| p.is_stashed());

        let rule_float = app_id.as_deref().and_then(|a| self.match_float_rule(a));
        let should_float = parent.is_some() || rule_float == Some(true);
        let usable = self.workspace_usable_rect(target_ws);

        if parent_stashed {
            self.windows.insert(
                id.clone(),
                WindowRecord::new(
                    id.clone(),
                    app_id,
                    title,
                    parent,
                    Placement::Stashed,
                    Some(centered_float_rect(usable)),
                ),
            );
            self.stash.push(id);
            return;
        }

        if should_float {
            let rect = centered_float_rect(usable);
            self.windows.insert(
                id.clone(),
                WindowRecord::new(
                    id.clone(),
                    app_id,
                    title,
                    parent,
                    Placement::Floating {
                        workspace: target_ws,
                    },
                    Some(rect),
                ),
            );
            self.ensure_workspace_exists(target_ws);
            self.workspaces
                .get_mut(&target_ws)
                .unwrap()
                .floats
                .push(id.clone());
        } else {
            let nid = self.insert_new_tiled_window(target_ws, id.clone());
            self.windows.insert(
                id.clone(),
                WindowRecord::new(
                    id.clone(),
                    app_id,
                    title,
                    parent,
                    Placement::Tiled {
                        workspace: target_ws,
                        node: nid,
                    },
                    None,
                ),
            );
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
        let Some(rec) = self.windows.get_mut(id) else {
            return;
        };
        if let Some(t) = title {
            rec.title = Some(t);
        }
        let parent_changed = parent.is_some() && rec.parent != parent;
        if let Some(p) = parent {
            rec.parent = Some(p);
        }
        let first_app_id = !rec.rules_applied && app_id.is_some();
        if let Some(a) = app_id {
            rec.app_id = Some(a);
        }

        if first_app_id {
            let app = self.windows[id].app_id.clone().unwrap();
            self.windows.get_mut(id).unwrap().rules_applied = true;
            if self.match_float_rule(&app) == Some(true)
                && matches!(self.windows[id].placement, Placement::Tiled { .. })
            {
                let _ = self.set_window_floating(id, ToggleMode::On);
            }
        } else if parent_changed
            && let Some(pid) = self.windows[id].parent.clone()
            && self.windows.get(&pid).is_some_and(|p| p.is_stashed())
        {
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

        match rec.placement {
            Placement::Tiled { workspace, node } => {
                if let Some(ws) = self.workspaces.get_mut(&workspace) {
                    ws.focus_history.retain(|w| w != id);
                    if let Ok((_, fallback)) = ws.tree.detach_subtree(node)
                        && self.focused_window.as_deref() == Some(id)
                    {
                        self.focused_window = None;
                        self.selected_node = fallback;
                    }
                }
            }
            Placement::Floating { workspace } => {
                if let Some(ws) = self.workspaces.get_mut(&workspace) {
                    ws.floats.retain(|w| w != id);
                    ws.focus_history.retain(|w| w != id);
                }
            }
            Placement::Stashed => {}
        }

        if self.focused_window.as_deref() == Some(id) {
            self.focused_window = None;
            self.selected_node = None;
        }
        if let Some(pw) = &self.pending_warp
            && pw.goal == WarpGoal::FocusedWindow
            && self.focused_window.is_none()
        {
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
    ) -> Result<CommandOutcome, String> {
        if self.locked && !cmd.is_allowed_when_locked() {
            return Err("session is locked".into());
        }

        let want_warp = match warp_override {
            Some(w) => w,
            None => from_keyboard && self.config.raw.keyboard.warp && cmd.default_keyboard_warp(),
        };

        let mut swap_target_output: Option<OutputId> = None;
        let mut changed = match cmd {
            Command::Focus { direction } => self.focus_direction(*direction),
            Command::FocusWindow { window } => self.focus_window_by_id(window)?,
            Command::FocusParent {} => self.focus_parent(),
            Command::FocusChild {} => self.focus_child(),
            Command::FocusLayer { layer } => self.focus_layer(*layer),
            Command::Move { direction } => self.move_direction(*direction)?,
            Command::Split { axis } => self.split_op(*axis),
            Command::SplitNext { axis } => {
                self.next_split_axis = Some(*axis);
                true
            }
            Command::SplitResize { node, after, delta } => {
                self.resize_split_node(NodeId(*node), NodeId(*after), *delta)?
            }
            Command::Floating { mode, window } => {
                let target = window
                    .clone()
                    .or_else(|| self.focused_window.clone())
                    .ok_or("no target window")?;
                self.set_window_floating(&target, *mode)?
            }
            Command::Fullscreen { mode, window } => {
                let target = window
                    .clone()
                    .or_else(|| self.focused_window.clone())
                    .ok_or("no target window")?;
                self.set_window_fullscreen(&target, *mode)?
            }
            Command::Workspace { target } => self.switch_workspace(*target)?,
            Command::MoveToWorkspace { target, follow } => {
                self.move_selected_to_workspace(*target, *follow)?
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
            Command::CursorWarp {
                target: WarpTarget::Focused,
            } => {
                self.pending_warp = Some(PendingWarp {
                    goal: WarpGoal::FocusedWindow,
                });
                return Ok(CommandOutcome {
                    changed: true,
                    result: json!({ "changed": true, "warp_scheduled": true }),
                    needs_warp_on_render: true,
                });
            }
            Command::WindowGeometry { window, rect } => self.set_window_geometry(window, *rect)?,
            Command::Place { node, target, edge } => {
                self.place_node_beside(NodeId(*node), NodeId(*target), *edge)?
            }
            Command::BindingsPassthrough { mode } => {
                let next = match mode {
                    ToggleMode::Toggle => !self.passthrough,
                    ToggleMode::On => true,
                    ToggleMode::Off => false,
                };
                let c = next != self.passthrough;
                self.passthrough = next;
                c
            }
            Command::Close { .. }
            | Command::Spawn { .. }
            | Command::Reload {}
            | Command::Exit {}
            | Command::OutputPower { .. }
            | Command::OutputConfigure { .. }
            | Command::OutputsConfigure { .. }
            | Command::Get { .. }
            | Command::Subscribe { .. } => false,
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

        let mut scheduled_warp = false;
        if changed && want_warp {
            let goal = match swap_target_output {
                Some(oid) => WarpGoal::OutputCenter(oid),
                None => WarpGoal::FocusedWindow,
            };
            self.pending_warp = Some(PendingWarp { goal });
            scheduled_warp = true;
        }

        Ok(CommandOutcome {
            changed,
            result: json!({ "changed": changed }),
            needs_warp_on_render: scheduled_warp,
        })
    }

    pub fn observe_pointer_position(&mut self, pos: Point, entered: Option<&str>) {
        let displaced = self.hover.last_pointer_pos.is_some_and(|p| p != pos);
        if displaced && self.hover.expected_warp_pos != Some(pos) {
            self.pending_warp = None;
        }

        let warp_consumed = if self.hover.expected_warp_pos == Some(pos) {
            self.hover.expected_warp_pos = None;
            true
        } else {
            false
        };

        let entered_changed = entered.map(str::to_owned) != self.hover.entered_window;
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
        if let Some(Placement::Floating { workspace }) = self.windows.get(wid).map(|r| &r.placement)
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
            self.pending_warp = Some(PendingWarp {
                goal: WarpGoal::FocusedWindow,
            });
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
        let warp = self.pending_warp.take()?;
        let pt = match warp.goal {
            WarpGoal::OutputCenter(oid) => self.outputs.get(&oid).map(|o| o.full_rect.center()),
            WarpGoal::FocusedWindow => {
                if let Some(fwin) = &self.focused_window {
                    let plan = self.compute_frame_plan();
                    plan.windows
                        .iter()
                        .find(|p| p.window == *fwin && p.visible)
                        .map(|p| {
                            if let Some((ow, oh)) = self.windows[fwin].observed_dimensions
                                && !self.windows[fwin].is_floating()
                            {
                                let w = ow.min(p.rect.width).max(1);
                                let h = oh.min(p.rect.height).max(1);
                                Rect::new(p.rect.x, p.rect.y, w, h).center()
                            } else {
                                p.rect.center()
                            }
                        })
                } else {
                    self.focused_output
                        .and_then(|oid| self.outputs.get(&oid))
                        .map(|o| o.full_rect.center())
                }
            }
        };
        if let Some(p) = pt {
            self.hover.expected_warp_pos = Some(p);
        }
        pt
    }

    pub fn compute_frame_plan(&self) -> DesiredFramePlan {
        let mut presentations = Vec::with_capacity(self.windows.len());
        let mut workspace_rects: BTreeMap<WindowId, Rect> = BTreeMap::new();
        let mut visible_order_per_output: Vec<(OutputId, u32)> = Vec::new();

        for (&oid, out) in &self.outputs {
            visible_order_per_output.push((oid, out.visible_workspace));
            if let Some(ws) = self.workspaces.get(&out.visible_workspace) {
                for (wid, r) in ws.tree.compute_layout(out.usable_rect) {
                    workspace_rects.insert(wid, r);
                }
            }
        }

        let mut ordered_visible = BTreeSet::new();
        let mut focused_override: Option<WindowId> = self.focused_window.clone();

        for (oid, ws_num) in visible_order_per_output {
            let out = &self.outputs[&oid];
            let Some(ws) = self.workspaces.get(&ws_num) else {
                continue;
            };

            if let Some(fs_wid) = self.active_fullscreen_on_workspace(ws_num) {
                let dialogs = self.visible_transient_descendants(ws_num, &fs_wid);
                let demoted = !dialogs.is_empty();
                ordered_visible.insert(fs_wid.clone());
                presentations.push(DesiredWindowPresentation {
                    window: fs_wid.clone(),
                    visible: true,
                    rect: out.full_rect,
                    tiled_edges: false,
                    native_fullscreen_output: (!demoted).then_some(oid),
                    inform_fullscreen: true,
                });
                for dlg in &dialogs {
                    ordered_visible.insert(dlg.clone());
                    let rect = self.windows[dlg]
                        .float_rect
                        .unwrap_or_else(|| centered_float_rect(out.usable_rect));
                    presentations.push(DesiredWindowPresentation {
                        window: dlg.clone(),
                        visible: true,
                        rect,
                        tiled_edges: false,
                        native_fullscreen_output: None,
                        inform_fullscreen: false,
                    });
                }
                if demoted
                    && self.focused_output == Some(oid)
                    && !dialogs
                        .iter()
                        .any(|d| self.focused_window.as_ref() == Some(d))
                {
                    focused_override = dialogs.last().cloned();
                }
                continue;
            }

            for (_, wid) in ws.tree.leaves() {
                let rect = workspace_rects
                    .get(&wid)
                    .copied()
                    .unwrap_or(Rect::new(0, 0, 0, 0));
                let visible = !rect.is_empty();
                ordered_visible.insert(wid.clone());
                presentations.push(DesiredWindowPresentation {
                    window: wid,
                    visible,
                    rect,
                    tiled_edges: visible,
                    native_fullscreen_output: None,
                    inform_fullscreen: false,
                });
            }

            for wid in &ws.floats {
                let rect = self.windows[wid]
                    .float_rect
                    .unwrap_or_else(|| centered_float_rect(out.usable_rect));
                ordered_visible.insert(wid.clone());
                presentations.push(DesiredWindowPresentation {
                    window: wid.clone(),
                    visible: true,
                    rect,
                    tiled_edges: false,
                    native_fullscreen_output: None,
                    inform_fullscreen: false,
                });
            }
        }

        for (wid, rec) in &self.windows {
            if ordered_visible.contains(wid) {
                continue;
            }
            presentations.push(DesiredWindowPresentation {
                window: wid.clone(),
                visible: false,
                rect: rec.float_rect.unwrap_or(Rect::new(0, 0, 1, 1)),
                tiled_edges: false,
                native_fullscreen_output: None,
                inform_fullscreen: rec.desired_fullscreen,
            });
        }

        DesiredFramePlan {
            windows: presentations,
            focused_window: focused_override,
        }
    }

    pub(crate) fn active_fullscreen_on_workspace(&self, ws_num: u32) -> Option<WindowId> {
        let ws = self.workspaces.get(&ws_num)?;
        for wid in ws.focus_history.iter().rev() {
            if let Some(rec) = self.windows.get(wid)
                && rec.workspace() == Some(ws_num)
                && rec.desired_fullscreen
            {
                return Some(wid.clone());
            }
        }
        ws.floats
            .iter()
            .chain(ws.tree.leaves().iter().map(|(_, w)| w))
            .find(|wid| self.windows[*wid].desired_fullscreen)
            .cloned()
    }

    fn visible_transient_descendants(&self, ws_num: u32, root: &str) -> Vec<WindowId> {
        let mut out = Vec::new();
        for wid in &self.workspaces[&ws_num].floats {
            if self.is_descendant_of(wid, root) {
                out.push(wid.clone());
            }
        }
        out
    }

    pub(crate) fn is_descendant_of<'a>(&'a self, mut wid: &'a str, ancestor: &str) -> bool {
        let mut steps = 0;
        while let Some(rec) = self.windows.get(wid) {
            let Some(pid) = rec.parent.as_deref() else {
                return false;
            };
            if pid == ancestor {
                return true;
            }
            wid = pid;
            steps += 1;
            if steps > self.windows.len() {
                return false;
            }
        }
        false
    }

    pub fn is_window_eligible_for_focus(&self, wid: &str) -> bool {
        let Some(rec) = self.windows.get(wid) else {
            return false;
        };
        let Some(ws_num) = rec.workspace() else {
            return false;
        };
        if !self.visible_workspaces().contains(&ws_num) {
            return false;
        }
        if let Some(fs) = self.active_fullscreen_on_workspace(ws_num)
            && wid != fs
            && !self.is_descendant_of(wid, &fs)
        {
            return false;
        }
        if matches!(rec.placement, Placement::Tiled { .. })
            && let Some(oid) = self.workspaces[&ws_num].assigned_output
        {
            let usable = self.outputs[&oid].usable_rect;
            if let Some((_, rect)) = self.workspaces[&ws_num]
                .tree
                .compute_layout(usable)
                .into_iter()
                .find(|(w, _)| w == wid)
            {
                return !rect.is_empty();
            }
        }
        true
    }

    fn initial_workspace_for_new_window(&mut self, parent: Option<&str>) -> u32 {
        if let Some(pid) = parent
            && let Some(prec) = self.windows.get(pid)
            && let Some(pws) = prec.workspace()
        {
            return pws;
        }
        if let Some(ws) = self.focused_workspace_num() {
            return ws;
        }
        if let Some(oid) = self.first_output_by_name() {
            self.focused_output = Some(oid);
            return self.outputs[&oid].visible_workspace;
        }
        if let Some(&n) = self.workspaces.keys().next() {
            return n;
        }
        self.workspaces.insert(1, WorkspaceState::new(1, None));
        1
    }

    fn ensure_workspace_exists(&mut self, ws_num: u32) {
        if !self.workspaces.contains_key(&ws_num) {
            let oid = self.focused_output.or_else(|| self.first_output_by_name());
            self.workspaces
                .insert(ws_num, WorkspaceState::new(ws_num, oid));
        }
    }

    pub(crate) fn workspace_usable_rect(&self, ws_num: u32) -> Rect {
        self.workspaces
            .get(&ws_num)
            .and_then(|ws| ws.assigned_output)
            .and_then(|oid| self.outputs.get(&oid))
            .map(|o| o.usable_rect)
            .unwrap_or(Rect::new(0, 0, 1280, 720))
    }

    fn match_float_rule(&self, app_id: &str) -> Option<bool> {
        self.config
            .raw
            .window_rules
            .iter()
            .rev()
            .find(|r| r.app_id == app_id)
            .and_then(|r| r.floating)
    }

    fn insert_new_tiled_window(&mut self, ws_num: u32, wid: WindowId) -> NodeId {
        self.ensure_workspace_exists(ws_num);
        let nid = self.alloc_node_id();
        let forced_axis = self.next_split_axis.take();

        let target_leaf = self
            .focused_window
            .as_ref()
            .and_then(|f| self.windows.get(f))
            .and_then(|rec| match rec.placement {
                Placement::Tiled { workspace, node } if workspace == ws_num => Some(node),
                _ => None,
            })
            .or_else(|| {
                let ws = &self.workspaces[&ws_num];
                ws.focus_history
                    .iter()
                    .rev()
                    .find_map(|w| match self.windows.get(w).map(|r| &r.placement) {
                        Some(Placement::Tiled { workspace, node }) if *workspace == ws_num => {
                            Some(*node)
                        }
                        _ => None,
                    })
                    .or_else(|| ws.tree.first_leaf())
            });

        let Some(target) = target_leaf else {
            self.workspaces
                .get_mut(&ws_num)
                .unwrap()
                .tree
                .insert_root_leaf(nid, wid);
            return nid;
        };

        let parent_axis = self.workspaces[&ws_num]
            .tree
            .node(target)
            .and_then(|n| n.parent)
            .and_then(
                |pid| match &self.workspaces[&ws_num].tree.nodes[&pid].kind {
                    NodeKind::Split { axis, .. } => Some(*axis),
                    _ => None,
                },
            );
        let axis = forced_axis.or(parent_axis).unwrap_or(Axis::Horizontal);
        let force_new = forced_axis.is_some();

        let mut sub = SplitTree::default();
        sub.insert_root_leaf(nid, wid);
        self.attach_beside_in_ws(ws_num, target, axis, true, force_new, sub)
            .expect("target leaf must exist");
        nid
    }

    pub(crate) fn attach_beside_in_ws(
        &mut self,
        ws_num: u32,
        target: NodeId,
        axis: Axis,
        after: bool,
        force_new: bool,
        sub: SplitTree,
    ) -> Result<NodeId, String> {
        let mut next_id = self.next_node_id;
        let mut alloc = || {
            let id = NodeId(next_id);
            next_id += 1;
            id
        };
        let res = self
            .workspaces
            .get_mut(&ws_num)
            .ok_or("workspace missing")?
            .tree
            .attach_subtree_beside(target, axis, after, force_new, sub, &mut alloc);
        self.next_node_id = next_id;
        res
    }

    pub(crate) fn insert_leaf_beside_or_root(
        &mut self,
        ws_num: u32,
        target: Option<(NodeId, Axis)>,
        wid: WindowId,
    ) -> Result<NodeId, String> {
        let nid = self.alloc_node_id();
        if let Some((target_id, axis)) = target {
            let mut sub = SplitTree::default();
            sub.insert_root_leaf(nid, wid);
            self.attach_beside_in_ws(ws_num, target_id, axis, true, false, sub)?;
        } else {
            self.workspaces
                .get_mut(&ws_num)
                .ok_or("workspace missing")?
                .tree
                .insert_root_leaf(nid, wid);
        }
        Ok(nid)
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
