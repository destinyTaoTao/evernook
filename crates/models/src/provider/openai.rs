//! OpenAI-compatible wire format. The 0.6 request shape is preserved exactly
//! for routes without a schema: OpenAI, DeepSeek, vLLM, LM Studio,
//! llama-server and Ollama's `/v1` all accept it.
use super::{Chat, ChatProvider, EmbeddingProvider, Reply, RerankProvider, Wire, names};
use crate::providers::Provider;
use evernook_storage::Result;
use serde_json::{Value, json};

pub(super) struct OpenAi;

impl Wire for OpenAi {
    fn models_path(&self, _: &Provider) -> String {
        "/models".into()
    }
    fn models(&self, response: &Value) -> Option<Vec<String>> {
        Some(names(response["data"].as_array()?.iter(), "id"))
    }
}

impl ChatProvider for OpenAi {
    fn chat_path(&self, _: &Provider) -> String {
        "/chat/completions".into()
    }
    fn chat_body(&self, provider: &Provider, chat: &Chat<'_>) -> Value {
        let mut body = json!({"model":provider.model,"temperature":provider.temperature(),
            "max_tokens":provider.max_tokens(),
            "messages":[{"role":"system","content":chat.system},{"role":"user","content":chat.user}]});
        if let Some(schema) = chat.schema {
            // Non-strict: optional draft fields cannot satisfy strict mode.
            // llama-server, vLLM, LM Studio and Ollama compile it to a grammar.
            body["response_format"] = json!({"type":"json_schema",
                "json_schema":{"name":"evernook_drafts","strict":false,"schema":schema}});
        } else if provider.json_mode {
            body["response_format"] = json!({"type":"json_object"});
        }
        if let Some(thinking) = provider.thinking {
            body["thinking"] = json!({"type":if thinking {"enabled"} else {"disabled"}});
        }
        body
    }
    fn chat_reply(&self, response: &Value) -> Reply {
        let choice = &response["choices"][0];
        Reply {
            truncated: choice["finish_reason"] == "length",
            content: choice["message"]["content"].as_str().map(str::to_owned),
        }
    }
}

impl EmbeddingProvider for OpenAi {
    fn embed_path(&self, _: &Provider, _: usize) -> String {
        "/embeddings".into()
    }
    fn embed_body(&self, provider: &Provider, inputs: &[Value], _: bool) -> Value {
        json!({"model":provider.model,"input":inputs})
    }
    fn embed_reply(&self, response: Value) -> Value {
        response
    }
}

/// `POST {base}/rerank` as served by llama-server (`/v1/rerank`), vLLM,
/// Jina (`/v1/rerank`) and Cohere (`/v2/rerank`). TEI's bare array reply is
/// also accepted.
impl RerankProvider for OpenAi {
    fn rerank_path(&self, _: &Provider) -> String {
        "/rerank".into()
    }
    fn rerank_body(&self, provider: &Provider, query: &str, docs: &[String]) -> Value {
        json!({"model":provider.model,"query":query,"documents":docs,"top_n":docs.len()})
    }
    fn rerank_reply(&self, response: &Value, count: usize) -> Result<Vec<f32>> {
        const BAD: &str = "invalid_model_response";
        let rows = response["results"]
            .as_array()
            .or_else(|| response.as_array())
            .filter(|rows| rows.len() == count)
            .ok_or(BAD)?;
        let mut scores = vec![None; count];
        for row in rows {
            let index = row["index"]
                .as_u64()
                .filter(|&i| i < count as u64)
                .ok_or(BAD)? as usize;
            let score = row["relevance_score"]
                .as_f64()
                .or_else(|| row["score"].as_f64())
                .filter(|s| s.is_finite() && s.abs() <= 1e6)
                .ok_or(BAD)?;
            if scores[index].replace(score as f32).is_some() {
                return Err(BAD.into());
            }
        }
        Ok(scores.into_iter().map(|s| s.unwrap_or_default()).collect())
    }
}
