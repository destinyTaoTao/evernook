//! Evidence-backed memories, review and retrieval on the owner's ledger.

mod prompt;
pub use prompt::{
    compact_context, fact_key, is_fact_key, map_markdown, render_fact_markdown,
    render_recall_markdown, topic_markdown,
};

pub const TOPICS: &[&str] = &[
    "工作项目",
    "软件开发",
    "学习研究",
    "日常生活",
    "个人兴趣",
    "助理设定",
    "沟通偏好",
    "待办事项",
    "共同经历",
    "事实资料",
    "经验方法",
];

macro_rules! re {
    ($pattern:expr) => {{
        static RE: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new($pattern).unwrap());
        &*RE
    }};
}

mod text;
pub use text::{
    conflicting_code_subject, draft_codes, han_bigrams, object_query, prior_codes, quoted_codes,
    redact_for_egress, source_span,
};
pub const MAX_BASIS: usize = 96;
mod admission;
mod changes;
pub use changes::checkpoint;
mod arguments;
mod catalog;
mod citations;
mod codes;
mod dashboard;
mod decision;
mod desktop;
pub mod entities;
pub use dashboard::{dashboard, dashboard_in};
pub use entities::{
    EntityExtractor, ExtractedEdge, ExtractedEntity, Extraction, NoopEntityExtractor, entity,
    entity_timeline, rebuild_graph, rebuild_graph_with,
};
mod graph;
mod heat;
mod matching;
mod merge;
mod notes;
mod originals;
pub use originals::history::previous_request;
mod packet;
pub mod pipeline;
mod projection;
mod proposal;
mod recall;
mod record;
mod search;
mod topics;
mod views;
mod visibility;
pub use heat::{HeatStore, flush_heat};
pub use pipeline::{
    DEFAULT_RRF_K, DEFAULT_SIMILARITY_FLOOR, DetailLevel, NoopReranker, QueryIntent, QueryRoute,
    RerankDoc, Reranker, TemporalWindow, VectorHit, parse_temporal_window, read_items,
};
pub use recall::{context, context_scored, context_with_reranker, owner_context, validate_context};
pub use views::export_if_changed;

pub use projection::{current_kind, history_candidates, invalidate_read_cache, projection};
pub use proposal::propose;
pub use visibility::{current, effective_facts_sql, fact_at, fact_heads, readable};

use evernook_storage::{Ledger, Result};
use serde_json::Value;

/// RPC is credential-scoped. No local mutation operations are reachable here.
pub fn rpc(ledger: &Ledger, token: &str, op: &str, args: &Value) -> Result<Value> {
    match op {
        "browse" => ledger.read(|db| catalog::remote(db, token, args)),
        "proposal.list" => {
            arguments::fields(args, &[], &[])?;
            ledger.read(|db| decision::list(db, token))
        }
        "proposal.decide" => ledger.write(|db| decision::remote(db, token, args)),
        "memory_map" => ledger.read(|db| topics::map(db, token, args)),
        "read_topic" => ledger.read(|db| topics::read(db, token, args)),
        "context" => context(ledger, token, args, &[]),
        "read_items" => ledger.read(|db| pipeline::disclosure::read_items_in(db, token, args)),
        "entity" => ledger.read(|db| entities::query::read_entity_in(db, token, args)),
        "entity_timeline" => ledger.read(|db| entities::query::entity_timeline_in(db, token, args)),
        "fact" => ledger.read(|db| packet::local_fact(db, token, args)),
        "read_fact" => ledger.read(|db| packet::read_fact(db, token, args)),
        _ => Err("unknown_operation".into()),
    }
}

/// Trusted desktop/terminal entry. The desktop command allowlist must use
/// "decide" (Normal) and never forward "owner_decide" (also Private).
pub fn owner(ledger: &Ledger, op: &str, args: &Value) -> Result<Value> {
    match op {
        "flush_heat" => {
            arguments::fields(args, &[], &[])?;
            flush_heat(ledger)?;
            Ok(Value::Null)
        }
        "originals" | "original" => ledger.read(|db| catalog::local(db, op, args)),
        "review" => ledger.read(|db| desktop::review(db, args)),
        "inspect" => ledger.read(|db| desktop::inspect(db, args)),
        "export" => views::export(ledger, args),
        "import" => views::import(ledger, args),
        "rebuild_graph" => {
            arguments::fields(args, &[], &[])?;
            entities::rebuild_graph(ledger)
        }
        "revise" => ledger.write(|db| desktop::revise(db, args)),
        "withdraw" => ledger.write(|db| desktop::withdraw(db, args)),
        "note" => ledger.write(|db| notes::save(db, args)),
        "pending_ids" => ledger.read(decision::pending),
        "proposal" => ledger.read(|db| decision::inspect_pending(db, arguments::key(args, "id")?)),
        "owner_decide" | "decide" => {
            ledger.write(|db| decision::local(db, args, i64::from(op == "owner_decide")))
        }
        _ => Err("invalid_request".into()),
    }
}
