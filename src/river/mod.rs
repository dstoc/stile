macro_rules! river_dispatch {
    ($proxy:path, $data:ty, |$state:ident, $p:ident, $ev:ident, $d:ident, $qh:ident| $body:block) => {
        impl wayland_client::Dispatch<$proxy, $data> for crate::river::RiverApp {
            fn event(
                $state: &mut Self,
                $p: &$proxy,
                $ev: <$proxy as wayland_client::Proxy>::Event,
                $d: &$data,
                _: &wayland_client::Connection,
                $qh: &wayland_client::QueueHandle<Self>,
            ) $body
        }
    };
}

mod dispatch;
use crate::command::{Command, Point, Rect, ResponseEnvelope};
use crate::config::{KeyChord, ValidatedConfig};
use crate::interaction::{
    ActiveGrab, GestureKind, begin_grab, cancel_grab, finish_grab, update_grab,
};
use crate::ipc::{IpcServer, default_server_socket_path};
use crate::model::{DesiredWindowPresentation, DesktopState, query::query_state_json};
use crate::protocol::river_window_management_v1::{
    river_node_v1::RiverNodeV1,
    river_output_v1::RiverOutputV1,
    river_pointer_binding_v1::{self as pointer, RiverPointerBindingV1},
    river_seat_v1::{Modifiers, RiverSeatV1},
    river_window_manager_v1::RiverWindowManagerV1,
    river_window_v1::{Capabilities, Edges, RiverWindowV1},
};
use crate::protocol::river_xkb_bindings_v1::{
    river_xkb_binding_v1::RiverXkbBindingV1, river_xkb_bindings_v1::RiverXkbBindingsV1,
};
use calloop::generic::Generic;
use calloop::signals::{Signal, Signals};
use calloop::{EventLoop, Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use calloop_wayland_source::WaylandSource;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::process::{Child, Stdio};
use std::sync::Arc;
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::{Connection, Proxy, QueueHandle, globals::registry_queue_init};

struct Window {
    proxy: RiverWindowV1,
    node: Option<RiverNodeV1>,
    title: Option<String>,
    app_id: Option<String>,
    parent: Option<String>,
    initial_dimensions: Option<(i32, i32)>,
    last: Option<DesiredWindowPresentation>,
}
struct Output {
    proxy: RiverOutputV1,
    geometry: Rect,
    global: Option<u32>,
}
struct Seat {
    proxy: RiverSeatV1,
    bindings: Vec<(KeyChord, RiverXkbBindingV1, bool)>,
    entered: Option<String>,
    position: Option<Point>,
    buttons: [RiverPointerBindingV1; 2],
    buttons_enabled: bool,
    press: Option<GestureKind>,
    grab: Option<ActiveGrab>,
    delta: Option<(i32, i32)>,
    release: bool,
}
struct Action {
    cmd: Command,
    reply: Option<(u64, u64)>,
    warp: Option<bool>,
}
pub struct RiverApp {
    wm: RiverWindowManagerV1,
    xkb: RiverXkbBindingsV1,
    qh: QueueHandle<Self>,
    state: DesktopState,
    outputs: BTreeMap<u64, Output>,
    names: HashMap<u32, String>,
    windows: BTreeMap<String, Window>,
    seats: BTreeMap<u32, Seat>,
    actions: Vec<Action>,
    ipc: IpcServer,
    handle: LoopHandle<'static, Self>,
    tokens: HashMap<u64, RegistrationToken>,
    children: Vec<Child>,
    stopped: bool,
    failed: bool,
}
fn window_id(w: &RiverWindowV1) -> String {
    format!("w{}", w.id().protocol_id())
}
impl RiverApp {
    pub fn run(cfg: ValidatedConfig) -> Result<(), String> {
        let conn = Connection::connect_to_env().map_err(|e| e.to_string())?;
        let (globals, queue) = registry_queue_init::<Self>(&conn).map_err(|e| e.to_string())?;
        let qh = queue.handle();
        let wm = globals
            .bind(&qh, 6..=6, ())
            .map_err(|e| format!("River WM v6 required: {e}"))?;
        let xkb = globals
            .bind(&qh, 1..=3, ())
            .map_err(|e| format!("River XKB bindings required: {e}"))?;
        globals.contents().with_list(|entries| {
            for g in entries.iter().filter(|g| g.interface == "wl_output") {
                globals
                    .registry()
                    .bind::<WlOutput, _, Self>(g.name, g.version.min(4), &qh, g.name);
            }
        });
        let display = std::env::var("WAYLAND_DISPLAY").map_err(|e| e.to_string())?;
        let ipc = IpcServer::bind(default_server_socket_path(&display)?)?;
        let mut event_loop = EventLoop::try_new().map_err(|e| e.to_string())?;
        let handle = event_loop.handle();
        handle
            .insert_source(
                Generic::new(Arc::clone(&ipc.listener), Interest::READ, Mode::Level),
                |_, _, app: &mut Self| {
                    app.poll();
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|e| e.to_string())?;
        handle
            .insert_source(
                Signals::new(&[Signal::SIGCHLD, Signal::SIGTERM, Signal::SIGINT])
                    .map_err(|e| e.to_string())?,
                |sig, _, app: &mut Self| {
                    if sig.signal() == Signal::SIGCHLD {
                        app.children
                            .retain_mut(|c| matches!(c.try_wait(), Ok(None)))
                    } else {
                        app.wm.stop()
                    }
                },
            )
            .map_err(|e| e.to_string())?;
        WaylandSource::new(conn.clone(), queue)
            .insert(handle.clone())
            .map_err(|e| e.to_string())?;
        let mut app = Self {
            wm,
            xkb,
            qh,
            state: DesktopState::new(format!("stile-{}", std::process::id()), cfg),
            outputs: BTreeMap::new(),
            names: HashMap::new(),
            windows: BTreeMap::new(),
            seats: BTreeMap::new(),
            actions: Vec::new(),
            ipc,
            handle,
            tokens: HashMap::new(),
            children: Vec::new(),
            stopped: false,
            failed: false,
        };
        while !app.stopped {
            event_loop
                .dispatch(None, &mut app)
                .map_err(|e| e.to_string())?;
            conn.flush().map_err(|e| e.to_string())?;
        }
        if app.failed {
            Err("another window manager owns River".into())
        } else {
            Ok(())
        }
    }
    fn poll(&mut self) {
        let batch = self
            .ipc
            .poll_requests(&self.state.instance_id, self.state.revision);
        for (id, stream) in batch.accepted {
            if let Ok(token) = self.handle.insert_source(
                Generic::new(stream, Interest::READ, Mode::Level),
                |_, _, app| {
                    app.poll();
                    Ok(PostAction::Continue)
                },
            ) {
                self.tokens.insert(id, token);
            }
        }
        for id in batch.closed {
            if let Some(t) = self.tokens.remove(&id) {
                self.handle.remove(t);
            }
        }
        for req in batch.requests {
            self.actions.push(Action {
                cmd: req.request.command,
                reply: Some((req.client_id, req.request.id)),
                warp: req.request.warp,
            });
        }
        if !self.actions.is_empty() {
            self.wm.manage_dirty();
        }
    }
    fn execute(
        &mut self,
        cmd: &Command,
        warp: Option<bool>,
        keyboard: bool,
    ) -> Result<Value, String> {
        if self.state.locked && !cmd.is_allowed_when_locked() {
            return Err("session is locked".into());
        }
        match cmd {
            Command::Get { what } => return Ok(query_state_json(&self.state, *what)),
            Command::Close { window } => self
                .windows
                .get(
                    window
                        .as_ref()
                        .or(self.state.focused_window.as_ref())
                        .ok_or("no focused window")?,
                )
                .ok_or("unknown window")?
                .proxy
                .close(),
            Command::Exit {} => self.wm.exit_session(),
            Command::Spawn { argv } => {
                cmd.validates_non_empty_argv()?;
                let child = std::process::Command::new(&argv[0])
                    .args(&argv[1..])
                    .env("STILE_SOCKET", &self.ipc.socket_path)
                    .env_remove("SWAYSOCK")
                    .stdin(Stdio::null())
                    .spawn()
                    .map_err(|e| e.to_string())?;
                self.children.push(child);
            }
            other => {
                return self
                    .state
                    .apply_command(other, warp, keyboard)
                    .map(|o| o.result);
            }
        }
        Ok(json!({"changed":true}))
    }
    fn update_pointer(&mut self) {
        let enabled = !self.state.locked && !self.state.passthrough;
        for seat in self.seats.values_mut() {
            if enabled != seat.buttons_enabled {
                for button in &seat.buttons {
                    if enabled {
                        button.enable();
                    } else {
                        button.disable();
                    }
                }
                seat.buttons_enabled = enabled;
            }
            if let Some(kind) = seat.press.take()
                && enabled
                && !self.state.grab_active
                && let (Some(wid), Some(pos)) = (&seat.entered, seat.position)
                && let Some(grab) = begin_grab(&self.state, wid, kind, pos)
            {
                self.state.handle_window_interaction(wid);
                self.state.grab_active = true;
                seat.grab = Some(grab);
                seat.proxy.op_start_pointer();
            }
            let delta = seat.delta.take();
            let released = std::mem::take(&mut seat.release);
            let Some(grab) = &mut seat.grab else { continue };
            let wid = grab.target_window();
            let valid = enabled
                && self.state.is_window_eligible_for_focus(wid)
                && !self.state.windows[wid].desired_fullscreen
                && delta.is_none_or(|(dx, dy)| update_grab(&mut self.state, grab, dx, dy));
            if !valid || released {
                let grab = seat.grab.take().unwrap();
                if valid {
                    finish_grab(&mut self.state, grab);
                } else {
                    cancel_grab(&mut self.state, grab);
                }
                self.state.grab_active = false;
                seat.proxy.op_end();
            }
        }
    }
    fn manage(&mut self) {
        let mut outputs: Vec<_> = self.outputs.iter().collect();
        outputs.sort_by_key(|(_, o)| o.global.and_then(|g| self.names.get(&g)));
        for (&id, out) in outputs {
            if out.geometry.is_empty() {
                continue;
            }
            let name = out
                .global
                .and_then(|g| self.names.get(&g))
                .cloned()
                .unwrap_or_else(|| format!("OUTPUT-{id}"));
            if let Some(o) = self.state.outputs.get_mut(&id) {
                o.name = name;
                self.state
                    .update_output_geometry(id, out.geometry, out.geometry);
            } else {
                self.state.add_output(id, name, out.geometry, out.geometry);
            }
        }
        for (id, w) in &mut self.windows {
            if self.state.windows.contains_key(id) {
                self.state.update_window_metadata(
                    id,
                    w.app_id.take(),
                    w.title.take(),
                    w.parent.take(),
                );
            } else {
                self.state
                    .add_window(id.clone(), w.app_id.take(), w.title.take(), w.parent.take());
                if let Some(rec) = self.state.windows.get_mut(id) {
                    rec.observed_dimensions = w.initial_dimensions.take();
                }
                w.node = Some(w.proxy.get_node(&self.qh, ()));
                w.proxy.use_ssd();
                w.proxy.set_capabilities(Capabilities::Fullscreen);
            }
        }
        self.state.revision += 1;
        for action in std::mem::take(&mut self.actions) {
            let result = self.execute(&action.cmd, action.warp, action.reply.is_none());
            if let Some((client, id)) = action.reply {
                let resp = match result {
                    Ok(v) => {
                        ResponseEnvelope::ok(id, &self.state.instance_id, self.state.revision, v)
                    }
                    Err(e) => ResponseEnvelope::err(
                        id,
                        &self.state.instance_id,
                        self.state.revision,
                        "command_failed",
                        e,
                    ),
                };
                self.ipc.send_response(client, &resp);
            }
        }
        self.update_pointer();
        let focus = self
            .state
            .focused_window
            .as_ref()
            .and_then(|id| self.windows.get(id));
        let warp = self.state.take_ready_warp_target();
        for seat in self.seats.values_mut() {
            if !self.state.locked {
                if let Some(w) = focus {
                    seat.proxy.focus_window(&w.proxy);
                } else {
                    seat.proxy.clear_focus();
                }
            }
            if let Some(p) = warp {
                seat.proxy.pointer_warp(p.x, p.y);
            }
            for (chord, proxy, enabled) in &mut seat.bindings {
                let recover = matches!(
                    self.state.config.bindings[chord].command,
                    Command::BindingsPassthrough { .. }
                );
                let want = !self.state.locked && (!self.state.passthrough || recover);
                if want != *enabled {
                    if want {
                        proxy.enable()
                    } else {
                        proxy.disable()
                    }
                    *enabled = want;
                }
            }
        }
        for p in self.state.compute_frame_plan().windows {
            let Some(w) = self.windows.get_mut(&p.window) else {
                continue;
            };
            let last = w.last.as_ref();
            if last.is_none_or(|l| l.tiled_edges != p.tiled_edges) {
                w.proxy.set_tiled(if p.tiled_edges {
                    Edges::Top | Edges::Bottom | Edges::Left | Edges::Right
                } else {
                    Edges::None
                });
            }
            if last.is_none_or(|l| l.inform_fullscreen != p.inform_fullscreen) {
                if p.inform_fullscreen {
                    w.proxy.inform_fullscreen()
                } else {
                    w.proxy.inform_not_fullscreen()
                }
            }
            if last.and_then(|l| l.native_fullscreen_output) != p.native_fullscreen_output {
                if let Some(o) = p
                    .native_fullscreen_output
                    .and_then(|id| self.outputs.get(&id))
                {
                    w.proxy.fullscreen(&o.proxy)
                } else {
                    w.proxy.exit_fullscreen()
                }
            }
            if p.native_fullscreen_output.is_none()
                && p.visible
                && last.is_none_or(|l| {
                    l.rect != p.rect || !l.visible || l.native_fullscreen_output.is_some()
                })
            {
                w.proxy
                    .propose_dimensions(p.rect.width.max(1), p.rect.height.max(1));
            }
            w.last = Some(p);
        }
        self.wm.manage_finish();
    }
    fn render(&mut self) {
        for p in self.state.compute_frame_plan().windows {
            let Some(w) = self.windows.get(&p.window) else {
                continue;
            };
            if p.visible {
                w.proxy.show();
                if let Some(n) = &w.node {
                    n.set_position(p.rect.x, p.rect.y);
                    n.place_top();
                }
                let clip = p.tiled_edges
                    && self.state.windows[&p.window]
                        .observed_dimensions
                        .is_some_and(|(a, b)| a > p.rect.width || b > p.rect.height);
                if clip {
                    w.proxy.set_clip_box(0, 0, p.rect.width, p.rect.height)
                } else {
                    w.proxy.set_clip_box(0, 0, 0, 0)
                }
            } else {
                w.proxy.hide()
            }
        }
        self.wm.render_finish();
    }
}
