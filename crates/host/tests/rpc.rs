use evernook_host::{Client, serve};
use evernook_storage::{Ledger, authorize};
use serde_json::json;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    thread,
    time::{Duration, Instant},
};

#[test]
fn authenticated_loopback_distinguishes_business_errors_and_revocation() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(tmp.path().join("ledger")).unwrap();
    let token = ledger.pair("writer", &["capture"]).unwrap();
    let service = ledger.clone();
    let server = serve(&ledger, 0, move |token, op, args| {
        let principal = service.read(|db| authorize(db, token, op))?;
        Ok(json!({"entry":principal.entry,"args":args}))
    })
    .unwrap();
    let client = Client::new(server.port(), &token).unwrap();
    let message =
        json!({"session":"fixture", "role":"user", "source":"one", "text":"合成编号 ZX-19"});
    let receipt = client.call("capture", &message).unwrap();
    assert_eq!(receipt, json!({"entry":"writer","args":message}));
    assert_eq!(client.call("capture", &message).unwrap(), receipt);
    assert_eq!(
        client.call("status", &json!({})).unwrap_err().0,
        "permission_denied"
    );
    let _new = ledger.pair("writer", &["capture"]).unwrap();
    assert_eq!(
        client.call("capture", &message).unwrap_err().0,
        "peer_authentication_failed"
    );
}

fn packet(stream: &TcpStream) -> (String, Vec<u8>) {
    let mut reader = BufReader::new(stream);
    let mut length = None;
    let mut head = String::new();
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        head.push_str(&line);
        if line == "\r\n" {
            break;
        }
        if let Some(n) = line.strip_prefix("Content-Length: ") {
            length = Some(n.trim().parse::<usize>().unwrap());
        }
    }
    let mut body = vec![0; length.unwrap()];
    reader.read_exact(&mut body).unwrap();
    (head, body)
}

#[test]
fn wrong_peer_cannot_see_dialogue_or_return_plaintext_receipts() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let wrong_peer = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let (head, body) = packet(&stream);
        let reply = r#"{"result":{"id":"false-receipt","saved":true}}"#;
        write!(
            stream,
            "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{reply}",
            reply.len()
        )
        .unwrap();
        [head.as_bytes(), &body].concat()
    });
    let client = Client::new(port, "synthetic-pairing").unwrap();
    let reply = client.call("capture", &json!({"text":"synthetic-message"}));
    assert_eq!(reply.unwrap_err().0, "peer_authentication_failed");
    let request = wrong_peer.join().unwrap();
    assert!(!String::from_utf8_lossy(&request).contains("synthetic-"));
}

#[test]
fn receipt_belongs_to_one_request_and_loopback_headers_are_strict() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(tmp.path().join("ledger")).unwrap();
    let token = ledger.pair("reader", &["recall"]).unwrap();
    let server = serve(&ledger, 0, |_, _, _| Ok(json!("accepted"))).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let relay = thread::spawn(move || {
        let (mut first, _) = listener.accept().unwrap();
        let (head, body) = packet(&first);
        let head = head.replace(
            &format!("Host: 127.0.0.1:{port}"),
            &format!("Host: 127.0.0.1:{}", server.port()),
        );
        let forward = |head: &str| {
            let mut rpc = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
            rpc.write_all(&[head.as_bytes(), &body].concat()).unwrap();
            packet(&rpc)
        };
        for header in [
            "Origin: null",
            "Host: 127.0.0.1",
            "Transfer-Encoding: chunked",
            "Content-Length: 1",
        ] {
            let rejected = forward(&head.replace("\r\n\r\n", &format!("\r\n{header}\r\n\r\n")));
            assert!(rejected.0.starts_with("HTTP/1.1 403"));
            assert!(rejected.1.is_empty());
        }
        let (head, reply) = forward(&head);
        assert!(head.contains("Cache-Control: no-store"));
        let response = [head.as_bytes(), &reply].concat();
        first.write_all(&response).unwrap();
        let (mut second, _) = listener.accept().unwrap();
        let _ = packet(&second);
        second.write_all(&response).unwrap();
    });
    let client = Client::new(port, &token).unwrap();
    assert_eq!(client.call("context", &json!({})).unwrap(), "accepted");
    assert_eq!(
        client.call("context", &json!({})).unwrap_err().0,
        "peer_authentication_failed"
    );
    relay.join().unwrap();
}

#[test]
fn paused_peer_does_not_block_calls_or_own_the_listener_after_shutdown() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(tmp.path().join("ledger")).unwrap();
    let token = ledger.pair("reader", &["recall"]).unwrap();
    let server = serve(&ledger, 0, |_, _, _| Ok(json!(true))).unwrap();
    let port = server.port();
    assert!(serve(&ledger, port, |_, _, _| unreachable!()).is_err());
    let _paused = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let client = Client::new(port, &token).unwrap();
    assert_eq!(client.call("context", &json!({})).unwrap(), true);
    let start = Instant::now();
    drop(server);
    assert!(start.elapsed() < Duration::from_secs(3));
    let _reopened = serve(&ledger, port, |_, _, _| Ok(json!(false))).unwrap();
    assert_eq!(client.call("context", &json!({})).unwrap(), false);
}
