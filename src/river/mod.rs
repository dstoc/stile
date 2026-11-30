use std::collections::{BTreeMap, HashMap};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use calloop::generic::Generic;
use calloop::signals::{Signal, Signals};
use calloop::{EventLoop, Interest, LoopHandle, Mode, PostAction};
use calloop_wayland_source::WaylandSource;
use serde_json::{Value, json};
use wayland_client::globals::{GlobalList, registry_queue_init};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};

use crate::cli::SessionMode;
use crate::command::{
    Command, Point, QueryKind, Rect, RequestEnvelope, ResponseEnvelope, SubscribeTopic,
};
use crate::config::{
    KeyChord, PointerChord, ResolvedKeyBinding, ValidatedConfig, load_and_validate,
    resolve_config_path,
};
use crate::interaction::{ActiveGrab, GestureKind};
use crate::ipc::{IpcServer, default_server_socket_path};
use crate::model::checkpoint::{
    DesktopCheckpoint, checkpoint_path, take_checkpoint, write_checkpoint_atomic,
};
use crate::model::query::{RuntimeCapabilities, query_state_json};
use crate::model::{DesiredWindowPresentation, DesktopState, OutputId};
use crate::protocol::river_layer_shell_v1::{
    river_layer_shell_output_v1::RiverLayerShellOutputV1,
    river_layer_shell_seat_v1::RiverLayerShellSeatV1, river_layer_shell_v1::RiverLayerShellV1,
};
use crate::protocol::river_window_management_v1::{
    river_node_v1::RiverNodeV1,
    river_output_v1::RiverOutputV1,
    river_pointer_binding_v1::RiverPointerBindingV1,
    river_seat_v1::RiverSeatV1,
    river_window_manager_v1::RiverWindowManagerV1,
    river_window_v1::{self, RiverWindowV1},
};
use crate::protocol::river_xkb_bindings_v1::river_xkb_bindings_seat_v1::RiverXkbBindingsSeatV1;
use crate::protocol::single_pixel_buffer::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use crate::protocol::viewporter::wp_viewporter::WpViewporter;
use crate::session::SessionController;
use bindings::{BindingSlot, BindingsController, LayerFocus};
use input_ctl::InputController;
use output_ctl::OutputController;
use preview::DropPreview;

macro_rules! river_dispatch {
    ($proxy:path, $data:ty, |$state:ident, $p:ident, $ev:ident, $d:ident, $qh:ident| $body:block $(, children: [$($child:tt)*])?) => {
        impl wayland_client::Dispatch<$proxy, $data> for crate::river::RiverApp {
            fn event(
                $state: &mut Self,
                $p: &$proxy,
                $ev: <$proxy as wayland_client::Proxy>::Event,
                $d: &$data,
                _: &wayland_client::Connection,
                $qh: &wayland_client::QueueHandle<Self>,
            ) $body
            $(wayland_client::event_created_child!(crate::river::RiverApp, $proxy, [$($child)*]);)?
        }
    };
}

pub mod bindings;
pub mod dispatch;
pub mod input_ctl;
pub mod manage;
pub mod output_ctl;
pub mod preview;

#[derive(Debug, Default)]
pub struct WindowMetadata {
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub parent: Option<RiverWindowV1>,
}

#[derive(Debug, Default)]
pub struct WindowProxyEntry {
    pub node: Option<RiverNodeV1>,
    pub identifier: Option<String>,
    pub model_id: Option<String>,
    pub closed: bool,
    pub pending: WindowMetadata,
    pub min_size: (i32, i32),
    pub max_size: (i32, i32),
    pub observed_dimensions: Option<(i32, i32)>,
    pub hidden: bool,
    pub last_proposed: Option<(i32, i32)>,
    pub last_tiled_edges: Option<bool>,
    pub last_inform_fs: Option<bool>,
    pub last_native_fs: Option<RiverOutputV1>,
    pub last_clip: (i32, i32),
}

#[derive(Debug, Default)]
pub struct OutputProxyEntry {
    pub layer: Option<RiverLayerShellOutputV1>,
    pub usable: Option<Rect>,
    pub wl_output_name: Option<u32>,
    pub name: Option<String>,
    pub model_id: Option<OutputId>,
    pub pos: Option<(i32, i32)>,
    pub dims: Option<(i32, i32)>,
    pub removed: bool,
}

#[derive(Debug, Default)]
pub struct PointerEvents {
    pub left_window: bool,
    pub pointer_changed: bool,
    pub interacted_window: Option<RiverWindowV1>,
    pub op_delta: Option<(i32, i32)>,
    pub op_released: bool,
}

#[derive(Debug, Default)]
pub struct SeatProxyEntry {
    pub layer_seat: Option<RiverLayerShellSeatV1>,
    pub layer_focus: LayerFocus,
    pub kb_seat: Option<RiverXkbBindingsSeatV1>,
    pub slots: HashMap<KeyChord, BindingSlot>,
    pub applied_cursor: Option<(String, u32)>,
    pub removed: bool,
    pub pointer_pos: Option<Point>,
    pub entered_window: Option<RiverWindowV1>,
    pub pointer_events: PointerEvents,
    pub pointer_bindings: Vec<(PointerChord, RiverPointerBindingV1)>,
    pub pointer_enabled: bool,
}

#[derive(Debug)]
pub enum PendingManageAction {
    Ipc(ReplyTo, Command, Option<bool>),
    Window(String, river_window_v1::Event),
    KeyRepeat(ResolvedKeyBinding),
}

#[derive(Debug, Clone, Copy)]
pub struct ReplyTo {
    client: u64,
    id: u64,
}

type CommandResult = Result<Value, (&'static str, String)>;

pub struct RiverApp {
    pub qh: QueueHandle<Self>,
    pub loop_handle: LoopHandle<'static, Self>,
    pub config_path: Option<PathBuf>,
    pub session: SessionController,
    pub state: DesktopState,
    pub caps: RuntimeCapabilities,
    pub ipc: IpcServer,
    pub wm: RiverWindowManagerV1,
    pub output_ctl: OutputController,
    pub input_ctl: InputController,
    pub layer_shell: Option<RiverLayerShellV1>,
    pub default_layer_output: Option<RiverOutputV1>,
    pub bindings: BindingsController,
    pub config_gen: u64,
    pub wl_outputs: HashMap<u32, (WlOutput, Option<String>)>,
    pub outputs: HashMap<RiverOutputV1, OutputProxyEntry>,
    pub seats: HashMap<RiverSeatV1, SeatProxyEntry>,
    pub windows: HashMap<RiverWindowV1, WindowProxyEntry>,
    window_proxies: HashMap<String, RiverWindowV1>,
    render_order: Vec<(RiverWindowV1, DesiredWindowPresentation)>,
    pub preview: DropPreview,
    pub active_grab: Option<(RiverSeatV1, ActiveGrab)>,
    pub pending_actions: Vec<PendingManageAction>,
    pub pending_pointer_press: Option<(RiverSeatV1, GestureKind)>,
    pub pending_lock_change: Option<bool>,
    pub(crate) pending_responses: Vec<(ReplyTo, CommandResult)>,
    pub(crate) warp_ready_for_manage: bool,
    pub(crate) next_output_id: OutputId,
    pub(crate) next_temp_wid: u64,
    pub fatal_error: Option<String>,
    pub stopped: bool,
    pub exec_path: Option<PathBuf>,
    pub restart_binary: Option<PathBuf>,
    pub(crate) pending_checkpoint: Option<DesktopCheckpoint>,
    pub(crate) initial_adopted: bool,
    prev_focused_win: Option<String>,
    prev_focused_ws: Option<u32>,
    prev_locked: bool,
    prev_passthrough: bool,
    prev_active_modifiers: u32,
    prev_config_gen: u64,
}

struct Protocols<'a> {
    globals: &'a GlobalList,
    qh: &'a QueueHandle<RiverApp>,
    versions: BTreeMap<&'static str, u32>,
}

impl Protocols<'_> {
    fn optional<P: Proxy + 'static>(&mut self, max: u32) -> Option<P>
    where
        RiverApp: Dispatch<P, ()>,
    {
        let name = P::interface().name;
        let version = self.globals.contents().with_list(|list| {
            list.iter()
                .rfind(|g| g.interface == name)
                .map_or(0, |g| g.version)
        });
        self.versions.insert(name, version);
        self.globals.bind(self.qh, 1..=max, ()).ok()
    }
}

impl RiverApp {
    fn load_config(path: &Option<PathBuf>) -> Result<ValidatedConfig, String> {
        match path {
            Some(p) => load_and_validate(p),
            None => match resolve_config_path(None) {
                Ok(p) if p.exists() => load_and_validate(&p),
                _ => Ok(ValidatedConfig::default()),
            },
        }
    }

    pub fn run(config_path: Option<PathBuf>, session_mode: SessionMode) -> Result<(), String> {
        let exec_path = resolve_launch_binary();
        let cfg = Self::load_config(&config_path)?;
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

        let mut protocols = Protocols {
            globals: &globals,
            qh: &qh,
            versions: BTreeMap::from([(RiverWindowManagerV1::interface().name, wm.version())]),
        };
        let mut output_ctl = OutputController {
            manager: protocols.optional(4),
            power_manager: protocols.optional(1),
            defaults_pending: !cfg.raw.outputs.is_empty(),
            ..Default::default()
        };
        let input_ctl = InputController {
            input_manager: protocols.optional(2),
            xkb_config: protocols.optional(3),
            libinput_config: protocols.optional(2),
            ..Default::default()
        };
        let layer_shell = protocols.optional(1);
        let bindings = BindingsController {
            global: protocols.optional(3),
            ..Default::default()
        };
        let caps = RuntimeCapabilities {
            versions: protocols.versions,
            xwayland_enabled: std::env::var_os("DISPLAY").is_some(),
            shortcuts_inhibit: false,
            session_mode,
        };

        let socket_path = default_server_socket_path(&wayland_display)?;
        let ipc = IpcServer::bind(socket_path.clone())?;
        let pending_checkpoint = match take_checkpoint(&checkpoint_path(&socket_path)) {
            Some(Ok(cp)) => {
                output_ctl.defaults_pending = false;
                Some(cp)
            }
            Some(Err(e)) => {
                tracing::warn!("ignoring corrupt restart checkpoint: {e}");
                None
            }
            None => None,
        };
        let instance_id = format!("stile-{}", std::process::id());
        let state = DesktopState::new(instance_id, cfg);
        let preview = DropPreview::new(&qh, &compositor, &spbm, &viewporter, &wm);

        let mut event_loop: EventLoop<'static, Self> =
            EventLoop::try_new().map_err(|e| format!("event loop init error: {e}"))?;
        let loop_handle = event_loop.handle();

        let session = SessionController::new(session_mode, socket_path);

        loop_handle
            .insert_source(
                Signals::new(&[Signal::SIGINT, Signal::SIGTERM, Signal::SIGCHLD])
                    .map_err(|e| format!("failed to install signal handler: {e}"))?,
                |evt, _, app| match evt.signal() {
                    Signal::SIGCHLD => app.session.reap_children(),
                    _ => app.stopped = true,
                },
            )
            .map_err(|e| format!("failed to register signal source: {e}"))?;

        let listener_arc = Arc::clone(&ipc.listener);
        loop_handle
            .insert_source(
                Generic::new(listener_arc, Interest::READ, Mode::Level),
                |_, _, app| {
                    for (id, stream) in app.ipc.accept_pending() {
                        app.register_ipc_client(id, stream);
                    }
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|e| format!("failed to register IPC listener source: {e}"))?;

        let mut app = Self {
            qh,
            loop_handle: loop_handle.clone(),
            config_path,
            session,
            state,
            caps,
            ipc,
            wm,
            output_ctl,
            input_ctl,
            layer_shell,
            default_layer_output: None,
            bindings,
            config_gen: 1,
            wl_outputs: HashMap::new(),
            outputs: HashMap::new(),
            seats: HashMap::new(),
            windows: HashMap::new(),
            window_proxies: HashMap::new(),
            render_order: Vec::new(),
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
            exec_path,
            restart_binary: None,
            pending_checkpoint,
            initial_adopted: false,
            prev_focused_win: None,
            prev_focused_ws: None,
            prev_locked: false,
            prev_passthrough: false,
            prev_active_modifiers: 0,
            prev_config_gen: 1,
        };

        globals.contents().with_list(|list| {
            for g in list
                .iter()
                .filter(|g| g.interface == WlOutput::interface().name)
            {
                app.bind_wl_output(globals.registry(), g.name, g.version);
            }
        });
        queue
            .roundtrip(&mut app)
            .map_err(|e| format!("Wayland roundtrip failed: {e}"))?;
        if let Some(err) = app.fatal_error.take() {
            return Err(err);
        }
        app.input_ctl
            .apply_config(&app.state.config, &mut app.seats, &app.qh);
        app.session.import_activation_env(&app.state.config);

        WaylandSource::new(conn.clone(), queue)
            .insert(loop_handle)
            .map_err(|e| format!("failed to insert WaylandSource: {e}"))?;

        while !app.stopped {
            event_loop
                .dispatch(None, &mut app)
                .map_err(|e| format!("event loop error: {e}"))?;
            let _ = conn.flush();
        }

        app.drain_armed_cleanups();

        if let Some(err) = app.fatal_error {
            return Err(err);
        }
        if let Some(bin) = app.restart_binary.take() {
            let mut cmd = std::process::Command::new(&bin);
            cmd.args([
                "run",
                "--session",
                match app.session.mode {
                    SessionMode::Desktop => "desktop",
                    SessionMode::Nested => "nested",
                },
            ]);
            if let Some(path) = &app.config_path {
                cmd.arg("--config").arg(path);
            }
            drop(app);
            drop(event_loop);
            drop(conn);
            let err = cmd.exec();
            return Err(format!("failed to exec '{}': {err}", bin.display()));
        }
        Ok(())
    }

    pub(crate) fn prepare_restart(&mut self, binary: Option<String>) -> CommandResult {
        if self.state.locked {
            return Err(("locked", "session is locked".into()));
        }
        let target = binary
            .map(PathBuf::from)
            .or_else(|| self.exec_path.clone())
            .ok_or_else(|| {
                (
                    "invalid_binary",
                    "could not resolve Stile executable path".into(),
                )
            })?;
        validate_executable(&target).map_err(|err| ("invalid_binary", err))?;
        self.cancel_active_grab();
        write_checkpoint_atomic(
            &checkpoint_path(&self.ipc.socket_path),
            &self.state.to_checkpoint(),
        )
        .map_err(|err| ("checkpoint_failed", err))?;
        self.drain_armed_cleanups();
        self.flush_pending_responses();
        let result =
            json!({"changed": true, "restarting": true, "binary": target.to_string_lossy()});
        self.restart_binary = Some(target);
        Ok(result)
    }

    fn bind_wl_output(&mut self, registry: &WlRegistry, name: u32, version: u32) {
        self.wl_outputs.entry(name).or_insert_with(|| {
            let output = registry.bind(name, version.min(4), &self.qh, name);
            self.output_ctl
                .bind_power_for_wl_output(name, &output, &self.qh);
            (output, None)
        });
    }

    fn query(&self, kind: QueryKind) -> Value {
        let outputs = self
            .output_ctl
            .effective_outputs(&self.wl_outputs, &self.state.outputs);
        query_state_json(&self.state, kind, &self.caps, &outputs)
    }

    fn register_ipc_client(&mut self, id: u64, stream: Arc<UnixStream>) {
        if let Err(err) = self.loop_handle.insert_source(
            Generic::new(stream, Interest::BOTH, Mode::Edge),
            move |_, _, app| {
                let (requests, action) =
                    app.ipc
                        .service_client(id, &app.state.instance_id, app.state.revision);
                app.handle_ipc_requests(id, requests);
                Ok(action)
            },
        ) {
            self.ipc.clients.remove(&id);
            tracing::warn!("failed to register IPC client: {err}");
        }
    }

    fn handle_ipc_requests(&mut self, client: u64, requests: Vec<RequestEnvelope>) {
        let mut need_manage = false;
        for req in requests {
            let to = ReplyTo { client, id: req.id };
            match req.command {
                Command::Get { what } => {
                    self.reply(to, Ok(self.query(what)));
                }
                Command::Subscribe { topics } => {
                    let snap = self.query(QueryKind::State);
                    self.ipc.register_subscription(
                        client,
                        topics,
                        &self.state.instance_id,
                        self.state.revision,
                        snap,
                    );
                }
                Command::OutputConfigure { output } => {
                    self.handle_ipc_outputs(to, vec![output]);
                }
                Command::OutputsConfigure { outputs } => {
                    self.handle_ipc_outputs(to, outputs);
                }
                command => {
                    self.pending_actions
                        .push(PendingManageAction::Ipc(to, command, req.warp));
                    need_manage = true;
                }
            }
        }
        if need_manage {
            self.wm.manage_dirty();
        }
    }

    pub(crate) fn run_cleanup_bindings(&mut self, cleanups: Vec<ResolvedKeyBinding>) {
        for b in cleanups {
            if let Command::Spawn { argv } = &b.command {
                if let Err(e) = self.session.spawn(argv, &self.state.config) {
                    tracing::warn!("cleanup spawn failed: {e}");
                }
            } else if !self.state.locked {
                let _ = self.dispatch_manage_action(&b.command, Some(b.warp), false);
            }
        }
    }

    fn reply(&mut self, to: ReplyTo, outcome: CommandResult) {
        let inst = &self.state.instance_id;
        let rev = self.state.revision;
        let response = match outcome {
            Ok(value) => ResponseEnvelope::ok(to.id, inst, rev, value),
            Err((code, msg)) => ResponseEnvelope::err(to.id, inst, rev, code, msg),
        };
        self.ipc.send_response(to.client, &response);
    }

    fn handle_ipc_outputs(&mut self, to: ReplyTo, patches: Vec<crate::command::OutputConfigPatch>) {
        if self.state.locked {
            self.reply(to, Err(("locked", "session is locked".into())));
        } else if let Err(msg) = self.output_ctl.start_configure(
            patches,
            Some(to),
            true,
            self.caps.xwayland_enabled,
            &self.qh,
        ) {
            self.reply(to, Err(("invalid_output_config", msg)));
        }
    }

    pub(crate) fn publish_changes(&mut self) {
        use SubscribeTopic::*;
        let mut emit = |topic, name, data| {
            self.ipc.publish_event(
                topic,
                name,
                &self.state.instance_id,
                self.state.revision,
                data,
            )
        };
        // Each row defines the typed state to compare and its wire representation.
        macro_rules! events {
            ($( $old:ident: $new:expr => $topic:ident, $name:literal, $key:literal; )*) => {$(
                if self.$old != $new {
                    self.$old.clone_from(&$new);
                    emit($topic, $name, json!({$key: self.$old}));
                }
            )*};
        }
        let ws = self.state.focused_workspace_num();
        events! {
            prev_focused_win: self.state.focused_window => Focus, "focus", "focused_window";
            prev_focused_ws: ws => Workspace, "workspace", "focused_workspace";
            prev_locked: self.state.locked => Lock, "lock", "locked";
            prev_passthrough: self.state.passthrough => Passthrough, "passthrough", "passthrough";
            prev_config_gen: self.config_gen => Config, "config", "config_generation";
        }
        if self.prev_active_modifiers != self.state.active_modifiers {
            self.prev_active_modifiers = self.state.active_modifiers;
            emit(
                Modifiers,
                "modifiers",
                json!({"active_modifiers": self.prev_active_modifiers, "mod_mask": self.state.config.mod_mask}),
            );
        }
    }
}

fn resolve_launch_binary() -> Option<PathBuf> {
    if let Some(arg0) = std::env::args_os().next() {
        let p = PathBuf::from(&arg0);
        if p.components().count() > 1 {
            if let Ok(abs) =
                std::env::current_dir().map(|cwd| if p.is_absolute() { p } else { cwd.join(p) })
                && validate_executable(&abs).is_ok()
            {
                return Some(abs);
            }
        } else if let Some(paths) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&paths) {
                let cand = dir.join(&p);
                if validate_executable(&cand).is_ok() {
                    return Some(cand);
                }
            }
        }
    }
    std::env::current_exe().ok()
}

fn validate_executable(path: &Path) -> Result<(), String> {
    if path.as_os_str().is_empty() {
        return Err("restart binary path is empty".into());
    }
    let meta =
        std::fs::metadata(path).map_err(|e| format!("cannot access '{}': {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("'{}' is not a regular file", path.display()));
    }
    rustix::fs::access(path, rustix::fs::Access::EXEC_OK)
        .map_err(|e| format!("'{}' is not executable: {e}", path.display()))?;
    Ok(())
}
