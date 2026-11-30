use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

struct HeadlessSession {
    runtime_dir: PathBuf,
    wayland_display: String,
    cfg_path: PathBuf,
    sock_path: PathBuf,
    river: Child,
    stile: Option<Child>,
}

impl HeadlessSession {
    fn start() -> Self {
        let river_bin = Path::new("/opt/tools/river-out/bin/river");
        assert!(river_bin.exists(), "missing River binary");

        let unique = format!(
            "stile-m2-{}-{}",
            std::process::id(),
            NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed),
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
            .env("WLR_HEADLESS_OUTPUTS", "2")
            .env("WLR_RENDERER", "pixman")
            .env(
                "LD_LIBRARY_PATH",
                "/opt/tools/river-out/lib/x86_64-linux-gnu",
            )
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn river");

        let deadline = Instant::now() + Duration::from_secs(5);
        let wayland_display = loop {
            if ready_file.exists() {
                let s = fs::read_to_string(&ready_file).unwrap_or_default();
                if !s.is_empty() && runtime_dir.join(&s).exists() {
                    break s;
                }
            }
            assert!(Instant::now() < deadline, "timed out waiting for river");
            thread::sleep(Duration::from_millis(20));
        };

        let stile_bin = env!("CARGO_BIN_EXE_stile");
        let cfg_path = runtime_dir.join("config.toml");
        fs::write(&cfg_path, "version = 1\n").unwrap();

        let stile = Command::new(stile_bin)
            .args(["run", "--session", "nested", "--config"])
            .arg(&cfg_path)
            .env("XDG_RUNTIME_DIR", &runtime_dir)
            .env("WAYLAND_DISPLAY", &wayland_display)
            .env("XKB_CONFIG_ROOT", "/usr/share/X11/xkb")
            .env("SWAYSOCK", "/tmp/stale-sway-socket")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn stile");

        let sock_path = runtime_dir
            .join(format!("stile-{wayland_display}"))
            .join("stile.sock");
        let s_deadline = Instant::now() + Duration::from_secs(5);
        while !sock_path.exists() {
            assert!(
                Instant::now() < s_deadline,
                "timed out waiting for stile.sock"
            );
            thread::sleep(Duration::from_millis(20));
        }

        Self {
            runtime_dir,
            wayland_display,
            cfg_path,
            sock_path,
            river,
            stile: Some(stile),
        }
    }

    fn cli_raw(&self, args: &[&str]) -> (Output, Value) {
        let stile_bin = env!("CARGO_BIN_EXE_stile");
        let out = Command::new(stile_bin)
            .args(args)
            .env("XDG_RUNTIME_DIR", &self.runtime_dir)
            .env("WAYLAND_DISPLAY", &self.wayland_display)
            .output()
            .expect("run stile cli");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let val = serde_json::from_str(&stdout).unwrap_or_else(|e| {
            panic!(
                "bad json `{stdout}` (stderr={}): {e}",
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (out, val)
    }

    fn cli(&self, args: &[&str]) -> Value {
        let (out, val) = self.cli_raw(args);
        assert!(
            out.status.success(),
            "stile {:?} failed: stdout={} stderr={}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        val
    }
}

impl Drop for HeadlessSession {
    fn drop(&mut self) {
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
fn m2_headless_stile_run_outputs_and_exit() {
    let mut sess = HeadlessSession::start();

    let outputs = sess.cli(&["get", "outputs"]);
    assert!(outputs["ok"].as_bool().unwrap());
    let arr = outputs["result"].as_array().unwrap();
    assert_eq!(arr.len(), 2);

    // Batch configure HEADLESS-1 and HEADLESS-2 with negative coordinate normalization and transform.
    let cfg_batch = serde_json::json!([
        {"name": "HEADLESS-1", "transform": "180", "position": [-1280, 0], "scale": 1.0},
        {"name": "HEADLESS-2", "transform": "normal", "position": [0, 0], "scale": 1.0}
    ])
    .to_string();
    let cfg_res = sess.cli(&["outputs", "configure", "--json", &cfg_batch]);
    assert!(
        cfg_res["ok"].as_bool().unwrap(),
        "configure failed: {cfg_res}"
    );

    let outputs_after = sess.cli(&["get", "outputs"]);
    let h1 = outputs_after["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["name"] == "HEADLESS-1")
        .unwrap();
    assert_eq!(h1["position"], serde_json::json!([0, 0]));
    assert_eq!(h1["transform"], "180");

    // A later patch must use the original, unnormalized position of the other output.
    sess.cli(&[
        "output",
        "configure",
        "--json",
        r#"{"name":"HEADLESS-1","scale":1.0}"#,
    ]);
    sess.cli(&[
        "output",
        "configure",
        "--json",
        r#"{"name":"HEADLESS-2","position":[-640,0]}"#,
    ]);
    let layout = sess.cli(&["get", "outputs"]);
    let heads = layout["result"].as_array().unwrap();
    for (name, x) in [("HEADLESS-1", 0), ("HEADLESS-2", 640)] {
        let head = heads.iter().find(|h| h["name"] == name).unwrap();
        assert_eq!(head["position"], serde_json::json!([x, 0]));
    }

    for (batch, expected) in [
        (
            r#"[{"name":"HEADLESS-1","enabled":false},{"name":"HEADLESS-2","enabled":false}]"#,
            "last enabled output",
        ),
        (r#"[{"name":"unplugged","enabled":true}]"#, "unknown output"),
        (
            r#"[{"name":"HEADLESS-1","position":[-2147483648,0]},{"name":"HEADLESS-2","position":[0,0]}]"#,
            "exceeds i32 bounds",
        ),
    ] {
        let (out, err) = sess.cli_raw(&["outputs", "configure", "--json", batch]);
        assert!(!out.status.success());
        assert!(
            err["error"]["message"].as_str().unwrap().contains(expected),
            "{err}"
        );
    }
    assert_eq!(sess.cli(&["get", "outputs"])["result"], layout["result"]);

    // Soft power off and back on.
    let p_off = sess.cli(&["output", "power", "off", "HEADLESS-1"]);
    assert!(p_off["ok"].as_bool().unwrap());
    let p_on = sess.cli(&["output", "power", "on", "HEADLESS-1"]);
    assert!(p_on["ok"].as_bool().unwrap());

    let ws_switch = sess.cli(&["workspace", "4"]);
    assert!(ws_switch["ok"].as_bool().unwrap());

    let state = sess.cli(&["get", "state"]);
    assert_eq!(state["result"]["focused_workspace"], 4);

    let exit = sess.cli(&["exit"]);
    assert!(exit["ok"].as_bool().unwrap());

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Ok(Some(st)) = sess.river.try_wait() {
            assert!(st.success());
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("river did not exit after `stile exit`");
}

#[test]
fn m4a_capabilities_spawn_passthrough_and_live_reload() {
    let mut sess = HeadlessSession::start();

    let caps = sess.cli(&["get", "capabilities"])["result"].clone();
    assert!(caps["river_layer_shell_v1"].as_u64().unwrap() >= 1);
    assert!(caps["river_xkb_bindings_v1"].as_u64().unwrap() >= 3);
    assert!(caps["river_input_manager_v1"].as_u64().unwrap() >= 1);
    assert!(caps["river_xkb_config_v1"].as_u64().unwrap() >= 1);
    assert!(caps["river_libinput_config_v1"].as_u64().unwrap() >= 1);

    // Switch workspace so we can verify reload preserves state.
    assert!(sess.cli(&["workspace", "4"])["ok"].as_bool().unwrap());

    // Subscribe to passthrough + config events.
    let mut sub_stream = UnixStream::connect(&sess.sock_path).expect("connect subscribe");
    sub_stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    sub_stream
        .write_all(
            br#"{"version":1,"id":1,"command":{"op":"subscribe","topics":["passthrough","config"]}}"#,
        )
        .unwrap();
    sub_stream.write_all(b"\n").unwrap();
    let mut reader = BufReader::new(sub_stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let snap: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(snap["event"], "snapshot");

    // Verify Spawn sets STILE_SOCKET and strips SWAYSOCK.
    let marker = sess.runtime_dir.join("spawn_env.txt");
    let script = format!(
        "printf '%s|%s' \"$STILE_SOCKET\" \"${{SWAYSOCK:-MISSING}}\" > '{}'",
        marker.display()
    );
    let spawn_json = serde_json::json!({
        "op": "spawn",
        "argv": ["sh", "-c", script]
    })
    .to_string();
    let sp = sess.cli(&["request", "--json", &spawn_json]);
    assert!(sp["ok"].as_bool().unwrap());
    let deadline = Instant::now() + Duration::from_secs(3);
    while !marker.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let env_txt = fs::read_to_string(&marker).expect("spawn marker missing");
    assert_eq!(env_txt, format!("{}|MISSING", sess.sock_path.display()));

    // Verify bindings_passthrough toggle and event emission.
    assert!(
        sess.cli(&["bindings", "passthrough", "toggle"])["ok"]
            .as_bool()
            .unwrap()
    );
    assert_eq!(sess.cli(&["get", "state"])["result"]["passthrough"], true);
    line.clear();
    reader.read_line(&mut line).unwrap();
    let pass_ev: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(pass_ev["event"], "passthrough");
    assert_eq!(pass_ev["data"]["passthrough"], true);
    assert!(
        sess.cli(&["bindings", "passthrough", "off"])["ok"]
            .as_bool()
            .unwrap()
    );
    line.clear();
    reader.read_line(&mut line).unwrap();

    // Verify invalid reload preserves active config and does not disconnect IPC.
    fs::write(&sess.cfg_path, "version = 999\n").unwrap();
    let (bad_out, bad_val) = sess.cli_raw(&["reload"]);
    assert!(!bad_out.status.success());
    assert_eq!(bad_val["ok"], false);
    assert_eq!(bad_val["error"]["code"], "invalid_config");
    assert_eq!(
        sess.cli(&["get", "state"])["result"]["focused_workspace"],
        4
    );

    // Verify valid reload preserves workspace, updates generation, and emits config event.
    fs::write(
        &sess.cfg_path,
        "version = 1\n[cursor]\nsize = 32\n[bindings.press]\n\"Mod+h\" = { command = { op = \"focus\", direction = \"left\" } }\n",
    )
    .unwrap();
    let ok_reload = sess.cli(&["reload"]);
    assert!(ok_reload["ok"].as_bool().unwrap());
    assert_eq!(ok_reload["result"]["config_generation"], 2);
    assert_eq!(
        sess.cli(&["get", "state"])["result"]["focused_workspace"],
        4
    );
    line.clear();
    reader.read_line(&mut line).unwrap();
    let cfg_ev: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(cfg_ev["event"], "config");
    assert_eq!(cfg_ev["data"]["config_generation"], 2);

    assert!(sess.cli(&["exit"])["ok"].as_bool().unwrap());
    let exit_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < exit_deadline {
        if let Ok(Some(st)) = sess.river.try_wait() {
            assert!(st.success());
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("river did not exit after `stile exit`");
}

#[test]
fn seat_recreation_reconciles_bindings_and_cursor() {
    use stile::protocol::river_input_management_v1::{
        river_input_device_v1::RiverInputDeviceV1,
        river_input_manager_v1::{self, RiverInputManagerV1},
    };
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        globals::{GlobalListContents, registry_queue_init},
        protocol::wl_registry::{self, WlRegistry},
    };

    struct Probe;
    impl Dispatch<WlRegistry, GlobalListContents> for Probe {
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
    impl Dispatch<RiverInputManagerV1, ()> for Probe {
        fn event(
            _: &mut Self,
            _: &RiverInputManagerV1,
            _: river_input_manager_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
        wayland_client::event_created_child!(Probe, RiverInputManagerV1, [
            river_input_manager_v1::EVT_INPUT_DEVICE_OPCODE => (RiverInputDeviceV1, ())
        ]);
    }
    wayland_client::delegate_noop!(Probe: ignore RiverInputDeviceV1);

    let session = HeadlessSession::start();
    let sock = UnixStream::connect(session.runtime_dir.join(&session.wayland_display)).unwrap();
    let conn = Connection::from_socket(sock).unwrap();
    let (globals, mut queue) = registry_queue_init::<Probe>(&conn).unwrap();
    let manager: RiverInputManagerV1 = globals.bind(&queue.handle(), 1..=1, ()).unwrap();
    let seat_count = || {
        globals
            .contents()
            .with_list(|g| g.iter().filter(|g| g.interface == "wl_seat").count())
    };
    let initial = seat_count();
    assert_eq!(initial, 1);

    fs::write(
        &session.cfg_path,
        r#"version = 1
[cursor]
theme = "default"
size = 28
[bindings.press]
"F6" = { command = { op = "workspace", target = 2 } }
"#,
    )
    .unwrap();

    // Reuse the same name with fresh River objects. Each manage-phase command
    // gives Stile a chance to handle the preceding seat event.
    for workspace in ["2", "3"] {
        manager.create_seat("temporary".to_owned());
        queue.roundtrip(&mut Probe).unwrap();
        assert_eq!(seat_count(), initial + 1);
        session.cli(&["reload"]);
        manager.destroy_seat("temporary".to_owned());
        queue.roundtrip(&mut Probe).unwrap();
        assert_eq!(seat_count(), initial);
        session.cli(&["workspace", workspace]);
        assert_eq!(
            session.cli(&["get", "state"])["result"]["focused_workspace"],
            workspace.parse::<u32>().unwrap()
        );
    }
}

#[test]
fn ipc_resumes_large_replies_and_processes_pipelined_requests() {
    let session = HeadlessSession::start();
    let app_id = "x".repeat(512 * 1024);
    let config = format!("version = 1\n[[window_rules]]\napp_id = \"{app_id}\"\nfloating = true\n");
    fs::write(&session.cfg_path, config).unwrap();
    session.cli(&["reload"]);

    let mut peer = UnixStream::connect(&session.sock_path).unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    peer.set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let padding = " ".repeat(100 * 1024);
    for id in 1..=3 {
        writeln!(
            peer,
            r#"{{"version":1,"id":{id},"command":{{"op":"get","what":"config"}}}}{padding}"#
        )
        .unwrap();
    }
    // Another client remains responsive while large replies wait for this reader.
    session.cli(&["get", "state"]);
    let mut reader = BufReader::new(peer);
    for id in 1..=3 {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], id);
        assert_eq!(reply["result"]["window_rules"][0]["app_id"], app_id);
    }
}
