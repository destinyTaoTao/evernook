//! Bridge between `evernook_memory::Reranker` and `Models::rerank`.
//!
//! Sends at most the top-K (`DEFAULT_TOP_K = 20`) already-authorized
//! candidates to the configured rerank route under `provider.query_timeout()`,
//! preserving any tail items strictly behind the reranked prefix in their
//! incoming RRF order. Any provider, timeout, schema, or egress failure falls
//! back cleanly to `Ok(None)` so retrieval keeps the RRF ranking.
use crate::{Caller, Models};
use evernook_memory::{RerankDoc, Reranker};
use evernook_storage::Result;

/// Default number of leading RRF candidates sent to the cross-encoder.
pub const DEFAULT_TOP_K: usize = 20;
const MAX_TOP_K: usize = 64;
const MAX_DOC_BYTES: usize = 8192;

/// Synchronous `evernook_memory::Reranker` backed by `Models::rerank`.
pub struct ModelReranker<'a> {
    models: &'a Models,
    caller: Caller<'a>,
    privacy: i64,
    top_k: usize,
}

impl<'a> ModelReranker<'a> {
    /// Construct a reranker for `privacy` (`0` = Normal, `1` = Private) with
    /// the default top-20 cap. Secret (`privacy >= 2`) always returns `Ok(None)`.
    pub fn new(models: &'a Models, caller: Caller<'a>, privacy: i64) -> Self {
        Self {
            models,
            caller,
            privacy,
            top_k: DEFAULT_TOP_K,
        }
    }

    /// Override the number of leading candidates sent to the rerank endpoint
    /// (clamped to `1..=64`).
    pub fn with_top_k(mut self, top_k: usize) -> Self {
        self.top_k = top_k.clamp(1, MAX_TOP_K);
        self
    }

    fn caller_copy(&self) -> Caller<'a> {
        match self.caller {
            Caller::Token { token, egress } => Caller::Token { token, egress },
            Caller::Trusted { egress } => Caller::Trusted { egress },
        }
    }
}

fn sanitize_doc(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(MAX_DOC_BYTES));
    for ch in text.chars() {
        if ch == '\0' {
            continue;
        }
        if out.len() + ch.len_utf8() > MAX_DOC_BYTES {
            break;
        }
        out.push(ch);
    }
    out
}

/// Append strictly decreasing finite tail scores below `min_top` so items past
/// `top_k` stay strictly behind the reranked prefix in their original RRF order.
fn append_tail_scores(mut top_scores: Vec<f32>, total: usize) -> Option<Vec<f32>> {
    if top_scores.len() >= total {
        return Some(top_scores);
    }
    let mut cursor = top_scores.iter().copied().fold(f32::INFINITY, f32::min);
    if !cursor.is_finite() {
        return None;
    }
    top_scores.reserve(total - top_scores.len());
    for _ in top_scores.len()..total {
        cursor = if cursor.abs() < 1e6 {
            cursor - 1.0
        } else {
            cursor.next_down()
        };
        if !cursor.is_finite() {
            return None;
        }
        top_scores.push(cursor);
    }
    Some(top_scores)
}

impl Reranker for ModelReranker<'_> {
    fn rerank(&self, query: &str, docs: &[RerankDoc<'_>]) -> Result<Option<Vec<f32>>> {
        if docs.len() < 2 || !matches!(self.privacy, 0 | 1) || query.trim().is_empty() {
            return Ok(None);
        }
        let head = docs.len().min(self.top_k);
        let texts: Vec<String> = docs[..head].iter().map(|d| sanitize_doc(d.text)).collect();
        let top_scores = match self
            .models
            .rerank(self.caller_copy(), query, &texts, self.privacy)
        {
            Ok(Some(scores)) => scores,
            Ok(None) => return Ok(None),
            // Authorization failures on token-backed callers must still surface.
            Err(err) if err.0 == "permission_denied" => return Err(err),
            // Timeouts, transport errors, malformed replies, or egress refusals
            // fall back cleanly to the incoming RRF order.
            Err(_) => return Ok(None),
        };
        if top_scores.len() != head || top_scores.iter().any(|s| !s.is_finite()) {
            return Ok(None);
        }
        Ok(append_tail_scores(top_scores, docs.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_doc_strips_nul_and_respects_utf8_boundaries() {
        assert_eq!(sanitize_doc("a\0b"), "ab");
        let long = "汉".repeat(4000); // 12,000 bytes
        let clipped = sanitize_doc(&long);
        assert!(clipped.len() <= MAX_DOC_BYTES);
        assert!(clipped.len() >= MAX_DOC_BYTES - 3);
        assert_eq!(clipped.chars().count(), MAX_DOC_BYTES / 3);
    }

    #[test]
    fn tail_scores_remain_strictly_below_top_and_preserve_order() {
        let scores = append_tail_scores(vec![0.9, -0.5, 0.2], 6).unwrap();
        assert_eq!(scores.len(), 6);
        assert_eq!(&scores[..3], &[0.9, -0.5, 0.2]);
        assert!(scores[3] < -0.5);
        assert!(scores[4] < scores[3]);
        assert!(scores[5] < scores[4]);

        let extreme = append_tail_scores(vec![-1e20, -1e21], 4).unwrap();
        assert!(extreme[2] < -1e21 && extreme[3] < extreme[2]);
    }
}
