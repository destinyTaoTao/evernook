//! One authenticated message per loopback connection. Never resolve a hostname,
//! consult proxy settings, follow redirects, or log requests and credentials.
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use evernook_storage::{Error, Ledger, Result, bounded_text, shared_key, token_hash};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use socket2::{Domain, Socket, Type};
use subtle::ConstantTimeEq;

use crate::wire::{self, NONCE, REQUEST, RESPONSE};

pub(crate) const MAX_REQUEST: usize = 512 * 1024;
const MAX_HEAD: usize = 16 * 1024;
const MAX_CONNECTIONS: usize = 32;
const TIMEOUT: Duration = Duration::from_secs(10);
const AUTH: &str = "peer_authentication_failed";
const UNAVAILABLE: &str = "service_unavailable";
type Dispatch = dyn Fn(&str, &str, &Value) -> Result<Value> + Send + Sync;

fn address(port: u16) -> SocketAddr {
    (Ipv4Addr::LOCALHOST, port).into()
}

struct TimedRead<'a> {
    stream: &'a TcpStream,
    deadline: Instant,
    stop: Option<&'a AtomicBool>,
}

impl Read for TimedRead<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // On Windows shutdown() alone need not interrupt an outstanding recv.
        // Keep the full request deadline, but cancel silent peers promptly.
        loop {
            if self.stop.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            let left = self.deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let timeout = if self.stop.is_some() {
                left.min(Duration::from_millis(200))
            } else {
                left
            };
            self.stream.set_read_timeout(Some(timeout))?;
            match self.stream.read(buf) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    continue;
                }
                result => return result,
            }
        }
    }
}

struct Reader<'a> {
    input: BufReader<TimedRead<'a>>,
}

impl<'a> Reader<'a> {
    fn new(stream: &'a TcpStream, timeout: Duration, stop: Option<&'a AtomicBool>) -> Self {
        Self {
            input: BufReader::new(TimedRead {
                stream,
                deadline: Instant::now() + timeout,
                stop,
            }),
        }
    }

    fn available(&mut self) -> Result<&[u8]> {
        let bytes = self.input.fill_buf().map_err(|_| UNAVAILABLE)?;
        if bytes.is_empty() {
            return Err(UNAVAILABLE.into());
        }
        Ok(bytes)
    }

    fn head(&mut self) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        while bytes.len() < MAX_HEAD {
            let data = self.available()?;
            let n = data
                .iter()
                .position(|&b| b == b'\n')
                .map_or(data.len(), |n| n + 1);
            bytes.extend_from_slice(&data[..n]);
            self.input.consume(n);
            if bytes.ends_with(b"\r\n\r\n") && bytes.len() <= MAX_HEAD {
                return Ok(bytes);
            }
        }
        Err("invalid_response".into())
    }

    fn body(&mut self, headers: &[httparse::Header<'_>]) -> Result<Vec<u8>> {
        self.fixed_body(headers, MAX_REQUEST)
    }

    fn fixed_body(&mut self, headers: &[httparse::Header<'_>], limit: usize) -> Result<Vec<u8>> {
        let length: usize = header(headers, "Content-Length")
            .and_then(|s| s.parse().ok())
            .ok_or("invalid_response")?;
        if !(1..=limit).contains(&length) || has_header(headers, "Transfer-Encoding") {
            return Err("invalid_response".into());
        }
        let mut body = Vec::with_capacity(length);
        while body.len() < length {
            let data = self.available()?;
            let n = data.len().min(length - body.len());
            body.extend_from_slice(&data[..n]);
            self.input.consume(n);
        }
        Ok(body)
    }

    fn chunks(&mut self, limit: usize) -> Result<Vec<u8>> {
        let mut body = Vec::new();
        loop {
            let mut line = String::new();
            self.input.by_ref().take(20).read_line(&mut line)?;
            let size = line
                .strip_suffix("\r\n")
                .and_then(|s| usize::from_str_radix(s, 16).ok())
                .filter(|n| *n <= limit - body.len())
                .ok_or("invalid_response")?;
            let at = body.len();
            body.resize(at + size, 0);
            self.input.read_exact(&mut body[at..])?;
            let mut ending = [0u8; 2];
            self.input.read_exact(&mut ending)?;
            if ending != *b"\r\n" {
                return Err("invalid_response".into());
            }
            if size == 0 {
                return Ok(body);
            }
        }
    }
}

/// Bounded JSON responses for an already connected local presentation runtime.
/// Framing accepted here does not relax the stricter encrypted RPC format.
pub(crate) fn local_json(
    stream: &TcpStream,
    timeout: Duration,
    code: u16,
    limit: usize,
) -> Result<Value> {
    let mut reader = Reader::new(stream, timeout, None);
    let head = reader.head()?;
    let mut fields = [httparse::EMPTY_HEADER; 64];
    let mut response = httparse::Response::new(&mut fields);
    if !response
        .parse(&head)
        .is_ok_and(|status| status.is_complete())
        || response.code != Some(code)
        || (code == 200
            && (response.version != Some(1)
                || response.headers.iter().any(|field| {
                    field.name.eq_ignore_ascii_case("Connection")
                        && !field.value.eq_ignore_ascii_case(b"keep-alive")
                })))
    {
        return Err("invalid_response".into());
    }
    let body = if !has_header(response.headers, "Content-Length")
        && header(response.headers, "Transfer-Encoding")
            .is_some_and(|value| value.eq_ignore_ascii_case("chunked"))
    {
        reader.chunks(limit)?
    } else {
        reader.fixed_body(response.headers, limit)?
    };
    Ok(serde_json::from_slice(&body)?)
}

fn header<'a>(headers: &'a [httparse::Header<'_>], name: &str) -> Option<&'a str> {
    let mut matching = headers.iter().filter(|h| h.name.eq_ignore_ascii_case(name));
    let value = matching.next()?.value;
    if matching.next().is_some() {
        return None;
    }
    std::str::from_utf8(value).ok()
}

fn has_header(headers: &[httparse::Header<'_>], name: &str) -> bool {
    headers.iter().any(|h| h.name.eq_ignore_ascii_case(name))
}

pub struct Client {
    port: u16,
    token: String,
    timeout: Duration,
}

impl Client {
    pub(crate) fn agent(port: u16, token: &str) -> Result<Self> {
        let mut client = Self::new(port, token)?;
        client.timeout = Duration::from_secs(3);
        Ok(client)
    }

    pub fn new(port: u16, token: &str) -> Result<Self> {
        if port == 0 {
            return Err("invalid_port".into());
        }
        bounded_text(token, 128, false)?;
        Ok(Self {
            port,
            token: token.to_owned(),
            timeout: TIMEOUT,
        })
    }

    pub fn call(&self, op: &str, args: &Value) -> Result<Value> {
        if !args.is_object() {
            return Err("invalid_request".into());
        }
        let key = shared_key(&self.token);
        let id = token_hash(&self.token);
        let payload = serde_json::to_vec(&json!({"token":self.token,"op":op,"args":args}))?;
        let message = wire::seal(&key, REQUEST, &id, &[], &payload)?;
        if message.len() > MAX_REQUEST {
            return Err("invalid_request".into());
        }
        let peer = address(self.port);
        let mut stream =
            TcpStream::connect_timeout(&peer, self.timeout).map_err(|_| UNAVAILABLE)?;
        stream
            .set_write_timeout(Some(self.timeout))
            .map_err(|_| UNAVAILABLE)?;
        let request = format!(
            "POST /rpc HTTP/1.1\r\nHost: {peer}\r\nX-Evernook-Client: {}\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            hex::encode(id),
            message.len()
        );
        stream
            .write_all(request.as_bytes())
            .and_then(|_| stream.write_all(&message))
            .map_err(|_| UNAVAILABLE)?;
        let mut reader = Reader::new(&stream, self.timeout, None);
        let head = reader.head()?;
        let mut fields = [httparse::EMPTY_HEADER; 64];
        let mut response = httparse::Response::new(&mut fields);
        if !response
            .parse(&head)
            .is_ok_and(|status| status.is_complete())
        {
            return Err("invalid_response".into());
        }
        match response.code {
            Some(200) => {}
            Some(503) => return Err(UNAVAILABLE.into()),
            _ => return Err(AUTH.into()),
        }
        let reply = reader.body(response.headers)?;
        let decoded = wire::open(&key, RESPONSE, &id, &message[..NONCE], &reply)?;
        let mut result: Value = serde_json::from_slice(&decoded).map_err(|_| "invalid_response")?;
        if result.as_object().is_none_or(|map| map.len() != 1) {
            return Err("invalid_response".into());
        }
        if let Some(reason) = result["error"].as_str() {
            return Err(reason.into());
        }
        result
            .get_mut("result")
            .map(Value::take)
            .ok_or_else(|| "invalid_response".into())
    }
}

pub struct Server {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Wake blocking accept without an idle polling timer.
        let _ = TcpStream::connect_timeout(&address(self.port), Duration::from_millis(500));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub fn serve(
    ledger: &Ledger,
    port: u16,
    dispatch: impl Fn(&str, &str, &Value) -> Result<Value> + Send + Sync + 'static,
) -> Result<Server> {
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None)?;
    #[cfg(windows)]
    socket.set_exclusive_address(true)?;
    #[cfg(target_os = "macos")]
    socket.set_reuse_address(true)?;
    socket
        .bind(&address(port).into())
        .and_then(|()| socket.listen(64))
        .map_err(|e| {
            if matches!(
                e.kind(),
                io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied
            ) {
                Error(format!("port_in_use_or_reserved 127.0.0.1:{port}"))
            } else {
                e.into()
            }
        })?;
    let listener: TcpListener = socket.into();
    let port = listener.local_addr()?.port();
    let stop = Arc::new(AtomicBool::new(false));
    let shutdown = Arc::clone(&stop);
    let dispatch = Arc::new(dispatch);
    let ledger = ledger.clone();
    let thread = thread::Builder::new()
        .name("evernook-rpc".into())
        .spawn(move || {
            let mut tasks: Vec<JoinHandle<()>> = Vec::new();
            for stream in listener.incoming() {
                if shutdown.load(Ordering::Acquire) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                tasks.retain(|t| !t.is_finished());
                if tasks.len() >= MAX_CONNECTIONS {
                    continue;
                }
                let cancel = Arc::clone(&shutdown);
                let ledger = ledger.clone();
                let dispatch = Arc::clone(&dispatch);
                if let Ok(task) = thread::Builder::new()
                    .name("evernook-request".into())
                    .spawn(move || {
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                        let (status, body) =
                            match handle_request(&stream, port, &ledger, &*dispatch, &cancel) {
                                Ok(body) => ("200 OK", body),
                                Err(Error(e)) if e == "storage_unavailable" => {
                                    ("503 Service Unavailable", vec![])
                                }
                                Err(_) => ("403 Forbidden", vec![]),
                            };
                        // Commit may precede a disconnect. The caller can replay by source.
                        let _ = reply(&stream, status, &body);
                    })
                {
                    tasks.push(task);
                }
            }
            drop(listener);
            for worker in tasks {
                let _ = worker.join();
            }
        })?;
    Ok(Server {
        port,
        stop,
        thread: Some(thread),
    })
}

fn reply(mut stream: &TcpStream, status: &str, body: &[u8]) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/octet-stream\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)
}

fn handle_request(
    stream: &TcpStream,
    port: u16,
    ledger: &Ledger,
    dispatch: &Dispatch,
    stop: &AtomicBool,
) -> Result<Vec<u8>> {
    let mut reader = Reader::new(stream, TIMEOUT, Some(stop));
    let head = reader.head()?;
    let mut fields = [httparse::EMPTY_HEADER; 64];
    let mut request = httparse::Request::new(&mut fields);
    if !request.parse(&head).is_ok_and(|s| s.is_complete())
        || request.method != Some("POST")
        || request.path != Some("/rpc")
        || header(request.headers, "Host") != Some(address(port).to_string().as_str())
        || has_header(request.headers, "Origin")
        || !header(request.headers, "Content-Type")
            .is_some_and(|v| v.eq_ignore_ascii_case("application/octet-stream"))
    {
        return Err(AUTH.into());
    }
    let client = header(request.headers, "X-Evernook-Client").ok_or(AUTH)?;
    let mut id = [0u8; 32];
    if client.bytes().any(|b| b.is_ascii_uppercase())
        || hex::decode_to_slice(client, &mut id).is_err()
    {
        return Err(AUTH.into());
    }
    let message = reader.body(request.headers)?;
    let key = ledger
        .read(|db| {
            Ok(db
                .query_row(
                    "SELECT rpc_key FROM clients WHERE token_hash=?",
                    [id],
                    |row| row.get::<_, [u8; 32]>(0),
                )
                .optional()?)
        })
        .map_err(|_| "storage_unavailable")?
        .ok_or(AUTH)?;
    let decoded = wire::open(&key, REQUEST, &id, &[], &message)?;
    let request: Value = serde_json::from_slice(&decoded)?;
    let token = request["token"].as_str().ok_or(AUTH)?;
    let op = request["op"].as_str().ok_or(AUTH)?;
    if request.as_object().is_none_or(|map| map.len() != 3)
        || !request["args"].is_object()
        || !bool::from(token_hash(token).ct_eq(&id))
    {
        return Err(AUTH.into());
    }
    let result = match dispatch(token, op, &request["args"]) {
        Ok(result) => json!({"result":result}),
        Err(Error(error)) => json!({"error":error}),
    };
    let mut bytes = serde_json::to_vec(&result)?;
    if bytes.len() + NONCE + 16 > MAX_REQUEST {
        bytes = br#"{"error":"invalid_response"}"#.to_vec();
    }
    wire::seal(&key, RESPONSE, &id, &message[..NONCE], &bytes)
}
