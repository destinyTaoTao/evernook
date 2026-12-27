use crate::{arguments as args, propose};
use evernook_storage::{Result, bounded_text, capture_local, credential_signal, id, identifier};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};

pub(crate) fn save(db: &Connection, data: &Value) -> Result<Value> {
    args::fields(data, &["text"], &["id", "source", "topic", "privacy"])?;
    let text = args::string(data, "text")?;
    bounded_text(text, 4096, false)?;
    let topic = args::optional(data, "topic")?.unwrap_or("共同经历");
    args::topic(topic)?;
    let tier = match data.get("privacy") {
        None => 0,
        Some(value) if value == "normal" || value == 0 => 0,
        Some(value) if value == "private" || value == 1 => 1,
        _ => return Err("sensitive_note".into()),
    };
    if credential_signal(text) {
        return Err("sensitive_note".into());
    }
    if data.get("id").is_some() && data.get("source").is_some() {
        return Err("invalid_request".into());
    }
    let source = if data.get("id").is_some() {
        args::key(data, "id")?.to_owned()
    } else {
        args::optional(data, "source")?.map_or_else(id, ToOwned::to_owned)
    };
    identifier(&source)?;
    let (key, created) = capture_local(
        db,
        "@notes",
        &json!({"session":"notes","source":source,
        "role":"user","text":text,"privacy":tier}),
    )?;
    let slot = format!("note.{key}");
    let memory = if created {
        propose(
            db,
            &json!({"kind":"episode","slot":slot,"text":text,"topic":topic,"materialize":true,
            "refs":[{"id":key,"start":0,"end":text.chars().count(),"quote":text}]}),
        )?
    } else {
        db.query_row(
            "SELECT m.id FROM refs r JOIN memories m ON m.id=r.memory
            JOIN memory_topics t ON t.memory=m.id
            WHERE r.evidence=? AND m.kind='episode' AND m.slot=? AND t.topic=?",
            (&key, slot, topic),
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .ok_or("source_conflict")?
    };
    Ok(
        json!({"id":key,"memory":memory,"created":created,"source":source,
        "privacy":if tier==1{"private"}else{"normal"},"topic":topic}),
    )
}
