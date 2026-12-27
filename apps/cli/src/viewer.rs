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
    content: CachedContent,
}
enum CachedContent {
    Base(Value),
    Ready(Page),
}
impl Cached {
    fn new(base: Value, day: chrono::NaiveDate, jobs: bool) -> Result<Self> {
        let stamp = base["checkpoint"]
            .as_str()
            .ok_or("viewer_unavailable")?
            .to_owned();
        let content = if jobs {
            CachedContent::Base(base)
        } else {
            CachedContent::Ready(Page::encode(&base, true)?)
        };
        Ok(Self {
            stamp,
            day,
            content,
        })
    }
}
#[derive(Clone)]
struct Page {
    body: Arc<[u8]>,
    tag: Option<String>,
}
impl Page {
    fn encode(page: &Value, overview: bool) -> Result<Self> {
        let body: Arc<[u8]> = serde_json::to_vec(page)?.into();
        let tag = overview.then(|| {
            let hash = format!("{:x}", Sha256::digest(&body));
            format!("W/\"{}\"", &hash[..24])
        });
        Ok(Self { body, tag })
    }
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
    #[cfg(test)]
    overview_builds: std::sync::atomic::AtomicUsize,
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
            #[cfg(test)]
            overview_builds: Default::default(),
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
    fn data(&self, section: &str) -> Result<Page> {
        let overview = section == "overview";
        // Serialize fills before opening a WAL snapshot. A queued reader must
        // not replace a newer cache entry with an older transaction's page.
        let mut guard = overview
            .then(|| self.cache.lock().map_err(|_| "viewer_unavailable"))
            .transpose()?;
        self.book.read(move |db| {
            let build = || -> Result<Value> {
                #[cfg(test)]
                if overview {
                    self.overview_builds.fetch_add(1, Ordering::Relaxed);
                }
                let mut page = dashboard_in(db, section, &serde_json::json!({}), self.jobs)?;
                if self.desktop {
                    page["desktop"] = Value::Bool(true);
                }
                if self.local {
                    page["local_mode"] = Value::Bool(true);
                }
                Ok(page)
            };
            let mut page = if let Some(cache) = guard.as_deref_mut() {
                let day = chrono::Local::now().date_naive();
                let cached = match cache {
                    Some(hit) if hit.day == day && hit.stamp == checkpoint(db, 0)? => hit,
                    _ => cache.insert(Cached::new(build()?, day, self.jobs)?),
                };
                match &cached.content {
                    CachedContent::Ready(page) => return Ok(page.clone()),
                    CachedContent::Base(base) => base.clone(),
                }
            } else {
                build()?
            };
            drop(guard);
            // Job leases and schedules change without a Normal catalog event.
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
            Page::encode(&page, overview)
        })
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
            (Some("GET"), "/overview" | "/snapshot") => match self.data(&path[1..]) {
                Ok(page) => {
                    if let Some(tag) = page.tag.as_deref()
                        && header(hs, "If-None-Match")
                            .is_some_and(|value| value.split(',').any(|part| part.trim() == tag))
                    {
                        empty_not_modified(stream, tag)
                    } else {
                        send(
                            stream,
                            "200 OK",
                            "application/json",
                            &page.body,
                            page.tag.as_deref(),
                        )
                    }
                }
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

#[cfg(test)]
mod tests {
    use super::*;
    use evernook_memory::owner;
    use evernook_models::Models;
    use serde_json::json;

    fn fetch(viewer: &Viewer, tag: Option<&str>) -> Result<(u16, String, Value)> {
        let mut stream = TcpStream::connect(viewer.addr)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let conditional = tag
            .map(|t| format!("If-None-Match: {t}\r\n"))
            .unwrap_or_default();
        write!(
            stream,
            "GET /overview HTTP/1.1\r\nHost: {}\r\nAuthorization: {}\r\n{conditional}\r\n",
            viewer.state.host, viewer.state.auth
        )?;
        let mut reply = String::new();
        stream.read_to_string(&mut reply)?;
        let (headers, body) = reply.split_once("\r\n\r\n").unwrap();
        let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        let tag = headers
            .lines()
            .find_map(|h| h.strip_prefix("ETag: "))
            .unwrap();
        let page = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(body)?
        };
        Ok((status, tag.into(), page))
    }

    #[test]
    fn overview_reuses_normal_projection_but_refreshes_schedule_and_jobs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let book = Ledger::create(dir.path().join("book"))?;
        let viewer = Viewer::start(&book, true, true, true)?;
        let builds = || viewer.state.overview_builds.load(Ordering::Relaxed);
        let (status, tag, page) = fetch(&viewer, None)?;
        assert_eq!(status, 200);
        assert!(tag.starts_with("W/\""));
        assert_eq!(page["desktop"], true);
        assert_eq!(page["local_mode"], true);
        assert!(page.get("memories").is_none() && page.get("evidence").is_none());
        assert_eq!(fetch(&viewer, None)?, (200, tag.clone(), page));
        assert_eq!(builds(), 1);
        assert_eq!(fetch(&viewer, Some(&tag))?, (304, tag.clone(), Value::Null));
        assert_eq!(builds(), 1);

        Models::new(&book, None)?.command("dream-schedule", &json!({"at":"03:30"}))?;
        let (status, schedule_tag, page) = fetch(&viewer, Some(&tag))?;
        assert_eq!(status, 200);
        assert_ne!(schedule_tag, tag);
        assert_eq!(page["dream_at"], "03:30");
        assert_eq!(builds(), 1);

        owner(&book, "note", &json!({"text":"合成缓存失效样例 JM-901"}))?;
        let (status, written_tag, page) = fetch(&viewer, Some(&schedule_tag))?;
        assert_eq!(status, 200);
        assert_ne!(written_tag, schedule_tag);
        assert_eq!(page["entry_total"], 1);
        assert_eq!(page["reviews"].as_array().unwrap().len(), 1);
        let snapshot = viewer.state.data("snapshot")?;
        assert!(snapshot.tag.is_none());
        assert!(serde_json::from_slice::<Value>(&snapshot.body)?["memories"].is_array());
        assert_eq!(builds(), 2);

        book.write(|db| {
            db.execute(
                "INSERT INTO jobs(id,kind,due,cutoff) VALUES('test','dream',?1,?1)",
                [evernook_storage::now()],
            )?;
            Ok(())
        })?;
        let (status, jobs_tag, updated) = fetch(&viewer, Some(&written_tag))?;
        assert_eq!(status, 200);
        assert_ne!(jobs_tag, written_tag);
        assert_ne!(updated["diagnostics"]["jobs"], page["diagnostics"]["jobs"]);
        assert_eq!(updated["checkpoint"], page["checkpoint"]);
        assert_eq!(builds(), 2);

        // The viewer must see both changes together, including on a cache hit
        // while a separate connection holds an uncommitted write transaction.
        book.write(|db| {
            db.execute("UPDATE memories SET state='archived'", [])?;
            db.execute("UPDATE dream_schedule SET at='04:45'", [])?;
            assert_eq!(
                fetch(&viewer, Some(&jobs_tag))?,
                (304, jobs_tag.clone(), Value::Null)
            );
            Ok(())
        })?;
        let (status, _, committed) = fetch(&viewer, Some(&jobs_tag))?;
        assert_eq!(status, 200);
        assert_eq!(committed["reviews"], json!([]));
        assert_eq!(committed["dream_at"], "04:45");
        assert_eq!(builds(), 3);
        Ok(())
    }

    #[test]
    fn plain_overview_refreshes_once_per_local_day_for_concurrent_readers() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let book = Ledger::create(dir.path().join("book"))?;
        let viewer = Viewer::start(&book, false, false, false)?;
        let first = viewer.state.data("overview")?;
        let page: Value = serde_json::from_slice(&first.body)?;
        assert!(page.get("diagnostics").is_none() && page.get("dream_at").is_none());
        owner(
            &book,
            "note",
            &json!({"text":"合成私密手记","privacy":"private"}),
        )?;
        let same = viewer.state.data("overview")?;
        assert!(Arc::ptr_eq(&first.body, &same.body));
        assert_eq!(viewer.state.overview_builds.load(Ordering::Relaxed), 1);

        // Force yesterday's key without depending on wall-clock sleeps.
        viewer.state.cache.lock().unwrap().as_mut().unwrap().day -= chrono::Duration::days(1);
        thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let fresh = viewer.state.data("overview").unwrap();
                    assert!(!Arc::ptr_eq(&first.body, &fresh.body));
                    assert_eq!(fresh.body, first.body);
                });
            }
        });
        assert_eq!(viewer.state.overview_builds.load(Ordering::Relaxed), 2);
        Ok(())
    }
}
