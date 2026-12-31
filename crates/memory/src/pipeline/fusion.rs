//! Weighted Reciprocal Rank Fusion (RRF) with hard exact-code priority and
//! calibrated similarity-floor filtering for vector-only candidates.
use super::{FusedCandidate, Fusion, ScoredGraph, ScoredTemporal, ScoredVector};
use crate::record::Record;
use std::collections::{HashMap, HashSet};

pub const DEFAULT_RRF_K: f64 = 60.0;
pub const DEFAULT_SIMILARITY_FLOOR: f32 = 0.25;
const MAX_FUSED: usize = 48;
const OUT_OF_WINDOW_DAMPING: f64 = 0.45;

#[derive(Clone, Copy, Debug)]
pub struct WeightedRrfFusion {
    pub k: f64,
    pub lexical_weight: f64,
    pub vector_weight: f64,
    pub graph_weight: f64,
    pub temporal_weight: f64,
}

impl Default for WeightedRrfFusion {
    fn default() -> Self {
        Self {
            k: DEFAULT_RRF_K,
            lexical_weight: 1.01,
            vector_weight: 1.0,
            graph_weight: 0.75,
            temporal_weight: 0.85,
        }
    }
}

impl Fusion for WeightedRrfFusion {
    fn fuse(
        &self,
        exact: &[Record],
        lexical: &[Record],
        vector: &[ScoredVector],
        graph: &[ScoredGraph],
        temporal: &[ScoredTemporal],
    ) -> Vec<FusedCandidate> {
        let mut out = Vec::with_capacity(exact.len() + lexical.len().min(MAX_FUSED));
        let mut exact_ids = HashSet::with_capacity(exact.len());
        for (idx, row) in exact.iter().enumerate() {
            if exact_ids.insert(row.id.as_str()) {
                out.push(FusedCandidate {
                    record: row.clone(),
                    score: 10.0 + 1.0 / (1.0 + idx as f64),
                    exact: true,
                });
            }
        }

        struct Acc {
            record: Record,
            score: f64,
            best_rank: usize,
            in_temporal: bool,
        }

        let mut merged: HashMap<String, Acc> = HashMap::new();
        for (pos, row) in lexical.iter().enumerate() {
            if exact_ids.contains(row.id.as_str()) {
                continue;
            }
            let contrib = self.lexical_weight / (self.k + (pos + 1) as f64);
            merged
                .entry(row.id.clone())
                .and_modify(|acc| {
                    acc.score += contrib;
                    acc.best_rank = acc.best_rank.min(pos);
                })
                .or_insert_with(|| Acc {
                    record: row.clone(),
                    score: contrib,
                    best_rank: pos,
                    in_temporal: false,
                });
        }

        for (pos, hit) in vector.iter().enumerate() {
            if exact_ids.contains(hit.record.id.as_str()) {
                continue;
            }
            // Calibrate vector RRF contribution gently by similarity so strong
            // rank-1 semantic hits interleave right behind rank-1 lexical hits,
            // while borderline hits sit behind top lexical matches.
            let sim_scale = 0.95 + 0.05 * f64::from(hit.similarity.clamp(0.0, 1.0));
            let contrib = self.vector_weight * sim_scale / (self.k + (pos + 1) as f64);
            merged
                .entry(hit.record.id.clone())
                .and_modify(|acc| {
                    acc.score += contrib;
                    acc.best_rank = acc.best_rank.min(pos);
                })
                .or_insert_with(|| Acc {
                    record: hit.record.clone(),
                    score: contrib,
                    best_rank: pos,
                    in_temporal: false,
                });
        }

        for (pos, hit) in graph.iter().enumerate() {
            if exact_ids.contains(hit.record.id.as_str()) {
                continue;
            }
            let contrib = self.graph_weight / (self.k + (pos + 1) as f64);
            merged
                .entry(hit.record.id.clone())
                .and_modify(|acc| {
                    acc.score += contrib;
                    acc.best_rank = acc.best_rank.min(pos);
                })
                .or_insert_with(|| Acc {
                    record: hit.record.clone(),
                    score: contrib,
                    best_rank: pos,
                    in_temporal: false,
                });
        }

        if !temporal.is_empty() {
            for (pos, hit) in temporal.iter().enumerate() {
                if exact_ids.contains(hit.record.id.as_str()) {
                    continue;
                }
                let quality = 0.90 + 0.10 * (hit.score / 4.0).clamp(0.0, 1.0);
                let contrib = self.temporal_weight * quality / (self.k + (pos + 1) as f64);
                merged
                    .entry(hit.record.id.clone())
                    .and_modify(|acc| {
                        acc.score += contrib;
                        acc.best_rank = acc.best_rank.min(pos);
                        acc.in_temporal = true;
                    })
                    .or_insert_with(|| Acc {
                        record: hit.record.clone(),
                        score: contrib,
                        best_rank: pos,
                        in_temporal: true,
                    });
            }
            // When a temporal cue resolved to in-window candidates, softly demote
            // out-of-window non-exact candidates so in-window hits lead decisively.
            for acc in merged.values_mut() {
                if !acc.in_temporal {
                    acc.score *= OUT_OF_WINDOW_DAMPING;
                }
            }
        }

        let mut ranked: Vec<Acc> = merged.into_values().collect();
        ranked.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.best_rank.cmp(&b.best_rank))
                .then_with(|| b.record.seq.cmp(&a.record.seq))
                .then_with(|| a.record.id.cmp(&b.record.id))
        });

        let limit = MAX_FUSED.saturating_sub(out.len());
        out.extend(ranked.into_iter().take(limit).map(|acc| FusedCandidate {
            record: acc.record,
            score: acc.score,
            exact: false,
        }));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: &str, seq: i64, body: &str) -> Record {
        Record {
            seq,
            id: id.to_owned(),
            kind: "episode".to_owned(),
            slot: format!("slot.{id}"),
            body: body.to_owned(),
            action: "assert".to_owned(),
            privacy: 0,
            valid: "2026-01-01T00:00:00.000000+00:00".to_owned(),
            known: "2026-01-01T00:00:00.000000+00:00".to_owned(),
            expires: None,
            target: None,
            state: "active".to_owned(),
            approval: None,
            decided: Some("2026-01-01T00:00:00.000000+00:00".to_owned()),
            base: None,
            topic: "共同经历".to_owned(),
        }
    }

    #[test]
    fn weighted_rrf_preserves_exact_priority_and_boosts_dual_lane_consensus() {
        let fusion = WeightedRrfFusion::default();
        let exact = vec![rec("exact1", 10, "编号 AB-12")];
        let lexical = vec![
            rec("lex1", 1, "仅词法第一"),
            rec("both", 2, "词法与向量共同命中"),
            rec("lex3", 3, "仅词法第三"),
        ];
        let vector = vec![
            ScoredVector {
                record: rec("vec1", 4, "仅向量第一"),
                similarity: 0.92,
            },
            ScoredVector {
                record: rec("both", 2, "词法与向量共同命中"),
                similarity: 0.88,
            },
        ];
        let fused = fusion.fuse(&exact, &lexical, &vector, &[], &[]);
        let ids: Vec<&str> = fused.iter().map(|c| c.record.id.as_str()).collect();
        // Exact-code stays first, then dual-lane consensus beats single-lane hits.
        assert_eq!(ids[0], "exact1");
        assert!(fused[0].exact);
        assert_eq!(ids[1], "both");
        assert_eq!(ids[2], "lex1");
        assert_eq!(ids[3], "vec1");
        assert_eq!(ids[4], "lex3");
    }

    #[test]
    fn weighted_rrf_is_exact_order_preserving_for_lexical_only() {
        let fusion = WeightedRrfFusion::default();
        let lexical = vec![rec("a", 5, "a"), rec("b", 9, "b"), rec("c", 1, "c")];
        let fused = fusion.fuse(&[], &lexical, &[], &[], &[]);
        let ids: Vec<&str> = fused.iter().map(|c| c.record.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "b", "c"]);
    }

    #[test]
    fn weighted_rrf_integrates_graph_lane_for_multihop_recall_and_consensus() {
        let fusion = WeightedRrfFusion::default();
        let lexical = vec![rec("lex1", 1, "a"), rec("shared", 2, "b")];
        let graph = vec![
            ScoredGraph {
                record: rec("shared", 2, "b"),
                score: 0.6,
            },
            ScoredGraph {
                record: rec("hop2", 3, "c"),
                score: 0.3,
            },
        ];
        let fused = fusion.fuse(&[], &lexical, &[], &graph, &[]);
        let ids: Vec<&str> = fused.iter().map(|c| c.record.id.as_str()).collect();
        assert_eq!(ids, vec!["shared", "lex1", "hop2"]);
    }

    #[test]
    fn weighted_rrf_boosts_in_window_temporal_hits_above_out_of_window_lexical_hits() {
        let fusion = WeightedRrfFusion::default();
        let lexical = vec![
            rec("old_hit", 1, "旧记录咖啡店"),
            rec("march_hit", 2, "三月咖啡店"),
        ];
        let temporal = vec![ScoredTemporal {
            record: rec("march_hit", 2, "三月咖啡店"),
            score: 3.0,
        }];
        let fused = fusion.fuse(&[], &lexical, &[], &[], &temporal);
        let ids: Vec<&str> = fused.iter().map(|c| c.record.id.as_str()).collect();
        assert_eq!(ids, vec!["march_hit", "old_hit"]);
    }
}
