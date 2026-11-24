use std::collections::HashMap;
use std::env;
use std::fs::OpenOptions;
use std::future::poll_fn;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;

use calloop::channel::Sender;
use futures_core::Stream;
use rustix::process::{Pid, Signal as RustixSignal, kill_process};
use serde_json::Value;
use zbus::message::Type as MsgType;
use zbus::{MatchRule, OwnedVariant};

use crate::cli::SessionMode;
use crate::command::SubscribeTopic;
use crate::config::ValidatedConfig;
use crate::ipc::{resolve_socket_path, subscribe_stream};
use crate::model::query::RuntimeCapabilities;
use crate::river::spawn_detached_cmd;

#[derive(Debug, Clone)]
pub enum LidEvent {
    Closed,
    Opened,
    Capability { available: bool, detail: String },
}

pub struct SessionController {
    mode: SessionMode,
    socket_path: PathBuf,
    activation_imported: bool,
    startup_hooks_ran: bool,
    lid_reload_tx: Option<mpsc::Sender<()>>,
}

impl SessionController {
    pub fn new(mode: SessionMode, socket_path: PathBuf) -> Self {
        Self {
            mode,
            socket_path,
            activation_imported: false,
            startup_hooks_ran: false,
            lid_reload_tx: None,
        }
    }

    pub fn init_capabilities(&mut self, caps: &mut RuntimeCapabilities, lid_tx: Sender<LidEvent>) {
        if self.mode == SessionMode::Nested {
            caps.logind_lid_available = false;
            caps.logind_lid_detail = "disabled in nested session".to_owned();
            return;
        }
        let (reload_tx, reload_rx) = mpsc::channel();
        std::thread::spawn(move || {
            zbus::block_on(async move {
                if let Err(detail) = run_lid_worker(&lid_tx, reload_rx).await {
                    let _ = lid_tx.send(LidEvent::Capability {
                        available: false,
                        detail,
                    });
                }
            });
        });
        self.lid_reload_tx = Some(reload_tx);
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
        if let Some(tx) = &self.lid_reload_tx {
            let _ = tx.send(());
        }
    }

    fn spawn_list(&self, list: &[Vec<String>], cfg: &ValidatedConfig, children: &mut Vec<Child>) {
        for argv in list {
            if let Err(e) = spawn_detached_cmd(argv, &self.socket_path, self.mode, cfg, children) {
                tracing::warn!("session hook failed: {e}");
            }
        }
    }
}

fn send_lid(tx: &Sender<LidEvent>, closed: bool) {
    let ev = if closed {
        LidEvent::Closed
    } else {
        LidEvent::Opened
    };
    let _ = tx.send(ev);
}

async fn run_lid_worker(
    tx: &Sender<LidEvent>,
    reload_rx: mpsc::Receiver<()>,
) -> Result<(), String> {
    let conn = zbus::Connection::system()
        .await
        .map_err(|e| format!("system D-Bus unavailable: {e}"))?;
    let rule = MatchRule::builder()
        .msg_type(MsgType::Signal)
        .sender("org.freedesktop.login1")
        .path("/org/freedesktop/login1")
        .build()
        .map_err(|e| format!("invalid match rule: {e}"))?;
    let mut stream = zbus::MessageStream::for_match_rule(rule, &conn, None)
        .await
        .map_err(|e| format!("failed to subscribe to logind signals: {e}"))?;

    if let Ok(ver_val) = read_dbus_prop(
        &conn,
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
        "Version",
    )
    .await
        && let Ok(ver) = String::try_from(ver_val)
    {
        let major: String = ver.chars().take_while(char::is_ascii_digit).collect();
        if major.parse::<u32>().is_ok_and(|v| v < 256) {
            return Err(format!(
                "systemd-logind {major} < 256 lacks LidClosed notifications"
            ));
        }
    }

    let initial = read_lid_closed(&conn).await?;
    let _ = tx.send(LidEvent::Capability {
        available: true,
        detail: "logind LidClosed active".to_owned(),
    });
    let (tx_r, conn_r) = (tx.clone(), conn.clone());
    std::thread::spawn(move || {
        while reload_rx.recv().is_ok() {
            if let Ok(c) = zbus::block_on(read_lid_closed(&conn_r)) {
                send_lid(&tx_r, c);
            }
        }
    });
    let mut last = Some(initial);
    if initial {
        send_lid(tx, true);
    }

    while let Some(res) = poll_fn(|cx| Pin::new(&mut stream).poll_next(cx)).await {
        let Ok(msg) = res else { continue };
        match msg.header().member().map(|m| m.as_str()) {
            Some("PropertiesChanged") => {
                if let Ok((iface, chg, _)) =
                    msg.body()
                        .deserialize::<(String, HashMap<String, OwnedVariant>, Vec<String>)>()
                    && iface == "org.freedesktop.login1.Manager"
                    && let Some(val) = chg.get("LidClosed")
                    && let Ok(c) = bool::try_from(val)
                    && last != Some(c)
                {
                    last = Some(c);
                    send_lid(tx, c);
                }
            }
            Some("PrepareForSleep") => {
                if let Ok(false) = msg.body().deserialize::<bool>()
                    && let Ok(c) = read_lid_closed(&conn).await
                {
                    last = Some(c);
                    send_lid(tx, c);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

async fn read_dbus_prop(
    conn: &zbus::Connection,
    dest: &str,
    path: &str,
    iface: &str,
    prop: &str,
) -> Result<OwnedVariant, String> {
    let reply = conn
        .call_method(
            Some(dest),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(iface, prop),
        )
        .await
        .map_err(|e| format!("D-Bus {iface}.{prop} failed: {e}"))?;
    reply
        .body()
        .deserialize::<OwnedVariant>()
        .map_err(|e| format!("invalid {prop} value: {e}"))
}

async fn read_lid_closed(conn: &zbus::Connection) -> Result<bool, String> {
    let ov = read_dbus_prop(
        conn,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
        "LidClosed",
    )
    .await?;
    bool::try_from(ov).map_err(|e| format!("LidClosed not bool: {e}"))
}

pub fn run_bar_adapter(
    pid: Option<u32>,
    unit: Option<String>,
    socket: Option<PathBuf>,
) -> Result<(), String> {
    if pid.is_none() && unit.as_deref().is_none_or(str::is_empty) {
        return Err("bar-adapter requires --pid or --unit".to_owned());
    }
    let sock = resolve_socket_path(socket.as_deref())?;
    let topics = vec![
        SubscribeTopic::Modifiers,
        SubscribeTopic::Lock,
        SubscribeTopic::Passthrough,
    ];
    let (mut mask, mut active, mut locked, mut pass) = (64u32, 0u32, false, false);
    let mut last_sent: Option<(u32, bool)> = None;
    subscribe_stream(&sock, topics, |line| {
        let Ok(env) = serde_json::from_str::<Value>(line) else {
            return true;
        };
        let Some(d) = env.get("data") else {
            return true;
        };
        match env["event"].as_str() {
            Some("snapshot") => {
                mask = d["mod_mask"].as_u64().unwrap_or(64) as u32;
                active = d["active_modifiers"].as_u64().unwrap_or(0) as u32;
                locked = d["locked"].as_bool().unwrap_or(false);
                pass = d["passthrough"].as_bool().unwrap_or(false);
            }
            Some("modifiers") => {
                mask = d["mod_mask"].as_u64().map_or(mask, |m| m as u32);
                active = d["active_modifiers"].as_u64().map_or(active, |a| a as u32);
            }
            Some("lock") => locked = d["locked"].as_bool().unwrap_or(locked),
            Some("passthrough") => pass = d["passthrough"].as_bool().unwrap_or(pass),
            _ => return true,
        }
        let want = (active & mask) != 0 && !locked && !pass;
        let target = pid.or_else(|| unit.as_deref().and_then(query_unit_pid));
        if let Some(p) = target.filter(|&p| p > 0)
            && last_sent != Some((p, want))
            && let Some(raw) = Pid::from_raw(p as i32)
        {
            let sig = if want {
                RustixSignal::USR1
            } else {
                RustixSignal::USR2
            };
            match kill_process(raw, sig) {
                Ok(()) => last_sent = Some((p, want)),
                Err(_) if pid.is_some() => return false,
                Err(_) => last_sent = None,
            }
        }
        true
    })
}

fn query_unit_pid(unit: &str) -> Option<u32> {
    let out = Command::new("systemctl")
        .args(["--user", "show", "-p", "MainPID", "--value", unit])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| {
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse::<u32>()
                .ok()
        })
        .flatten()
        .filter(|&p| p > 0)
}
