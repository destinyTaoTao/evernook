//! The owner window can inspect and act on visible Normal records only.
use crate::{
    arguments as args, propose,
    record::{exists, json_row},
    text::part,
    visibility::Scope,
};
use evernook_storage::{
    Result, bounded_text, capture_local, credential_signal, fingerprint, identifier, now, suppress,
    turn_partner,
};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};

fn original(db: &Connection, key: &str) -> Result<Value> {
    db.query_row(
        "SELECT e.id,e.entry,e.role,e.occurred AS occurred_at,e.body AS text,e.privacy
        FROM evidence e WHERE e.hidden=0 AND e.privacy=0 AND e.id=? AND NOT EXISTS
        (SELECT 1 FROM approval_intents WHERE evidence=e.id)",
        [key],
        json_row,
    )
    .optional()?
    .ok_or_else(|| "item_unavailable".into())
}

fn assertion(body: &str, text: &str, quote: Option<&str>) -> Result<(usize, usize)> {
    let phrase = quote.unwrap_or(text);
    bounded_text(phrase, 4096, false).map_err(|_| "invalid_quote")?;
    // A Windows edit control may normalize CRLF to LF. Only normalize for
    // matching. Save positions in the unmodified original.
    let normalized = phrase.contains('\n') && !phrase.contains('\r') && body.contains("\r\n");
    let source = if normalized {
        body.replace("\r\n", "\n")
    } else {
        body.to_owned()
    };
    let found = source.find(phrase);
    if let Some(pos) = found {
        let next = pos + phrase.chars().next().unwrap().len_utf8();
        if !source[next..].contains(phrase) {
            let start = source[..pos].chars().count();
            let end = start + phrase.chars().count();
            if !normalized {
                return Ok((start, end));
            }
            let mut offsets = Vec::new();
            let mut last = '\0';
            for (i, c) in body.chars().enumerate() {
                if c != '\n' || last != '\r' {
                    offsets.push(i);
                }
                last = c;
            }
            offsets.push(body.chars().count());
            return Ok((offsets[start], offsets[end]));
        }
    }
    if quote.is_some() {
        return Err(if found.is_some() {
            "quote_ambiguous"
        } else {
            "quote_not_found"
        }
        .into());
    }
    if body.len() > 4096 {
        return Err("quote_required".into());
    }
    Ok((0, body.chars().count()))
}

fn proposal_id(db: &Connection, fields: &Value) -> Result<String> {
    let digest = fingerprint(db, fields)?;
    Ok(digest.iter().take(16).map(|b| format!("{b:02x}")).collect())
}

fn replay(scope: &Scope<'_>, key: &str) -> Result<Value> {
    let prior = scope.readable(key)?.ok_or("item_unavailable")?;
    Ok(json!({"id":key,"created":false,"state":scope.classify(&prior)?}))
}

pub(crate) fn revise(db: &Connection, args: &Value) -> Result<Value> {
    args::fields(args, &["id", "text", "action"], &["quote"]).map_err(|_| "invalid_request")?;
    let key = args::key(args, "id")?;
    let action = args::string(args, "action")?;
    if !matches!(action, "assert" | "change" | "correct")
        || (action != "assert" && !args["quote"].is_null())
    {
        return Err("invalid_request".into());
    }
    let text = args::string(args, "text")?;
    bounded_text(text, 4096, false)?;
    if credential_signal(text) {
        return Err("sensitive_draft".into());
    }
    let at = now();
    let scope = Scope::new(db, &at, 0, None);
    let mut proposal = proposal_id(db, &json!(["desktop.fact", key, action, text]))?;
    if args["quote"].is_null() && exists(db, "SELECT 1 FROM memories WHERE id=?", [&proposal])? {
        return replay(&scope, &proposal);
    }
    let mut draft = json!({"kind":"fact","text":text,"action":action});
    if action == "assert" {
        let source = original(db, key)?;
        if source["role"] != "user" {
            return Err("item_unavailable".into());
        }
        let body = args::string(&source, "text")?;
        let quote = args::optional(args, "quote").map_err(|_| "invalid_quote")?;
        let (start, end) = assertion(body, text, quote)?;
        let scoped = proposal_id(db, &json!(["desktop.fact", key, action, text, start, end]))?;
        let prior = db
            .query_row(
                "SELECT memory FROM refs WHERE memory IN (?,?) AND evidence=?
            AND start=? AND end=?",
                (&proposal, &scoped, key, start as i64, end as i64),
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        if let Some(id) = prior {
            return replay(&scope, &id);
        }
        if quote.is_some() {
            proposal = scoped;
        }
        let slot = if start == 0 && end == body.chars().count() {
            format!("desktop.{key}")
        } else {
            format!("desktop.{key}.{start}.{end}")
        };
        draft["slot"] = json!(slot);
        draft["refs"] = json!([{"id":key,"start":start,"end":end,"quote":part(body,start,end)}]);
    } else {
        let target = scope
            .readable(key)?
            .filter(|r| r.kind == "fact")
            .ok_or("item_unavailable")?;
        if scope.classify(&target)? != "current" {
            return Err("item_unavailable".into());
        }
        draft["slot"] = json!(target.slot);
        draft["target"] = json!(key);
        draft["topic"] = json!(target.topic);
        draft["expires_at"] = json!(target.expires);
        let (origin, _) = capture_local(
            db,
            "@review",
            &json!({"session":"facts","source":proposal,"role":"user","text":text}),
        )?;
        draft["refs"] = json!([{"id":origin,"start":0,"end":text.chars().count(),"quote":text}]);
    }
    draft["draft_id"] = json!(proposal);
    propose(db, &draft)?;
    Ok(json!({"id":proposal,"state":"pending","created":true}))
}

pub(crate) fn withdraw(db: &Connection, data: &Value) -> Result<Value> {
    args::fields(data, &["id", "partner"], &[]).map_err(|_| "invalid_request")?;
    let key = args::key(data, "id")?;
    original(db, key)?;
    let partner = args::optional(data, "partner")?;
    if let Some(other) = partner {
        identifier(other)?;
        if turn_partner(db, key, false)?.as_deref() != Some(other) {
            return Err("item_unavailable".into());
        }
        suppress(db, other)?;
    }
    suppress(db, key)?;
    Ok(json!({"id":key,"hidden":if partner.is_some(){2}else{1}}))
}

pub(crate) fn review(db: &Connection, data: &Value) -> Result<Value> {
    args::fields(data, &["state", "search"], &["limit", "cursor"])
        .map_err(|_| "invalid_request")?;
    let text = data["search"].as_str().ok_or("invalid_text")?;
    bounded_text(text, 480, true)?;
    let pattern = text.trim();
    if pattern.chars().count() > 120 {
        return Err("invalid_text".into());
    }
    let mut page =
        json!({"resource":"memories","state":data["state"],"cursor":data["cursor"],"limit":20});
    if let Some(limit) = data.get("limit") {
        page["limit"] = limit.clone();
    }
    if !pattern.is_empty() {
        page["search"] = json!(pattern);
    }
    let at = now();
    let scope = Scope::new(db, &at, 0, None);
    match data["state"].as_str() {
        Some("evidence") => return crate::catalog::evidence(&scope, &page, true),
        Some("current") => page["kind"] = json!("fact"),
        Some("pending") => (),
        _ => return Err("invalid_request".into()),
    }
    crate::catalog::query(&scope, &page)
}

pub(crate) fn inspect(db: &Connection, data: &Value) -> Result<Value> {
    args::fields(data, &["id"], &[]).map_err(|_| "invalid_request")?;
    let key = args::key(data, "id")?;
    let at = now();
    let scope = Scope::new(db, &at, 0, None);
    let mut item;
    if scope.readable(key)?.is_some() {
        item = crate::catalog::detail(&scope, key)?;
        if item["state"] != "pending" && !(item["state"] == "current" && item["kind"] == "fact") {
            return Err("item_unavailable".into());
        }
        if let Some(target) = item["target"].as_str() {
            item["target"] = scope
                .readable(target)?
                .map_or(Value::Null, |row| json!({"id":row.id,"text":row.body}));
        }
        item["partner"] = Value::Null;
        // A preview can hide a condition or a negation outside a quoted
        // span. Re-read the complete, currently authorized original.
        for source in item["sources"].as_array_mut().unwrap() {
            let mut full = original(db, args::key(source, "id")?)?;
            full["start"] = source["start"].clone();
            full["end"] = source["end"].clone();
            *source = full;
        }
    } else {
        item = original(db, key)?;
        let partner = turn_partner(db, key, false)?
            .map(|id| original(db, &id))
            .transpose()?;
        item["kind"] = json!("evidence");
        item["state"] = json!("evidence");
        item["action"] = json!("assert");
        item["clipped"] = json!(false);
        item["sources"] = json!([]);
        item["target"] = Value::Null;
        item["partner"] = json!(partner);
    }
    if crate::packet::size(&item) >= 1024 * 1024 {
        return Err("response_too_large".into());
    }
    Ok(item)
}
