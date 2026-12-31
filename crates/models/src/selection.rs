//! Select bounded pages while allowing foreground writes. A stale WAL
//! snapshot is retried once without the optional, potentially long FTS scan.
#[cfg(test)]
use crate::dispatch::now;
use crate::{
    SOURCE_WINDOW,
    clues::{FactClues, code_subject, complete_words},
    jobs::{
        Job,
        reconcile::{self, SemanticHit},
    },
    page::{Page, Source, preview},
    providers::Provider,
};
use chrono::{DateTime, Duration, SecondsFormat};
use evernook_memory::{
    MAX_BASIS, conflicting_code_subject, current_kind, effective_facts_sql, fact_heads,
    history_candidates, projection,
};
#[cfg(not(test))]
use evernook_storage::now;
use evernook_storage::{Error, Ledger, Result, turn_partner};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};

const LIMIT: usize = 24;
const HEADS: usize = 12;
const RELATED: usize = 3;
const RELOAD: &str = "model_page_refresh";
const EXPIRED: &str = "model_page_stale";
const INVALID: &str = "invalid_model_task";
type Basis = BTreeSet<String>;

pub(crate) fn current_time() -> String {
    now()
}

pub enum Prepared {
    Ready(Box<Page>),
    Empty,
    Stale,
    Refresh,
}

fn source(row: &rusqlite::Row<'_>) -> rusqlite::Result<Source> {
    Ok(Source {
        id: row.get(0)?,
        role: row.get(1)?,
        text: row.get(2)?,
        local_at: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
        offset: row.get::<_, i64>(4)? as usize,
        privacy: row.get(5)?,
    })
}

impl Job {
    pub(crate) fn sources(&self, db: &Connection, privacy: i64) -> Result<Vec<Source>> {
        if self.daily() {
            let since = DateTime::parse_from_rfc3339(&self.cutoff)
                .ok()
                .and_then(|dt| dt.checked_sub_signed(Duration::days(7)))
                .ok_or("invalid_timestamp")?
                .to_utc()
                .to_rfc3339_opts(SecondsFormat::Micros, false);
            let mut stmt = db.prepare_cached(
                "SELECT e.id,e.role,e.body,c.local_at,0,e.privacy
                FROM evidence e LEFT JOIN evidence_clock c ON c.evidence=e.id
                WHERE e.hidden=0 AND e.privacy=?1 AND e.recorded BETWEEN ?2 AND ?3
                  AND NOT EXISTS(SELECT 1 FROM approval_intents a WHERE a.evidence=e.id)
                ORDER BY e.recorded DESC,e.rowid DESC LIMIT 24",
            )?;
            Ok(stmt
                .query_map(params![privacy, since, self.cutoff], source)?
                .collect::<rusqlite::Result<_>>()?)
        } else {
            let mut stmt = db.prepare_cached(
                "SELECT e.id,e.role,e.body,c.local_at,coalesce(p.next_offset,0),e.privacy
                FROM jobs j JOIN evidence e ON e.entry=j.entry AND e.session=j.session AND e.branch=j.branch
                LEFT JOIN evidence_clock c ON c.evidence=e.id
                LEFT JOIN micro_progress p ON p.evidence=e.id
                WHERE j.id=?1 AND e.hidden=0 AND e.privacy=?2 AND e.recorded<=?3
                  AND NOT EXISTS(SELECT 1 FROM approval_intents a WHERE a.evidence=e.id)
                  AND NOT EXISTS(SELECT 1 FROM micro_processed m WHERE m.evidence=e.id)
                ORDER BY e.recorded,e.rowid LIMIT 24",
            )?;
            Ok(stmt
                .query_map(params![self.id, privacy, self.cutoff], source)?
                .collect::<rusqlite::Result<_>>()?)
        }
    }

    pub fn source_ids(&self, db: &Connection, privacy: i64) -> Result<HashSet<String>> {
        Ok(self
            .sources(db, privacy)?
            .into_iter()
            .map(|s| s.id)
            .collect())
    }

    fn select(
        &self,
        db: &Connection,
        privacy: i64,
        provider: &Provider,
        ids: &HashSet<String>,
        at: &str,
        semantic: Option<&[SemanticHit]>,
    ) -> Result<Option<Page>> {
        let mut page = Page::default();
        let mut batch = self.sources(db, privacy)?;
        batch.retain(|source| ids.contains(&source.id));
        if batch.is_empty() {
            return Ok(None);
        }
        let recent = fact_heads(db, privacy, at)?;
        let active = current_kind(db, "active", at, privacy)?
            .into_iter()
            .filter(|row| row["privacy"] == privacy)
            .take(12);
        let history = if self.daily() {
            history_candidates(db, privacy, &self.cutoff, at)?
        } else {
            Vec::new()
        };
        let mut linked: HashMap<String, Basis> = HashMap::new();
        for row in recent.iter().cloned().chain(active).chain(history) {
            let id = row["id"].as_str().ok_or(INVALID)?.to_owned();
            if row["kind"] == "fact" && row["action"] == "dispute" {
                page.facts.push(row);
                linked.insert(id, Basis::new());
                continue;
            }
            let dependencies = context_basis(db, &id)?;
            if page.basis.union(&dependencies).count() > MAX_BASIS - LIMIT {
                continue;
            }
            page.basis.extend(dependencies.iter().cloned());
            linked.insert(id, dependencies);
            match row["kind"].as_str() {
                Some("fact") => page.facts.push(row),
                Some("active") => page.active.push(row),
                _ => page.history.push(row),
            }
        }
        let anchors = if self.daily() {
            let count = select_anchors(db, &mut page.history, &mut batch, &self.cutoff, privacy)?;
            batch.reverse();
            count
        } else {
            0
        };
        page.sources = batch;
        for item in &page.sources {
            if item.role == "assistant"
                && let Some(partner) = turn_partner(db, &item.id, false)?
            {
                page.pairs.insert(item.id.clone(), partner);
            }
        }
        page.fit_budget(&self.kind, privacy, provider, anchors);
        linked.retain(|id, _| page.context_ids().any(|kept| kept == id));
        if let Some(semantic) = semantic
            && recent.len() == HEADS
        {
            supplement(
                db,
                &mut page,
                &mut linked,
                &recent[HEADS - 1],
                provider,
                at,
                &self.kind,
                semantic,
            )?;
        }
        if !self.daily() {
            remove_competitors(&mut page, &mut linked, provider.remote);
        }
        page.basis = linked.into_values().flatten().collect();
        page.basis.extend(page.sources.iter().map(|s| s.id.clone()));
        Ok(Some(page))
    }
}

fn context_basis(db: &Connection, key: &str) -> Result<Basis> {
    let mut stmt = db.prepare_cached(
        "SELECT evidence FROM refs WHERE memory=?1
        UNION SELECT evidence FROM memory_basis WHERE memory=?1
        UNION SELECT approval FROM memories WHERE id=?1 AND approval IS NOT NULL",
    )?;
    Ok(stmt
        .query_map([key], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

struct Anchor {
    key: String,
    start: usize,
    end: usize,
    day: String,
}

fn select_anchors(
    db: &Connection,
    history: &mut [Value],
    batch: &mut Vec<Source>,
    cutoff: &str,
    privacy: i64,
) -> Result<usize> {
    if history.is_empty() {
        return Ok(0);
    }
    let mut offsets = HashMap::new();
    let mut citations = Vec::new();
    let mut stmt = db.prepare_cached(
        "SELECT * FROM (
         SELECT e.id,c.local_at,r.start,r.end,length(e.body) AS size,e.occurred,
            row_number() OVER (PARTITION BY e.id ORDER BY r.start,r.end) AS position
         FROM refs r JOIN evidence e ON e.id=r.evidence
         LEFT JOIN evidence_clock c ON c.evidence=e.id
         WHERE r.memory=?1 AND e.privacy=?2 AND e.recorded<=?3 AND e.hidden=0
          AND NOT EXISTS(SELECT 1 FROM approval_intents a WHERE a.evidence=e.id))
         WHERE position=1 ORDER BY occurred DESC,id LIMIT 2",
    )?;
    for row in history.iter() {
        let mut anchors = Vec::new();
        let mut rows = stmt.query(params![row["id"].as_str().ok_or(INVALID)?, privacy, cutoff])?;
        while let Some(r) = rows.next()? {
            let key: String = r.get(0)?;
            let date: Option<String> = r.get(1)?;
            let start = r.get::<_, i64>(2)? as usize;
            let end = r.get::<_, i64>(3)? as usize;
            let size = r.get::<_, i64>(4)? as usize;
            offsets
                .entry(key.clone())
                .or_insert(start.min(size.saturating_sub(SOURCE_WINDOW)));
            let day = date
                .as_deref()
                .and_then(|d| d.get(..10))
                .unwrap_or_default()
                .to_owned();
            anchors.push(Anchor {
                key,
                start,
                end,
                day,
            });
        }
        citations.push(anchors);
    }
    // Give each parent one opportunity before using its second citation.
    let mut include = BTreeSet::new();
    for idx in 0..2 {
        for refs in &citations {
            if let Some(anchor) = refs.get(idx)
                && include.len() < 10
            {
                include.insert(anchor.key.clone());
            }
        }
    }
    for (row, refs) in history.iter_mut().zip(&citations) {
        let ids: Vec<_> = refs
            .iter()
            .filter(|a| {
                include.contains(&a.key)
                    && offsets[&a.key] <= a.start
                    && a.end <= offsets[&a.key] + SOURCE_WINDOW
            })
            .map(|a| &a.key)
            .collect();
        row["source_ids"] = json!(ids);
        row["day"] = json!(refs.first().map_or("", |a| a.day.as_str()));
    }
    if include.is_empty() {
        return Ok(0);
    }
    let marks = vec!["?"; include.len()].join(",");
    let mut stmt = db.prepare(&format!(
        "SELECT e.id,e.role,e.body,c.local_at,0,e.privacy
        FROM evidence e LEFT JOIN evidence_clock c ON c.evidence=e.id
        WHERE e.id IN ({marks}) ORDER BY e.recorded DESC,e.rowid DESC"
    ))?;
    let mut older = stmt
        .query_map(rusqlite::params_from_iter(&include), source)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for item in &mut older {
        item.offset = offsets[&item.id];
    }
    batch.retain(|s| !include.contains(&s.id));
    let count = older.len();
    batch.truncate(LIMIT - count);
    batch.extend(older);
    Ok(count)
}

fn remove_competitors(page: &mut Page, linked: &mut HashMap<String, Basis>, remote: bool) {
    let mut users = page.sources.iter().filter(|r| r.role == "user");
    let Some(user) = users.next() else {
        return;
    };
    if users.next().is_some() || user.offset != 0 || user.text.chars().count() > SOURCE_WINDOW {
        return;
    }
    let Ok(statement) = user.preview(remote) else {
        return;
    };
    if code_subject(&statement).is_none() {
        return;
    }
    page.facts.retain(|row| {
        let text = row["body"].as_str().unwrap_or_default();
        let competing = row["action"] != "dispute"
            && text.chars().count() <= 360
            && preview(text, remote, 360)
                .is_ok_and(|p| conflicting_code_subject(&p, &[&statement]));
        if competing && let Some(id) = row["id"].as_str() {
            linked.remove(id);
        }
        !competing
    });
}

type Matches = HashSet<String>;

fn related(
    db: &Connection,
    page: &Page,
    boundary: &Value,
    remote: bool,
    at: &str,
    privacy: i64,
) -> Result<(Matches, Vec<Value>)> {
    let mut windows = Vec::new();
    for item in page.sources.iter().filter(|s| s.role == "user") {
        let Ok(text) = item.preview(remote) else {
            return Ok(Default::default());
        };
        windows.push(complete_words(
            &text,
            item.offset > 0,
            item.offset + SOURCE_WINDOW < item.text.chars().count(),
        ));
    }
    let clues = FactClues::new(windows.into_iter());
    if clues.expression.is_empty() {
        return Ok(Default::default());
    }
    let matches = |row: &Value| -> Matches {
        if row["action"] == "dispute" {
            return Matches::new();
        }
        let body = row["body"].as_str().unwrap_or_default();
        let Ok(text) = preview(body, remote, usize::MAX) else {
            return Matches::new();
        };
        let truncated = text.chars().count() > 360;
        clues.matches(&complete_words(
            &text.chars().take(360).collect::<String>(),
            false,
            truncated,
        ))
    };
    let sql = format!(
        "SELECT m.id,m.slot,m.body,m.action,m.privacy FROM ({}) m JOIN memory_search ON memory_search.rowid=m.seq
         WHERE memory_search MATCH ?3 AND (m.decided,m.seq)<(?4,?5) AND m.action NOT IN ('retract','dispute') AND revisable
         ORDER BY m.decided DESC,m.seq DESC",
        effective_facts_sql()
    );
    let mut query = db.prepare(&sql)?;
    let mut rows = query.query(params![
        privacy,
        at,
        clues.expression,
        boundary["decided"].as_str(),
        boundary["seq"].as_i64()
    ])?;
    let mut recent: Vec<_> = page
        .facts
        .iter()
        .map(|row| {
            (
                row["id"].as_str().unwrap_or_default().to_string(),
                matches(row),
            )
        })
        .collect();
    let mut scored = Vec::new();
    while let Some(r) = rows.next()? {
        let row = json!({"id":r.get::<_,String>(0)?,"slot":r.get::<_,String>(1)?,"body":r.get::<_,String>(2)?,
                       "action":r.get::<_,String>(3)?,"privacy":r.get::<_,i64>(4)?,"revisable":true});
        let hits = matches(&row);
        if !hits.is_empty() {
            scored.push((row, hits));
        }
        if scored.len() == 96 {
            break;
        }
    }
    let mut frequency = HashMap::new();
    for phrase in recent
        .iter()
        .flat_map(|(_, s)| s)
        .chain(scored.iter().flat_map(|(_, s)| s))
    {
        *frequency.entry(phrase.to_owned()).or_insert(0usize) += 1;
    }
    for phrases in recent
        .iter_mut()
        .map(|(_, s)| s)
        .chain(scored.iter_mut().map(|(_, s)| s))
    {
        phrases.retain(|phrase| frequency[phrase] <= 3);
    }
    let mut qualified: Vec<_> = scored
        .iter()
        .filter(|(_, hits)| {
            !hits.is_empty()
                && !recent.iter().any(|(_, other)| hits.is_subset(other))
                && !scored
                    .iter()
                    .any(|(_, other)| hits.len() < other.len() && hits.is_subset(other))
        })
        .collect();
    qualified.sort_by_key(|(_, hits)| std::cmp::Reverse(hits.len()));
    let matched = recent
        .into_iter()
        .filter_map(|(key, hits)| (!hits.is_empty()).then_some(key))
        .collect();
    Ok((
        matched,
        qualified.into_iter().map(|(row, _)| row.clone()).collect(),
    ))
}

#[allow(clippy::too_many_arguments)]
fn supplement(
    db: &Connection,
    page: &mut Page,
    linked: &mut HashMap<String, Basis>,
    boundary: &Value,
    provider: &Provider,
    at: &str,
    task: &str,
    semantic: &[SemanticHit],
) -> Result<()> {
    let privacy = page.sources.first().ok_or(INVALID)?.privacy;
    let (mut matched, lexical) = related(db, page, boundary, provider.remote, at, privacy)?;
    let (entity_matched, entity_rows) =
        reconcile::entity_related(db, page, boundary, provider.remote, at, privacy)?;
    matched.extend(entity_matched);
    let semantic_rows = reconcile::semantic_related(db, semantic, boundary, at, privacy)?;

    let mut seen: HashSet<String> = page
        .facts
        .iter()
        .filter_map(|f| f["id"].as_str().map(str::to_owned))
        .collect();
    let mut candidates = Vec::new();
    for row in lexical.into_iter().chain(entity_rows).chain(semantic_rows) {
        if let Some(id) = row["id"].as_str()
            && seen.insert(id.to_owned())
        {
            candidates.push(row);
        }
    }

    let mut replaceable: Vec<_> = page
        .facts
        .iter()
        .filter(|f| f["action"] != "dispute")
        .filter_map(|f| f["id"].as_str())
        .filter(|key| !matched.contains(*key))
        .map(str::to_string)
        .collect();
    let mut added = 0;
    for row in candidates {
        let evicted = if page.facts.len() == HEADS {
            let Some(key) = replaceable.last() else {
                break;
            };
            Some(key.as_str())
        } else {
            None
        };
        let id = row["id"].as_str().ok_or(INVALID)?.to_string();
        let dependencies = context_basis(db, &id)?;
        let mut combined = dependencies.clone();
        for (key, basis) in linked.iter() {
            if Some(key.as_str()) != evicted {
                combined.extend(basis.iter().cloned());
            }
        }
        if combined.len() > MAX_BASIS - LIMIT {
            continue;
        }
        let mut proposed: Vec<_> = page
            .facts
            .iter()
            .filter(|item| item["id"].as_str() != evicted)
            .cloned()
            .collect();
        proposed.push(row);
        if !page.fits(task, privacy, provider, &proposed) {
            continue;
        }
        if let Some(removed) = evicted {
            linked.remove(removed);
            replaceable.pop();
        }
        page.facts = proposed;
        linked.insert(id, dependencies);
        added += 1;
        if added == RELATED {
            break;
        }
    }
    Ok(())
}

pub(crate) fn snapshot_deadline(
    db: &Connection,
    at: &str,
    until: &str,
    privacy: i64,
    history: bool,
) -> Result<String> {
    deadline(db, at, until, privacy, history)
}

fn deadline(db: &Connection, at: &str, until: &str, privacy: i64, history: bool) -> Result<String> {
    // Time can change the visible version without any WAL write. Include
    // future decisions after a clock rollback, including private successors.
    let mut stmt = db.prepare_cached(
        "SELECT min(m.valid) FILTER(WHERE m.valid>?1),
        min(m.expires) FILTER(WHERE m.expires>?1),
        min(m.decided) FILTER(WHERE m.kind='fact' AND m.decided>?1),
        (SELECT min(max(valid,known)) FROM fact_blocks WHERE max(valid,known)>?1)
        FROM memories m WHERE (m.state='active' OR (?2 AND m.kind='user' AND m.state='pending' AND m.base IS NOT NULL))
        AND (m.privacy<=?3 OR (m.kind='fact' AND EXISTS (
        SELECT 1 FROM memories p WHERE p.kind='fact' AND p.slot=m.slot AND p.state='active' AND p.privacy=0)))",
    )?;
    let edges = stmt.query_row(params![at, history, privacy], |r| {
        Ok([
            r.get::<_, Option<String>>(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
        ])
    })?;
    Ok(edges
        .into_iter()
        .flatten()
        .fold(until.to_owned(), String::min))
}

fn audit_error(e: rusqlite::Error) -> Error {
    if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy) {
        RELOAD.into()
    } else {
        e.into()
    }
}

impl Job {
    pub fn prepare(
        &self,
        ledger: &Ledger,
        privacy: i64,
        provider: &Provider,
        ids: &HashSet<String>,
        semantic: &[SemanticHit],
        audited: &HashSet<String>,
    ) -> Result<Prepared> {
        for optimistic in [true, false] {
            let select = |db: &Connection| -> Result<_> {
                let held: Option<Option<String>> = db
                    .query_row(
                        "SELECT lease_until FROM jobs
                  WHERE id=?1 AND lease=?2 AND cutoff=?3 AND finished IS NULL",
                        params![self.id, self.lease, self.cutoff],
                        |r| r.get(0),
                    )
                    .optional()?;
                // Sample after the first read establishes the WAL snapshot.
                let at = now();
                let until = held.flatten().filter(|end| *end > at).ok_or(EXPIRED)?;
                let Some(page) = self.select(
                    db,
                    privacy,
                    provider,
                    ids,
                    &at,
                    optimistic.then_some(semantic),
                )?
                else {
                    return Ok(None);
                };
                let end = if page.context_ids().next().is_some() {
                    deadline(db, &at, &until, privacy, !page.history.is_empty())?
                } else {
                    until.clone()
                };
                for source in &page.sources {
                    if audited.contains(&source.id) {
                        continue;
                    }
                    db.execute(
                        "INSERT INTO run_inputs VALUES(?1,?2)",
                        params![self.run, source.id],
                    )
                    .map_err(audit_error)?;
                }
                for id in page.context_ids() {
                    db.execute(
                        "INSERT INTO run_memories VALUES(?1,'context',?2)",
                        params![self.run, id],
                    )
                    .map_err(audit_error)?;
                }
                let ready = now();
                if ready < at || ready >= end {
                    return Err(if ready >= until { EXPIRED } else { RELOAD }.into());
                }
                Ok(Some((page, at, end, until)))
            };
            let prepared = if optimistic {
                ledger.deferred(select)
            } else {
                ledger.write(select)
            };
            let (mut page, start, end, until) = match prepared {
                Ok(Some(data)) => data,
                Ok(None) => return Ok(Prepared::Empty),
                Err(e) if e.0 == EXPIRED => return Ok(Prepared::Stale),
                Err(e) if e.0 == RELOAD => continue,
                Err(e) => return Err(e),
            };
            let committed = now();
            if committed >= start && committed < end {
                // Transport retries must not outlive the context or lease.
                page.start = Some(start);
                page.deadline = Some(end);
                return Ok(Prepared::Ready(Box::new(page)));
            }
            // The commit itself crossed a boundary. Keep any links belonging
            // to a partition or pre-fetch already sent earlier in the same run.
            ledger.write(|db| {
                for source in &page.sources {
                    if audited.contains(&source.id) {
                        continue;
                    }
                    db.execute(
                        "DELETE FROM run_inputs WHERE run=?1 AND evidence=?2",
                        params![self.run, source.id],
                    )?;
                }
                for id in page.context_ids() {
                    db.execute(
                        "DELETE FROM run_memories WHERE run=?1 AND role='context' AND memory=?2",
                        params![self.run, id],
                    )?;
                }
                Ok(())
            })?;
            if committed >= until {
                return Ok(Prepared::Stale);
            }
        }
        Ok(Prepared::Refresh)
    }

    /// A hide or purge can leave a job's lease untouched. Verify the actual
    /// page and its dependencies in a fresh snapshot before every dispatch.
    pub fn still_valid(&self, ledger: &Ledger, page: &Page) -> bool {
        ledger
            .read(|db| {
                let at = now();
                if page.start.as_ref().is_some_and(|start| &at < start)
                    || page.deadline.as_ref().is_some_and(|end| &at >= end)
                    || !db
                        .prepare_cached(
                            "SELECT 1 FROM jobs WHERE id=?1 AND lease=?2 AND cutoff=?3
                     AND finished IS NULL AND lease_until>?4",
                        )?
                        .exists(params![self.id, self.lease, self.cutoff, at])?
                {
                    return Ok(false);
                }
                page.visible(db, &at)
            })
            .unwrap_or(false)
    }
}

impl Page {
    fn visible(&self, db: &Connection, at: &str) -> Result<bool> {
        let Some(tier @ (0 | 1)) = self.sources.first().map(|s| s.privacy) else {
            return Ok(false);
        };
        let sources: Vec<_> = self.sources.iter().map(|s| &s.id).collect();
        if db
            .prepare_cached(
                "SELECT 1 FROM json_each(?1) s LEFT JOIN evidence e ON e.id=s.value
             WHERE e.id IS NULL OR e.hidden=1 OR e.privacy<>?2
             OR EXISTS (SELECT 1 FROM approval_intents WHERE evidence=e.id)
             UNION ALL SELECT 1 FROM json_each(?3) b LEFT JOIN evidence e ON e.id=b.value
             WHERE e.id IS NULL OR e.hidden=1 OR e.privacy>?2 LIMIT 1",
            )?
            .exists(params![
                json!(sources).to_string(),
                tier,
                json!(self.basis).to_string()
            ])?
        {
            return Ok(false);
        }
        // Disputed heads can be sent as empty clarification targets, so
        // they use the same partition-specific effective set as selection.
        if !self.facts.is_empty() {
            let ids: Vec<_> = self.facts.iter().map(|f| &f["id"]).collect();
            let sql = format!(
                "SELECT 1 FROM json_each(?3) WHERE value NOT IN (
                    SELECT id FROM ({}) WHERE action<>'retract' AND (action<>'dispute' OR revisable)) LIMIT 1",
                effective_facts_sql()
            );
            if db
                .prepare_cached(&sql)?
                .exists(params![tier, at, json!(ids).to_string()])?
            {
                return Ok(false);
            }
        }
        if !self.history.is_empty() || !self.active.is_empty() {
            let ids: Vec<_> = self
                .history
                .iter()
                .chain(&self.active)
                .map(|m| &m["id"])
                .collect();
            let sql = format!(
                "{} SELECT 1 FROM json_each(?4) WHERE value NOT IN (SELECT id FROM visible WHERE privacy=?1) LIMIT 1",
                projection(db)?
            );
            if db.prepare_cached(&sql)?.exists(params![
                tier,
                at,
                None::<&str>,
                json!(ids).to_string()
            ])? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
