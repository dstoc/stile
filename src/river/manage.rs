use serde_json::{Value, json};
use wayland_client::Proxy;
use wayland_client::backend::ObjectId;

use crate::command::{Command, Point, Rect, ResponseEnvelope};
use crate::interaction::{GestureKind, begin_grab, cancel_grab, finish_grab, update_grab};
use crate::protocol::river_window_management_v1::{
    river_seat_v1::Modifiers,
    river_window_v1::{Capabilities, Edges},
};
use crate::river::{PendingManageAction, PendingResponse, PointerBindingKind, RiverApp};

impl RiverApp {
    pub fn on_manage_start(&mut self) {
        if let Some(locked) = self.pending_lock_change.take() {
            self.state.locked = locked;
            if locked && let Some(grab) = self.active_grab.take() {
                cancel_grab(&mut self.state, grab);
                self.end_active_pointer_ops();
            }
        }

        let closed_ids: Vec<ObjectId> = self
            .windows
            .iter()
            .filter(|(_, w)| w.closed)
            .map(|(id, _)| id.clone())
            .collect();
        for oid in closed_ids {
            if let Some(entry) = self.windows.remove(&oid) {
                if let Some(wid) = entry.model_id {
                    if self
                        .active_grab
                        .as_ref()
                        .is_some_and(|g| g.target_window() == wid)
                        && let Some(grab) = self.active_grab.take()
                    {
                        cancel_grab(&mut self.state, grab);
                        self.end_active_pointer_ops();
                    }
                    self.state.remove_window(&wid);
                }
                if let Some(n) = entry.node {
                    n.destroy();
                }
                entry.proxy.destroy();
            }
        }

        let removed_outputs: Vec<ObjectId> = self
            .outputs
            .iter()
            .filter(|(_, o)| o.removed)
            .map(|(id, _)| id.clone())
            .collect();
        for oid in removed_outputs {
            if let Some(out) = self.outputs.remove(&oid) {
                if let Some(mid) = out.model_id {
                    self.state.remove_output(mid);
                }
                out.proxy.destroy();
            }
        }

        let removed_seats: Vec<ObjectId> = self
            .seats
            .iter()
            .filter(|(_, s)| s.removed)
            .map(|(id, _)| id.clone())
            .collect();
        for sid in removed_seats {
            if let Some(mut seat) = self.seats.remove(&sid) {
                if seat.op_active {
                    if let Some(grab) = self.active_grab.take() {
                        cancel_grab(&mut self.state, grab);
                    }
                    seat.op_active = false;
                }
                if let Some(pb) = seat.move_binding.take() {
                    pb.destroy();
                }
                if let Some(pb) = seat.resize_binding.take() {
                    pb.destroy();
                }
                seat.proxy.destroy();
            }
        }

        let mut new_outputs: Vec<ObjectId> = self
            .outputs
            .iter()
            .filter(|(_, o)| o.model_id.is_none() && o.pos.is_some() && o.dims.is_some())
            .map(|(id, _)| id.clone())
            .collect();
        new_outputs.sort_by(|a, b| {
            let na = self.outputs[a].name.as_deref().unwrap_or("");
            let nb = self.outputs[b].name.as_deref().unwrap_or("");
            na.cmp(nb)
        });
        for oid in new_outputs {
            let out = self.outputs.get_mut(&oid).unwrap();
            let (x, y) = out.pos.unwrap();
            let (w, h) = out.dims.unwrap();
            let mid = self.next_output_id;
            self.next_output_id += 1;
            let name = out.name.clone().unwrap_or_else(|| format!("OUTPUT-{mid}"));
            out.model_id = Some(mid);
            let rect = Rect::new(x, y, w, h);
            self.state.add_output(mid, name, rect, rect);
        }

        // Sync logical output position/dimensions changes after output configuration.
        for out in self.outputs.values() {
            if let (Some(mid), Some((x, y)), Some((w, h))) = (out.model_id, out.pos, out.dims) {
                let r = Rect::new(x, y, w, h);
                if self
                    .state
                    .outputs
                    .get(&mid)
                    .is_some_and(|o| o.full_rect != r)
                {
                    self.state.update_output_geometry(mid, r, r);
                }
            }
        }

        let seat_ids: Vec<ObjectId> = self.seats.keys().cloned().collect();
        for sid in seat_ids {
            if !self.seats[&sid].bindings_configured {
                let mv_cfg = self.state.config.move_binding.clone();
                let rs_cfg = self.state.config.resize_binding.clone();
                let seat_proxy = self.seats[&sid].proxy.clone();
                let mv = seat_proxy.get_pointer_binding(
                    mv_cfg.button,
                    Modifiers::from_bits_truncate(mv_cfg.modifiers),
                    &self.qh,
                    PointerBindingKind::Move,
                );
                let rs = seat_proxy.get_pointer_binding(
                    rs_cfg.button,
                    Modifiers::from_bits_truncate(rs_cfg.modifiers),
                    &self.qh,
                    PointerBindingKind::Resize,
                );
                mv.enable();
                rs.enable();
                let seat = self.seats.get_mut(&sid).unwrap();
                seat.move_binding = Some(mv);
                seat.resize_binding = Some(rs);
                seat.bindings_configured = true;
            }
        }

        let mut new_win_objs: Vec<ObjectId> = self
            .windows
            .iter()
            .filter(|(_, w)| !w.registered)
            .map(|(id, _)| id.clone())
            .collect();
        new_win_objs.sort_by(|a, b| {
            let ia = self.windows[a].identifier.as_deref().unwrap_or("");
            let ib = self.windows[b].identifier.as_deref().unwrap_or("");
            ia.cmp(ib)
        });
        for oid in &new_win_objs {
            let wid = self.windows[oid].identifier.clone().unwrap_or_else(|| {
                let t = self.next_temp_wid;
                self.next_temp_wid += 1;
                format!("tmp-{t}")
            });
            let w = self.windows.get_mut(oid).unwrap();
            w.model_id = Some(wid);
            w.registered = true;
        }
        for oid in new_win_objs {
            let (wid, app_id, title, parent_obj) = {
                let w = self.windows.get_mut(&oid).unwrap();
                (
                    w.model_id.clone().unwrap(),
                    w.pending_app_id.take().flatten(),
                    w.pending_title.take().flatten(),
                    w.pending_parent.take().flatten(),
                )
            };
            let parent_wid = parent_obj.and_then(|p| self.windows.get(&p)?.model_id.clone());
            self.state.add_window(wid, app_id, title, parent_wid);
        }
        if !self.initial_adopted {
            self.initial_adopted = true;
        }

        let existing_objs: Vec<ObjectId> = self
            .windows
            .iter()
            .filter(|(_, w)| w.registered)
            .map(|(id, _)| id.clone())
            .collect();
        for oid in existing_objs {
            let (wid, app_id, title, parent_obj, mins, maxs) = {
                let w = self.windows.get_mut(&oid).unwrap();
                (
                    w.model_id.clone().unwrap(),
                    w.pending_app_id.take().flatten(),
                    w.pending_title.take().flatten(),
                    w.pending_parent.take().flatten(),
                    w.min_size,
                    w.max_size,
                )
            };
            if let Some(rec) = self.state.windows.get_mut(&wid) {
                rec.min_size = mins;
                rec.max_size = maxs;
            }
            let parent_wid = parent_obj.and_then(|p| self.windows.get(&p)?.model_id.clone());
            if app_id.is_some() || title.is_some() || parent_wid.is_some() {
                self.state
                    .update_window_metadata(&wid, app_id, title, parent_wid);
            }
        }

        let seat_ids: Vec<ObjectId> = self.seats.keys().cloned().collect();
        for sid in seat_ids {
            let (pos, entered_obj, left, changed, interacted, delta, released) = {
                let s = self.seats.get_mut(&sid).unwrap();
                (
                    s.pointer_pos,
                    s.entered_window.clone(),
                    std::mem::take(&mut s.left_window),
                    std::mem::take(&mut s.pointer_changed),
                    s.interacted_window.take(),
                    s.op_delta.take(),
                    std::mem::take(&mut s.op_released),
                )
            };
            if changed {
                if left && entered_obj.is_none() {
                    self.state.pointer_left_window();
                }
                if let Some(p) = pos {
                    let entered_wid =
                        entered_obj.and_then(|o| self.windows.get(&o)?.model_id.as_deref());
                    self.state.observe_pointer_position(p, entered_wid);
                }
            }
            if let Some(iw_obj) = interacted
                && let Some(iw) = self.windows.get(&iw_obj).and_then(|w| w.model_id.clone())
            {
                self.state.handle_window_interaction(&iw);
            }
            if let Some((dx, dy)) = delta
                && let Some(grab) = &mut self.active_grab
                && !update_grab(&mut self.state, grab, dx, dy)
            {
                let g = self.active_grab.take().unwrap();
                cancel_grab(&mut self.state, g);
                self.end_active_pointer_ops();
            }
            if released && let Some(grab) = self.active_grab.take() {
                finish_grab(&mut self.state, grab);
                self.state.grab_active = false;
                self.end_active_pointer_ops();
            }
        }

        if let Some(kind) = self.pending_pointer_press.take()
            && self.active_grab.is_none()
            && !self.state.passthrough
            && !self.state.locked
            && let Some(sid) = self.seats.keys().next().cloned()
        {
            let ptr = self.seats[&sid].pointer_pos.unwrap_or(Point { x: 0, y: 0 });
            let target_wid = self.seats[&sid]
                .entered_window
                .as_ref()
                .and_then(|o| self.windows.get(o)?.model_id.clone())
                .or_else(|| self.state.focused_window.clone());
            if let Some(wid) = target_wid {
                let gk = match kind {
                    PointerBindingKind::Move => GestureKind::Move,
                    PointerBindingKind::Resize => GestureKind::Resize,
                };
                self.start_pointer_grab(sid, &wid, gk, ptr, None);
            }
        }

        let actions = std::mem::take(&mut self.pending_actions);
        for act in actions {
            match act {
                PendingManageAction::WindowCmd {
                    window,
                    mode,
                    fullscreen,
                } => {
                    if fullscreen && !self.state.locked {
                        let _ = self.state.set_window_fullscreen(&window, mode);
                    }
                }
                PendingManageAction::StartGrab {
                    seat_obj,
                    window,
                    kind,
                    edges,
                } => {
                    if self.active_grab.is_none() && self.seats.contains_key(&seat_obj) {
                        let ptr = self.seats[&seat_obj]
                            .pointer_pos
                            .unwrap_or(Point { x: 0, y: 0 });
                        self.start_pointer_grab(seat_obj, &window, kind, ptr, edges);
                    }
                }
                PendingManageAction::Ipc {
                    client_id,
                    req_id,
                    command,
                    warp,
                } => {
                    if matches!(command, Command::Exit {}) && !self.state.locked {
                        let resp = ResponseEnvelope::ok(
                            req_id,
                            &self.state.instance_id,
                            self.state.revision,
                            json!({ "changed": true, "exiting": true }),
                        );
                        self.ipc.send_response(client_id, &resp);
                        self.wm.exit_session();
                        self.stopped = true;
                        self.loop_signal.stop();
                    } else {
                        let outcome = self.execute_manage_ipc(&command, warp);
                        self.pending_responses.push(PendingResponse {
                            client_id,
                            req_id,
                            outcome,
                        });
                    }
                }
            }
        }

        if self.warp_ready_for_manage {
            self.warp_ready_for_manage = false;
            if let Some(pt) = self.state.take_ready_warp_target() {
                for seat in self.seats.values() {
                    seat.proxy.pointer_warp(pt.x, pt.y);
                }
            }
        }

        let plan = self.state.compute_frame_plan();
        for pres in &plan.windows {
            let Some(oid) = self.find_window_obj(&pres.window) else {
                continue;
            };
            let fs_out_proxy = pres
                .native_fullscreen_output
                .and_then(|mid| self.outputs.values().find(|o| o.model_id == Some(mid)))
                .map(|o| (o.proxy.id(), o.proxy.clone()));

            let w = self.windows.get_mut(&oid).unwrap();
            if !w.initialized {
                w.proxy.use_ssd();
                w.proxy.set_capabilities(Capabilities::Fullscreen);
                w.initialized = true;
            }
            if w.last_tiled_edges != Some(pres.tiled_edges) {
                w.proxy.set_tiled(if pres.tiled_edges {
                    Edges::Top | Edges::Bottom | Edges::Left | Edges::Right
                } else {
                    Edges::None
                });
                w.last_tiled_edges = Some(pres.tiled_edges);
            }
            if w.last_inform_fs != Some(pres.inform_fullscreen) {
                if pres.inform_fullscreen {
                    w.proxy.inform_fullscreen();
                } else {
                    w.proxy.inform_not_fullscreen();
                }
                w.last_inform_fs = Some(pres.inform_fullscreen);
            }

            let target_fs_oid = fs_out_proxy.as_ref().map(|(id, _)| id.clone());
            if w.last_native_fs != target_fs_oid {
                if let Some((_, out_proxy)) = &fs_out_proxy {
                    w.proxy.fullscreen(out_proxy);
                } else {
                    w.proxy.exit_fullscreen();
                    w.proxy
                        .propose_dimensions(pres.rect.width.max(1), pres.rect.height.max(1));
                    w.last_proposed = Some((pres.rect.width.max(1), pres.rect.height.max(1)));
                    let node = w.node.get_or_insert_with(|| w.proxy.get_node(&self.qh, ()));
                    node.set_position(pres.rect.x, pres.rect.y);
                }
                w.last_native_fs = target_fs_oid;
            } else if target_fs_oid.is_none() && pres.visible {
                let dims = (pres.rect.width.max(1), pres.rect.height.max(1));
                if w.last_proposed != Some(dims) {
                    w.proxy.propose_dimensions(dims.0, dims.1);
                    w.last_proposed = Some(dims);
                }
            }
        }

        if !self.state.exclusive_layer_focus {
            let focus_proxy = plan
                .focused_window
                .as_ref()
                .and_then(|wid| self.find_window_obj(wid))
                .map(|oid| self.windows[&oid].proxy.clone());
            for seat in self.seats.values() {
                if let Some(fp) = &focus_proxy {
                    seat.proxy.focus_window(fp);
                } else {
                    seat.proxy.clear_focus();
                }
            }
        }

        self.wm.manage_finish();
    }

    pub fn on_render_start(&mut self) {
        for w in self.windows.values() {
            if let (Some(wid), Some(dims)) = (&w.model_id, w.observed_dimensions)
                && let Some(rec) = self.state.windows.get_mut(wid)
            {
                rec.observed_dimensions = Some(dims);
            }
        }

        let plan = self.state.compute_frame_plan();
        for pres in &plan.windows {
            let Some(oid) = self.find_window_obj(&pres.window) else {
                continue;
            };
            let w = self.windows.get_mut(&oid).unwrap();
            let node = w.node.get_or_insert_with(|| w.proxy.get_node(&self.qh, ()));
            if pres.visible {
                if !w.shown {
                    w.proxy.show();
                    w.shown = true;
                }
                node.set_position(pres.rect.x, pres.rect.y);
                node.place_top();
                let oversized = pres.tiled_edges
                    && w.observed_dimensions
                        .is_some_and(|(ow, oh)| ow > pres.rect.width || oh > pres.rect.height);
                let want_clip = oversized.then_some(Rect::new(
                    0,
                    0,
                    pres.rect.width.max(1),
                    pres.rect.height.max(1),
                ));
                if w.last_clip != want_clip {
                    match want_clip {
                        Some(c) => w.proxy.set_clip_box(c.x, c.y, c.width, c.height),
                        None => w.proxy.set_clip_box(0, 0, 0, 0),
                    }
                    w.last_clip = want_clip;
                }
                w.last_rect = Some(pres.rect);
            } else if w.shown {
                w.proxy.hide();
                w.shown = false;
            }
        }

        let preview_rect = self.active_grab.as_ref().and_then(|g| g.preview_rect());
        if let Some(pv) = &mut self.preview {
            pv.sync_in_render(preview_rect);
        }

        self.wm.render_finish();

        self.state.revision += 1;
        let rev = self.state.revision;
        let inst = self.state.instance_id.clone();

        for pr in self.pending_responses.drain(..) {
            let resp = match pr.outcome {
                Ok(val) => ResponseEnvelope::ok(pr.req_id, &inst, rev, val),
                Err((code, msg)) => ResponseEnvelope::err(pr.req_id, &inst, rev, code, msg),
            };
            self.ipc.send_response(pr.client_id, &resp);
        }

        self.publish_changes();

        if self.state.pending_warp.is_some() {
            self.warp_ready_for_manage = true;
            self.wm.manage_dirty();
        }
    }

    fn execute_manage_ipc(
        &mut self,
        cmd: &Command,
        warp: Option<bool>,
    ) -> Result<Value, (&'static str, String)> {
        if self.state.locked && !cmd.is_allowed_when_locked() {
            return Err(("locked", "session is locked".into()));
        }
        match cmd {
            Command::Close { window } => {
                let target = window
                    .clone()
                    .or_else(|| self.state.focused_window.clone())
                    .ok_or(("not_found", "no target window to close".to_owned()))?;
                let oid = self
                    .find_window_obj(&target)
                    .ok_or(("not_found", format!("window '{target}' not found")))?;
                self.windows[&oid].proxy.close();
                Ok(json!({ "changed": true, "closed_requested": target }))
            }
            Command::OutputPower { mode, output } => {
                let target_name = match output {
                    Some(n) => n.clone(),
                    None => self
                        .state
                        .focused_output
                        .and_then(|oid| self.state.outputs.get(&oid))
                        .map(|o| o.name.clone())
                        .ok_or(("not_found", "no focused output".to_owned()))?,
                };
                let wl_global = self
                    .wl_outputs
                    .iter()
                    .find(|(_, (_, n))| n.as_deref() == Some(target_name.as_str()))
                    .map(|(&g, _)| g)
                    .ok_or(("not_found", format!("output '{target_name}' not found")))?;
                let changed = self
                    .output_ctl
                    .set_power(wl_global, *mode)
                    .map_err(|e| ("unsupported", e))?;
                Ok(json!({ "changed": changed, "output": target_name }))
            }
            _ => self
                .state
                .apply_command(cmd, warp, false)
                .map(|o| o.result)
                .map_err(|e| ("rejected", e)),
        }
    }

    fn start_pointer_grab(
        &mut self,
        seat_obj: ObjectId,
        wid: &str,
        kind: GestureKind,
        ptr: Point,
        edges: Option<(bool, bool, bool, bool)>,
    ) {
        if let Some(grab) = begin_grab(&self.state, wid, kind, ptr, edges) {
            self.state.handle_window_interaction(wid);
            self.state.grab_active = true;
            self.active_grab = Some(grab);
            if let Some(seat) = self.seats.get_mut(&seat_obj) {
                seat.proxy.op_start_pointer();
                seat.op_active = true;
            }
        }
    }

    fn end_active_pointer_ops(&mut self) {
        for seat in self.seats.values_mut() {
            if seat.op_active {
                seat.proxy.op_end();
                seat.op_active = false;
            }
        }
    }
}
