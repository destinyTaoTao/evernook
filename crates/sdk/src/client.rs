//! Loopback-only HTTP/1.1 REST v1 client with Bearer authentication and keep-alive reuse.
use crate::types::*;
use evernook_storage::{Error, Result};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    sync::Mutex,
    time::Duration,
};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RESPONSE_BYTES: usize = 512 * 1024;
const MAX_HEAD_BYTES: usize = 16 * 1024;

/// Typed loopback REST v1 client authenticating with a paired Bearer token.
///
/// Strictly connects to `127.0.0.1:<port>` without DNS lookup, proxy settings,
/// or redirects. Reuses an HTTP/1.1 keep-alive socket across calls with
/// automatic single retry on stale server-closed sockets.
pub struct EverNookClient {
    port: u16,
    token: String,
    timeout: Duration,
    conn: Mutex<Option<BufReader<TcpStream>>>,
}

impl EverNookClient {
    pub fn new(port: u16, token: impl AsRef<str>) -> Result<Self> {
        if port == 0 {
            return Err("invalid_port".into());
        }
        let token = token.as_ref();
        if token.is_empty() || token.len() > 128 || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("invalid_token".into());
        }
        Ok(Self {
            port,
            token: token.to_owned(),
            timeout: DEFAULT_TIMEOUT,
            conn: Mutex::new(None),
        })
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn health(&self) -> Result<HealthResponse> {
        self.get("/v1/health")
    }

    pub fn openapi(&self) -> Result<Value> {
        self.get("/v1/openapi.json")
    }

    pub fn recall(&self, req: &RecallRequest) -> Result<RecallResponse> {
        self.post("/v1/recall", req)
    }

    /// Opt this request into remote reranking of the Normal egress view.
    /// A server-side route and grant are still required. Ordinary recall and
    /// remote embedding consent never imply reranking consent.
    pub fn recall_with_remote_rerank(&self, req: &RecallRequest) -> Result<RecallResponse> {
        if req.egress == Some(false) {
            return Err("invalid_remote_rerank".into());
        }
        let mut args = serde_json::to_value(req)?;
        args["remote_rerank"] = Value::Bool(true);
        self.post("/v1/recall", &args)
    }

    pub fn map(&self, budget: Option<usize>) -> Result<MemoryMapResponse> {
        let mut qs = QueryBuilder::new();
        if let Some(b) = budget {
            qs.push_u64("budget", b as u64);
        }
        self.get(&qs.finish("/v1/map"))
    }

    pub fn topic(&self, query: &TopicQuery) -> Result<TopicResponse> {
        let mut qs = QueryBuilder::new();
        if let Some(mid) = &query.memory_id {
            qs.push("memory_id", mid);
        }
        if let Some(b) = query.budget {
            qs.push_u64("budget", b as u64);
        }
        if let Some(e) = query.egress {
            qs.push_bool("egress", e);
        }
        let path = format!("/v1/topics/{}", encode_segment(&query.topic));
        self.get(&qs.finish(&path))
    }

    pub fn fact(&self, query: &FactQuery) -> Result<FactResponse> {
        let mut qs = QueryBuilder::new();
        if let Some(v) = &query.valid_at {
            qs.push("valid_at", v);
        }
        if let Some(v) = &query.known_at {
            qs.push("known_at", v);
        }
        if let Some(v) = query.previous {
            qs.push_bool("previous", v);
        }
        if let Some(v) = &query.previous_for {
            qs.push("previous_for", v);
        }
        if let Some(v) = &query.exclude_evidence {
            qs.push("exclude_evidence", v);
        }
        if let Some(v) = query.include_quotes {
            qs.push_bool("include_quotes", v);
        }
        if let Some(v) = query.budget {
            qs.push_u64("budget", v as u64);
        }
        if let Some(v) = query.egress {
            qs.push_bool("egress", v);
        }
        let path = format!("/v1/facts/{}", encode_segment(&query.slot));
        self.get(&qs.finish(&path))
    }

    pub fn read_items(&self, req: &ReadItemsRequest) -> Result<ReadItemsResponse> {
        self.post("/v1/items", req)
    }

    /// Pass the RFC 3339 `as_of` returned by recall to read the same fact versions.
    /// Permissions, sources and non-fact items are always checked at read time.
    pub fn read_items_at(&self, req: &ReadItemsRequest, as_of: &str) -> Result<ReadItemsResponse> {
        self.post("/v1/items", &req.at_args(as_of)?)
    }

    pub fn entity(&self, query: &EntityQuery) -> Result<EntityResponse> {
        let mut qs = QueryBuilder::new();
        if let Some(v) = &query.kind {
            qs.push("kind", v);
        }
        if let Some(v) = query.budget {
            qs.push_u64("budget", v as u64);
        }
        if let Some(v) = query.egress {
            qs.push_bool("egress", v);
        }
        if let Some(v) = &query.exclude_evidence {
            qs.push("exclude_evidence", v);
        }
        let path = format!("/v1/entities/{}", encode_segment(&query.target));
        self.get(&qs.finish(&path))
    }

    pub fn entity_timeline(&self, query: &EntityTimelineQuery) -> Result<EntityTimelineResponse> {
        let mut qs = QueryBuilder::new();
        if let Some(v) = &query.kind {
            qs.push("kind", v);
        }
        if let Some(v) = &query.valid_at {
            qs.push("valid_at", v);
        }
        if let Some(v) = &query.known_at {
            qs.push("known_at", v);
        }
        if let Some(v) = query.include_historical {
            qs.push_bool("include_historical", v);
        }
        if let Some(v) = query.budget {
            qs.push_u64("budget", v as u64);
        }
        if let Some(v) = query.egress {
            qs.push_bool("egress", v);
        }
        if let Some(v) = &query.exclude_evidence {
            qs.push("exclude_evidence", v);
        }
        let path = format!("/v1/entities/{}/timeline", encode_segment(&query.target));
        self.get(&qs.finish(&path))
    }

    pub fn capture_turn(&self, req: &TurnRequest) -> Result<TurnReceipt> {
        self.post("/v1/turns", req)
    }

    pub fn capture_evidence(&self, req: &EvidenceRequest) -> Result<EvidenceReceipt> {
        self.post("/v1/evidence", req)
    }

    pub fn get_evidence(&self, id: &str) -> Result<EvidenceRecord> {
        let path = format!("/v1/evidence/{}", encode_segment(id));
        self.get(&path)
    }

    pub fn list_proposals(&self) -> Result<Vec<Value>> {
        self.get("/v1/proposals")
    }

    pub fn decide_proposal(
        &self,
        memory_id: &str,
        req: &ProposalDecisionRequest,
    ) -> Result<ProposalDecisionResponse> {
        let path = format!("/v1/proposals/{}/decision", encode_segment(memory_id));
        self.post(&path, req)
    }

    pub fn catalog(&self, req: &CatalogQuery) -> Result<CatalogPage> {
        self.post("/v1/catalog", req)
    }

    pub fn catalog_detail(&self, req: &CatalogDetail) -> Result<Value> {
        self.post("/v1/catalog", req)
    }

    pub fn changes(&self, cursor: Option<&str>, limit: Option<i64>) -> Result<ChangesResponse> {
        let mut qs = QueryBuilder::new();
        if let Some(c) = cursor {
            qs.push("cursor", c);
        }
        if let Some(l) = limit {
            qs.push("limit", &l.to_string());
        }
        self.get(&qs.finish("/v1/changes"))
    }

    fn get<T: DeserializeOwned>(&self, target: &str) -> Result<T> {
        self.request("GET", target, None)
    }

    fn post<B: serde::Serialize, T: DeserializeOwned>(&self, target: &str, body: &B) -> Result<T> {
        let bytes = serde_json::to_vec(body)?;
        self.request("POST", target, Some(&bytes))
    }

    fn connect(&self) -> Result<BufReader<TcpStream>> {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        let stream =
            TcpStream::connect_timeout(&addr, self.timeout).map_err(|_| "service_unavailable")?;
        let _ = stream.set_nodelay(true);
        stream
            .set_read_timeout(Some(self.timeout))
            .map_err(|_| "service_unavailable")?;
        stream
            .set_write_timeout(Some(self.timeout))
            .map_err(|_| "service_unavailable")?;
        Ok(BufReader::new(stream))
    }

    fn request<T: DeserializeOwned>(
        &self,
        method: &str,
        target: &str,
        body: Option<&[u8]>,
    ) -> Result<T> {
        let host = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        let mut packet = Vec::with_capacity(256 + body.map_or(0, <[u8]>::len));
        write!(
            packet,
            "{method} {target} HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {}\r\nAccept: application/json\r\nConnection: keep-alive\r\n",
            self.token
        )
        .map_err(|_| "service_unavailable")?;
        if let Some(bytes) = body {
            write!(
                packet,
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                bytes.len()
            )
            .map_err(|_| "service_unavailable")?;
        }
        packet.extend_from_slice(b"\r\n");
        if let Some(bytes) = body {
            packet.extend_from_slice(bytes);
        }

        let cached = self.conn.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(reader) = cached {
            match self.exchange(reader, &packet, true) {
                Attempt::Done(result) => return result,
                Attempt::Stale => {}
            }
        }
        let reader = self.connect()?;
        match self.exchange(reader, &packet, false) {
            Attempt::Done(result) => result,
            Attempt::Stale => Err("service_unavailable".into()),
        }
    }

    fn exchange<T: DeserializeOwned>(
        &self,
        mut reader: BufReader<TcpStream>,
        packet: &[u8],
        reused: bool,
    ) -> Attempt<T> {
        if let Err(err) = reader.get_mut().write_all(packet) {
            if reused && is_stale_error(err.kind()) {
                return Attempt::Stale;
            }
            return Attempt::Done(Err("service_unavailable".into()));
        }

        let status_line = match read_bounded_line(&mut reader, MAX_HEAD_BYTES) {
            LineRead::Eof if reused => return Attempt::Stale,
            LineRead::Eof => return Attempt::Done(Err("service_unavailable".into())),
            LineRead::Error(err) if reused && is_stale_error(err.kind()) => return Attempt::Stale,
            LineRead::Error(err) if err.kind() == io::ErrorKind::InvalidData => {
                return Attempt::Done(Err("invalid_response".into()));
            }
            LineRead::Error(_) => return Attempt::Done(Err("service_unavailable".into())),
            LineRead::TooLong => return Attempt::Done(Err("invalid_response".into())),
            LineRead::Line(line) => line,
        };
        if !status_line.ends_with("\r\n") {
            return Attempt::Done(Err("invalid_response".into()));
        }

        let Some(status_code) = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
        else {
            return Attempt::Done(Err("invalid_response".into()));
        };

        let mut head_bytes = status_line.len();
        let mut content_length: Option<usize> = None;
        let mut keep_alive = status_line.starts_with("HTTP/1.1 ");
        let mut saw_close = false;
        let mut saw_keep_alive = false;
        loop {
            let remaining = MAX_HEAD_BYTES.saturating_sub(head_bytes);
            if remaining == 0 {
                return Attempt::Done(Err("invalid_response".into()));
            }
            let line = match read_bounded_line(&mut reader, remaining) {
                LineRead::Eof => return Attempt::Done(Err("service_unavailable".into())),
                LineRead::Error(err) if err.kind() == io::ErrorKind::InvalidData => {
                    return Attempt::Done(Err("invalid_response".into()));
                }
                LineRead::Error(_) => return Attempt::Done(Err("service_unavailable".into())),
                LineRead::TooLong => return Attempt::Done(Err("invalid_response".into())),
                LineRead::Line(line) => line,
            };
            head_bytes += line.len();
            if line == "\r\n" {
                break;
            }
            if !line.ends_with("\r\n") {
                return Attempt::Done(Err("invalid_response".into()));
            }
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim();
                let val = v.trim();
                if key.eq_ignore_ascii_case("Transfer-Encoding") {
                    return Attempt::Done(Err("invalid_response".into()));
                } else if key.eq_ignore_ascii_case("Content-Length") {
                    if content_length.is_some()
                        || val.is_empty()
                        || !val.bytes().all(|b| b.is_ascii_digit())
                    {
                        return Attempt::Done(Err("invalid_response".into()));
                    }
                    let Ok(parsed) = val.parse() else {
                        return Attempt::Done(Err("invalid_response".into()));
                    };
                    content_length = Some(parsed);
                } else if key.eq_ignore_ascii_case("Connection") {
                    for item in val.split(',') {
                        let item = item.trim();
                        if item.eq_ignore_ascii_case("close") {
                            saw_close = true;
                        } else if item.eq_ignore_ascii_case("keep-alive") {
                            saw_keep_alive = true;
                        }
                    }
                }
            }
        }
        if saw_close {
            keep_alive = false;
        } else if saw_keep_alive {
            keep_alive = true;
        }

        let Some(len) = content_length else {
            return Attempt::Done(Err("invalid_response".into()));
        };
        if len > MAX_RESPONSE_BYTES {
            return Attempt::Done(Err("invalid_response".into()));
        }
        let mut resp_body = vec![0u8; len];
        if len > 0 && reader.read_exact(&mut resp_body).is_err() {
            return Attempt::Done(Err("service_unavailable".into()));
        }

        if keep_alive {
            let mut slot = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            if slot.is_none() {
                *slot = Some(reader);
            }
        }

        if (200..300).contains(&status_code) {
            return Attempt::Done(
                serde_json::from_slice(&resp_body).map_err(|_| Error::from("invalid_response")),
            );
        }

        if let Ok(err_json) = serde_json::from_slice::<Value>(&resp_body)
            && let Some(code) = err_json["error"]["code"].as_str()
        {
            return Attempt::Done(Err(Error::from(code)));
        }
        Attempt::Done(Err(match status_code {
            401 => "unauthorized",
            403 => "permission_denied",
            404 => "not_found",
            409 => "conflict",
            503 => "service_unavailable",
            _ => "invalid_response",
        }
        .into()))
    }
}

enum Attempt<T> {
    Done(Result<T>),
    Stale,
}

enum LineRead {
    Eof,
    Line(String),
    TooLong,
    Error(io::Error),
}

fn read_bounded_line(reader: &mut BufReader<TcpStream>, max_bytes: usize) -> LineRead {
    let mut line = String::new();
    let limit = max_bytes.saturating_add(1) as u64;
    match reader.by_ref().take(limit).read_line(&mut line) {
        Ok(0) => LineRead::Eof,
        Ok(n) => {
            if n > max_bytes || !line.ends_with('\n') {
                LineRead::TooLong
            } else {
                LineRead::Line(line)
            }
        }
        Err(err) => LineRead::Error(err),
    }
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

fn encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

struct QueryBuilder {
    pairs: Vec<(String, String)>,
}

impl QueryBuilder {
    fn new() -> Self {
        Self { pairs: Vec::new() }
    }

    fn push(&mut self, key: &str, value: &str) {
        self.pairs.push((key.to_owned(), value.to_owned()));
    }

    fn push_u64(&mut self, key: &str, value: u64) {
        self.pairs.push((key.to_owned(), value.to_string()));
    }

    fn push_bool(&mut self, key: &str, value: bool) {
        self.pairs.push((
            key.to_owned(),
            if value { "true" } else { "false" }.to_owned(),
        ));
    }

    fn finish(self, base: &str) -> String {
        if self.pairs.is_empty() {
            return base.to_owned();
        }
        let mut out = String::from(base);
        out.push('?');
        for (idx, (k, v)) in self.pairs.into_iter().enumerate() {
            if idx > 0 {
                out.push('&');
            }
            out.push_str(&encode_segment(&k));
            out.push('=');
            out.push_str(&encode_segment(&v));
        }
        out
    }
}
