//! Facade over the modular retrieval pipeline lanes (`pipeline::retriever` and
//! `pipeline::fusion`). Keeps fact-alias resolution and visibility checks intact.
use crate::{
    codes::Codes,
    entities::graph_lane::GraphRetriever,
    pipeline::{
        DEFAULT_SIMILARITY_FLOOR, FusedCandidate, Fusion, LaneOutput, RetrievalContext,
        ScoredGraph, ScoredTemporal, TemporalWindow, VectorHit, WeightedRrfFusion,
        retriever::{
            ExactCodeRetriever, LexicalRetriever, ProfileRetriever, RecentRetriever,
            VectorRetriever,
        },
        run_retriever,
        temporal::TemporalRetriever,
    },
    record::Record,
    visibility::{SOURCE_VISIBLE, Scope},
};
use evernook_storage::Result;
use std::collections::{HashMap, HashSet};

pub(crate) fn alias_filter() -> String {
    alias_filter_with("?2")
}

pub(crate) fn alias_filter_with(valid_param: &str) -> String {
    format!(
        "m.kind='fact' AND m.state='active' AND m.valid<={valid_param} AND m.decided<=?2
       AND m.action NOT IN ('dispute','retract')
       AND m.seq>coalesce((SELECT max(cutoff) FROM fact_blocks WHERE slot=m.slot
           AND valid<={valid_param} AND known<=?2),0)
       AND ({SOURCE_VISIBLE})
       AND (?3 IS NULL OR (m.approval IS NOT ?3 AND NOT EXISTS (
           SELECT 1 FROM refs WHERE memory=m.id AND evidence=?3
           UNION ALL SELECT 1 FROM memory_basis WHERE memory=m.id AND evidence=?3)))"
    )
}

pub(crate) fn recent(scope: &Scope<'_>) -> Result<HashMap<String, Vec<Record>>> {
    let empty_codes = Codes::new("", false)?;
    let ctx = RetrievalContext {
        scope,
        query: "",
        expression: "",
        codes: &empty_codes,
        vectors: &[],
        similarity_floor: DEFAULT_SIMILARITY_FLOOR,
        temporal: None,
    };
    match run_retriever(&RecentRetriever, &ctx)? {
        LaneOutput::Recent(groups) => Ok(groups),
        _ => unreachable!("RecentRetriever always returns LaneOutput::Recent"),
    }
}

pub(crate) fn profiles(scope: &Scope<'_>, expression: &str) -> Result<Vec<Record>> {
    if expression.is_empty() {
        return Ok(Vec::new());
    }
    let empty_codes = Codes::new("", false)?;
    let ctx = RetrievalContext {
        scope,
        query: "",
        expression,
        codes: &empty_codes,
        vectors: &[],
        similarity_floor: DEFAULT_SIMILARITY_FLOOR,
        temporal: None,
    };
    match run_retriever(&ProfileRetriever, &ctx)? {
        LaneOutput::Profile(rows) => Ok(rows),
        _ => unreachable!("ProfileRetriever always returns LaneOutput::Profile"),
    }
}

#[derive(Default)]
pub(crate) struct Hits {
    pub exact: Vec<Record>,
    pub lexical: Vec<Record>,
    pub records: Vec<Record>,
    pub priority: usize,
    pub blocked_echoes: HashSet<String>,
}

pub(crate) fn lexical(scope: &Scope<'_>, expression: &str, codes: &Codes) -> Result<Hits> {
    if expression.is_empty() {
        return Ok(Hits::default());
    }
    let ctx = RetrievalContext {
        scope,
        query: "",
        expression,
        codes,
        vectors: &[],
        similarity_floor: DEFAULT_SIMILARITY_FLOOR,
        temporal: None,
    };
    let (exact, blocked_echoes, saturated) = match run_retriever(&ExactCodeRetriever, &ctx)? {
        LaneOutput::ExactCode {
            records,
            blocked_echoes,
            saturated,
        } => (records, blocked_echoes, saturated),
        _ => unreachable!("ExactCodeRetriever always returns LaneOutput::ExactCode"),
    };
    let priority = exact.len();
    let mut records = exact.clone();
    let mut lexical_only = Vec::new();
    if !saturated {
        let mut seen: HashSet<String> = exact.iter().map(|r| r.id.clone()).collect();
        let raw_lexical = match run_retriever(&LexicalRetriever, &ctx)? {
            LaneOutput::Lexical(rows) => rows,
            _ => unreachable!("LexicalRetriever always returns LaneOutput::Lexical"),
        };
        for row in raw_lexical {
            if seen.insert(row.id.clone()) {
                lexical_only.push(row.clone());
                records.push(row);
                if records.len() == 32 {
                    break;
                }
            }
        }
    }
    Ok(Hits {
        exact,
        lexical: lexical_only,
        records,
        priority,
        blocked_echoes,
    })
}

pub(crate) fn graph(scope: &Scope<'_>, query: &str) -> Result<Vec<ScoredGraph>> {
    if query.trim().is_empty() {
        return Ok(Vec::new());
    }
    let empty_codes = Codes::new("", false)?;
    let ctx = RetrievalContext {
        scope,
        query,
        expression: "",
        codes: &empty_codes,
        vectors: &[],
        similarity_floor: DEFAULT_SIMILARITY_FLOOR,
        temporal: None,
    };
    match run_retriever(&GraphRetriever, &ctx)? {
        LaneOutput::Graph(rows) => Ok(rows),
        _ => unreachable!("GraphRetriever always returns LaneOutput::Graph"),
    }
}

pub(crate) fn temporal(
    scope: &Scope<'_>,
    query: &str,
    window: Option<&TemporalWindow>,
) -> Result<Vec<ScoredTemporal>> {
    if window.is_none() {
        return Ok(Vec::new());
    }
    let empty_codes = Codes::new("", false)?;
    let ctx = RetrievalContext {
        scope,
        query,
        expression: "",
        codes: &empty_codes,
        vectors: &[],
        similarity_floor: DEFAULT_SIMILARITY_FLOOR,
        temporal: window,
    };
    match run_retriever(&TemporalRetriever, &ctx)? {
        LaneOutput::Temporal(rows) => Ok(rows),
        _ => unreachable!("TemporalRetriever always returns LaneOutput::Temporal"),
    }
}

pub(crate) fn fuse_scored(
    scope: &Scope<'_>,
    exact: &[Record],
    lexical: &[Record],
    vectors: &[VectorHit],
    graph: &[ScoredGraph],
    temporal: &[ScoredTemporal],
    similarity_floor: f32,
) -> Result<Vec<FusedCandidate>> {
    let scored_vectors = if vectors.is_empty() {
        Vec::new()
    } else {
        let empty_codes = Codes::new("", false)?;
        let ctx = RetrievalContext {
            scope,
            query: "",
            expression: "",
            codes: &empty_codes,
            vectors,
            similarity_floor,
            temporal: None,
        };
        match run_retriever(&VectorRetriever, &ctx)? {
            LaneOutput::Vector(rows) => rows,
            _ => unreachable!("VectorRetriever always returns LaneOutput::Vector"),
        }
    };
    Ok(WeightedRrfFusion::default().fuse(exact, lexical, &scored_vectors, graph, temporal))
}
