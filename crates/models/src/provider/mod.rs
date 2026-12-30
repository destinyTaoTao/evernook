//! Wire adapters for chat, embedding and rerank protocols.
//!
//! Adapters are pure codecs: they never perform I/O, read credentials, choose
//! routes or relax privacy. The transport applies the egress guards (loopback
//! or HTTPS, no proxy, no redirects), header placement, revocation checks,
//! bounded bodies and retries for every protocol alike.
mod anthropic;
mod api;
mod gemini;
mod ollama;
mod openai;
pub(crate) mod schema;

pub use api::Caller;

use crate::providers::Provider;
use evernook_storage::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Selected per route with `"protocol"`. A route without it keeps the 0.6
/// OpenAI-compatible request shape and defaults.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Protocol {
    /// `/chat/completions`, `/embeddings`, `/rerank`, `/models` with Bearer
    /// auth: OpenAI, DeepSeek, vLLM, LM Studio, llama-server, Ollama `/v1`.
    #[default]
    #[serde(rename = "openai")]
    OpenAi,
    /// Native Ollama `/api/chat`, `/api/embed` and `/api/tags`.
    #[serde(rename = "ollama")]
    Ollama,
    /// Anthropic Messages `/v1/messages` with `x-api-key`.
    #[serde(rename = "anthropic")]
    Anthropic,
    /// Google Gemini `generateContent` / `batchEmbedContents` with
    /// `x-goog-api-key`. The key is never placed in the URL.
    #[serde(rename = "gemini")]
    Gemini,
}

impl Protocol {
    pub fn name(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Ollama => "ollama",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
        }
    }
    pub(crate) fn chat(self) -> &'static dyn ChatProvider {
        match self {
            Self::OpenAi => &openai::OpenAi,
            Self::Ollama => &ollama::Ollama,
            Self::Anthropic => &anthropic::Anthropic,
            Self::Gemini => &gemini::Gemini,
        }
    }
    pub(crate) fn embedding(self) -> Option<&'static dyn EmbeddingProvider> {
        match self {
            Self::OpenAi => Some(&openai::OpenAi),
            Self::Ollama => Some(&ollama::Ollama),
            Self::Gemini => Some(&gemini::Gemini),
            Self::Anthropic => None,
        }
    }
    pub(crate) fn rerank(self) -> Option<&'static dyn RerankProvider> {
        match self {
            Self::OpenAi => Some(&openai::OpenAi),
            _ => None,
        }
    }
    /// Configuration rejects a route whose protocol cannot serve its task.
    pub(crate) fn supports(self, task: &str) -> bool {
        match task {
            "micro" | "dream" => true,
            "embedding" => self.embedding().is_some(),
            "rerank" => self.rerank().is_some(),
            _ => false,
        }
    }
}

/// One structured completion. `schema` is the JSON Schema for the drafts
/// object, or `None` for the JSON-mode/text fallback.
pub(crate) struct Chat<'a> {
    pub system: &'a str,
    pub user: &'a str,
    pub schema: Option<&'a Value>,
}

/// Untrusted completion text. Truncation is reported before content.
pub(crate) struct Reply {
    pub content: Option<String>,
    pub truncated: bool,
}

pub(crate) trait Wire: Sync {
    fn base<'a>(&self, provider: &'a Provider) -> &'a str {
        provider.base_url.trim_end_matches('/')
    }
    /// Credential placement. Values never enter errors or logs.
    fn auth(&self, key: &str) -> Vec<(&'static str, String)> {
        vec![("Authorization", format!("Bearer {key}"))]
    }
    fn headers(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }
    fn models_path(&self, provider: &Provider) -> String;
    /// Model names from a discovery response, if it has the expected shape.
    fn models(&self, response: &Value) -> Option<Vec<String>>;
}

pub(crate) trait ChatProvider: Wire {
    fn chat_path(&self, provider: &Provider) -> String;
    fn chat_body(&self, provider: &Provider, chat: &Chat<'_>) -> Value;
    fn chat_reply(&self, response: &Value) -> Reply;
}

pub(crate) trait EmbeddingProvider: Wire {
    fn embed_path(&self, provider: &Provider, count: usize) -> String;
    fn embed_body(&self, provider: &Provider, inputs: &[Value], query: bool) -> Value;
    /// Normalize to the OpenAI `{"data":[{"index","embedding"}]}` shape that
    /// the embedding validator checks. Unknown shapes pass through and fail
    /// validation there.
    fn embed_reply(&self, response: Value) -> Value;
}

pub(crate) trait RerankProvider: Wire {
    fn rerank_path(&self, provider: &Provider) -> String;
    fn rerank_body(&self, provider: &Provider, query: &str, docs: &[String]) -> Value;
    fn rerank_reply(&self, response: &Value, count: usize) -> Result<Vec<f32>>;
}

fn indexed(vectors: Vec<Value>) -> Value {
    json!({"data": vectors
        .into_iter()
        .enumerate()
        .map(|(index, embedding)| json!({"index":index,"embedding":embedding}))
        .collect::<Vec<_>>()})
}

const MAX_MODELS: usize = 256;

fn names<'a>(items: impl Iterator<Item = &'a Value>, field: &str) -> Vec<String> {
    items
        .filter_map(|item| item[field].as_str())
        .filter(|name| name.len() <= 256 && !name.chars().any(char::is_control))
        .take(MAX_MODELS)
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(protocol: &str) -> Provider {
        serde_json::from_value(json!({"base_url":"http://127.0.0.1:1/v1","model":"m",
            "protocol":protocol,"keep_alive":null}))
        .unwrap()
    }

    #[test]
    fn protocol_names_and_capabilities_are_stable() {
        for (name, embed, rerank) in [
            ("openai", true, true),
            ("ollama", true, false),
            ("anthropic", false, false),
            ("gemini", true, false),
        ] {
            let p: Protocol = serde_json::from_value(json!(name)).unwrap();
            assert_eq!(p.name(), name);
            assert!(p.supports("micro") && p.supports("dream"));
            assert_eq!(p.supports("embedding"), embed);
            assert_eq!(p.supports("rerank"), rerank);
            assert!(!p.supports("other"));
        }
        assert!(serde_json::from_value::<Protocol>(json!("OpenAI")).is_err());
        assert_eq!(Protocol::default(), Protocol::OpenAi);
    }

    #[test]
    fn auth_headers_are_protocol_specific() {
        let bearer = Protocol::OpenAi.chat().auth("k");
        assert_eq!(bearer, vec![("Authorization", "Bearer k".to_string())]);
        assert_eq!(Protocol::Ollama.chat().auth("k"), bearer);
        assert_eq!(
            Protocol::Anthropic.chat().auth("k"),
            vec![("x-api-key", "k".to_string())]
        );
        assert_eq!(
            Protocol::Anthropic.chat().headers(),
            &[("anthropic-version", "2023-06-01")]
        );
        assert_eq!(
            Protocol::Gemini.chat().auth("k"),
            vec![("x-goog-api-key", "k".to_string())]
        );
        // Ollama native endpoints live at the server root even if the
        // configured base points at its OpenAI-compatible `/v1`.
        let ollama = provider("ollama");
        assert_eq!(Protocol::Ollama.chat().base(&ollama), "http://127.0.0.1:1");
        assert_eq!(Protocol::Ollama.chat().chat_path(&ollama), "/api/chat");
    }
}
