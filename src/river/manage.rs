use super::objects::*;
use serde_json::{Value, json};
use wayland_client::Proxy;

use super::{PendingManageAction, RiverApp, Shutdown, WindowMetadata, changed};
use crate::command::{Command, CommandResult, Rect};
use crate::config::ResolvedKeyBinding;
use crate::interaction::{GestureKind, GrabEnd, begin_grab};
use crate::river::bindings::{ESCAPE, KeyboardEvent, validate_binding_protocol};

impl RiverApp {
    pub fn on_manage_start(&mut self) {
        self.txn.managed = true;
        if let Some(locked) = self.txn.lock_change.take() {
            self.state.locked = locked;
            if locked {
                self.drain_armed_cleanups();
                self.cancel_active_grab();
            }
        }

        for proxy in std::mem::take(&mut self.txn.closed) {
            let window = self.windows.remove(&proxy).unwrap();
            if self.window_proxies.remove(&window.id).is_some() {
                if self
                    .active_grab
                    .as_ref()
                    .is_some_and(|(_, grab)| grab.target_window() == window.id)
                {
                    self.cancel_active_grab();
                }
                self.state.remove_window(&window.id);
            }
            if let Some(node) = window.node {
                node.destroy();
            }
            proxy.destroy();
        }
        for id in self.txn.removed_outputs.drain(..) {
            let output = self.outputs.remove(&id).unwrap();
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
        for sid in std::mem::take(&mut self.txn.removed_seats) {
            let seat = self.seats.remove(&sid).unwrap();
            self.update_layer_focus();
            self.stop_repeat_if(|(owner, _)| owner == &sid);
            self.run_cleanup_bindings(seat.destroy(&sid));
            if self.active_grab.as_ref().is_some_and(|(s, _)| s == &sid) {
                self.cancel_active_grab();
            }
        }
        let mut awaiting_name = false;
        let mut outputs: Vec<_> = self
            .outputs
            .values_mut()
            .filter_map(|out| {
                let (x, y) = out.pos?;
                let (w, h) = out.dims?;
                let wl = out
                    .wl_output_name
                    .and_then(|id| self.output_ctl.globals.get(&id));
                if out.model_id.is_none()
                    && wl.is_none_or(|wl| wl.wl.version() >= 4 && wl.name.is_none())
                {
                    awaiting_name = true;
                    return None;
                }
                let name = wl.and_then(|wl| wl.name.as_deref());
                Some((out, Rect::new(x, y, w, h), name))
            })
            .collect();
        // A connector name can arrive a cycle later. Restore and run hooks only
        // after adopting the initial outputs and windows together.
        if awaiting_name && self.startup.is_some() {
            self.extensions.wm.manage_finish();
            return;
        }
        // Adopt new outputs in name order before updating geometry on known outputs.
        outputs.sort_by_key(|(out, _, name)| (out.model_id.is_some(), name.unwrap_or_default()));
        for (out, full, name) in outputs {
            let usable = out.usable.unwrap_or(full);
            if let Some(id) = out.model_id {
                self.state.update_output_geometry(id, full, usable);
            } else {
                let id = self.next_output_id;
                self.next_output_id += 1;
                out.model_id = Some(id);
                let name = name
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("OUTPUT-{id}"));
                self.state.add_output(id, name, full, usable);
            }
        }

        let mut new_windows: Vec<_> = self
            .windows
            .iter_mut()
            .filter(|(_, w)| !self.window_proxies.contains_key(&w.id))
            .collect();
        new_windows.sort_by(|(_, a), (_, b)| a.id.cmp(&b.id));
        let had_new_windows = !new_windows.is_empty();
        let mut added = Vec::with_capacity(new_windows.len());
        for (proxy, w) in new_windows {
            if w.id.is_empty() {
                w.id = format!("tmp-{}", self.next_temp_wid);
                self.next_temp_wid += 1;
            }
            self.window_proxies.insert(w.id.clone(), proxy.clone());
            added.push((w.id.clone(), w.pending.take().unwrap_or_default()));
        }
        // River delivers logical pointer motion before ManageStart, even when the
        // pointer crossed to an empty workspace without changing window focus.
        let pointer_ws = (had_new_windows && self.startup.is_none())
            .then(|| self.new_window_pointer_workspace())
            .flatten();
        let mut focused_new = None;
        for (id, meta) in added {
            self.apply_window_metadata(&id, meta, true, pointer_ws);
            if self.state.focused_window.as_ref() == Some(&id) {
                focused_new = Some(id);
            }
        }
        let startup = self.startup.take();
        let just_adopted = startup.is_some();
        let restored = startup.flatten().is_some_and(|cp| {
            self.state
                .restore_checkpoint(cp)
                .inspect_err(|e| tracing::warn!("failed to restore restart checkpoint: {e}"))
                .is_ok()
        });
        if just_adopted {
            self.state.pending_warp = None;
        } else if had_new_windows {
            self.clear_non_exclusive_defer();
        }
        let mut new_window_warp = focused_new.filter(|id| {
            !just_adopted
                && !self.state.grab_active
                && self.state.pending_warp.is_some()
                && self.state.config.raw.cursor.warp_on_new_window
                && self.state.focused_window.as_ref() == Some(id)
        });
        if new_window_warp.is_some() {
            self.txn.warp_ready = false;
        }

        let updates: Vec<_> = self
            .windows
            .values_mut()
            .filter_map(|w| w.pending.take().map(|meta| (w.id.clone(), meta)))
            .collect();
        for (id, meta) in updates {
            self.apply_window_metadata(&id, meta, false, None);
        }
        let seat_ids: Vec<RiverSeatV1> = self.seats.keys().cloned().collect();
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
                        .and_then(|o| self.windows.get(o))
                        .map(|w| w.id.as_str());
                    self.state.observe_pointer_position(p, entered_wid);
                }
            }
            if let Some(iw_obj) = events.interacted_window
                && let Some(iw) = self.windows.get(&iw_obj).map(|w| w.id.clone())
            {
                new_window_warp = None;
                self.clear_non_exclusive_defer();
                self.state.handle_window_interaction(&iw);
            }
            if let Some((dx, dy)) = events.op_delta
                && let Some((gsid, grab)) = &mut self.active_grab
                && gsid == &sid
                && grab.update(&mut self.state, dx, dy).is_none()
            {
                self.cancel_active_grab();
            }
            if events.op_released && self.active_grab.as_ref().is_some_and(|(s, _)| s == &sid) {
                self.end_grab(GrabEnd::Release);
            }
        }

        // River piggybacks prior within-window pointer motion onto this manage cycle; keep the
        // new-window warp unless an explicit window interaction also arrived.
        if let Some(target_wid) = new_window_warp
            && self.state.focused_window.as_deref() == Some(target_wid.as_str())
            && self.state.pending_warp.is_none()
        {
            self.state.schedule_focused_window_warp();
        }

        if let Some((sid, kind)) = self.txn.pointer_press.take()
            && !self.state.passthrough
            && !self.state.locked
        {
            self.start_pointer_grab(sid, None, kind, None);
        }

        self.process_pending_key_events();

        use PendingManageAction::{Command as Run, Fullscreen, Grab};
        for act in std::mem::take(&mut self.txn.actions) {
            match act {
                Fullscreen(window, mode) => {
                    if !self.state.locked {
                        let _ = self.state.set_window_fullscreen(&window, mode);
                    }
                }
                Grab(window, seat, kind, edges) => {
                    self.start_pointer_grab(seat, Some(&window), kind, edges);
                }
                Run(Some(to), Command::Exit {}, _) if !self.state.locked => {
                    self.drain_armed_cleanups();
                    self.reply(to, Ok(json!({ "changed": true, "exiting": true })));
                    self.extensions.wm.exit_session();
                    self.shutdown = Some(Shutdown::ExitSession);
                }
                Run(Some(to), Command::Restart { binary }, _) => {
                    let result = self.prepare_restart(binary);
                    let ready = result.is_ok();
                    self.reply(to, result);
                    if ready {
                        self.extensions.wm.stop();
                        return;
                    }
                }
                Run(None, _, _) if self.state.locked => {}
                Run(reply, cmd, warp) => {
                    let result = self.manage_command(&cmd, warp);
                    if let Some(to) = reply {
                        self.txn.responses.push((to, result));
                    }
                }
            }
        }

        if std::mem::take(&mut self.txn.warp_ready)
            && let Some(pt) = self.state.take_ready_warp_target()
        {
            for seat in self.seats.keys() {
                seat.pointer_warp(pt.x, pt.y);
            }
        }

        // Render-only sequences reuse the last layout and stacking order.
        self.txn.frame = self.state.compute_frame_plan();
        for pres in &self.txn.frame.windows {
            let proxy = &self.window_proxies[&pres.window];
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
            if changed(&mut w.last_tiled_edges, Some(pres.tiled_edges)) {
                proxy.set_tiled(if pres.tiled_edges {
                    Edges::all()
                } else {
                    Edges::None
                });
            }
            if changed(&mut w.last_inform_fs, Some(pres.inform_fullscreen)) {
                proxy.set_informed_fullscreen(pres.inform_fullscreen);
            }

            let leaving_fullscreen = target.is_none() && w.last_native_fs.is_some();
            if w.last_native_fs.as_ref() != target {
                match target {
                    Some(out) => proxy.fullscreen(out),
                    None => proxy.exit_fullscreen(),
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

        let focus = self
            .txn
            .frame
            .focused_window
            .as_ref()
            .and_then(|wid| self.window_proxies.get(wid));
        for (proxy, seat) in &self.seats {
            if !self.state.exclusive_layer_focus && seat.layer_focus.is_none() {
                match focus {
                    Some(window) => proxy.focus_window(window),
                    None => proxy.clear_focus(),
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

        self.extensions.wm.manage_finish();

        if just_adopted && !restored {
            self.run_hooks(!had_new_windows);
        }
    }

    fn new_window_pointer_workspace(&self) -> Option<u32> {
        let mut seats = self.seats.values();
        let seat = seats.next()?;
        if seats.next().is_some()
            || seat.pointer_events.interacted_window.is_some()
            || self.txn.pointer_press.is_some()
            || self
                .txn
                .actions
                .iter()
                .any(|a| matches!(a, PendingManageAction::Grab(..)))
        {
            return None;
        }
        self.state.pointer_placement_workspace(seat.pointer_pos?)
    }

    fn apply_window_metadata(
        &mut self,
        id: &str,
        meta: WindowMetadata,
        new: bool,
        pointer_ws: Option<u32>,
    ) {
        let parent = meta.parent.map(|parent| {
            parent
                .and_then(|p| self.windows.get(&p))
                .map(|w| w.id.clone())
        });
        if new {
            self.state.adopt_window(
                crate::model::WindowRecord {
                    id: id.to_owned(),
                    app_id: meta.app_id,
                    title: meta.title,
                    parent: parent.flatten(),
                    ..Default::default()
                },
                pointer_ws,
            );
        } else {
            self.state
                .update_window_metadata(id, meta.app_id, meta.title, parent);
        }
        if let Some([min, max]) = meta.size_hint
            && let Some(w) = self.state.windows.get_mut(id)
        {
            w.min_size = min;
            w.max_size = max;
        }
    }

    pub fn on_render_start(&mut self) {
        for pres in &self.txn.frame.windows {
            let proxy = &self.window_proxies[&pres.window];
            let w = self.windows.get_mut(proxy).unwrap();
            if let Some(dims) = w.observed_dimensions
                && let Some(rec) = self.state.windows.get_mut(&pres.window)
            {
                rec.observed_dimensions = Some(dims);
            }
            let node = w.node.get_or_insert_with(|| proxy.get_node(&self.qh, ()));
            if changed(&mut w.hidden, !pres.visible) {
                proxy.set_visible(pres.visible);
            }
            if !pres.visible {
                continue;
            }
            let rect = pres.rect;
            node.set_position(rect.x, rect.y);
            node.place_top();
            let clip = match w.observed_dimensions {
                Some((width, height))
                    if pres.tiled_edges && (width > rect.width || height > rect.height) =>
                {
                    (rect.width.max(1), rect.height.max(1))
                }
                _ => (0, 0),
            };
            if changed(&mut w.last_clip, clip) {
                proxy.set_clip_box(0, 0, clip.0, clip.1);
            }
        }

        let preview_rect = self
            .active_grab
            .as_ref()
            .and_then(|(_, g)| g.preview_rect());
        self.preview.sync_in_render(preview_rect);

        self.extensions.wm.render_finish();

        self.state.revision += 1;
        self.flush_pending_responses();

        self.publish_changes();

        if self.state.pending_warp.is_some() {
            self.txn.warp_ready = true;
            self.extensions.wm.manage_dirty();
        }
    }

    pub(crate) fn flush_pending_responses(&mut self) {
        for (to, result) in std::mem::take(&mut self.txn.responses) {
            self.reply(to, result);
        }
    }

    pub(super) fn manage_command(&mut self, cmd: &Command, warp: Option<bool>) -> CommandResult {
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
                .spawn(argv)
                .map(|()| json!({ "changed": true, "spawned": argv }))
                .map_err(|e| ("spawn_failed", e)),
            Command::Reload {} => self.reload_config().map_err(|e| ("invalid_config", e)),
            Command::OutputPower { mode, output } => {
                self.output_ctl
                    .set_power(*mode, output.as_deref(), &self.state)
            }
            _ => {
                let out = self
                    .state
                    .apply_command(cmd, warp, false)
                    .map_err(|e| ("rejected", e))?;
                let out = if matches!(cmd, Command::CursorWarp { .. }) {
                    json!({ "changed": out, "warp_scheduled": true })
                } else {
                    json!({ "changed": out })
                };
                if self.state.passthrough {
                    self.cancel_modifier_releases();
                    self.stop_repeat_if(|_| true);
                }
                if cmd.clears_layer_defer() {
                    self.clear_non_exclusive_defer();
                }
                Ok(out)
            }
        }
    }

    fn dispatch_keyboard_binding(&mut self, binding: &ResolvedKeyBinding) -> bool {
        if matches!(binding.command, Command::Exit {}) && !self.state.locked {
            self.drain_armed_cleanups();
            self.extensions.wm.exit_session();
            self.shutdown = Some(Shutdown::ExitSession);
            return true;
        }
        self.manage_command(&binding.command, Some(binding.warp))
            .is_ok()
    }

    pub(crate) fn cancel_active_grab(&mut self) {
        self.end_grab(GrabEnd::Cancel);
    }

    fn end_grab(&mut self, end: GrabEnd) {
        if let Some((sid, grab)) = self.active_grab.take() {
            grab.end(&mut self.state, end);
            if self.seats.contains_key(&sid) {
                sid.op_end();
            }
        }
        self.state.grab_active = false;
    }

    fn process_pending_key_events(&mut self) {
        use super::objects::KeyEvent as Event;
        for event in std::mem::take(&mut self.bindings.pending_events) {
            if self.shutdown.is_some() {
                break;
            }
            let (key, event) = match event {
                KeyboardEvent::Key(key, event) => (key, event),
                KeyboardEvent::Modifiers(sid, mods) => {
                    self.state.active_modifiers = mods;
                    let Some(seat) = self.seats.get_mut(&sid) else {
                        continue;
                    };
                    let ready: Vec<_> = seat.modifier_releases.update(mods).collect();
                    let generation = self.config_gen;
                    for binding in ready {
                        if self.state.locked
                            || self.state.passthrough
                            || self.shutdown.is_some()
                            || self.config_gen != generation
                        {
                            break;
                        }
                        self.dispatch_keyboard_binding(&binding);
                    }
                    continue;
                }
            };
            if !self.seats.contains_key(&key.0) {
                continue;
            }
            let configured = self.state.config.bindings.get(&key.1);
            let allowed = !self.state.locked
                && (!self.state.passthrough || configured.is_some_and(|b| b.passthrough));
            match event {
                Event::Pressed
                    if !self.state.locked && key.1 == ESCAPE && self.active_grab.is_some() =>
                {
                    self.cancel_active_grab();
                    if let Some(seat) = self.seats.get_mut(&key.0) {
                        seat.held.entry(key.1).or_default();
                    }
                }
                Event::Pressed if allowed => {
                    let mut binding = configured.cloned().unwrap_or_default();
                    let generation = self.config_gen;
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
                    if let Some(seat) = self.seats.get_mut(&key.0) {
                        if binding
                            .release
                            .as_ref()
                            .is_some_and(|b| b.wait_for_modifiers)
                        {
                            if self.state.passthrough
                                || self.shutdown.is_some()
                                || generation != self.config_gen
                            {
                                binding.release = None;
                            } else {
                                seat.modifier_releases.pressed(key.1.modifiers);
                            }
                        }
                        seat.held
                            .insert(key.1, binding.release.filter(|b| !b.cleanup || pressed));
                    }
                }
                Event::Released | Event::StopRepeat => {
                    self.stop_repeat_if(|owner| owner == &key);
                    if matches!(event, Event::Released)
                        && let Some(b) = self.seats.get_mut(&key.0).and_then(|s| {
                            let binding = s.held.remove(&key.1).flatten()?;
                            if binding.cleanup || allowed {
                                s.modifier_releases.released(key.1.modifiers, binding)
                            } else {
                                None
                            }
                        })
                    {
                        self.dispatch_keyboard_binding(&b);
                    }
                }
                _ => {}
            }
        }
    }

    fn reload_config(&mut self) -> Result<Value, String> {
        let new_cfg = Self::load_config(&self.config_path)?;
        validate_binding_protocol(
            &new_cfg,
            self.extensions.xkb_bindings.as_ref().map(Proxy::version),
        )?;
        self.cancel_modifier_releases();
        let ptr_changed = new_cfg.move_binding != self.state.config.move_binding
            || new_cfg.resize_binding != self.state.config.resize_binding;
        if ptr_changed {
            self.cancel_active_grab();
            for seat in self.seats.values_mut() {
                seat.buttons.drain(..).for_each(|b| b.destroy());
            }
        }
        self.stop_repeat_if(|_| true);
        self.state.config = new_cfg;
        self.config_gen += 1;
        self.output_ctl.session_overrides.clear();
        self.output_ctl.defaults_pending = !self.state.config.raw.outputs.is_empty();
        self.apply_output_defaults();
        self.apply_input_config();
        self.run_hooks(false);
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
            if seat.buttons.is_empty() {
                for (chord, kind) in desired {
                    let binding = proxy.get_pointer_binding(
                        chord.button,
                        Modifiers::from_bits_truncate(chord.modifiers),
                        &self.qh,
                        (proxy.clone(), kind),
                    );
                    seat.buttons.push(binding);
                }
                seat.pointer_enabled = false;
            }
            if changed(&mut seat.pointer_enabled, enabled) {
                for binding in &seat.buttons {
                    binding.set_enabled(enabled);
                }
            }
        }
    }

    fn start_pointer_grab(
        &mut self,
        seat_obj: RiverSeatV1,
        window: Option<&str>,
        kind: GestureKind,
        edges: Option<crate::interaction::ResizeSides>,
    ) {
        let Some(seat) = self.seats.get(&seat_obj) else {
            return;
        };
        let ptr = seat.pointer_pos.unwrap_or_default();
        let entered = || {
            self.windows
                .get(seat.entered_window.as_ref()?)
                .map(|w| w.id.as_str())
        };
        if self.active_grab.is_none()
            && let Some(wid) = window
                .or_else(entered)
                .or(self.state.focused_window.as_deref())
            && let Some(grab) = begin_grab(&self.state, wid, kind, ptr, edges)
        {
            self.state.handle_window_interaction(grab.target_window());
            self.state.grab_active = true;
            seat_obj.op_start_pointer();
            self.active_grab = Some((seat_obj, grab));
        }
    }
}
