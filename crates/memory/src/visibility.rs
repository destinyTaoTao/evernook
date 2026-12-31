//! Version selection happens before authorization and expiry filtering. Losing
//! access to a newer version must never resurrect its predecessor.
use crate::{
    admission::literal_action,
    arguments::ceiling as validate_ceiling,
    citations::{self, Interval},
    projection::{SnapshotKey, compute_snapshot_key},
    record::{ACTIONS, Record, SUMMARIES, by_id, exists, head, rows},
};
use evernook_storage::{Result, now};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{cell::RefCell, collections::HashMap, sync::LazyLock};

pub(crate) const SOURCE_VISIBLE:&str="
    m.privacy<=?1 AND NOT EXISTS (
        SELECT 1 FROM refs r JOIN evidence e ON e.id=r.evidence
        LEFT JOIN approval_intents a ON a.evidence=r.evidence
        WHERE r.memory=m.id AND (e.hidden=1 OR e.privacy>?1 OR a.evidence IS NOT NULL))
    AND NOT EXISTS (SELECT 1 FROM memory_basis b JOIN evidence e ON e.id=b.evidence
        WHERE b.memory=m.id AND (e.hidden=1 OR e.privacy>?1))
    AND NOT EXISTS (SELECT 1 FROM evidence e WHERE e.id=m.approval AND (e.hidden=1 OR e.privacy>?1))";

pub(crate) const LATEST:&str="
    m.seq>coalesce((SELECT cutoff FROM memory_blocks WHERE kind=m.kind AND slot=m.slot),0)
    AND m.seq=(SELECT max(h.seq) FROM memories h WHERE h.kind=m.kind AND h.slot=m.slot AND h.state='active')";

pub(crate) const CONFLICT:&str="
    SELECT 1 FROM memories p WHERE p.kind='user' AND p.slot=m.slot AND p.state='pending'
    AND p.base=m.id AND p.body<>m.body AND p.privacy<=?1
    AND p.valid<=?2 AND (p.expires IS NULL OR p.expires>?2) AND NOT EXISTS (
        SELECT 1 FROM refs x JOIN evidence e ON e.id=x.evidence WHERE x.memory=p.id AND e.hidden=1
        UNION ALL SELECT 1 FROM memory_basis x JOIN evidence e ON e.id=x.evidence WHERE x.memory=p.id AND e.hidden=1)";

pub(crate) const EFFECTIVE:&str="
    WITH candidates AS (
        SELECT f.id,f.slot,f.action,f.valid,f.decided,f.seq,f.target FROM memories f
        WHERE f.kind='fact' AND f.state='active' AND f.decided<=?2 AND f.seq>coalesce((
          SELECT max(cutoff) FROM fact_blocks WHERE slot=f.slot AND valid<=?2 AND known<=?2),0)),
      ranked AS (
        SELECT id,row_number() OVER (PARTITION BY slot ORDER BY valid DESC,decided DESC,seq DESC) AS rank
        FROM candidates WHERE valid<=?2 AND id NOT IN (
          SELECT target FROM candidates WHERE action='correct' AND target IS NOT NULL)),
      effective AS (SELECT id FROM ranked WHERE rank=1)";

/// Query for an exact model partition (?1) at the canonical UTC instant (?2).
/// The worker may use a non-current head only as a dispute clarification target.
pub fn effective_facts_sql() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        format!(
            "{EFFECTIVE} SELECT m.*,t.topic,({LATEST}) AS revisable FROM memories m
         JOIN effective f ON f.id=m.id JOIN memory_topics t ON t.memory=m.id
         WHERE m.privacy=?1 AND ({SOURCE_VISIBLE}) AND (m.expires IS NULL OR m.expires>?2)"
        )
    });
    &SQL
}

pub fn fact_heads(db: &Connection, privacy: i64, at: &str) -> Result<Vec<Value>> {
    validate_ceiling(privacy)?;
    rows(
        db,
        &format!(
            "SELECT * FROM ({}) WHERE action<>'retract' AND (action<>'dispute' OR revisable)
        ORDER BY decided DESC,seq DESC LIMIT 12",
            effective_facts_sql()
        ),
        (privacy, at),
    )
}

pub(crate) fn sources_visible(
    db: &Connection,
    m: &Record,
    ceiling: i64,
    exclude: Option<&str>,
    receipts: bool,
) -> Result<bool> {
    if m.privacy > ceiling {
        return Ok(false);
    }
    Ok(!exists(db,"SELECT 1 FROM refs r JOIN evidence e ON e.id=r.evidence
        WHERE r.memory=?1 AND (e.hidden=1 OR e.privacy>?2 OR e.id=?3 OR
            (NOT ?5 AND EXISTS (SELECT 1 FROM approval_intents WHERE evidence=e.id)))
        UNION ALL SELECT 1 FROM memory_basis b JOIN evidence e ON e.id=b.evidence
        WHERE b.memory=?1 AND (e.hidden=1 OR e.privacy>?2 OR e.id=?3)
        UNION ALL SELECT 1 FROM evidence e WHERE e.id=?4 AND (e.hidden=1 OR e.privacy>?2 OR e.id=?3)",
        params![m.id,ceiling,exclude,m.approval,receipts])?)
}

pub(crate) fn fact(
    db: &Connection,
    slot: &str,
    valid: &str,
    known: &str,
    ceiling: i64,
    reviewing: bool,
) -> Result<Option<Record>> {
    let row=db.prepare_cached("WITH versions AS (
        SELECT id,seq,valid,decided,action,target FROM memories WHERE kind='fact' AND slot=?1
        AND state='active' AND decided<=?3 AND seq>coalesce((SELECT max(cutoff)
            FROM fact_blocks WHERE slot=?1 AND valid<=?2 AND known<=?3),0))
        SELECT m.*,t.topic FROM memories m JOIN memory_topics t ON t.memory=m.id
        WHERE m.seq=(SELECT seq FROM versions WHERE valid<=?2
            AND id NOT IN (SELECT target FROM versions WHERE action='correct' AND target IS NOT NULL)
            ORDER BY valid DESC,decided DESC,seq DESC LIMIT 1)
        AND (m.expires IS NULL OR m.expires>?2)")?
        .query_row([slot,valid,known],Record::from_row).optional()?;
    if let Some(ref m) = row
        && !sources_visible(db, m, ceiling, None, reviewing)?
    {
        return Ok(None);
    }
    Ok(row)
}

pub fn fact_at(
    db: &Connection,
    slot: &str,
    valid: &str,
    known: &str,
    ceiling: i64,
) -> Result<Option<Value>> {
    validate_ceiling(ceiling)?;
    Ok(fact(db, slot, valid, known, ceiling, false)?.map(|m| json!(m)))
}

/// One authorized read transaction. All eligibility tests use the same instant.
/// `fact_valid_at` defaults to `at` and may be overridden via `context.as_of`
/// to resolve point-in-time fact versions without hiding facts recorded later.
/// The cache never crosses transactions, callers or exclusions.
pub(crate) struct Scope<'a> {
    pub db: &'a Connection,
    pub at: &'a str,
    pub fact_valid_at: &'a str,
    pub ceiling: i64,
    pub exclude: Option<&'a str>,
    cache: RefCell<HashMap<(String, String), Option<Record>>>,
    snapshot: RefCell<Option<Option<SnapshotKey>>>,
    available_cache: RefCell<HashMap<String, Option<Vec<Interval>>>>,
    supported_cache: RefCell<HashMap<String, bool>>,
}

impl<'a> Scope<'a> {
    pub fn new(db: &'a Connection, at: &'a str, ceiling: i64, exclude: Option<&'a str>) -> Self {
        Self::new_as_of(db, at, at, ceiling, exclude)
    }

    pub fn new_as_of(
        db: &'a Connection,
        at: &'a str,
        fact_valid_at: &'a str,
        ceiling: i64,
        exclude: Option<&'a str>,
    ) -> Self {
        Self {
            db,
            at,
            fact_valid_at,
            ceiling,
            exclude,
            cache: RefCell::new(HashMap::new()),
            snapshot: RefCell::new(None),
            available_cache: RefCell::new(HashMap::new()),
            supported_cache: RefCell::new(HashMap::new()),
        }
    }

    pub(crate) fn snapshot_key(&self) -> Result<Option<SnapshotKey>> {
        if let Some(cached) = self.snapshot.borrow().as_ref() {
            return Ok(cached.clone());
        }
        let key = compute_snapshot_key(self)?;
        *self.snapshot.borrow_mut() = Some(key.clone());
        Ok(key)
    }

    pub(crate) fn cached_available(&self, evidence: &str) -> Option<Option<Vec<Interval>>> {
        self.available_cache.borrow().get(evidence).cloned()
    }

    pub(crate) fn store_available(&self, evidence: String, value: Option<Vec<Interval>>) {
        let mut cache = self.available_cache.borrow_mut();
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(evidence, value);
    }

    pub fn visible(&self, m: &Record, review: bool) -> Result<bool> {
        if !sources_visible(self.db, m, self.ceiling, self.exclude, review)? {
            return Ok(false);
        }
        if ACTIONS.contains(&m.kind.as_str()) {
            if m.state == "active"
                && m.approval.is_none()
                && !literal_action(self.db, &m.id, &m.action, &m.body)?
            {
                return Ok(false);
            }
            let mut deps=self.db.prepare_cached("SELECT d.fact,f.slot FROM action_facts d LEFT JOIN memories f ON f.id=d.fact WHERE d.item=?")?;
            let mut refs = deps.query([&m.id])?;
            while let Some(dep) = refs.next()? {
                let Some(slot) = dep.get::<_, Option<String>>(1)? else {
                    return Ok(false);
                };
                let Some(version) = fact(
                    self.db,
                    &slot,
                    self.at,
                    self.at,
                    self.ceiling,
                    review && m.state == "pending",
                )?
                else {
                    return Ok(false);
                };
                if version.id != dep.get::<_, String>(0)?
                    || matches!(version.action.as_str(), "dispute" | "retract")
                    || (self.exclude.is_some()
                        && !sources_visible(self.db, &version, self.ceiling, self.exclude, false)?)
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    pub fn readable(&self, key: &str) -> Result<Option<Record>> {
        let row = by_id(self.db, key)?;
        if let Some(ref m) = row
            && !self.visible(m, false)?
        {
            return Ok(None);
        }
        Ok(row)
    }

    fn resolve(&self, kind: &str, slot: &str) -> Result<Option<Record>> {
        let row = if kind == "fact" {
            fact(
                self.db,
                slot,
                self.fact_valid_at,
                self.at,
                self.ceiling,
                false,
            )?
        } else {
            head(self.db, kind, slot)?
        };
        let Some(m) = row else {
            return Ok(None);
        };
        let valid_cutoff = if kind == "fact" {
            self.fact_valid_at
        } else {
            self.at
        };
        if m.body.is_empty()
            || matches!(m.action.as_str(), "dispute" | "retract" | "close")
            || m.valid.as_str() > valid_cutoff
            || m.expires.as_deref().is_some_and(|end| end <= valid_cutoff)
            || !self.visible(&m, false)?
        {
            return Ok(None);
        }
        if m.kind == "user"
            && exists(
                self.db,
                &format!("SELECT 1 FROM memories m WHERE m.id=?3 AND EXISTS ({CONFLICT})"),
                (self.ceiling, self.at, &m.id),
            )?
        {
            return Ok(None);
        }
        Ok(Some(m))
    }

    pub fn direct(&self, kind: &str, slot: &str) -> Result<Option<Record>> {
        let key = (kind.to_owned(), slot.to_owned());
        if let Some(row) = self.cache.borrow().get(&key) {
            return Ok(row.clone());
        }
        let row = self.resolve(kind, slot)?;
        let mut cache = self.cache.borrow_mut();
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(key, row.clone());
        Ok(row)
    }

    pub fn current(&self, kind: &str, slot: &str) -> Result<Option<Record>> {
        let row = self.direct(kind, slot)?;
        if let Some(m) = &row
            && SUMMARIES.contains(&kind)
        {
            if let Some(&ok) = self.supported_cache.borrow().get(&m.id) {
                return Ok(if ok { row } else { None });
            }
            let ok = citations::supported_memory(self, &m.id)?;
            let mut cache = self.supported_cache.borrow_mut();
            if cache.len() >= 256 {
                cache.clear();
            }
            cache.insert(m.id.clone(), ok);
            if !ok {
                return Ok(None);
            }
        }
        Ok(row)
    }

    pub fn classify<'b>(&self, m: &'b Record) -> Result<&'b str> {
        match m.state.as_str() {
            "archived" => Ok("historical"),
            "active" => Ok(
                if self
                    .current(&m.kind, &m.slot)?
                    .is_some_and(|r| r.id == m.id)
                {
                    "current"
                } else {
                    "historical"
                },
            ),
            other => Ok(other),
        }
    }
}

pub fn readable(db: &Connection, ceiling: i64, id: &str) -> Result<bool> {
    validate_ceiling(ceiling)?;
    Ok(Scope::new(db, &now(), ceiling, None)
        .readable(id)?
        .is_some())
}

pub fn current(
    db: &Connection,
    kind: &str,
    slot: &str,
    at: &str,
    ceiling: i64,
) -> Result<Option<Value>> {
    validate_ceiling(ceiling)?;
    Ok(Scope::new(db, at, ceiling, None)
        .current(kind, slot)?
        .map(|m| json!(m)))
}
