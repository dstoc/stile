use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;

use calloop::generic::Generic;
use calloop::signals::{Signal, Signals};
use calloop::{EventLoop, Interest, LoopHandle, LoopSignal, Mode, PostAction, RegistrationToken};
use calloop_wayland_source::WaylandSource;
use serde_json::{Value, json};
use wayland_client::backend::ObjectId;
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::{Connection, Proxy, QueueHandle};

use crate::cli::SessionMode;
use crate::command::{Command, Point, Rect, ResponseEnvelope, SubscribeTopic, ToggleMode};
use crate::config::{ValidatedConfig, load_and_validate, resolve_config_path};
use crate::interaction::{ActiveGrab, GestureKind};
use crate::ipc::{IpcServer, default_server_socket_path};
use crate::model::query::{RuntimeCapabilities, query_state_json};
use crate::model::{DesktopState, OutputId};
use crate::protocol::river_window_management_v1::{
    river_node_v1::RiverNodeV1, river_output_v1::RiverOutputV1,
    river_pointer_binding_v1::RiverPointerBindingV1, river_seat_v1::RiverSeatV1,
    river_window_manager_v1::RiverWindowManagerV1, river_window_v1::RiverWindowV1,
};
use crate::protocol::single_pixel_buffer::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use crate::protocol::viewporter::wp_viewporter::WpViewporter;
use crate::protocol::wlr_output_management::zwlr_output_manager_v1::ZwlrOutputManagerV1;
use crate::protocol::wlr_output_power_management::zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1;
use output_ctl::OutputController;
use preview::DropPreview;

pub mod dispatch;
pub mod manage;
pub mod output_ctl;
pub mod preview;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerBindingKind {
    Move,
    Resize,
}

#[derive(Debug)]
pub struct WindowProxyEntry {
    pub proxy: RiverWindowV1,
    pub node: Option<RiverNodeV1>,
    pub identifier: Option<String>,
    pub model_id: Option<String>,
    pub registered: bool,
    pub closed: bool,
    pub initialized: bool,
    pub pending_app_id: Option<Option<String>>,
    pub pending_title: Option<Option<String>>,
    pub pending_parent: Option<Option<ObjectId>>,
    pub min_size: (i32, i32),
    pub max_size: (i32, i32),
    pub observed_dimensions: Option<(i32, i32)>,
    pub shown: bool,
    pub last_proposed: Option<(i32, i32)>,
    pub last_tiled_edges: Option<bool>,
    pub last_inform_fs: Option<bool>,
    pub last_native_fs: Option<ObjectId>,
    pub last_rect: Option<Rect>,
    pub last_clip: Option<Rect>,
}

impl WindowProxyEntry {
    pub fn new(proxy: RiverWindowV1) -> Self {
        Self {
            proxy,
            node: None,
            identifier: None,
            model_id: None,
            registered: false,
            closed: false,
            initialized: false,
            pending_app_id: None,
            pending_title: None,
            pending_parent: None,
            min_size: (0, 0),
            max_size: (0, 0),
            observed_dimensions: None,
            shown: true,
            last_proposed: None,
            last_tiled_edges: None,
            last_inform_fs: None,
            last_native_fs: None,
            last_rect: None,
            last_clip: None,
        }
    }
}

#[derive(Debug)]
pub struct OutputProxyEntry {
    pub proxy: RiverOutputV1,
    pub wl_output_name: Option<u32>,
    pub name: Option<String>,
    pub model_id: Option<OutputId>,
    pub pos: Option<(i32, i32)>,
    pub dims: Option<(i32, i32)>,
    pub removed: bool,
}

impl OutputProxyEntry {
    pub fn new(proxy: RiverOutputV1) -> Self {
        Self {
            proxy,
            wl_output_name: None,
            name: None,
            model_id: None,
            pos: None,
            dims: None,
            removed: false,
        }
    }
}

#[derive(Debug)]
pub struct SeatProxyEntry {
    pub proxy: RiverSeatV1,
    pub wl_seat_name: Option<u32>,
    pub removed: bool,
    pub pointer_pos: Option<Point>,
    pub entered_window: Option<ObjectId>,
    pub left_window: bool,
    pub pointer_changed: bool,
    pub interacted_window: Option<ObjectId>,
    pub op_delta: Option<(i32, i32)>,
    pub op_released: bool,
    pub op_active: bool,
    pub move_binding: Option<RiverPointerBindingV1>,
    pub resize_binding: Option<RiverPointerBindingV1>,
    pub bindings_configured: bool,
}

impl SeatProxyEntry {
    pub fn new(proxy: RiverSeatV1) -> Self {
        Self {
            proxy,
            wl_seat_name: None,
            removed: false,
            pointer_pos: None,
            entered_window: None,
            left_window: false,
            pointer_changed: false,
            interacted_window: None,
            op_delta: None,
            op_released: false,
            op_active: false,
            move_binding: None,
            resize_binding: None,
            bindings_configured: false,
        }
    }
}

#[derive(Debug)]
pub enum PendingManageAction {
    Ipc {
        client_id: u64,
        req_id: u64,
        command: Command,
        warp: Option<bool>,
    },
    WindowCmd {
        window: String,
        mode: ToggleMode,
        fullscreen: bool,
    },
    StartGrab {
        seat_obj: ObjectId,
        window: String,
        kind: GestureKind,
        edges: Option<(bool, bool, bool, bool)>,
    },
}

pub(crate) struct PendingResponse {
    pub client_id: u64,
    pub req_id: u64,
    pub outcome: Result<Value, (&'static str, String)>,
}

pub struct RiverApp {
    pub qh: QueueHandle<Self>,
    pub loop_handle: LoopHandle<'static, Self>,
    pub loop_signal: LoopSignal,
    pub config_path: Option<PathBuf>,
    pub session_mode: SessionMode,
    pub state: DesktopState,
    pub caps: RuntimeCapabilities,
    pub ipc: IpcServer,
    pub ipc_tokens: HashMap<u64, RegistrationToken>,
    pub wm: RiverWindowManagerV1,
    pub output_ctl: OutputController,
    pub wl_outputs: HashMap<u32, (WlOutput, Option<String>)>,
    pub outputs: HashMap<ObjectId, OutputProxyEntry>,
    pub seats: HashMap<ObjectId, SeatProxyEntry>,
    pub windows: HashMap<ObjectId, WindowProxyEntry>,
    pub preview: Option<DropPreview>,
    pub active_grab: Option<ActiveGrab>,
    pub pending_actions: Vec<PendingManageAction>,
    pub pending_pointer_press: Option<PointerBindingKind>,
    pub pending_lock_change: Option<bool>,
    pub(crate) pending_responses: Vec<PendingResponse>,
    pub(crate) warp_ready_for_manage: bool,
    pub(crate) next_output_id: OutputId,
    pub(crate) next_temp_wid: u64,
    pub fatal_error: Option<String>,
    pub stopped: bool,
    pub(crate) initial_adopted: bool,
    prev_focused_win: Option<String>,
    prev_focused_ws: Option<u32>,
    prev_locked: bool,
    prev_passthrough: bool,
}

impl RiverApp {
    pub fn run(config_path: Option<PathBuf>, session_mode: SessionMode) -> Result<(), String> {
        let cfg = match &config_path {
            Some(p) => load_and_validate(p)?,
            None => match resolve_config_path(None) {
                Ok(p) if p.exists() => load_and_validate(&p)?,
                _ => ValidatedConfig::default(),
            },
        };

        let wayland_display =
            std::env::var("WAYLAND_DISPLAY").map_err(|_| "WAYLAND_DISPLAY is not set")?;
        let conn = Connection::connect_to_env()
            .map_err(|e| format!("failed to connect to Wayland display: {e}"))?;
        let (globals, mut queue) =
            registry_queue_init::<Self>(&conn).map_err(|e| format!("registry error: {e}"))?;
        let qh = queue.handle();

        let wm: RiverWindowManagerV1 = globals
            .bind(&qh, 4..=6, ())
            .map_err(|e| format!("missing river_window_manager_v1 (need v4..=6): {e}"))?;
        let compositor: WlCompositor = globals
            .bind(&qh, 4..=6, ())
            .map_err(|e| format!("missing wl_compositor: {e}"))?;
        let spbm: WpSinglePixelBufferManagerV1 = globals
            .bind(&qh, 1..=1, ())
            .map_err(|e| format!("missing wp_single_pixel_buffer_manager_v1: {e}"))?;
        let viewporter: WpViewporter = globals
            .bind(&qh, 1..=1, ())
            .map_err(|e| format!("missing wp_viewporter: {e}"))?;

        let mut caps = RuntimeCapabilities {
            river_wm_version: wm.version(),
            xwayland_enabled: std::env::var_os("DISPLAY").is_some(),
            session_mode: match session_mode {
                SessionMode::Desktop => "desktop".into(),
                SessionMode::Nested => "nested".into(),
            },
            ..Default::default()
        };
        globals.contents().with_list(|list| {
            for g in list {
                match g.interface.as_str() {
                    "river_xkb_bindings_v1" => caps.xkb_bindings_version = g.version,
                    "river_layer_shell_v1" => caps.layer_shell_version = g.version,
                    "river_input_manager_v1" => caps.input_manager_version = g.version,
                    "river_xkb_config_v1" => caps.xkb_config_version = g.version,
                    "river_libinput_config_v1" => caps.libinput_config_version = g.version,
                    "zwlr_output_manager_v1" => caps.output_manager_version = g.version,
                    "zwlr_output_power_manager_v1" => caps.output_power_version = g.version,
                    _ => {}
                }
            }
        });

        let mut output_ctl = OutputController {
            manager: globals
                .bind::<ZwlrOutputManagerV1, _, _>(&qh, 1..=4, ())
                .ok(),
            power_manager: globals
                .bind::<ZwlrOutputPowerManagerV1, _, _>(&qh, 1..=1, ())
                .ok(),
            startup_defaults_pending: !cfg.raw.outputs.is_empty(),
            ..Default::default()
        };

        let mut wl_outputs = HashMap::new();
        globals.contents().with_list(|list| {
            for g in list {
                if g.interface == "wl_output" {
                    let out = globals.registry().bind::<WlOutput, u32, Self>(
                        g.name,
                        g.version.min(4),
                        &qh,
                        g.name,
                    );
                    output_ctl.bind_power_for_wl_output(g.name, &out, &qh);
                    wl_outputs.insert(g.name, (out, None));
                }
            }
        });

        let socket_path = default_server_socket_path(&wayland_display)?;
        let ipc = IpcServer::bind(socket_path)?;
        let instance_id = format!("stile-{}", std::process::id());
        let state = DesktopState::new(instance_id, cfg);
        let preview = Some(DropPreview::new(&qh, &compositor, &spbm, &viewporter, &wm));

        let mut event_loop: EventLoop<'static, Self> =
            EventLoop::try_new().map_err(|e| format!("event loop init error: {e}"))?;
        let loop_handle = event_loop.handle();
        let loop_signal = event_loop.get_signal();

        loop_handle
            .insert_source(
                Signals::new(&[Signal::SIGINT, Signal::SIGTERM])
                    .map_err(|e| format!("failed to install signal handler: {e}"))?,
                |_, _, app| {
                    app.stopped = true;
                    app.loop_signal.stop();
                },
            )
            .map_err(|e| format!("failed to register signal source: {e}"))?;

        let listener_arc = Arc::clone(&ipc.listener);
        loop_handle
            .insert_source(
                Generic::new(listener_arc, Interest::READ, Mode::Level),
                |_, _, app| {
                    app.handle_ipc_activity();
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|e| format!("failed to register IPC listener source: {e}"))?;

        let mut app = Self {
            qh,
            loop_handle: loop_handle.clone(),
            loop_signal,
            config_path,
            session_mode,
            state,
            caps,
            ipc,
            ipc_tokens: HashMap::new(),
            wm,
            output_ctl,
            wl_outputs,
            outputs: HashMap::new(),
            seats: HashMap::new(),
            windows: HashMap::new(),
            preview,
            active_grab: None,
            pending_actions: Vec::new(),
            pending_pointer_press: None,
            pending_lock_change: None,
            pending_responses: Vec::new(),
            warp_ready_for_manage: false,
            next_output_id: 1,
            next_temp_wid: 1,
            fatal_error: None,
            stopped: false,
            initial_adopted: false,
            prev_focused_win: None,
            prev_focused_ws: None,
            prev_locked: false,
            prev_passthrough: false,
        };

        queue
            .roundtrip(&mut app)
            .map_err(|e| format!("Wayland roundtrip failed: {e}"))?;
        if let Some(err) = app.fatal_error.take() {
            return Err(err);
        }

        WaylandSource::new(conn.clone(), queue)
            .insert(loop_handle)
            .map_err(|e| format!("failed to insert WaylandSource: {e}"))?;

        while !app.stopped {
            event_loop
                .dispatch(None, &mut app)
                .map_err(|e| format!("event loop error: {e}"))?;
            let _ = conn.flush();
        }

        if let Some(err) = app.fatal_error {
            return Err(err);
        }
        Ok(())
    }

    fn register_ipc_client(&mut self, id: u64, stream: Arc<UnixStream>) {
        if let Ok(tok) = self.loop_handle.insert_source(
            Generic::new(stream, Interest::READ, Mode::Level),
            |_, _, app| {
                app.handle_ipc_activity();
                Ok(PostAction::Continue)
            },
        ) {
            self.ipc_tokens.insert(id, tok);
        }
    }

    pub fn handle_ipc_activity(&mut self) {
        let batch = self
            .ipc
            .poll_requests(&self.state.instance_id, self.state.revision);
        for (cid, stream) in batch.accepted {
            self.register_ipc_client(cid, stream);
        }
        for cid in batch.closed {
            if let Some(tok) = self.ipc_tokens.remove(&cid) {
                self.loop_handle.remove(tok);
            }
        }
        if batch.requests.is_empty() {
            return;
        }
        let mut need_manage = false;
        for req in batch.requests {
            match req.request.command {
                Command::Get { what } => {
                    let eff = self
                        .output_ctl
                        .effective_outputs(&self.wl_outputs, &self.state.outputs);
                    let data = query_state_json(&self.state, what, &self.caps, &eff);
                    let resp = ResponseEnvelope::ok(
                        req.request.id,
                        &self.state.instance_id,
                        self.state.revision,
                        data,
                    );
                    self.ipc.send_response(req.client_id, &resp);
                }
                Command::Subscribe { topics } => {
                    let eff = self
                        .output_ctl
                        .effective_outputs(&self.wl_outputs, &self.state.outputs);
                    let snap = query_state_json(
                        &self.state,
                        crate::command::QueryKind::State,
                        &self.caps,
                        &eff,
                    );
                    self.ipc.register_subscription(
                        req.client_id,
                        topics,
                        &self.state.instance_id,
                        self.state.revision,
                        snap,
                    );
                }
                Command::OutputConfigure { output } => {
                    if self.state.locked {
                        let resp = ResponseEnvelope::err(
                            req.request.id,
                            &self.state.instance_id,
                            self.state.revision,
                            "locked",
                            "session is locked",
                        );
                        self.ipc.send_response(req.client_id, &resp);
                    } else if let Err(msg) = self.output_ctl.start_configure(
                        vec![output],
                        Some((req.client_id, req.request.id)),
                        true,
                        self.caps.xwayland_enabled,
                        &self.qh,
                    ) {
                        let resp = ResponseEnvelope::err(
                            req.request.id,
                            &self.state.instance_id,
                            self.state.revision,
                            "invalid_output_config",
                            msg,
                        );
                        self.ipc.send_response(req.client_id, &resp);
                    }
                }
                Command::OutputsConfigure { outputs } => {
                    if self.state.locked {
                        let resp = ResponseEnvelope::err(
                            req.request.id,
                            &self.state.instance_id,
                            self.state.revision,
                            "locked",
                            "session is locked",
                        );
                        self.ipc.send_response(req.client_id, &resp);
                    } else if let Err(msg) = self.output_ctl.start_configure(
                        outputs,
                        Some((req.client_id, req.request.id)),
                        true,
                        self.caps.xwayland_enabled,
                        &self.qh,
                    ) {
                        let resp = ResponseEnvelope::err(
                            req.request.id,
                            &self.state.instance_id,
                            self.state.revision,
                            "invalid_output_config",
                            msg,
                        );
                        self.ipc.send_response(req.client_id, &resp);
                    }
                }
                cmd => {
                    self.pending_actions.push(PendingManageAction::Ipc {
                        client_id: req.client_id,
                        req_id: req.request.id,
                        command: cmd,
                        warp: req.request.warp,
                    });
                    need_manage = true;
                }
            }
        }
        if need_manage {
            self.wm.manage_dirty();
        }
    }

    pub(crate) fn find_window_obj(&self, wid: &str) -> Option<ObjectId> {
        self.windows
            .iter()
            .find(|(_, w)| w.model_id.as_deref() == Some(wid))
            .map(|(id, _)| id.clone())
    }

    pub(crate) fn publish_changes(&mut self) {
        let rev = self.state.revision;
        let inst = self.state.instance_id.clone();
        if self.prev_focused_win != self.state.focused_window {
            self.prev_focused_win = self.state.focused_window.clone();
            self.ipc.publish_event(
                SubscribeTopic::Focus,
                "focus",
                &inst,
                rev,
                json!({ "focused_window": self.prev_focused_win }),
            );
        }
        let cur_ws = self.state.focused_workspace_num();
        if self.prev_focused_ws != cur_ws {
            self.prev_focused_ws = cur_ws;
            self.ipc.publish_event(
                SubscribeTopic::Workspace,
                "workspace",
                &inst,
                rev,
                json!({ "focused_workspace": cur_ws }),
            );
        }
        if self.prev_locked != self.state.locked {
            self.prev_locked = self.state.locked;
            self.ipc.publish_event(
                SubscribeTopic::Lock,
                "lock",
                &inst,
                rev,
                json!({ "locked": self.prev_locked }),
            );
        }
        if self.prev_passthrough != self.state.passthrough {
            self.prev_passthrough = self.state.passthrough;
            self.ipc.publish_event(
                SubscribeTopic::Passthrough,
                "passthrough",
                &inst,
                rev,
                json!({ "passthrough": self.prev_passthrough }),
            );
        }
    }
}
