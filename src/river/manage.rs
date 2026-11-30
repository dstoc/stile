use std::collections::HashMap;

use serde_json::{Value, json};
use wayland_client::Proxy;
use wayland_client::backend::ObjectId;

use crate::command::{Command, Point, Rect, ResponseEnvelope};
use crate::config::{
    KeyChord, ResolvedKeyBinding, ValidatedConfig, load_and_validate, resolve_config_path,
};
use crate::interaction::{GestureKind, begin_grab, cancel_grab, finish_grab, update_grab};
use crate::protocol::river_window_management_v1::{
    river_seat_v1::Modifiers,
    river_window_v1::{Capabilities, Edges},
};
use crate::river::bindings::{BindingSlot, PendingKeyEvent, escape_chord};
use crate::river::{PendingManageAction, PendingResponse, PointerBindingKind, RiverApp};

impl RiverApp {
    pub fn on_manage_start(&mut self) {
        if let Some(locked) = self.pending_lock_change.take() {
            self.state.locked = locked;
            if locked {
                let cleanups = self.bindings.drain_armed_cleanups(&self.loop_handle);
                self.run_cleanup_bindings(cleanups);
                self.cancel_active_grab();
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
                        .is_some_and(|(_, g)| g.target_window() == wid)
                    {
                        self.cancel_active_grab();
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
            self.layer_shell.remove_output(&oid);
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
            self.state.exclusive_layer_focus = self.layer_shell.remove_seat(&sid);
            let cleanups = self.bindings.remove_seat(&sid, &self.loop_handle);
            self.run_cleanup_bindings(cleanups);
            self.input_ctl.cursor_applied.remove(&sid);
            if let Some(mut seat) = self.seats.remove(&sid) {
                if self.active_grab.as_ref().is_some_and(|(s, _)| s == &sid) {
                    self.cancel_active_grab();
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
            let usable_override = self.layer_shell.non_exclusive_area(&oid);
            let out = self.outputs.get_mut(&oid).unwrap();
            let (x, y) = out.pos.unwrap();
            let (w, h) = out.dims.unwrap();
            let mid = self.next_output_id;
            self.next_output_id += 1;
            let name = out.name.clone().unwrap_or_else(|| format!("OUTPUT-{mid}"));
            out.model_id = Some(mid);
            let full = Rect::new(x, y, w, h);
            let usable = usable_override.unwrap_or(full);
            self.state.add_output(mid, name, full, usable);
        }

        // Sync logical output position/dimensions/non-exclusive area changes.
        for (oid, out) in &self.outputs {
            if let (Some(mid), Some((x, y)), Some((w, h))) = (out.model_id, out.pos, out.dims) {
                let full = Rect::new(x, y, w, h);
                let usable = self.layer_shell.non_exclusive_area(oid).unwrap_or(full);
                if self
                    .state
                    .outputs
                    .get(&mid)
                    .is_some_and(|o| o.full_rect != full || o.usable_rect != usable)
                {
                    self.state.update_output_geometry(mid, full, usable);
                }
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
        let mut added_wids = Vec::with_capacity(new_win_objs.len());
        for oid in &new_win_objs {
            let (wid, app_id, title, parent_obj) = {
                let w = self.windows.get_mut(oid).unwrap();
                (
                    w.model_id.clone().unwrap(),
                    w.pending_app_id.take().flatten(),
                    w.pending_title.take().flatten(),
                    w.pending_parent.take().flatten(),
                )
            };
            let parent_wid = parent_obj.and_then(|p| self.windows.get(&p)?.model_id.clone());
            added_wids.push(wid.clone());
            self.state.add_window(wid, app_id, title, parent_wid);
        }
        let just_adopted = !self.initial_adopted;
        if !self.initial_adopted {
            if !new_win_objs.is_empty() {
                self.had_existing_windows_on_adopt = true;
            }
            if let Some(cp) = self.pending_checkpoint.take() {
                match self.state.restore_checkpoint(cp) {
                    Ok(()) => self.restored_from_restart = true,
                    Err(e) => tracing::warn!("failed to restore restart checkpoint: {e}"),
                }
            }
            self.state.pending_warp = None;
            self.initial_adopted = true;
        } else if !new_win_objs.is_empty() && !self.state.exclusive_layer_focus {
            self.layer_shell.clear_non_exclusive_defer();
        }

        let new_window_warp_candidate = if !just_adopted
            && self.state.config.raw.cursor.warp_on_new_window
            && !self.state.grab_active
            && self.state.pending_warp.is_some()
        {
            self.state
                .focused_window
                .clone()
                .filter(|fw| added_wids.iter().any(|w| w == fw))
        } else {
            None
        };
        if new_window_warp_candidate.is_some() {
            self.warp_ready_for_manage = false;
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
        let mut any_window_interaction = false;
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
                any_window_interaction = true;
                if !self.state.exclusive_layer_focus {
                    self.layer_shell.clear_non_exclusive_defer();
                }
                self.state.handle_window_interaction(&iw);
            }
            if let Some((dx, dy)) = delta
                && let Some((gsid, grab)) = &mut self.active_grab
                && gsid == &sid
                && !update_grab(&mut self.state, grab, dx, dy)
            {
                self.cancel_active_grab();
            }
            if released
                && self
                    .active_grab
                    .as_ref()
                    .is_some_and(|(gsid, _)| gsid == &sid)
                && let Some((gsid, grab)) = self.active_grab.take()
            {
                finish_grab(&mut self.state, grab);
                self.state.grab_active = false;
                if let Some(seat) = self.seats.get(&gsid) {
                    seat.proxy.op_end();
                }
            }
        }

        // River piggybacks prior within-window pointer motion onto this manage cycle; keep the
        // new-window warp unless an explicit window interaction also arrived.
        if let Some(target_wid) = new_window_warp_candidate
            && !any_window_interaction
            && self.state.focused_window.as_deref() == Some(target_wid.as_str())
            && self.state.pending_warp.is_none()
        {
            self.state.schedule_focused_window_warp();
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

        self.process_pending_key_events();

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
                PendingManageAction::KeyRepeat { command, warp } => {
                    if !self.state.locked {
                        let _ = self.dispatch_manage_action(&command, Some(warp), true);
                    }
                }
                PendingManageAction::Ipc {
                    client_id,
                    req_id,
                    command,
                    warp,
                } => {
                    if matches!(command, Command::Exit {}) && !self.state.locked {
                        let cleanups = self.bindings.drain_armed_cleanups(&self.loop_handle);
                        self.run_cleanup_bindings(cleanups);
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
                    } else if let Command::Restart { binary } = command {
                        if self.initiate_restart(client_id, req_id, binary) {
                            return;
                        }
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
            for (sid, seat) in &self.seats {
                if self.layer_shell.seat_defers_focus(sid) {
                    continue;
                }
                if let Some(fp) = &focus_proxy {
                    seat.proxy.focus_window(fp);
                } else {
                    seat.proxy.clear_focus();
                }
            }
        }

        let focused_out_obj = self.state.focused_output.and_then(|mid| {
            self.outputs
                .iter()
                .find(|(_, o)| o.model_id == Some(mid))
                .map(|(oid, _)| oid.clone())
        });
        self.layer_shell
            .sync_default_output(focused_out_obj.as_ref());
        self.reconcile_pointer_bindings();
        let seat_proxies: HashMap<ObjectId, _> = self
            .seats
            .iter()
            .filter(|(_, s)| !s.removed)
            .map(|(id, s)| (id.clone(), s.proxy.clone()))
            .collect();
        self.bindings.reconcile(
            &seat_proxies,
            &self.state.config,
            self.state.locked,
            self.state.passthrough,
            self.active_grab.is_some(),
            &self.qh,
        );

        self.wm.manage_finish();

        if just_adopted && !self.restored_from_restart {
            self.session.run_startup_hooks(
                &self.state.config,
                self.had_existing_windows_on_adopt,
                &mut self.children,
            );
        }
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
            } else if w.shown {
                w.proxy.hide();
                w.shown = false;
            }
        }

        let preview_rect = self
            .active_grab
            .as_ref()
            .and_then(|(_, g)| g.preview_rect());
        if let Some(pv) = &mut self.preview {
            pv.sync_in_render(preview_rect);
        }

        self.wm.render_finish();

        self.state.revision += 1;
        self.flush_pending_responses();

        self.publish_changes();

        if self.state.pending_warp.is_some() {
            self.warp_ready_for_manage = true;
            self.wm.manage_dirty();
        }
    }

    pub(crate) fn flush_pending_responses(&mut self) {
        let rev = self.state.revision;
        let inst = &self.state.instance_id;
        for pr in self.pending_responses.drain(..) {
            let resp = match pr.outcome {
                Ok(val) => ResponseEnvelope::ok(pr.req_id, inst, rev, val),
                Err((code, msg)) => ResponseEnvelope::err(pr.req_id, inst, rev, code, msg),
            };
            self.ipc.send_response(pr.client_id, &resp);
        }
    }

    pub(crate) fn execute_manage_ipc(
        &mut self,
        cmd: &Command,
        warp: Option<bool>,
    ) -> Result<Value, (&'static str, String)> {
        self.dispatch_manage_action(cmd, warp, false)
    }

    fn dispatch_manage_action(
        &mut self,
        cmd: &Command,
        warp: Option<bool>,
        from_keyboard: bool,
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
            Command::Spawn { argv } => self
                .spawn_detached(argv)
                .map(|()| json!({ "changed": true, "spawned": argv }))
                .map_err(|e| ("spawn_failed", e)),
            Command::Reload {} => self.reload_config().map_err(|e| ("invalid_config", e)),
            Command::OutputPower { mode, output } => {
                if output.as_deref() == Some("*") {
                    let globals: Vec<u32> = self.wl_outputs.keys().copied().collect();
                    if globals.is_empty() {
                        return Err(("not_found", "no outputs available".to_owned()));
                    }
                    let mut changed = false;
                    let mut updated = Vec::new();
                    for g in globals {
                        changed |= self
                            .output_ctl
                            .set_power(g, *mode)
                            .map_err(|e| ("unsupported", e))?;
                        if let Some((_, Some(name))) = self.wl_outputs.get(&g) {
                            updated.push(name.clone());
                        }
                    }
                    return Ok(json!({ "changed": changed, "outputs": updated }));
                }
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
            _ => {
                let out = self
                    .state
                    .apply_command(cmd, warp, from_keyboard)
                    .map(|o| o.result)
                    .map_err(|e| ("rejected", e))?;
                if self.state.passthrough {
                    self.bindings.cancel_repeat(&self.loop_handle);
                }
                if !self.state.exclusive_layer_focus && cmd_clears_layer_defer(cmd) {
                    self.layer_shell.clear_non_exclusive_defer();
                }
                Ok(out)
            }
        }
    }

    fn dispatch_keyboard_binding(&mut self, binding: &ResolvedKeyBinding) -> bool {
        if matches!(binding.command, Command::Exit {}) && !self.state.locked {
            let cleanups = self.bindings.drain_armed_cleanups(&self.loop_handle);
            self.run_cleanup_bindings(cleanups);
            self.wm.exit_session();
            self.stopped = true;
            self.loop_signal.stop();
            return true;
        }
        self.dispatch_manage_action(&binding.command, Some(binding.warp), true)
            .is_ok()
    }

    pub(crate) fn cancel_active_grab(&mut self) {
        if let Some((sid, grab)) = self.active_grab.take() {
            cancel_grab(&mut self.state, grab);
            if let Some(seat) = self.seats.get(&sid) {
                seat.proxy.op_end();
            }
        }
        self.state.grab_active = false;
    }

    fn binding_slot_mut(
        &mut self,
        seat_id: &ObjectId,
        chord: &KeyChord,
    ) -> Option<&mut BindingSlot> {
        self.bindings.seats.get_mut(seat_id)?.slots.get_mut(chord)
    }

    fn process_pending_key_events(&mut self) {
        use PendingKeyEvent as K;
        let events = std::mem::take(&mut self.bindings.pending_events);
        let esc = escape_chord();
        for ev in events {
            match ev {
                K::ModifiersUpdate { new_mods } => self.state.active_modifiers = new_mods,
                K::StopRepeat { seat_id, chord } => {
                    self.bindings
                        .cancel_repeat_if_matching(&seat_id, &chord, &self.loop_handle);
                }
                K::Pressed { seat_id, chord } => {
                    if self.state.locked {
                        continue;
                    }
                    if chord == esc && self.active_grab.is_some() {
                        self.cancel_active_grab();
                        if let Some(slot) = self.binding_slot_mut(&seat_id, &chord) {
                            slot.held = true;
                        }
                        continue;
                    }
                    let binding = self
                        .state
                        .config
                        .bindings
                        .get(&chord)
                        .cloned()
                        .unwrap_or_default();
                    if self.state.passthrough && !binding.passthrough {
                        continue;
                    }
                    let mut armed_rel = None;
                    if let Some(pb) = binding.press {
                        let ok = self.dispatch_keyboard_binding(&pb);
                        if let Some(rb) = binding.release
                            && (!rb.cleanup || ok)
                        {
                            armed_rel = Some(rb);
                        }
                        if ok && pb.repeat && !self.state.locked && !self.state.passthrough {
                            self.bindings.start_repeat(
                                seat_id.clone(),
                                chord.clone(),
                                pb.command,
                                pb.warp,
                                &self.state.config,
                                &self.loop_handle,
                            );
                        }
                    } else if let Some(rb) = binding.release
                        && !rb.cleanup
                    {
                        armed_rel = Some(rb);
                    }
                    if let Some(slot) = self.binding_slot_mut(&seat_id, &chord) {
                        slot.held = true;
                        slot.held_release = armed_rel;
                    }
                }
                K::Released { seat_id, chord } => {
                    self.bindings
                        .cancel_repeat_if_matching(&seat_id, &chord, &self.loop_handle);
                    let rel_opt = self.binding_slot_mut(&seat_id, &chord).and_then(|slot| {
                        slot.held = false;
                        slot.held_release.take()
                    });
                    if let Some(rb) = rel_opt
                        && (rb.cleanup
                            || (!self.state.locked
                                && (!self.state.passthrough
                                    || self
                                        .state
                                        .config
                                        .bindings
                                        .get(&chord)
                                        .is_some_and(|b| b.passthrough))))
                    {
                        let _ = self.dispatch_keyboard_binding(&rb);
                    }
                }
            }
        }
    }

    fn reload_config(&mut self) -> Result<Value, String> {
        let new_cfg = match &self.config_path {
            Some(p) => load_and_validate(p)?,
            None => match resolve_config_path(None) {
                Ok(p) if p.exists() => load_and_validate(&p)?,
                _ => ValidatedConfig::default(),
            },
        };
        let ptr_changed = new_cfg.move_binding != self.state.config.move_binding
            || new_cfg.resize_binding != self.state.config.resize_binding;
        if ptr_changed && self.active_grab.is_some() {
            self.cancel_active_grab();
        }
        self.bindings.cancel_repeat(&self.loop_handle);
        self.state.config = new_cfg;
        self.config_gen += 1;
        self.output_ctl.session_overrides.clear();
        if !self.state.config.raw.outputs.is_empty()
            && self.output_ctl.pending_batch.is_none()
            && self.output_ctl.serial.is_some()
        {
            let patches = self.state.config.raw.outputs.clone();
            let _ = self.output_ctl.start_configure(
                patches,
                None,
                false,
                self.caps.xwayland_enabled,
                &self.qh,
            );
        }
        self.input_ctl
            .apply_config(&self.state.config, &self.seats, &self.qh);
        self.session
            .on_reload_success(&self.state.config, &mut self.children);
        Ok(json!({
            "changed": true,
            "reloaded": true,
            "config_generation": self.config_gen,
        }))
    }

    fn reconcile_pointer_bindings(&mut self) {
        let want_chords = (
            self.state.config.move_binding.clone(),
            self.state.config.resize_binding.clone(),
        );
        let want_enabled = !self.state.locked && !self.state.passthrough;
        for seat in self.seats.values_mut() {
            if seat.removed {
                continue;
            }
            if seat.pointer_chords.as_ref() != Some(&want_chords) {
                if let Some(pb) = seat.move_binding.take() {
                    pb.destroy();
                }
                if let Some(pb) = seat.resize_binding.take() {
                    pb.destroy();
                }
                seat.move_binding = Some(seat.proxy.get_pointer_binding(
                    want_chords.0.button,
                    Modifiers::from_bits_truncate(want_chords.0.modifiers),
                    &self.qh,
                    PointerBindingKind::Move,
                ));
                seat.resize_binding = Some(seat.proxy.get_pointer_binding(
                    want_chords.1.button,
                    Modifiers::from_bits_truncate(want_chords.1.modifiers),
                    &self.qh,
                    PointerBindingKind::Resize,
                ));
                seat.pointer_chords = Some(want_chords.clone());
                seat.pointer_enabled = false;
            }
            if seat.pointer_enabled != want_enabled {
                for pb in [&seat.move_binding, &seat.resize_binding]
                    .into_iter()
                    .flatten()
                {
                    if want_enabled {
                        pb.enable();
                    } else {
                        pb.disable();
                    }
                }
                seat.pointer_enabled = want_enabled;
            }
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
            self.active_grab = Some((seat_obj.clone(), grab));
            if let Some(seat) = self.seats.get(&seat_obj) {
                seat.proxy.op_start_pointer();
            }
        }
    }
}

fn cmd_clears_layer_defer(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::Focus { .. }
            | Command::FocusWindow { .. }
            | Command::FocusLayer { .. }
            | Command::Move { .. }
            | Command::Workspace { .. }
            | Command::MoveToWorkspace { .. }
            | Command::WorkspaceMoveToOutput { .. }
            | Command::OutputFocus { .. }
            | Command::OutputsSwapWorkspaces { .. }
            | Command::Floating { .. }
            | Command::Fullscreen { .. }
            | Command::Floats { .. }
            | Command::CursorWarp { .. }
    )
}
