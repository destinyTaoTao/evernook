//! Assemble one model-facing packet from a single authorized read snapshot.
use crate::{
    arguments as args,
    codes::Codes,
    heat, matching,
    originals::Originals,
    packet::{Access, Packet},
    record::{Record, fetch_refs, items},
    search, topics,
    visibility::Scope,
};
use chrono::{Duration, SecondsFormat, Utc};
use evernook_storage::{
    Error, Ledger, Result, bounded_text, credential_signal, identifier,
    lexical::{normalize, query_expression},
    now,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::HashSet;

struct Request<'a> {
    query: &'a str,
    access: Access,
    exclude: Option<&'a str>,
    topic: Option<&'a str>,
    deep: bool,
    matched: bool,
}

impl<'a> Request<'a> {
    fn parse(db: &Connection, token: &str, data: &'a Value) -> Result<Self> {
        args::fields(
            data,
            &["query"],
            &[
                "budget",
                "deep",
                "egress",
                "remote_embedding",
                "exclude_evidence",
                "topic",
                "matched_profiles",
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
        let matched = args::boolean(data, "matched_profiles", false)
            .map_err(|_| Error::from("invalid_matched_profiles"))?;
        let exclude = args::optional(data, "exclude_evidence")?;
        if let Some(id) = exclude {
            identifier(id)?;
        }
        let deep = args::boolean(data, "deep", false).map_err(|_| Error::from("invalid_budget"))?;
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
        })
    }

    fn add_records(
        &self,
        scope: &Scope<'_>,
        packet: &mut Packet,
        records: &[Record],
    ) -> Result<()> {
        for item in items(scope.db, records)? {
            packet.add(
                "memories",
                item,
                self.access.budget,
                self.access.budget,
                self.access.egress,
                1,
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
                let item = row.item_with_sources(refs.get(&row.id).cloned().unwrap_or_default());
                packet.add(layer, item, total, budget / portion, self.access.egress, 1);
            }
        }
        Ok(skipped)
    }

    fn run(&self, ledger: &Ledger, scope: &Scope<'_>, vectors: &[String]) -> Result<Value> {
        let mut packet = Packet::new(
            json!({"budget_unit":"utf8_bytes","soul":[],"user":[],"active":[],"care":[],
                "memories":[],"evidence":[],"truncated":false,"retrieval":if vectors.is_empty(){"lexical"}else{"hybrid"}}),
            &["soul", "user", "active", "care", "memories", "evidence"],
        );
        let expression = query_expression(self.query, false);
        let codes = Codes::new(self.query, self.access.egress)?;
        codes.register(scope.db)?;
        let mut originals = Originals::new(self.query, &codes, self.access, self.matched);
        let budget = self.access.budget;
        if let Some(topic) = self.topic {
            let mut records = topics::ranked(
                scope,
                topic,
                self.query,
                &expression,
                &codes,
                self.deep,
                vectors,
            )?;
            packet.set_truncated(records.len() > 48);
            records.truncate(48);
            let mut seen = HashSet::new();
            for item in items(scope.db, &records)? {
                let refs = if self.deep {
                    item["sources"].as_array().cloned().unwrap_or_default()
                } else {
                    Vec::new()
                };
                packet.add("memories", item, budget, budget, self.access.egress, 1);
                if self.deep {
                    originals.topic(scope, &mut packet, &refs, &mut seen)?;
                }
            }
            return Ok(packet.into_value());
        }
        let exact=!codes.all.is_empty()||re!(r"编号|原话|逐字|原文|金额|预算|日期|几号|多少钱|\b(?:serial|identifier|verbatim|amount|date|budget)\b")
            .is_match(&normalize(self.query));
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
        let mut mixed = search::fuse(scope, &matching.records, vectors)?;
        if matching.priority > 0 {
            let leading = &matching.records[..matching.priority];
            self.add_records(scope, &mut packet, leading)?;
            let shown = !packet.layer("memories").is_empty();
            mixed.retain(|row| shown && !leading.iter().any(|m| m.id == row.id));
        }
        let ranked = heat::rank(ledger, scope.db, mixed)?;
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
        if !exact && !self.deep && matching.records.is_empty() && vectors.is_empty() {
            originals.situated(scope, &mut packet)?;
        }
        originals.filter(scope, &mut packet)?;
        if self.access.egress && !self.deep {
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
        Ok(packet.into_value())
    }
}

/// Validate credentials and disclosure policy before requesting any embeddings.
/// Retrieval revalidates the request after any external work.
pub fn validate_context(ledger: &Ledger, token: &str, args: &Value) -> Result<i64> {
    ledger.read(|db| Ok(Request::parse(db, token, args)?.access.tier))
}

pub fn context(ledger: &Ledger, token: &str, args: &Value, vector_ids: &[String]) -> Result<Value> {
    let packet = ledger.read(|db| {
        let request = Request::parse(db, token, args)?;
        let at = now();
        let scope = Scope::new(db, &at, request.access.tier, request.exclude);
        request.run(ledger, &scope, vector_ids)
    })?;
    if args["topic"].is_null() {
        heat::remember(ledger, &packet);
    }
    Ok(packet)
}
