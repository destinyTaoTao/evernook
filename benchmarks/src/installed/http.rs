use super::{PRIVATE, Process, QUESTION, Result, ensure, text};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(5);

pub(super) struct Viewer<'a> {
    address: SocketAddr,
    token: &'a str,
}
impl<'a> Viewer<'a> {
    pub(super) fn parse(url: &'a str) -> Result<Self> {
        let (port, token) = url
            .strip_prefix("http://127.0.0.1:")
            .and_then(|s| s.split_once("/#"))
            .ok_or("invalid_viewer")?;
        let port = port.parse::<u16>().map_err(|_| "invalid_viewer")?;
        ensure(
            port >= 49152
                && token.len() == 43
                && token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
            "invalid_viewer",
        )?;
        Ok(Self {
            address: SocketAddr::from(([127, 0, 0, 1], port)),
            token,
        })
    }
    fn get(&self, path: &str, auth: bool) -> Result<String> {
        let mut socket = TcpStream::connect_timeout(&self.address, TIMEOUT)?;
        socket.set_read_timeout(Some(TIMEOUT))?;
        socket.set_write_timeout(Some(TIMEOUT))?;
        let bearer = if auth {
            format!("Authorization: Bearer {}\r\n", self.token)
        } else {
            String::new()
        };
        write!(
            socket,
            "GET {path} HTTP/1.1\r\nHost: {}\r\n{bearer}Connection: close\r\n\r\n",
            self.address
        )?;
        let mut data = String::new();
        socket.take(2 * 1024 * 1024).read_to_string(&mut data)?;
        let (headers, body) = data
            .split_once("\r\n\r\n")
            .ok_or("invalid_viewer_response")?;
        ensure(
            !data.contains(self.token) && !data.contains(PRIVATE),
            "viewer_leak",
        )?;
        if auth {
            ensure(
                headers.starts_with("HTTP/1.1 200 ")
                    && headers.contains("frame-ancestors 'none'")
                    && !body.is_empty(),
                "missing_viewer_asset",
            )?;
        } else {
            ensure(
                headers.starts_with("HTTP/1.1 403 ") && body.is_empty(),
                "viewer_requires_bearer",
            )?;
        }
        Ok(body.to_string())
    }

    pub(super) fn check(&self) -> Result<()> {
        for path in ["/", "/watch.js", "/watch.css", "/explorer.js", "/graph.js"] {
            self.get(path, true)?;
        }
        self.get("/snapshot", false)?;
        let snapshot: Value = serde_json::from_str(&self.get("/snapshot", true)?)?;
        ensure(
            snapshot["desktop"] == true
                && snapshot.to_string().contains("NK-521")
                && !snapshot.to_string().contains(PRIVATE),
            "desktop_snapshot",
        )
    }

    pub(super) fn closed(&self, rpc: u16) -> Result<()> {
        for addr in [self.address, SocketAddr::from(([127, 0, 0, 1], rpc))] {
            ensure(
                TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_err(),
                "listener_still_open",
            )?;
        }
        Ok(())
    }
}

// The desktop scheduler works in a different process. Accept synchronously
// here so a second model request or a missing request cannot go unnoticed.
fn respond(mut stream: TcpStream) -> Result<String> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let mut reader = BufReader::new(&stream).take(256 * 1024);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    ensure(
        line.starts_with("POST /v1/chat/completions "),
        "unexpected_model_path",
    )?;
    let mut size = 0usize;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
        let header = line.to_ascii_lowercase();
        ensure(
            !header.starts_with("authorization:"),
            "unexpected_model_credential",
        )?;
        if let Some(len) = header.strip_prefix("content-length:") {
            size = len.trim().parse().map_err(|_| "invalid_model_length")?;
        }
    }
    ensure((1..=256 * 1024).contains(&size), "invalid_model_length")?;
    let mut data = vec![0; size];
    reader.read_exact(&mut data)?;
    let body: Value = serde_json::from_slice(&data)?;
    ensure(
        body["model"] == "synthetic" && !body.to_string().contains(PRIVATE),
        "unexpected_model_input",
    )?;
    let input: Value = serde_json::from_str(text(&body["messages"][1]["content"])?)?;
    let sources = input["sources"].as_array().ok_or("missing_model_sources")?;
    let mut matched = sources
        .iter()
        .filter(|v| v["role"] == "user" && v["text"] == QUESTION);
    let source = matched.next().ok_or("missing_model_quote")?;
    ensure(
        matched.next().is_none()
            && sources
                .iter()
                .any(|v| v["role"] == "assistant" && v["text"] == format!("已收到{QUESTION}")),
        "incomplete_model_turn",
    )?;
    let draft = json!({"kind":"fact","slot":"sample","text":source["text"],
        "sources":[{"id":source["id"],"quote":source["text"]}]});
    let content = json!({"drafts":[draft]}).to_string();
    let reply = json!({"choices":[{"message":{"content":content}}]}).to_string();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}",
        reply.len()
    )?;
    Ok(text(&source["id"])?.to_string())
}

pub(super) fn consolidate(desktop: &Process) -> Result<(String, String)> {
    let pending = json!({"op":"review","state":"pending","search":""});
    ensure(
        desktop.request(pending.clone())?["items"] == json!([]),
        "unexpected_proposal",
    )?;
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let configure = |enabled: bool| {
        json!({
        "op":"configure","at":"21:00","key_env":"","dream":false,
        "mode":if enabled{"local"}else{"off"},"base_url":if enabled{url.as_str()}else{""},
        "model":if enabled{"synthetic"}else{""},"micro":enabled,"consent":false})
    };
    ensure(
        desktop.request(configure(true))?["config"]["mode"] == "local",
        "model_not_enabled",
    )?;
    desktop.request(json!({"op":"organize"}))?;
    let start = Instant::now();
    let source = loop {
        match listener.accept() {
            Ok((stream, _)) => break respond(stream)?,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e.into()),
        }
        ensure(
            start.elapsed() < Duration::from_secs(15),
            "model_request_timeout",
        )?;
        thread::sleep(Duration::from_millis(30));
    };
    let page = loop {
        let page = desktop.request(pending.clone())?;
        if page["items"] != json!([]) {
            break page;
        }
        ensure(
            start.elapsed() < Duration::from_secs(20),
            "proposal_timeout",
        )?;
        thread::sleep(Duration::from_millis(60));
    };
    ensure(
        desktop.request(configure(false))?["config"]["mode"] == "off",
        "model_not_disabled",
    )?;
    ensure(
        matches!(listener.accept(),Err(e) if e.kind()==io::ErrorKind::WouldBlock),
        "duplicate_model_request",
    )?;
    let proposal = &page["items"][0];
    ensure(
        page["total"] == 1 && proposal["kind"] == "fact" && proposal["text"] == QUESTION,
        "invalid_model_proposal",
    )?;
    let id = text(&proposal["id"])?;
    let inspected = desktop.request(json!({"op":"inspect","id":id}))?;
    let quote = &inspected["sources"][0];
    ensure(
        inspected["sources"]
            .as_array()
            .is_some_and(|v| v.len() == 1)
            && quote["role"] == "user"
            && quote["text"] == QUESTION
            && quote["id"] == source,
        "proposal_quote_mismatch",
    )?;
    ensure(
        desktop.request(json!({"op":"review","state":"current","search":"VP-993"}))?["items"]
            == json!([]),
        "unapproved_fact",
    )?;
    ensure(
        desktop.request(json!({"op":"decide","id":id,"accept":true}))?["accepted"] == true,
        "approval_failed",
    )?;
    Ok((id.to_string(), source))
}
