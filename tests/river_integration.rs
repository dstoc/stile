use std::collections::HashMap;
use std::fs;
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

struct WaylandApp {
    compositor: WlCompositor,
    shm: WlShm,
    xdg_wm_base: XdgWmBase,
    windows: HashMap<u64, ManagedWindow>,
    xdg_to_handle: HashMap<ObjectId, u64>,
    toplevel_to_handle: HashMap<ObjectId, u64>,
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
wayland_client::delegate_noop!(WaylandApp: ignore WlCompositor);
wayland_client::delegate_noop!(WaylandApp: ignore WlSurface);
wayland_client::delegate_noop!(WaylandApp: ignore WlShm);
wayland_client::delegate_noop!(WaylandApp: ignore WlShmPool);
wayland_client::delegate_noop!(WaylandApp: ignore WlBuffer);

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
        let mut state = WaylandApp {
            compositor,
            shm,
            xdg_wm_base,
            windows: HashMap::new(),
            xdg_to_handle: HashMap::new(),
            toplevel_to_handle: HashMap::new(),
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
                            if let Some((width, height)) = fixed_size {
                                tl.set_min_size(width, height);
                                tl.set_max_size(width, height);
                            }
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
    client: Option<WaylandDriver>,
    stile: Option<Child>,
    river: Child,
}

impl E2eEnv {
    fn start(outputs: &str, cfg_text: &str) -> Self {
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
            .args(["run", "--config"])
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
            client,
            stile: Some(stile),
            river,
        }
    }

    fn command(&self, cmd: Value) -> Value {
        self.cli(&["request", "--json", &cmd.to_string()])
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
    let mut env = E2eEnv::start("2", cfg);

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
    env.command(serde_json::json!({"op":"focus","direction":"left"}));
    assert!(env.win_by_title("term-1")["focused"].as_bool().unwrap());
    env.command(serde_json::json!({"op":"focus","direction":"left"})); // wraps to term-2
    assert!(env.win_by_title("term-2")["focused"].as_bool().unwrap());
    env.command(serde_json::json!({"op":"split","axis":"toggle"}));
    assert!(
        env.win_by_title("term-1")["requested_rect"]["width"]
            .as_i64()
            .unwrap()
            > r1_before
    );
    env.command(serde_json::json!({"op":"split","axis":"toggle"})); // return to horizontal split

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

    env.command(serde_json::json!({"op":"move","direction":"left"}));

    // A tiled client that advertises a fixed size before mapping and refuses
    // smaller configurations keeps its bounded tile allocation.
    env.client
        .as_mut()
        .unwrap()
        .spawn_window("kitty", "oversized", None, Some((3000, 3000)));
    env.wait_windows_count(3);
    let deadline = Instant::now() + Duration::from_secs(5);
    let ow = loop {
        let w = env.win_by_title("oversized");
        if w["observed_dimensions"] == serde_json::json!({"width":3000,"height":3000}) {
            break w;
        }
        assert!(Instant::now() < deadline, "missing client dimensions: {w}");
        thread::sleep(Duration::from_millis(15));
    };
    assert!(ow["requested_rect"]["width"].as_i64().unwrap() <= 1280);

    // Declarative atomic tree rearrangement via `stile tree set`
    let id1 = w1["id"].as_str().unwrap().to_owned();
    let id2 = w2["id"].as_str().unwrap().to_owned();
    let id3 = ow["id"].as_str().unwrap().to_owned();
    let bad_tree = serde_json::json!({
        "axis": "horizontal",
        "children": [{ "window": &id1 }, { "window": &id2 }],
    });
    let (bad_ok, bad_resp) = env.cli_raw(&[
        "request",
        "--json",
        &serde_json::json!({"op":"tree_set","workspace":1,"root":bad_tree}).to_string(),
    ]);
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
    });
    let set_resp = env.command(serde_json::json!({"op":"tree_set","workspace":1,"root":new_tree}));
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
    env.command(serde_json::json!({"op":"close","window":c_id}));
    env.wait_windows_count(3);
}

#[test]
fn e2e_floating_stash_and_fullscreen_transient_dialog() {
    let mut env = E2eEnv::start("1", "version = 1\n");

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
        env.command(serde_json::json!({"op":"floating","mode":"on","window":id}));
    }
    let f1_id = env.win_by_title("f1")["id"].as_str().unwrap().to_owned();
    env.command(serde_json::json!({"op":"window_geometry","window":f1_id,"rect":{"x":20,"y":30,"width":400,"height":300}}));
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
    let (geom_ok, _) = env.cli_raw(&["request","--json",&serde_json::json!({"op":"window_geometry","window":pid,"rect":{"x":0,"y":0,"width":200,"height":200}}).to_string()]);
    assert!(!geom_ok);

    // Stash across 3 floats and restore
    env.command(serde_json::json!({"op":"floats","mode":"stash"}));
    assert_eq!(env.cli(&["get", "state"])["result"]["stash_count"], 3);
    assert_eq!(env.win_by_title("f1")["placement"], "stashed");
    env.command(serde_json::json!({"op":"floats","mode":"restore"}));
    assert_eq!(env.cli(&["get", "state"])["result"]["stash_count"], 0);
    assert_eq!(env.win_by_title("f1")["placement"], "floating");
    env.client.as_ref().unwrap().close_window(f1);
    let _ = env.wait_windows_count(3);

    // Fullscreen parent temporarily demoted by transient child, then restored
    env.command(serde_json::json!({"op":"fullscreen","mode":"on","window":pid}));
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
