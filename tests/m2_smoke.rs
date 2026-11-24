use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

struct HeadlessSession {
    runtime_dir: PathBuf,
    wayland_display: String,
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
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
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
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn stile");

        let sock = runtime_dir
            .join(format!("stile-{wayland_display}"))
            .join("stile.sock");
        let s_deadline = Instant::now() + Duration::from_secs(5);
        while !sock.exists() {
            assert!(
                Instant::now() < s_deadline,
                "timed out waiting for stile.sock"
            );
            thread::sleep(Duration::from_millis(20));
        }

        Self {
            runtime_dir,
            wayland_display,
            river,
            stile: Some(stile),
        }
    }

    fn cli(&self, args: &[&str]) -> Value {
        let stile_bin = env!("CARGO_BIN_EXE_stile");
        let out = Command::new(stile_bin)
            .args(args)
            .env("XDG_RUNTIME_DIR", &self.runtime_dir)
            .env("WAYLAND_DISPLAY", &self.wayland_display)
            .output()
            .expect("run stile cli");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "stile {:?} failed: stdout={stdout} stderr={stderr}",
            args
        );
        serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("bad json `{stdout}`: {e}"))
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
