//! The browser receives only Normal projections. There are no write handlers
//! and the URL fragment is exchanged for an Authorization header by the page.
use evernook_memory::{checkpoint, dashboard, dashboard_in};
use evernook_models::{job_status, query_runs};
use evernook_storage::{Error, Ledger, Result, id};
use serde_json::Value;
use sha2::{Digest, Sha256};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

const MAX_QUERY: usize = 16 * 1024;
const MAX_HEADERS: usize = 16 * 1024;
const POLICY: &str = concat!(
    "Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\n",
    "X-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'none'; ",
    "script-src 'self'; style-src 'self'; connect-src 'self'; frame-ancestors 'none'; ",
    "base-uri 'none'; form-action 'none'\r\nConnection: close\r\n"
);
const ASSETS: [(&str, &str, &[u8]); 5] = [
    (
        "/",
        "text/html",
        include_bytes!("../../../src/evernook/web/index.html"),
    ),
    (
        "/watch.js",
        "text/javascript",
        include_bytes!("../../../src/evernook/web/watch.js"),
    ),
    (
        "/watch.css",
        "text/css",
        include_bytes!("../../../src/evernook/web/watch.css"),
    ),
    (
        "/explorer.js",
        "text/javascript",
        include_bytes!("../../../src/evernook/web/explorer.js"),
    ),
    (
        "/graph.js",
        "text/javascript",
        include_bytes!("../../../src/evernook/web/graph.js"),
    ),
];

pub struct Viewer {
    pub url: String,
    addr: SocketAddr,
    state: Arc<State>,
    worker: Option<JoinHandle<()>>,
}

struct Cached {
    stamp: String,
    day: chrono::NaiveDate,
    body: Arc<[u8]>,
    tag: String,
}
struct State {
    book: Ledger,
    host: String,
    auth: String,
    local: bool,
    desktop: bool,
    jobs: bool,
    stop: AtomicBool,
    cache: Mutex<Option<Cached>>,
}

fn listen() -> Result<TcpListener> {
    // Bind directly in the browser-safe dynamic range, including on systems
    // whose ephemeral port settings include blocked ports.
    for _ in 0..16 {
        let bytes = u16::from_str_radix(&id()[..4], 16).map_err(|_| "viewer_unavailable")?;
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 49152 + (bytes & 0x3fff)));
        let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        #[cfg(windows)]
        socket.set_exclusive_address(true)?;
        if let Err(e) = socket.bind(&addr.into()) {
            if matches!(
                e.kind(),
                io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied
            ) {
                continue;
            }
            return Err(e.into());
        }
        socket.listen(32)?;
        return Ok(socket.into());
    }
    Err("viewer_unavailable".into())
}

impl Viewer {
    pub fn start(book: &Ledger, local: bool, desktop: bool, jobs: bool) -> Result<Self> {
        let listener = listen()?;
        let addr = listener.local_addr()?;
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).map_err(|_| "entropy_unavailable")?;
        let access =
            base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, bytes);
        let url = format!("http://{addr}/#{access}");
        let state = Arc::new(State {
            book: book.clone(),
            host: addr.to_string(),
            auth: format!("Bearer {access}"),
            local,
            desktop,
            jobs,
            stop: AtomicBool::new(false),
            cache: Mutex::new(None),
        });
        let shared = Arc::clone(&state);
        let worker = thread::Builder::new()
            .name("viewer".into())
            .spawn(move || {
                let mut tasks: Vec<JoinHandle<()>> = vec![];
                for stream in listener.incoming() {
                    if shared.stop.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    tasks.retain(|t| !t.is_finished());
                    if tasks.len() >= 24 {
                        continue;
                    }
                    let state = Arc::clone(&shared);
                    if let Ok(handle) =
                        thread::Builder::new()
                            .name("viewer-read".into())
                            .spawn(move || {
                                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                                let _ = state.handle(&stream);
                            })
                    {
                        tasks.push(handle)
                    }
                }
                drop(listener);
                for t in tasks {
                    let _ = t.join();
                }
            })?;
        Ok(Self {
            url,
            addr,
            state,
            worker: Some(worker),
        })
    }
}
impl Drop for Viewer {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(200));
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Input<'a> {
    stream: &'a TcpStream,
    deadline: Instant,
    cancel: &'a AtomicBool,
}
impl Read for Input<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let left = self.deadline.saturating_duration_since(Instant::now());
            if self.cancel.load(Ordering::Acquire) || left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.stream
                .set_read_timeout(Some(left.min(Duration::from_millis(200))))?;
            match self.stream.read(buf) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    continue;
                }
                r => return r,
            }
        }
    }
}

fn header<'a>(headers: &'a [httparse::Header<'_>], name: &str) -> Option<&'a str> {
    let mut found = headers.iter().filter(|h| h.name.eq_ignore_ascii_case(name));
    let text = std::str::from_utf8(found.next()?.value).ok()?;
    if found.next().is_some() {
        None
    } else {
        Some(text)
    }
}
fn has(headers: &[httparse::Header<'_>], name: &str) -> bool {
    headers.iter().any(|h| h.name.eq_ignore_ascii_case(name))
}
fn length(headers: &[httparse::Header<'_>]) -> Option<usize> {
    let text = header(headers, "Content-Length")?;
    if has(headers, "Transfer-Encoding")
        || text.len() > 5
        || !text.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    text.parse::<usize>()
        .ok()
        .filter(|n| (1..=MAX_QUERY).contains(n))
}

fn send(
    mut out: &TcpStream,
    status: &str,
    mime: &str,
    body: &[u8],
    tag: Option<&str>,
) -> Result<()> {
    let mut lines = format!("HTTP/1.1 {status}\r\n{POLICY}");
    if let Some(tag) = tag {
        lines.push_str(&format!("ETag: {tag}\r\n"))
    }
    if !status.starts_with("304") {
        lines.push_str(&format!(
            "Content-Type: {mime}; charset=utf-8\r\nContent-Length: {}\r\n",
            body.len()
        ))
    }
    lines.push_str("\r\n");
    out.write_all(lines.as_bytes())?;
    out.write_all(body)?;
    Ok(())
}
fn empty(out: &TcpStream, status: &str) -> Result<()> {
    send(out, status, "text/plain", &[], None)
}

impl State {
    fn query(&self, args: &Value) -> Result<Value> {
        if args["resource"] == "runs" {
            if !self.jobs {
                return Err("permission_denied".into());
            }
            return self.book.read(|db| {
                let mut page = query_runs(db, 0, args)?;
                page["checkpoint"] = Value::String(checkpoint(db, 0)?);
                Ok(page)
            });
        }
        dashboard(&self.book, "query", args, self.jobs)
    }
    fn data(&self, section: &str) -> Result<Value> {
        self.book.read(|db| {
            let mut page = dashboard_in(db, section, &serde_json::json!({}), self.jobs)?;
            if self.desktop {
                page["desktop"] = Value::Bool(true);
            }
            if self.local {
                page["local_mode"] = Value::Bool(true);
            }
            if self.jobs {
                page["diagnostics"] = job_status(db)?;
                let at: Option<String> = db.query_row(
                    "SELECT CASE WHEN EXISTS(SELECT 1 FROM dream_schedule)
                    THEN (SELECT at FROM dream_schedule WHERE singleton=1) ELSE '21:00' END",
                    [],
                    |r| r.get(0),
                )?;
                page["dream_at"] = serde_json::json!(at);
            }
            Ok(page)
        })
    }
    fn overview(&self) -> Result<(Arc<[u8]>, String)> {
        let day = chrono::Local::now().date_naive();
        if !self.jobs {
            let stamp = self.book.read(|db| checkpoint(db, 0))?;
            if let Some(cached) = self
                .cache
                .lock()
                .map_err(|_| "viewer_unavailable")?
                .as_ref()
                && cached.stamp == stamp
                && cached.day == day
            {
                return Ok((cached.body.clone(), cached.tag.clone()));
            }
        }
        let page = self.data("overview")?;
        let body: Arc<[u8]> = serde_json::to_vec(&page)?.into();
        let hash = format!("{:x}", Sha256::digest(&body));
        let tag = format!("W/\"{}\"", &hash[..24]);
        if !self.jobs
            && let Some(stamp) = page["checkpoint"].as_str()
        {
            *self.cache.lock().map_err(|_| "viewer_unavailable")? = Some(Cached {
                stamp: stamp.into(),
                day,
                body: body.clone(),
                tag: tag.clone(),
            });
        }
        Ok((body, tag))
    }

    fn handle(&self, stream: &TcpStream) -> Result<()> {
        let mut input = BufReader::new(Input {
            stream,
            deadline: Instant::now() + Duration::from_secs(10),
            cancel: &self.stop,
        });
        let mut raw = Vec::new();
        while !raw.ends_with(b"\r\n\r\n") {
            let left = MAX_HEADERS - raw.len();
            if left == 0
                || input
                    .by_ref()
                    .take(left as u64)
                    .read_until(b'\n', &mut raw)?
                    == 0
            {
                return empty(stream, "400 Bad Request");
            }
        }
        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut request = httparse::Request::new(&mut headers);
        if !matches!(request.parse(&raw),Ok(httparse::Status::Complete(n)) if n==raw.len()) {
            return empty(stream, "400 Bad Request");
        }
        let hs = &request.headers;
        let path = request.path.unwrap_or_default();
        let get = request.method == Some("GET");
        let local = header(hs, "Host") == Some(&self.host)
            && (!has(hs, "Origin")
                || header(hs, "Origin") == Some(format!("http://{}", self.host).as_str()));
        if local
            && get
            && let Some((_, mime, bytes)) = ASSETS.iter().find(|(p, _, _)| *p == path)
        {
            return send(stream, "200 OK", mime, bytes, None);
        }
        let authorized = header(hs, "Authorization")
            .is_some_and(|v| bool::from(v.as_bytes().ct_eq(self.auth.as_bytes())));
        if !local || !authorized {
            empty(stream, "403 Forbidden")?;
            // Drain a bounded split POST body after the denial so closing a
            // Windows socket does not discard a response already sent.
            if !get && let Some(size) = length(hs) {
                input.get_mut().deadline = Instant::now() + Duration::from_millis(100);
                let _ = input.read_exact(&mut vec![0u8; size]);
            }
            return Ok(());
        }
        match (request.method, path) {
            (Some("GET"), "/overview") => match self.overview() {
                Ok((body, tag)) => {
                    if header(hs, "If-None-Match")
                        .is_some_and(|value| value.split(',').any(|part| part.trim() == tag))
                    {
                        empty_not_modified(stream, &tag)
                    } else {
                        send(stream, "200 OK", "application/json", &body, Some(&tag))
                    }
                }
                Err(_) => empty(stream, "503 Service Unavailable"),
            },
            (Some("GET"), "/snapshot") => match self.data("snapshot") {
                Ok(value) => send(
                    stream,
                    "200 OK",
                    "application/json",
                    &serde_json::to_vec(&value)?,
                    None,
                ),
                Err(_) => empty(stream, "503 Service Unavailable"),
            },
            (Some("POST"), "/query") => {
                let Some(size) = length(hs) else {
                    return empty(stream, "400 Bad Request");
                };
                let mut body = vec![0; size];
                if !header(hs, "Content-Type").is_some_and(|s| {
                    s.split(';')
                        .next()
                        .unwrap_or_default()
                        .trim()
                        .eq_ignore_ascii_case("application/json")
                }) || input.read_exact(&mut body).is_err()
                {
                    return empty(stream, "400 Bad Request");
                }
                let Ok(args) = serde_json::from_slice::<Value>(&body) else {
                    return empty(stream, "400 Bad Request");
                };
                if !args.is_object() {
                    return empty(stream, "400 Bad Request");
                }
                match self.query(&args) {
                    Ok(value) => send(
                        stream,
                        "200 OK",
                        "application/json",
                        &serde_json::to_vec(&value)?,
                        None,
                    ),
                    Err(Error(code)) if code == "storage_unavailable" => {
                        empty(stream, "503 Service Unavailable")
                    }
                    Err(Error(code)) => {
                        let status = if code == "permission_denied" {
                            "403 Forbidden"
                        } else {
                            "400 Bad Request"
                        };
                        send(
                            stream,
                            status,
                            "application/json",
                            &serde_json::to_vec(&serde_json::json!({"error":code}))?,
                            None,
                        )
                    }
                }
            }
            _ => empty(stream, "404 Not Found"),
        }
    }
}
fn empty_not_modified(out: &TcpStream, tag: &str) -> Result<()> {
    send(out, "304 Not Modified", "text/plain", &[], Some(tag))
}
