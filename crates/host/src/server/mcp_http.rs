//! MCP Streamable HTTP endpoint (`POST`/`GET`/`DELETE /mcp`) on the loopback listener.
//! Reuses the shared `mcp::Session` JSON-RPC handler, enforces Bearer auth + `Mcp-Session-Id`
//! ownership binding, and enables opt-in write tools strictly for `capture`-scoped tokens.
use crate::{
    mcp::{Backend, Session},
    server::{
        Dispatch, HttpResponse, authenticate_token, bearer_token, error_response, header_value,
        is_json_content_type,
    },
};
use evernook_storage::{
    Ledger, Principal, Result, id as random_id, identifier, suppress, token_hash,
};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

const MAX_SESSIONS: usize = 256;
const SESSION_TTL: Duration = Duration::from_secs(3600);

struct SessionEntry {
    token_digest: [u8; 32],
    last_used: Instant,
}

#[derive(Default)]
pub(crate) struct McpSessions {
    entries: Mutex<HashMap<String, SessionEntry>>,
}

impl McpSessions {
    fn create(&self, token_digest: [u8; 32]) -> String {
        let now = Instant::now();
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, s| now.duration_since(s.last_used) < SESSION_TTL);
        if guard.len() >= MAX_SESSIONS
            && let Some(oldest) = guard
                .iter()
                .min_by_key(|(_, s)| s.last_used)
                .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest);
        }
        let session_id = format!("mcp-{}", random_id());
        guard.insert(
            session_id.clone(),
            SessionEntry {
                token_digest,
                last_used: now,
            },
        );
        session_id
    }

    fn validate(&self, session_id: &str, token_digest: [u8; 32]) -> bool {
        let now = Instant::now();
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = guard.get_mut(session_id) else {
            return false;
        };
        if now.duration_since(entry.last_used) >= SESSION_TTL {
            guard.remove(session_id);
            return false;
        }
        if entry.token_digest != token_digest {
            return false;
        }
        entry.last_used = now;
        true
    }

    fn remove(&self, session_id: &str, token_digest: [u8; 32]) -> bool {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if guard
            .get(session_id)
            .is_some_and(|e| e.token_digest == token_digest)
        {
            guard.remove(session_id);
            return true;
        }
        false
    }
}

struct DirectBackend<'a> {
    ledger: &'a Ledger,
    dispatch: &'a Dispatch,
    token: &'a str,
    principal: &'a Principal,
}

impl Backend for DirectBackend<'_> {
    fn call(&self, op: &str, args: &Value) -> Result<Value> {
        (self.dispatch)(self.token, op, args)
    }

    fn can_read(&self) -> bool {
        self.principal.scopes.contains("recall")
    }

    fn can_write(&self) -> bool {
        self.principal.scopes.contains("capture")
    }

    fn read_view(&self, kind: &str) -> Result<Value> {
        // Re-verify `recall` authorization via the standard dispatch path so token
        // scopes and revocation are enforced identically to REST/RPC.
        if kind == "memory" {
            let map = (self.dispatch)(
                self.token,
                "memory_map",
                &json!({"budget": 16384, "egress": true}),
            )?;
            return Ok(json!({"kind": "memory", "map": map}));
        }
        let topic = match kind {
            "soul" => "助理设定",
            "user" => "沟通偏好",
            "active" => "待办事项",
            _ => return Err("not_found".into()),
        };
        let packet = (self.dispatch)(
            self.token,
            "read_topic",
            &json!({"topic": topic, "budget": 16384, "egress": true}),
        )?;
        Ok(json!({"kind": kind, "topic": topic, "packet": packet}))
    }

    fn propose_fact(
        &self,
        slot: &str,
        text: &str,
        evidence_id: &str,
        quote: &str,
        topic: Option<&str>,
    ) -> Result<Value> {
        if !self.principal.scopes.contains("capture") {
            return Err("permission_denied".into());
        }
        identifier(slot)?;
        identifier(evidence_id)?;
        let entry = self.principal.entry.as_str();
        let proposal_id = self.ledger.write(|db| {
            // Re-verify capture scope inside the write transaction and ensure the cited
            // evidence belongs to this caller's entry and is Normal/visible user text.
            let actor = evernook_storage::authorize(db, self.token, "capture")?;
            if actor.entry != entry {
                return Err("permission_denied".into());
            }
            let body: String = db
                .query_row(
                    "SELECT body FROM evidence
                     WHERE id=?1 AND entry=?2 AND role='user' AND hidden=0 AND privacy=0
                       AND NOT EXISTS (SELECT 1 FROM approval_intents WHERE evidence=evidence.id)",
                    [evidence_id, entry],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or("invalid_evidence")?;
            let byte_pos = body.find(quote).ok_or("invalid_evidence")?;
            let start = body[..byte_pos].chars().count();
            let end = start + quote.chars().count();
            let mut draft = json!({
                "kind": "fact",
                "slot": slot,
                "text": text,
                "action": "assert",
                "review_required": true,
                "materialize": false,
                "refs": [{
                    "id": evidence_id,
                    "start": start,
                    "end": end,
                    "quote": quote,
                }],
            });
            if let Some(t) = topic {
                draft["topic"] = Value::String(t.to_owned());
            }
            evernook_memory::propose(db, &draft)
        })?;
        Ok(json!({
            "proposal_id": proposal_id,
            "state": "pending",
            "slot": slot,
            "evidence_id": evidence_id,
        }))
    }

    fn forget_own(&self, evidence_id: &str) -> Result<Value> {
        if !self.principal.scopes.contains("capture") {
            return Err("permission_denied".into());
        }
        identifier(evidence_id)?;
        let entry = self.principal.entry.as_str();
        self.ledger.write(|db| {
            let actor = evernook_storage::authorize(db, self.token, "capture")?;
            if actor.entry != entry {
                return Err("permission_denied".into());
            }
            let owned: Option<i64> = db
                .query_row(
                    "SELECT 1 FROM evidence
                     WHERE id=?1 AND entry=?2 AND hidden=0 AND privacy=0
                       AND NOT EXISTS (SELECT 1 FROM approval_intents WHERE evidence=evidence.id)",
                    [evidence_id, entry],
                    |r| r.get(0),
                )
                .optional()?;
            if owned.is_none() {
                return Err("not_found".into());
            }
            suppress(db, evidence_id)?;
            Ok(())
        })?;
        evernook_memory::invalidate_read_cache(&self.ledger.identity);
        Ok(json!({"id": evidence_id, "suppressed": true}))
    }
}

pub(crate) fn handle(
    method: &str,
    headers: &[httparse::Header<'_>],
    body: Option<&[u8]>,
    ledger: &Ledger,
    dispatch: &Dispatch,
    sessions: &McpSessions,
    keep_alive: bool,
) -> HttpResponse {
    let Some(token) = bearer_token(headers) else {
        return HttpResponse::error(
            "401 Unauthorized",
            "unauthorized",
            "Missing or invalid Bearer token",
            keep_alive,
        )
        .with_header("WWW-Authenticate", "Bearer realm=\"evernook\"");
    };
    let principal = match authenticate_token(ledger, token) {
        Ok(Some(principal)) => principal,
        Ok(None) => {
            return HttpResponse::error(
                "401 Unauthorized",
                "unauthorized",
                "Unknown or revoked Bearer token",
                keep_alive,
            )
            .with_header("WWW-Authenticate", "Bearer realm=\"evernook\"");
        }
        Err(err) => return error_response(err, keep_alive),
    };
    if !principal.scopes.contains("recall") && !principal.scopes.contains("capture") {
        return HttpResponse::error(
            "403 Forbidden",
            "permission_denied",
            "MCP endpoint requires recall or capture scope",
            keep_alive,
        );
    }
    let digest = token_hash(token);
    let session_hdr = header_value(headers, "Mcp-Session-Id").map(str::trim);

    match method {
        "GET" => {
            if let Some(sid) = session_hdr
                && !sessions.validate(sid, digest)
            {
                return HttpResponse::error(
                    "404 Not Found",
                    "session_not_found",
                    "Unknown or expired MCP session",
                    keep_alive,
                );
            }
            let accepts_sse = header_value(headers, "Accept")
                .is_some_and(|v| v.to_ascii_lowercase().contains("text/event-stream"));
            if accepts_sse && let Some(sid) = session_hdr {
                // Non-blocking SSE capability response; server-initiated push events are not used.
                return HttpResponse {
                    status: "200 OK",
                    content_type: "text/event-stream; charset=utf-8",
                    body: b": evernook mcp stream\n\n".to_vec(),
                    extra_headers: vec![("Mcp-Session-Id".into(), sid.to_owned())],
                    keep_alive: false,
                };
            }
            HttpResponse::error(
                "405 Method Not Allowed",
                "method_not_allowed",
                "Use POST /mcp for Streamable HTTP JSON-RPC requests",
                keep_alive,
            )
            .with_header("Allow", "POST, DELETE")
        }
        "DELETE" => {
            let Some(sid) = session_hdr.filter(|s| !s.is_empty()) else {
                return HttpResponse::error(
                    "400 Bad Request",
                    "invalid_request",
                    "Mcp-Session-Id header is required",
                    keep_alive,
                );
            };
            if sessions.remove(sid, digest) {
                HttpResponse::empty("204 No Content", keep_alive)
            } else {
                HttpResponse::error(
                    "404 Not Found",
                    "session_not_found",
                    "Unknown or expired MCP session",
                    keep_alive,
                )
            }
        }
        "POST" => {
            if !is_json_content_type(headers) {
                return HttpResponse::error(
                    "415 Unsupported Media Type",
                    "unsupported_media_type",
                    "Expected application/json request body",
                    keep_alive,
                );
            }
            let Some(bytes) = body.filter(|b| !b.is_empty()) else {
                return HttpResponse::json(
                    "400 Bad Request",
                    &json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}),
                    keep_alive,
                );
            };
            let Ok(message) = serde_json::from_slice::<Value>(bytes) else {
                return HttpResponse::json(
                    "400 Bad Request",
                    &json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}),
                    keep_alive,
                );
            };

            let method_name = message["method"].as_str().unwrap_or_default();
            let is_init = matches!(method_name, "initialize" | "server/discover");

            let active_session = if is_init {
                match session_hdr.filter(|s| !s.is_empty()) {
                    Some(sid) if sessions.validate(sid, digest) => Some(sid.to_owned()),
                    Some(_) => {
                        return HttpResponse::error(
                            "404 Not Found",
                            "session_not_found",
                            "Unknown or expired MCP session",
                            keep_alive,
                        );
                    }
                    None => Some(sessions.create(digest)),
                }
            } else if let Some(sid) = session_hdr.filter(|s| !s.is_empty()) {
                if !sessions.validate(sid, digest) {
                    return HttpResponse::error(
                        "404 Not Found",
                        "session_not_found",
                        "Unknown or expired MCP session",
                        keep_alive,
                    );
                }
                Some(sid.to_owned())
            } else {
                None
            };

            let backend = DirectBackend {
                ledger,
                dispatch,
                token,
                principal: &principal,
            };
            let session = Session::new(&backend, true, true);
            let Some(reply) = session.response(&message) else {
                let mut resp = HttpResponse::empty("202 Accepted", keep_alive);
                if let Some(sid) = active_session {
                    resp = resp.with_header("Mcp-Session-Id", sid);
                }
                return resp;
            };
            let mut resp = HttpResponse::json("200 OK", &reply, keep_alive);
            if let Some(sid) = active_session {
                resp = resp.with_header("Mcp-Session-Id", sid);
            }
            resp
        }
        _ => HttpResponse::error(
            "405 Method Not Allowed",
            "method_not_allowed",
            "Supported methods: POST, GET, DELETE",
            keep_alive,
        )
        .with_header("Allow", "POST, GET, DELETE"),
    }
}
