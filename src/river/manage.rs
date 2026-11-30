use serde_json::{Value, json};
use wayland_client::Proxy;
use wayland_client::backend::ObjectId;

use crate::command::{Command, Point, Rect};
use crate::config::{KeyChord, ResolvedKeyBinding};
use crate::interaction::{GestureKind, begin_grab, cancel_grab, finish_grab, update_grab};
use crate::protocol::river_window_management_v1::{
    river_seat_v1::Modifiers,
    river_window_v1::{Capabilities, Edges},
};
use crate::river::bindings::{BindingSlot, LayerFocus, PendingKeyEvent, escape_chord};
use crate::river::{PendingManageAction, PendingResponse, RiverApp};

impl RiverApp {
    pub fn on_manage_start(&mut self) {
        if let Some(locked) = self.pending_lock_change.take() {
            self.state.locked = locked;
            if locked {
                self.drain_armed_cleanups();
                self.cancel_active_grab();
            }
        }

        let closed: Vec<_> = self.windows.extract_if(|_, w| w.closed).collect();
        for (proxy, window) in closed {
            if let Some(wid) = window.model_id {
                self.window_proxies.remove(&wid);
                if self
                    .active_grab
                    .as_ref()
                    .is_some_and(|(_, grab)| grab.target_window() == wid)
                {
                    self.cancel_active_grab();
                }
                self.state.remove_window(&wid);
            }
            if let Some(node) = window.node {
                node.destroy();
            }
            proxy.destroy();
        }
        for (id, output) in self.outputs.extract_if(|_, o| o.removed) {
            if self.default_layer_output.as_ref() == Some(&id) {
                self.default_layer_output = None;
            }
            if let Some(layer) = output.layer {
                layer.destroy();
            }
            if let Some(mid) = output.model_id {
                self.state.remove_output(mid);
            }
            id.destroy();
        }
        let removed: Vec<_> = self
            .seats
            .iter()
            .filter_map(|(id, s)| s.removed.then_some(id.clone()))
            .collect();
        for sid in removed {
            let seat = self.seats.remove(&sid).unwrap();
            self.update_layer_focus();
            if self
                .bindings
                .active_repeat
                .as_ref()
                .is_some_and(|r| r.seat_id == sid)
            {
                self.bindings.cancel_repeat(&self.loop_handle);
            }
            self.run_cleanup_bindings(seat.destroy());
            if self.active_grab.as_ref().is_some_and(|(s, _)| s == &sid) {
                self.cancel_active_grab();
            }
        }
        let mut outputs: Vec<_> = self
            .outputs
            .values_mut()
            .filter_map(|out| {
                let (x, y) = out.pos?;
                let (w, h) = out.dims?;
                Some((out, Rect::new(x, y, w, h)))
            })
            .collect();
        // Adopt new outputs in name order before updating geometry on known outputs.
        outputs.sort_by(|(a, _), (b, _)| {
            a.model_id
                .is_some()
                .cmp(&b.model_id.is_some())
                .then_with(|| {
                    a.name
                        .as_deref()
                        .unwrap_or("")
                        .cmp(b.name.as_deref().unwrap_or(""))
                })
        });
        for (out, full) in outputs {
            let usable = out.usable.unwrap_or(full);
            if let Some(id) = out.model_id {
                self.state.update_output_geometry(id, full, usable);
            } else {
                let id = self.next_output_id;
                self.next_output_id += 1;
                out.model_id = Some(id);
                let name = out.name.clone().unwrap_or_else(|| format!("OUTPUT-{id}"));
                self.state.add_output(id, name, full, usable);
            }
        }

        let mut new_windows: Vec<_> = self
            .windows
            .iter_mut()
            .filter(|(_, w)| w.model_id.is_none())
            .collect();
        new_windows.sort_by(|a, b| {
            a.1.identifier
                .as_deref()
                .unwrap_or("")
                .cmp(b.1.identifier.as_deref().unwrap_or(""))
        });
        let mut added = Vec::with_capacity(new_windows.len());
        for (proxy, window) in new_windows {
            let wid = window.identifier.take().unwrap_or_else(|| {
                let t = self.next_temp_wid;
                self.next_temp_wid += 1;
                format!("tmp-{t}")
            });
            self.window_proxies.insert(wid.clone(), proxy.clone());
            window.model_id = Some(wid.clone());
            added.push((wid, std::mem::take(&mut window.pending)));
        }
        let had_new_windows = !added.is_empty();
        let mut focused_new = None;
        for (wid, meta) in added {
            let parent = meta
                .parent
                .and_then(|p| self.windows.get(&p)?.model_id.clone());
            self.state
                .add_window(wid.clone(), meta.app_id, meta.title, parent);
            if self.state.focused_window.as_ref() == Some(&wid) {
                focused_new = Some(wid);
            }
        }
        let just_adopted = !self.initial_adopted;
        let mut restored = false;
        if just_adopted {
            if let Some(cp) = self.pending_checkpoint.take() {
                match self.state.restore_checkpoint(cp) {
                    Ok(()) => restored = true,
                    Err(e) => tracing::warn!("failed to restore restart checkpoint: {e}"),
                }
            }
            self.state.pending_warp = None;
            self.initial_adopted = true;
        } else if had_new_windows && !self.state.exclusive_layer_focus {
            self.clear_non_exclusive_defer();
        }

        let new_window_warp_candidate = if !just_adopted
            && self.state.config.raw.cursor.warp_on_new_window
            && !self.state.grab_active
            && self.state.pending_warp.is_some()
        {
            focused_new.filter(|w| self.state.focused_window.as_ref() == Some(w))
        } else {
            None
        };
        if new_window_warp_candidate.is_some() {
            self.warp_ready_for_manage = false;
        }

        let mut updates = Vec::new();
        for w in self.windows.values_mut() {
            let Some(wid) = &w.model_id else { continue };
            if let Some(rec) = self.state.windows.get_mut(wid) {
                rec.min_size = w.min_size;
                rec.max_size = w.max_size;
            }
            if w.pending.app_id.is_some() || w.pending.title.is_some() || w.pending.parent.is_some()
            {
                updates.push((wid.clone(), std::mem::take(&mut w.pending)));
            }
        }
        for (wid, meta) in updates {
            let parent = meta
                .parent
                .and_then(|p| self.windows.get(&p)?.model_id.clone());
            self.state
                .update_window_metadata(&wid, meta.app_id, meta.title, parent);
        }
        let seat_ids: Vec<ObjectId> = self.seats.keys().cloned().collect();
        let mut any_window_interaction = false;
        for sid in seat_ids {
            let seat = self.seats.get_mut(&sid).unwrap();
            let events = std::mem::take(&mut seat.pointer_events);
            if events.pointer_changed {
                if events.left_window && seat.entered_window.is_none() {
                    self.state.pointer_left_window();
                }
                if let Some(p) = seat.pointer_pos {
                    let entered_wid = seat
                        .entered_window
                        .as_ref()
                        .and_then(|o| self.windows.get(o)?.model_id.as_deref());
                    self.state.observe_pointer_position(p, entered_wid);
                }
            }
            if let Some(iw_obj) = events.interacted_window
                && let Some(iw) = self.windows.get(&iw_obj).and_then(|w| w.model_id.clone())
            {
                any_window_interaction = true;
                if !self.state.exclusive_layer_focus {
                    self.clear_non_exclusive_defer();
                }
                self.state.handle_window_interaction(&iw);
            }
            if let Some((dx, dy)) = events.op_delta
                && let Some((gsid, grab)) = &mut self.active_grab
                && gsid == &sid
                && !update_grab(&mut self.state, grab, dx, dy)
            {
                self.cancel_active_grab();
            }
            if events.op_released && self.active_grab.as_ref().is_some_and(|(s, _)| s == &sid) {
                self.end_grab(finish_grab);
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

        if let Some((sid, kind)) = self.pending_pointer_press.take()
            && !self.state.passthrough
            && !self.state.locked
            && let Some(seat) = self.seats.get(&sid)
        {
            let target = seat
                .entered_window
                .as_ref()
                .and_then(|p| self.windows.get(p)?.model_id.clone())
                .or_else(|| self.state.focused_window.clone());
            if let Some(id) = target {
                self.start_pointer_grab(sid, &id, kind, None);
            }
        }

        self.process_pending_key_events();

        let actions = std::mem::take(&mut self.pending_actions);
        for act in actions {
            match act {
                PendingManageAction::Fullscreen(window, mode) => {
                    if !self.state.locked {
                        let _ = self.state.set_window_fullscreen(&window, mode);
                    }
                }
                PendingManageAction::StartGrab {
                    seat_obj,
                    window,
                    kind,
                    edges,
                } => {
                    self.start_pointer_grab(seat_obj, &window, kind, edges);
                }
                PendingManageAction::KeyRepeat { command, warp } => {
                    if !self.state.locked {
                        let _ = self.dispatch_manage_action(&command, Some(warp), true);
                    }
                }
                PendingManageAction::Ipc(req) => {
                    let client_id = req.client_id;
                    let req_id = req.request.id;
                    let command = req.request.command;
                    if matches!(command, Command::Exit {}) && !self.state.locked {
                        self.drain_armed_cleanups();
                        self.reply(
                            client_id,
                            req_id,
                            Ok(json!({ "changed": true, "exiting": true })),
                        );
                        self.wm.exit_session();
                        self.stopped = true;
                        self.loop_signal.stop();
                    } else if let Command::Restart { binary } = command {
                        if self.initiate_restart(client_id, req_id, binary) {
                            return;
                        }
                    } else {
                        let outcome =
                            self.dispatch_manage_action(&command, req.request.warp, false);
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
            let Some(proxy) = self.window_proxies.get(&pres.window) else {
                continue;
            };
            let target = pres.native_fullscreen_output.and_then(|id| {
                self.outputs
                    .iter()
                    .find(|(_, o)| o.model_id == Some(id))
                    .map(|(proxy, _)| proxy)
            });
            let w = self.windows.get_mut(proxy).unwrap();
            if w.last_tiled_edges.is_none() {
                proxy.use_ssd();
                proxy.set_capabilities(Capabilities::Fullscreen);
            }
            if w.last_tiled_edges != Some(pres.tiled_edges) {
                proxy.set_tiled(if pres.tiled_edges {
                    Edges::Top | Edges::Bottom | Edges::Left | Edges::Right
                } else {
                    Edges::None
                });
                w.last_tiled_edges = Some(pres.tiled_edges);
            }
            if w.last_inform_fs != Some(pres.inform_fullscreen) {
                if pres.inform_fullscreen {
                    proxy.inform_fullscreen();
                } else {
                    proxy.inform_not_fullscreen();
                }
                w.last_inform_fs = Some(pres.inform_fullscreen);
            }

            let leaving_fullscreen = target.is_none() && w.last_native_fs.is_some();
            if w.last_native_fs.as_ref() != target {
                if let Some(out) = target {
                    proxy.fullscreen(out);
                } else {
                    proxy.exit_fullscreen();
                }
                w.last_native_fs = target.cloned();
            }
            let dims = (pres.rect.width.max(1), pres.rect.height.max(1));
            if leaving_fullscreen
                || (w.last_native_fs.is_none() && pres.visible && w.last_proposed != Some(dims))
            {
                proxy.propose_dimensions(dims.0, dims.1);
                w.last_proposed = Some(dims);
            }
            if leaving_fullscreen {
                w.node
                    .get_or_insert_with(|| proxy.get_node(&self.qh, ()))
                    .set_position(pres.rect.x, pres.rect.y);
            }
        }

        if !self.state.exclusive_layer_focus {
            let focus_proxy = plan
                .focused_window
                .as_ref()
                .and_then(|wid| self.window_proxies.get(wid));
            for seat in self.seats.values() {
                if seat.layer_focus != LayerFocus::None {
                    continue;
                }
                if let Some(fp) = focus_proxy {
                    seat.proxy.focus_window(fp);
                } else {
                    seat.proxy.clear_focus();
                }
            }
        }

        if let Some(id) = self.state.focused_output
            && let Some((proxy, out)) = self.outputs.iter().find(|(_, o)| o.model_id == Some(id))
            && let Some(layer) = &out.layer
            && self.default_layer_output.as_ref() != Some(proxy)
        {
            layer.set_default();
            self.default_layer_output = Some(proxy.clone());
        }
        self.reconcile_pointer_bindings();
        self.bindings.reconcile(
            &mut self.seats,
            &self.state.config,
            self.state.locked,
            self.state.passthrough,
            self.active_grab.is_some(),
            &self.qh,
        );

        self.wm.manage_finish();

        if just_adopted && !restored {
            self.session.run_hooks(&self.state.config, !had_new_windows);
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
            let Some(proxy) = self.window_proxies.get(&pres.window) else {
                continue;
            };
            let w = self.windows.get_mut(proxy).unwrap();
            let node = w.node.get_or_insert_with(|| proxy.get_node(&self.qh, ()));
            if pres.visible {
                if w.hidden {
                    proxy.show();
                    w.hidden = false;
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
                        Some(c) => proxy.set_clip_box(c.x, c.y, c.width, c.height),
                        None => proxy.set_clip_box(0, 0, 0, 0),
                    }
                    w.last_clip = want_clip;
                }
            } else if !w.hidden {
                proxy.hide();
                w.hidden = true;
            }
        }

        let preview_rect = self
            .active_grab
            .as_ref()
            .and_then(|(_, g)| g.preview_rect());
        self.preview.sync_in_render(preview_rect);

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
        for pr in std::mem::take(&mut self.pending_responses) {
            self.reply(pr.client_id, pr.req_id, pr.outcome);
        }
    }

    pub(super) fn dispatch_manage_action(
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
                let window = self
                    .window_proxies
                    .get(&target)
                    .ok_or(("not_found", format!("window '{target}' not found")))?;
                window.close();
                Ok(json!({ "changed": true, "closed_requested": target }))
            }
            Command::Spawn { argv } => self
                .session
                .spawn(argv, &self.state.config)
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
                    self.clear_non_exclusive_defer();
                }
                Ok(out)
            }
        }
    }

    fn dispatch_keyboard_binding(&mut self, binding: &ResolvedKeyBinding) -> bool {
        if matches!(binding.command, Command::Exit {}) && !self.state.locked {
            self.drain_armed_cleanups();
            self.wm.exit_session();
            self.stopped = true;
            self.loop_signal.stop();
            return true;
        }
        self.dispatch_manage_action(&binding.command, Some(binding.warp), true)
            .is_ok()
    }

    pub(crate) fn cancel_active_grab(&mut self) {
        self.end_grab(cancel_grab);
    }

    fn end_grab<R>(
        &mut self,
        finish: fn(&mut crate::model::DesktopState, crate::interaction::ActiveGrab) -> R,
    ) {
        if let Some((sid, grab)) = self.active_grab.take() {
            finish(&mut self.state, grab);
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
        self.seats.get_mut(seat_id)?.slots.get_mut(chord)
    }

    fn process_pending_key_events(&mut self) {
        use PendingKeyEvent as K;
        let events = std::mem::take(&mut self.bindings.pending_events);
        let esc = escape_chord();
        for ev in events {
            let (seat_id, chord, event) = match ev {
                K::ModifiersUpdate(mods) => {
                    self.state.active_modifiers = mods;
                    continue;
                }
                K::Binding((sid, chord), event) => (sid, chord, event),
            };
            use crate::protocol::river_xkb_bindings_v1::river_xkb_binding_v1::Event;
            match event {
                Event::StopRepeat => {
                    self.bindings
                        .cancel_repeat_if_matching(&seat_id, &chord, &self.loop_handle);
                }
                Event::Pressed => {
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
                    let pressed = binding
                        .press
                        .as_ref()
                        .is_some_and(|pb| self.dispatch_keyboard_binding(pb));
                    if pressed
                        && !self.state.locked
                        && !self.state.passthrough
                        && let Some(pb) = binding.press.filter(|b| b.repeat)
                    {
                        self.start_repeat(seat_id.clone(), chord.clone(), pb);
                    }
                    if let Some(slot) = self.binding_slot_mut(&seat_id, &chord) {
                        slot.held = true;
                        slot.held_release = binding.release.filter(|b| !b.cleanup || pressed);
                    }
                }
                Event::Released => {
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
        let new_cfg = Self::load_config(&self.config_path)?;
        let ptr_changed = new_cfg.move_binding != self.state.config.move_binding
            || new_cfg.resize_binding != self.state.config.resize_binding;
        if ptr_changed && self.active_grab.is_some() {
            self.cancel_active_grab();
        }
        self.bindings.cancel_repeat(&self.loop_handle);
        self.state.config = new_cfg;
        self.config_gen += 1;
        self.output_ctl.session_overrides.clear();
        if let Some(batch) = &mut self.output_ctl.pending_batch {
            batch.record_overrides = false;
        }
        self.output_ctl.defaults_pending = !self.state.config.raw.outputs.is_empty();
        self.apply_output_defaults();
        self.input_ctl
            .apply_config(&self.state.config, &mut self.seats, &self.qh);
        self.session.run_hooks(&self.state.config, false);
        Ok(json!({
            "changed": true,
            "reloaded": true,
            "config_generation": self.config_gen,
        }))
    }

    fn reconcile_pointer_bindings(&mut self) {
        let cfg = &self.state.config;
        let desired = [
            (&cfg.move_binding, GestureKind::Move),
            (&cfg.resize_binding, GestureKind::Resize),
        ];
        let enabled = !self.state.locked && !self.state.passthrough;
        for seat in self.seats.values_mut().filter(|seat| !seat.removed) {
            if !seat
                .pointer_bindings
                .iter()
                .map(|(chord, _)| chord)
                .eq(desired.iter().map(|(chord, _)| *chord))
            {
                for (_, binding) in seat.pointer_bindings.drain(..) {
                    binding.destroy();
                }
                for (chord, kind) in desired {
                    let binding = seat.proxy.get_pointer_binding(
                        chord.button,
                        Modifiers::from_bits_truncate(chord.modifiers),
                        &self.qh,
                        (seat.proxy.id(), kind),
                    );
                    seat.pointer_bindings.push((chord.clone(), binding));
                }
                seat.pointer_enabled = false;
            }
            if seat.pointer_enabled != enabled {
                for (_, binding) in &seat.pointer_bindings {
                    if enabled {
                        binding.enable();
                    } else {
                        binding.disable();
                    }
                }
                seat.pointer_enabled = enabled;
            }
        }
    }

    fn start_pointer_grab(
        &mut self,
        seat_obj: ObjectId,
        wid: &str,
        kind: GestureKind,
        edges: Option<(bool, bool, bool, bool)>,
    ) {
        let Some(seat) = self.seats.get(&seat_obj) else {
            return;
        };
        let ptr = seat.pointer_pos.unwrap_or(Point { x: 0, y: 0 });
        if self.active_grab.is_none()
            && let Some(grab) = begin_grab(&self.state, wid, kind, ptr, edges)
        {
            self.state.handle_window_interaction(wid);
            self.state.grab_active = true;
            self.active_grab = Some((seat_obj, grab));
            seat.proxy.op_start_pointer();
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
