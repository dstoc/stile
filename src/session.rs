use std::env;
use std::ffi::OsString;
use std::fs::File;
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

    fn environment(&self, cfg: &ValidatedConfig) -> Vec<(&'static str, OsString)> {
        let mut vars = vec![("STILE_SOCKET", self.socket_path.as_os_str().to_owned())];
        if self.mode == SessionMode::Desktop {
            vars.push(("XDG_CURRENT_DESKTOP", "stile".into()));
        }
        if let Some(theme) = &cfg.raw.cursor.theme {
            vars.push(("XCURSOR_THEME", theme.into()));
            vars.push(("XCURSOR_SIZE", cfg.raw.cursor.size.to_string().into()));
        }
        vars
    }

    pub(crate) fn import_activation_env(&mut self, cfg: &ValidatedConfig) {
        if self.mode != SessionMode::Desktop {
            return;
        }
        let mut vars = self.environment(cfg);
        vars.push((
            "WAYLAND_DISPLAY",
            env::var("WAYLAND_DISPLAY").unwrap_or_default().into(),
        ));
        if let Ok(display) = env::var("DISPLAY")
            && !display.is_empty()
        {
            vars.push(("DISPLAY", display.into()));
        }
        for (program, args) in [
            ("dbus-update-activation-environment", &["--systemd"][..]),
            ("systemctl", &["--user", "import-environment"][..]),
        ] {
            let child = Command::new(program)
                .args(args)
                .args(vars.iter().map(|(key, _)| key))
                .envs(vars.iter().cloned())
                .env_remove("SWAYSOCK")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            self.children.extend(child);
        }
    }

    pub(crate) fn run_hooks(&mut self, cfg: &ValidatedConfig, fresh_start: bool) {
        if self.mode != SessionMode::Desktop {
            return;
        }
        let session = &cfg.raw.session;
        let first_start =
            fresh_start && File::create_new(self.socket_path.with_file_name("exec.ran")).is_ok();
        for argv in session
            .exec
            .iter()
            .filter(|_| first_start)
            .chain(&session.exec_always)
        {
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
        let Some((program, args)) = argv.split_first().filter(|(prog, _)| !prog.is_empty()) else {
            return Err("spawn argv must not be empty".into());
        };
        self.reap_children();
        let child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .envs(self.environment(cfg))
            .env_remove("SWAYSOCK")
            .process_group(0)
            .spawn()
            .map_err(|e| format!("failed to spawn '{program}': {e}"))?;
        self.children.push(child);
        Ok(())
    }
}
