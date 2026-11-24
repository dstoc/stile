use std::collections::{BTreeSet, VecDeque};
use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;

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
    if display.is_empty() || display.contains('/') {
        return Err(format!("invalid WAYLAND_DISPLAY '{display}'"));
    }
    Ok(PathBuf::from(runtime)
        .join(format!("stile-{display}"))
        .join("stile.sock"))
}

pub fn default_server_socket_path(wayland_display: &str) -> Result<PathBuf, String> {
    let runtime = env::var("XDG_RUNTIME_DIR")
        .map_err(|_| "XDG_RUNTIME_DIR must be set to create the Stile socket".to_owned())?;
    if wayland_display.is_empty() || wayland_display.contains('/') {
        return Err(format!("invalid WAYLAND_DISPLAY '{wayland_display}'"));
    }
    Ok(PathBuf::from(runtime)
        .join(format!("stile-{wayland_display}"))
        .join("stile.sock"))
}

pub struct IpcClientConn {
    pub id: u64,
    pub stream: Arc<UnixStream>,
    read_buf: Vec<u8>,
    write_buf: VecDeque<Vec<u8>>,
    write_offset: usize,
    pub subscribed: Option<BTreeSet<SubscribeTopic>>,
    pub closed: bool,
}

impl IpcClientConn {
    fn new(id: u64, stream: UnixStream) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        Ok(Self {
            id,
            stream: Arc::new(stream),
            read_buf: Vec::new(),
            write_buf: VecDeque::new(),
            write_offset: 0,
            subscribed: None,
            closed: false,
        })
    }

    pub fn enqueue_line(&mut self, json_line: Vec<u8>) -> bool {
        if self.write_buf.len() >= MAX_OUTBOUND_MESSAGES {
            // Drop slow subscriber rather than blocking or growing unboundedly.
            self.closed = true;
            return false;
        }
        self.write_buf.push_back(json_line);
        true
    }

    pub fn flush_writes(&mut self) {
        while let Some(front) = self.write_buf.front() {
            let slice = &front[self.write_offset..];
            match (&*self.stream).write(slice) {
                Ok(0) => {
                    self.closed = true;
                    return;
                }
                Ok(n) => {
                    self.write_offset += n;
                    if self.write_offset >= front.len() {
                        self.write_buf.pop_front();
                        self.write_offset = 0;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => {
                    self.closed = true;
                    return;
                }
            }
        }
    }

    pub fn read_lines(&mut self) -> Vec<Result<String, String>> {
        let mut lines = Vec::new();
        let mut tmp = [0u8; 4096];
        loop {
            match (&*self.stream).read(&mut tmp) {
                Ok(0) => {
                    self.closed = true;
                    break;
                }
                Ok(n) => {
                    if self.read_buf.len() + n > MAX_RECORD_BYTES {
                        lines.push(Err("IPC request exceeds 256 KiB limit".into()));
                        self.closed = true;
                        break;
                    }
                    self.read_buf.extend_from_slice(&tmp[..n]);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => {
                    self.closed = true;
                    break;
                }
            }
        }

        while let Some(pos) = self.read_buf.iter().position(|&b| b == b'\n') {
            let mut raw: Vec<u8> = self.read_buf.drain(..=pos).collect();
            raw.pop(); // '\n'
            if raw.last() == Some(&b'\r') {
                raw.pop();
            }
            match String::from_utf8(raw) {
                Ok(s) => {
                    if !s.is_empty() {
                        lines.push(Ok(s));
                    }
                }
                Err(_) => {
                    lines.push(Err("IPC request is not valid UTF-8".into()));
                    self.closed = true;
                    break;
                }
            }
        }
        lines
    }
}

#[derive(Debug)]
pub struct IncomingRequest {
    pub client_id: u64,
    pub request: RequestEnvelope,
}

#[derive(Debug)]
pub struct PollBatch {
    pub requests: Vec<IncomingRequest>,
    pub accepted: Vec<(u64, Arc<UnixStream>)>,
    pub closed: Vec<u64>,
}

pub struct IpcServer {
    pub socket_path: PathBuf,
    pub listener: Arc<UnixListener>,
    pub clients: Vec<IpcClientConn>,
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
            clients: Vec::new(),
            next_client_id: 1,
        })
    }

    pub fn accept_pending(&mut self) -> Vec<(u64, Arc<UnixStream>)> {
        let mut accepted = Vec::new();
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    let id = self.next_client_id;
                    self.next_client_id += 1;
                    if let Ok(conn) = IpcClientConn::new(id, stream) {
                        accepted.push((id, Arc::clone(&conn.stream)));
                        self.clients.push(conn);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
        accepted
    }

    pub fn poll_requests(&mut self, instance_id: &str, revision: u64) -> PollBatch {
        let accepted = self.accept_pending();
        let mut requests = Vec::new();
        for conn in &mut self.clients {
            for item in conn.read_lines() {
                match item {
                    Ok(line) => match parse_request_line(&line) {
                        Ok(req) => requests.push(IncomingRequest {
                            client_id: conn.id,
                            request: req,
                        }),
                        Err((req_id, code, msg)) => {
                            let resp =
                                ResponseEnvelope::err(req_id, instance_id, revision, code, msg);
                            if let Ok(mut bytes) = serde_json::to_vec(&resp) {
                                bytes.push(b'\n');
                                conn.enqueue_line(bytes);
                            }
                        }
                    },
                    Err(msg) => {
                        let resp =
                            ResponseEnvelope::err(0, instance_id, revision, "invalid_request", msg);
                        if let Ok(mut bytes) = serde_json::to_vec(&resp) {
                            bytes.push(b'\n');
                            conn.enqueue_line(bytes);
                        }
                    }
                }
            }
        }
        let closed = self.flush_and_prune();
        PollBatch {
            requests,
            accepted,
            closed,
        }
    }

    pub fn send_response(&mut self, client_id: u64, resp: &ResponseEnvelope) {
        let Ok(mut bytes) = serde_json::to_vec(resp) else {
            return;
        };
        bytes.push(b'\n');
        if let Some(conn) = self.clients.iter_mut().find(|c| c.id == client_id) {
            conn.enqueue_line(bytes);
            conn.flush_writes();
        }
        self.clients.retain(|c| !c.closed);
    }

    pub fn register_subscription(
        &mut self,
        client_id: u64,
        topics: Vec<SubscribeTopic>,
        instance_id: &str,
        revision: u64,
        snapshot: Value,
    ) {
        let Some(conn) = self.clients.iter_mut().find(|c| c.id == client_id) else {
            return;
        };
        let topic_set: BTreeSet<SubscribeTopic> = topics.into_iter().collect();
        conn.subscribed = Some(topic_set);
        let env = EventEnvelope {
            version: IPC_PROTOCOL_VERSION,
            instance: instance_id.to_owned(),
            revision,
            event: "snapshot".to_owned(),
            data: snapshot,
        };
        if let Ok(mut bytes) = serde_json::to_vec(&env) {
            bytes.push(b'\n');
            conn.enqueue_line(bytes);
            conn.flush_writes();
        }
        self.clients.retain(|c| !c.closed);
    }

    pub fn publish_event(
        &mut self,
        topic: SubscribeTopic,
        event_name: &str,
        instance_id: &str,
        revision: u64,
        data: Value,
    ) {
        let env = EventEnvelope {
            version: IPC_PROTOCOL_VERSION,
            instance: instance_id.to_owned(),
            revision,
            event: event_name.to_owned(),
            data,
        };
        let Ok(mut bytes) = serde_json::to_vec(&env) else {
            return;
        };
        bytes.push(b'\n');
        for conn in &mut self.clients {
            if let Some(topics) = &conn.subscribed
                && (topics.is_empty() || topics.contains(&topic))
            {
                conn.enqueue_line(bytes.clone());
                conn.flush_writes();
            }
        }
        self.clients.retain(|c| !c.closed);
    }

    pub fn flush_and_prune(&mut self) -> Vec<u64> {
        let mut removed = Vec::new();
        for conn in &mut self.clients {
            conn.flush_writes();
            if conn.closed {
                removed.push(conn.id);
            }
        }
        self.clients.retain(|c| !c.closed);
        removed
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket_path);
    }
}

pub fn parse_request_line(line: &str) -> Result<RequestEnvelope, (u64, &'static str, String)> {
    let raw_id = serde_json::from_str::<Value>(line)
        .ok()
        .and_then(|v| v.get("id").and_then(Value::as_u64))
        .unwrap_or(0);
    let req: RequestEnvelope = serde_json::from_str(line)
        .map_err(|e| (raw_id, "invalid_request", format!("malformed request: {e}")))?;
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

pub fn send_request(socket: &Path, req: &RequestEnvelope) -> Result<ResponseEnvelope, String> {
    let mut stream = UnixStream::connect(socket)
        .map_err(|e| format!("failed to connect to {}: {e}", socket.display()))?;
    let mut line = serde_json::to_vec(req).map_err(|e| e.to_string())?;
    line.push(b'\n');
    stream
        .write_all(&line)
        .map_err(|e| format!("failed to write request: {e}"))?;
    stream.flush().map_err(|e| e.to_string())?;

    let mut reader = BufReader::new(stream);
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
    let mut stream = UnixStream::connect(socket)
        .map_err(|e| format!("failed to connect to {}: {e}", socket.display()))?;
    let req = RequestEnvelope {
        version: IPC_PROTOCOL_VERSION,
        id: 1,
        command: Command::Subscribe { topics },
        warp: None,
    };
    let mut line = serde_json::to_vec(&req).map_err(|e| e.to_string())?;
    line.push(b'\n');
    stream
        .write_all(&line)
        .map_err(|e| format!("failed to write subscribe request: {e}"))?;
    stream.flush().map_err(|e| e.to_string())?;

    let mut reader = BufReader::new(stream);
    let mut buf = String::new();
    loop {
        buf.clear();
        let n = reader
            .read_line(&mut buf)
            .map_err(|e| format!("subscription read error: {e}"))?;
        if n == 0 {
            break;
        }
        let trimmed = buf.trim_end_matches(['\r', '\n']);
        if !trimmed.is_empty() && !on_line(trimmed) {
            break;
        }
    }
    Ok(())
}

pub fn transport_error_json(id: u64, code: &str, msg: &str) -> String {
    serde_json::to_string(&json!({
        "version": IPC_PROTOCOL_VERSION,
        "id": id,
        "ok": false,
        "error": { "code": code, "message": msg }
    }))
    .unwrap_or_else(|_| "{\"ok\":false}".to_owned())
}
