//! Modular retrieval pipeline: multi-lane retrievers, weighted RRF fusion,
//! optional async-free reranking, token-Jaccard MMR diversity, and progressive
//! disclosure (L0 index / L1 summary / L2 full + batch `read_items`).
pub(crate) mod disclosure;
pub(crate) mod fusion;
pub(crate) mod mmr;
pub(crate) mod retriever;
pub(crate) mod temporal;

use crate::{codes::Codes, heat::HeatStore, record::Record, visibility::Scope};
use evernook_storage::Result;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

pub use disclosure::{DetailLevel, read_items};
pub use fusion::{DEFAULT_RRF_K, DEFAULT_SIMILARITY_FLOOR, WeightedRrfFusion};
pub use mmr::{MmrFilter, token_jaccard};
pub use temporal::{QueryIntent, QueryRoute, TemporalWindow, parse_temporal_window};

/// One semantic-index candidate paired with its cosine similarity in `[-1.0, 1.0]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VectorHit {
    pub id: String,
    pub similarity: f32,
}

/// Lightweight view of an already-authorized candidate passed to a [`Reranker`].
#[derive(Clone, Debug)]
pub struct RerankDoc<'a> {
    pub id: &'a str,
    pub kind: &'a str,
    pub text: &'a str,
    pub score: f64,
}

/// Optional synchronous reranker over already-authorized candidates.
/// Returning `Ok(None)` preserves the incoming ranking without error.
pub trait Reranker {
    fn rerank(&self, query: &str, docs: &[RerankDoc<'_>]) -> Result<Option<Vec<f32>>>;
}

/// Default zero-cost reranker that leaves candidate order untouched.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopReranker;

impl Reranker for NoopReranker {
    fn rerank(&self, _query: &str, _docs: &[RerankDoc<'_>]) -> Result<Option<Vec<f32>>> {
        Ok(None)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Lane {
    ExactCode,
    Lexical,
    Vector,
    Graph,
    Temporal,
    Recent,
    Profile,
}

#[derive(Clone, Debug)]
pub(crate) struct ScoredVector {
    pub record: Record,
    pub similarity: f32,
}

#[derive(Clone, Debug)]
pub(crate) struct ScoredGraph {
    pub record: Record,
    pub score: f64,
}

#[derive(Clone, Debug)]
pub(crate) struct ScoredTemporal {
    pub record: Record,
    pub score: f64,
}

#[derive(Clone, Debug)]
pub(crate) struct FusedCandidate {
    pub record: Record,
    pub score: f64,
    pub exact: bool,
}

pub(crate) struct RetrievalContext<'a> {
    pub scope: &'a Scope<'a>,
    pub query: &'a str,
    pub expression: &'a str,
    pub codes: &'a Codes,
    pub vectors: &'a [VectorHit],
    pub similarity_floor: f32,
    pub temporal: Option<&'a TemporalWindow>,
}

pub(crate) enum LaneOutput {
    ExactCode {
        records: Vec<Record>,
        blocked_echoes: HashSet<String>,
        saturated: bool,
    },
    Lexical(Vec<Record>),
    Vector(Vec<ScoredVector>),
    Graph(Vec<ScoredGraph>),
    Temporal(Vec<ScoredTemporal>),
    Recent(HashMap<String, Vec<Record>>),
    Profile(Vec<Record>),
}

pub(crate) trait Retriever {
    fn lane(&self) -> Lane;
    fn retrieve(&self, ctx: &RetrievalContext<'_>) -> Result<LaneOutput>;
}

pub(crate) fn run_retriever(
    retriever: &dyn Retriever,
    ctx: &RetrievalContext<'_>,
) -> Result<LaneOutput> {
    let out = retriever.retrieve(ctx)?;
    debug_assert_eq!(
        retriever.lane(),
        match &out {
            LaneOutput::ExactCode { .. } => Lane::ExactCode,
            LaneOutput::Lexical(_) => Lane::Lexical,
            LaneOutput::Vector(_) => Lane::Vector,
            LaneOutput::Graph(_) => Lane::Graph,
            LaneOutput::Temporal(_) => Lane::Temporal,
            LaneOutput::Recent(_) => Lane::Recent,
            LaneOutput::Profile(_) => Lane::Profile,
        }
    );
    Ok(out)
}

pub(crate) trait Fusion {
    fn fuse(
        &self,
        exact: &[Record],
        lexical: &[Record],
        vector: &[ScoredVector],
        graph: &[ScoredGraph],
        temporal: &[ScoredTemporal],
    ) -> Vec<FusedCandidate>;
}

pub(crate) struct FilterContext<'a> {
    pub ledger: &'a evernook_storage::Ledger,
    pub scope: &'a Scope<'a>,
    pub remaining_budget: usize,
    pub heat: &'a HeatStore,
}

pub(crate) trait PostFilter {
    fn filter(
        &self,
        ctx: &FilterContext<'_>,
        candidates: Vec<FusedCandidate>,
    ) -> Result<Vec<FusedCandidate>>;
}

#[derive(Default)]
pub(crate) struct RerankStage {
    candidates: Vec<FusedCandidate>,
    scores: Vec<f32>,
}

impl RerankStage {
    /// Called only after the snapshot that selected these records was released.
    pub fn score(
        reranker: &dyn Reranker,
        query: &str,
        candidates: Vec<FusedCandidate>,
    ) -> Result<Self> {
        let docs: Vec<RerankDoc<'_>> = candidates
            .iter()
            .map(|c| RerankDoc {
                id: &c.record.id,
                kind: &c.record.kind,
                text: &c.record.body,
                score: c.score,
            })
            .collect();
        let Some(scores) = reranker.rerank(query, &docs)? else {
            return Ok(Self::default());
        };
        if scores.len() != candidates.len() || scores.iter().any(|s| !s.is_finite()) {
            return Ok(Self::default());
        }
        Ok(Self { candidates, scores })
    }
}

impl PostFilter for RerankStage {
    fn filter(
        &self,
        _ctx: &FilterContext<'_>,
        candidates: Vec<FusedCandidate>,
    ) -> Result<Vec<FusedCandidate>> {
        // Scores refer to a particular ordered list. On any change use the
        // fresh ordering, including candidates added during the model call.
        if self.scores.is_empty()
            || candidates.len() != self.candidates.len()
            || self.candidates.iter().zip(&candidates).any(|(old, new)| {
                old.record.id != new.record.id
                    || old.record.body != new.record.body
                    || old.record.kind != new.record.kind
                    || old.record.privacy != new.record.privacy
            })
        {
            return Ok(candidates);
        }
        let mut paired: Vec<(usize, f32, FusedCandidate)> = candidates
            .into_iter()
            .zip(self.scores.iter().copied())
            .enumerate()
            .map(|(i, (c, s))| (i, s, c))
            .collect();
        paired.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        Ok(paired
            .into_iter()
            .map(|(_, s, mut c)| {
                c.score = f64::from(s);
                c
            })
            .collect())
    }
}
