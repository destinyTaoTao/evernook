//! Zero-model Maximal Marginal Relevance (MMR) near-duplicate suppression
//! using fast token-Jaccard similarity over normalized bodies.
use super::{FilterContext, FusedCandidate, PostFilter};
use crate::{
    prior_codes,
    text::{han_runs, is_han},
};
use evernook_storage::{Result, lexical::normalize};
use std::collections::HashSet;

const ESTIMATED_OVERHEAD_BYTES: usize = 220;

#[inline]
fn fnv1a_bytes(seed: u64, bytes: &[u8]) -> u64 {
    let mut hash = seed;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn token_hashes(text: &str) -> HashSet<u64> {
    let normalized = normalize(text);
    let mut set = HashSet::new();
    // Non-Han alphanumeric/underscore words as whole tokens.
    for word in normalized
        .split(|c: char| (!c.is_alphanumeric() && c != '_') || is_han(c))
        .filter(|w| !w.is_empty())
    {
        set.insert(fnv1a_bytes(0xcbf29ce484222325, word.as_bytes()));
    }
    // Han runs as adjacent bigrams (or single char when run length == 1).
    for run in han_runs(&normalized) {
        let mut iter = run.chars();
        if let Some(first) = iter.next() {
            let mut prev = first;
            let mut has_bigram = false;
            for c in iter {
                has_bigram = true;
                let pair = ((u64::from(prev as u32)) << 32) | u64::from(c as u32) | (1u64 << 63);
                set.insert(pair);
                prev = c;
            }
            if !has_bigram {
                set.insert(u64::from(first as u32) | (1u64 << 62));
            }
        }
    }
    set
}

/// Zero-model token-Jaccard similarity in `[0.0, 1.0]` supporting ASCII words
/// and CJK Han bigrams.
pub fn token_jaccard(a: &str, b: &str) -> f64 {
    let sa = token_hashes(a);
    let sb = token_hashes(b);
    jaccard_sets(&sa, &sb)
}

fn jaccard_sets(a: &HashSet<u64>, b: &HashSet<u64>) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let inter = small.iter().filter(|tok| large.contains(tok)).count();
    let union = a.len() + b.len() - inter;
    inter as f64 / union as f64
}

#[derive(Clone, Copy, Debug)]
pub struct MmrFilter {
    /// Trade-off between relevance (`1.0`) and novelty (`0.0`).
    pub lambda: f64,
    /// Candidates at or above this Jaccard similarity with an already-selected
    /// item (and carrying no distinct alphanumeric code) are deferred behind
    /// diverse candidates under tight byte budgets.
    pub duplicate_threshold: f64,
}

impl Default for MmrFilter {
    fn default() -> Self {
        Self {
            lambda: 0.7,
            duplicate_threshold: 0.85,
        }
    }
}

impl MmrFilter {
    pub(crate) fn diversify(
        &self,
        candidates: Vec<FusedCandidate>,
        remaining_budget: usize,
        force: bool,
    ) -> Vec<FusedCandidate> {
        if candidates.len() <= 2 {
            return candidates;
        }
        let estimated: usize = candidates
            .iter()
            .map(|c| c.record.body.len() + ESTIMATED_OVERHEAD_BYTES)
            .sum();
        if !force && estimated <= remaining_budget {
            return candidates;
        }

        let n = candidates.len();
        let token_sets: Vec<HashSet<u64>> = candidates
            .iter()
            .map(|c| token_hashes(&c.record.body))
            .collect();
        let code_sets: Vec<HashSet<String>> = candidates
            .iter()
            .map(|c| prior_codes(&normalize(&c.record.body)))
            .collect();

        // Normalize relevance scores to [0.0, 1.0].
        let max_score = candidates
            .iter()
            .map(|c| c.score)
            .fold(f64::NEG_INFINITY, f64::max);
        let min_score = candidates
            .iter()
            .map(|c| c.score)
            .fold(f64::INFINITY, f64::min);
        let span = max_score - min_score;
        let rel: Vec<f64> = candidates
            .iter()
            .enumerate()
            .map(|(i, c)| {
                if span > 1e-12 {
                    (c.score - min_score) / span
                } else {
                    1.0 / (1.0 + i as f64)
                }
            })
            .collect();

        let mut remaining: Vec<usize> = (1..n).collect();
        let mut selected: Vec<usize> = Vec::with_capacity(n);
        let mut deferred: Vec<usize> = Vec::new();
        let mut max_sim = vec![0.0f64; n];
        let mut covered_codes: HashSet<String> = code_sets[0].clone();

        selected.push(0);
        for &idx in &remaining {
            max_sim[idx] = jaccard_sets(&token_sets[0], &token_sets[idx]);
        }

        while !remaining.is_empty() {
            let mut best_pos = None;
            let mut best_val = f64::NEG_INFINITY;
            for (pos, &idx) in remaining.iter().enumerate() {
                let sim = max_sim[idx];
                let has_new_code = !code_sets[idx].is_subset(&covered_codes);
                if sim >= self.duplicate_threshold && !has_new_code {
                    continue;
                }
                let mmr = self.lambda * rel[idx] - (1.0 - self.lambda) * sim;
                if mmr > best_val {
                    best_val = mmr;
                    best_pos = Some(pos);
                }
            }
            let Some(pos) = best_pos else {
                // Only near-duplicates remain; append them at the tail in incoming order.
                deferred.append(&mut remaining);
                break;
            };
            let chosen = remaining.remove(pos);
            selected.push(chosen);
            covered_codes.extend(code_sets[chosen].iter().cloned());
            for &idx in &remaining {
                let sim = jaccard_sets(&token_sets[chosen], &token_sets[idx]);
                if sim > max_sim[idx] {
                    max_sim[idx] = sim;
                }
            }
        }

        selected.extend(deferred);
        let mut slots: Vec<Option<FusedCandidate>> = candidates.into_iter().map(Some).collect();
        selected
            .into_iter()
            .filter_map(|idx| slots[idx].take())
            .collect()
    }
}

impl PostFilter for MmrFilter {
    fn filter(
        &self,
        ctx: &FilterContext<'_>,
        candidates: Vec<FusedCandidate>,
    ) -> Result<Vec<FusedCandidate>> {
        Ok(self.diversify(candidates, ctx.remaining_budget, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::Record;

    fn cand(id: &str, score: f64, body: &str) -> FusedCandidate {
        FusedCandidate {
            record: Record {
                seq: 1,
                id: id.to_owned(),
                kind: "episode".to_owned(),
                slot: format!("s.{id}"),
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
            },
            score,
            exact: false,
        }
    }

    #[test]
    fn token_jaccard_distinguishes_near_duplicates_from_unrelated_text() {
        let near = token_jaccard(
            "桂花茶会准备了两盒乌龙茶叶和白瓷茶具。",
            "桂花茶会准备了两盒乌龙茶叶和白瓷茶具",
        );
        assert!(near > 0.95);
        let distinct = token_jaccard(
            "桂花茶会准备了两盒乌龙茶叶和白瓷茶具。",
            "陶艺教室在西苑二楼并已验收完成。",
        );
        assert!(distinct < 0.05);
    }

    #[test]
    fn mmr_defers_near_duplicates_behind_diverse_candidates_under_tight_budget() {
        let mmr = MmrFilter::default();
        let candidates = vec![
            cand("dup1", 1.0, "桂花茶会准备了两盒乌龙茶叶和白瓷茶具。"),
            cand("dup2", 0.95, "桂花茶会准备了两盒乌龙茶叶和白瓷茶具！"),
            cand("dup3", 0.92, "桂花茶会准备了两盒乌龙茶叶和白瓷茶具"),
            cand("diverse", 0.60, "桂花茶会签到处在东楼中庭入口。"),
        ];
        // Tight budget forces MMR activation: diverse candidate jumps ahead of near-duplicates.
        let ordered = mmr.diversify(candidates.clone(), 512, false);
        let ids: Vec<&str> = ordered.iter().map(|c| c.record.id.as_str()).collect();
        assert_eq!(ids[0], "dup1");
        assert_eq!(ids[1], "diverse");
        // Generous budget leaves incoming order untouched.
        let generous = mmr.diversify(candidates, 16384, false);
        let generous_ids: Vec<&str> = generous.iter().map(|c| c.record.id.as_str()).collect();
        assert_eq!(generous_ids, vec!["dup1", "dup2", "dup3", "diverse"]);
    }

    #[test]
    fn mmr_never_suppresses_distinct_alphanumeric_codes() {
        let mmr = MmrFilter::default();
        let candidates = vec![
            cand("c1", 1.0, "陶艺教室的预约编号是 JM-735，请核对。"),
            cand("c2", 0.95, "陶艺教室的预约编号是 JM-736，请核对。"),
            cand("c3", 0.50, "完全无关的天气记录。"),
        ];
        let ordered = mmr.diversify(candidates, 512, false);
        let ids: Vec<&str> = ordered.iter().map(|c| c.record.id.as_str()).collect();
        assert_eq!(ids[0], "c1");
        assert_eq!(ids[1], "c2");
    }
}
