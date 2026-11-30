use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::time::Duration;

use serde_json::json;

use stile::command::{
    Command, EventEnvelope, IPC_PROTOCOL_VERSION, ResponseEnvelope, Revision, SplitOp,
    SubscribeTopic,
};
use stile::ipc::{
    IpcClient, IpcServer, MAX_OUTBOUND_MESSAGES, first_response, parse_request_line, responses,
};

fn at(number: u64) -> Revision<'static> {
    Revision {
        instance: "inst",
        number,
    }
}

fn poll_requests(
    server: &IpcServer,
    clients: &mut Vec<(Rc<IpcClient>, Vec<u8>)>,
    revision: u64,
) -> Vec<(Rc<IpcClient>, stile::command::RequestEnvelope)> {
    clients.extend(IpcClient::accept(&server.listener).map(|peer| (peer, Vec::new())));
    let mut ready = Vec::new();
    clients.retain_mut(|(peer, partial)| {
        let (requests, action) = peer.receive(partial, at(revision));
        ready.extend(requests.into_iter().map(|r| (peer.clone(), r)));
        action != calloop::PostAction::Remove
    });
    ready
}

#[test]
fn ipc_permissions_envelopes_and_slow_subscriber_eviction() {
    let dir = std::env::temp_dir().join(format!("stile-ipc-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let sock_path = dir.join("stile.sock");

    let mut clients = Vec::new();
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
        let reqs = poll_requests(&srv, &mut clients, 1);
        if let Some((client, req)) = reqs.into_iter().next() {
            assert!(matches!(req.command, Command::Subscribe { .. }));
            sub_client = Some(client);
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let cid = sub_client.expect("expected subscribe request");
    srv.register_subscription(
        &cid,
        vec![SubscribeTopic::Focus],
        at(10),
        json!({"revision": 10}),
    );

    // Flood many events: slow subscriber must be evicted rather than blocking or panicking.
    for i in 11..=(11 + MAX_OUTBOUND_MESSAGES as u64 + 20) {
        srv.publish_event(SubscribeTopic::Focus, "focus", at(i), json!({"seq": i}));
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
        let reqs = poll_requests(&srv, &mut clients, 99);
        if let Some((client, req)) = reqs.into_iter().next() {
            client.send_json(&at(99).reply(req.id, Ok(json!({"changed":true}))));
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
            first_response(
                responses(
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
                .unwrap(),
            )
            .unwrap()
        }
    });
    for _ in 0..50 {
        let reqs = poll_requests(&srv, &mut clients, 100);
        if let Some((client, req)) = reqs.into_iter().next() {
            client.send_json(&at(100).reply(req.id, Err(("not_found", "missing".into()))));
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
    let client = IpcClient::accept(&server.listener).next().unwrap();
    let mut partial = Vec::new();
    set_socket_send_buffer_size(&*client, 4096).unwrap();
    let mut first = br#"{"version":1,"id":1,"command":{"op":"get","what":"state"}}"#.to_vec();
    first.resize(MAX_RECORD_BYTES - 2, b' ');
    for chunk in first.chunks(32768) {
        peer.write_all(chunk).unwrap();
        assert!(client.receive(&mut partial, at(0)).0.is_empty());
    }
    peer.write_all(b"\r\n\n{\"version\":1,\"id\":2,\"command\":{\"op\":\"exit\"}}\n")
        .unwrap();
    let mut requests = client.receive(&mut partial, at(0)).0;
    requests.extend(client.receive(&mut partial, at(0)).0);
    assert_eq!(requests.iter().map(|r| r.id).collect::<Vec<_>>(), [1, 2]);

    server.register_subscription(&client, vec![], at(1), json!({}));
    let value = json!("x".repeat(32768));
    for rev in 2..=3 + MAX_OUTBOUND_MESSAGES as u64 {
        server.publish_event(SubscribeTopic::Focus, "focus", at(rev), value.clone());
    }
    assert_eq!(
        client.receive(&mut partial, at(100)).1,
        calloop::PostAction::Remove
    );
    let retired = Rc::downgrade(&client);
    drop(client);
    assert!(retired.upgrade().is_none());
    drop(server);
    fs::remove_dir(dir).unwrap();
}
