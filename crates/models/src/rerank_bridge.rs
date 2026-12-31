//! Bridge between `evernook_memory::Reranker` and `Models::rerank`.
//!
//! Sends at most the top-K (`DEFAULT_TOP_K = 20`) already-authorized
//! candidates to the configured rerank route under `provider.query_timeout()`,
//! preserving any tail items strictly behind the reranked prefix in their
//! incoming RRF order. For remote routes, full-document credential checks and
//! `redact_for_egress` run BEFORE truncating to `MAX_DOC_BYTES` so PII or
//! credentials straddling or following byte 8192 can never bypass redaction.
//! Any provider, timeout, schema, or egress failure falls back cleanly to
//! `Ok(None)` so retrieval keeps the RRF ranking.
use crate::{
    Caller, Models, provider::RerankProvider, providers::Provider, transport::RERANK_INPUT,
};
use evernook_memory::{RerankDoc, Reranker, redact_for_egress};
use evernook_storage::{Result, authorize, credential_signal};

/// Default number of leading RRF candidates sent to the cross-encoder.
pub const DEFAULT_TOP_K: usize = 20;
const MAX_TOP_K: usize = 64;
const MAX_DOC_BYTES: usize = 8192;
const REDACTED_MARKER: &str = "[redacted]";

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

    fn egress(&self) -> bool {
        match self.caller {
            Caller::Token { egress, .. } | Caller::Trusted { egress } => egress,
        }
    }
}

fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut cut = max_bytes;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text[..cut].to_owned()
}

/// Truncate to at most `max_bytes` on a UTF-8 boundary without splitting a
/// `[redacted]` marker in half.
fn truncate_preserving_redaction(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut cut = max_bytes;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let marker_len = REDACTED_MARKER.len();
    let window_start = cut.saturating_sub(marker_len - 1);
    let mut start = window_start;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    let mut window_end = (cut + marker_len - 1).min(text.len());
    while window_end < text.len() && !text.is_char_boundary(window_end) {
        window_end += 1;
    }
    for (rel, _) in text[start..window_end].match_indices(REDACTED_MARKER) {
        let abs = start + rel;
        if abs < cut && abs + marker_len > cut {
            cut = abs;
            break;
        }
    }
    text[..cut].to_owned()
}

/// Prepare one candidate document for `Models::rerank`.
///
/// On remote routes, checks `credential_signal` on both the raw and
/// NUL-stripped full document and runs `redact_for_egress` on the whole
/// document BEFORE truncating to `MAX_DOC_BYTES`, preserving the
/// whole-document-before-slice invariant (`crates/memory/src/text.rs`).
fn prepare_doc(text: &str, remote: bool) -> Result<String> {
    if remote && credential_signal(text) {
        return Err("unsafe_model_input".into());
    }
    let cleaned = if text.contains('\0') {
        text.chars().filter(|&c| c != '\0').collect::<String>()
    } else {
        text.to_owned()
    };
    if remote {
        if credential_signal(&cleaned) {
            return Err("unsafe_model_input".into());
        }
        let redacted = redact_for_egress(&cleaned)?;
        Ok(truncate_preserving_redaction(&redacted, MAX_DOC_BYTES))
    } else {
        Ok(truncate_utf8(&cleaned, MAX_DOC_BYTES))
    }
}

/// Keep the serialized rerank payload strictly within `RERANK_INPUT` even for
/// `with_top_k(64)` × `8 KiB` docs or heavy JSON escaping, preserving UTF-8
/// and `[redacted]` marker boundaries.
fn fit_rerank_budget(
    provider: &Provider,
    wire: &dyn RerankProvider,
    query: &str,
    docs: &mut [String],
    remote: bool,
) {
    if docs.is_empty() {
        return;
    }
    let target = RERANK_INPUT.saturating_sub(if remote { 4096 } else { 0 });
    let measure = |items: &[String]| -> usize {
        let body = wire.rerank_body(provider, query, items);
        serde_json::to_vec(&body).map_or(usize::MAX, |b| b.len())
    };
    let mut size = measure(docs);
    if size <= target {
        return;
    }
    let empty_docs = vec![String::new(); docs.len()];
    let overhead = measure(&empty_docs);
    let available = target.saturating_sub(overhead);
    let mut cap = (available / docs.len()).min(MAX_DOC_BYTES);
    for _ in 0..8 {
        for doc in docs.iter_mut() {
            if doc.len() > cap {
                *doc = if remote {
                    truncate_preserving_redaction(doc, cap)
                } else {
                    truncate_utf8(doc, cap)
                };
            }
        }
        size = measure(docs);
        if size <= target || cap == 0 {
            break;
        }
        let content_bytes = size.saturating_sub(overhead).max(1);
        let scaled = ((cap as u128 * available as u128) / content_bytes as u128) as usize;
        cap = scaled.min(cap.saturating_sub(1));
    }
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
        if !matches!(self.privacy, 0 | 1) {
            return Ok(None);
        }
        if let Caller::Token { token, .. } = self.caller {
            self.models.ledger.read(|db| {
                // Map malformed token text (`""`, `>128B`, `\0`) to `permission_denied`
                // so invalid tokens are never silently swallowed as a fallback.
                let owner = authorize(db, token, "recall").map_err(|err| {
                    if err.0 == "invalid_text" {
                        "permission_denied".into()
                    } else {
                        err
                    }
                })?;
                if self.privacy > 0 && !owner.scopes.contains("private") {
                    return Err("permission_denied".into());
                }
                Ok(())
            })?;
        }
        if docs.len() < 2 || query.trim().is_empty() {
            return Ok(None);
        }
        let egress = self.egress();
        let local_only = self.privacy > 0 || !egress;
        // A settings change during redaction must revoke this snapshot, never
        // send local-only (already truncated) inputs to a replacement route.
        let router = self.models.state()?.router.clone();
        let Some(provider) = router.selected("rerank", self.privacy, local_only) else {
            return Ok(None);
        };
        let Some(wire) = provider.protocol().rerank() else {
            return Ok(None);
        };
        let is_remote = provider.remote;
        let head = docs.len().min(self.top_k);
        let Ok(mut texts) = docs[..head]
            .iter()
            .map(|d| prepare_doc(d.text, is_remote))
            .collect::<Result<Vec<_>>>()
        else {
            // Whole-document credential detection or egress refusal falls back cleanly to RRF.
            return Ok(None);
        };
        fit_rerank_budget(provider, wire, query, &mut texts, is_remote);
        let top_scores = match self.models.rerank_with_router(
            &router,
            Caller::trusted(egress),
            query,
            &texts,
            self.privacy,
        ) {
            Ok(Some(scores)) => scores,
            Ok(None) => return Ok(None),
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
    fn prepare_doc_strips_nul_and_respects_utf8_boundaries() {
        assert_eq!(prepare_doc("a\0b", false).unwrap(), "ab");
        let long = "汉".repeat(4000); // 12,000 bytes
        let clipped = prepare_doc(&long, false).unwrap();
        assert!(clipped.len() <= MAX_DOC_BYTES);
        assert!(clipped.len() >= MAX_DOC_BYTES - 3);
        assert_eq!(clipped.chars().count(), MAX_DOC_BYTES / 3);
    }

    #[test]
    fn remote_prepare_doc_redacts_and_checks_credentials_before_truncation() {
        // 1. Email straddling byte 8192 is redacted on the full text before truncation
        //    and `[redacted]` is never split in half.
        let mut with_email = "a".repeat(MAX_DOC_BYTES - 6);
        with_email.push_str(" alice@example.com trailing");
        let prepared = prepare_doc(&with_email, true).unwrap();
        assert!(prepared.len() <= MAX_DOC_BYTES);
        assert!(!prepared.contains("alice"));
        assert!(!prepared.contains("example.com"));
        assert!(!prepared.ends_with("[reda"));

        // 2. Credential past byte 8192 still blocks remote egress.
        let mut cred_after = "a".repeat(MAX_DOC_BYTES + 128);
        cred_after.push_str(" password: supersecretvalue");
        assert!(prepare_doc(&cred_after, true).is_err());

        // 3. Credential straddling byte 8192 still blocks remote egress.
        let mut cred_straddle = "a".repeat(MAX_DOC_BYTES - 4);
        cred_straddle.push_str(" password: supersecretvalue");
        assert!(prepare_doc(&cred_straddle, true).is_err());

        // 4. NUL-obfuscated credential blocks remote egress.
        assert!(prepare_doc("pass\0word: supersecretvalue", true).is_err());

        // 5. Adjacent `[redacted][redacted]` straddling byte 8192 drops only the straddling marker.
        let mut adjacent = "a".repeat(MAX_DOC_BYTES - 15);
        adjacent.push_str("[redacted][redacted]tail");
        let cut = truncate_preserving_redaction(&adjacent, MAX_DOC_BYTES);
        assert!(cut.len() <= MAX_DOC_BYTES);
        assert!(cut.ends_with("[redacted]"));
        assert!(!cut.ends_with("[reda"));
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
