//! Authenticated loopback RPC over HTTP/1.1 Keep-Alive. Never resolve a hostname,
//! consult proxy settings, follow redirects, or log requests and credentials.
use std::{
    borrow::Borrow,
    collections::{HashMap, VecDeque},
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use evernook_storage::{Error, Ledger, Result, bounded_text, shared_key, token_hash};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use socket2::{Domain, Socket, Type};
use subtle::ConstantTimeEq;

use crate::{
    server::{self, HttpResponse, mcp_http::McpSessions},
    wire::{Ciphers, NONCE, TAG},
};

pub(crate) const MAX_REQUEST: usize = 512 * 1024;
const MAX_HEAD: usize = 16 * 1024;
const MAX_CONNECTIONS: usize = 32;
const WORKER_POOL_SIZE: usize = 8;
const TIMEOUT: Duration = Duration::from_secs(10);
const INITIAL_HEAD_TIMEOUT: Duration = Duration::from_secs(2);
const INITIAL_EVICT_GRACE: Duration = Duration::from_millis(250);
const KEEP_ALIVE_IDLE: Duration = Duration::from_secs(15);
const STOP_POLL: Duration = Duration::from_millis(100);
const GRACEFUL_CLOSE_IDLE: Duration = Duration::from_millis(50);
const GRACEFUL_CLOSE_TOTAL: Duration = Duration::from_millis(250);
const GRACEFUL_CLOSE_MAX_BYTES: usize = 4 * 1024 * 1024;
const KEY_CACHE_MAX: usize = 256;
const AUTH: &str = "peer_authentication_failed";
const UNAVAILABLE: &str = "service_unavailable";
type Dispatch = dyn Fn(&str, &str, &Value) -> Result<Value> + Send + Sync;

fn address(port: u16) -> SocketAddr {
    (Ipv4Addr::LOCALHOST, port).into()
}

fn is_stale_error(kind: io::ErrorKind) -> bool {
    matches!(
        kind,
        io::ErrorKind::UnexpectedEof
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
    )
}

struct TimedRead<S> {
    stream: S,
    deadline: Instant,
    stop: Option<Arc<AtomicBool>>,
    evict: Option<Arc<AtomicUsize>>,
    evict_after: Option<Instant>,
    last_timeout: Option<Duration>,
}

impl<S: Borrow<TcpStream>> Read for TimedRead<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut stream: &TcpStream = self.stream.borrow();
        // On Windows shutdown() alone need not interrupt an outstanding recv.
        // Keep the full request deadline, but cancel silent peers promptly.
        loop {
            if self
                .stop
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Acquire))
            {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            if let Some(after) = self.evict_after
                && Instant::now() >= after
                && self
                    .evict
                    .as_ref()
                    .is_some_and(|queued| queued.load(Ordering::Acquire) > 0)
            {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            let left = self.deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let timeout = if self.stop.is_some() {
                left.min(STOP_POLL)
            } else {
                left
            };
            let needs_update = match self.last_timeout {
                None => true,
                Some(prev) => {
                    let slack = (timeout / 10).min(Duration::from_millis(50));
                    prev > timeout.saturating_add(slack) || timeout > prev.saturating_add(slack)
                }
            };
            if needs_update {
                stream.set_read_timeout(Some(timeout))?;
                self.last_timeout = Some(timeout);
            }
            match stream.read(buf) {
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

enum HeadError {
    Stale,
    Unavailable,
    InvalidResponse,
}

struct Reader<S: Borrow<TcpStream>> {
    input: BufReader<TimedRead<S>>,
}

impl<S: Borrow<TcpStream>> Reader<S> {
    fn new(
        stream: S,
        timeout: Duration,
        stop: Option<Arc<AtomicBool>>,
        evict: Option<Arc<AtomicUsize>>,
    ) -> Self {
        Self {
            input: BufReader::new(TimedRead {
                stream,
                deadline: Instant::now() + timeout,
                stop,
                evict,
                evict_after: None,
                last_timeout: None,
            }),
        }
    }

    fn stream(&self) -> &TcpStream {
        self.input.get_ref().stream.borrow()
    }

    fn reset_deadline(&mut self, timeout: Duration, evict_after: Option<Instant>) {
        let inner = self.input.get_mut();
        inner.deadline = Instant::now() + timeout;
        inner.evict_after = evict_after;
    }

    fn wait_next_request(&mut self, idle: Duration, evict_grace: Duration) -> bool {
        if !self.input.buffer().is_empty() {
            return true;
        }
        let now = Instant::now();
        let inner = self.input.get_mut();
        inner.deadline = now + idle;
        inner.evict_after = Some(now + evict_grace);
        matches!(self.input.fill_buf(), Ok(buf) if !buf.is_empty())
    }

    fn available(&mut self) -> Result<&[u8]> {
        let bytes = self.input.fill_buf().map_err(|_| UNAVAILABLE)?;
        if bytes.is_empty() {
            return Err(UNAVAILABLE.into());
        }
        Ok(bytes)
    }

    fn head_checked(&mut self) -> std::result::Result<Vec<u8>, HeadError> {
        let mut bytes = Vec::new();
        while bytes.len() < MAX_HEAD {
            let data = match self.input.fill_buf() {
                Ok([]) => {
                    return Err(if bytes.is_empty() {
                        HeadError::Stale
                    } else {
                        HeadError::Unavailable
                    });
                }
                Ok(buf) => buf,
                Err(e) => {
                    return Err(if bytes.is_empty() && is_stale_error(e.kind()) {
                        HeadError::Stale
                    } else {
                        HeadError::Unavailable
                    });
                }
            };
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
        Err(HeadError::InvalidResponse)
    }

    fn head(&mut self) -> Result<Vec<u8>> {
        self.head_checked().map_err(|err| match err {
            HeadError::Stale | HeadError::Unavailable => UNAVAILABLE.into(),
            HeadError::InvalidResponse => "invalid_response".into(),
        })
    }

    fn optional_body(
        &mut self,
        headers: &[httparse::Header<'_>],
        limit: usize,
    ) -> std::result::Result<Option<Vec<u8>>, &'static str> {
        if has_header(headers, "Transfer-Encoding") {
            return Err("invalid_request");
        }
        if !has_header(headers, "Content-Length") {
            return Ok(None);
        }
        let raw_len = header(headers, "Content-Length").ok_or("invalid_request")?;
        let length = parse_content_length(raw_len).ok_or("invalid_request")?;
        if length == 0 {
            return Ok(Some(Vec::new()));
        }
        if length > limit {
            return Err("payload_too_large");
        }
        let mut body = Vec::with_capacity(length);
        while body.len() < length {
            let data = self.available().map_err(|_| UNAVAILABLE)?;
            let n = data.len().min(length - body.len());
            body.extend_from_slice(&data[..n]);
            self.input.consume(n);
        }
        Ok(Some(body))
    }

    fn fixed_body(&mut self, headers: &[httparse::Header<'_>], limit: usize) -> Result<Vec<u8>> {
        let length = header(headers, "Content-Length")
            .and_then(parse_content_length)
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

    fn body(&mut self, headers: &[httparse::Header<'_>]) -> Result<Vec<u8>> {
        self.fixed_body(headers, MAX_REQUEST)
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
    let mut reader = Reader::new(stream, timeout, None, None);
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

fn parse_content_length(raw: &str) -> Option<usize> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    trimmed.parse().ok()
}

fn connection_has(headers: &[httparse::Header<'_>], token: &str) -> bool {
    headers
        .iter()
        .filter(|h| h.name.eq_ignore_ascii_case("Connection"))
        .filter_map(|h| std::str::from_utf8(h.value).ok())
        .flat_map(|v| v.split(','))
        .any(|item| item.trim().eq_ignore_ascii_case(token))
}

fn wants_keep_alive(version: Option<u8>, headers: &[httparse::Header<'_>]) -> bool {
    if connection_has(headers, "close") {
        return false;
    }
    match version {
        Some(1) => true,
        Some(0) => connection_has(headers, "keep-alive"),
        _ => false,
    }
}

pub struct Client {
    port: u16,
    token: String,
    id: [u8; 32],
    id_hex: String,
    ciphers: Ciphers,
    timeout: Duration,
    conn: Mutex<Option<Reader<TcpStream>>>,
}

enum CallAttempt {
    Done(Result<Value>),
    Stale,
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
        let key = shared_key(token);
        let id = token_hash(token);
        Ok(Self {
            port,
            token: token.to_owned(),
            id,
            id_hex: hex::encode(id),
            ciphers: Ciphers::new(&key),
            timeout: TIMEOUT,
            conn: Mutex::new(None),
        })
    }

    fn connect(&self) -> Result<Reader<TcpStream>> {
        let peer = address(self.port);
        let stream = TcpStream::connect_timeout(&peer, self.timeout).map_err(|_| UNAVAILABLE)?;
        let _ = stream.set_nodelay(true);
        stream
            .set_write_timeout(Some(self.timeout))
            .map_err(|_| UNAVAILABLE)?;
        Ok(Reader::new(stream, self.timeout, None, None))
    }

    fn exchange(&self, mut reader: Reader<TcpStream>, payload: &[u8], reused: bool) -> CallAttempt {
        let message = match self.ciphers.seal_request(&self.id, payload) {
            Ok(message) => message,
            Err(err) => return CallAttempt::Done(Err(err)),
        };
        if message.len() > MAX_REQUEST {
            return CallAttempt::Done(Err("invalid_request".into()));
        }
        let peer = address(self.port);
        let mut packet = Vec::with_capacity(224 + message.len());
        if write!(
            packet,
            "POST /rpc HTTP/1.1\r\nHost: {peer}\r\nX-Evernook-Client: {}\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
            self.id_hex,
            message.len()
        )
        .is_err()
        {
            return CallAttempt::Done(Err(UNAVAILABLE.into()));
        }
        packet.extend_from_slice(&message);

        reader.reset_deadline(self.timeout, None);
        let mut stream = reader.stream();
        if let Err(err) = stream.write_all(&packet) {
            if reused && is_stale_error(err.kind()) {
                return CallAttempt::Stale;
            }
            return CallAttempt::Done(Err(UNAVAILABLE.into()));
        }

        let head = match reader.head_checked() {
            Ok(head) => head,
            Err(HeadError::Stale) if reused => return CallAttempt::Stale,
            Err(HeadError::Stale | HeadError::Unavailable) => {
                return CallAttempt::Done(Err(UNAVAILABLE.into()));
            }
            Err(HeadError::InvalidResponse) => {
                return CallAttempt::Done(Err("invalid_response".into()));
            }
        };

        let mut fields = [httparse::EMPTY_HEADER; 64];
        let mut response = httparse::Response::new(&mut fields);
        if !response
            .parse(&head)
            .is_ok_and(|status| status.is_complete())
        {
            return CallAttempt::Done(Err("invalid_response".into()));
        }
        match response.code {
            Some(200) => {}
            Some(503) => return CallAttempt::Done(Err(UNAVAILABLE.into())),
            _ => return CallAttempt::Done(Err(AUTH.into())),
        }
        let keep_alive = wants_keep_alive(response.version, response.headers);
        let reply = match reader.body(response.headers) {
            Ok(reply) => reply,
            Err(err) => return CallAttempt::Done(Err(err)),
        };
        let decoded = match self
            .ciphers
            .open_response(&self.id, &message[..NONCE], &reply)
        {
            Ok(decoded) => decoded,
            Err(err) => return CallAttempt::Done(Err(err)),
        };
        let mut result: Value = match serde_json::from_slice(&decoded) {
            Ok(result) => result,
            Err(_) => return CallAttempt::Done(Err("invalid_response".into())),
        };
        if result.as_object().is_none_or(|map| map.len() != 1) {
            return CallAttempt::Done(Err("invalid_response".into()));
        }
        if keep_alive {
            let mut slot = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            if slot.is_none() {
                *slot = Some(reader);
            }
        }
        if let Some(reason) = result["error"].as_str() {
            return CallAttempt::Done(Err(reason.into()));
        }
        CallAttempt::Done(
            result
                .get_mut("result")
                .map(Value::take)
                .ok_or_else(|| "invalid_response".into()),
        )
    }

    pub fn call(&self, op: &str, args: &Value) -> Result<Value> {
        if !args.is_object() {
            return Err("invalid_request".into());
        }
        let payload = serde_json::to_vec(&json!({"token":self.token,"op":op,"args":args}))?;
        if payload.len() + NONCE + TAG > MAX_REQUEST {
            return Err("invalid_request".into());
        }
        let cached = self.conn.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(reader) = cached {
            match self.exchange(reader, &payload, true) {
                CallAttempt::Done(result) => return result,
                CallAttempt::Stale => {}
            }
        }
        let reader = self.connect()?;
        match self.exchange(reader, &payload, false) {
            CallAttempt::Done(result) => result,
            CallAttempt::Stale => Err(UNAVAILABLE.into()),
        }
    }
}

struct KeyCache {
    ledger: Ledger,
    state: Mutex<KeyCacheState>,
}

struct KeyCacheState {
    data_version: Option<u64>,
    entries: HashMap<[u8; 32], Arc<Ciphers>>,
}

impl KeyCache {
    fn new(ledger: Ledger) -> Self {
        Self {
            ledger,
            state: Mutex::new(KeyCacheState {
                data_version: None,
                entries: HashMap::new(),
            }),
        }
    }

    fn clear(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.data_version = None;
        state.entries.clear();
    }

    fn load_key(&self, id: &[u8; 32]) -> Result<Option<Arc<Ciphers>>> {
        let key: Option<[u8; 32]> = self.ledger.read(|db| {
            let mut stmt = db.prepare_cached("SELECT rpc_key FROM clients WHERE token_hash=?")?;
            Ok(stmt
                .query_row([*id], |row| row.get::<_, [u8; 32]>(0))
                .optional()?)
        })?;
        Ok(key.map(|k| Arc::new(Ciphers::new(&k))))
    }

    fn get(&self, id: &[u8; 32]) -> Result<Option<Arc<Ciphers>>> {
        // When unpooled, query through `Ledger::read` directly so every lookup
        // verifies ACLs/identity without retaining an extra SQLite file handle.
        if !self.ledger.is_pooled() {
            self.clear();
            return self.load_key(id);
        }
        let dv = match self.ledger.data_version() {
            Ok(dv) => dv,
            Err(err) => {
                self.clear();
                return Err(err);
            }
        };
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.data_version.is_none_or(|cur| dv > cur) {
                state.entries.clear();
                state.data_version = Some(dv);
            }
            if state.data_version == Some(dv)
                && let Some(ciphers) = state.entries.get(id)
            {
                return Ok(Some(Arc::clone(ciphers)));
            }
        }
        let found = match self.load_key(id) {
            Ok(found) => found,
            Err(err) => {
                self.clear();
                return Err(err);
            }
        };
        if let Some(ciphers) = &found {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.data_version == Some(dv) {
                if state.entries.len() >= KEY_CACHE_MAX {
                    state.entries.clear();
                }
                state.entries.insert(*id, Arc::clone(ciphers));
            }
        }
        Ok(found)
    }
}

struct QueueState {
    pending: VecDeque<TcpStream>,
    active: usize,
    idle_workers: usize,
    closed: bool,
}

struct ConnectionQueue {
    state: Mutex<QueueState>,
    available: Condvar,
    queued: Arc<AtomicUsize>,
}

impl ConnectionQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(QueueState {
                pending: VecDeque::new(),
                active: 0,
                idle_workers: 0,
                closed: false,
            }),
            available: Condvar::new(),
            queued: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Push a newly accepted stream if under MAX_CONNECTIONS.
    /// Returns Some(should_spawn_worker) if accepted, None if rejected at cap.
    fn push(&self, stream: TcpStream, spawned_workers: usize) -> Option<bool> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed || state.active >= MAX_CONNECTIONS {
            return None;
        }
        state.active += 1;
        state.pending.push_back(stream);
        self.queued.store(state.pending.len(), Ordering::Release);
        let need_worker = state.idle_workers == 0 && spawned_workers < WORKER_POOL_SIZE;
        drop(state);
        self.available.notify_one();
        Some(need_worker)
    }

    fn pop(&self) -> Option<TcpStream> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.idle_workers += 1;
        loop {
            if let Some(stream) = state.pending.pop_front() {
                state.idle_workers -= 1;
                self.queued.store(state.pending.len(), Ordering::Release);
                return Some(stream);
            }
            if state.closed {
                state.idle_workers -= 1;
                return None;
            }
            state = self
                .available
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    fn finish_connection(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.active = state.active.saturating_sub(1);
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        let dropped = state.pending.len();
        state.pending.clear();
        state.active = state.active.saturating_sub(dropped);
        self.queued.store(0, Ordering::Release);
        drop(state);
        self.available.notify_all();
    }
}

struct ActiveGuard<'a>(&'a ConnectionQueue);

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.0.finish_connection();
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
    serve_with_idle(ledger, port, KEEP_ALIVE_IDLE, dispatch)
}

fn serve_with_idle(
    ledger: &Ledger,
    port: u16,
    idle_timeout: Duration,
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
    let dispatch: Arc<Dispatch> = Arc::new(dispatch);
    let ledger = ledger.clone();
    let thread = thread::Builder::new()
        .name("evernook-rpc".into())
        .spawn(move || {
            let queue = Arc::new(ConnectionQueue::new());
            let key_cache = Arc::new(KeyCache::new(ledger.clone()));
            let mcp_sessions = Arc::new(McpSessions::default());
            let host = address(port).to_string();
            let mut workers: Vec<JoinHandle<()>> = Vec::with_capacity(WORKER_POOL_SIZE);

            for stream in listener.incoming() {
                if shutdown.load(Ordering::Acquire) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let Some(need_worker) = queue.push(stream, workers.len()) else {
                    continue;
                };
                if need_worker {
                    let q = Arc::clone(&queue);
                    let cancel = Arc::clone(&shutdown);
                    let dispatch = Arc::clone(&dispatch);
                    let cache = Arc::clone(&key_cache);
                    let ledger = ledger.clone();
                    let sessions = Arc::clone(&mcp_sessions);
                    let expected_host = host.clone();
                    if let Ok(worker) = thread::Builder::new()
                        .name("evernook-rpc-worker".into())
                        .spawn(move || {
                            while let Some(stream) = q.pop() {
                                let _guard = ActiveGuard(&q);
                                serve_connection(
                                    stream,
                                    &expected_host,
                                    &ledger,
                                    &cache,
                                    &sessions,
                                    &*dispatch,
                                    &cancel,
                                    &q.queued,
                                    idle_timeout,
                                );
                            }
                        })
                    {
                        workers.push(worker);
                    }
                }
            }
            drop(listener);
            queue.close();
            for worker in workers {
                let _ = worker.join();
            }
            drop(key_cache);
        })?;
    Ok(Server {
        port,
        stop,
        thread: Some(thread),
    })
}

#[allow(clippy::too_many_arguments)]
fn serve_connection(
    stream: TcpStream,
    expected_host: &str,
    ledger: &Ledger,
    key_cache: &KeyCache,
    mcp_sessions: &McpSessions,
    dispatch: &Dispatch,
    stop: &Arc<AtomicBool>,
    queued: &Arc<AtomicUsize>,
    idle_timeout: Duration,
) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let mut reader = Reader::new(
        stream,
        INITIAL_HEAD_TIMEOUT,
        Some(Arc::clone(stop)),
        Some(Arc::clone(queued)),
    );
    let mut first = true;
    loop {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let (wait_limit, evict_grace) = if first {
            (INITIAL_HEAD_TIMEOUT, INITIAL_EVICT_GRACE)
        } else {
            (idle_timeout, Duration::ZERO)
        };
        if !reader.wait_next_request(wait_limit, evict_grace) {
            break;
        }
        // Keep header completion tightly bounded against slowloris peers; once
        // headers finish parsing, `handle_http_request` grants the full `TIMEOUT`.
        reader.reset_deadline(INITIAL_HEAD_TIMEOUT, None);
        first = false;

        let Some(response) = handle_http_request(
            &mut reader,
            expected_host,
            ledger,
            key_cache,
            mcp_sessions,
            dispatch,
            stop,
            queued,
        ) else {
            break;
        };
        // Commit may precede a disconnect. The caller can replay by source.
        let wrote = write_http_response(reader.stream(), &response);
        if wrote.is_err() || !response.keep_alive {
            if wrote.is_ok() {
                graceful_close(reader.stream(), stop);
            }
            break;
        }
    }
}

/// Half-close the write side and drain unread request bytes (bounded in time
/// and size) per RFC 9112 §9.6 so early error responses such as `413 Payload Too Large`
/// are delivered cleanly instead of being discarded by a Windows TCP RST.
fn graceful_close(mut stream: &TcpStream, stop: &AtomicBool) {
    let _ = stream.shutdown(Shutdown::Write);
    let _ = stream.set_read_timeout(Some(GRACEFUL_CLOSE_IDLE));
    let deadline = Instant::now() + GRACEFUL_CLOSE_TOTAL;
    let mut drained = 0usize;
    let mut buf = [0u8; 8192];
    while drained < GRACEFUL_CLOSE_MAX_BYTES
        && !stop.load(Ordering::Acquire)
        && Instant::now() < deadline
    {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => drained += n,
        }
    }
}

fn write_http_response(mut stream: &TcpStream, resp: &HttpResponse) -> io::Result<()> {
    let connection = if resp.keep_alive {
        "keep-alive"
    } else {
        "close"
    };
    let mut packet = Vec::with_capacity(224 + resp.body.len());
    write!(
        packet,
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\nConnection: {connection}\r\n",
        resp.status,
        resp.content_type,
        resp.body.len()
    )?;
    for (name, value) in &resp.extra_headers {
        write!(packet, "{name}: {value}\r\n")?;
    }
    packet.extend_from_slice(b"\r\n");
    packet.extend_from_slice(&resp.body);
    stream.write_all(&packet)
}

#[allow(clippy::too_many_arguments)]
fn handle_http_request(
    reader: &mut Reader<TcpStream>,
    expected_host: &str,
    ledger: &Ledger,
    key_cache: &KeyCache,
    mcp_sessions: &McpSessions,
    dispatch: &Dispatch,
    stop: &Arc<AtomicBool>,
    queued: &Arc<AtomicUsize>,
) -> Option<HttpResponse> {
    let head = match reader.head() {
        Ok(head) => head,
        Err(Error(e)) if e == UNAVAILABLE => return None,
        Err(_) => {
            return Some(HttpResponse {
                status: "403 Forbidden",
                content_type: "application/octet-stream",
                body: Vec::new(),
                extra_headers: Vec::new(),
                keep_alive: false,
            });
        }
    };
    reader.reset_deadline(TIMEOUT, None);
    let mut fields = [httparse::EMPTY_HEADER; 64];
    let mut request = httparse::Request::new(&mut fields);
    if !request.parse(&head).is_ok_and(|s| s.is_complete()) {
        return Some(HttpResponse {
            status: "403 Forbidden",
            content_type: "application/octet-stream",
            body: Vec::new(),
            extra_headers: Vec::new(),
            keep_alive: false,
        });
    }
    let method = request.method.unwrap_or_default();
    let raw_target = request.path.unwrap_or_default();
    let path_only = raw_target.split_once('?').map_or(raw_target, |(p, _)| p);
    let headers = request.headers;
    let is_standard_api = path_only == "/mcp" || path_only.starts_with("/v1/");

    // Reject DNS rebinding (wrong Host) and browser cross-origin requests (any Origin)
    // across ALL routes on this loopback listener.
    if header(headers, "Host") != Some(expected_host) || has_header(headers, "Origin") {
        if is_standard_api {
            return Some(HttpResponse::error(
                "403 Forbidden",
                "forbidden_origin",
                "Loopback Host required and browser Origin headers are rejected",
                false,
            ));
        }
        return Some(HttpResponse {
            status: "403 Forbidden",
            content_type: "application/octet-stream",
            body: Vec::new(),
            extra_headers: Vec::new(),
            keep_alive: false,
        });
    }

    let can_keep_alive = wants_keep_alive(request.version, headers)
        && !stop.load(Ordering::Acquire)
        && queued.load(Ordering::Acquire) == 0;

    if path_only == "/rpc" {
        if method != "POST"
            || !header(headers, "Content-Type")
                .is_some_and(|v| v.eq_ignore_ascii_case("application/octet-stream"))
        {
            return Some(HttpResponse {
                status: "403 Forbidden",
                content_type: "application/octet-stream",
                body: Vec::new(),
                extra_headers: Vec::new(),
                keep_alive: false,
            });
        }
        let (status, body, keep_alive) =
            match handle_rpc_request(reader, headers, key_cache, dispatch) {
                Ok(body) => ("200 OK", body, can_keep_alive),
                Err(Error(e)) if e == "storage_unavailable" => {
                    ("503 Service Unavailable", vec![], false)
                }
                Err(Error(e)) if e == UNAVAILABLE => return None,
                Err(_) => ("403 Forbidden", vec![], false),
            };
        return Some(HttpResponse {
            status,
            content_type: "application/octet-stream",
            body,
            extra_headers: Vec::new(),
            keep_alive,
        });
    }

    if is_standard_api {
        let body = match reader.optional_body(headers, MAX_REQUEST) {
            Ok(body) => body,
            Err(code) if code == UNAVAILABLE => return None,
            Err(code) => return Some(server::error_response(Error::from(code), false)),
        };
        let resp = if path_only == "/mcp" {
            server::mcp_http::handle(
                method,
                headers,
                body.as_deref(),
                ledger,
                dispatch,
                mcp_sessions,
                can_keep_alive,
            )
        } else {
            server::rest::handle(
                method,
                raw_target,
                headers,
                body.as_deref(),
                ledger,
                dispatch,
                can_keep_alive,
            )
        };
        return Some(resp);
    }

    Some(HttpResponse {
        status: "403 Forbidden",
        content_type: "application/octet-stream",
        body: Vec::new(),
        extra_headers: Vec::new(),
        keep_alive: false,
    })
}

fn handle_rpc_request(
    reader: &mut Reader<TcpStream>,
    headers: &[httparse::Header<'_>],
    key_cache: &KeyCache,
    dispatch: &Dispatch,
) -> Result<Vec<u8>> {
    let client = header(headers, "X-Evernook-Client").ok_or(AUTH)?;
    let mut id = [0u8; 32];
    if client.bytes().any(|b| b.is_ascii_uppercase())
        || hex::decode_to_slice(client, &mut id).is_err()
    {
        return Err(AUTH.into());
    }
    let message = reader.body(headers)?;
    let ciphers = key_cache
        .get(&id)
        .map_err(|_| "storage_unavailable")?
        .ok_or(AUTH)?;
    let decoded = ciphers.open_request(&id, &message)?;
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
    if bytes.len() + NONCE + TAG > MAX_REQUEST {
        bytes = br#"{"error":"invalid_response"}"#.to_vec();
    }
    ciphers.seal_response(&id, &message[..NONCE], &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Client>();
    }

    #[test]
    fn server_idle_timeout_closes_connection_and_client_reconnects() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = Ledger::create(tmp.path().join("idle")).unwrap();
        let token = ledger.pair("reader", &["recall"]).unwrap();
        let server = serve_with_idle(&ledger, 0, Duration::from_millis(120), |_, _, args| {
            Ok(args.clone())
        })
        .unwrap();
        let client = Client::new(server.port(), &token).unwrap();
        assert_eq!(
            client.call("context", &json!({"n": 1})).unwrap(),
            json!({"n": 1})
        );
        // Wait past the server's idle keep-alive timeout so the server closes the socket.
        thread::sleep(Duration::from_millis(300));
        // Client must transparently detect the closed keep-alive socket and reconnect.
        assert_eq!(
            client.call("context", &json!({"n": 2})).unwrap(),
            json!({"n": 2})
        );
    }
}
