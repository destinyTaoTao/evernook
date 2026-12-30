//! Proposal validation and publication run within the caller's write transaction.
use crate::{
    MAX_BASIS, admission, arguments,
    record::{ACTIONS, KINDS, Record, exists, head, index},
    text::part,
};
use chrono::{Duration, SecondsFormat, Utc};
use evernook_storage::{
    Result, bounded_text, credential_signal, id, identifier, lexical::normalize, now, timestamp,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Deserialize)]
pub(crate) struct Reference {
    pub id: String,
    pub start: usize,
    pub end: usize,
    pub quote: String,
}

#[derive(Deserialize)]
pub(crate) struct Merge {
    pub parents: Vec<String>,
    pub subject: String,
}

fn assertion() -> String {
    "assert".into()
}

#[derive(Deserialize)]
pub(crate) struct Draft {
    pub kind: String,
    pub slot: String,
    pub text: String,
    pub refs: Vec<Reference>,
    #[serde(default = "assertion")]
    pub action: String,
    pub target: Option<String>,
    pub valid_at: Option<String>,
    pub expires_at: Option<String>,
    #[serde(default)]
    pub fact_versions: Vec<String>,
    #[serde(default)]
    pub review_required: bool,
    pub topic: Option<String>,
    #[serde(default)]
    pub materialize: bool,
    #[serde(default)]
    pub basis: BTreeSet<String>,
    pub draft_id: Option<String>,
    pub privacy: Option<i64>,
    pub merge: Option<Merge>,
}

struct Checked {
    privacy: i64,
    all_user: bool,
    literal: bool,
}

impl Draft {
    fn check_shape(&self) -> Result<()> {
        if !KINDS.contains(&self.kind.as_str()) {
            return Err("invalid_draft".into());
        }
        identifier(&self.slot)?;
        if let Some(topic) = &self.topic {
            arguments::topic(topic)?;
        }
        bounded_text(&self.text, 4096, false)?;
        if credential_signal(&self.text) {
            return Err("sensitive_draft".into());
        }
        let valid = if self.kind == "fact" {
            matches!(
                self.action.as_str(),
                "assert" | "change" | "correct" | "retract" | "dispute"
            )
        } else {
            self.target.is_none()
                && (self.action == "assert" || self.kind == "active" && self.action == "close")
        };
        if !valid {
            return Err("invalid_draft".into());
        }
        if !(1..=24).contains(&self.refs.len()) {
            return Err("invalid_evidence".into());
        }
        if let Some(key) = &self.draft_id {
            identifier(key)?;
        }
        Ok(())
    }

    fn sources(&self, db: &Connection) -> Result<Checked> {
        let mut checked = Checked {
            privacy: 0,
            all_user: true,
            literal: self.refs.len() == 1,
        };
        let mut query = db.prepare_cached(
            "SELECT role,body,privacy FROM evidence WHERE id=? AND hidden=0 AND privacy<2",
        )?;
        for r in &self.refs {
            identifier(&r.id)?;
            let (role, body, tier) = query
                .query_row([&r.id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })
                .optional()?
                .ok_or("invalid_evidence")?;
            if r.start >= r.end
                || r.end > body.chars().count()
                || part(&body, r.start, r.end) != r.quote
            {
                return Err("invalid_evidence".into());
            }
            checked.all_user &= role == "user";
            checked.literal &= body == r.quote && self.text == body && role == "user";
            checked.privacy = checked.privacy.max(tier);
        }
        if self.basis.len() > MAX_BASIS {
            return Err("too_many_model_sources".into());
        }
        let mut query = db
            .prepare_cached("SELECT privacy FROM evidence WHERE id=? AND hidden=0 AND privacy<2")?;
        for key in &self.basis {
            let tier = query
                .query_row([key], |r| r.get(0))
                .optional()?
                .ok_or("invalid_evidence")?;
            checked.privacy = checked.privacy.max(tier);
        }
        Ok(checked)
    }

    fn automatic_preference(
        &self,
        db: &Connection,
        checked: &Checked,
        previous: Option<&Record>,
        at: &str,
    ) -> Result<bool> {
        if self.kind != "user"
            || checked.privacy != 0
            || !checked.literal
            || self.valid_at.is_some()
            || self.expires_at.is_some()
            || !admission::preference(&self.slot, &self.text)
            || previous.is_some_and(|p| normalize(&p.body) != normalize(&self.text))
        {
            return Ok(false);
        }
        Ok(!exists(
            db,
            "SELECT 1 FROM memories WHERE kind='user' AND slot=? AND state='pending'
            AND base IS ? AND (expires IS NULL OR expires>?)",
            (&self.slot, previous.map(|p| p.id.as_str()), at),
        )?)
    }

    fn check_fact(
        &self,
        checked: &mut Checked,
        previous: Option<&Record>,
        valid: &mut String,
    ) -> Result<()> {
        if !checked.all_user {
            return Err("fact_user_source_required".into());
        }
        if self.action == "assert" {
            if previous.is_some() || self.target.is_some() {
                return Err("fact_already_exists".into());
            }
            return Ok(());
        }
        let target = previous
            .filter(|p| Some(&p.id) == self.target.as_ref())
            .ok_or("fact_revision_conflict")?;
        if self.action == "correct" {
            if self.valid_at.is_some() && *valid != target.valid {
                return Err("invalid_correction_date".into());
            }
            valid.clone_from(&target.valid);
        } else if *valid < target.valid {
            return Err("invalid_change_date".into());
        }
        checked.privacy = checked.privacy.max(target.privacy);
        Ok(())
    }

    fn dependencies(&self, db: &Connection, privacy: i64) -> Result<()> {
        if !self.fact_versions.is_empty()
            && (!ACTIONS.contains(&self.kind.as_str()) || self.fact_versions.len() > 12)
        {
            return Err("invalid_fact_dependency".into());
        }
        for key in &self.fact_versions {
            identifier(key)?;
            if !exists(
                db,
                "SELECT 1 FROM memories WHERE id=? AND kind='fact' AND state='active' AND privacy<=?",
                (key, privacy),
            )? {
                return Err("invalid_fact_dependency".into());
            }
        }
        Ok(())
    }

    fn attach_dependencies(&self, db: &Connection, key: &str, privacy: i64) -> Result<()> {
        link_citations(db, Some(key), None)?;
        if self.materialize && self.refs.len() == 1 {
            let r = &self.refs[0];
            // Reprocessing an unchanged reminder must preserve its prior fact dependencies.
            db.execute(
                "INSERT OR IGNORE INTO action_facts SELECT ?1,d.fact FROM refs r
                JOIN memories m ON m.id=r.memory JOIN action_facts d ON d.item=m.id
                WHERE r.evidence=?2 AND r.start=?3 AND r.end=?4 AND m.state='active'
                AND m.kind IN ('active','care') AND m.privacy<=?5 AND m.body=?6 AND m.id<>?1",
                params![key, r.id, r.start as i64, r.end as i64, privacy, self.text],
            )?;
        }
        for version in &self.fact_versions {
            db.execute(
                "INSERT OR IGNORE INTO action_facts VALUES (?,?)",
                (key, version),
            )?;
        }
        Ok(())
    }

    pub(crate) fn insert(&self, db: &Connection, key: &str) -> Result<()> {
        let mut checked = self.sources(db)?;
        let previous = head(db, &self.kind, &self.slot)?;
        let base = previous.as_ref().map(|r| r.id.as_str());
        let at = now();
        let mut valid = self
            .valid_at
            .as_deref()
            .map(timestamp)
            .transpose()?
            .unwrap_or_else(|| at.clone());
        let mut expires = self.expires_at.as_deref().map(timestamp).transpose()?;
        let action = ACTIONS.contains(&self.kind.as_str());
        if action && expires.is_none() {
            let days = if self.kind == "active" { 7 } else { 2 };
            expires = Some(
                (Utc::now() + Duration::days(days)).to_rfc3339_opts(SecondsFormat::Micros, false),
            );
        }
        if self.action == "close" && previous.is_none() {
            return Err("active_item_missing".into());
        }
        if self.kind == "fact" {
            self.check_fact(&mut checked, previous.as_ref(), &mut valid)?;
        }
        if expires.as_ref().is_some_and(|end| *end <= valid) {
            return Err("invalid_timestamp".into());
        }
        self.dependencies(db, checked.privacy)?;
        let automatic = self.automatic_preference(db, &checked, previous.as_ref(), &at)?;
        let publish = automatic
            || self.materialize
                && (matches!(self.kind.as_str(), "episode" | "insight")
                    || action
                        && self.action == "assert"
                        && checked.privacy == 0
                        && !self.review_required
                        && checked.literal
                        && admission::explicit_action(&self.text));
        db.execute("INSERT INTO memories(id,kind,slot,body,action,privacy,valid,known,expires,target,state,base,decided)
            VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)", params![key,self.kind,self.slot,self.text,self.action,
            checked.privacy,valid,at,expires,self.target,if publish{"active"}else{"pending"},base,publish.then_some(&at)])?;
        for r in &self.refs {
            db.execute(
                "INSERT OR IGNORE INTO refs VALUES (?,?,?,?)",
                (key, &r.id, r.start as i64, r.end as i64),
            )?;
        }
        if let Some(topic) = &self.topic {
            db.execute(
                "UPDATE memory_topics SET topic=? WHERE memory=?",
                (topic, key),
            )?;
        }
        for source in &self.basis {
            db.execute("INSERT INTO memory_basis VALUES (?,?)", (key, source))?;
        }
        if action {
            self.attach_dependencies(db, key, checked.privacy)?;
        }
        if publish {
            index(db, key, &self.text)?;
            crate::entities::index_memory(db, key)?;
        }
        Ok(())
    }
}

pub(crate) fn link_citations(
    db: &Connection,
    item: Option<&str>,
    fact: Option<&str>,
) -> Result<()> {
    // Only overlapping cited intervals count. A model's input basis is broader.
    let condition = if item.is_some() { "a.id=?" } else { "f.id=?" };
    db.execute(
        &format!(
            "INSERT OR IGNORE INTO action_facts
        SELECT a.id,f.id FROM memories a JOIN refs ar ON ar.memory=a.id
        JOIN refs fr ON fr.evidence=ar.evidence AND ar.start<fr.end AND fr.start<ar.end
        JOIN memories f ON f.id=fr.memory WHERE a.kind IN ('active','care')
          AND f.kind='fact' AND f.state='active' AND f.privacy<=a.privacy AND {condition}"
        ),
        [item.or(fact)],
    )?;
    Ok(())
}

/// Trusted local/worker entry. A draft never carries its own approval.
/// A savepoint lets a worker reject one claim without leaking half a merge.
pub fn propose(db: &Connection, draft: &Value) -> Result<String> {
    let mut parsed: Draft = serde_json::from_value(draft.clone()).map_err(|_| "invalid_draft")?;
    parsed.check_shape()?;
    let key = parsed.draft_id.take().unwrap_or_else(id);
    db.execute_batch("SAVEPOINT memory_proposal")?;
    let result = if let Some(merge) = parsed.merge.take() {
        crate::merge::publish(db, parsed, &key, merge)
    } else {
        parsed.insert(db, &key)
    };
    if let Err(err) = result {
        db.execute_batch("ROLLBACK TO memory_proposal; RELEASE memory_proposal")?;
        return Err(err);
    }
    db.execute_batch("RELEASE memory_proposal")?;
    Ok(key)
}
