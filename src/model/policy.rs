use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use crate::command::{
    Axis, Command, Direction, DropEdge, FloatsOp, LayerTarget, Point, Rect, SplitOp, ToggleMode,
    WarpTarget,
};
use crate::model::tree::{NodeId, NodeKind, SplitTree, WindowId};
use crate::model::workspaces::{centered_float_rect, clamp_rect_to_usable, pick_directional_rect};
use crate::model::{
    DesiredFramePlan, DesiredWindowPresentation, DesktopState, OutputId, PendingWarp, Placement,
    TilingAnchor, WarpGoal, WindowRecord, WorkspaceState,
};

const FLOAT_MOVE_STEP: i32 = 40;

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
        let rules_applied = app_id.is_some();

        let usable = self.workspace_usable_rect(target_ws);

        if parent_stashed {
            self.windows.insert(
                id.clone(),
                WindowRecord {
                    id: id.clone(),
                    app_id,
                    title,
                    parent,
                    placement: Placement::Stashed,
                    float_rect: Some(centered_float_rect(usable)),
                    tiling_anchor: None,
                    desired_fullscreen: false,
                    native_fullscreen_active: false,
                    observed_dimensions: None,
                    min_size: (0, 0),
                    max_size: (0, 0),
                    rules_applied,
                },
            );
            self.stash.push(id);
            return;
        }

        if should_float {
            let rect = centered_float_rect(usable);
            self.windows.insert(
                id.clone(),
                WindowRecord {
                    id: id.clone(),
                    app_id,
                    title,
                    parent,
                    placement: Placement::Floating {
                        workspace: target_ws,
                    },
                    float_rect: Some(rect),
                    tiling_anchor: None,
                    desired_fullscreen: false,
                    native_fullscreen_active: false,
                    observed_dimensions: None,
                    min_size: (0, 0),
                    max_size: (0, 0),
                    rules_applied,
                },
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
                WindowRecord {
                    id: id.clone(),
                    app_id,
                    title,
                    parent,
                    placement: Placement::Tiled {
                        workspace: target_ws,
                        node: nid,
                    },
                    float_rect: None,
                    tiling_anchor: None,
                    desired_fullscreen: false,
                    native_fullscreen_active: false,
                    observed_dimensions: None,
                    min_size: (0, 0),
                    max_size: (0, 0),
                    rules_applied,
                },
            );
        }

        // Focus new window if it landed on an active visible workspace (and not blocked by fullscreen).
        if self.visible_workspaces().contains(&target_ws)
            && !self.exclusive_layer_focus
            && !self.locked
        {
            self.exit_unrelated_fullscreen_if_needed(target_ws, &id);
            self.focus_window_direct(&id);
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
        } else if parent_changed {
            // Late transient parent becoming known for an ordinary tiled window floats it with parent.
            if let Some(pid) = self.windows[id].parent.clone()
                && self.windows.get(&pid).is_some_and(|p| p.is_stashed())
            {
                self.stash_window_and_family(id);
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
        let changed = match cmd {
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

    pub fn handle_window_interaction(&mut self, wid: &str) -> bool {
        self.pending_warp = None;
        if self.locked || self.exclusive_layer_focus || !self.is_window_eligible_for_focus(wid) {
            return false;
        }
        let mut changed = self.focused_window.as_deref() != Some(wid);
        self.focus_window_direct(wid);
        if let Some(Placement::Floating { workspace }) = self.windows.get(wid).map(|r| &r.placement)
            && let Some(ws) = self.workspaces.get_mut(workspace)
            && ws.floats.last().map(String::as_str) != Some(wid)
        {
            ws.floats.retain(|w| w != wid);
            ws.floats.push(wid.to_owned());
            changed = true;
        }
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

            // Normal workspace presentation: tiled leaves then bottom-to-top floats.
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

        // Hidden/non-visible/stashed windows.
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

    fn active_fullscreen_on_workspace(&self, ws_num: u32) -> Option<WindowId> {
        let ws = self.workspaces.get(&ws_num)?;
        // Check MRU focus history first, then floats/tree so deterministic.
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
        let ws = &self.workspaces[&ws_num];
        for wid in &ws.floats {
            if self.is_descendant_of(wid, root) {
                out.push(wid.clone());
            }
        }
        out
    }

    fn is_descendant_of<'a>(&'a self, mut wid: &'a str, ancestor: &str) -> bool {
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

    fn workspace_usable_rect(&self, ws_num: u32) -> Rect {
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

        // Insert beside the keyboard-focused leaf on this workspace if tiled.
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
        let mut next_id = self.next_node_id;
        let mut alloc = || {
            let id = NodeId(next_id);
            next_id += 1;
            id
        };
        let ws = self.workspaces.get_mut(&ws_num).unwrap();
        ws.tree
            .attach_subtree_beside(target, axis, true, force_new, sub, &mut alloc)
            .expect("target leaf must exist");
        self.next_node_id = next_id;
        nid
    }

    fn exit_unrelated_fullscreen_if_needed(&mut self, ws_num: u32, wid: &str) {
        if let Some(fs) = self.active_fullscreen_on_workspace(ws_num)
            && fs != wid
            && !self.is_descendant_of(wid, &fs)
            && let Some(rec) = self.windows.get_mut(&fs)
        {
            rec.desired_fullscreen = false;
        }
    }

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
        self.selected_node = match rec.placement {
            Placement::Tiled { node, .. } => Some(node),
            _ => None,
        };
        if let Some(ws) = self.workspaces.get_mut(&ws_num) {
            ws.focus_history.retain(|w| w != wid);
            ws.focus_history.push(wid.to_owned());
        }
        self.touch_workspace_mru(ws_num);
    }

    fn focus_window_by_id(&mut self, wid: &str) -> Result<bool, String> {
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

    pub(crate) fn focus_workspace_mru(&mut self, ws_num: u32) {
        let candidate = self.workspaces.get(&ws_num).and_then(|ws| {
            ws.focus_history
                .iter()
                .rev()
                .find(|w| self.is_window_eligible_for_focus(w))
                .cloned()
                .or_else(|| {
                    ws.floats
                        .iter()
                        .rev()
                        .find(|w| self.is_window_eligible_for_focus(w))
                        .cloned()
                })
                .or_else(|| {
                    ws.tree
                        .leaves()
                        .into_iter()
                        .map(|(_, w)| w)
                        .find(|w| self.is_window_eligible_for_focus(w))
                })
        });
        if let Some(wid) = candidate {
            self.focus_window_direct(&wid);
        } else {
            self.focused_window = None;
            self.selected_node = None;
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
            self.selected_node = None;
        }
    }

    fn focus_parent(&mut self) -> bool {
        let Some(snode) = self.selected_node else {
            return false;
        };
        let Some(fwin) = &self.focused_window else {
            return false;
        };
        let Placement::Tiled { workspace, .. } = self.windows[fwin].placement else {
            return false;
        };
        let Some(parent) = self.workspaces[&workspace]
            .tree
            .node(snode)
            .and_then(|n| n.parent)
        else {
            return false;
        };
        self.selected_node = Some(parent);
        true
    }

    fn focus_child(&mut self) -> bool {
        let (Some(snode), Some(fwin)) = (self.selected_node, self.focused_window.clone()) else {
            return false;
        };
        let Placement::Tiled { workspace, node } = self.windows[&fwin].placement else {
            return false;
        };
        if snode == node {
            return false;
        }
        let tree = &self.workspaces[&workspace].tree;
        let NodeKind::Split { children, .. } = &tree.nodes[&snode].kind else {
            return false;
        };
        if let Some(step) = children.iter().find(|c| tree.is_ancestor(c.node, node)) {
            self.selected_node = Some(step.node);
            return true;
        }
        false
    }

    fn focus_layer(&mut self, layer: LayerTarget) -> bool {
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
        let ws = &self.workspaces[&ws_num];
        let target = ws
            .focus_history
            .iter()
            .rev()
            .find(|w| {
                self.windows[*w].is_floating() == want_float && self.is_window_eligible_for_focus(w)
            })
            .cloned()
            .or_else(|| {
                if want_float {
                    ws.floats
                        .iter()
                        .rev()
                        .find(|w| self.is_window_eligible_for_focus(w))
                        .cloned()
                } else {
                    ws.tree
                        .leaves()
                        .into_iter()
                        .map(|(_, w)| w)
                        .find(|w| self.is_window_eligible_for_focus(w))
                }
            });
        let Some(wid) = target else {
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
            ws.tree
                .compute_layout(usable)
                .into_iter()
                .filter(|(w, r)| !r.is_empty() && self.is_window_eligible_for_focus(w))
                .collect()
        }
    }

    fn focus_direction(&mut self, dir: Direction) -> bool {
        let Some(fout) = self.focused_output else {
            return false;
        };
        let ws_num = self.outputs[&fout].visible_workspace;
        let Some(fwin) = self.focused_window.clone() else {
            // Empty or unfocused workspace: try neighboring output.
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

        let others: Vec<(usize, Rect)> = local
            .iter()
            .enumerate()
            .filter(|(_, (w, _))| *w != fwin)
            .map(|(i, (_, r))| (i, *r))
            .collect();

        if let Some(idx) = pick_directional_rect(src_rect, dir, &others, |i| local[i].0.clone()) {
            let wid = local[idx].0.clone();
            self.focus_window_direct(&wid);
            return true;
        }

        // Neighbouring output fallback.
        if let Some(noid) = self.neighbor_output_in_direction(fout, dir) {
            let nws = self.outputs[&noid].visible_workspace;
            let remote = self.layer_rects_on_workspace(nws, floating);
            let r_cands: Vec<(usize, Rect)> = remote
                .iter()
                .enumerate()
                .map(|(i, (_, r))| (i, *r))
                .collect();
            if let Some(idx) =
                pick_directional_rect(src_rect, dir, &r_cands, |i| remote[i].0.clone())
            {
                let wid = remote[idx].0.clone();
                self.focus_window_direct(&wid);
                return true;
            }
            // Also try opposite layer on neighbouring output if same layer is empty? No, proposal §4:
            // "Directional focus considers eligible visible windows in the current tiled/floating layer."
        }

        // Wrap within current layer on current workspace to opposite edge.
        if others.is_empty() {
            return false;
        }
        let usable = self.workspace_usable_rect(ws_num);
        let virtual_src = match dir {
            Direction::Left => Rect::new(
                usable.right() + 1,
                src_rect.y,
                src_rect.width,
                src_rect.height,
            ),
            Direction::Right => Rect::new(
                usable.x - src_rect.width - 1,
                src_rect.y,
                src_rect.width,
                src_rect.height,
            ),
            Direction::Up => Rect::new(
                src_rect.x,
                usable.bottom() + 1,
                src_rect.width,
                src_rect.height,
            ),
            Direction::Down => Rect::new(
                src_rect.x,
                usable.y - src_rect.height - 1,
                src_rect.width,
                src_rect.height,
            ),
        };
        if let Some(idx) = pick_directional_rect(virtual_src, dir, &others, |i| local[i].0.clone())
        {
            let wid = local[idx].0.clone();
            self.focus_window_direct(&wid);
            return true;
        }
        false
    }

    fn move_direction(&mut self, dir: Direction) -> Result<bool, String> {
        let Some(fwin) = self.focused_window.clone() else {
            return Ok(false);
        };
        let ws_num = self.windows[&fwin].workspace().ok_or("window stashed")?;

        if self.windows[&fwin].is_floating() {
            let usable = self.workspace_usable_rect(ws_num);
            let cur = self.windows[&fwin]
                .float_rect
                .unwrap_or_else(|| centered_float_rect(usable));
            let moved = match dir {
                Direction::Left => Rect::new(cur.x - FLOAT_MOVE_STEP, cur.y, cur.width, cur.height),
                Direction::Right => {
                    Rect::new(cur.x + FLOAT_MOVE_STEP, cur.y, cur.width, cur.height)
                }
                Direction::Up => Rect::new(cur.x, cur.y - FLOAT_MOVE_STEP, cur.width, cur.height),
                Direction::Down => Rect::new(cur.x, cur.y + FLOAT_MOVE_STEP, cur.width, cur.height),
            };
            let clamped = clamp_rect_to_usable(moved, usable);
            if clamped == cur {
                return Ok(false);
            }
            self.windows.get_mut(&fwin).unwrap().float_rect = Some(clamped);
            return Ok(true);
        }

        let sel = self.selected_node.unwrap_or_else(|| {
            let Placement::Tiled { node, .. } = self.windows[&fwin].placement else {
                unreachable!()
            };
            node
        });

        // Adjacent matching-axis sibling swap.
        if let Some(parent_id) = self.workspaces[&ws_num]
            .tree
            .node(sel)
            .and_then(|n| n.parent)
            && let NodeKind::Split { axis, children } =
                &self.workspaces[&ws_num].tree.nodes[&parent_id].kind
            && *axis == dir.axis()
            && let Some(pos) = children.iter().position(|c| c.node == sel)
        {
            let adj = if dir.is_positive() {
                (pos + 1 < children.len()).then_some(pos + 1)
            } else {
                pos.checked_sub(1)
            };
            if let Some(adj_pos) = adj {
                let adj_node = children[adj_pos].node;
                self.workspaces
                    .get_mut(&ws_num)
                    .unwrap()
                    .tree
                    .swap_nodes(sel, adj_node)?;
                return Ok(true);
            }
        }

        // Otherwise directional target (excluding selected subtree and ancestors/descendants).
        let usable = self.workspace_usable_rect(ws_num);
        let rects = self.workspaces[&ws_num].tree.node_rects(usable);
        let Some(&src_rect) = rects.get(&sel) else {
            return Ok(false);
        };
        let tree = &self.workspaces[&ws_num].tree;
        let local_leaves = tree.leaves();
        let eligible: Vec<(usize, Rect)> = local_leaves
            .iter()
            .enumerate()
            .filter(|(_, (nid, _))| !tree.is_ancestor(sel, *nid) && !tree.is_ancestor(*nid, sel))
            .filter_map(|(i, (nid, _))| rects.get(nid).copied().map(|r| (i, r)))
            .collect();

        let near_edge = match dir {
            Direction::Left => DropEdge::Right,
            Direction::Right => DropEdge::Left,
            Direction::Up => DropEdge::Bottom,
            Direction::Down => DropEdge::Top,
        };

        if let Some(idx) =
            pick_directional_rect(src_rect, dir, &eligible, |i| local_leaves[i].1.clone())
        {
            let target_node = local_leaves[idx].0;
            return self.place_node_beside(sel, target_node, near_edge);
        }

        // Crossing an output edge moves the selected subtree to that output's visible workspace.
        let Some(src_oid) = self.workspaces[&ws_num].assigned_output else {
            return Ok(false);
        };
        let Some(dest_oid) = self.neighbor_output_in_direction(src_oid, dir) else {
            return Ok(false);
        };
        let dest_ws = self.outputs[&dest_oid].visible_workspace;
        self.move_tiled_subtree_to_workspace(ws_num, sel, dest_ws)?;
        self.focused_output = Some(dest_oid);
        self.focus_window_direct(&fwin);
        self.selected_node = Some(sel);
        self.prune_empty_workspaces();
        Ok(true)
    }

    pub fn place_node_beside(
        &mut self,
        node: NodeId,
        target: NodeId,
        edge: DropEdge,
    ) -> Result<bool, String> {
        if node == target {
            return Ok(false);
        }
        let src_ws = self
            .find_workspace_for_node(node)
            .ok_or_else(|| format!("node {} not found", node.0))?;
        let dst_ws = self
            .find_workspace_for_node(target)
            .ok_or_else(|| format!("target node {} not found", target.0))?;

        if src_ws == dst_ws {
            let tree = &self.workspaces[&src_ws].tree;
            if tree.is_ancestor(node, target) || tree.is_ancestor(target, node) {
                return Err("cannot place a subtree beside its own ancestor or descendant".into());
            }
            if edge == DropEdge::Center {
                self.workspaces
                    .get_mut(&src_ws)
                    .unwrap()
                    .tree
                    .swap_nodes(node, target)?;
                return Ok(true);
            }
        }

        let (sub, _) = self
            .workspaces
            .get_mut(&src_ws)
            .unwrap()
            .tree
            .detach_subtree(node)?;
        let moved_wins: Vec<WindowId> = sub.leaves().into_iter().map(|(_, w)| w).collect();

        if edge == DropEdge::Center {
            // Cross-workspace center drop: replace/place beside target with Horizontal.
            let mut next_id = self.next_node_id;
            let mut alloc = || {
                let id = NodeId(next_id);
                next_id += 1;
                id
            };
            self.workspaces
                .get_mut(&dst_ws)
                .unwrap()
                .tree
                .attach_subtree_beside(target, Axis::Horizontal, true, false, sub, &mut alloc)?;
            self.next_node_id = next_id;
        } else {
            let (axis, after) = match edge {
                DropEdge::Left => (Axis::Horizontal, false),
                DropEdge::Right => (Axis::Horizontal, true),
                DropEdge::Top => (Axis::Vertical, false),
                DropEdge::Bottom => (Axis::Vertical, true),
                DropEdge::Center => unreachable!(),
            };
            let mut next_id = self.next_node_id;
            let mut alloc = || {
                let id = NodeId(next_id);
                next_id += 1;
                id
            };
            self.workspaces
                .get_mut(&dst_ws)
                .unwrap()
                .tree
                .attach_subtree_beside(target, axis, after, false, sub, &mut alloc)?;
            self.next_node_id = next_id;
        }

        if src_ws != dst_ws {
            for wid in moved_wins {
                if let Some(rec) = self.windows.get_mut(&wid)
                    && let Placement::Tiled { node: nid, .. } = rec.placement
                {
                    rec.placement = Placement::Tiled {
                        workspace: dst_ws,
                        node: nid,
                    };
                }
                if let Some(ws) = self.workspaces.get_mut(&src_ws) {
                    ws.focus_history.retain(|w| w != &wid);
                }
                if let Some(ws) = self.workspaces.get_mut(&dst_ws) {
                    ws.focus_history.push(wid);
                }
            }
            self.repair_focus_after_change();
            self.prune_empty_workspaces();
        }
        Ok(true)
    }

    pub(crate) fn move_tiled_subtree_to_workspace(
        &mut self,
        src_ws: u32,
        node: NodeId,
        dest_ws: u32,
    ) -> Result<(), String> {
        if src_ws == dest_ws {
            return Ok(());
        }
        let (sub, _) = self
            .workspaces
            .get_mut(&src_ws)
            .unwrap()
            .tree
            .detach_subtree(node)?;
        let moved_wins: Vec<WindowId> = sub.leaves().into_iter().map(|(_, w)| w).collect();
        let sub_root = sub.root.unwrap();

        let dest_leaf = self.workspaces[&dest_ws].tree.first_leaf();
        if let Some(target) = dest_leaf {
            let mut next_id = self.next_node_id;
            let mut alloc = || {
                let id = NodeId(next_id);
                next_id += 1;
                id
            };
            self.workspaces
                .get_mut(&dest_ws)
                .unwrap()
                .tree
                .attach_subtree_beside(target, Axis::Horizontal, true, false, sub, &mut alloc)?;
            self.next_node_id = next_id;
        } else {
            self.workspaces.get_mut(&dest_ws).unwrap().tree = sub;
        }
        let _ = sub_root;

        for wid in moved_wins {
            if let Some(rec) = self.windows.get_mut(&wid)
                && let Placement::Tiled { node: nid, .. } = rec.placement
            {
                rec.placement = Placement::Tiled {
                    workspace: dest_ws,
                    node: nid,
                };
            }
            if let Some(ws) = self.workspaces.get_mut(&src_ws) {
                ws.focus_history.retain(|w| w != &wid);
            }
            if let Some(ws) = self.workspaces.get_mut(&dest_ws) {
                ws.focus_history.push(wid);
            }
        }
        Ok(())
    }

    pub(crate) fn move_floating_family_to_workspace(
        &mut self,
        root_wid: &str,
        src_ws: u32,
        dest_ws: u32,
        dest_oid: OutputId,
    ) -> Result<(), String> {
        let family = self.collect_floating_family(src_ws, root_wid);
        let dest_usable = self
            .outputs
            .get(&dest_oid)
            .map(|o| o.usable_rect)
            .unwrap_or_else(|| self.workspace_usable_rect(dest_ws));

        for wid in family {
            if let Some(ws) = self.workspaces.get_mut(&src_ws) {
                ws.floats.retain(|w| w != &wid);
                ws.focus_history.retain(|w| w != &wid);
            }
            self.workspaces
                .get_mut(&dest_ws)
                .unwrap()
                .floats
                .push(wid.clone());
            self.workspaces
                .get_mut(&dest_ws)
                .unwrap()
                .focus_history
                .push(wid.clone());
            if let Some(rec) = self.windows.get_mut(&wid) {
                rec.placement = Placement::Floating { workspace: dest_ws };
                if let Some(r) = rec.float_rect {
                    rec.float_rect = Some(clamp_rect_to_usable(r, dest_usable));
                }
            }
        }
        Ok(())
    }

    fn collect_floating_family(&self, ws_num: u32, root_wid: &str) -> Vec<WindowId> {
        let mut family = Vec::new();
        for wid in &self.workspaces[&ws_num].floats {
            if wid == root_wid || self.is_descendant_of(wid, root_wid) {
                family.push(wid.clone());
            }
        }
        family
    }

    fn split_op(&mut self, op: SplitOp) -> bool {
        let Some(fwin) = &self.focused_window else {
            return false;
        };
        let Placement::Tiled { workspace, node } = self.windows[fwin].placement else {
            return false;
        };
        let target_split = self
            .selected_node
            .and_then(|s| {
                matches!(
                    self.workspaces[&workspace].tree.node(s).map(|n| &n.kind),
                    Some(NodeKind::Split { .. })
                )
                .then_some(s)
            })
            .or_else(|| {
                self.workspaces[&workspace]
                    .tree
                    .node(node)
                    .and_then(|n| n.parent)
            });

        let Some(split_id) = target_split else {
            // Single window in workspace: set next insertion axis.
            let next = match op {
                SplitOp::Horizontal => Axis::Horizontal,
                SplitOp::Vertical => Axis::Vertical,
                SplitOp::Toggle => self.next_split_axis.unwrap_or(Axis::Horizontal).toggled(),
            };
            self.next_split_axis = Some(next);
            return true;
        };

        let NodeKind::Split { axis, .. } = &mut self
            .workspaces
            .get_mut(&workspace)
            .unwrap()
            .tree
            .nodes
            .get_mut(&split_id)
            .unwrap()
            .kind
        else {
            return false;
        };
        let new_axis = match op {
            SplitOp::Horizontal => Axis::Horizontal,
            SplitOp::Vertical => Axis::Vertical,
            SplitOp::Toggle => axis.toggled(),
        };
        if *axis == new_axis {
            return false;
        }
        *axis = new_axis;
        true
    }

    pub fn resize_split_node(
        &mut self,
        node: NodeId,
        after: NodeId,
        delta: i32,
    ) -> Result<bool, String> {
        let ws_num = self
            .find_workspace_for_node(node)
            .ok_or_else(|| format!("node {} not found", node.0))?;
        let usable = self.workspace_usable_rect(ws_num);
        let rects = self.workspaces[&ws_num].tree.node_rects(usable);
        let parent_rect = rects
            .get(&node)
            .copied()
            .ok_or_else(|| format!("node {} has no layout rect", node.0))?;
        self.workspaces
            .get_mut(&ws_num)
            .unwrap()
            .tree
            .adjust_divider(node, after, delta, parent_rect)
    }

    fn find_workspace_for_node(&self, nid: NodeId) -> Option<u32> {
        self.workspaces
            .iter()
            .find(|(_, ws)| ws.tree.nodes.contains_key(&nid))
            .map(|(&n, _)| n)
    }

    fn set_window_floating(&mut self, wid: &str, mode: ToggleMode) -> Result<bool, String> {
        let rec = self
            .windows
            .get(wid)
            .ok_or_else(|| format!("window '{wid}' not found"))?
            .clone();
        let ws_num = rec
            .workspace()
            .ok_or_else(|| format!("window '{wid}' is stashed"))?;
        let cur_float = rec.is_floating();
        let want_float = match mode {
            ToggleMode::Toggle => !cur_float,
            ToggleMode::On => true,
            ToggleMode::Off => false,
        };
        if want_float == cur_float {
            return Ok(false);
        }

        if want_float {
            let Placement::Tiled { node, .. } = rec.placement else {
                unreachable!()
            };
            let tree = &mut self.workspaces.get_mut(&ws_num).unwrap().tree;
            let parent_id = tree.node(node).and_then(|n| n.parent);
            let parent_axis = parent_id.and_then(|pid| match &tree.nodes[&pid].kind {
                NodeKind::Split { axis, .. } => Some(*axis),
                _ => None,
            });
            let (_, fallback) = tree.detach_subtree(node)?;
            let sibling_window = fallback.and_then(|fid| {
                self.workspaces[&ws_num]
                    .tree
                    .first_leaf_under(fid)
                    .and_then(
                        |lid| match &self.workspaces[&ws_num].tree.nodes[&lid].kind {
                            NodeKind::Leaf { window } => Some(window.clone()),
                            _ => None,
                        },
                    )
            });

            let usable = self.workspace_usable_rect(ws_num);
            let float_rect = rec
                .float_rect
                .map(|r| clamp_rect_to_usable(r, usable))
                .unwrap_or_else(|| centered_float_rect(usable));

            self.workspaces
                .get_mut(&ws_num)
                .unwrap()
                .floats
                .push(wid.to_owned());
            let wrec = self.windows.get_mut(wid).unwrap();
            wrec.placement = Placement::Floating { workspace: ws_num };
            wrec.float_rect = Some(float_rect);
            wrec.tiling_anchor = Some(TilingAnchor {
                workspace: ws_num,
                sibling_window,
                axis: parent_axis,
            });
            if self.focused_window.as_deref() == Some(wid) {
                self.selected_node = None;
            }
        } else {
            self.workspaces
                .get_mut(&ws_num)
                .unwrap()
                .floats
                .retain(|w| w != wid);

            let anchor_target = rec.tiling_anchor.as_ref().and_then(|a| {
                if a.workspace != ws_num {
                    return None;
                }
                a.sibling_window.as_ref().and_then(|sw| {
                    match self.windows.get(sw).map(|r| &r.placement) {
                        Some(Placement::Tiled { workspace, node }) if *workspace == ws_num => {
                            Some((*node, a.axis.unwrap_or(Axis::Horizontal)))
                        }
                        _ => None,
                    }
                })
            });

            let nid = self.alloc_node_id();
            if let Some((target, axis)) = anchor_target {
                let mut sub = SplitTree::default();
                sub.insert_root_leaf(nid, wid.to_owned());
                let mut next_id = self.next_node_id;
                let mut alloc = || {
                    let id = NodeId(next_id);
                    next_id += 1;
                    id
                };
                self.workspaces
                    .get_mut(&ws_num)
                    .unwrap()
                    .tree
                    .attach_subtree_beside(target, axis, true, false, sub, &mut alloc)?;
                self.next_node_id = next_id;
            } else if let Some(target) = self.workspaces[&ws_num].tree.first_leaf() {
                let mut sub = SplitTree::default();
                sub.insert_root_leaf(nid, wid.to_owned());
                let mut next_id = self.next_node_id;
                let mut alloc = || {
                    let id = NodeId(next_id);
                    next_id += 1;
                    id
                };
                self.workspaces
                    .get_mut(&ws_num)
                    .unwrap()
                    .tree
                    .attach_subtree_beside(
                        target,
                        Axis::Horizontal,
                        true,
                        false,
                        sub,
                        &mut alloc,
                    )?;
                self.next_node_id = next_id;
            } else {
                self.workspaces
                    .get_mut(&ws_num)
                    .unwrap()
                    .tree
                    .insert_root_leaf(nid, wid.to_owned());
            }

            let wrec = self.windows.get_mut(wid).unwrap();
            wrec.placement = Placement::Tiled {
                workspace: ws_num,
                node: nid,
            };
            if self.focused_window.as_deref() == Some(wid) {
                self.selected_node = Some(nid);
            }
        }
        Ok(true)
    }

    pub fn set_window_fullscreen(&mut self, wid: &str, mode: ToggleMode) -> Result<bool, String> {
        let cur = self
            .windows
            .get(wid)
            .ok_or_else(|| format!("window '{wid}' not found"))?
            .desired_fullscreen;
        if self.windows[wid].is_stashed() {
            return Err(format!("window '{wid}' is stashed"));
        }
        let next = match mode {
            ToggleMode::Toggle => !cur,
            ToggleMode::On => true,
            ToggleMode::Off => false,
        };
        if next == cur {
            return Ok(false);
        }
        if next && let Some(ws_num) = self.windows[wid].workspace() {
            // Clear any other fullscreen window on the same workspace.
            let others: Vec<WindowId> = self
                .windows
                .values()
                .filter(|w| w.workspace() == Some(ws_num) && w.desired_fullscreen && w.id != wid)
                .map(|w| w.id.clone())
                .collect();
            for o in others {
                self.windows.get_mut(&o).unwrap().desired_fullscreen = false;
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
        if !rec.is_floating() {
            return Err("window geometry override is only valid for floating windows".into());
        }
        if rect.width <= 0 || rect.height <= 0 {
            return Err("floating window dimensions must be > 0".into());
        }
        let changed = rec.float_rect != Some(rect);
        rec.float_rect = Some(rect);
        Ok(changed)
    }

    fn floats_op(&mut self, op: FloatsOp) -> bool {
        let Some(ws_num) = self.focused_workspace_num() else {
            return false;
        };
        let has_floats = !self.workspaces[&ws_num].floats.is_empty();
        let do_stash = match op {
            FloatsOp::Toggle => has_floats,
            FloatsOp::Stash => true,
            FloatsOp::Restore => false,
        };

        if do_stash {
            if !has_floats {
                return false;
            }
            let floats = self.workspaces[&ws_num].floats.clone();
            for wid in floats {
                self.stash_window_and_family(&wid);
            }
            self.repair_focus_after_change();
            true
        } else {
            if self.stash.is_empty() {
                return false;
            }
            let usable = self.workspace_usable_rect(ws_num);
            let restored = std::mem::take(&mut self.stash);
            let mut last_restored = None;
            for wid in restored {
                if let Some(rec) = self.windows.get_mut(&wid) {
                    rec.placement = Placement::Floating { workspace: ws_num };
                    let rect = rec
                        .float_rect
                        .map(|r| clamp_rect_to_usable(r, usable))
                        .unwrap_or_else(|| centered_float_rect(usable));
                    rec.float_rect = Some(rect);
                    self.workspaces
                        .get_mut(&ws_num)
                        .unwrap()
                        .floats
                        .push(wid.clone());
                    self.workspaces
                        .get_mut(&ws_num)
                        .unwrap()
                        .focus_history
                        .push(wid.clone());
                    last_restored = Some(wid);
                }
            }
            if let Some(mru) = last_restored {
                self.focus_window_direct(&mru);
            }
            self.prune_empty_workspaces();
            true
        }
    }

    fn stash_window_and_family(&mut self, wid: &str) {
        let Some(rec) = self.windows.get(wid).cloned() else {
            return;
        };
        let mut to_stash = vec![wid.to_owned()];
        if let Some(ws_num) = rec.workspace() {
            for fw in &self.workspaces[&ws_num].floats {
                if fw != wid && self.is_descendant_of(fw, wid) {
                    to_stash.push(fw.clone());
                }
            }
        }
        for target in to_stash {
            let Some(trec) = self.windows.get(&target).cloned() else {
                continue;
            };
            if trec.is_stashed() {
                continue;
            }
            if let Some(ws_num) = trec.workspace()
                && let Some(ws) = self.workspaces.get_mut(&ws_num)
            {
                ws.floats.retain(|w| w != &target);
                ws.focus_history.retain(|w| w != &target);
            }
            let mrec = self.windows.get_mut(&target).unwrap();
            mrec.placement = Placement::Stashed;
            mrec.desired_fullscreen = false;
            if self.focused_window.as_deref() == Some(target.as_str()) {
                self.focused_window = None;
                self.selected_node = None;
            }
            if !self.stash.contains(&target) {
                self.stash.push(target);
            }
        }
    }
}
