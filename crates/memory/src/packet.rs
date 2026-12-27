//! Budget and outbound filtering apply to the complete serialized JSON response.
use crate::{
    arguments as args, is_fact_key,
    record::Record,
    redact_for_egress, source_span,
    visibility::{Scope, fact},
};
use chrono::{DateTime, Duration, SecondsFormat};
use evernook_storage::{Result, authorize, now, timestamp};
use rusqlite::Connection;
use serde_json::{Value, json};

pub(crate) fn size(value: &Value) -> usize {
    // JSON values contain finite numbers and string keys only.
    serde_json::to_vec(value)
        .expect("serialize JSON value")
        .len()
}

#[derive(Clone, Copy)]
pub(crate) struct Access {
    pub tier: i64,
    pub budget: usize,
    pub egress: bool,
}

impl Access {
    pub fn read(db: &Connection, token: &str, data: &Value, default: usize) -> Result<Self> {
        let principal = authorize(db, token, "recall")?;
        let egress = args::boolean(data, "egress", true)?;
        let budget = data
            .get("budget")
            .map_or(Some(default as u64), Value::as_u64)
            .filter(|n| (512..=65536).contains(n))
            .ok_or("invalid_arguments")? as usize;
        Ok(Self {
            tier: i64::from(!egress && principal.scopes.contains("private")),
            budget,
            egress,
        })
    }
}

fn safe_slot(layer: &str, slot: &str) -> bool {
    match layer {
        "soul" => matches!(
            slot,
            "owner"
                | "tone"
                | "voice"
                | "identity"
                | "boundary"
                | "boundaries"
                | "address"
                | "greeting"
                | "order"
        ),
        "user" => matches!(
            slot,
            "owner" | "answer_detail" | "answer_format" | "technology_tool" | "general_interest"
        ),
        _ => false,
    }
}

pub(crate) fn egress_item(layer: &str, item: &mut Value) -> Result<()> {
    item["text"] = json!(redact_for_egress(args::string(item, "text")?)?);
    let keep = item["slot"]
        .as_str()
        .is_some_and(|slot| safe_slot(layer, slot));
    let map = item.as_object_mut().ok_or("invalid_arguments")?;
    for key in ["entry", "session", "branch"] {
        map.remove(key);
    }
    if !keep {
        map.remove("slot");
    }
    if item["kind"] == "fact" {
        item["fact_key"] = json!(format!("fact:{}", args::string(item, "id")?));
    }
    Ok(())
}

pub(crate) fn add(
    bundle: &mut Value,
    layer: &str,
    mut item: Value,
    total: usize,
    limit: usize,
    egress: bool,
    reserve: usize,
) -> bool {
    if egress && egress_item(layer, &mut item).is_err() {
        bundle["truncated"] = json!(true);
        return false;
    }
    bundle[layer]
        .as_array_mut()
        .expect("array layer")
        .push(item);
    if size(&bundle[layer]) > limit || size(bundle) > total.saturating_sub(reserve) {
        bundle[layer].as_array_mut().expect("array layer").pop();
        bundle["truncated"] = json!(true);
        return false;
    }
    true
}

pub(crate) fn add_quotes(
    db: &Connection,
    result: &mut Value,
    id: &str,
    access: Access,
    reserve: usize,
) -> Result<bool> {
    let mut stmt = db.prepare_cached(
        "SELECT e.id,e.role,e.occurred,e.body,r.start,r.end FROM refs r
        JOIN evidence e ON e.id=r.evidence WHERE r.memory=? AND e.hidden=0 AND e.privacy<=?
        ORDER BY e.occurred,e.id,r.start,r.end",
    )?;
    let mut refs = stmt.query((id, access.tier))?;
    let mut fit = true;
    while let Some(r) = refs.next()? {
        let start = r.get::<_, u32>(4)? as usize;
        let end = r.get::<_, u32>(5)? as usize;
        let body = r.get::<_, String>(3)?;
        let Ok(quote) = source_span(&body, start, end, access.egress) else {
            result["truncated"] = json!(true);
            fit = false;
            continue;
        };
        let item = json!({"id":r.get::<_,String>(0)?,"role":r.get::<_,String>(1)?,
            "occurred_at":r.get::<_,String>(2)?,"start":start,"end":end,"text":quote});
        fit &= add(
            result,
            "quotes",
            item,
            access.budget,
            access.budget,
            access.egress,
            reserve,
        );
    }
    Ok(fit)
}

fn with_quotes(db: &Connection, result: &mut Value, row: &Record, access: Access) -> Result<()> {
    // "true" is one byte shorter than "false". Allow the exact last byte
    // for partial packets and only mark the final result whole if it fits.
    result["truncated"] = json!(true);
    let mut item = row.item(db)?;
    if access.egress && egress_item("items", &mut item).is_err() {
        return Ok(());
    }
    result["fact"] = item;
    if size(result) > access.budget {
        result["fact"] = Value::Null;
        return Ok(());
    }
    if add_quotes(db, result, &row.id, access, 0)? {
        result["truncated"] = json!(false);
        if size(result) > access.budget {
            result["truncated"] = json!(true);
            if result["quotes"].as_array_mut().unwrap().pop().is_none() {
                result["fact"] = Value::Null;
            }
        }
    }
    Ok(())
}

pub(crate) fn before(instant: &str) -> Option<String> {
    let instant = DateTime::parse_from_rfc3339(instant)
        .ok()?
        .checked_sub_signed(Duration::microseconds(1))?;
    timestamp(&instant.to_rfc3339_opts(SecondsFormat::Micros, false)).ok()
}

fn times(data: &Value) -> Result<(String, String)> {
    let instant = |key| {
        args::optional(data, key)?
            .map(timestamp)
            .transpose()
            .map(|s| s.unwrap_or_else(now))
    };
    Ok((instant("valid_at")?, instant("known_at")?))
}

pub(crate) fn local_fact(db: &Connection, token: &str, data: &Value) -> Result<Value> {
    args::fields(data, &["slot"], &["valid_at", "known_at"])?;
    let principal = authorize(db, token, "recall")?;
    let slot = args::key(data, "slot")?;
    let (valid, known) = times(data)?;
    let tier = i64::from(principal.scopes.contains("private"));
    match fact(db, slot, &valid, &known, tier, false)? {
        Some(row) => row.item(db),
        None => Ok(Value::Null),
    }
}

pub(crate) fn read_fact(db: &Connection, token: &str, data: &Value) -> Result<Value> {
    args::fields(
        data,
        &["slot"],
        &[
            "valid_at",
            "known_at",
            "previous",
            "include_quotes",
            "budget",
            "egress",
        ],
    )?;
    let access = Access::read(db, token, data, 8192)?;
    let mut slot = args::key(data, "slot")?.to_owned();
    let previous = args::boolean(data, "previous", false)?;
    let quotes = args::boolean(data, "include_quotes", false)?;
    let mut result = json!({"fact":null,"truncated":false});
    if quotes {
        result["quotes"] = json!([]);
    }
    let (valid, known) = times(data)?;
    let scope = Scope::new(db, &valid, access.tier, None);
    if is_fact_key(&slot) {
        let Some(anchor) = scope
            .readable(&slot[5..])?
            .filter(|m| m.kind == "fact" && m.state == "active")
        else {
            return Ok(result);
        };
        slot = anchor.slot;
    }
    let Some(mut row) = fact(db, &slot, &valid, &known, access.tier, false)? else {
        return Ok(result);
    };
    if previous {
        // A correction changes what was true then. Following target directly
        // would expose a retracted statement from the same effective instant.
        let Some(instant) = before(&row.valid) else {
            return Ok(result);
        };
        let Some(prior) = fact(db, &slot, &instant, &known, access.tier, false)? else {
            return Ok(result);
        };
        if matches!(prior.action.as_str(), "dispute" | "retract") {
            return Ok(result);
        }
        row = prior;
    }
    if quotes {
        with_quotes(db, &mut result, &row, access)?;
    } else {
        let mut frame = json!({"items":[],"truncated":false});
        add(
            &mut frame,
            "items",
            row.item(db)?,
            access.budget,
            access.budget,
            access.egress,
            1,
        );
        result["fact"] = frame["items"][0].clone();
        result["truncated"] = frame["truncated"].take();
    }
    Ok(result)
}
