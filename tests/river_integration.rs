#[path = "river_integration/client.rs"]
mod client;
#[path = "river_integration/float_focus.rs"]
mod float_focus;
#[path = "river_integration/input.rs"]
mod input;
#[path = "river_integration/pointer.rs"]
mod pointer;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use client::WaylandDriver;
use rustix::net::sockopt;
use serde_json::{Value, json};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::KeyboardInteractivity;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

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
        Self::start_with(mode, outputs, cfg_text, "headless", false)
    }

    fn start_with(mode: &str, outputs: &str, cfg_text: &str, backends: &str, trace: bool) -> Self {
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
            .env("WLR_BACKENDS", backends)
            .env("WLR_HEADLESS_OUTPUTS", outputs)
            .env("WLR_RENDERER", "pixman")
            .env(
                "LD_LIBRARY_PATH",
                "/opt/tools/river-out/lib/x86_64-linux-gnu",
            )
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(fs::File::create(runtime_dir.join("river.log")).unwrap())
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
            assert!(
                Instant::now() < deadline,
                "river startup timeout: {}",
                fs::read_to_string(runtime_dir.join("river.log")).unwrap()
            );
            thread::sleep(Duration::from_millis(20));
        };

        let cfg_path = runtime_dir.join("config.toml");
        fs::write(&cfg_path, cfg_text).unwrap();
        let stile_bin = env!("CARGO_BIN_EXE_stile");
        let mut command = Command::new(stile_bin);
        command.stderr(Stdio::null());
        if trace {
            command
                .env("WAYLAND_DEBUG", "client")
                .stderr(fs::File::create(runtime_dir.join("stile.trace")).unwrap());
        }
        let stile = command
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

    fn subscribe(&self, topics: &[&str]) -> impl Iterator<Item = Value> + use<> {
        let mut stream = UnixStream::connect(&self.sock_path).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let command = json!({"op":"subscribe","topics":topics});
        writeln!(stream, "{}", json!({"version":1,"id":1,"command":command})).unwrap();
        BufReader::new(stream)
            .lines()
            .map(|line| serde_json::from_str::<Value>(&line.unwrap()).unwrap())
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

    fn wait_for_parent(&self, window_id: &Value, parent_id: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(child) = self
                .windows()
                .into_iter()
                .find(|w| w["id"] == *window_id && w["parent"] == parent_id)
            {
                return child;
            }
            assert!(Instant::now() < deadline, "missing late parent event");
            thread::sleep(Duration::from_millis(10));
        }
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
    let cfg = "version = 1\n[mouse]\nfocus_follows_mouse = false\n[[window_rules]]\napp_id = \"google-chrome\"\nfloating = true\n";
    let mut env = E2eEnv::start("nested", "2", cfg);

    let handle = env
        .client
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

    // A client-initiated commit changes observed dimensions in a render-only sequence.
    // Its tile and stack position still come from the last manage sequence.
    env.client.as_ref().unwrap().draw(handle, 277, 213);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let current = env.win_by_title("term-1");
        if current["observed_dimensions"] == serde_json::json!({"width": 277, "height": 213}) {
            assert_eq!(current["requested_rect"], w1["requested_rect"]);
            break;
        }
        assert!(Instant::now() < deadline, "client redraw was not observed");
        thread::sleep(Duration::from_millis(20));
    }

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
fn late_parent_floats_dialog_on_the_parents_workspace() {
    let mut env = E2eEnv::start("nested", "1", "version = 1\n");
    let parent = env
        .client
        .as_mut()
        .unwrap()
        .spawn_window("app", "parent", None, None);
    env.wait_windows_count(1);
    let parent_id = env.win_by_title("parent")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    env.cli(&["floating", "on", "--window", &parent_id]);
    env.cli(&["fullscreen", "on", "--window", &parent_id]);
    env.cli(&["workspace", "2"]);
    let client = env.client.as_mut().unwrap();
    client.spawn_window("app", "other", None, None);
    let child = client.spawn_window("app", "unparented", None, None);
    env.wait_windows_count(3);
    let initial = env.win_by_title("unparented");
    assert!(initial["parent"].is_null());
    assert_eq!(initial["placement"], "tiled");
    assert_eq!(initial["workspace"], 2);
    assert_eq!(initial["focused"], true);

    env.client
        .as_ref()
        .unwrap()
        .set_window_parent(child, Some(parent), "dialog");
    let dialog = env.wait_for_parent(&initial["id"], &parent_id);
    assert_eq!(dialog["placement"], "floating");
    assert_eq!(dialog["workspace"], 1);
    assert_eq!(dialog["visible"], false);
    assert_eq!(env.win_by_title("other")["focused"], true);
    env.cli(&["workspace", "1"]);
    assert_eq!(env.win_by_title("dialog")["focused"], true);
    let parent_fullscreen = env.win_by_title("parent");
    assert_eq!(parent_fullscreen["fullscreen"], true);
    assert_eq!(parent_fullscreen["native_fullscreen"], false);
    env.client.as_ref().unwrap().close_window(child);
    env.wait_windows_count(2);
    let restored = env.win_by_title("parent");
    assert_eq!(restored["native_fullscreen"], true);
    assert_eq!(restored["focused"], true);
}

#[test]
fn late_parent_preserves_explicit_tiling_and_workspace_moves() {
    let mut env = E2eEnv::start("nested", "1", "version = 1\n");
    let parent = env
        .client
        .as_mut()
        .unwrap()
        .spawn_window("app", "parent", None, None);
    env.wait_windows_count(1);
    let parent_row = env.win_by_title("parent");
    let parent_id = parent_row["id"].as_str().unwrap();
    env.cli(&["workspace", "2"]);

    for (count, title, command, workspace) in [
        (2, "kept tiled", ["floating", "off"], 2),
        (3, "moved", ["move-to-workspace", "3"], 3),
    ] {
        let child = env
            .client
            .as_mut()
            .unwrap()
            .spawn_window("app", title, None, None);
        env.wait_windows_count(count);
        let initial = env.win_by_title(title);
        assert_eq!(initial["focused"], true);
        env.cli(&command);
        env.client
            .as_ref()
            .unwrap()
            .set_window_parent(child, Some(parent), title);
        let dialog = env.wait_for_parent(&initial["id"], parent_id);
        assert_eq!(dialog["placement"], "tiled");
        assert_eq!(dialog["workspace"], workspace);
    }
}

#[test]
fn restoring_a_parent_leaves_a_detached_child_stashed() {
    let mut env = E2eEnv::start("nested", "1", "version = 1\n");
    let client = env.client.as_mut().unwrap();
    let parent = client.spawn_window("app", "parent", None, None);
    let child = client.spawn_window("app", "child", Some(parent), None);
    env.wait_windows_count(2);
    let parent_id = env.win_by_title("parent")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let child_row = env.win_by_title("child");
    assert_eq!(child_row["parent"], parent_id);
    env.cli(&["floating", "on", "--window", &parent_id]);
    env.cli(&["floats", "stash"]);

    // Seeing the new title means Stile received the client's detach request.
    env.client
        .as_ref()
        .unwrap()
        .set_window_parent(child, None, "detached");
    let deadline = Instant::now() + Duration::from_secs(3);
    while !env.windows().iter().any(|w| w["title"] == "detached") {
        assert!(Instant::now() < deadline, "missing title after detach");
        thread::sleep(Duration::from_millis(10));
    }
    env.cli(&["floats", "restore", "--window", &parent_id]);
    assert_eq!(
        env.cli(&["get", "floats"])["result"]["stashed"],
        json!([child_row["id"]])
    );
    assert!(env.win_by_title("detached")["parent"].is_null());
    assert_eq!(env.win_by_title("parent")["focused"], true);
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
fn e2e_workspace_and_output_subscriptions_follow_the_desktop() {
    let mut env = E2eEnv::start(
        "nested",
        "2",
        "version = 1\n[mouse]\nfocus_follows_mouse = false\n",
    );
    let window = env
        .client
        .as_mut()
        .unwrap()
        .spawn_window("app", "move-me", None, None);
    env.wait_windows_count(1);
    env.cli(&["workspace", "1"]);

    let mut events = env.subscribe(&["workspace", "output", "modifiers"]);
    let initial = events.next().unwrap();
    let visible = json!([
        {"number":1,"output":"HEADLESS-1","visible":true},
        {"number":2,"output":"HEADLESS-2","visible":true},
    ]);
    assert_eq!(initial["event"], "snapshot");
    assert_eq!(initial["data"]["focused_workspace"], 1);
    assert!(initial["data"]["mod_mask"].is_u64());
    assert_eq!(initial["data"]["active_modifiers"], 0);
    assert_eq!(initial["data"]["workspaces"], visible);
    assert_eq!(
        initial["data"]["outputs"],
        env.cli(&["get", "outputs"])["result"]
    );

    // Sending a window without following it allocates an invisible workspace.
    let moved = env.cli(&["move-to-workspace", "7"]);
    let allocated = events.next().unwrap();
    assert_eq!(allocated["event"], "workspace");
    assert_eq!(allocated["revision"], moved["revision"]);
    assert_eq!(allocated["data"]["focused_workspace"], 1);
    let mut with_hidden = visible.clone();
    with_hidden
        .as_array_mut()
        .unwrap()
        .push(json!({"number":7,"output":"HEADLESS-1","visible":false}));
    assert_eq!(allocated["data"]["workspaces"], with_hidden);

    // A reconnect sees the same state, without waiting for another change.
    let replay = env.subscribe(&[]).next().unwrap();
    assert_eq!(replay["event"], "snapshot");
    assert_eq!(replay["data"]["workspaces"], with_hidden);
    assert_eq!(replay["data"]["outputs"], initial["data"]["outputs"]);

    env.client.as_ref().unwrap().close_window(window);
    let pruned = events.next().unwrap();
    assert_eq!(pruned["event"], "workspace");
    assert_eq!(pruned["data"]["focused_workspace"], 1);
    assert_eq!(pruned["data"]["workspaces"], visible);

    // Swapping preserves the focused number and changes both output assignments.
    let swap = env.cli(&["outputs", "swap-workspaces"]);
    let mut changes = [events.next().unwrap(), events.next().unwrap()];
    changes.sort_by_key(|e| e["event"].as_str().unwrap().to_owned());
    let [output, workspace] = changes;
    assert_eq!(workspace["event"], "workspace");
    assert_eq!(workspace["revision"], swap["revision"]);
    assert_eq!(workspace["data"]["focused_workspace"], 1);
    assert_eq!(
        workspace["data"]["workspaces"],
        json!([
            {"number":1,"output":"HEADLESS-2","visible":true},
            {"number":2,"output":"HEADLESS-1","visible":true},
        ])
    );
    assert_eq!(output["event"], "output");
    assert_eq!(output["revision"], swap["revision"]);
    let outputs = &output["data"]["outputs"];
    assert_eq!(outputs, &env.cli(&["get", "outputs"])["result"]);
    assert_eq!(outputs[0]["visible_workspace"], 2);
    assert_eq!(outputs[1]["visible_workspace"], 1);

    // A 180-degree transform changes physical state while logical rectangles stay put.
    env.cli(&[
        "output",
        "configure",
        "--json",
        r#"{"name":"HEADLESS-1","transform":"180"}"#,
    ]);
    let configured = events.next().unwrap();
    assert_eq!(configured["event"], "output");
    assert_eq!(
        configured["data"]["outputs"],
        env.cli(&["get", "outputs"])["result"]
    );
    assert_eq!(configured["data"]["outputs"][0]["transform"], "180");
}

#[test]
fn e2e_subscriptions_follow_workspace_evacuation_and_return() {
    let mut env = E2eEnv::start("nested", "2", "version = 1\n");
    env.cli(&["workspace", "2"]);
    env.client
        .as_mut()
        .unwrap()
        .spawn_window("app", "returning", None, None);
    env.wait_windows_count(1);
    env.cli(&["move-to-workspace", "7"]);
    env.cli(&["workspace", "1"]);

    let mut workspaces = env.subscribe(&["workspace"]);
    let mut outputs = env.subscribe(&["output"]);
    assert_eq!(workspaces.next().unwrap()["event"], "snapshot");
    assert_eq!(outputs.next().unwrap()["event"], "snapshot");

    for enabled in [false, true] {
        let patch = json!({"name":"HEADLESS-2","enabled":enabled}).to_string();
        env.cli(&["output", "configure", "--json", &patch]);
        let owner = if enabled { "HEADLESS-2" } else { "HEADLESS-1" };
        let expected = json!([
            {"number":1,"output":"HEADLESS-1","visible":true},
            {"number":7,"output":owner,"visible":enabled},
        ]);
        let workspace = workspaces
            .find(|e| {
                assert_eq!(e["event"], "workspace");
                e["data"]["workspaces"] == expected
            })
            .unwrap();
        assert_eq!(workspace["data"]["focused_workspace"], 1);

        let visible = if enabled { json!(7) } else { Value::Null };
        let output = outputs
            .find(|e| {
                assert_eq!(e["event"], "output");
                let head = &e["data"]["outputs"][1];
                head["name"] == "HEADLESS-2"
                    && head["enabled"] == enabled
                    && head["visible_workspace"] == visible
            })
            .unwrap();
        assert_eq!(output["data"]["outputs"][0]["visible_workspace"], 1);
    }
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
        "version = 1\n[mouse]\nfocus_follows_mouse = false\n[session]\nexec = [[\"sh\", \"-c\", \"printf x >> '{}'\"]]\nexec_always = [[\"sh\", \"-c\", \"printf a >> '{}'\"]]\n",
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
        // The previous executable can still answer IPC while it shuts down.
        if fs::read_link(format!("/proc/{}/exe", env.stile.as_ref().unwrap().id()))
            .is_ok_and(|path| path == upgraded)
            && let (true, v) = env.cli_raw(&["get", "state"])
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
