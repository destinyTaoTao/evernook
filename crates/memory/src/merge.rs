//! A daily synthesis retires its parents only after all old and new references
//! have been rechecked on the publication transaction.
use crate::{
    TOPICS, arguments, citations,
    proposal::{Draft, Merge},
    record::{SUMMARIES, Span, ids, spans},
    text::part,
    visibility::Scope,
};
use evernook_storage::{Result, lexical::normalize, now};
use rusqlite::Connection;
use std::collections::{BTreeSet, HashSet};

pub(crate) fn publish(db: &Connection, mut draft: Draft, key: &str, merge: Merge) -> Result<()> {
    if !draft.materialize
        || draft.kind != "insight"
        || draft.expires_at.is_some()
        || draft.valid_at.is_some()
        || !(2..=8).contains(&merge.parents.len())
        || merge.parents.iter().collect::<HashSet<_>>().len() != merge.parents.len()
    {
        return Err("invalid_merge".into());
    }
    let privacy = draft.privacy.ok_or("invalid_privacy")?;
    arguments::ceiling(privacy)?;
    let instant = now();
    let scope = Scope::new(db, &instant, privacy, None);
    let needle = normalize(&merge.subject);
    let needle = needle.trim();
    if !(2..=80).contains(&needle.chars().count())
        || !re!(r"\w").is_match(needle)
        || TOPICS.contains(&needle)
        || !normalize(&draft.text).contains(needle)
    {
        return Err("unsupported_merge_subject".into());
    }
    let mut all: BTreeSet<_> = draft
        .refs
        .iter()
        .map(|r| Span {
            id: r.id.clone(),
            start: r.start,
            end: r.end,
        })
        .collect();
    let mut parents = Vec::new();
    let mut covered = HashSet::new();
    for parent in &merge.parents {
        let row = scope
            .readable(parent)?
            .filter(|m| {
                m.privacy == privacy && SUMMARIES.contains(&m.kind.as_str()) && m.state == "active"
            })
            .ok_or("invalid_merge_parent")?;
        if scope
            .direct(&row.kind, &row.slot)?
            .is_none_or(|m| m.id != row.id)
        {
            return Err("invalid_merge_parent".into());
        }
        let mut corroborated = false;
        for prior in spans(db, parent)? {
            for r in &draft.refs {
                let start = prior.start.max(r.start);
                let end = prior.end.min(r.end);
                if r.id == prior.id
                    && start < end
                    && normalize(part(&r.quote, start - r.start, end - r.start)).contains(needle)
                {
                    covered.insert(r.id.clone());
                    corroborated = true;
                }
            }
            draft.basis.insert(prior.id.clone());
            all.insert(prior);
        }
        if !corroborated {
            return Err("unsupported_merge_parent".into());
        }
        draft.basis.extend(ids(
            db,
            "SELECT evidence FROM memory_basis WHERE memory=?",
            [parent],
        )?);
        draft.basis.extend(row.approval.clone());
        if draft.topic.as_ref().is_some_and(|t| t != &row.topic) {
            return Err("incompatible_merge".into());
        }
        draft.topic = Some(row.topic.clone());
        parents.push(row);
    }
    if covered.len() < 2 || all.len() > 24 {
        return Err("incompatible_merge".into());
    }
    let all: Vec<_> = all.into_iter().collect();
    if !citations::supported(&scope, &all, &merge.parents)? {
        return Err("unsupported_merge_parent".into());
    }
    draft.slot = key.to_owned();
    draft.insert(db, key)?;
    for r in all {
        db.execute(
            "INSERT OR IGNORE INTO refs VALUES (?,?,?,?)",
            (key, r.id, r.start as i64, r.end as i64),
        )?;
    }
    for parent in parents {
        db.execute("INSERT INTO dream_merges VALUES (?,?)", (key, &parent.id))?;
        db.execute(
            "UPDATE memories SET state='archived' WHERE id=?",
            [&parent.id],
        )?;
        db.execute("DELETE FROM memory_search WHERE rowid=?", [parent.seq])?;
        db.execute(
            "INSERT INTO memory_blocks VALUES (?,?,?) ON CONFLICT(kind,slot)
            DO UPDATE SET cutoff=max(cutoff,excluded.cutoff)",
            (&parent.kind, &parent.slot, parent.seq),
        )?;
    }
    crate::entities::index_memory(db, key)?;
    Ok(())
}
