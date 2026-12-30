//! Native Ollama API: `/api/chat` with `format` (JSON Schema or `"json"`),
//! `/api/embed`, `/api/tags`, plus `keep_alive` and `options.num_ctx`.
use super::{Chat, ChatProvider, EmbeddingProvider, Reply, Wire, indexed, names};
use crate::providers::Provider;
use serde_json::{Map, Value, json};

pub(super) struct Ollama;

impl Ollama {
    fn options(provider: &Provider, chat: bool) -> Map<String, Value> {
        let mut options = Map::new();
        if chat {
            options.insert("temperature".into(), provider.temperature());
            options.insert("num_predict".into(), json!(provider.max_tokens()));
        }
        if let Some(num_ctx) = provider.num_ctx {
            options.insert("num_ctx".into(), json!(num_ctx));
        }
        options
    }
    fn finish(provider: &Provider, mut body: Value, options: Map<String, Value>) -> Value {
        if !options.is_empty() {
            body["options"] = Value::Object(options);
        }
        if let Some(keep_alive) = &provider.keep_alive {
            body["keep_alive"] = json!(keep_alive);
        }
        body
    }
}

impl Wire for Ollama {
    fn base<'a>(&self, provider: &'a Provider) -> &'a str {
        let base = provider.base_url.trim_end_matches('/');
        base.strip_suffix("/v1").unwrap_or(base)
    }
    fn models_path(&self, _: &Provider) -> String {
        "/api/tags".into()
    }
    fn models(&self, response: &Value) -> Option<Vec<String>> {
        Some(names(response["models"].as_array()?.iter(), "name"))
    }
}

impl ChatProvider for Ollama {
    fn chat_path(&self, _: &Provider) -> String {
        "/api/chat".into()
    }
    fn chat_body(&self, provider: &Provider, chat: &Chat<'_>) -> Value {
        let mut body = json!({"model":provider.model,"stream":false,
            "messages":[{"role":"system","content":chat.system},{"role":"user","content":chat.user}]});
        if let Some(schema) = chat.schema {
            body["format"] = schema.clone();
        } else if provider.json_mode {
            body["format"] = json!("json");
        }
        if let Some(thinking) = provider.thinking {
            body["think"] = json!(thinking);
        }
        Self::finish(provider, body, Self::options(provider, true))
    }
    fn chat_reply(&self, response: &Value) -> Reply {
        // Reasoning arrives separately in `message.thinking` and is ignored.
        Reply {
            truncated: response["done_reason"] == "length",
            content: response["message"]["content"].as_str().map(str::to_owned),
        }
    }
}

impl EmbeddingProvider for Ollama {
    fn embed_path(&self, _: &Provider, _: usize) -> String {
        "/api/embed".into()
    }
    fn embed_body(&self, provider: &Provider, inputs: &[Value], _: bool) -> Value {
        let body = json!({"model":provider.model,"input":inputs});
        Self::finish(provider, body, Self::options(provider, false))
    }
    fn embed_reply(&self, mut response: Value) -> Value {
        match response.get_mut("embeddings").map(Value::take) {
            Some(Value::Array(vectors)) => indexed(vectors),
            _ => response,
        }
    }
}
