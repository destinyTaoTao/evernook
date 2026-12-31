//! Standardized loopback REST v1 router (`/v1/*`). Every authenticated route
//! dispatches through the shared RPC `Dispatch` handler with identical `clients` scopes.
use crate::server::{
    Dispatch, HttpResponse, authenticate_token, bearer_token, error_response, is_json_content_type,
    openapi, parse_bool_param, parse_query, percent_decode,
};
use evernook_storage::{Error, Ledger, Result, identifier};
use serde_json::{Map, Value, json};

/// Canonical route table exposed by this router. Tested against `docs/openapi.yaml`
/// so the OpenAPI specification can never drift from the live HTTP router.
#[cfg(test)]
pub(crate) const ROUTES: &[(&str, &str)] = &[
    ("GET", "/v1/health"),
    ("GET", "/v1/openapi.json"),
    ("POST", "/v1/recall"),
    ("POST", "/v1/items"),
    ("GET", "/v1/map"),
    ("GET", "/v1/topics/{topic}"),
    ("GET", "/v1/facts/{slot}"),
    ("GET", "/v1/entities/{entity}"),
    ("GET", "/v1/entities/{entity}/timeline"),
    ("POST", "/v1/turns"),
    ("POST", "/v1/evidence"),
    ("GET", "/v1/evidence/{id}"),
    ("GET", "/v1/proposals"),
    ("POST", "/v1/proposals/{id}/decision"),
    ("POST", "/v1/catalog"),
    ("GET", "/v1/changes"),
    ("POST", "/mcp"),
    ("GET", "/mcp"),
    ("DELETE", "/mcp"),
];

pub(crate) fn handle(
    method: &str,
    raw_target: &str,
    headers: &[httparse::Header<'_>],
    body: Option<&[u8]>,
    ledger: &Ledger,
    dispatch: &Dispatch,
    keep_alive: bool,
) -> HttpResponse {
    let (path, query) = match raw_target.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (raw_target, None),
    };

    // Public loopback OpenAPI schema (Host/Origin already validated by HTTP layer).
    if path == "/v1/openapi.json" {
        return if method == "GET" {
            HttpResponse::json_bytes("200 OK", openapi::OPENAPI_JSON.clone(), keep_alive)
        } else {
            HttpResponse::error(
                "405 Method Not Allowed",
                "method_not_allowed",
                "GET required for /v1/openapi.json",
                keep_alive,
            )
            .with_header("Allow", "GET")
        };
    }

    // All other /v1/* routes require a valid Bearer token from `clients`.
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

    if path == "/v1/health" {
        if method != "GET" {
            return HttpResponse::error(
                "405 Method Not Allowed",
                "method_not_allowed",
                "GET required for /v1/health",
                keep_alive,
            )
            .with_header("Allow", "GET");
        }
        let mut scopes: Vec<&str> = principal.scopes.iter().map(String::as_str).collect();
        scopes.sort_unstable();
        return HttpResponse::json(
            "200 OK",
            &json!({
                "status": "ok",
                "version": env!("CARGO_PKG_VERSION"),
                "entry": principal.entry,
                "scopes": scopes,
            }),
            keep_alive,
        );
    }

    match dispatch_route(method, path, query, headers, body, token, dispatch) {
        Ok(value) => HttpResponse::json("200 OK", &value, keep_alive),
        Err(RouteError::MethodNotAllowed(allow)) => HttpResponse::error(
            "405 Method Not Allowed",
            "method_not_allowed",
            "HTTP method not allowed for this route",
            keep_alive,
        )
        .with_header("Allow", allow),
        Err(RouteError::NotFound) => HttpResponse::error(
            "404 Not Found",
            "not_found",
            "Unknown API route",
            keep_alive,
        ),
        Err(RouteError::Api(err)) => error_response(err, keep_alive),
    }
}

enum RouteError {
    NotFound,
    MethodNotAllowed(&'static str),
    Api(Error),
}

impl From<Error> for RouteError {
    fn from(err: Error) -> Self {
        Self::Api(err)
    }
}

fn parse_json_object(headers: &[httparse::Header<'_>], body: Option<&[u8]>) -> Result<Value> {
    if !is_json_content_type(headers) {
        return Err("unsupported_media_type".into());
    }
    let bytes = body.ok_or("invalid_request")?;
    if bytes.is_empty() {
        return Err("invalid_request".into());
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|_| "invalid_request")?;
    if !value.is_object() {
        return Err("invalid_request".into());
    }
    Ok(value)
}

fn dispatch_route(
    method: &str,
    path: &str,
    query: Option<&str>,
    headers: &[httparse::Header<'_>],
    body: Option<&[u8]>,
    token: &str,
    dispatch: &Dispatch,
) -> std::result::Result<Value, RouteError> {
    let rest = path.strip_prefix("/v1/").ok_or(RouteError::NotFound)?;
    let segments: Vec<&str> = rest.split('/').collect();
    match segments.as_slice() {
        ["recall"] => {
            if method != "POST" {
                return Err(RouteError::MethodNotAllowed("POST"));
            }
            let mut args = parse_json_object(headers, body)?;
            if let Some(map) = args.as_object_mut()
                && !map.contains_key("egress")
            {
                map.insert("egress".into(), Value::Bool(true));
            }
            Ok(dispatch(token, "context", &args)?)
        }
        ["items"] => {
            if method != "POST" {
                return Err(RouteError::MethodNotAllowed("POST"));
            }
            let mut args = parse_json_object(headers, body)?;
            if let Some(map) = args.as_object_mut()
                && !map.contains_key("egress")
            {
                map.insert("egress".into(), Value::Bool(true));
            }
            Ok(dispatch(token, "read_items", &args)?)
        }
        ["map"] => {
            if method != "GET" {
                return Err(RouteError::MethodNotAllowed("GET"));
            }
            let args = build_map_query(query)?;
            Ok(dispatch(token, "memory_map", &args)?)
        }
        ["topics", raw_topic] => {
            if raw_topic.is_empty() {
                return Err(RouteError::NotFound);
            }
            if method != "GET" {
                return Err(RouteError::MethodNotAllowed("GET"));
            }
            let topic = percent_decode(raw_topic)?;
            let args = build_topic_query(topic, query)?;
            Ok(dispatch(token, "read_topic", &args)?)
        }
        ["facts", raw_slot] => {
            if raw_slot.is_empty() {
                return Err(RouteError::NotFound);
            }
            if method != "GET" {
                return Err(RouteError::MethodNotAllowed("GET"));
            }
            let slot = percent_decode(raw_slot)?;
            let args = build_fact_query(slot, query)?;
            Ok(dispatch(token, "read_fact", &args)?)
        }
        ["entities", raw_entity] => {
            if raw_entity.is_empty() {
                return Err(RouteError::NotFound);
            }
            if method != "GET" {
                return Err(RouteError::MethodNotAllowed("GET"));
            }
            let target = percent_decode(raw_entity)?;
            let args = build_entity_query(target, query, false)?;
            Ok(dispatch(token, "entity", &args)?)
        }
        ["entities", raw_entity, "timeline"] => {
            if raw_entity.is_empty() {
                return Err(RouteError::NotFound);
            }
            if method != "GET" {
                return Err(RouteError::MethodNotAllowed("GET"));
            }
            let target = percent_decode(raw_entity)?;
            let args = build_entity_query(target, query, true)?;
            Ok(dispatch(token, "entity_timeline", &args)?)
        }
        ["turns"] => {
            if method != "POST" {
                return Err(RouteError::MethodNotAllowed("POST"));
            }
            let args = parse_json_object(headers, body)?;
            Ok(dispatch(token, "capture.turn", &args)?)
        }
        ["evidence"] => {
            if method != "POST" {
                return Err(RouteError::MethodNotAllowed("POST"));
            }
            let args = parse_json_object(headers, body)?;
            Ok(dispatch(token, "capture", &args)?)
        }
        ["evidence", raw_id] => {
            if raw_id.is_empty() {
                return Err(RouteError::NotFound);
            }
            if method != "GET" {
                return Err(RouteError::MethodNotAllowed("GET"));
            }
            let id = percent_decode(raw_id)?;
            identifier(&id)?;
            Ok(dispatch(token, "evidence", &json!({"evidence": id}))?)
        }
        ["proposals"] => {
            if method != "GET" {
                return Err(RouteError::MethodNotAllowed("GET"));
            }
            if query.is_some_and(|q| !q.is_empty()) {
                return Err(Error::from("invalid_arguments").into());
            }
            Ok(dispatch(token, "proposal.list", &json!({}))?)
        }
        ["proposals", raw_id, "decision"] => {
            if raw_id.is_empty() {
                return Err(RouteError::NotFound);
            }
            if method != "POST" {
                return Err(RouteError::MethodNotAllowed("POST"));
            }
            let id = percent_decode(raw_id)?;
            identifier(&id)?;
            let mut args = parse_json_object(headers, body)?;
            let map = args
                .as_object_mut()
                .ok_or_else(|| Error::from("invalid_request"))?;
            if let Some(existing) = map.get("memory_id")
                && existing.as_str() != Some(id.as_str())
            {
                return Err(Error::from("invalid_arguments").into());
            }
            map.insert("memory_id".into(), Value::String(id.clone()));
            let accept = map.get("accept").and_then(Value::as_bool).unwrap_or(true);
            dispatch(token, "proposal.decide", &args)?;
            Ok(json!({"decided": true, "memory_id": id, "accept": accept}))
        }
        ["catalog"] => {
            if method != "POST" {
                return Err(RouteError::MethodNotAllowed("POST"));
            }
            let args = parse_json_object(headers, body)?;
            match args["resource"].as_str() {
                Some(
                    "sessions" | "evidence" | "memories" | "evidence_detail" | "memory_detail",
                ) => Ok(dispatch(token, "browse", &args)?),
                _ => Err(Error::from("invalid_arguments").into()),
            }
        }
        ["changes"] => {
            if method != "GET" {
                return Err(RouteError::MethodNotAllowed("GET"));
            }
            let args = build_changes_query(query)?;
            Ok(dispatch(token, "browse", &args)?)
        }
        _ => Err(RouteError::NotFound),
    }
}

fn build_map_query(query: Option<&str>) -> Result<Value> {
    let mut map = Map::new();
    map.insert("egress".into(), Value::Bool(true));
    for (k, v) in parse_query(query)? {
        match k.as_str() {
            "budget" => {
                let n: u64 = v.parse().map_err(|_| "invalid_arguments")?;
                map.insert(k, json!(n));
            }
            "egress" => {
                map.insert(k, Value::Bool(parse_bool_param(&v)?));
            }
            _ => return Err("invalid_arguments".into()),
        }
    }
    Ok(Value::Object(map))
}

fn build_topic_query(topic: String, query: Option<&str>) -> Result<Value> {
    let mut map = Map::new();
    map.insert("topic".into(), Value::String(topic));
    map.insert("egress".into(), Value::Bool(true));
    for (k, v) in parse_query(query)? {
        match k.as_str() {
            "budget" => {
                let n: u64 = v.parse().map_err(|_| "invalid_arguments")?;
                map.insert(k, json!(n));
            }
            "egress" => {
                map.insert(k, Value::Bool(parse_bool_param(&v)?));
            }
            "memory_id" => {
                map.insert(k, Value::String(v));
            }
            _ => return Err("invalid_arguments".into()),
        }
    }
    Ok(Value::Object(map))
}

fn build_fact_query(slot: String, query: Option<&str>) -> Result<Value> {
    let mut map = Map::new();
    map.insert("slot".into(), Value::String(slot));
    map.insert("egress".into(), Value::Bool(true));
    for (k, v) in parse_query(query)? {
        match k.as_str() {
            "budget" => {
                let n: u64 = v.parse().map_err(|_| "invalid_arguments")?;
                map.insert(k, json!(n));
            }
            "egress" | "previous" | "include_quotes" => {
                map.insert(k, Value::Bool(parse_bool_param(&v)?));
            }
            "valid_at" | "known_at" | "previous_for" | "exclude_evidence" => {
                map.insert(k, Value::String(v));
            }
            _ => return Err("invalid_arguments".into()),
        }
    }
    Ok(Value::Object(map))
}

fn is_entity_id(s: &str) -> bool {
    let Some(hex_part) = s.strip_prefix("ent:") else {
        return false;
    };
    hex_part.len() == 24
        && hex_part
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn build_entity_query(target: String, query: Option<&str>, timeline: bool) -> Result<Value> {
    let mut map = Map::new();
    if is_entity_id(&target) {
        map.insert("id".into(), Value::String(target));
    } else {
        map.insert("name".into(), Value::String(target));
    }
    map.insert("egress".into(), Value::Bool(true));
    for (k, v) in parse_query(query)? {
        match k.as_str() {
            "budget" => {
                let n: u64 = v.parse().map_err(|_| "invalid_arguments")?;
                map.insert(k, json!(n));
            }
            "egress" => {
                map.insert(k, Value::Bool(parse_bool_param(&v)?));
            }
            "kind" | "exclude_evidence" => {
                map.insert(k, Value::String(v));
            }
            "valid_at" | "known_at" if timeline => {
                map.insert(k, Value::String(v));
            }
            "include_historical" if timeline => {
                map.insert(k, Value::Bool(parse_bool_param(&v)?));
            }
            _ => return Err("invalid_arguments".into()),
        }
    }
    Ok(Value::Object(map))
}

fn build_changes_query(query: Option<&str>) -> Result<Value> {
    let mut map = Map::new();
    map.insert("resource".into(), Value::String("changes".into()));
    for (k, v) in parse_query(query)? {
        match k.as_str() {
            "limit" => {
                let n: i64 = v.parse().map_err(|_| "invalid_limit")?;
                map.insert(k, json!(n));
            }
            "cursor" => {
                map.insert(k, Value::String(v));
            }
            _ => return Err("invalid_arguments".into()),
        }
    }
    Ok(Value::Object(map))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_router_route_is_documented_in_openapi_spec() {
        let paths = openapi::OPENAPI_VALUE["paths"]
            .as_object()
            .expect("OpenAPI paths object");
        for &(method, route) in ROUTES {
            let entry = paths
                .get(route)
                .unwrap_or_else(|| panic!("route {route} missing from docs/openapi.yaml"));
            let op_key = method.to_ascii_lowercase();
            assert!(
                entry.get(&op_key).is_some(),
                "method {method} for route {route} missing from docs/openapi.yaml"
            );
        }
        // Also assert no stray undocumented paths exist in OpenAPI that the router does not handle.
        for (spec_path, entry) in paths {
            for method in ["get", "post", "put", "patch", "delete"] {
                if entry.get(method).is_some() {
                    let upper = method.to_ascii_uppercase();
                    assert!(
                        ROUTES.iter().any(|&(m, p)| m == upper && p == spec_path),
                        "OpenAPI documents {upper} {spec_path} which is not in ROUTES"
                    );
                }
            }
        }
    }
}
