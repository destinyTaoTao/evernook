//! In-process embedded EverNook facade directly over [`Ledger`] and `evernook_memory`.
use crate::types::*;
use evernook_memory::{self as memory, VectorHit};
use evernook_storage::{DEFAULT_POOL_READERS, Ledger, Result};
use serde_json::{Map, Value, json};
use std::path::Path;

/// Direct in-process facade over an EverNook ledger without starting an HTTP listener.
///
/// Operations remain strictly scope-checked using paired tokens (just like REST/RPC),
/// while owner-only maintenance helpers (`owner_note`, `owner_decide`, `export_if_changed`,
/// `rebuild_graph`) are exposed explicitly as separate methods.
#[derive(Clone)]
pub struct EmbeddedEngine {
    ledger: Ledger,
}

impl EmbeddedEngine {
    pub fn create(root: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            ledger: Ledger::create(root)?,
        })
    }

    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            ledger: Ledger::open(root)?,
        })
    }

    pub fn open_pooled(root: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            ledger: Ledger::open_pooled(root, DEFAULT_POOL_READERS)?,
        })
    }

    pub fn from_ledger(ledger: Ledger) -> Self {
        Self { ledger }
    }

    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    pub fn pair(&self, entry: &str, scopes: &[&str]) -> Result<String> {
        self.ledger.pair(entry, scopes)
    }

    pub fn recall(&self, token: &str, req: &RecallRequest) -> Result<RecallResponse> {
        let args = serde_json::to_value(req)?;
        let raw = memory::context(&self.ledger, token, &args, &[])?;
        Ok(serde_json::from_value(raw)?)
    }

    pub fn recall_scored(
        &self,
        token: &str,
        req: &RecallRequest,
        hits: &[VectorHit],
    ) -> Result<RecallResponse> {
        let args = serde_json::to_value(req)?;
        let raw = memory::context_scored(&self.ledger, token, &args, hits)?;
        Ok(serde_json::from_value(raw)?)
    }

    pub fn map(&self, token: &str, budget: Option<usize>) -> Result<MemoryMapResponse> {
        let mut args = json!({"egress": true});
        if let Some(b) = budget {
            args["budget"] = json!(b);
        }
        let raw = memory::rpc(&self.ledger, token, "memory_map", &args)?;
        Ok(serde_json::from_value(raw)?)
    }

    pub fn topic(&self, token: &str, query: &TopicQuery) -> Result<TopicResponse> {
        let args = serde_json::to_value(query)?;
        let raw = memory::rpc(&self.ledger, token, "read_topic", &args)?;
        Ok(serde_json::from_value(raw)?)
    }

    pub fn fact(&self, token: &str, query: &FactQuery) -> Result<FactResponse> {
        let args = serde_json::to_value(query)?;
        let raw = memory::rpc(&self.ledger, token, "read_fact", &args)?;
        Ok(serde_json::from_value(raw)?)
    }

    pub fn read_items(&self, token: &str, req: &ReadItemsRequest) -> Result<ReadItemsResponse> {
        let args = serde_json::to_value(req)?;
        let raw = memory::read_items(&self.ledger, token, &args)?;
        Ok(serde_json::from_value(raw)?)
    }

    /// Pass the RFC 3339 `as_of` returned by recall to read the same fact versions.
    /// Permissions, sources and non-fact items are always checked at read time.
    pub fn read_items_at(
        &self,
        token: &str,
        req: &ReadItemsRequest,
        as_of: &str,
    ) -> Result<ReadItemsResponse> {
        let raw = memory::read_items(&self.ledger, token, &req.at_args(as_of)?)?;
        Ok(serde_json::from_value(raw)?)
    }

    pub fn entity(&self, token: &str, query: &EntityQuery) -> Result<EntityResponse> {
        let args = entity_query_args(
            &query.target,
            query.kind.as_deref(),
            query.budget,
            query.egress,
            query.exclude_evidence.as_deref(),
            None,
            None,
            None,
        );
        let raw = memory::rpc(&self.ledger, token, "entity", &args)?;
        Ok(serde_json::from_value(raw)?)
    }

    pub fn entity_timeline(
        &self,
        token: &str,
        query: &EntityTimelineQuery,
    ) -> Result<EntityTimelineResponse> {
        let args = entity_query_args(
            &query.target,
            query.kind.as_deref(),
            query.budget,
            query.egress,
            query.exclude_evidence.as_deref(),
            query.valid_at.as_deref(),
            query.known_at.as_deref(),
            query.include_historical,
        );
        let raw = memory::rpc(&self.ledger, token, "entity_timeline", &args)?;
        Ok(serde_json::from_value(raw)?)
    }

    pub fn capture_turn(&self, token: &str, req: &TurnRequest) -> Result<TurnReceipt> {
        let args = serde_json::to_value(req)?;
        let raw = self.ledger.rpc(token, "capture.turn", &args)?;
        Ok(serde_json::from_value(raw)?)
    }

    pub fn capture_evidence(&self, token: &str, req: &EvidenceRequest) -> Result<EvidenceReceipt> {
        let args = serde_json::to_value(req)?;
        let raw = self.ledger.rpc(token, "capture", &args)?;
        Ok(serde_json::from_value(raw)?)
    }

    pub fn get_evidence(&self, token: &str, id: &str) -> Result<EvidenceRecord> {
        let raw = self
            .ledger
            .rpc(token, "evidence", &json!({"evidence": id}))?;
        Ok(serde_json::from_value(raw)?)
    }

    pub fn list_proposals(&self, token: &str) -> Result<Vec<Value>> {
        let raw = memory::rpc(&self.ledger, token, "proposal.list", &json!({}))?;
        Ok(serde_json::from_value(raw)?)
    }

    pub fn decide_proposal(
        &self,
        token: &str,
        memory_id: &str,
        req: &ProposalDecisionRequest,
    ) -> Result<ProposalDecisionResponse> {
        memory::rpc(
            &self.ledger,
            token,
            "proposal.decide",
            &json!({
                "memory_id": memory_id,
                "approval_id": req.approval_id,
                "accept": req.accept,
            }),
        )?;
        Ok(ProposalDecisionResponse {
            decided: true,
            memory_id: memory_id.to_owned(),
            accept: req.accept,
        })
    }

    pub fn catalog(&self, token: &str, req: &CatalogQuery) -> Result<CatalogPage> {
        let raw = memory::rpc(&self.ledger, token, "browse", &serde_json::to_value(req)?)?;
        Ok(serde_json::from_value(raw)?)
    }

    pub fn catalog_detail(&self, token: &str, req: &CatalogDetail) -> Result<Value> {
        let raw = memory::rpc(&self.ledger, token, "browse", &serde_json::to_value(req)?)?;
        Ok(raw)
    }

    pub fn changes(
        &self,
        token: &str,
        cursor: Option<&str>,
        limit: Option<i64>,
    ) -> Result<ChangesResponse> {
        let mut args = json!({"resource": "changes"});
        if let Some(c) = cursor {
            args["cursor"] = json!(c);
        }
        if let Some(l) = limit {
            args["limit"] = json!(l);
        }
        let raw = memory::rpc(&self.ledger, token, "browse", &args)?;
        Ok(serde_json::from_value(raw)?)
    }

    /// Owner-only helper: save a Normal or Private local note (`@notes`).
    pub fn owner_note(&self, text: &str, privacy: &str) -> Result<Value> {
        memory::owner(
            &self.ledger,
            "note",
            &json!({"text": text, "privacy": privacy}),
        )
    }

    /// Owner-only helper: approve or reject a pending proposal directly.
    pub fn owner_decide(&self, memory_id: &str, accept: bool) -> Result<Value> {
        memory::owner(
            &self.ledger,
            "owner_decide",
            &json!({"id": memory_id, "accept": accept}),
        )
    }

    /// Owner-only helper: export Normal Markdown views if the ledger changed.
    pub fn export_if_changed(&self) -> Result<bool> {
        memory::export_if_changed(&self.ledger)
    }

    /// Owner-only helper: rebuild derived entity/link graph indexes (`rebuild_graph`).
    pub fn rebuild_graph(&self) -> Result<Value> {
        memory::owner(&self.ledger, "rebuild_graph", &json!({}))
    }
}

fn is_entity_id(s: &str) -> bool {
    let Some(hex_part) = s.strip_prefix("ent:") else {
        return false;
    };
    hex_part.len() == 24
        && hex_part
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[allow(clippy::too_many_arguments)]
fn entity_query_args(
    target: &str,
    kind: Option<&str>,
    budget: Option<usize>,
    egress: Option<bool>,
    exclude_evidence: Option<&str>,
    valid_at: Option<&str>,
    known_at: Option<&str>,
    include_historical: Option<bool>,
) -> Value {
    let mut map = Map::new();
    if is_entity_id(target) {
        map.insert("id".into(), Value::String(target.to_owned()));
    } else {
        map.insert("name".into(), Value::String(target.to_owned()));
    }
    if let Some(v) = kind {
        map.insert("kind".into(), Value::String(v.to_owned()));
    }
    if let Some(v) = budget {
        map.insert("budget".into(), json!(v));
    }
    if let Some(v) = egress {
        map.insert("egress".into(), Value::Bool(v));
    }
    if let Some(v) = exclude_evidence {
        map.insert("exclude_evidence".into(), Value::String(v.to_owned()));
    }
    if let Some(v) = valid_at {
        map.insert("valid_at".into(), Value::String(v.to_owned()));
    }
    if let Some(v) = known_at {
        map.insert("known_at".into(), Value::String(v.to_owned()));
    }
    if let Some(v) = include_historical {
        map.insert("include_historical".into(), Value::Bool(v));
    }
    Value::Object(map)
}
