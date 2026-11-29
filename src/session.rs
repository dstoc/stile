use std::env;
use std::fs::OpenOptions;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

use crate::cli::SessionMode;
use crate::config::ValidatedConfig;
use crate::river::spawn_detached_cmd;

pub struct SessionController {
    mode: SessionMode,
    socket_path: PathBuf,
    activation_imported: bool,
    startup_hooks_ran: bool,
}

impl SessionController {
    pub fn new(mode: SessionMode, socket_path: PathBuf) -> Self {
        Self {
            mode,
            socket_path,
            activation_imported: false,
            startup_hooks_ran: false,
        }
    }

    pub fn import_activation_env(&mut self, cfg: &ValidatedConfig, children: &mut Vec<Child>) {
        if self.mode != SessionMode::Desktop || self.activation_imported {
            return;
        }
        self.activation_imported = true;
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
        let d_args: Vec<String> = std::iter::once("--systemd".to_owned())
            .chain(pairs.iter().map(|(k, v)| format!("{k}={v}")))
            .collect();
        let s_args: Vec<String> = ["--user", "import-environment"]
            .into_iter()
            .map(str::to_owned)
            .chain(pairs.iter().map(|(k, _)| (*k).to_owned()))
            .collect();
        for (bin, args) in [
            ("dbus-update-activation-environment", &d_args),
            ("systemctl", &s_args),
        ] {
            let mut cmd = Command::new(bin);
            cmd.args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .env_remove("SWAYSOCK");
            for (k, v) in &pairs {
                cmd.env(k, v);
            }
            if let Ok(child) = cmd.spawn() {
                children.push(child);
            }
        }
    }

    pub fn run_startup_hooks(
        &mut self,
        cfg: &ValidatedConfig,
        had_existing_windows: bool,
        children: &mut Vec<Child>,
    ) {
        if self.mode != SessionMode::Desktop || self.startup_hooks_ran {
            return;
        }
        self.startup_hooks_ran = true;
        if let Some(dir) = self.socket_path.parent() {
            let marker = dir.join("exec.ran");
            if !had_existing_windows
                && !marker.exists()
                && OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(marker)
                    .is_ok()
            {
                self.spawn_list(&cfg.raw.session.exec, cfg, children);
            }
        }
        self.spawn_list(&cfg.raw.session.exec_always, cfg, children);
    }

    pub fn on_reload_success(&self, cfg: &ValidatedConfig, children: &mut Vec<Child>) {
        if self.mode != SessionMode::Desktop {
            return;
        }
        self.spawn_list(&cfg.raw.session.exec_always, cfg, children);
    }

    fn spawn_list(&self, list: &[Vec<String>], cfg: &ValidatedConfig, children: &mut Vec<Child>) {
        for argv in list {
            if let Err(e) = spawn_detached_cmd(argv, &self.socket_path, self.mode, cfg, children) {
                tracing::warn!("session hook failed: {e}");
            }
        }
    }
}
