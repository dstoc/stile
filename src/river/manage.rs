use serde_json::{Value, json};

use crate::command::{Command, Point, Rect, ToggleMode};
use crate::config::ResolvedKeyBinding;
use crate::interaction::{GestureKind, begin_grab, cancel_grab, finish_grab, update_grab};
use crate::protocol::river_window_management_v1::{
    river_seat_v1::{Modifiers, RiverSeatV1},
    river_window_v1::{Capabilities, Edges, Event as WindowEvent},
};
use crate::river::bindings::{BindingId, BindingSlot, LayerFocus, PendingKeyEvent, escape_chord};
use crate::river::{PendingManageAction, RiverApp};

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
                .is_some_and(|((seat, _), _)| seat == &sid)
            {
                self.cancel_repeat();
            }
            self.run_cleanup_bindings(seat.destroy(&sid));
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
        fn adoption_order(out: &crate::river::OutputProxyEntry) -> (bool, &str) {
            (
                out.model_id.is_some(),
                out.name.as_deref().unwrap_or_default(),
            )
        }
        outputs.sort_by(|(a, _), (b, _)| adoption_order(a).cmp(&adoption_order(b)));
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
        new_windows.sort_by(|(_, a), (_, b)| {
            a.identifier
                .as_deref()
                .unwrap_or_default()
                .cmp(b.identifier.as_deref().unwrap_or_default())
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
        let seat_ids: Vec<RiverSeatV1> = self.seats.keys().cloned().collect();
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
                PendingManageAction::Window(window, event) => match event {
                    WindowEvent::FullscreenRequested { .. }
                    | WindowEvent::ExitFullscreenRequested
                        if !self.state.locked =>
                    {
                        let mode = if matches!(event, WindowEvent::ExitFullscreenRequested) {
                            ToggleMode::Off
                        } else {
                            ToggleMode::On
                        };
                        let _ = self.state.set_window_fullscreen(&window, mode);
                    }
                    WindowEvent::PointerMoveRequested { seat } => {
                        self.start_pointer_grab(seat, &window, GestureKind::Move, None)
                    }
                    WindowEvent::PointerResizeRequested { seat, edges } => {
                        let bits = u32::from(edges);
                        let sides = (bits & 4 != 0, bits & 8 != 0, bits & 1 != 0, bits & 2 != 0);
                        self.start_pointer_grab(seat, &window, GestureKind::Resize, Some(sides));
                    }
                    _ => {}
                },
                PendingManageAction::KeyRepeat(binding) => {
                    if !self.state.locked {
                        let _ =
                            self.dispatch_manage_action(&binding.command, Some(binding.warp), true);
                    }
                }
                PendingManageAction::Ipc(to, command, warp) => {
                    if matches!(command, Command::Exit {}) && !self.state.locked {
                        self.drain_armed_cleanups();
                        self.reply(to, Ok(json!({ "changed": true, "exiting": true })));
                        self.wm.exit_session();
                        self.stopped = true;
                    } else if let Command::Restart { binary } = command {
                        let result = self.prepare_restart(binary);
                        let ready = result.is_ok();
                        self.reply(to, result);
                        if ready {
                            self.wm.stop();
                            return;
                        }
                    } else {
                        let outcome = self.dispatch_manage_action(&command, warp, false);
                        self.pending_responses.push((to, outcome));
                    }
                }
            }
        }

        if self.warp_ready_for_manage {
            self.warp_ready_for_manage = false;
            if let Some(pt) = self.state.take_ready_warp_target() {
                for seat in self.seats.keys() {
                    seat.pointer_warp(pt.x, pt.y);
                }
            }
        }

        let plan = self.state.compute_frame_plan();
        // A render-only sequence can update client dimensions, while layout and stacking
        // stay fixed until the next manage sequence.
        self.render_order.clear();
        self.render_order
            .extend(plan.windows.into_iter().filter_map(|pres| {
                let proxy = self.window_proxies.get(&pres.window)?;
                Some((proxy.clone(), pres))
            }));
        for (proxy, pres) in &self.render_order {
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
            for (proxy, seat) in &self.seats {
                if seat.layer_focus != LayerFocus::None {
                    continue;
                }
                if let Some(fp) = focus_proxy {
                    proxy.focus_window(fp);
                } else {
                    proxy.clear_focus();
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
        self.reconcile_keys();

        self.wm.manage_finish();

        if just_adopted && !restored {
            self.session.run_hooks(&self.state.config, !had_new_windows);
        }
    }

    pub fn on_render_start(&mut self) {
        for (proxy, pres) in &self.render_order {
            let w = self.windows.get_mut(proxy).unwrap();
            if let Some(dims) = w.observed_dimensions
                && let Some(rec) = self.state.windows.get_mut(&pres.window)
            {
                rec.observed_dimensions = Some(dims);
            }
            let node = w.node.get_or_insert_with(|| proxy.get_node(&self.qh, ()));
            if pres.visible {
                if w.hidden {
                    proxy.show();
                    w.hidden = false;
                }
                node.set_position(pres.rect.x, pres.rect.y);
                node.place_top();
                let (width, height) = (pres.rect.width, pres.rect.height);
                let oversized = pres.tiled_edges
                    && w.observed_dimensions
                        .is_some_and(|(ow, oh)| ow > width || oh > height);
                let clip = if oversized {
                    (width.max(1), height.max(1))
                } else {
                    (0, 0)
                };
                if w.last_clip != clip {
                    proxy.set_clip_box(0, 0, clip.0, clip.1);
                    w.last_clip = clip;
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
        for (to, result) in std::mem::take(&mut self.pending_responses) {
            self.reply(to, result);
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
                    self.cancel_repeat();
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
            if self.seats.contains_key(&sid) {
                sid.op_end();
            }
        }
        self.state.grab_active = false;
    }

    fn slot(&mut self, key: &BindingId) -> Option<&mut BindingSlot> {
        self.seats.get_mut(&key.0)?.slots.get_mut(&key.1)
    }

    fn process_pending_key_events(&mut self) {
        use crate::protocol::river_xkb_bindings_v1::river_xkb_binding_v1::Event;
        for ev in std::mem::take(&mut self.bindings.pending_events) {
            let (key, event) = match ev {
                PendingKeyEvent::ModifiersUpdate(mods) => {
                    self.state.active_modifiers = mods;
                    continue;
                }
                PendingKeyEvent::Binding(key, event) => (key, event),
            };
            let configured = self.state.config.bindings.get(&key.1);
            let allowed = !self.state.locked
                && (!self.state.passthrough || configured.is_some_and(|b| b.passthrough));
            match event {
                Event::Pressed
                    if !self.state.locked
                        && key.1 == escape_chord()
                        && self.active_grab.is_some() =>
                {
                    self.cancel_active_grab();
                    if let Some(slot) = self.slot(&key) {
                        slot.held = true;
                    }
                }
                Event::Pressed if allowed => {
                    let binding = configured.cloned().unwrap_or_default();
                    let pressed = binding
                        .press
                        .as_ref()
                        .is_some_and(|b| self.dispatch_keyboard_binding(b));
                    if pressed
                        && !self.state.locked
                        && !self.state.passthrough
                        && let Some(b) = binding.press.filter(|b| b.repeat)
                    {
                        self.start_repeat(key.clone(), b);
                    }
                    if let Some(slot) = self.slot(&key) {
                        slot.held = true;
                        slot.held_release = binding.release.filter(|b| !b.cleanup || pressed);
                    }
                }
                Event::Released | Event::StopRepeat => {
                    if self
                        .bindings
                        .active_repeat
                        .as_ref()
                        .is_some_and(|(k, _)| k == &key)
                    {
                        self.cancel_repeat();
                    }
                    if matches!(event, Event::Released)
                        && let Some(slot) = self.slot(&key)
                    {
                        slot.held = false;
                        if let Some(b) = slot.held_release.take()
                            && (b.cleanup || allowed)
                        {
                            self.dispatch_keyboard_binding(&b);
                        }
                    }
                }
                _ => {}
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
        self.cancel_repeat();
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
        for (proxy, seat) in &mut self.seats {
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
                    let binding = proxy.get_pointer_binding(
                        chord.button,
                        Modifiers::from_bits_truncate(chord.modifiers),
                        &self.qh,
                        (proxy.clone(), kind),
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
        seat_obj: RiverSeatV1,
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
            seat_obj.op_start_pointer();
            self.active_grab = Some((seat_obj, grab));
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
