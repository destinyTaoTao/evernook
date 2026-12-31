//! Typed request and response DTOs for EverNook REST v1 and embedded engine operations.
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Progressive disclosure depth for [`RecallRequest`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DetailLevel {
    Index,
    Summary,
    #[default]
    Full,
}

/// Service health and authenticated caller scope summary (`GET /v1/health`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
    pub entry: String,
    pub scopes: Vec<String>,
}

/// Request payload for `POST /v1/recall` (`context` op).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RecallRequest {
    pub query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deep: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub egress: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_embedding: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude_evidence: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_profiles: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<DetailLevel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub similarity_floor: Option<f32>,
}

impl RecallRequest {
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            ..Self::default()
        }
    }

    pub fn topic(mut self, topic: impl Into<String>) -> Self {
        self.topic = Some(topic.into());
        self
    }

    pub fn deep(mut self, deep: bool) -> Self {
        self.deep = Some(deep);
        self
    }

    pub fn budget(mut self, budget: usize) -> Self {
        self.budget = Some(budget);
        self
    }

    pub fn detail(mut self, detail: DetailLevel) -> Self {
        self.detail = Some(detail);
        self
    }

    pub fn as_of(mut self, timestamp: impl Into<String>) -> Self {
        self.as_of = Some(timestamp.into());
        self
    }
}

/// Recall packet returned by `POST /v1/recall`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RecallResponse {
    #[serde(default)]
    pub budget_unit: String,
    #[serde(default)]
    pub soul: Vec<Value>,
    #[serde(default)]
    pub user: Vec<Value>,
    #[serde(default)]
    pub active: Vec<Value>,
    #[serde(default)]
    pub care: Vec<Value>,
    #[serde(default)]
    pub memories: Vec<Value>,
    #[serde(default)]
    pub evidence: Vec<Value>,
    #[serde(default)]
    pub topic_index: Vec<TopicSummary>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub retrieval: String,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub as_of: Option<String>,
}

/// Summary entry in `GET /v1/map` and `RecallResponse::topic_index`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TopicSummary {
    pub topic: String,
    pub count: u64,
    pub updated_at: String,
    #[serde(default)]
    pub overview: Option<String>,
}

/// Response for `GET /v1/map`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MemoryMapResponse {
    #[serde(default)]
    pub topic_index: Vec<TopicSummary>,
    #[serde(default)]
    pub truncated: bool,
}

/// Query options for `GET /v1/topics/{topic}`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TopicQuery {
    pub topic: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub egress: Option<bool>,
}

impl TopicQuery {
    pub fn new(topic: impl Into<String>) -> Self {
        Self {
            topic: topic.into(),
            ..Self::default()
        }
    }
}

/// Response for `GET /v1/topics/{topic}`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TopicResponse {
    #[serde(default)]
    pub topic: String,
    #[serde(default)]
    pub items: Vec<Value>,
    #[serde(default)]
    pub quotes: Vec<Value>,
    #[serde(default)]
    pub truncated: bool,
}

/// Query options for `GET /v1/facts/{slot}`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FactQuery {
    pub slot: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_for: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude_evidence: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_quotes: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub egress: Option<bool>,
}

impl FactQuery {
    pub fn new(slot: impl Into<String>) -> Self {
        Self {
            slot: slot.into(),
            ..Self::default()
        }
    }

    pub fn previous(mut self, previous: bool) -> Self {
        self.previous = Some(previous);
        self
    }

    pub fn include_quotes(mut self, include_quotes: bool) -> Self {
        self.include_quotes = Some(include_quotes);
        self
    }
}

/// Verbatim source quote attached to a fact or batch item read.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Quote {
    pub id: String,
    pub role: String,
    pub occurred_at: String,
    pub start: usize,
    pub end: usize,
    pub text: String,
}

/// Response for `GET /v1/facts/{slot}`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FactResponse {
    #[serde(default)]
    pub fact: Option<Value>,
    #[serde(default)]
    pub quotes: Vec<Quote>,
    #[serde(default)]
    pub truncated: bool,
}

/// Request payload for `POST /v1/items` (`read_items` op).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ReadItemsRequest {
    pub ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_quotes: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub egress: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude_evidence: Option<String>,
}

impl ReadItemsRequest {
    pub fn new(ids: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            ids: ids.into_iter().map(Into::into).collect(),
            ..Self::default()
        }
    }

    pub fn include_quotes(mut self, include_quotes: bool) -> Self {
        self.include_quotes = Some(include_quotes);
        self
    }

    pub(crate) fn at_args(&self, as_of: &str) -> serde_json::Result<Value> {
        let mut args = serde_json::to_value(self)?;
        args["as_of"] = Value::String(as_of.to_owned());
        Ok(args)
    }
}

/// Response for `POST /v1/items`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ReadItemsResponse {
    #[serde(default)]
    pub items: Vec<Value>,
    #[serde(default)]
    pub truncated: bool,
}

/// Query options for `GET /v1/entities/{entity}` (`entity` op).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EntityQuery {
    /// Canonical entity name, alias, or entity ID (`ent:<24 hex>`).
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub egress: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude_evidence: Option<String>,
}

impl EntityQuery {
    pub fn new(target: impl Into<String>) -> Self {
        Self {
            target: target.into(),
            ..Self::default()
        }
    }
}

/// Query options for `GET /v1/entities/{entity}/timeline` (`entity_timeline` op).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EntityTimelineQuery {
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_historical: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub egress: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude_evidence: Option<String>,
}

impl EntityTimelineQuery {
    pub fn new(target: impl Into<String>) -> Self {
        Self {
            target: target.into(),
            ..Self::default()
        }
    }
}

/// Response for `GET /v1/entities/{entity}`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EntityResponse {
    #[serde(default)]
    pub entities: Vec<Value>,
    #[serde(default)]
    pub truncated: bool,
}

/// Response for `GET /v1/entities/{entity}/timeline`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EntityTimelineResponse {
    #[serde(default)]
    pub entities: Vec<Value>,
    #[serde(default)]
    pub events: Vec<Value>,
    #[serde(default)]
    pub edges: Vec<Value>,
    #[serde(default)]
    pub truncated: bool,
}

/// Request payload for `POST /v1/turns` (`capture.turn`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TurnRequest {
    pub session: String,
    pub turn: String,
    pub user: String,
    pub assistant: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub privacy: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queued_at: Option<Value>,
}

impl TurnRequest {
    pub fn new(
        session: impl Into<String>,
        turn: impl Into<String>,
        user: impl Into<String>,
        assistant: impl Into<String>,
    ) -> Self {
        Self {
            session: session.into(),
            turn: turn.into(),
            user: user.into(),
            assistant: assistant.into(),
            branch: None,
            privacy: None,
            queued_at: None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TurnIds {
    pub user: String,
    pub assistant: String,
}

/// Response for `POST /v1/turns`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TurnReceipt {
    pub ids: TurnIds,
    pub created: bool,
}

/// Request payload for `POST /v1/evidence` (`capture`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EvidenceRequest {
    pub session: String,
    pub source: String,
    pub role: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub occurred_at: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub privacy: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt_details: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approve: Option<bool>,
}

impl EvidenceRequest {
    pub fn user(
        session: impl Into<String>,
        source: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        Self {
            session: session.into(),
            source: source.into(),
            role: "user".into(),
            text: text.into(),
            occurred_at: None,
            branch: None,
            privacy: None,
            stream: None,
            receipt_details: Some(true),
            proposal: None,
            approve: None,
        }
    }
}

/// Receipt returned by `POST /v1/evidence`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EvidenceReceipt {
    pub id: String,
    pub saved: bool,
    #[serde(default)]
    pub created: Option<bool>,
    #[serde(default)]
    pub normal_visible: Option<bool>,
}

/// Evidence record returned by `GET /v1/evidence/{id}`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EvidenceRecord {
    pub id: String,
    pub entry: String,
    pub session: String,
    pub branch: String,
    pub source: String,
    pub role: String,
    pub occurred: String,
    pub recorded: String,
    pub privacy: i64,
    pub text: String,
}

/// Decision body for `POST /v1/proposals/{id}/decision`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProposalDecisionRequest {
    pub approval_id: String,
    pub accept: bool,
}

/// Response for `POST /v1/proposals/{id}/decision`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProposalDecisionResponse {
    pub decided: bool,
    pub memory_id: String,
    pub accept: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogResource {
    Sessions,
    Evidence,
    Memories,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogQuery {
    pub resource: CatalogResource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

impl CatalogQuery {
    pub fn new(resource: CatalogResource) -> Self {
        Self {
            resource,
            cursor: None,
            limit: None,
            state: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogPage {
    pub items: Vec<Value>,
    pub total: u64,
    /// Only use this cursor for the next page of the same query.
    pub next_cursor: Option<String>,
    /// Pass the first page's checkpoint to changes() after completing the scan.
    pub checkpoint: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "resource", rename_all = "snake_case")]
pub enum CatalogDetail {
    EvidenceDetail { id: String },
    MemoryDetail { id: String },
}

/// Change feed page returned by `GET /v1/changes`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ChangesResponse {
    #[serde(default)]
    pub items: Vec<Value>,
    #[serde(default)]
    pub next_cursor: String,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub refresh_memories: bool,
}
