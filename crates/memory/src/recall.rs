//! Assemble one model-facing packet from a single authorized read snapshot
//! through the modular retrieval pipeline.
use crate::{
    arguments as args,
    codes::Codes,
    heat::{self, HeatRanker, HeatStore},
    matching,
    originals::{self, Originals},
    packet::{Access, Packet},
    pipeline::{
        DEFAULT_SIMILARITY_FLOOR, DetailLevel, FilterContext, FusedCandidate, MmrFilter,
        PostFilter, RerankStage, Reranker, VectorHit, disclosure::memory_payload, temporal,
    },
    record::{Record, fetch_refs},
    search, topics,
    visibility::Scope,
};
use chrono::{Duration, SecondsFormat, Utc};
use evernook_storage::{
    Error, Ledger, Result, bounded_text, credential_signal, identifier, lexical::query_expression,
    now, timestamp,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

enum Snapshot {
    Packet(Value),
    Candidates(Vec<FusedCandidate>),
}

struct Request<'a> {
    query: &'a str,
    access: Access,
    exclude: Option<&'a str>,
    topic: Option<&'a str>,
    deep: bool,
    matched: bool,
    detail: DetailLevel,
    owner_full: bool,
    similarity_floor: Option<f32>,
    as_of: Option<String>,
}

impl<'a> Request<'a> {
    fn parse_owner(private: bool, data: &'a Value) -> Result<Self> {
        args::fields(
            data,
            &["query"],
            &[
                "budget",
                "deep",
                "exclude_evidence",
                "topic",
                "detail",
                "similarity_floor",
                "as_of",
            ],
        )?;
        let query = args::string(data, "query")?;
        bounded_text(query, 4096, true)?;
        let exclude = args::optional(data, "exclude_evidence")?;
        if let Some(id) = exclude {
            identifier(id)?;
        }
        let deep = args::boolean(data, "deep", false).map_err(|_| Error::from("invalid_budget"))?;
        let detail = DetailLevel::parse(data)?;
        let similarity_floor = match data.get("similarity_floor") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let floor = value
                    .as_f64()
                    .filter(|v| v.is_finite() && (-1.0..=1.0).contains(v))
                    .ok_or("invalid_similarity_floor")?;
                Some(floor as f32)
            }
        };
        let as_of = match data.get("as_of") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let raw = value.as_str().ok_or("invalid_timestamp")?;
                Some(timestamp(raw)?)
            }
        };
        let budget = data
            .get("budget")
            .map_or(Some(16384u64), Value::as_u64)
            .filter(|n| (512..=65536).contains(n))
            .ok_or("invalid_budget")? as usize;
        let topic = args::optional(data, "topic").map_err(|_| Error::from("invalid_topic"))?;
        if let Some(value) = topic {
            args::topic(value)?;
        }
        Ok(Self {
            query,
            access: Access {
                tier: i64::from(private),
                budget,
                egress: false,
            },
            exclude,
            topic,
            deep,
            matched: false,
            detail,
            owner_full: detail == DetailLevel::Full,
            similarity_floor,
            as_of,
        })
    }

    fn parse(db: &Connection, token: &str, data: &'a Value) -> Result<Self> {
        args::fields(
            data,
            &["query"],
            &[
                "budget",
                "deep",
                "egress",
                "remote_embedding",
                "remote_rerank",
                "exclude_evidence",
                "topic",
                "matched_profiles",
                "detail",
                "similarity_floor",
                "as_of",
            ],
        )?;
        let query = args::string(data, "query")?;
        bounded_text(query, 4096, true)?;
        let egress =
            args::boolean(data, "egress", true).map_err(|_| Error::from("unsafe_query"))?;
        if egress && credential_signal(query) {
            return Err("unsafe_query".into());
        }
        let remote = args::boolean(data, "remote_embedding", false)
            .map_err(|_| Error::from("invalid_remote_embedding"))?;
        if remote && !egress {
            return Err("invalid_remote_embedding".into());
        }
        let remote_rerank = args::boolean(data, "remote_rerank", false)
            .map_err(|_| Error::from("invalid_remote_rerank"))?;
        if remote_rerank && !egress {
            return Err("invalid_remote_rerank".into());
        }
        let matched = args::boolean(data, "matched_profiles", false)
            .map_err(|_| Error::from("invalid_matched_profiles"))?;
        let exclude = args::optional(data, "exclude_evidence")?;
        if let Some(id) = exclude {
            identifier(id)?;
        }
        let deep = args::boolean(data, "deep", false).map_err(|_| Error::from("invalid_budget"))?;
        let detail = DetailLevel::parse(data)?;
        let similarity_floor = match data.get("similarity_floor") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let floor = value
                    .as_f64()
                    .filter(|v| v.is_finite() && (-1.0..=1.0).contains(v))
                    .ok_or("invalid_similarity_floor")?;
                Some(floor as f32)
            }
        };
        let as_of = match data.get("as_of") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let raw = value.as_str().ok_or("invalid_timestamp")?;
                Some(timestamp(raw)?)
            }
        };
        let access = Access::read(db, token, data, 16384).map_err(|e| {
            if e.0 == "invalid_arguments" {
                "invalid_budget".into()
            } else {
                e
            }
        })?;
        let topic = args::optional(data, "topic").map_err(|_| Error::from("invalid_topic"))?;
        if let Some(value) = topic {
            args::topic(value)?;
        }
        Ok(Self {
            query,
            access,
            exclude,
            topic,
            deep,
            matched,
            detail,
            owner_full: false,
            similarity_floor,
            as_of,
        })
    }

    fn memory_refs(&self, scope: &Scope<'_>, keys: &[&str]) -> Result<HashMap<String, Vec<Value>>> {
        if !self.owner_full || keys.is_empty() {
            return fetch_refs(scope.db, keys);
        }
        // Only the owner's full CLI format carries source role and occurrence time.
        let mut stmt = scope.db.prepare_cached(
            "SELECT r.memory,e.id,r.start,r.end,e.role,e.occurred
             FROM refs r JOIN evidence e ON e.id=r.evidence
             WHERE r.memory IN (SELECT value FROM json_each(?1))
               AND e.hidden=0 AND e.privacy<=?2 AND e.id IS NOT ?3
             ORDER BY r.memory,e.occurred,e.id,r.start,r.end",
        )?;
        let mut rows = stmt.query((serde_json::to_string(keys)?, scope.ceiling, scope.exclude))?;
        let mut refs = HashMap::<String, Vec<Value>>::new();
        while let Some(row) = rows.next()? {
            refs.entry(row.get(0)?).or_default().push(json!({
                "id": row.get::<_, String>(1)?,
                "start": row.get::<_, i64>(2)?,
                "end": row.get::<_, i64>(3)?,
                "role": row.get::<_, String>(4)?,
                "occurred_at": row.get::<_, String>(5)?,
            }));
        }
        Ok(refs)
    }

    fn pack_memory(
        &self,
        packet: &mut Packet,
        layer: &'static str,
        row: &Record,
        sources: Vec<Value>,
        total: usize,
        limit: usize,
    ) {
        let Ok((mut payload, need_egress)) =
            memory_payload(layer, row, sources, self.detail, self.access.egress)
        else {
            packet.set_truncated(true);
            return;
        };
        if self.owner_full && layer == "memories" {
            // The local CLI reports the original ledger timestamp, whereas RPC
            // uses the decision time. Count all local fields in the packet budget.
            payload["known_at"] = json!(row.known);
            payload["topic"] = json!(row.topic);
            if row.kind == "fact" {
                payload["fact_key"] = json!(format!("fact:{}", row.id));
            }
            if row.expires.is_none() {
                payload.as_object_mut().unwrap().remove("expires_at");
            }
        }
        packet.add(layer, payload, total, limit, need_egress, 1);
    }

    fn add_records(
        &self,
        scope: &Scope<'_>,
        packet: &mut Packet,
        records: &[Record],
    ) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let keys: Vec<&str> = records.iter().map(|r| r.id.as_str()).collect();
        let refs = self.memory_refs(scope, &keys)?;
        for row in records {
            let sources = refs.get(&row.id).cloned().unwrap_or_default();
            self.pack_memory(
                packet,
                "memories",
                row,
                sources,
                self.access.budget,
                self.access.budget,
            );
        }
        Ok(())
    }

    fn preface(
        &self,
        scope: &Scope<'_>,
        packet: &mut Packet,
        expression: &str,
        exact: bool,
    ) -> Result<HashSet<String>> {
        let mut skipped = HashSet::new();
        let budget = self.access.budget;
        let total = if exact { budget - budget / 3 } else { budget };
        let mut groups = search::recent(scope)?;
        let mut layers: [(&'static str, usize, Vec<Record>); 4] = [
            ("soul", 3, groups.remove("soul").unwrap_or_default()),
            ("user", 4, groups.remove("user").unwrap_or_default()),
            ("active", 4, groups.remove("active").unwrap_or_default()),
            ("care", 8, groups.remove("care").unwrap_or_default()),
        ];
        // Both queries use the same visible projection and read snapshot.
        // The latest 40 can be empty only if there are no profile matches.
        if !layers[1].2.is_empty() {
            let hits = search::profiles(scope, expression)?;
            let rows = std::mem::take(&mut layers[1].2);
            (layers[1].2, skipped) = matching::select(scope, self.query, hits, rows, self.matched)?;
        }
        if !layers[3].2.is_empty() {
            let recent =
                (Utc::now() - Duration::days(2)).to_rfc3339_opts(SecondsFormat::Micros, false);
            layers[3].2.retain(|r| r.known >= recent);
            layers[3].2.truncate(3);
        }
        let keys: Vec<&str> = layers
            .iter()
            .flat_map(|(_, _, rows)| rows.iter().map(|r| r.id.as_str()))
            .collect();
        let refs = fetch_refs(scope.db, &keys)?;
        for (layer, portion, rows) in layers {
            for row in rows {
                let sources = refs.get(&row.id).cloned().unwrap_or_default();
                self.pack_memory(packet, layer, &row, sources, total, budget / portion);
            }
        }
        Ok(skipped)
    }

    fn run(
        &self,
        ledger: &Ledger,
        scope: &Scope<'_>,
        vectors: &[VectorHit],
        rerank: Option<&RerankStage>,
        heat_store: &HeatStore,
    ) -> Result<Snapshot> {
        let mut header = json!({
            "budget_unit": "utf8_bytes",
            "soul": [],
            "user": [],
            "active": [],
            "care": [],
            "memories": [],
            "evidence": [],
            "truncated": false,
            "retrieval": if vectors.is_empty() { "lexical" } else { "hybrid" }
        });
        if self.detail != DetailLevel::Full {
            header["detail"] = json!(self.detail.as_str());
        }
        if let Some(as_of) = &self.as_of {
            header["as_of"] = json!(as_of);
        }
        let mut packet = Packet::new(
            header,
            &["soul", "user", "active", "care", "memories", "evidence"],
        );
        let expression = query_expression(self.query, false);
        let codes = Codes::new(self.query, self.access.egress)?;
        codes.register(scope.db)?;
        let mut originals =
            Originals::new(self.query, &codes, self.access, self.matched, self.detail);
        let budget = self.access.budget;
        if let Some(topic) = self.topic {
            let rank = |deep| {
                topics::ranked(
                    scope,
                    topic,
                    self.query,
                    &expression,
                    &codes,
                    deep,
                    vectors,
                    self.similarity_floor,
                )
            };
            let mut records = rank(self.deep)?;
            // A code can occur only in a quoted source. Retry sparse local
            // searches on this same authorized snapshot, including zero hits.
            let fallback = self.owner_full && !self.deep && records.len() < 2;
            let source_only = fallback && records.is_empty();
            if fallback {
                records = rank(true)?;
            }
            packet.set_truncated(records.len() > 48);
            records.truncate(48);
            let keys: Vec<&str> = records.iter().map(|r| r.id.as_str()).collect();
            let refs_map = self.memory_refs(scope, &keys)?;
            let mut seen = HashSet::new();
            if self.owner_full
                && (fallback || self.deep)
                && !keys.is_empty()
                && !expression.is_empty()
            {
                let missing_code = !codes.all.is_empty()
                    && !records
                        .iter()
                        .any(|r| codes.find(&r.body, (0, usize::MAX)).is_some());
                if source_only || missing_code {
                    originals.first_topic_match(
                        scope,
                        &mut packet,
                        &keys,
                        &expression,
                        &mut seen,
                    )?;
                }
            }
            for row in records {
                let sources = refs_map.get(&row.id).cloned().unwrap_or_default();
                let topic_refs = (self.deep || fallback).then(|| sources.clone());
                self.pack_memory(&mut packet, "memories", &row, sources, budget, budget);
                if let Some(topic_refs) = topic_refs {
                    originals.topic(scope, &mut packet, &topic_refs, &mut seen)?;
                }
            }
            return Ok(Snapshot::Packet(packet.into_value()));
        }
        let anchor = temporal::ledger_local_anchor(
            scope.db,
            scope.fact_valid_at,
            scope.ceiling,
            scope.exclude,
        )?;
        let situated = originals::is_situated_cue(self.query);
        let route = temporal::route_query(self.query, &codes, anchor, situated);
        let exact = route.exact;
        let matching = search::lexical(scope, &expression, &codes)?;
        let skipped = self.preface(scope, &mut packet, &expression, exact)?;
        originals.profiles(packet.value(), skipped);
        originals.pins(scope, &mut packet)?;
        let raw = if exact && !expression.is_empty() {
            let hits = originals.candidates(scope, &expression, &matching.blocked_echoes)?;
            let limit = if !codes.all.is_empty() && matching.priority == 0 {
                budget
            } else {
                budget / 2
            };
            originals.add(&mut packet, &hits, true, budget, limit);
            Some(hits)
        } else {
            None
        };
        let floor = self.similarity_floor.unwrap_or(DEFAULT_SIMILARITY_FLOOR);
        // Installed hosts match profiles on every request. Only direct lookups
        // need protection from unrelated neighbours or same-window memories.
        let directed = self.matched
            && (exact
                || situated
                || re!(r"(?i)当前|现在|目前|现用|现行|最新|\b(?:current(?:ly)?|latest|now)\b")
                    .is_match(self.query));
        let (graph_hits, temporal_hits) = if directed {
            (Vec::new(), Vec::new())
        } else {
            (
                search::graph(scope, self.query)?,
                search::temporal(scope, self.query, route.temporal.as_ref())?,
            )
        };
        let fused = search::fuse_scored(
            scope,
            &matching.exact,
            &matching.lexical,
            vectors,
            &graph_hits,
            &temporal_hits,
            floor,
        )?;
        let (leading, trailing): (Vec<FusedCandidate>, Vec<FusedCandidate>) =
            fused.into_iter().partition(|c| c.exact);
        let mut can_pack_trailing = true;
        if !leading.is_empty() {
            let lead_records: Vec<Record> = leading.into_iter().map(|c| c.record).collect();
            self.add_records(scope, &mut packet, &lead_records)?;
            can_pack_trailing = !packet.layer("memories").is_empty();
        }
        let ranked_candidates = if can_pack_trailing {
            let filter_ctx = FilterContext {
                ledger,
                scope,
                remaining_budget: budget.saturating_sub(packet.bytes()),
                heat: heat_store,
            };
            let after_heat = HeatRanker.filter(&filter_ctx, trailing)?;
            let after_rerank = match rerank {
                Some(stage) => stage.filter(&filter_ctx, after_heat)?,
                None if after_heat.len() >= 2 && !self.query.trim().is_empty() => {
                    return Ok(Snapshot::Candidates(after_heat));
                }
                None => after_heat,
            };
            MmrFilter::default().filter(&filter_ctx, after_rerank)?
        } else {
            Vec::new()
        };
        let ranked: Vec<Record> = ranked_candidates.into_iter().map(|c| c.record).collect();
        let mut rest = ranked.as_slice();
        let mut supplemented = false;
        if !expression.is_empty()
            && !exact
            && let Some(newer) = originals.newer(scope, &matching.records)?
        {
            let split = ranked
                .iter()
                .rposition(|r| r.kind == "fact")
                .map_or(0, |i| i + 1);
            self.add_records(scope, &mut packet, &ranked[..split])?;
            rest = &ranked[split..];
            let count = packet.layer("evidence").len();
            let total = if self.deep {
                budget
            } else {
                budget.min(packet.bytes() + 1024)
            };
            originals.add(&mut packet, &[newer], false, total, total);
            supplemented = packet.layer("evidence").len() > count;
        }
        self.add_records(scope, &mut packet, rest)?;
        let sparse = packet.layer("memories").len() < 2 && (!supplemented || ranked.len() < 2);
        if !expression.is_empty()
            && (self.deep || sparse || (exact && packet.layer("evidence").is_empty()))
        {
            let hits = match raw {
                Some(rows) => rows,
                None => originals.candidates(scope, &expression, &matching.blocked_echoes)?,
            };
            originals.add(&mut packet, &hits, false, budget, budget);
        }
        if self.detail != DetailLevel::Index
            && !exact
            && !self.deep
            && matching.records.is_empty()
            && vectors.is_empty()
            && graph_hits.is_empty()
            && temporal_hits.is_empty()
        {
            originals.situated(scope, &mut packet)?;
        }
        originals.filter(scope, &mut packet)?;
        if self.detail != DetailLevel::Index && self.access.egress && !self.deep {
            originals.history_hint(scope, &mut packet)?;
        }
        // Navigation never steals space from current facts or their sources.
        packet.insert_layer("topic_index");
        if packet.bytes() >= self.access.budget {
            packet.remove_empty_layer("topic_index");
        } else {
            for row in topics::index(scope, false, self.access.egress)? {
                if !packet.try_push_raw("topic_index", row, self.access.budget) {
                    break;
                }
            }
        }
        Ok(Snapshot::Packet(packet.into_value()))
    }
}

/// Validate credentials and disclosure policy before requesting any embeddings.
/// Retrieval revalidates the request after any external work.
pub fn validate_context(ledger: &Ledger, token: &str, args: &Value) -> Result<i64> {
    ledger.read(|db| Ok(Request::parse(db, token, args)?.access.tier))
}

/// Scored hybrid recall through the modular retrieval pipeline with an optional
/// synchronous [`Reranker`].
pub fn context_with_reranker(
    ledger: &Ledger,
    token: &str,
    args: &Value,
    hits: &[VectorHit],
    reranker: &dyn Reranker,
) -> Result<Value> {
    retrieve(ledger, token, args, hits, Some(reranker))
}

fn retrieve(
    ledger: &Ledger,
    token: &str,
    args: &Value,
    hits: &[VectorHit],
    reranker: Option<&dyn Reranker>,
) -> Result<Value> {
    let heat_store = heat::default_store();
    // Only model-backed requests with enough candidates need a second read.
    // Release the pooled reader before any model callback (including grant
    // checks) and revalidate authorization and visibility even on fallback.
    let mut stage = reranker.is_none().then(RerankStage::default);
    let packet = loop {
        let snapshot = ledger.read(|db| {
            let request = Request::parse(db, token, args)?;
            let at = now();
            let fact_valid_at = request.as_of.as_deref().unwrap_or(&at);
            let scope =
                Scope::new_as_of(db, &at, fact_valid_at, request.access.tier, request.exclude);
            request.run(ledger, &scope, hits, stage.as_ref(), heat_store)
        })?;
        match snapshot {
            Snapshot::Packet(packet) => break packet,
            Snapshot::Candidates(candidates) => {
                stage = Some(RerankStage::score(
                    reranker.ok_or("invalid_arguments")?,
                    args::string(args, "query")?,
                    candidates,
                )?);
            }
        }
    };
    if args["topic"].is_null() && args["as_of"].is_null() {
        heat::remember(ledger, &packet);
    }
    Ok(packet)
}

/// Scored hybrid recall using weighted RRF, similarity-floor filtering, ACT-R
/// activation, MMR near-duplicate suppression, and progressive disclosure.
pub fn context_scored(
    ledger: &Ledger,
    token: &str,
    args: &Value,
    hits: &[VectorHit],
) -> Result<Value> {
    retrieve(ledger, token, args, hits, None)
}

/// Read-only local recall for the trusted owner CLI without requiring a paired
/// `clients` token. Runs the full retrieval pipeline (lexical, exact codes,
/// 2-hop entity graph PPR, temporal intent routing, `as_of`, and `detail`).
pub fn owner_context(ledger: &Ledger, private: bool, args: &Value) -> Result<Value> {
    let request = Request::parse_owner(private, args)?;
    let heat_store = heat::default_store();
    let stage = RerankStage::default();
    let snapshot = ledger.read(|db| {
        let at = now();
        let fact_valid_at = request.as_of.as_deref().unwrap_or(&at);
        let scope = Scope::new_as_of(db, &at, fact_valid_at, request.access.tier, request.exclude);
        request.run(ledger, &scope, &[], Some(&stage), heat_store)
    })?;
    match snapshot {
        Snapshot::Packet(packet) => Ok(packet),
        Snapshot::Candidates(_) => Err("invalid_response".into()),
    }
}

/// Backward-compatible rank-only wrapper around [`context_scored`].
pub fn context(ledger: &Ledger, token: &str, args: &Value, vector_ids: &[String]) -> Result<Value> {
    let hits: Vec<VectorHit> = vector_ids
        .iter()
        .map(|id| VectorHit {
            id: id.clone(),
            similarity: 1.0,
        })
        .collect();
    context_scored(ledger, token, args, &hits)
}
