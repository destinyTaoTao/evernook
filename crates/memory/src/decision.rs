//! Confirmation credentials and local owner review are separate trust paths.
use crate::{
    arguments as args,
    proposal::link_citations,
    record::{Record, by_id, exists, head, ids, index, rows},
    visibility::Scope,
};
use evernook_storage::{Result, authorize, fingerprint, id, now};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

pub(crate) fn pending(db: &Connection) -> Result<Value> {
    Ok(json!(ids(
        db,
        "SELECT id FROM memories WHERE state='pending' ORDER BY seq",
        []
    )?))
}

pub(crate) fn inspect_pending(db: &Connection, key: &str) -> Result<Value> {
    let time = now();
    let scope = Scope::new(db, &time, 1, None);
    let row = by_id(db, key)?
        .filter(|r| r.state == "pending")
        .ok_or("proposal_unavailable")?;
    if !scope.visible(&row, true)? {
        return Err("proposal_unavailable".into());
    }
    let mut item = row.item(db)?;
    item["originals"] = json!(rows(
        db,
        "SELECT DISTINCT e.id,e.role,e.occurred AS occurred_at,e.body AS text
        FROM evidence e JOIN refs r ON r.evidence=e.id WHERE r.memory=? ORDER BY e.id",
        [key]
    )?);
    Ok(item)
}

pub(crate) fn list(db: &Connection, token: &str) -> Result<Value> {
    let principal = authorize(db, token, "confirm")?;
    let tier = i64::from(principal.scopes.contains("private_confirm"));
    let at = now();
    let scope = Scope::new(db, &at, tier, None);
    let mut out = Vec::new();
    let mut stmt = db.prepare(
        "SELECT m.*,t.topic FROM memories m JOIN memory_topics t ON t.memory=m.id
        WHERE m.state='pending' AND m.privacy<=? ORDER BY m.seq",
    )?;
    for row in stmt.query_map([tier], Record::from_row)? {
        let m = row?;
        if scope.visible(&m, true)? {
            out.push(m.item(db)?);
            // Hidden sources and obsolete dependencies do not fill a review page.
            if out.len() == 30 {
                break;
            }
        }
    }
    Ok(Value::Array(out))
}

fn decide(db: &Connection, m: &Record, approval: &str, accept: bool, tier: i64) -> Result<()> {
    let at = now();
    let state = if accept { "active" } else { "rejected" };
    if m.privacy > tier {
        return Err("proposal_unavailable".into());
    }
    if m.state == state && m.approval.as_deref() == Some(approval) {
        return Ok(());
    }
    let scope = Scope::new(db, &at, tier, None);
    if m.state != "pending" || !scope.visible(m, true)? {
        return Err("proposal_unavailable".into());
    }
    if !exists(db,"SELECT 1 FROM evidence e JOIN approval_intents a ON a.evidence=e.id
        WHERE e.id=?1 AND e.role='user' AND e.hidden=0 AND e.privacy<=?2 AND a.proposal=?3
        AND a.accepted=?4 AND e.recorded>=?5 AND NOT EXISTS(SELECT 1 FROM memories WHERE approval=?1)",
        params![approval,m.privacy,m.id,accept,m.known])? {return Err("invalid_confirmation".into());}
    if accept {
        if head(db, &m.kind, &m.slot)?.map(|r| r.id) != m.base {
            return Err("proposal_revision_conflict".into());
        }
        // Withdrawing a source can invalidate the reviewed target without
        // changing its version. Apply this check to every confirmation path.
        if let Some(target) = &m.target
            && scope.readable(target)?.is_none()
        {
            return Err("proposal_revision_conflict".into());
        }
    }
    db.execute(
        "UPDATE memories SET state=?,approval=?,decided=? WHERE id=?",
        (state, approval, at, &m.id),
    )?;
    if accept {
        index(db, &m.id, &m.body)?;
        if m.kind == "fact" {
            link_citations(db, None, Some(&m.id))?;
        }
        crate::entities::index_memory(db, &m.id)?;
    }
    Ok(())
}

pub(crate) fn remote(db: &Connection, token: &str, data: &Value) -> Result<Value> {
    args::fields(data, &["memory_id", "approval_id"], &["accept"])?;
    let accept = args::boolean(data, "accept", true).map_err(|_| "invalid_decision")?;
    let principal = authorize(db, token, "confirm")?;
    let key = args::key(data, "memory_id")?;
    let approval = args::key(data, "approval_id")?;
    let m = by_id(db, key)?.ok_or("proposal_unavailable")?;
    decide(
        db,
        &m,
        approval,
        accept,
        i64::from(principal.scopes.contains("private_confirm")),
    )?;
    Ok(Value::Null)
}

pub(crate) fn local(db: &Connection, data: &Value, tier: i64) -> Result<Value> {
    args::fields(data, &["id", "accept"], &[]).map_err(|_| "invalid_request")?;
    let key = args::key(data, "id")?;
    let accept = args::boolean(data, "accept", false).map_err(|_| "invalid_decision")?;
    let at = now();
    let scope = Scope::new(db, &at, tier, None);
    let m = by_id(db, key)?
        .filter(|m| m.privacy <= tier)
        .ok_or("proposal_unavailable")?;
    if tier == 0 && scope.readable(key)?.is_none() {
        return Err("proposal_unavailable".into());
    }
    let proof = id();
    let text = format!(
        "Local user {} {key}",
        if accept { "approved" } else { "rejected" }
    );
    // Keep the consent receipt off the original text index and job queue.
    let digest = fingerprint(db, &json!([text, at]))?;
    db.execute("INSERT INTO evidence(id,entry,session,branch,source,role,occurred,recorded,privacy,body,fingerprint,hidden)
        VALUES(?1,'@owner','review','main',?1,'user',?2,?2,?3,?4,?5,0)",params![proof,at,m.privacy,text,digest])?;
    db.execute(
        "INSERT INTO approval_intents VALUES (?,?,?)",
        (&proof, key, accept),
    )?;
    decide(db, &m, &proof, accept, tier)?;
    Ok(json!({"id":key,"accepted":accept}))
}
