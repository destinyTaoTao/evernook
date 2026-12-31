use evernook_host::{Client, serve};
use evernook_storage::{Ledger, authorize};
use serde_json::json;
use std::{
    env,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    process::{Command, Stdio},
    sync::{
        Arc, Barrier,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const CROSS_PROCESS_PAIR: &str = "EVERNOOK_TEST_CROSS_PROCESS_PAIR";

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

fn try_packet(reader: &mut BufReader<&TcpStream>) -> Option<(String, Vec<u8>)> {
    let mut length = None;
    let mut head = String::new();
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).ok()?;
        if n == 0 {
            return None;
        }
        head.push_str(&line);
        if line == "\r\n" {
            break;
        }
        if let Some(v) = line.strip_prefix("Content-Length: ") {
            length = Some(v.trim().parse::<usize>().unwrap());
        }
    }
    let mut body = vec![0; length.unwrap()];
    reader.read_exact(&mut body).ok()?;
    Some((head, body))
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
        // Reuse the keep-alive connection for the second request and replay response #1.
        let _ = packet(&first);
        first.write_all(&response).unwrap();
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

#[test]
fn keep_alive_reuses_single_tcp_connection_and_reconnects_after_server_close() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(tmp.path().join("keepalive")).unwrap();
    let token = ledger.pair("reader", &["recall"]).unwrap();
    let service = ledger.clone();
    let server = serve(&ledger, 0, move |tok, op, args| {
        if op == "fail" {
            return Err("permission_denied".into());
        }
        service.read(|db| authorize(db, tok, "recall"))?;
        Ok(args.clone())
    })
    .unwrap();
    let server_port = server.port();

    // Proxy 1: verifies 20 sequential calls (including business errors) reuse exactly 1 TCP connection.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_port = listener.local_addr().unwrap().port();
    let accepts = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(AtomicUsize::new(0));
    let proxy_accepts = Arc::clone(&accepts);
    let proxy_requests = Arc::clone(&requests);
    let proxy = thread::spawn(move || {
        let (downstream, _) = listener.accept().unwrap();
        proxy_accepts.fetch_add(1, Ordering::SeqCst);
        let upstream = TcpStream::connect(("127.0.0.1", server_port)).unwrap();
        let mut down_reader = BufReader::new(&downstream);
        let mut up_reader = BufReader::new(&upstream);
        while let Some((head, body)) = try_packet(&mut down_reader) {
            proxy_requests.fetch_add(1, Ordering::SeqCst);
            let rewritten = head.replace(
                &format!("Host: 127.0.0.1:{proxy_port}"),
                &format!("Host: 127.0.0.1:{server_port}"),
            );
            (&upstream)
                .write_all(&[rewritten.as_bytes(), &body].concat())
                .unwrap();
            let (resp_head, resp_body) = try_packet(&mut up_reader).unwrap();
            assert!(resp_head.contains("Connection: keep-alive"));
            (&downstream)
                .write_all(&[resp_head.as_bytes(), &resp_body].concat())
                .unwrap();
        }
    });

    {
        let client = Client::new(proxy_port, &token).unwrap();
        for i in 0..20usize {
            if i % 5 == 0 {
                assert_eq!(
                    client.call("fail", &json!({"i": i})).unwrap_err().0,
                    "permission_denied"
                );
            } else {
                assert_eq!(
                    client.call("context", &json!({"i": i})).unwrap(),
                    json!({"i": i})
                );
            }
        }
    }
    proxy.join().unwrap();
    assert_eq!(accepts.load(Ordering::SeqCst), 1);
    assert_eq!(requests.load(Ordering::SeqCst), 20);

    // Proxy 2: advertises keep-alive on call #1 then abruptly drops the socket;
    // client must transparently reconnect on call #2.
    let close_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let close_port = close_listener.local_addr().unwrap().port();
    let close_proxy = thread::spawn(move || {
        for _ in 0..2 {
            let (mut downstream, _) = close_listener.accept().unwrap();
            let (head, body) = packet(&downstream);
            let rewritten = head.replace(
                &format!("Host: 127.0.0.1:{close_port}"),
                &format!("Host: 127.0.0.1:{server_port}"),
            );
            let mut upstream = TcpStream::connect(("127.0.0.1", server_port)).unwrap();
            upstream
                .write_all(&[rewritten.as_bytes(), &body].concat())
                .unwrap();
            let (resp_head, resp_body) = packet(&upstream);
            assert!(resp_head.contains("Connection: keep-alive"));
            downstream
                .write_all(&[resp_head.as_bytes(), &resp_body].concat())
                .unwrap();
            // Drop downstream immediately without telling the client to close.
            drop(downstream);
        }
    });

    let client = Client::new(close_port, &token).unwrap();
    assert_eq!(
        client.call("context", &json!({"step": 1})).unwrap(),
        json!({"step": 1})
    );
    assert_eq!(
        client.call("context", &json!({"step": 2})).unwrap(),
        json!({"step": 2})
    );
    close_proxy.join().unwrap();
}

#[test]
fn bounded_worker_pool_handles_concurrent_burst_even_with_idle_keep_alive_peers() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(tmp.path().join("burst")).unwrap();
    let token = ledger.pair("reader", &["recall"]).unwrap();
    let server = serve(&ledger, 0, |_, _, args| Ok(args.clone())).unwrap();
    let port = server.port();

    // Saturate the 8-worker pool with 10 idle keep-alive clients first.
    let idle_clients: Vec<Client> = (0..10)
        .map(|i| {
            let client = Client::new(port, &token).unwrap();
            assert_eq!(
                client.call("context", &json!({"idle": i})).unwrap(),
                json!({"idle": i})
            );
            client
        })
        .collect();

    // Launch 24 simultaneous workers (3x the bounded pool size), 5 calls each.
    let burst = 24usize;
    let barrier = Arc::new(Barrier::new(burst));
    let mut handles = Vec::with_capacity(burst);
    for worker in 0..burst {
        let gate = Arc::clone(&barrier);
        let tok = token.clone();
        handles.push(thread::spawn(move || {
            let client = Client::new(port, &tok).unwrap();
            gate.wait();
            for seq in 0..5usize {
                let payload = json!({"worker": worker, "seq": seq});
                assert_eq!(client.call("context", &payload).unwrap(), payload);
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }

    // Previously idle clients must still succeed transparently (reconnecting if evicted).
    for (i, client) in idle_clients.iter().enumerate() {
        assert_eq!(
            client.call("context", &json!({"after": i})).unwrap(),
            json!({"after": i})
        );
    }

    // Dropping the server must still shut down promptly while keep-alive clients remain open.
    let start = Instant::now();
    drop(server);
    assert!(start.elapsed() < Duration::from_secs(3));
    drop(idle_clients);
}

#[test]
fn cross_process_pair_rotation_immediately_rejects_cached_token() {
    if let Ok(ledger_path) = env::var(CROSS_PROCESS_PAIR) {
        let ledger = Ledger::open(&ledger_path).unwrap();
        let rotated = ledger.pair("writer", &["capture"]).unwrap();
        let out_file = env::var("EVERNOOK_TEST_CROSS_PROCESS_OUT").unwrap();
        std::fs::write(out_file, rotated).unwrap();
        return;
    }

    let tmp = tempfile::Builder::new()
        .prefix("evernook-xproc-pair-")
        .tempdir()
        .unwrap();
    let ledger_dir = tmp.path().join("ledger");
    let out_file = tmp.path().join("rotated.token");
    let ledger = Ledger::create(&ledger_dir).unwrap();
    let token1 = ledger.pair("writer", &["capture"]).unwrap();
    let service = ledger.clone();
    let server = serve(&ledger, 0, move |token, op, args| {
        let principal = service.read(|db| authorize(db, token, op))?;
        Ok(json!({"entry": principal.entry, "args": args}))
    })
    .unwrap();

    let rotate_from_child_process = || -> String {
        let mut cmd = Command::new(env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "cross_process_pair_rotation_immediately_rejects_cached_token",
        ])
        .env(CROSS_PROCESS_PAIR, &ledger_dir)
        .env("EVERNOOK_TEST_CROSS_PROCESS_OUT", &out_file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "child pair failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        std::fs::read_to_string(&out_file).unwrap()
    };

    let client1 = Client::new(server.port(), &token1).unwrap();
    let payload = json!({"session": "xproc", "source": "s1", "role": "user", "text": "hello"});
    // Warm up both the keep-alive connection and the server's KeyCache.
    for _ in 0..3 {
        assert_eq!(
            client1.call("capture", &payload).unwrap()["entry"],
            "writer"
        );
    }

    // Rotate from a completely separate OS process and verify IMMEDIATE rejection (no sleep).
    let token2 = rotate_from_child_process();
    assert_ne!(token1, token2);
    assert_eq!(
        client1.call("capture", &payload).unwrap_err().0,
        "peer_authentication_failed"
    );

    // New token works immediately and warms cache again.
    let client2 = Client::new(server.port(), &token2).unwrap();
    for _ in 0..2 {
        assert_eq!(
            client2.call("capture", &payload).unwrap()["entry"],
            "writer"
        );
    }

    // Rotate a second time from another child process.
    let token3 = rotate_from_child_process();
    assert_ne!(token2, token3);
    assert_eq!(
        client2.call("capture", &payload).unwrap_err().0,
        "peer_authentication_failed"
    );
    let client3 = Client::new(server.port(), &token3).unwrap();
    assert_eq!(
        client3.call("capture", &payload).unwrap()["entry"],
        "writer"
    );
}

#[test]
fn pooled_key_cache_detects_cross_process_rotation_and_db_replacement() {
    let tmp = tempfile::Builder::new()
        .prefix("evernook-pooled-kc-")
        .tempdir()
        .unwrap();
    let ledger_dir = tmp.path().join("ledger");
    let alt_dir = tmp.path().join("alt");
    let out_file = tmp.path().join("rotated.token");
    let created = Ledger::create(&ledger_dir).unwrap();
    let token1 = created.pair("writer", &["capture"]).unwrap();
    drop(created);

    // Create an unrelated ledger with a distinct identity for file-replacement check.
    let alt = Ledger::create(&alt_dir).unwrap();
    let _ = alt.pair("writer", &["capture"]).unwrap();
    drop(alt);

    let ledger = Ledger::open_pooled(&ledger_dir, 4).unwrap();
    let service = ledger.clone();
    let server = serve(&ledger, 0, move |token, op, args| {
        let principal = service.read(|db| authorize(db, token, op))?;
        Ok(json!({"entry": principal.entry, "args": args}))
    })
    .unwrap();

    let payload = json!({"session": "pooled", "source": "s1", "role": "user", "text": "ok"});
    let client1 = Client::new(server.port(), &token1).unwrap();
    // Warm up pooled KeyCache across several requests.
    for _ in 0..4 {
        assert_eq!(
            client1.call("capture", &payload).unwrap()["entry"],
            "writer"
        );
    }

    // Rotate from a separate process using the shared test helper hook.
    let mut cmd = Command::new(env::current_exe().unwrap());
    cmd.args([
        "--exact",
        "cross_process_pair_rotation_immediately_rejects_cached_token",
    ])
    .env(CROSS_PROCESS_PAIR, &ledger_dir)
    .env("EVERNOOK_TEST_CROSS_PROCESS_OUT", &out_file)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "child pair failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let token2 = std::fs::read_to_string(&out_file).unwrap();
    assert_ne!(token1, token2);

    // Pooled KeyCache must invalidate immediately via `Ledger::data_version()`.
    assert_eq!(
        client1.call("capture", &payload).unwrap_err().0,
        "peer_authentication_failed"
    );
    let client2 = Client::new(server.port(), &token2).unwrap();
    for _ in 0..3 {
        assert_eq!(
            client2.call("capture", &payload).unwrap()["entry"],
            "writer"
        );
    }

    // Closing the ledger pool must leave zero open SQLite handles inside `KeyCache`,
    // even while the RPC server is still running (allowing DB replacement on Windows),
    // and replacing the DB file must immediately fail closed with storage_unavailable -> service_unavailable.
    ledger.close_pool();
    for sidecar in [
        "evernook.sqlite3-wal",
        "evernook.sqlite3-shm",
        "evernook.sqlite3-journal",
    ] {
        let _ = std::fs::remove_file(ledger_dir.join(sidecar));
    }
    std::fs::copy(
        alt_dir.join("evernook.sqlite3"),
        ledger_dir.join("evernook.sqlite3"),
    )
    .expect("KeyCache must not hold a raw SQLite handle outside Ledger::close_pool()");
    assert_eq!(
        client2.call("capture", &payload).unwrap_err().0,
        "service_unavailable"
    );
}

#[test]
fn silent_and_slowloris_sockets_do_not_starve_worker_pool() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(tmp.path().join("slowloris")).unwrap();
    let token = ledger.pair("reader", &["recall"]).unwrap();
    let server = serve(&ledger, 0, |_, _, args| Ok(args.clone())).unwrap();
    let port = server.port();

    // 1. Open 12 completely silent sockets (> WORKER_POOL_SIZE = 8).
    let silent: Vec<TcpStream> = (0..12)
        .map(|_| TcpStream::connect(("127.0.0.1", port)).unwrap())
        .collect();
    thread::sleep(Duration::from_millis(50));

    let client = Client::new(port, &token).unwrap();
    let started = Instant::now();
    assert_eq!(
        client.call("context", &json!({"phase": "silent"})).unwrap(),
        json!({"phase": "silent"})
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "silent sockets starved worker pool for {:?}",
        started.elapsed()
    );
    drop(silent);

    // 2. Open 8 drip-feed sockets sending partial HTTP headers without CRLFCRLF.
    let drip: Vec<TcpStream> = (0..8)
        .map(|_| {
            let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            s.write_all(b"POST /rpc HTTP/1.1\r\nHost: ").unwrap();
            s
        })
        .collect();
    thread::sleep(Duration::from_millis(50));

    let fresh_client = Client::new(port, &token).unwrap();
    let started = Instant::now();
    assert_eq!(
        fresh_client
            .call("context", &json!({"phase": "drip"}))
            .unwrap(),
        json!({"phase": "drip"})
    );
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "drip-feed sockets held worker pool for {:?}",
        started.elapsed()
    );
    drop(drip);
}
