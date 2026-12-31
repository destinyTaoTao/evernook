//! Retrieval lanes implementing [`Retriever`]: exact-code, lexical, vector,
//! recent preface, and user profile matching.
use super::{Lane, LaneOutput, RetrievalContext, Retriever, ScoredVector};
use crate::{
    projection::{cached_recent, non_summary_projection, user_projection},
    record::{Record, by_id, exists},
    search::alias_filter_with,
};
use evernook_storage::Result;
use rusqlite::params;
use std::collections::{HashMap, HashSet};

pub(crate) struct ExactCodeRetriever;
pub(crate) struct LexicalRetriever;
pub(crate) struct VectorRetriever;
pub(crate) struct RecentRetriever;
pub(crate) struct ProfileRetriever;

fn canonical_rank_bits(rank: f64) -> u64 {
    if rank == 0.0 {
        0.0f64.to_bits()
    } else {
        rank.to_bits()
    }
}

fn memory_selection_sql() -> String {
    format!(
        "FROM memory_search s CROSS JOIN memories m ON m.seq=s.rowid
          WHERE memory_search MATCH ?4 AND m.state='active' AND m.privacy<=?1
          AND m.kind IN ('episode','fact','experience','insight')
          AND ((m.kind<>'fact' AND m.valid<=?2) OR (m.kind='fact' AND ({})))",
        alias_filter_with("?5")
    )
}

impl Retriever for ExactCodeRetriever {
    fn lane(&self) -> Lane {
        Lane::ExactCode
    }

    fn retrieve(&self, ctx: &RetrievalContext<'_>) -> Result<LaneOutput> {
        let mut records = Vec::new();
        let mut blocked_echoes = ctx.codes.unindexed.clone();
        if ctx.expression.is_empty() || ctx.codes.all.is_empty() {
            return Ok(LaneOutput::ExactCode {
                records,
                blocked_echoes,
                saturated: false,
            });
        }
        struct CodeCandidate {
            id: String,
            kind: String,
            slot: String,
            seq: i64,
            expires: Option<String>,
            body: String,
        }
        let scope = ctx.scope;
        let selection = memory_selection_sql();
        let sql = format!(
            "SELECT m.id,m.kind,m.slot,m.seq,m.expires,m.body,s.rank {selection}
            AND code_match(m.body) ORDER BY s.rank"
        );
        let mut stmt = scope.db.prepare_cached(&sql)?;
        let mut cursor = stmt.query(params![
            scope.ceiling,
            scope.at,
            scope.exclude,
            ctx.codes.expression,
            scope.fact_valid_at
        ])?;
        let mut seen = HashSet::new();
        let mut aliases: Vec<Record> = Vec::new();
        let mut group: Vec<CodeCandidate> = Vec::new();
        let mut current_rank: Option<u64> = None;
        let mut process = |batch: &mut Vec<CodeCandidate>| -> Result<bool> {
            if batch.len() > 1 {
                batch.sort_by_key(|a| std::cmp::Reverse(a.seq));
            }
            for item in batch.drain(..) {
                let head = scope.current(&item.kind, &item.slot)?;
                if item.kind == "fact"
                    && head.as_ref().is_none_or(|r| r.id != item.id)
                    && blocked_echoes != ctx.codes.all
                {
                    // Never let an assistant reply revive obsolete or unverified codes.
                    let old = ctx.codes.matched(&item.body, (0, usize::MAX));
                    let live = head
                        .as_ref()
                        .map(|r| ctx.codes.matched(&r.body, (0, usize::MAX)))
                        .unwrap_or_default();
                    blocked_echoes.extend(old.difference(&live).cloned());
                }
                let Some(head) = head else { continue };
                if seen.contains(&head.id) {
                    continue;
                }
                if head.id != item.id {
                    if item.kind == "fact"
                        && aliases.len() < 32
                        && item.seq < head.seq
                        && !aliases.iter().any(|r| r.id == head.id)
                        && item
                            .expires
                            .as_deref()
                            .is_none_or(|end| end > scope.fact_valid_at)
                        && !exists(
                            scope.db,
                            "SELECT 1 FROM memories WHERE kind='fact' AND slot=?1
                              AND state='active' AND seq>?2 AND seq<?3 AND action='retract'
                              AND valid<=?4 AND decided<=?5",
                            (
                                &item.slot,
                                item.seq,
                                head.seq,
                                scope.fact_valid_at,
                                scope.at,
                            ),
                        )?
                    {
                        aliases.push(head);
                    }
                    continue;
                }
                seen.insert(head.id.clone());
                records.push(head);
                if records.len() == 32 {
                    blocked_echoes = ctx.codes.all.clone();
                    return Ok(true);
                }
            }
            Ok(false)
        };
        while let Some(row) = cursor.next()? {
            let rank = canonical_rank_bits(row.get::<_, f64>("rank")?);
            if current_rank.is_some_and(|prev| prev != rank) && process(&mut group)? {
                return Ok(LaneOutput::ExactCode {
                    records,
                    blocked_echoes,
                    saturated: true,
                });
            }
            current_rank = Some(rank);
            group.push(CodeCandidate {
                id: row.get("id")?,
                kind: row.get("kind")?,
                slot: row.get("slot")?,
                seq: row.get("seq")?,
                expires: row.get("expires")?,
                body: row.get("body")?,
            });
        }
        if process(&mut group)? {
            return Ok(LaneOutput::ExactCode {
                records,
                blocked_echoes,
                saturated: true,
            });
        }
        for head in aliases {
            if seen.insert(head.id.clone()) {
                records.push(head);
                if records.len() == 32 {
                    return Ok(LaneOutput::ExactCode {
                        records,
                        blocked_echoes,
                        saturated: true,
                    });
                }
            }
        }
        Ok(LaneOutput::ExactCode {
            records,
            blocked_echoes,
            saturated: false,
        })
    }
}

impl Retriever for LexicalRetriever {
    fn lane(&self) -> Lane {
        Lane::Lexical
    }

    fn retrieve(&self, ctx: &RetrievalContext<'_>) -> Result<LaneOutput> {
        if ctx.expression.is_empty() {
            return Ok(LaneOutput::Lexical(Vec::new()));
        }
        struct LexicalCandidate {
            id: String,
            kind: String,
            slot: String,
            seq: i64,
        }
        let scope = ctx.scope;
        let selection = memory_selection_sql();
        let sql = format!("SELECT m.id,m.kind,m.slot,m.seq,s.rank {selection} ORDER BY s.rank");
        let mut stmt = scope.db.prepare_cached(&sql)?;
        let mut cursor = stmt.query(params![
            scope.ceiling,
            scope.at,
            scope.exclude,
            ctx.expression,
            scope.fact_valid_at
        ])?;
        let mut records = Vec::new();
        let mut seen = HashSet::new();
        let mut group: Vec<LexicalCandidate> = Vec::new();
        let mut current_rank: Option<u64> = None;
        let mut process = |batch: &mut Vec<LexicalCandidate>| -> Result<bool> {
            if batch.len() > 1 {
                batch.sort_by_key(|a| std::cmp::Reverse(a.seq));
            }
            for item in batch.drain(..) {
                if item.kind != "fact" && seen.contains(&item.id) {
                    continue;
                }
                let Some(head) = scope.current(&item.kind, &item.slot)? else {
                    continue;
                };
                if (item.kind == "fact" || head.id == item.id) && seen.insert(head.id.clone()) {
                    records.push(head);
                    if records.len() == 32 {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        };
        while let Some(row) = cursor.next()? {
            let rank = canonical_rank_bits(row.get::<_, f64>("rank")?);
            if current_rank.is_some_and(|prev| prev != rank) && process(&mut group)? {
                return Ok(LaneOutput::Lexical(records));
            }
            current_rank = Some(rank);
            group.push(LexicalCandidate {
                id: row.get("id")?,
                kind: row.get("kind")?,
                slot: row.get("slot")?,
                seq: row.get("seq")?,
            });
        }
        process(&mut group)?;
        Ok(LaneOutput::Lexical(records))
    }
}

impl Retriever for VectorRetriever {
    fn lane(&self) -> Lane {
        Lane::Vector
    }

    fn retrieve(&self, ctx: &RetrievalContext<'_>) -> Result<LaneOutput> {
        let mut eligible: Vec<(usize, &str, f32)> = ctx
            .vectors
            .iter()
            .enumerate()
            .filter(|(_, hit)| hit.similarity.is_finite() && hit.similarity >= ctx.similarity_floor)
            .map(|(idx, hit)| (idx, hit.id.as_str(), hit.similarity.clamp(-1.0, 1.0)))
            .collect();
        // Order by descending similarity while preserving input rank on ties
        // (including the rank-only wrapper where every hit has similarity 1.0).
        eligible.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.0.cmp(&b.0)));

        let mut validated = Vec::new();
        let mut seen = HashSet::new();
        for (_, id, similarity) in eligible {
            if !seen.insert(id) {
                continue;
            }
            if seen.len() > 24 {
                break;
            }
            let Some(row) = by_id(ctx.scope.db, id)? else {
                continue;
            };
            if row.state != "active"
                || row.privacy > ctx.scope.ceiling
                || !matches!(
                    row.kind.as_str(),
                    "episode" | "fact" | "experience" | "insight"
                )
                || !ctx
                    .scope
                    .current(&row.kind, &row.slot)?
                    .is_some_and(|head| head.id == id)
            {
                continue;
            }
            validated.push(ScoredVector {
                record: row,
                similarity,
            });
        }
        Ok(LaneOutput::Vector(validated))
    }
}

impl Retriever for RecentRetriever {
    fn lane(&self) -> Lane {
        Lane::Recent
    }

    fn retrieve(&self, ctx: &RetrievalContext<'_>) -> Result<LaneOutput> {
        let scope = ctx.scope;
        let groups = cached_recent(scope, || {
            let sql = format!(
                "{},
            recent AS (SELECT *,row_number() OVER(PARTITION BY kind ORDER BY seq DESC) AS pos FROM visible
               WHERE kind IN ('soul','user','active','care'))
            SELECT * FROM recent WHERE pos<=40 ORDER BY seq DESC",
                non_summary_projection(scope.db)?
            );
            let mut groups: HashMap<String, Vec<Record>> = HashMap::new();
            let mut stmt = scope.db.prepare_cached(&sql)?;
            for result in
                stmt.query_map((scope.ceiling, scope.at, scope.exclude), Record::from_row)?
            {
                let row = result?;
                groups.entry(row.kind.clone()).or_default().push(row);
            }
            Ok(groups)
        })?;
        Ok(LaneOutput::Recent(groups))
    }
}

impl Retriever for ProfileRetriever {
    fn lane(&self) -> Lane {
        Lane::Profile
    }

    fn retrieve(&self, ctx: &RetrievalContext<'_>) -> Result<LaneOutput> {
        if ctx.expression.is_empty() {
            return Ok(LaneOutput::Profile(Vec::new()));
        }
        let sql = format!(
            "{} SELECT m.* FROM memory_search s CROSS JOIN visible m ON m.seq=s.rowid
            WHERE memory_search MATCH ?4 AND m.kind='user' ORDER BY rank,m.seq DESC LIMIT 32",
            user_projection()
        );
        let rows = ctx
            .scope
            .db
            .prepare_cached(&sql)?
            .query_map(
                (
                    ctx.scope.ceiling,
                    ctx.scope.at,
                    ctx.scope.exclude,
                    ctx.expression,
                ),
                Record::from_row,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(LaneOutput::Profile(rows))
    }
}
