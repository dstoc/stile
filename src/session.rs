use std::env;
use std::ffi::OsString;
use std::fs::File;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

use crate::cli::SessionMode;
use crate::river::RiverApp;

impl RiverApp {
    pub(crate) fn reap_children(&mut self) {
        self.children
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    }

    fn start_child(&self, command: &mut Command, activation: bool) -> std::io::Result<Child> {
        command.stdin(Stdio::null()).env_remove("SWAYSOCK");
        let mut export = |name, value: OsString| {
            command.env(name, value);
            if activation {
                command.arg(name);
            }
        };
        export("STILE_SOCKET", self.ipc.socket_path.as_os_str().into());
        if self.caps.session_mode == SessionMode::Desktop {
            export("XDG_CURRENT_DESKTOP", "stile".into());
        }
        let cursor = &self.state.config.raw.cursor;
        if let Some(theme) = &cursor.theme {
            export("XCURSOR_THEME", theme.into());
            export("XCURSOR_SIZE", cursor.size.to_string().into());
        }
        if activation {
            export(
                "WAYLAND_DISPLAY",
                env::var("WAYLAND_DISPLAY").unwrap_or_default().into(),
            );
            if let Ok(display) = env::var("DISPLAY")
                && !display.is_empty()
            {
                export("DISPLAY", display.into());
            }
            command.stdout(Stdio::null()).stderr(Stdio::null());
        } else {
            command.process_group(0);
        }
        command.spawn()
    }

    pub(crate) fn import_activation_env(&mut self) {
        if self.caps.session_mode == SessionMode::Desktop {
            for (program, args) in [
                ("dbus-update-activation-environment", &["--systemd"][..]),
                ("systemctl", &["--user", "import-environment"][..]),
            ] {
                let command = self.start_child(Command::new(program).args(args), true);
                self.children.extend(command);
            }
        }
    }

    pub(crate) fn run_hooks(&mut self, fresh_start: bool) {
        if self.caps.session_mode != SessionMode::Desktop {
            return;
        }
        self.reap_children();
        let session = &self.state.config.raw.session;
        let first_start = fresh_start
            && File::create_new(self.ipc.socket_path.with_file_name("exec.ran")).is_ok();
        for argv in session
            .exec
            .iter()
            .filter(|_| first_start)
            .chain(&session.exec_always)
        {
            self.children.extend(
                self.launch(argv)
                    .inspect_err(|e| tracing::warn!("session hook failed: {e}")),
            );
        }
    }

    fn launch(&self, argv: &[String]) -> Result<Child, String> {
        let program = argv
            .first()
            .filter(|s| !s.is_empty())
            .ok_or("spawn argv must not be empty")?;
        self.start_child(Command::new(program).args(&argv[1..]), false)
            .map_err(|e| format!("failed to spawn '{program}': {e}"))
    }

    pub(crate) fn spawn(&mut self, argv: &[String]) -> Result<(), String> {
        self.reap_children();
        self.children.push(self.launch(argv)?);
        Ok(())
    }
}
