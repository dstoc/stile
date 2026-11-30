use std::collections::{BTreeMap, VecDeque};
use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use calloop::PostAction;
use rustix::process::getuid;
use serde_json::{Value, json};

use crate::command::{
    Command, EventEnvelope, IPC_PROTOCOL_VERSION, RequestEnvelope, ResponseEnvelope, SubscribeTopic,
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

pub struct IpcClientConn {
    pub stream: Arc<UnixStream>,
    read_buf: Vec<u8>,
    write_buf: VecDeque<Arc<[u8]>>,
    write_offset: usize,
    subscribed: Option<Vec<SubscribeTopic>>,
    pub closed: bool,
}

impl IpcClientConn {
    fn new(stream: UnixStream) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        Ok(Self {
            stream: Arc::new(stream),
            read_buf: Vec::new(),
            write_buf: VecDeque::new(),
            write_offset: 0,
            subscribed: None,
            closed: false,
        })
    }

    fn send(&mut self, frame: Arc<[u8]>) {
        if self.write_buf.len() == MAX_OUTBOUND_MESSAGES {
            self.closed = true;
            // Wake the peer's registered source so it can retire the connection.
            let _ = self.stream.shutdown(Shutdown::Both);
        } else {
            self.write_buf.push_back(frame);
            self.flush_writes();
        }
    }

    pub fn flush_writes(&mut self) {
        while let Some(front) = self.write_buf.front() {
            let written = (&*self.stream).write(&front[self.write_offset..]);
            let n = match written {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) | Ok(0) => {
                    self.closed = true;
                    break;
                }
                Ok(n) => n,
            };
            self.write_offset += n;
            if self.write_offset == front.len() {
                self.write_buf.pop_front();
                self.write_offset = 0;
            }
        }
    }

    fn receive(
        &mut self,
        instance: &str,
        revision: u64,
        requests: &mut Vec<RequestEnvelope>,
    ) -> PostAction {
        let start = self.read_buf.len();
        let mut input = (&*self.stream).take((MAX_RECORD_BYTES - start) as u64);
        match input.read_to_end(&mut self.read_buf) {
            Ok(_) => self.closed |= input.limit() != 0,
            Err(e) => self.closed |= e.kind() != io::ErrorKind::WouldBlock,
        }
        let exhausted = input.limit() == 0;
        let reject = |conn: &mut Self, req_id, code, message: &str| {
            enqueue_json(
                conn,
                &ResponseEnvelope::err(req_id, instance, revision, code, message),
            );
        };
        if let Some(last) = self.read_buf[start..].iter().rposition(|&b| b == b'\n') {
            let tail = self.read_buf.split_off(start + last + 1);
            let frames = std::mem::replace(&mut self.read_buf, tail);
            for line in frames.split(|&b| b == b'\n') {
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                if line.is_empty() {
                    continue;
                }
                let Ok(line) = std::str::from_utf8(line) else {
                    self.closed = true;
                    reject(self, 0, "invalid_request", "IPC request is not valid UTF-8");
                    break;
                };
                match parse_request_line(line) {
                    Ok(request) => requests.push(request),
                    Err((req_id, code, message)) => reject(self, req_id, code, &message),
                }
            }
        } else if exhausted {
            self.closed = true;
            reject(
                self,
                0,
                "invalid_request",
                "IPC request exceeds 256 KiB limit",
            );
        }
        if self.closed {
            PostAction::Remove
        } else if exhausted {
            // Re-arm after using the read budget: the socket may already hold more records.
            PostAction::Reregister
        } else {
            PostAction::Continue
        }
    }
}

pub struct IpcServer {
    pub socket_path: PathBuf,
    pub listener: Arc<UnixListener>,
    pub clients: BTreeMap<u64, IpcClientConn>,
    next_client_id: u64,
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
            listener: Arc::new(listener),
            clients: BTreeMap::new(),
            next_client_id: 1,
        })
    }

    pub fn accept_pending(&mut self) -> Vec<(u64, Arc<UnixStream>)> {
        let mut accepted = Vec::new();
        while let Ok((stream, _)) = self.listener.accept() {
            let id = self.next_client_id;
            self.next_client_id += 1;
            if let Ok(conn) = IpcClientConn::new(stream) {
                accepted.push((id, Arc::clone(&conn.stream)));
                self.clients.insert(id, conn);
            }
        }
        accepted
    }

    pub fn service_client(
        &mut self,
        id: u64,
        instance: &str,
        revision: u64,
    ) -> (Vec<RequestEnvelope>, PostAction) {
        let mut requests = Vec::new();
        let action = self
            .clients
            .get_mut(&id)
            .map_or(PostAction::Remove, |conn| {
                conn.flush_writes();
                if conn.closed {
                    PostAction::Remove
                } else {
                    conn.receive(instance, revision, &mut requests)
                }
            });
        if action == PostAction::Remove {
            self.clients.remove(&id);
        }
        (requests, action)
    }

    pub fn send_response(&mut self, client_id: u64, resp: &ResponseEnvelope) {
        if let Some(conn) = self.clients.get_mut(&client_id) {
            enqueue_json(conn, resp);
        }
    }

    pub fn register_subscription(
        &mut self,
        client_id: u64,
        topics: Vec<SubscribeTopic>,
        instance_id: &str,
        revision: u64,
        snapshot: Value,
    ) {
        if let Some(conn) = self.clients.get_mut(&client_id) {
            conn.subscribed = Some(topics);
            enqueue_json(conn, &event(instance_id, revision, "snapshot", snapshot));
        }
    }

    pub fn publish_event(
        &mut self,
        topic: SubscribeTopic,
        event_name: &str,
        instance_id: &str,
        revision: u64,
        data: Value,
    ) {
        let envelope = event(instance_id, revision, event_name, data);
        let Ok(frame) = json_line(&envelope).map(Arc::<[u8]>::from) else {
            return;
        };
        for conn in self.clients.values_mut() {
            if !conn.closed
                && conn
                    .subscribed
                    .as_ref()
                    .is_some_and(|topics| topics.is_empty() || topics.contains(&topic))
            {
                conn.send(frame.clone());
            }
        }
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

fn event(instance: &str, revision: u64, name: &str, data: Value) -> EventEnvelope {
    EventEnvelope {
        version: IPC_PROTOCOL_VERSION,
        instance: instance.into(),
        revision,
        event: name.into(),
        data,
    }
}

fn json_line(value: &impl serde::Serialize) -> serde_json::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn enqueue_json(conn: &mut IpcClientConn, value: &impl serde::Serialize) {
    if let Ok(bytes) = json_line(value) {
        conn.send(bytes.into());
    }
}

fn connect_and_write(
    socket: &Path,
    req: &RequestEnvelope,
) -> Result<BufReader<UnixStream>, String> {
    let mut stream = UnixStream::connect(socket)
        .map_err(|e| format!("failed to connect to {}: {e}", socket.display()))?;
    let line = json_line(req).map_err(|e| e.to_string())?;
    stream
        .write_all(&line)
        .map_err(|e| format!("failed to write request: {e}"))?;
    stream.flush().map_err(|e| e.to_string())?;
    Ok(BufReader::new(stream))
}

pub fn send_request(socket: &Path, req: &RequestEnvelope) -> Result<ResponseEnvelope, String> {
    let mut reader = connect_and_write(socket, req)?;
    let mut resp_line = String::new();
    let n = reader
        .read_line(&mut resp_line)
        .map_err(|e| format!("failed to read response: {e}"))?;
    if n == 0 {
        return Err("connection closed before receiving IPC response".into());
    }
    serde_json::from_str(&resp_line).map_err(|e| format!("invalid response JSON: {e}"))
}

pub fn subscribe_stream(
    socket: &Path,
    topics: Vec<SubscribeTopic>,
    mut on_line: impl FnMut(&str) -> bool,
) -> Result<(), String> {
    let req = RequestEnvelope {
        version: IPC_PROTOCOL_VERSION,
        id: 1,
        command: Command::Subscribe { topics },
        warp: None,
    };
    for line in connect_and_write(socket, &req)?.lines() {
        let line = line.map_err(|e| format!("subscription read error: {e}"))?;
        let record = line.trim_end_matches('\r');
        if !record.is_empty() && !on_line(record) {
            break;
        }
    }
    Ok(())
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
