//! Bounded JSON HTTP for every protocol. Provider response text and
//! credentials never enter errors. Calls are pure (no provider-side effect
//! EverNook depends on), so bounded retries are safe; each retry re-checks
//! revocation and the caller's lease-derived deadline first.
use crate::{
    provider::Protocol,
    providers::{Provider, Router},
    selection,
};
use chrono::{DateTime, Utc};
use evernook_storage::{Error, Result};
use serde_json::Value;
use std::{
    sync::LazyLock,
    thread,
    time::{Duration, Instant},
};
use ureq::{
    Agent, RequestBuilder,
    tls::{RootCerts, TlsConfig, TlsProvider},
};

pub const SUMMARY_BYTES: usize = 65_536;
pub(crate) const CHAT_OUTPUT: usize = 262_144;
pub(crate) const EMBED_INPUT: usize = 131_072;
pub(crate) const RERANK_INPUT: usize = 512 * 1024;
pub(crate) const EMBED_OUTPUT: usize = 4 * 1024 * 1024;
pub(crate) const PROBE_OUTPUT: usize = 1024 * 1024;
/// Longest server-requested `Retry-After` honored inside one attempt.
const MAX_WAIT: Duration = Duration::from_secs(30);
/// A retry needs at least this much time before the deadline.
const MIN_ATTEMPT: Duration = Duration::from_secs(1);
const SLEEP_SLICE: Duration = Duration::from_millis(100);

type CallResult<T> = std::result::Result<T, Failure>;

// Reuse TLS context, OS certificate verifier, and HTTP/1.1 connection pool
// across calls while keeping proxy/redirect guards and per-request timeouts.
static SHARED_AGENT: LazyLock<Agent> = LazyLock::new(|| {
    Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .into()
});

/// One HTTP exchange. `body: None` is a GET (discovery only).
pub(crate) struct Call<'a> {
    pub path: String,
    pub body: Option<&'a Value>,
    pub input_limit: usize,
    pub output_limit: usize,
    pub timeout: Duration,
    pub retries: u8,
    /// RFC 3339 instant after which no retry may start (page deadline).
    pub deadline: Option<&'a str>,
    /// Validate the request's source snapshot before every dispatch.
    pub verify: Option<&'a dyn Fn() -> bool>,
}

impl<'a> Call<'a> {
    pub fn chat(
        provider: &Provider,
        body: &'a Value,
        deadline: Option<&'a str>,
        verify: Option<&'a dyn Fn() -> bool>,
    ) -> Self {
        Self {
            path: provider.protocol().chat().chat_path(provider),
            body: Some(body),
            input_limit: SUMMARY_BYTES,
            output_limit: CHAT_OUTPUT,
            timeout: provider.timeout(),
            retries: provider.retries(),
            deadline,
            verify,
        }
    }
}

#[derive(Debug)]
pub(crate) struct Failure {
    pub code: &'static str,
    pub status: Option<u16>,
    retry: Option<Option<Duration>>,
}

impl Failure {
    fn fatal(code: &'static str) -> Self {
        Self {
            code,
            status: None,
            retry: None,
        }
    }
    /// The server refused the request shape (e.g. an unsupported
    /// `response_format`) without processing it.
    pub fn rejected(&self) -> bool {
        matches!(self.status, Some(400 | 404 | 422))
    }
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        failure.code.into()
    }
}

fn transport_failure(e: ureq::Error) -> Failure {
    let code = match e {
        ureq::Error::Timeout(_) => "provider_timeout",
        ureq::Error::BodyExceedsLimit(_) => "model_response_too_large",
        ureq::Error::Protocol(_) | ureq::Error::LargeResponseHeader(_, _) => {
            "invalid_model_response"
        }
        // Refused or reset before a response: nothing was produced.
        ureq::Error::ConnectionFailed | ureq::Error::Io(_) => {
            return Failure {
                code: "provider_failed",
                status: None,
                retry: Some(None),
            };
        }
        _ => "provider_failed",
    };
    Failure::fatal(code)
}

/// Seconds or an HTTP-date; anything else falls back to exponential backoff.
fn retry_after(value: Option<&str>) -> Option<Duration> {
    let value = value?.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let at = DateTime::parse_from_rfc2822(value).ok()?;
    Some(
        (at.with_timezone(&Utc) - Utc::now())
            .to_std()
            .unwrap_or_default(),
    )
}

fn status_failure(status: u16, after: Option<&str>) -> Failure {
    let (code, retry) = match status {
        429 => ("provider_rate_limited", Some(retry_after(after))),
        408 | 500 | 502 | 503 | 504 | 529 => ("provider_failed", Some(retry_after(after))),
        _ => ("provider_failed", None),
    };
    Failure {
        code,
        status: Some(status),
        retry,
    }
}

/// Time left before an RFC 3339 deadline, or `None` when it has passed or
/// cannot be read (which forbids any further attempt).
pub(crate) fn remaining(deadline: &str) -> Option<Duration> {
    let end = DateTime::parse_from_rfc3339(deadline).ok()?;
    let current = DateTime::parse_from_rfc3339(&selection::current_time()).ok()?;
    (end.with_timezone(&Utc) - current.with_timezone(&Utc))
        .to_std()
        .ok()
        .filter(|left| !left.is_zero())
}

pub(crate) fn may_start(deadline: Option<&str>, verify: Option<&dyn Fn() -> bool>) -> bool {
    deadline.is_none_or(|d| remaining(d).is_some_and(|left| left >= MIN_ATTEMPT))
        && verify.is_none_or(|check| check())
}

fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(500u64 << attempt.saturating_sub(1).min(4))
}

impl Router {
    /// Sleep in short slices so revocation aborts backoff promptly.
    fn sleep_unless_revoked(&self, wait: Duration) -> bool {
        let start = Instant::now();
        while let Some(left) = wait.checked_sub(start.elapsed()) {
            if left.is_zero() {
                break;
            }
            if self.revoked() {
                return false;
            }
            thread::sleep(left.min(SLEEP_SLICE));
        }
        !self.revoked()
    }

    /// Send with bounded retries on 408/429/5xx and refused connections.
    /// Never retried: timeouts (a slow model would double the cost), other
    /// 4xx, oversized or malformed replies.
    pub(crate) fn call(&self, provider: &Provider, call: &Call<'_>) -> CallResult<Value> {
        let body = match call.body {
            Some(value) => {
                let bytes =
                    serde_json::to_vec(value).map_err(|_| Failure::fatal("invalid_model_task"))?;
                if bytes.len() > call.input_limit {
                    return Err(Failure::fatal("model_input_too_large"));
                }
                Some(bytes)
            }
            None => None,
        };
        let mut attempt = 0u32;
        loop {
            let mut timeout = call.timeout;
            if attempt == 0 {
                if call.verify.is_some_and(|check| !check()) {
                    return Err(Failure::fatal("provider_failed"));
                }
            } else {
                if !may_start(call.deadline, call.verify) {
                    return Err(Failure::fatal("provider_failed"));
                }
                if let Some(deadline) = call.deadline {
                    timeout = timeout.min(remaining(deadline).unwrap_or_default());
                }
            }
            let failure = match self.once(provider, call, body.as_deref(), timeout) {
                Ok(value) => return Ok(value),
                Err(failure) => failure,
            };
            attempt += 1;
            let Some(after) = failure.retry else {
                return Err(failure);
            };
            let wait = after.unwrap_or_else(|| backoff(attempt));
            if attempt > u32::from(call.retries)
                || wait > MAX_WAIT
                || call
                    .deadline
                    .is_some_and(|d| remaining(d).is_none_or(|left| left < wait + MIN_ATTEMPT))
                || call.verify.is_some_and(|check| !check())
            {
                return Err(failure);
            }
            if !self.sleep_unless_revoked(wait) {
                return Err(Failure::fatal("provider_unconfigured"));
            }
        }
    }

    fn once(
        &self,
        provider: &Provider,
        call: &Call<'_>,
        body: Option<&[u8]>,
        timeout: Duration,
    ) -> CallResult<Value> {
        let wire = provider.protocol().chat();
        let url = format!("{}{}", wire.base(provider), call.path);
        let mut response = match body {
            Some(bytes) => {
                let req = self.prepare(provider, SHARED_AGENT.post(url), timeout)?;
                req.header("Content-Type", "application/json").send(bytes)
            }
            None => self
                .prepare(provider, SHARED_AGENT.get(url), timeout)?
                .call(),
        }
        .map_err(transport_failure)?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let after = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok());
            return Err(status_failure(status, after));
        }
        let raw = response
            .body_mut()
            .with_config()
            .limit(call.output_limit as u64)
            .read_to_vec()
            .map_err(transport_failure)?;
        let value: Value =
            serde_json::from_slice(&raw).map_err(|_| Failure::fatal("invalid_model_response"))?;
        if !(value.is_object() || value.is_array()) {
            return Err(Failure::fatal("invalid_model_response"));
        }
        Ok(value)
    }

    fn prepare<B>(
        &self,
        provider: &Provider,
        req: RequestBuilder<B>,
        timeout: Duration,
    ) -> CallResult<RequestBuilder<B>> {
        let wire = provider.protocol().chat();
        let mut req = req
            .config()
            .timeout_global(Some(timeout))
            .https_only(provider.remote)
            .http_status_as_error(false)
            .build()
            .header("Accept", "application/json");
        for (name, value) in wire.headers() {
            req = req.header(*name, *value);
        }
        if let Some(name) = &provider.key_env {
            let key =
                std::env::var(name).map_err(|_| Failure::fatal("provider_key_unavailable"))?;
            if key.is_empty() || key.len() > 4096 || !key.bytes().all(|b| b.is_ascii_graphic()) {
                return Err(Failure::fatal("provider_key_unavailable"));
            }
            for (header, value) in wire.auth(&key) {
                req = req.header(header, value);
            }
        }
        // Last check before every attempt: changing desktop settings while a
        // page is being assembled (or during backoff) revokes it without
        // aborting in-flight calls.
        if self.revoked() {
            return Err(Failure::fatal("provider_unconfigured"));
        }
        Ok(req)
    }

    /// 0.6 entry point kept for the embedding client. Embedding payloads are
    /// OpenAI-shaped (`{"model","input"}`) and are translated per protocol,
    /// with replies normalized back to `{"data":[{"index","embedding"}]}`.
    pub fn request_embeddings(
        &self,
        provider: &Provider,
        payload: &Value,
        query: bool,
        verify: &dyn Fn() -> bool,
    ) -> Result<Value> {
        let protocol = provider.protocol();
        let wire = protocol.embedding().ok_or("provider_unconfigured")?;
        let translated;
        let (body, count) = if protocol == Protocol::OpenAi {
            let count = payload["input"].as_array().map_or(1, Vec::len);
            (payload, count)
        } else {
            let inputs = payload["input"].as_array().ok_or("invalid_embeddings")?;
            translated = wire.embed_body(provider, inputs, query);
            (&translated, inputs.len())
        };
        let call = Call {
            path: wire.embed_path(provider, count),
            body: Some(body),
            input_limit: EMBED_INPUT,
            output_limit: EMBED_OUTPUT,
            timeout: if query {
                provider.query_timeout()
            } else {
                provider.timeout()
            },
            retries: if query { 0 } else { provider.retries() },
            deadline: None,
            verify: Some(verify),
        };
        let value = wire.embed_reply(self.call(provider, &call)?);
        if !value.is_object() {
            return Err("invalid_model_response".into());
        }
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    fn local_provider(base_url: String, timeout: f64, query_timeout: f64) -> Provider {
        serde_json::from_value(json!({"base_url":base_url,"model":"fixture",
            "timeout":timeout,"query_timeout":query_timeout}))
        .unwrap()
    }

    #[test]
    fn shared_agent_reuses_keep_alive_connection_and_applies_per_request_timeout() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let seen_accepts = Arc::clone(&accepts);

        let server = thread::spawn(move || {
            // Serve multiple keep-alive requests on a single TCP connection, then handle one slow query.
            let (mut stream, _) = listener.accept().unwrap();
            seen_accepts.fetch_add(1, Ordering::SeqCst);
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            for i in 0..4usize {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                let mut len = 0usize;
                loop {
                    let mut hdr = String::new();
                    if reader.read_line(&mut hdr).unwrap() == 0 || hdr == "\r\n" {
                        break;
                    }
                    if let Some(v) = hdr.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0u8; len];
                reader.read_exact(&mut body).unwrap();
                if i == 3 {
                    // Exceed query_timeout (0.25s) while still well under normal timeout (2.0s).
                    thread::sleep(Duration::from_millis(450));
                }
                let reply = json!({"call": i}).to_string();
                let wire = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = stream.write_all(wire.as_bytes());
            }
        });

        let router = Router::default();
        let provider = local_provider(format!("http://{addr}/v1"), 2.0, 0.25);

        for i in 0..3usize {
            let reply = router
                .request_embeddings(&provider, &json!({"n": i}), false, &|| true)
                .unwrap();
            assert_eq!(reply, json!({"call": i}));
        }
        assert_eq!(accepts.load(Ordering::SeqCst), 1);

        // Per-request query_timeout override must fire on the 4th request.
        assert_eq!(
            router
                .request_embeddings(&provider, &json!({"n": 3}), true, &|| true)
                .unwrap_err()
                .0,
            "provider_timeout"
        );

        // Revoked router must abort before making any network call.
        router.revoke();
        assert_eq!(
            router
                .request_embeddings(&provider, &json!({"n": 4}), false, &|| true)
                .unwrap_err()
                .0,
            "provider_unconfigured"
        );

        server.join().unwrap();
    }

    #[test]
    fn retry_after_accepts_seconds_and_http_dates() {
        assert_eq!(retry_after(Some(" 3 ")), Some(Duration::from_secs(3)));
        assert_eq!(retry_after(Some("soon")), None);
        assert_eq!(retry_after(None), None);
        let past = retry_after(Some("Sun, 06 Nov 1994 08:49:37 GMT")).unwrap();
        assert!(past.is_zero());
        assert_eq!(backoff(1), Duration::from_millis(500));
        assert_eq!(backoff(9), Duration::from_millis(8000));
        assert!(status_failure(429, None).retry.is_some());
        assert!(status_failure(503, None).retry.is_some());
        assert!(status_failure(401, None).retry.is_none());
        assert!(status_failure(400, None).rejected());
    }

    #[test]
    fn deadlines_and_verify_guard_stop_retries_before_they_start() {
        let soon = (Utc::now() + chrono::Duration::milliseconds(300)).to_rfc3339();
        let later = (Utc::now() + chrono::Duration::seconds(60)).to_rfc3339();
        assert!(!may_start(Some(&soon), None));
        assert!(may_start(Some(&later), None));
        assert!(!may_start(Some(&later), Some(&|| false)));
        assert!(may_start(None, Some(&|| true)));
        assert!(!may_start(Some("not a time"), None));
        assert!(remaining("2001-01-01T00:00:00Z").is_none());
        let started = Instant::now();
        // A 503 is retryable, but the short deadline forbids retrying.
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&hits);
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            seen.fetch_add(1, Ordering::SeqCst);
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let mut len = 0usize;
            loop {
                let mut hdr = String::new();
                if reader.read_line(&mut hdr).unwrap_or(0) == 0 || hdr == "\r\n" {
                    break;
                }
                if let Some(v) = hdr.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
            let mut buf = vec![0u8; len];
            let _ = reader.read_exact(&mut buf);
            let _ = stream.write_all(
                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
            );
        });
        let mut provider = local_provider(format!("http://{addr}/v1"), 2.0, 1.0);
        provider.retries = Some(3);
        let body = json!({});
        let call = Call::chat(&provider, &body, Some(&soon), None);
        let failure = Router::default().call(&provider, &call).unwrap_err();
        assert_eq!(failure.code, "provider_failed");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert!(started.elapsed() < Duration::from_millis(450));
        server.join().unwrap();
    }
}
