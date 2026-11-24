use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct RiverHarness {
    runtime_dir: PathBuf,
    wayland_display: String,
    cfg_path: PathBuf,
    sock_path: PathBuf,
    river: Child,
    stile: Option<Child>,
}

impl RiverHarness {
    fn start(mode: &str, cfg_text: &str) -> Self {
        let river_bin = Path::new("/opt/tools/river-out/bin/river");
        assert!(river_bin.exists(), "missing River binary");

        let unique = format!(
            "stile-m4s-{}-{}",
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
            .env("WLR_HEADLESS_OUTPUTS", "1")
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

        let cfg_path = runtime_dir.join("config.toml");
        fs::write(&cfg_path, cfg_text).unwrap();
        let sock_path = runtime_dir
            .join(format!("stile-{wayland_display}"))
            .join("stile.sock");

        let mut harness = Self {
            runtime_dir,
            wayland_display,
            cfg_path,
            sock_path,
            river,
            stile: None,
        };
        harness.spawn_stile(mode);
        harness
    }

    fn spawn_stile(&mut self, mode: &str) {
        let stile_bin = env!("CARGO_BIN_EXE_stile");
        let stile = Command::new(stile_bin)
            .args(["run", "--session", mode, "--config"])
            .arg(&self.cfg_path)
            .env("XDG_RUNTIME_DIR", &self.runtime_dir)
            .env("WAYLAND_DISPLAY", &self.wayland_display)
            .env("XKB_CONFIG_ROOT", "/usr/share/X11/xkb")
            .env("DBUS_SESSION_BUS_ADDRESS", "")
            .env("DBUS_SYSTEM_BUS_ADDRESS", "unix:path=/nonexistent")
            .env_remove("SYSTEMD_EXEC_PID")
            .env("SWAYSOCK", "/tmp/stale-sway")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn stile");

        let deadline = Instant::now() + Duration::from_secs(5);
        while !self.sock_path.exists() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for stile.sock"
            );
            thread::sleep(Duration::from_millis(20));
        }
        self.stile = Some(stile);
    }

    fn cli(&self, args: &[&str]) -> (bool, Value) {
        let stile_bin = env!("CARGO_BIN_EXE_stile");
        let out = Command::new(stile_bin)
            .args(args)
            .env("XDG_RUNTIME_DIR", &self.runtime_dir)
            .env("WAYLAND_DISPLAY", &self.wayland_display)
            .output()
            .expect("run stile cli");
        let val = serde_json::from_slice(&out.stdout).unwrap_or_default();
        (out.status.success(), val)
    }
}

impl Drop for RiverHarness {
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

fn wait_file_eq(path: &Path, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if matches!(fs::read_to_string(path).as_deref(), Ok(s) if s == expected) {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!(
        "timed out waiting for {} == {:?} (got {:?})",
        path.display(),
        expected,
        fs::read_to_string(path)
    );
}

#[test]
fn desktop_exec_once_and_exec_always_on_valid_reload_only() {
    let probe_dir = std::env::temp_dir().join(format!(
        "stile-hook-probe-{}-{}",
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

    let mut h = RiverHarness::start("desktop", &cfg);
    wait_file_eq(&exec_log, "x");
    wait_file_eq(&always_log, "a");

    let (ok, caps) = h.cli(&["get", "capabilities"]);
    assert!(ok);
    assert_eq!(caps["result"]["session_mode"], "desktop");
    assert_eq!(caps["result"]["logind_lid"], false);

    // Invalid reload must NOT run exec_always.
    fs::write(&h.cfg_path, "version = 42\n").unwrap();
    let (bad_ok, _) = h.cli(&["reload"]);
    assert!(!bad_ok);
    thread::sleep(Duration::from_millis(80));
    wait_file_eq(&always_log, "a");

    // Valid reload runs exec_always again, never exec.
    fs::write(&h.cfg_path, &cfg).unwrap();
    let (ok_r, _) = h.cli(&["reload"]);
    assert!(ok_r);
    wait_file_eq(&always_log, "aa");
    wait_file_eq(&exec_log, "x");

    // Simulate WM replacement inside same River session: exec must NOT replay.
    if let Some(mut s) = h.stile.take() {
        let _ = s.kill();
        let _ = s.wait();
    }
    h.spawn_stile("desktop");
    wait_file_eq(&always_log, "aaa");
    wait_file_eq(&exec_log, "x");

    let (exit_ok, _) = h.cli(&["exit"]);
    assert!(exit_ok);
    let _ = fs::remove_dir_all(&probe_dir);
}

#[test]
fn nested_skips_hooks_and_bar_adapter_sends_hide_signal() {
    let dir = std::env::temp_dir().join(format!(
        "stile-nested-probe-{}-{}",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    let exec_log = dir.join("exec.log");
    let always_log = dir.join("always.log");

    let cfg = format!(
        "version = 1\n[session]\nexec = [[\"sh\", \"-c\", \"printf x >> '{}'\"]]\nexec_always = [[\"sh\", \"-c\", \"printf a >> '{}'\"]]\n",
        exec_log.display(),
        always_log.display()
    );

    let h = RiverHarness::start("nested", &cfg);
    let (ok, caps) = h.cli(&["get", "capabilities"]);
    assert!(ok);
    assert_eq!(caps["result"]["session_mode"], "nested");
    assert_eq!(
        caps["result"]["logind_lid_detail"],
        "disabled in nested session"
    );
    let (ok_r, _) = h.cli(&["reload"]);
    assert!(ok_r);
    thread::sleep(Duration::from_millis(80));
    assert!(!exec_log.exists());
    assert!(!always_log.exists());

    // Start dummy bar process trapping SIGUSR1/SIGUSR2.
    let bar_ready = dir.join("bar.ready");
    let bar_sig = dir.join("bar.sig");
    let bar_cmd = format!(
        "trap 'printf show >> {}' USR1; trap 'printf hide >> {}' USR2; echo 1 > {}; while :; do sleep 0.05; done",
        bar_sig.display(),
        bar_sig.display(),
        bar_ready.display(),
    );
    let mut dummy_bar = Command::new("sh")
        .args(["-c", &bar_cmd])
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !bar_ready.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    let bar_pid = dummy_bar.id().to_string();

    let stile_bin = env!("CARGO_BIN_EXE_stile");
    let mut adapter = Command::new(stile_bin)
        .args(["bar-adapter", "--pid", &bar_pid])
        .env("XDG_RUNTIME_DIR", &h.runtime_dir)
        .env("WAYLAND_DISPLAY", &h.wayland_display)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    wait_file_eq(&bar_sig, "hide");

    let _ = dummy_bar.kill();
    let _ = dummy_bar.wait();
    let _ = adapter.kill();
    let _ = adapter.wait();
    let (exit_ok, _) = h.cli(&["exit"]);
    assert!(exit_ok);
    let _ = fs::remove_dir_all(&dir);
}
