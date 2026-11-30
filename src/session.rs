use std::env;
use std::fs::OpenOptions;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

use crate::cli::SessionMode;
use crate::config::ValidatedConfig;

pub struct SessionController {
    pub(crate) mode: SessionMode,
    socket_path: PathBuf,
    children: Vec<Child>,
}

impl SessionController {
    pub fn new(mode: SessionMode, socket_path: PathBuf) -> Self {
        Self {
            mode,
            socket_path,
            children: Vec::new(),
        }
    }

    pub(crate) fn import_activation_env(&mut self, cfg: &ValidatedConfig) {
        if self.mode != SessionMode::Desktop {
            return;
        }
        let sock = self.socket_path.to_string_lossy().into_owned();
        let wdisp = env::var("WAYLAND_DISPLAY").unwrap_or_default();
        let mut pairs = vec![
            ("WAYLAND_DISPLAY", wdisp),
            ("STILE_SOCKET", sock),
            ("XDG_CURRENT_DESKTOP", "stile".to_owned()),
        ];
        if let Ok(d) = env::var("DISPLAY")
            && !d.is_empty()
        {
            pairs.push(("DISPLAY", d));
        }
        if let Some(theme) = &cfg.raw.cursor.theme {
            pairs.push(("XCURSOR_THEME", theme.clone()));
            pairs.push(("XCURSOR_SIZE", cfg.raw.cursor.size.to_string()));
        }
        let mut dbus = Command::new("dbus-update-activation-environment");
        dbus.arg("--systemd")
            .args(pairs.iter().map(|(k, v)| format!("{k}={v}")));
        let mut systemd = Command::new("systemctl");
        systemd
            .args(["--user", "import-environment"])
            .args(pairs.iter().map(|(k, _)| k));
        for mut cmd in [dbus, systemd] {
            cmd.envs(pairs.iter().map(|(k, v)| (k, v)))
                .env_remove("SWAYSOCK")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if let Ok(child) = cmd.spawn() {
                self.children.push(child);
            }
        }
    }

    pub(crate) fn run_hooks(&mut self, cfg: &ValidatedConfig, fresh_start: bool) {
        if self.mode != SessionMode::Desktop {
            return;
        }
        let first_start = fresh_start
            && OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(self.socket_path.with_file_name("exec.ran"))
                .is_ok();
        let session = &cfg.raw.session;
        let once = if first_start {
            session.exec.as_slice()
        } else {
            &[]
        };
        for argv in once.iter().chain(&session.exec_always) {
            if let Err(e) = self.spawn(argv, cfg) {
                tracing::warn!("session hook failed: {e}");
            }
        }
    }

    pub(crate) fn reap_children(&mut self) {
        self.children
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    }

    pub(crate) fn spawn(&mut self, argv: &[String], cfg: &ValidatedConfig) -> Result<(), String> {
        if argv.is_empty() || argv[0].is_empty() {
            return Err("spawn argv must not be empty".to_owned());
        }
        self.reap_children();
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .stdin(Stdio::null())
            .env("STILE_SOCKET", &self.socket_path)
            .env_remove("SWAYSOCK");
        if self.mode == SessionMode::Desktop {
            cmd.env("XDG_CURRENT_DESKTOP", "stile");
        }
        if let Some(theme) = &cfg.raw.cursor.theme {
            cmd.env("XCURSOR_THEME", theme)
                .env("XCURSOR_SIZE", cfg.raw.cursor.size.to_string());
        }
        cmd.process_group(0);
        let child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn '{}': {e}", argv[0]))?;
        self.children.push(child);
        Ok(())
    }
}
