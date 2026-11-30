use std::cell::RefCell;
use std::collections::VecDeque;
use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use calloop::PostAction;
use rustix::process::getuid;
use serde_json::{Value, json};

use crate::command::{
    Command, IPC_PROTOCOL_VERSION, RequestEnvelope, ResponseEnvelope, Revision, SubscribeTopic,
};

pub const MAX_RECORD_BYTES: usize = 256 * 1024;
pub const MAX_OUTBOUND_MESSAGES: usize = 64;

pub fn resolve_socket_path(cli_socket: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = cli_socket {
        return Ok(p.to_path_buf());
    }
    if let Ok(sock) = env::var("STILE_SOCKET")
        && !sock.is_empty()
    {
        return Ok(PathBuf::from(sock));
    }
    let runtime = env::var("XDG_RUNTIME_DIR")
        .map_err(|_| "XDG_RUNTIME_DIR is not set (pass --socket or set STILE_SOCKET)")?;
    let display = env::var("WAYLAND_DISPLAY")
        .map_err(|_| "WAYLAND_DISPLAY is not set (pass --socket or set STILE_SOCKET)")?;
    socket_path(&runtime, &display)
}

pub fn default_server_socket_path(wayland_display: &str) -> Result<PathBuf, String> {
    let runtime = env::var("XDG_RUNTIME_DIR")
        .map_err(|_| "XDG_RUNTIME_DIR must be set to create the Stile socket".to_owned())?;
    socket_path(&runtime, wayland_display)
}

fn socket_path(runtime: &str, wayland_display: &str) -> Result<PathBuf, String> {
    if wayland_display.is_empty() || wayland_display.contains('/') {
        return Err(format!("invalid WAYLAND_DISPLAY '{wayland_display}'"));
    }
    Ok(PathBuf::from(runtime)
        .join(format!("stile-{wayland_display}"))
        .join("stile.sock"))
}

#[derive(Debug)]
pub struct IpcClient {
    stream: UnixStream,
    outbox: RefCell<VecDeque<(Rc<[u8]>, usize)>>,
}

impl AsFd for IpcClient {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.stream.as_fd()
    }
}

impl IpcClient {
    pub fn accept(listener: &UnixListener) -> impl Iterator<Item = Rc<Self>> + '_ {
        listener
            .incoming()
            .map_while(Result::ok)
            .filter_map(|stream| {
                stream.set_nonblocking(true).ok()?;
                Some(Rc::new(Self {
                    stream,
                    outbox: RefCell::default(),
                }))
            })
    }

    fn send(&self, frame: Rc<[u8]>) {
        if self.outbox.borrow().len() >= MAX_OUTBOUND_MESSAGES {
            let _ = self.stream.shutdown(Shutdown::Both);
        } else {
            self.outbox.borrow_mut().push_back((frame, 0));
            self.flush();
        }
    }

    pub fn send_json(&self, value: &impl serde::Serialize) {
        if let Ok(bytes) = json_line(value) {
            self.send(bytes.into());
        }
    }

    fn flush(&self) {
        let mut outbox = self.outbox.borrow_mut();
        while let Some((bytes, offset)) = outbox.front_mut() {
            match (&self.stream).write(&bytes[*offset..]) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Ok(0) | Err(_) => {
                    let _ = self.stream.shutdown(Shutdown::Both);
                    break;
                }
                Ok(n) => *offset += n,
            }
            if *offset == bytes.len() {
                outbox.pop_front();
            }
        }
    }

    pub fn receive(
        &self,
        partial: &mut Vec<u8>,
        at: Revision<'_>,
    ) -> (Vec<RequestEnvelope>, PostAction) {
        self.flush();
        let remaining = MAX_RECORD_BYTES - partial.len();
        let mut input = BufReader::new((&self.stream).take(remaining as u64));
        let mut requests = Vec::new();
        let reject =
            |id, code, message: &str| self.send_json(&at.reply(id, Err((code, message.into()))));
        let action = loop {
            match input.read_until(b'\n', partial) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break PostAction::Continue,
                Err(_) => break PostAction::Remove,
                Ok(_) if !partial.ends_with(b"\n") => {
                    if partial.len() == MAX_RECORD_BYTES {
                        reject(0, "invalid_request", "IPC request exceeds 256 KiB limit");
                    } else if input.get_ref().limit() == 0 {
                        // Re-arm when there could already be more records on this socket.
                        break PostAction::Reregister;
                    }
                    break PostAction::Remove;
                }
                Ok(_) => {}
            }
            partial.pop();
            let bytes = partial.strip_suffix(b"\r").unwrap_or(partial);
            let Ok(line) = std::str::from_utf8(bytes) else {
                reject(0, "invalid_request", "IPC request is not valid UTF-8");
                break PostAction::Remove;
            };
            if !line.is_empty() {
                match parse_request_line(line) {
                    Ok(request) => requests.push(request),
                    Err((id, code, msg)) => reject(id, code, &msg),
                }
            }
            partial.clear();
        };
        (requests, action)
    }
}

pub struct IpcServer {
    pub socket_path: PathBuf,
    pub listener: Rc<UnixListener>,
    subscribers: Vec<(Weak<IpcClient>, Vec<SubscribeTopic>)>,
}

impl IpcServer {
    pub fn bind(socket_path: PathBuf) -> Result<Self, String> {
        let dir = socket_path
            .parent()
            .ok_or("socket path must have a parent directory")?;
        fs::create_dir_all(dir)
            .map_err(|e| format!("failed to create socket dir {}: {e}", dir.display()))?;
        let meta = fs::metadata(dir)
            .map_err(|e| format!("failed to stat socket dir {}: {e}", dir.display()))?;
        let my_uid = getuid().as_raw();
        if meta.uid() != my_uid {
            return Err(format!(
                "socket directory {} is not owned by uid {my_uid}",
                dir.display()
            ));
        }
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("failed to chmod 0700 {}: {e}", dir.display()))?;

        if socket_path.exists() {
            if UnixStream::connect(&socket_path).is_ok() {
                return Err(format!(
                    "another Stile instance is already listening at {}",
                    socket_path.display()
                ));
            }
            let _ = fs::remove_file(&socket_path);
        }

        let listener = UnixListener::bind(&socket_path)
            .map_err(|e| format!("failed to bind socket {}: {e}", socket_path.display()))?;
        fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("failed to chmod 0600 {}: {e}", socket_path.display()))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("failed to set listener non-blocking: {e}"))?;

        Ok(Self {
            socket_path,
            listener: Rc::new(listener),
            subscribers: Vec::new(),
        })
    }

    pub fn register_subscription(
        &mut self,
        client: &Rc<IpcClient>,
        topics: Vec<SubscribeTopic>,
        at: Revision<'_>,
        snapshot: Value,
    ) {
        let weak = Rc::downgrade(client);
        self.subscribers
            .retain(|(peer, _)| peer.strong_count() != 0 && !peer.ptr_eq(&weak));
        self.subscribers.push((weak, topics));
        client.send_json(&at.event("snapshot", snapshot));
    }

    pub fn publish_event(
        &mut self,
        topic: SubscribeTopic,
        event_name: &str,
        at: Revision<'_>,
        data: Value,
    ) {
        let envelope = at.event(event_name, data);
        let Ok(frame) = json_line(&envelope).map(Rc::<[u8]>::from) else {
            return;
        };
        self.subscribers.retain(|(peer, topics)| {
            let Some(client) = peer.upgrade() else {
                return false;
            };
            if topics.is_empty() || topics.contains(&topic) {
                client.send(frame.clone());
            }
            true
        });
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket_path);
    }
}

pub fn parse_request_line(line: &str) -> Result<RequestEnvelope, (u64, &'static str, String)> {
    let req: RequestEnvelope = serde_json::from_str(line).map_err(|e| {
        let id = serde_json::from_str::<Value>(line)
            .ok()
            .and_then(|v| v["id"].as_u64())
            .unwrap_or(0);
        (id, "invalid_request", format!("malformed request: {e}"))
    })?;
    if req.version != IPC_PROTOCOL_VERSION {
        return Err((
            req.id,
            "unsupported_version",
            format!(
                "unsupported IPC version {} (expected {IPC_PROTOCOL_VERSION})",
                req.version
            ),
        ));
    }
    req.command
        .validates_non_empty_argv()
        .map_err(|e| (req.id, "invalid_request", e))?;
    if let Command::OutputsConfigure { outputs } = &req.command
        && outputs.is_empty()
    {
        return Err((
            req.id,
            "invalid_request",
            "outputs array must not be empty".into(),
        ));
    }
    Ok(req)
}

fn json_line(value: &impl serde::Serialize) -> serde_json::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub fn responses(
    socket: &Path,
    req: &RequestEnvelope,
) -> Result<io::Lines<BufReader<UnixStream>>, String> {
    let mut stream = UnixStream::connect(socket)
        .map_err(|e| format!("failed to connect to {}: {e}", socket.display()))?;
    let line = json_line(req).map_err(|e| e.to_string())?;
    stream
        .write_all(&line)
        .map_err(|e| format!("failed to write request: {e}"))?;
    Ok(BufReader::new(stream).lines())
}

pub fn first_response(
    mut lines: impl Iterator<Item = io::Result<String>>,
) -> Result<ResponseEnvelope, String> {
    let line = lines
        .next()
        .transpose()
        .map_err(|e| format!("failed to read response: {e}"))?
        .ok_or("connection closed before receiving IPC response")?;
    serde_json::from_str(&line).map_err(|e| format!("invalid response JSON: {e}"))
}

pub fn transport_error_json(id: u64, code: &str, msg: &str) -> String {
    json!({
        "version": IPC_PROTOCOL_VERSION,
        "id": id,
        "ok": false,
        "error": { "code": code, "message": msg }
    })
    .to_string()
}
