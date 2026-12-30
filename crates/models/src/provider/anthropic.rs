//! Anthropic Messages API. Structured output uses one forced tool whose
//! `input_schema` is the drafts schema; the fallback is plain text parsed by
//! the same tolerant decoder as every other protocol.
use super::{Chat, ChatProvider, Reply, Wire, names};
use crate::providers::Provider;
use serde_json::{Value, json};

pub(super) struct Anthropic;

const TOOL: &str = "emit_drafts";

impl Wire for Anthropic {
    fn base<'a>(&self, provider: &'a Provider) -> &'a str {
        let base = provider.base_url.trim_end_matches('/');
        base.strip_suffix("/v1").unwrap_or(base)
    }
    fn auth(&self, key: &str) -> Vec<(&'static str, String)> {
        vec![("x-api-key", key.to_owned())]
    }
    fn headers(&self) -> &'static [(&'static str, &'static str)] {
        &[("anthropic-version", "2023-06-01")]
    }
    fn models_path(&self, _: &Provider) -> String {
        "/v1/models".into()
    }
    fn models(&self, response: &Value) -> Option<Vec<String>> {
        Some(names(response["data"].as_array()?.iter(), "id"))
    }
}

impl ChatProvider for Anthropic {
    fn chat_path(&self, _: &Provider) -> String {
        "/v1/messages".into()
    }
    fn chat_body(&self, provider: &Provider, chat: &Chat<'_>) -> Value {
        let mut body = json!({"model":provider.model,"max_tokens":provider.max_tokens(),
            "temperature":provider.temperature(),"system":chat.system,
            "messages":[{"role":"user","content":chat.user}]});
        if let Some(schema) = chat.schema {
            body["tools"] = json!([{"name":TOOL,"description":"Return the memory drafts object.",
                "input_schema":schema}]);
            body["tool_choice"] = json!({"type":"tool","name":TOOL});
        }
        body
    }
    fn chat_reply(&self, response: &Value) -> Reply {
        let blocks = response["content"].as_array();
        let content = blocks
            .and_then(|blocks| {
                blocks
                    .iter()
                    .find(|b| b["type"] == "tool_use" && b["name"] == TOOL)
            })
            .and_then(|block| block["input"].as_object())
            .map(|input| Value::Object(input.clone()).to_string())
            .or_else(|| {
                let text: Vec<&str> = blocks?
                    .iter()
                    .filter(|b| b["type"] == "text")
                    .filter_map(|b| b["text"].as_str())
                    .collect();
                (!text.is_empty()).then(|| text.concat())
            });
        Reply {
            truncated: response["stop_reason"] == "max_tokens",
            content,
        }
    }
}
