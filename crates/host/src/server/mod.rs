//! Standard loopback HTTP helpers: OpenAPI spec, Bearer auth, REST v1, and Streamable HTTP MCP.
pub(crate) mod mcp_http;
pub(crate) mod openapi;
pub(crate) mod rest;

use evernook_storage::{Error, Ledger, Principal, Result, bounded_text, token_hash};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::collections::HashSet;

pub(crate) type Dispatch = dyn Fn(&str, &str, &Value) -> Result<Value> + Send + Sync;

pub(crate) struct HttpResponse {
    pub status: &'static str,
    pub content_type: &'static str,
    pub body: Vec<u8>,
    pub extra_headers: Vec<(String, String)>,
    pub keep_alive: bool,
}

impl HttpResponse {
    pub fn json(status: &'static str, value: &Value, keep_alive: bool) -> Self {
        let body = serde_json::to_vec(value).unwrap_or_else(|_| {
            br#"{"error":{"code":"internal_error","message":"serialization failed"}}"#.to_vec()
        });
        Self {
            status,
            content_type: "application/json; charset=utf-8",
            body,
            extra_headers: Vec::new(),
            keep_alive,
        }
    }

    pub fn json_bytes(status: &'static str, body: Vec<u8>, keep_alive: bool) -> Self {
        Self {
            status,
            content_type: "application/json; charset=utf-8",
            body,
            extra_headers: Vec::new(),
            keep_alive,
        }
    }

    pub fn empty(status: &'static str, keep_alive: bool) -> Self {
        Self {
            status,
            content_type: "text/plain; charset=utf-8",
            body: Vec::new(),
            extra_headers: Vec::new(),
            keep_alive,
        }
    }

    pub fn error(status: &'static str, code: &str, message: &str, keep_alive: bool) -> Self {
        Self::json(
            status,
            &json!({"error":{"code":code,"message":message}}),
            keep_alive,
        )
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.extra_headers.push((name.into(), value.into()));
        self
    }
}

pub(crate) fn status_for_error(code: &str) -> (&'static str, &'static str) {
    match code {
        "unauthorized" | "token_required" | "peer_authentication_failed" => {
            ("401 Unauthorized", "Missing or invalid Bearer token")
        }
        "permission_denied" | "forbidden" => (
            "403 Forbidden",
            "Token lacks required scope or request is not permitted",
        ),
        "not_found" | "item_unavailable" | "proposal_unavailable" | "view_not_found" => {
            ("404 Not Found", "Requested item or resource was not found")
        }
        "method_not_allowed" => ("405 Method Not Allowed", "HTTP method not allowed"),
        "source_conflict"
        | "stream_conflict"
        | "fact_already_exists"
        | "fact_revision_conflict"
        | "proposal_revision_conflict"
        | "source_deleted" => (
            "409 Conflict",
            "Request conflicts with existing source or revision state",
        ),
        "payload_too_large" => ("413 Payload Too Large", "Request body exceeds size limit"),
        "unsupported_media_type" => (
            "415 Unsupported Media Type",
            "Expected application/json request body",
        ),
        "storage_unavailable" | "service_unavailable" | "ledger_changed" => (
            "503 Service Unavailable",
            "Local ledger is temporarily unavailable",
        ),
        "unknown_operation" => ("404 Not Found", "Operation is not enabled on this server"),
        _ => ("400 Bad Request", "Invalid request arguments or parameters"),
    }
}

pub(crate) fn error_response(err: Error, keep_alive: bool) -> HttpResponse {
    let (status, message) = status_for_error(&err.0);
    HttpResponse::error(status, &err.0, message, keep_alive)
}

pub(crate) fn bearer_token<'a>(headers: &'a [httparse::Header<'_>]) -> Option<&'a str> {
    let mut matching = headers
        .iter()
        .filter(|h| h.name.eq_ignore_ascii_case("Authorization"));
    let raw = std::str::from_utf8(matching.next()?.value).ok()?;
    if matching.next().is_some() {
        return None;
    }
    let token = raw.strip_prefix("Bearer ")?.trim();
    if token.is_empty() || bounded_text(token, 128, false).is_err() {
        return None;
    }
    Some(token)
}

pub(crate) fn authenticate_token(ledger: &Ledger, token: &str) -> Result<Option<Principal>> {
    if bounded_text(token, 128, false).is_err() {
        return Ok(None);
    }
    ledger.read(|db| {
        let Some((entry, scopes_json)): Option<(String, String)> = db
            .prepare_cached("SELECT entry,scopes FROM clients WHERE token_hash=?")?
            .query_row([token_hash(token)], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?
        else {
            return Ok(None);
        };
        let scopes: HashSet<String> = serde_json::from_str(&scopes_json)?;
        Ok(Some(Principal { entry, scopes }))
    })
}

pub(crate) fn is_json_content_type(headers: &[httparse::Header<'_>]) -> bool {
    let mut matching = headers
        .iter()
        .filter(|h| h.name.eq_ignore_ascii_case("Content-Type"));
    let Some(first) = matching.next() else {
        return false;
    };
    if matching.next().is_some() {
        return false;
    }
    let Ok(text) = std::str::from_utf8(first.value) else {
        return false;
    };
    text.split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .eq_ignore_ascii_case("application/json")
}

pub(crate) fn header_value<'a>(headers: &'a [httparse::Header<'_>], name: &str) -> Option<&'a str> {
    let mut matching = headers.iter().filter(|h| h.name.eq_ignore_ascii_case(name));
    let value = matching.next()?.value;
    if matching.next().is_some() {
        return None;
    }
    std::str::from_utf8(value).ok()
}

pub(crate) fn percent_decode(input: &str) -> Result<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("invalid_arguments".into());
            }
            let hi = (bytes[i + 1] as char)
                .to_digit(16)
                .ok_or("invalid_arguments")?;
            let lo = (bytes[i + 2] as char)
                .to_digit(16)
                .ok_or("invalid_arguments")?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "invalid_arguments".into())
}

pub(crate) fn parse_query(query: Option<&str>) -> Result<Vec<(String, String)>> {
    let Some(query) = query.filter(|q| !q.is_empty()) else {
        return Ok(Vec::new());
    };
    let mut pairs = Vec::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        // Decode '+' as space only in query strings per x-www-form-urlencoded.
        let key = percent_decode(&k.replace('+', " "))?;
        let val = percent_decode(&v.replace('+', " "))?;
        pairs.push((key, val));
    }
    Ok(pairs)
}

pub(crate) fn parse_bool_param(value: &str) -> Result<bool> {
    match value {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err("invalid_arguments".into()),
    }
}
