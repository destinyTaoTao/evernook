use evernook_host::{Client, say, serve, sync_session};
use evernook_storage::Ledger;
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    thread,
    time::{Duration, Instant},
};

fn headers(stream: &mut BufReader<TcpStream>) -> String {
    let mut lines = String::new();
    while !lines.ends_with("\r\n\r\n") {
        assert_ne!(stream.read_line(&mut lines).unwrap(), 0);
    }
    lines
}

fn fixture(port: u16) -> Value {
    json!({"baseUrl":format!("http://127.0.0.1:{port}"),"clientId":"client-123456789abc","instanceId":"rt-123456789abc",
        "scopes":["express"],"token":"a".repeat(40)})
}

fn peer(listener: TcpListener, prove: bool, chunked: bool) -> Option<String> {
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let start = Instant::now();
    let mut stream = loop {
        match listener.accept() {
            Ok((socket, _)) => {
                socket.set_nonblocking(false).unwrap();
                break BufReader::new(socket);
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    && start.elapsed() < Duration::from_secs(6) =>
            {
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => panic!("no presentation request received"),
        }
    };
    stream
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let first = headers(&mut stream);
    assert!(first.starts_with("GET /v1/health HTTP/1.1\r\n"));
    assert!(!first.contains("Bearer") && !first.contains("hello"));
    assert!(first.contains("x-maneki-client-id: client-123456789abc\r\n"));
    let challenge = first
        .lines()
        .find_map(|line| line.strip_prefix("x-maneki-challenge: "))
        .unwrap();
    assert_eq!(challenge.len(), 43);
    let identity = fixture(port);
    let encoded = json!([
        "maneki-client-proof-v2",
        identity["clientId"],
        challenge,
        identity["instanceId"],
        port
    ]);
    let mut mac = Hmac::<Sha256>::new_from_slice(&Sha256::digest(if prove {
        "a".repeat(40)
    } else {
        "b".repeat(40)
    }))
    .unwrap();
    mac.update(encoded.to_string().as_bytes());
    let body=json!({"status":"ok","protocolVersion":2,"instanceId":identity["instanceId"],"clientProof":hex::encode(mac.finalize().into_bytes())}).to_string();
    if chunked {
        write!(
            stream.get_mut(),
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
            body.len()
        )
        .unwrap();
    } else {
        write!(
            stream.get_mut(),
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    }
    if !prove {
        assert_eq!(stream.read(&mut [0_u8; 1]).unwrap(), 0);
        return None;
    }
    let post = headers(&mut stream);
    assert!(post.starts_with("POST /v1/expressions/say HTTP/1.1"));
    assert!(post.contains(&format!("Bearer {}", "a".repeat(40))));
    let n = post
        .lines()
        .find_map(|l| l.strip_prefix("Content-Length: "))
        .unwrap()
        .parse::<usize>()
        .unwrap();
    let mut data = vec![0_u8; n];
    stream.read_exact(&mut data).unwrap();
    let body = json!({"accepted":true}).to_string();
    write!(
        stream.get_mut(),
        "HTTP/1.1 202 Accepted\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    Some(
        serde_json::from_slice::<Value>(&data).unwrap()["text"]
            .as_str()
            .unwrap()
            .to_owned(),
    )
}

#[test]
fn only_an_authenticated_socket_receives_a_sanitized_reply() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("express.json");
    for (prove, chunked) in [(true, false), (false, false), (true, true)] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        fs::write(
            &path,
            fixture(listener.local_addr().unwrap().port()).to_string(),
        )
        .unwrap();
        let server = thread::spawn(move || peer(listener, prove, chunked));
        let accepted = say(&path, &format!("hello\nworld\u{202e} {}", "🌲".repeat(100)));
        assert_eq!(accepted, prove);
        if let Some(text) = server.join().unwrap() {
            assert!(
                text.starts_with("hello world 🌲")
                    && text.ends_with('…')
                    && text.encode_utf16().count() <= 160
            );
        }
    }
}

#[test]
fn scopes_endpoint_and_secrets_are_checked_before_opening_a_socket() {
    let tmp = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut cred = fixture(listener.local_addr().unwrap().port());
    let path = tmp.path().join("express.json");
    fs::write(&path, cred.to_string()).unwrap();
    assert!(!say(&path, "api key: synthetic-fixture"));
    for (key, value) in [
        ("scopes", json!(["express", "remind"])),
        ("clientId", json!("root")),
        ("baseUrl", json!("https://example.invalid")),
    ] {
        let prev = cred[key].take();
        cred[key] = value;
        fs::write(&path, cred.to_string()).unwrap();
        assert!(!say(&path, "synthetic"));
        cred[key] = prev;
    }
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

fn pack(row: Value, compressed: bool) -> Vec<u8> {
    let mut data = serde_json::to_vec(&row).unwrap();
    data.push(b'\n');
    if compressed {
        ruzstd::encoding::compress_to_vec(
            data.as_slice(),
            ruzstd::encoding::CompressionLevel::Fastest,
        )
    } else {
        data
    }
}

fn turn(turn: u64, at: i64, compressed: bool) -> Vec<u8> {
    let events = [
        ("turn/start", json!({"turn":turn})),
        (
            "user/message",
            json!({"role":"user","source":{"kind":"user"},"content":[{"type":"text","text":"fixture"}]}),
        ),
        (
            "assistant/message",
            json!({"turn":turn,"message":{"role":"assistant","source":{"kind":"model"},"content":[{"type":"text","text":format!("fixture {turn}")}]}}),
        ),
        (
            "turn/end",
            json!({"turn":turn,"reason":{"kind":"completed"}}),
        ),
    ];
    events.into_iter().enumerate().flat_map(|(i,(kind,data))|pack(
        json!({"type":kind,"data":data,"time":at,"surfaceOp":"append","seq":turn*4+i as u64}),compressed
    )).collect()
}

#[test]
fn following_skips_existing_inflight_and_historical_turns_in_both_encodings() {
    for compressed in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = Ledger::create(tmp.path().join("root")).unwrap();
        let service = ledger.clone();
        let (ack, received) = std::sync::mpsc::channel::<()>();
        let server = serve(&ledger, 0, move |token, op, args| {
            if op == "session.end" {
                let _ = ack.send(());
                return Ok(Value::Null);
            }
            service.rpc(token, op, args)
        })
        .unwrap();
        let client =
            Client::new(server.port(), &ledger.pair("dsh", &["capture"]).unwrap()).unwrap();
        let token = tmp.path().join("express.json");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let copy = listener.try_clone().unwrap();
        fs::write(
            &token,
            fixture(listener.local_addr().unwrap().port()).to_string(),
        )
        .unwrap();
        let display = thread::spawn(move || peer(copy, true, false));
        let path = tmp
            .path()
            .join(if compressed { "log.zstd" } else { "log.jsonl" });
        let old = 1700000000000_i64;
        let header = pack(
            json!({"type":"session","version":4,"isSeeded":false,"delegationDepth":0,"id":"log"}),
            compressed,
        );
        let mut start = header;
        start.extend(turn(0, old, compressed));
        start.extend(&turn(1, old, compressed)[..7]);
        fs::write(&path, &start).unwrap();
        let log = path.clone();
        let task = thread::spawn(move || sync_session(&client, &log, false, true, Some(&token)));
        received.recv_timeout(Duration::from_secs(5)).unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        let second = turn(1, now, compressed);
        assert!(start.ends_with(&second[..7]));
        let mut tail = second[7..].to_vec();
        tail.extend(turn(2, old, compressed));
        tail.extend(turn(3, now, compressed));
        // Deterministically end --follow by emitting a malformed record.
        tail.extend(pack(json!({}), compressed));
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&tail)
            .unwrap();
        assert_eq!(task.join().unwrap().unwrap_err().0, "invalid_dsh_sequence");
        assert_eq!(display.join().unwrap().as_deref(), Some("fixture 3"));
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}
