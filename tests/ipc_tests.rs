use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use serde_json::json;

use stile::command::{
    Command, EventEnvelope, IPC_PROTOCOL_VERSION, ResponseEnvelope, SplitOp, SubscribeTopic,
};
use stile::ipc::{IpcServer, MAX_OUTBOUND_MESSAGES, parse_request_line, send_request};

fn poll_requests(
    server: &mut IpcServer,
    revision: u64,
) -> Vec<(u64, stile::command::RequestEnvelope)> {
    server.accept_pending();
    let ids: Vec<_> = server.clients.keys().copied().collect();
    ids.into_iter()
        .flat_map(|id| {
            server
                .service_client(id, "inst", revision)
                .0
                .into_iter()
                .map(move |req| (id, req))
        })
        .collect()
}

#[test]
fn ipc_permissions_envelopes_and_slow_subscriber_eviction() {
    let dir = std::env::temp_dir().join(format!("stile-ipc-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let sock_path = dir.join("stile.sock");

    let mut srv = IpcServer::bind(sock_path.clone()).expect("bind ipc server");
    let dir_mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    let sock_mode = fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    assert_eq!(sock_mode, 0o600);

    // Reject bad version and unknown field.
    assert!(parse_request_line(r#"{"version":2,"id":1,"command":{"op":"reload"}}"#).is_err());
    assert!(
        parse_request_line(r#"{"version":1,"id":1,"command":{"op":"reload"},"bogus":true}"#)
            .is_err()
    );

    // Spawn a client thread sending an ordinary request, while slow subscriber never reads.
    let slow_stream = UnixStream::connect(&sock_path).unwrap();
    slow_stream.set_nonblocking(true).unwrap();

    // Register slow subscriber on server.
    let handle = std::thread::spawn({
        let sock_path = sock_path.clone();
        move || {
            let mut st = UnixStream::connect(&sock_path).unwrap();
            st.write_all(b"{\"version\":1,\"id\":9,\"command\":{\"op\":\"subscribe\",\"topics\":[\"focus\"]}}\n")
                .unwrap();
            st.flush().unwrap();
            // Do not drain reads: keep it around briefly.
            std::thread::sleep(Duration::from_millis(200));
            drop(st);
        }
    });

    // Wait for slow subscriber request.
    let mut sub_client = None;
    for _ in 0..50 {
        let reqs = poll_requests(&mut srv, 1);
        if let Some((client, req)) = reqs.into_iter().next() {
            assert!(matches!(req.command, Command::Subscribe { .. }));
            sub_client = Some(client);
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let cid = sub_client.expect("expected subscribe request");
    srv.register_subscription(
        cid,
        vec![SubscribeTopic::Focus],
        "inst",
        10,
        json!({"revision": 10}),
    );

    // Flood many events: slow subscriber must be evicted rather than blocking or panicking.
    for i in 11..=(11 + MAX_OUTBOUND_MESSAGES as u64 + 20) {
        srv.publish_event(SubscribeTopic::Focus, "focus", "inst", i, json!({"seq": i}));
    }

    // Normal request on another client still responds cleanly.
    let req_thread = std::thread::spawn({
        let sock_path = sock_path.clone();
        move || {
            let mut st = UnixStream::connect(&sock_path).unwrap();
            st.write_all(b"{\"version\":1,\"id\":42,\"command\":{\"op\":\"focus\",\"direction\":\"left\"}}\n")
                .unwrap();
            st.flush().unwrap();
            let mut line = String::new();
            BufReader::new(st).read_line(&mut line).unwrap();
            serde_json::from_str::<ResponseEnvelope>(&line).unwrap()
        }
    });

    for _ in 0..50 {
        let reqs = poll_requests(&mut srv, 99);
        if let Some((client, req)) = reqs.into_iter().next() {
            srv.send_response(
                client,
                &ResponseEnvelope::ok(req.id, "inst", 99, json!({"changed": true})),
            );
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let resp = req_thread.join().unwrap();
    assert!(resp.ok);
    assert_eq!(resp.id, 42);
    assert_eq!(resp.revision, 99);

    // Also verify send_request helper works against bad JSON/error envelopes cleanly.
    let err_thread = std::thread::spawn({
        let sock_path = sock_path.clone();
        move || {
            send_request(
                &sock_path,
                &stile::command::RequestEnvelope {
                    version: IPC_PROTOCOL_VERSION,
                    id: 7,
                    command: Command::Split {
                        axis: SplitOp::Toggle,
                    },
                    warp: None,
                },
            )
            .unwrap()
        }
    });
    for _ in 0..50 {
        let reqs = poll_requests(&mut srv, 100);
        if let Some((client, req)) = reqs.into_iter().next() {
            srv.send_response(
                client,
                &ResponseEnvelope::err(req.id, "inst", 100, "not_found", "missing"),
            );
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let err_resp = err_thread.join().unwrap();
    assert!(!err_resp.ok);
    assert_eq!(err_resp.error.unwrap().code, "not_found");

    // Verify EventEnvelope roundtrip.
    let ev = EventEnvelope {
        version: IPC_PROTOCOL_VERSION,
        instance: "inst".into(),
        revision: 1,
        event: "snapshot".into(),
        data: json!({}),
    };
    let round: EventEnvelope = serde_json::from_str(&serde_json::to_string(&ev).unwrap()).unwrap();
    assert_eq!(round.event, "snapshot");

    drop(slow_stream);
    let _ = handle.join();
    drop(srv);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn fragmented_records_and_slow_writer_cleanup() {
    use rustix::net::sockopt::set_socket_send_buffer_size;
    use stile::ipc::MAX_RECORD_BYTES;
    let dir = std::env::temp_dir().join(format!("stile-frame-test-{}", std::process::id()));
    let mut server = IpcServer::bind(dir.join("stile.sock")).unwrap();
    let mut peer = UnixStream::connect(&server.socket_path).unwrap();
    let accepted = server.accept_pending();
    let (id, stream) = &accepted[0];
    set_socket_send_buffer_size(&**stream, 4096).unwrap();
    let mut first = br#"{"version":1,"id":1,"command":{"op":"get","what":"state"}}"#.to_vec();
    first.resize(MAX_RECORD_BYTES - 2, b' ');
    for chunk in first.chunks(32768) {
        peer.write_all(chunk).unwrap();
        assert!(server.service_client(*id, "i", 0).0.is_empty());
    }
    peer.write_all(b"\r\n\n{\"version\":1,\"id\":2,\"command\":{\"op\":\"exit\"}}\n")
        .unwrap();
    let mut requests = server.service_client(*id, "i", 0).0;
    requests.extend(server.service_client(*id, "i", 0).0);
    assert_eq!(requests.iter().map(|r| r.id).collect::<Vec<_>>(), [1, 2]);

    server.register_subscription(*id, vec![], "i", 1, json!({}));
    let value = json!("x".repeat(32768));
    for rev in 2..=3 + MAX_OUTBOUND_MESSAGES as u64 {
        server.publish_event(SubscribeTopic::Focus, "focus", "i", rev, value.clone());
    }
    assert_eq!(
        server.service_client(*id, "i", 100).1,
        calloop::PostAction::Remove
    );
    assert!(server.clients.is_empty());
    drop(server);
    fs::remove_dir(dir).unwrap();
}
