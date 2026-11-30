mod objects;
use objects::*;
use std::collections::HashMap;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Child;
use std::rc::Rc;

use calloop::generic::Generic;
use calloop::signals::{Signal, Signals};
use calloop::{EventLoop, Interest, LoopHandle, Mode, PostAction};
use calloop_wayland_source::WaylandSource;
use serde_json::{Value, json};
use wayland_client::globals::registry_queue_init;
use wayland_client::{Connection, Proxy, QueueHandle};

use crate::cli::SessionMode;
use crate::command::{
    Command, CommandResult, Point, QueryKind, Rect, RequestEnvelope, Revision, SubscribeTopic,
};
use crate::config::{
    KeyChord, ResolvedKeyBinding, ValidatedConfig, load_and_validate, resolve_config_path,
};
use crate::interaction::{ActiveGrab, GestureKind, ResizeSides};
use crate::ipc::{IpcClient, IpcServer, default_server_socket_path};
use crate::model::checkpoint::{
    DesktopCheckpoint, checkpoint_path, take_checkpoint, write_checkpoint_atomic,
};
use crate::model::query::{RuntimeCapabilities, query_state_json};
use crate::model::{DesiredFramePlan, DesktopState, OutputId};
use bindings::BindingsController;
use input_ctl::InputController;
use output_ctl::OutputController;
use preview::DropPreview;

// Each registered interface selects its event patterns, optional live record, and child objects.
macro_rules! protocol_events {
    ($( $proxy:ident [$data:ty] |$state:pat_param, $p:pat_param, $d:pat_param, $qh:pat_param|
        $( [let $entry:pat = $lookup:expr] )* { $($arms:tt)* } $(=> children [$($child:tt)*])? )+) => {$(
        impl wayland_client::Dispatch<$proxy, $data> for $crate::river::RiverApp {
            fn event(
                state: &mut Self, proxy: &$proxy, event: <$proxy as wayland_client::Proxy>::Event,
                data: &$data, _: &wayland_client::Connection, queue: &wayland_client::QueueHandle<Self>,
            ) {
                #[allow(dead_code)]
                type E = <$proxy as wayland_client::Proxy>::Event;
                let ($state, $p, $d, $qh) = (state, proxy, data, queue);
                $(let Some($entry) = $lookup else { return };)*
                match event { $($arms)* #[allow(unreachable_patterns)] _ => {} }
            }
            $(wayland_client::event_created_child!($crate::river::RiverApp, $proxy, [$($child)*]);)?
        }
    )+};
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
    pub size_hint: Option<[(i32, i32); 2]>,
}

#[derive(Debug, Default)]
pub struct WindowProxyEntry {
    pub node: Option<RiverNodeV1>,
    pub id: String,
    pub pending: Option<WindowMetadata>,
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
    pub model_id: Option<OutputId>,
    pub pos: Option<(i32, i32)>,
    pub dims: Option<(i32, i32)>,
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
    pub layer_focus: Option<LayerFocus>,
    pub kb_seat: Option<RiverXkbBindingsSeatV1>,
    pub slots: HashMap<KeyChord, (RiverXkbBindingV1, bool)>,
    pub held: HashMap<KeyChord, Option<ResolvedKeyBinding>>,
    pub applied_cursor: Option<(String, u32)>,
    pub removed: bool,
    pub pointer_pos: Option<Point>,
    pub entered_window: Option<RiverWindowV1>,
    pub pointer_events: PointerEvents,
    pub buttons: Vec<RiverPointerBindingV1>,
    pub pointer_enabled: bool,
}

#[derive(Debug)]
pub enum PendingManageAction {
    Command(Option<ReplyTo>, Command, Option<bool>),
    Fullscreen(String, crate::command::ToggleMode),
    Grab(String, RiverSeatV1, GestureKind, Option<ResizeSides>),
}

#[derive(Debug, Clone)]
pub struct ReplyTo {
    client: Rc<IpcClient>,
    id: u64,
}

impl DesktopState {
    fn ipc_revision(&self) -> Revision<'_> {
        Revision {
            instance: &self.instance_id,
            number: self.revision,
        }
    }
}

#[derive(PartialEq)]
enum Shutdown {
    Stop,
    ExitSession,
}

pub struct RiverApp {
    pub qh: QueueHandle<Self>,
    pub loop_handle: LoopHandle<'static, Self>,
    pub config_path: Option<PathBuf>,
    pub(crate) children: Vec<Child>,
    pub state: DesktopState,
    pub caps: RuntimeCapabilities,
    extensions: Globals,
    pub ipc: IpcServer,
    pub output_ctl: OutputController,
    pub input_ctl: InputController,
    pub default_layer_output: Option<RiverOutputV1>,
    pub bindings: BindingsController,
    pub config_gen: u64,
    pub outputs: HashMap<RiverOutputV1, OutputProxyEntry>,
    pub seats: HashMap<RiverSeatV1, SeatProxyEntry>,
    pub windows: HashMap<RiverWindowV1, WindowProxyEntry>,
    window_proxies: HashMap<String, RiverWindowV1>,

    pub preview: DropPreview,
    txn: Transaction,
    pub active_grab: Option<(RiverSeatV1, ActiveGrab)>,
    pub(crate) next_output_id: OutputId,
    pub(crate) next_temp_wid: u64,
    pub fatal_error: Option<String>,
    shutdown: Option<Shutdown>,
    pub exec_path: Option<PathBuf>,
    pub restart_binary: Option<PathBuf>,
    // None after the initial adoption, Some(None) on a fresh launch.
    startup: Option<Option<DesktopCheckpoint<'static>>>,
    published: Published,
}

// Compare a protocol property with its previously applied value.
fn changed<T: Copy + PartialEq>(last: &mut T, next: T) -> bool {
    std::mem::replace(last, next) != next
}

// Protocol state carried between manage and render transactions.
#[derive(Default)]
struct Transaction {
    actions: Vec<PendingManageAction>,
    closed: Vec<RiverWindowV1>,
    removed_outputs: Vec<RiverOutputV1>,
    removed_seats: Vec<RiverSeatV1>,
    pointer_press: Option<(RiverSeatV1, GestureKind)>,
    lock_change: Option<bool>,
    responses: Vec<(ReplyTo, CommandResult)>,
    warp_ready: bool,
    frame: DesiredFramePlan,
}

impl RiverApp {
    fn load_config(path: &Option<PathBuf>) -> Result<ValidatedConfig, String> {
        let default = || resolve_config_path(None).ok().filter(|p| p.exists());
        path.clone()
            .or_else(default)
            .as_deref()
            .map_or_else(|| Ok(ValidatedConfig::default()), load_and_validate)
    }

    pub fn run(config_path: Option<PathBuf>, session_mode: SessionMode) -> Result<(), String> {
        use clap::ValueEnum;
        if let Some(bin) = Self::serve(config_path.clone(), session_mode)? {
            let mut child = std::process::Command::new(&bin);
            let mode = session_mode
                .to_possible_value()
                .expect("a session has a CLI name");
            child.args(["run", "--session", mode.get_name()]);
            if let Some(path) = config_path {
                child.arg("--config").arg(path);
            }
            let error = child.exec();
            return Err(format!("failed to exec '{}': {error}", bin.display()));
        }
        Ok(())
    }

    // The socket, Wayland connection and event loop are released before a replacement is executed.
    fn serve(
        config_path: Option<PathBuf>,
        session_mode: SessionMode,
    ) -> Result<Option<PathBuf>, String> {
        let exec_path = resolve_launch_binary();
        let cfg = Self::load_config(&config_path)?;
        let wayland_display =
            std::env::var("WAYLAND_DISPLAY").map_err(|_| "WAYLAND_DISPLAY is not set")?;
        let conn = Connection::connect_to_env()
            .map_err(|e| format!("failed to connect to Wayland display: {e}"))?;
        let (globals, mut queue) =
            registry_queue_init::<Self>(&conn).map_err(|e| format!("registry error: {e}"))?;
        let qh = queue.handle();

        let (extensions, versions) = Globals::bind(&globals, &qh)?;
        let preview = DropPreview::new(&extensions, &qh);
        let caps = RuntimeCapabilities {
            versions,
            xwayland_enabled: std::env::var_os("DISPLAY").is_some(),
            shortcuts_inhibit: false,
            session_mode,
        };

        let socket_path = default_server_socket_path(&wayland_display)?;
        let ipc = IpcServer::bind(socket_path.clone())?;
        let checkpoint = take_checkpoint(&checkpoint_path(&socket_path))
            .transpose()
            .inspect_err(|error| tracing::warn!("ignoring corrupt restart checkpoint: {error}"))
            .unwrap_or(None);
        let output_ctl = OutputController {
            defaults_pending: checkpoint.is_none() && !cfg.raw.outputs.is_empty(),
            ..Default::default()
        };

        let mut event_loop: EventLoop<'static, Self> =
            EventLoop::try_new().map_err(|e| format!("event loop init error: {e}"))?;
        let loop_handle = event_loop.handle();

        loop_handle
            .insert_source(
                Signals::new(&[Signal::SIGINT, Signal::SIGTERM, Signal::SIGCHLD])
                    .map_err(|e| format!("failed to install signal handler: {e}"))?,
                |evt, _, app| match evt.signal() {
                    Signal::SIGCHLD => app.reap_children(),
                    _ => app.shutdown = Some(Shutdown::Stop),
                },
            )
            .map_err(|e| format!("failed to register signal source: {e}"))?;

        let listener = ipc.listener.clone();
        loop_handle
            .insert_source(
                Generic::new(listener, Interest::READ, Mode::Level),
                |_, listener, app| {
                    for client in IpcClient::accept(listener) {
                        app.register_ipc_client(client);
                    }
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|e| format!("failed to register IPC listener source: {e}"))?;

        let mut app = Self {
            qh,
            loop_handle: loop_handle.clone(),
            config_path,
            children: Vec::new(),
            state: DesktopState::new(format!("stile-{}", std::process::id()), cfg),
            caps,
            ipc,
            output_ctl,
            input_ctl: InputController::default(),
            extensions,
            default_layer_output: None,
            bindings: BindingsController::default(),
            config_gen: 1,
            outputs: HashMap::new(),
            seats: HashMap::new(),
            windows: HashMap::new(),
            window_proxies: HashMap::new(),
            preview,
            txn: Transaction::default(),
            active_grab: None,
            next_output_id: 1,
            next_temp_wid: 1,
            fatal_error: None,
            shutdown: None,
            exec_path,
            restart_binary: None,
            startup: Some(checkpoint),
            published: Published::initial(),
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
        app.apply_input_config();
        app.import_activation_env();

        WaylandSource::new(conn.clone(), queue)
            .insert(loop_handle)
            .map_err(|e| format!("failed to insert WaylandSource: {e}"))?;

        while app.shutdown != Some(Shutdown::Stop) {
            if let Err(e) = event_loop.dispatch(None, &mut app) {
                // An explicit session exit disconnects all clients, including this manager.
                if app.shutdown.is_some() {
                    break;
                }
                return Err(format!("event loop error: {e}"));
            }
            let _ = conn.flush();
        }

        app.drain_armed_cleanups();

        app.fatal_error.map_or(Ok(app.restart_binary), Err)
    }

    pub(crate) fn prepare_restart(&mut self, binary: Option<String>) -> CommandResult {
        if self.state.locked {
            return Err(("locked", "session is locked".into()));
        }
        let target = binary
            .map(PathBuf::from)
            .or_else(|| self.exec_path.clone())
            .ok_or_else(|| "could not resolve Stile executable path".to_owned())
            .and_then(validate_executable)
            .map_err(|e| ("invalid_binary", e))?;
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
        self.output_ctl.globals.entry(name).or_insert_with(|| {
            let wl: WlOutput = registry.bind(name, version.min(4), &self.qh, name);
            let power = self
                .extensions
                .power_manager
                .as_ref()
                .map(|mgr| mgr.get_output_power(&wl, &self.qh, name));
            output_ctl::WlOutputInfo {
                name: None,
                power,
                on: true,
            }
        });
    }

    fn query(&self, kind: QueryKind) -> Value {
        query_state_json(&self.state, kind, &self.caps, || {
            self.output_ctl
                .output_rows(&self.state, output_ctl::OutputReport::Query)
        })
    }

    fn register_ipc_client(&mut self, client: Rc<IpcClient>) {
        if let Err(err) = self.loop_handle.insert_source(
            Generic::new(client, Interest::BOTH, Mode::Edge),
            move |_, peer, app| {
                let (requests, action) = peer.receive(app.state.ipc_revision());
                app.handle_ipc_requests(peer, requests);
                Ok(action)
            },
        ) {
            tracing::warn!("failed to register IPC client: {err}");
        }
    }

    fn handle_ipc_requests(&mut self, client: &Rc<IpcClient>, requests: Vec<RequestEnvelope>) {
        for req in requests {
            let to = ReplyTo {
                client: client.clone(),
                id: req.id,
            };
            match req.command {
                Command::Get { what } => {
                    self.reply(to, Ok(self.query(what)));
                }
                Command::Subscribe { topics } => {
                    let snap = self.query(QueryKind::State);
                    self.ipc
                        .register_subscription(client, topics, self.state.ipc_revision(), snap);
                }
                Command::OutputConfigure { output } => {
                    self.handle_ipc_outputs(to, vec![output]);
                }
                Command::OutputsConfigure { outputs } => {
                    self.handle_ipc_outputs(to, outputs);
                }
                cmd => self.queue_command(Some(to), cmd, req.warp),
            }
        }
    }

    fn queue_command(&mut self, reply: Option<ReplyTo>, command: Command, warp: Option<bool>) {
        if self.txn.actions.is_empty() {
            self.extensions.wm.manage_dirty();
        }
        self.txn
            .actions
            .push(PendingManageAction::Command(reply, command, warp));
    }

    pub(crate) fn run_cleanup_bindings(
        &mut self,
        cleanups: impl IntoIterator<Item = ResolvedKeyBinding>,
    ) {
        for b in cleanups {
            if let Command::Spawn { argv } = &b.command {
                if let Err(e) = self.spawn(argv) {
                    tracing::warn!("cleanup spawn failed: {e}");
                }
            } else if !self.state.locked {
                let _ = self.manage_command(&b.command, Some(b.warp));
            }
        }
    }

    fn reply(&mut self, to: ReplyTo, outcome: CommandResult) {
        to.client
            .send_json(&self.state.ipc_revision().reply(to.id, outcome));
    }

    fn handle_ipc_outputs(&mut self, to: ReplyTo, patches: Vec<crate::command::OutputConfigPatch>) {
        if self.state.locked {
            self.reply(to, Err(("locked", "session is locked".into())));
        } else if let Err(msg) = self.start_configure(patches, Some(to.clone())) {
            self.reply(to, Err(("invalid_output_config", msg)));
        }
    }
}

// Each topic specifies its initial wire value and the state projected at render_finish.
macro_rules! published_fields {
    ($($name:ident: $ty:ty = $initial:expr, $topic:ident, $key:literal, |$app:ident| $value:expr $(, $extra:literal => $other:expr)?;)*) => {
        struct Published { $($name: $ty,)* }
        impl Published {
            fn initial() -> Self { Self { $($name: $initial,)* } }
        }
        impl RiverApp {
            fn publish_changes(&mut self) {
                $(let $app = &mut *self;
                let value = &$value;
                if &$app.published.$name != value {
                    $app.published.$name.clone_from(value);
                    let data = json!({$key: value $(, $extra: $other)?});
                    $app.ipc.publish_event(SubscribeTopic::$topic, stringify!($name), $app.state.ipc_revision(), data);
                })*
            }
        }
    };
}
published_fields! {
    focus: Option<String> = None, Focus, "focused_window", |app| app.state.focused_window;
    workspace: Option<u32> = None, Workspace, "focused_workspace", |app| app.state.focused_workspace_num();
    lock: bool = false, Lock, "locked", |app| app.state.locked;
    passthrough: bool = false, Passthrough, "passthrough", |app| app.state.passthrough;
    config: u64 = 1, Config, "config_generation", |app| app.config_gen;
    modifiers: u32 = 0, Modifiers, "active_modifiers", |app| app.state.active_modifiers, "mod_mask" => app.state.config.mod_mask;
}

fn resolve_launch_binary() -> Option<PathBuf> {
    let executable = std::env::args_os().next().and_then(|arg| {
        let path = PathBuf::from(arg);
        if path.components().count() > 1 {
            validate_executable(std::path::absolute(path).ok()?).ok()
        } else {
            std::env::split_paths(&std::env::var_os("PATH")?)
                .map(|dir| dir.join(&path))
                .find_map(|path| validate_executable(path).ok())
        }
    });
    executable.or_else(|| std::env::current_exe().ok())
}

fn validate_executable(path: PathBuf) -> Result<PathBuf, String> {
    if path.as_os_str().is_empty() {
        return Err("restart binary path is empty".into());
    }
    let meta =
        std::fs::metadata(&path).map_err(|e| format!("cannot access '{}': {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("'{}' is not a regular file", path.display()));
    }
    rustix::fs::access(&path, rustix::fs::Access::EXEC_OK)
        .map_err(|e| format!("'{}' is not executable: {e}", path.display()))?;
    Ok(path)
}
