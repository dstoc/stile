use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, poll};
use rustix::fs::{MemfdFlags, memfd_create};
use rustix::net::sockopt;
use serde_json::Value;
use wayland_client::backend::ObjectId;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_registry::{self, WlRegistry},
    wl_shm::{self, WlShm},
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

enum ClientCmd {
    SpawnWindow {
        handle: u64,
        app_id: String,
        title: String,
        parent: Option<u64>,
        fixed_size: Option<(i32, i32)>,
        reply: mpsc::Sender<()>,
    },
    CloseWindow {
        handle: u64,
    },
    SpawnLayer {
        handle: u64,
        exclusive_zone: i32,
        kb: KeyboardInteractivity,
        reply: mpsc::Sender<()>,
    },
    CloseLayer {
        handle: u64,
    },
    Quit,
}

struct ManagedWindow {
    surface: WlSurface,
    xdg_surface: XdgSurface,
    toplevel: XdgToplevel,
    pending_size: (i32, i32),
    fixed_size: Option<(i32, i32)>,
    buffer: Option<WlBuffer>,
    ready_tx: Option<mpsc::Sender<()>>,
}

struct ManagedLayer {
    surface: WlSurface,
    layer_surface: ZwlrLayerSurfaceV1,
    buffer: Option<WlBuffer>,
    ready_tx: Option<mpsc::Sender<()>>,
}

struct WaylandApp {
    compositor: WlCompositor,
    shm: WlShm,
    xdg_wm_base: XdgWmBase,
    layer_shell: Option<ZwlrLayerShellV1>,
    windows: HashMap<u64, ManagedWindow>,
    xdg_to_handle: HashMap<ObjectId, u64>,
    toplevel_to_handle: HashMap<ObjectId, u64>,
    layers: HashMap<u64, ManagedLayer>,
    layer_to_handle: HashMap<ObjectId, u64>,
}

impl WaylandApp {
    fn attach_buffer(
        &self,
        qh: &QueueHandle<Self>,
        surface: &WlSurface,
        w: i32,
        h: i32,
    ) -> WlBuffer {
        let stride = w * 4;
        let len = (stride * h) as u64;
        let fd = memfd_create(c"stile-test-buf", MemfdFlags::CLOEXEC).unwrap();
        let file = std::fs::File::from(fd);
        file.set_len(len).unwrap();
        let pool = self.shm.create_pool(file.as_fd(), len as i32, qh, ());
        let buf = pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, qh, ());
        pool.destroy();
        surface.attach(Some(&buf), 0, 0);
        surface.commit();
        buf
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for WaylandApp {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<XdgWmBase, ()> for WaylandApp {
    fn event(
        _: &mut Self,
        proxy: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            proxy.pong(serial);
        }
    }
}
impl Dispatch<XdgSurface, ()> for WaylandApp {
    fn event(
        state: &mut Self,
        proxy: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event
            && let Some(&handle) = state.xdg_to_handle.get(&proxy.id())
        {
            proxy.ack_configure(serial);
            let (surf, (w, h), old_buf) = {
                let win = state.windows.get_mut(&handle).unwrap();
                let dims = win
                    .fixed_size
                    .unwrap_or((win.pending_size.0.max(240), win.pending_size.1.max(180)));
                (win.surface.clone(), dims, win.buffer.take())
            };
            if let Some(b) = old_buf {
                b.destroy();
            }
            let buf = state.attach_buffer(qh, &surf, w, h);
            if let Some(win) = state.windows.get_mut(&handle) {
                win.buffer = Some(buf);
                if let Some(tx) = win.ready_tx.take() {
                    let _ = tx.send(());
                }
            }
        }
    }
}
impl Dispatch<XdgToplevel, ()> for WaylandApp {
    fn event(
        state: &mut Self,
        proxy: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(&handle) = state.toplevel_to_handle.get(&proxy.id()) else {
            return;
        };
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } => {
                if let Some(win) = state.windows.get_mut(&handle) {
                    win.pending_size = (width, height);
                }
            }
            xdg_toplevel::Event::Close => {
                if let Some(mut win) = state.windows.remove(&handle) {
                    state.xdg_to_handle.remove(&win.xdg_surface.id());
                    state.toplevel_to_handle.remove(&win.toplevel.id());
                    if let Some(b) = win.buffer.take() {
                        b.destroy();
                    }
                    win.toplevel.destroy();
                    win.xdg_surface.destroy();
                    win.surface.destroy();
                }
            }
            _ => {}
        }
    }
}
impl Dispatch<ZwlrLayerSurfaceV1, ()> for WaylandApp {
    fn event(
        state: &mut Self,
        proxy: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let Some(&handle) = state.layer_to_handle.get(&proxy.id()) else {
            return;
        };
        if let zwlr_layer_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            proxy.ack_configure(serial);
            let (surf, old_buf) = {
                let ls = state.layers.get_mut(&handle).unwrap();
                (ls.surface.clone(), ls.buffer.take())
            };
            if let Some(b) = old_buf {
                b.destroy();
            }
            let buf = state.attach_buffer(qh, &surf, width.max(200) as i32, height.max(40) as i32);
            if let Some(ls) = state.layers.get_mut(&handle) {
                ls.buffer = Some(buf);
                if let Some(tx) = ls.ready_tx.take() {
                    let _ = tx.send(());
                }
            }
        }
    }
}
wayland_client::delegate_noop!(WaylandApp: ignore WlCompositor);
wayland_client::delegate_noop!(WaylandApp: ignore WlSurface);
wayland_client::delegate_noop!(WaylandApp: ignore WlShm);
wayland_client::delegate_noop!(WaylandApp: ignore WlShmPool);
wayland_client::delegate_noop!(WaylandApp: ignore WlBuffer);
wayland_client::delegate_noop!(WaylandApp: ignore ZwlrLayerShellV1);

struct WaylandDriver {
    tx: mpsc::Sender<ClientCmd>,
    join: Option<thread::JoinHandle<()>>,
    next_handle: u64,
}

impl WaylandDriver {
    fn connect(sock_path: &Path) -> Self {
        let stream = UnixStream::connect(sock_path).expect("connect wayland display");
        let conn = Connection::from_socket(stream).expect("wayland Connection::from_socket");
        let (globals, mut queue) = registry_queue_init::<WaylandApp>(&conn).unwrap();
        let qh = queue.handle();
        let compositor: WlCompositor = globals.bind(&qh, 4..=6, ()).unwrap();
        let shm: WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let xdg_wm_base: XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
        let layer_shell: Option<ZwlrLayerShellV1> = globals.bind(&qh, 1..=4, ()).ok();
        let mut state = WaylandApp {
            compositor,
            shm,
            xdg_wm_base,
            layer_shell,
            windows: HashMap::new(),
            xdg_to_handle: HashMap::new(),
            toplevel_to_handle: HashMap::new(),
            layers: HashMap::new(),
            layer_to_handle: HashMap::new(),
        };
        queue.roundtrip(&mut state).unwrap();

        let (tx, rx) = mpsc::channel::<ClientCmd>();
        let join = thread::spawn(move || {
            loop {
                while let Ok(cmd) = rx.try_recv() {
                    match cmd {
                        ClientCmd::Quit => return,
                        ClientCmd::SpawnWindow {
                            handle,
                            app_id,
                            title,
                            parent,
                            fixed_size,
                            reply,
                        } => {
                            let surf = state.compositor.create_surface(&qh, ());
                            let xs = state.xdg_wm_base.get_xdg_surface(&surf, &qh, ());
                            let tl = xs.get_toplevel(&qh, ());
                            tl.set_app_id(app_id);
                            tl.set_title(title);
                            if let Some(ph) = parent
                                && let Some(pw) = state.windows.get(&ph)
                            {
                                tl.set_parent(Some(&pw.toplevel));
                            }
                            surf.commit();
                            state.xdg_to_handle.insert(xs.id(), handle);
                            state.toplevel_to_handle.insert(tl.id(), handle);
                            state.windows.insert(
                                handle,
                                ManagedWindow {
                                    surface: surf,
                                    xdg_surface: xs,
                                    toplevel: tl,
                                    pending_size: (0, 0),
                                    fixed_size,
                                    buffer: None,
                                    ready_tx: Some(reply),
                                },
                            );
                        }
                        ClientCmd::CloseWindow { handle } => {
                            if let Some(mut w) = state.windows.remove(&handle) {
                                state.xdg_to_handle.remove(&w.xdg_surface.id());
                                state.toplevel_to_handle.remove(&w.toplevel.id());
                                if let Some(b) = w.buffer.take() {
                                    b.destroy();
                                }
                                w.toplevel.destroy();
                                w.xdg_surface.destroy();
                                w.surface.destroy();
                            }
                        }
                        ClientCmd::SpawnLayer {
                            handle,
                            exclusive_zone,
                            kb,
                            reply,
                        } => {
                            let ls_global =
                                state.layer_shell.as_ref().expect("zwlr_layer_shell_v1");
                            let surf = state.compositor.create_surface(&qh, ());
                            let ls = ls_global.get_layer_surface(
                                &surf,
                                None,
                                Layer::Top,
                                "test".into(),
                                &qh,
                                (),
                            );
                            ls.set_size(0, exclusive_zone.max(20) as u32);
                            ls.set_anchor(Anchor::Top | Anchor::Left | Anchor::Right);
                            ls.set_exclusive_zone(exclusive_zone);
                            ls.set_keyboard_interactivity(kb);
                            surf.commit();
                            state.layer_to_handle.insert(ls.id(), handle);
                            state.layers.insert(
                                handle,
                                ManagedLayer {
                                    surface: surf,
                                    layer_surface: ls,
                                    buffer: None,
                                    ready_tx: Some(reply),
                                },
                            );
                        }
                        ClientCmd::CloseLayer { handle } => {
                            if let Some(mut ls) = state.layers.remove(&handle) {
                                state.layer_to_handle.remove(&ls.layer_surface.id());
                                if let Some(b) = ls.buffer.take() {
                                    b.destroy();
                                }
                                ls.layer_surface.destroy();
                                ls.surface.destroy();
                            }
                        }
                    }
                }
                let _ = conn.flush();
                let _ = queue.dispatch_pending(&mut state);
                if let Some(guard) = conn.prepare_read() {
                    let fd = conn.as_fd();
                    let mut pfd = [PollFd::new(&fd, PollFlags::IN)];
                    let _ = poll(
                        &mut pfd,
                        Some(&rustix::event::Timespec {
                            tv_sec: 0,
                            tv_nsec: 15_000_000,
                        }),
                    );
                    if pfd[0].revents().contains(PollFlags::IN) {
                        let _ = guard.read();
                    } else {
                        drop(guard);
                    }
                    let _ = queue.dispatch_pending(&mut state);
                }
            }
        });
        Self {
            tx,
            join: Some(join),
            next_handle: 1,
        }
    }

    fn spawn_window(
        &mut self,
        app_id: &str,
        title: &str,
        parent: Option<u64>,
        fixed_size: Option<(i32, i32)>,
    ) -> u64 {
        let handle = self.next_handle;
        self.next_handle += 1;
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(ClientCmd::SpawnWindow {
                handle,
                app_id: app_id.to_owned(),
                title: title.to_owned(),
                parent,
                fixed_size,
                reply,
            })
            .unwrap();
        rx.recv_timeout(Duration::from_secs(3))
            .expect("window configure ack timeout");
        handle
    }

    fn close_window(&self, handle: u64) {
        let _ = self.tx.send(ClientCmd::CloseWindow { handle });
    }

    fn spawn_layer(&mut self, exclusive_zone: i32, kb: KeyboardInteractivity) -> u64 {
        let handle = self.next_handle;
        self.next_handle += 1;
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(ClientCmd::SpawnLayer {
                handle,
                exclusive_zone,
                kb,
                reply,
            })
            .unwrap();
        rx.recv_timeout(Duration::from_secs(3))
            .expect("layer configure ack timeout");
        handle
    }

    fn close_layer(&self, handle: u64) {
        let _ = self.tx.send(ClientCmd::CloseLayer { handle });
    }
}

impl Drop for WaylandDriver {
    fn drop(&mut self) {
        let _ = self.tx.send(ClientCmd::Quit);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

struct E2eEnv {
    runtime_dir: PathBuf,
    wayland_display: String,
    cfg_path: PathBuf,
    sock_path: PathBuf,
    client: Option<WaylandDriver>,
    stile: Option<Child>,
    river: Child,
}

impl E2eEnv {
    fn start(mode: &str, outputs: &str, cfg_text: &str) -> Self {
        let river_bin = Path::new("/opt/tools/river-out/bin/river");
        assert!(river_bin.exists());
        let unique = format!(
            "stile-e2e-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        );
        let runtime_dir = std::env::temp_dir().join(unique);
        fs::create_dir_all(&runtime_dir).unwrap();
        fs::set_permissions(&runtime_dir, fs::Permissions::from_mode(0o700)).unwrap();

        let ready_file = runtime_dir.join("ready");
        let init_cmd = format!(
            "printf '%s' \"$WAYLAND_DISPLAY\" > '{}'",
            ready_file.display()
        );
        let river = Command::new(river_bin)
            .args(["-no-xwayland", "-log-level", "info", "-c", &init_cmd])
            .env("XDG_RUNTIME_DIR", &runtime_dir)
            .env("XKB_CONFIG_ROOT", "/usr/share/X11/xkb")
            .env("WLR_BACKENDS", "headless")
            .env("WLR_HEADLESS_OUTPUTS", outputs)
            .env("WLR_RENDERER", "pixman")
            .env(
                "LD_LIBRARY_PATH",
                "/opt/tools/river-out/lib/x86_64-linux-gnu",
            )
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let wayland_display = loop {
            if ready_file.exists() {
                let s = fs::read_to_string(&ready_file).unwrap_or_default();
                if !s.is_empty() && runtime_dir.join(&s).exists() {
                    break s;
                }
            }
            assert!(Instant::now() < deadline, "river startup timeout");
            thread::sleep(Duration::from_millis(20));
        };

        let cfg_path = runtime_dir.join("config.toml");
        fs::write(&cfg_path, cfg_text).unwrap();
        let stile_bin = env!("CARGO_BIN_EXE_stile");
        let stile = Command::new(stile_bin)
            .args(["run", "--session", mode, "--config"])
            .arg(&cfg_path)
            .env("XDG_RUNTIME_DIR", &runtime_dir)
            .env("WAYLAND_DISPLAY", &wayland_display)
            .env("XKB_CONFIG_ROOT", "/usr/share/X11/xkb")
            .env("DBUS_SESSION_BUS_ADDRESS", "")
            .env("DBUS_SYSTEM_BUS_ADDRESS", "unix:path=/nonexistent")
            .env_remove("SYSTEMD_EXEC_PID")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        let sock_path = runtime_dir
            .join(format!("stile-{wayland_display}"))
            .join("stile.sock");
        let s_deadline = Instant::now() + Duration::from_secs(5);
        while !sock_path.exists() {
            assert!(Instant::now() < s_deadline, "stile.sock timeout");
            thread::sleep(Duration::from_millis(20));
        }

        let client = Some(WaylandDriver::connect(&runtime_dir.join(&wayland_display)));
        Self {
            runtime_dir,
            wayland_display,
            cfg_path,
            sock_path,
            client,
            stile: Some(stile),
            river,
        }
    }

    fn cli_raw(&self, args: &[&str]) -> (bool, Value) {
        let out = Command::new(env!("CARGO_BIN_EXE_stile"))
            .args(args)
            .env("XDG_RUNTIME_DIR", &self.runtime_dir)
            .env("WAYLAND_DISPLAY", &self.wayland_display)
            .output()
            .unwrap();
        let val = serde_json::from_slice(&out.stdout).unwrap_or_default();
        (out.status.success(), val)
    }

    fn cli(&self, args: &[&str]) -> Value {
        let (ok, val) = self.cli_raw(args);
        assert!(ok, "stile {:?} failed: {val}", args);
        val
    }

    fn windows(&self) -> Vec<Value> {
        self.cli(&["get", "windows"])["result"]
            .as_array()
            .unwrap()
            .clone()
    }

    fn wait_windows_count(&self, count: usize) -> Vec<Value> {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let w = self.windows();
            if w.len() == count {
                return w;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!(
            "timed out waiting for {count} windows (got {:?})",
            self.windows()
        );
    }

    fn win_by_title(&self, title: &str) -> Value {
        self.windows()
            .into_iter()
            .find(|w| w["title"] == title)
            .unwrap_or_else(|| panic!("missing window `{title}` in {:?}", self.windows()))
    }
}

impl Drop for E2eEnv {
    fn drop(&mut self) {
        drop(self.client.take());
        if let Some(mut s) = self.stile.take() {
            let _ = s.kill();
            let _ = s.wait();
        }
        let _ = self.river.kill();
        let _ = self.river.wait();
        let _ = fs::remove_dir_all(&self.runtime_dir);
    }
}

#[test]
fn e2e_tiling_navigation_rules_resize_place_oversized_and_close() {
    let cfg = "version = 1\n[[window_rules]]\napp_id = \"google-chrome\"\nfloating = true\n";
    let mut env = E2eEnv::start("nested", "2", cfg);

    env.client
        .as_mut()
        .unwrap()
        .spawn_window("kitty", "term-1", None, None);
    env.wait_windows_count(1);
    env.client
        .as_mut()
        .unwrap()
        .spawn_window("kitty", "term-2", None, None);
    env.wait_windows_count(2);

    let w1 = env.win_by_title("term-1");
    let w2 = env.win_by_title("term-2");
    assert_eq!(w1["placement"], "tiled");
    assert_eq!(w2["placement"], "tiled");
    assert_eq!(w1["visible"], true);
    assert_eq!(w2["visible"], true);
    let r1_before = w1["requested_rect"]["width"].as_i64().unwrap();

    // Navigation & split toggle
    env.cli(&["focus", "left"]);
    assert!(env.win_by_title("term-1")["focused"].as_bool().unwrap());
    env.cli(&["focus", "left"]); // wraps to term-2
    assert!(env.win_by_title("term-2")["focused"].as_bool().unwrap());
    env.cli(&["split", "toggle"]);
    assert!(
        env.win_by_title("term-1")["requested_rect"]["width"]
            .as_i64()
            .unwrap()
            > r1_before
    );
    env.cli(&["split", "toggle"]); // return to horizontal split

    // Public JSON exposes window IDs without internal NodeId / selected_node fields
    assert!(
        env.cli(&["get", "state"])["result"]
            .get("selected_node")
            .is_none()
    );
    let tree = env.cli(&["get", "tree"])["result"].clone();
    assert!(tree.get("selected_node").is_none());
    assert!(tree["workspaces"][0]["root"].get("id").is_none());
    assert!(w1.get("node").is_none() && w1.get("selected").is_none());

    env.cli(&["move", "left"]);

    // Oversized refusing window stays bounded within usable area without stalling
    env.client
        .as_mut()
        .unwrap()
        .spawn_window("kitty", "oversized", None, Some((3000, 3000)));
    env.wait_windows_count(3);
    let ow = env.win_by_title("oversized");
    assert!(ow["requested_rect"]["width"].as_i64().unwrap() <= 1280);

    // Declarative atomic tree rearrangement via `stile tree set`
    let id1 = w1["id"].as_str().unwrap().to_owned();
    let id2 = w2["id"].as_str().unwrap().to_owned();
    let id3 = ow["id"].as_str().unwrap().to_owned();
    let bad_tree = serde_json::json!({
        "axis": "horizontal",
        "children": [{ "window": &id1 }, { "window": &id2 }],
    })
    .to_string();
    let (bad_ok, bad_resp) = env.cli_raw(&["tree", "set", "--workspace", "1", "--json", &bad_tree]);
    assert!(!bad_ok && bad_resp["ok"] == false);
    assert_eq!(
        env.win_by_title("oversized")["requested_rect"],
        ow["requested_rect"]
    );

    let new_tree = serde_json::json!({
        "axis": "horizontal",
        "children": [
            { "window": &id1, "weight": 3.0 },
            { "axis": "vertical", "weight": 1.0, "children": [
                { "window": &id3 },
                { "window": &id2 }
            ]}
        ]
    })
    .to_string();
    let set_resp = env.cli(&["tree", "set", "--workspace", "1", "--json", &new_tree]);
    assert_eq!(set_resp["result"]["changed"], true);
    assert_eq!(
        env.win_by_title("term-1")["requested_rect"]["width"]
            .as_i64()
            .unwrap(),
        960
    );
    assert!(
        env.win_by_title("oversized")["requested_rect"]["y"]
            .as_i64()
            .unwrap()
            < env.win_by_title("term-2")["requested_rect"]["y"]
                .as_i64()
                .unwrap()
    );

    // google-chrome window rule -> starts floating
    env.client
        .as_mut()
        .unwrap()
        .spawn_window("google-chrome", "chrome-1", None, None);
    env.wait_windows_count(4);
    let cw = env.win_by_title("chrome-1");
    assert_eq!(cw["placement"], "floating");
    let c_id = cw["id"].as_str().unwrap().to_owned();
    env.cli(&["close", "--window", &c_id]);
    env.wait_windows_count(3);
}

#[test]
fn e2e_floating_stash_and_fullscreen_transient_dialog() {
    let mut env = E2eEnv::start("nested", "1", "version = 1\n");

    let f1 = env
        .client
        .as_mut()
        .unwrap()
        .spawn_window("app", "f1", None, None);
    let _f2 = env
        .client
        .as_mut()
        .unwrap()
        .spawn_window("app", "f2", None, None);
    let _f3 = env
        .client
        .as_mut()
        .unwrap()
        .spawn_window("app", "f3", None, None);
    env.wait_windows_count(3);

    for t in ["f1", "f2", "f3"] {
        let id = env.win_by_title(t)["id"].as_str().unwrap().to_owned();
        env.cli(&["floating", "on", "--window", &id]);
    }
    let f1_id = env.win_by_title("f1")["id"].as_str().unwrap().to_owned();
    env.cli(&[
        "window",
        "geometry",
        "--window",
        &f1_id,
        "--json",
        r#"{"x":20,"y":30,"width":400,"height":300}"#,
    ]);
    assert_eq!(env.win_by_title("f1")["requested_rect"]["width"], 400);

    // Reject window geometry on a tiled window
    let parent_h = env
        .client
        .as_mut()
        .unwrap()
        .spawn_window("app", "parent", None, None);
    env.wait_windows_count(4);
    let pid = env.win_by_title("parent")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (geom_ok, _) = env.cli_raw(&[
        "window",
        "geometry",
        "--window",
        &pid,
        "--json",
        r#"{"x":0,"y":0,"width":200,"height":200}"#,
    ]);
    assert!(!geom_ok);

    // Stash across 3 floats and restore
    env.cli(&["floats", "stash"]);
    assert_eq!(env.cli(&["get", "state"])["result"]["stash_count"], 3);
    assert_eq!(env.win_by_title("f1")["placement"], "stashed");
    env.cli(&["floats", "restore"]);
    assert_eq!(env.cli(&["get", "state"])["result"]["stash_count"], 0);
    assert_eq!(env.win_by_title("f1")["placement"], "floating");
    env.client.as_ref().unwrap().close_window(f1);
    let _ = env.wait_windows_count(3);

    // Fullscreen parent temporarily demoted by transient child, then restored
    env.cli(&["fullscreen", "on", "--window", &pid]);
    assert_eq!(env.win_by_title("parent")["fullscreen"], true);
    assert_eq!(env.win_by_title("parent")["native_fullscreen"], true);

    let child_h = env
        .client
        .as_mut()
        .unwrap()
        .spawn_window("app", "dialog", Some(parent_h), None);
    env.wait_windows_count(4);
    let parent_during = env.win_by_title("parent");
    let child_during = env.win_by_title("dialog");
    assert_eq!(parent_during["fullscreen"], true);
    assert_eq!(parent_during["native_fullscreen"], false);
    assert_eq!(child_during["visible"], true);
    assert_eq!(child_during["focused"], true);

    env.client.as_ref().unwrap().close_window(child_h);
    env.wait_windows_count(3);
    let parent_after = env.win_by_title("parent");
    assert_eq!(parent_after["fullscreen"], true);
    assert_eq!(parent_after["native_fullscreen"], true);
}

#[test]
fn e2e_multi_output_layer_shell_reload_no_deadlock_and_slow_sub() {
    let cfg = "version = 1\n[session]\nexec_always = [[\"stile\", \"get\", \"state\"]]\n";
    let mut env = E2eEnv::start("desktop", "2", cfg);

    env.client
        .as_mut()
        .unwrap()
        .spawn_window("app", "main-win", None, None);
    env.wait_windows_count(1);

    // Multi-output operations + power + batch configure
    env.cli(&["workspace", "next-on-output"]);
    env.cli(&[
        "outputs",
        "swap-workspaces",
        "HEADLESS-1",
        "HEADLESS-2",
        "--warp",
    ]);
    env.cli(&["output", "focus", "right"]);
    env.cli(&["output", "power", "off", "HEADLESS-1"]);
    env.cli(&["output", "power", "on", "HEADLESS-1"]);

    // Layer-shell exclusive focus + non-exclusive usable_rect
    let layer_h = env
        .client
        .as_mut()
        .unwrap()
        .spawn_layer(40, KeyboardInteractivity::Exclusive);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let st = env.cli(&["get", "state"])["result"].clone();
        let outs = env.cli(&["get", "outputs"])["result"]
            .as_array()
            .unwrap()
            .clone();
        let shrunk = outs
            .iter()
            .any(|o| o["usable_rect"]["height"].as_i64().unwrap_or(9999) < 720);
        if st["exclusive_layer_focus"] == true && shrunk {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        env.cli(&["get", "state"])["result"]["exclusive_layer_focus"],
        true
    );

    env.client.as_ref().unwrap().close_layer(layer_h);
    let deadline2 = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline2 {
        if env.cli(&["get", "state"])["result"]["exclusive_layer_focus"] == false {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        env.cli(&["get", "state"])["result"]["exclusive_layer_focus"],
        false
    );

    // Slow non-reading subscriber with small RCVBUF is evicted without stalling IPC
    let mut slow = UnixStream::connect(&env.sock_path).unwrap();
    let _ = sockopt::set_socket_recv_buffer_size(&slow, 1024);
    slow.write_all(br#"{"version":1,"id":1,"command":{"op":"subscribe","topics":["workspace"]}}"#)
        .unwrap();
    slow.write_all(b"\n").unwrap();
    slow.flush().unwrap();

    let mut ctl = UnixStream::connect(&env.sock_path).unwrap();
    let mut ctl_r = BufReader::new(ctl.try_clone().unwrap());
    let mut ctl_line = String::new();
    for i in 0..800u64 {
        let ws = if i % 2 == 0 { 3 } else { 4 };
        let req = format!(
            "{{\"version\":1,\"id\":{},\"command\":{{\"op\":\"workspace\",\"target\":{ws}}}}}\n",
            i + 1
        );
        ctl.write_all(req.as_bytes()).unwrap();
        ctl.flush().unwrap();
        ctl_line.clear();
        ctl_r.read_line(&mut ctl_line).unwrap();
    }
    // Invalid reload leaves config active; valid reload with IPC-calling exec_always completes without deadlock!
    fs::write(&env.cfg_path, "version = 999\n").unwrap();
    let (bad_ok, bad_res) = env.cli_raw(&["reload"]);
    assert!(!bad_ok);
    assert_eq!(bad_res["error"]["code"], "invalid_config");
    fs::write(&env.cfg_path, cfg).unwrap();
    assert_eq!(env.cli(&["reload"])["ok"], true);
    let mut drain_buf = String::new();
    let _ = slow.set_read_timeout(Some(Duration::from_millis(100)));
    let mut reader = BufReader::new(slow);
    let mut drained = 0usize;
    while reader.read_line(&mut drain_buf).unwrap_or(0) > 0 {
        drained += 1;
        drain_buf.clear();
    }
    assert!(
        drained < 800,
        "expected slow subscriber eviction before 800 messages, got {drained}"
    );

    drop(ctl);
    drop(env.client.take());
    assert_eq!(env.cli(&["exit"])["ok"], true);
    let exit_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < exit_deadline {
        if let Ok(Some(st)) = env.river.try_wait() {
            assert!(st.success());
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("river did not exit after `stile exit`");
}

#[test]
fn e2e_restart_preserves_layout_and_skips_hooks() {
    let probe_dir = std::env::temp_dir().join(format!(
        "stile-restart-probe-{}-{}",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&probe_dir).unwrap();
    let exec_log = probe_dir.join("exec.log");
    let always_log = probe_dir.join("always.log");

    let cfg = format!(
        "version = 1\n[session]\nexec = [[\"sh\", \"-c\", \"printf x >> '{}'\"]]\nexec_always = [[\"sh\", \"-c\", \"printf a >> '{}'\"]]\n",
        exec_log.display(),
        always_log.display()
    );
    let mut env = E2eEnv::start("desktop", "2", &cfg);

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if fs::read_to_string(&exec_log).ok().as_deref() == Some("x")
            && fs::read_to_string(&always_log).ok().as_deref() == Some("a")
        {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(fs::read_to_string(&exec_log).ok().as_deref(), Some("x"));
    assert_eq!(fs::read_to_string(&always_log).ok().as_deref(), Some("a"));

    for title in ["t1", "t2", "t3", "flt", "stsh", "w2"] {
        env.client
            .as_mut()
            .unwrap()
            .spawn_window("app", title, None, None);
    }
    env.wait_windows_count(6);

    let w2_id = env.win_by_title("w2")["id"].as_str().unwrap().to_owned();
    env.cli(&["focus", "--window", &w2_id]);
    env.cli(&["move-to-workspace", "2"]);

    let stsh_id = env.win_by_title("stsh")["id"].as_str().unwrap().to_owned();
    env.cli(&["floating", "on", "--window", &stsh_id]);
    env.cli(&["floats", "stash"]);

    let flt_id = env.win_by_title("flt")["id"].as_str().unwrap().to_owned();
    env.cli(&["floating", "on", "--window", &flt_id]);
    env.cli(&[
        "window",
        "geometry",
        "--window",
        &flt_id,
        "--json",
        r#"{"x":40,"y":60,"width":420,"height":300}"#,
    ]);

    let id1 = env.win_by_title("t1")["id"].as_str().unwrap().to_owned();
    let id2 = env.win_by_title("t2")["id"].as_str().unwrap().to_owned();
    let id3 = env.win_by_title("t3")["id"].as_str().unwrap().to_owned();
    let tree_json = serde_json::json!({
        "axis": "horizontal",
        "children": [
            { "window": &id1, "weight": 3.0 },
            { "axis": "vertical", "weight": 1.0, "children": [
                { "window": &id2 },
                { "window": &id3 }
            ]}
        ]
    })
    .to_string();
    env.cli(&["tree", "set", "--workspace", "1", "--json", &tree_json]);
    env.cli(&["focus", "--window", &id2]);

    let r1_before = env.win_by_title("t1")["requested_rect"].clone();
    let r2_before = env.win_by_title("t2")["requested_rect"].clone();
    let r3_before = env.win_by_title("t3")["requested_rect"].clone();
    let flt_before = env.win_by_title("flt")["requested_rect"].clone();
    let rev_before = env.cli(&["get", "state"])["result"]["revision"]
        .as_u64()
        .unwrap();

    // Missing binary fails pre-check without interrupting active Stile.
    let (bad_ok, bad_resp) = env.cli_raw(&["restart", "--binary", "/nonexistent/stile-bin"]);
    assert!(!bad_ok);
    assert_eq!(bad_resp["error"]["code"], "invalid_binary");

    let upgraded = probe_dir.join("stile-upgraded");
    fs::copy(env!("CARGO_BIN_EXE_stile"), &upgraded).unwrap();
    fs::set_permissions(&upgraded, fs::Permissions::from_mode(0o755)).unwrap();

    let res = env.cli(&["restart", "--binary", &upgraded.to_string_lossy()]);
    assert_eq!(res["result"]["restarting"], true);

    let r_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let (true, v) = env.cli_raw(&["get", "state"])
            && v["result"]["revision"]
                .as_u64()
                .is_some_and(|r| r > rev_before)
        {
            break;
        }
        assert!(
            Instant::now() < r_deadline,
            "timed out waiting for restarted stile"
        );
        thread::sleep(Duration::from_millis(20));
    }

    assert_eq!(env.win_by_title("t1")["requested_rect"], r1_before);
    assert_eq!(env.win_by_title("t2")["requested_rect"], r2_before);
    assert_eq!(env.win_by_title("t3")["requested_rect"], r3_before);
    assert_eq!(env.win_by_title("flt")["placement"], "floating");
    assert_eq!(env.win_by_title("flt")["requested_rect"], flt_before);
    assert_eq!(env.win_by_title("stsh")["placement"], "stashed");
    assert_eq!(env.win_by_title("w2")["workspace"], 2);
    assert_eq!(env.win_by_title("t2")["focused"], true);
    assert_eq!(fs::read_to_string(&exec_log).ok().as_deref(), Some("x"));
    assert_eq!(fs::read_to_string(&always_log).ok().as_deref(), Some("a"));

    drop(env.client.take());
    assert_eq!(env.cli(&["exit"])["ok"], true);
    let _ = fs::remove_dir_all(&probe_dir);
}
