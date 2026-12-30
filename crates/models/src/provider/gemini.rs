//! Google Gemini API (`v1beta`). The key travels in `x-goog-api-key`, never
//! in the URL, so it cannot leak through URL logging. The model name is a
//! validated path segment.
use super::{Chat, ChatProvider, EmbeddingProvider, Reply, Wire, indexed, names};
use crate::providers::Provider;
use serde_json::{Value, json};

pub(super) struct Gemini;

/// `responseSchema` takes an OpenAPI subset: drop keywords it rejects.
fn subset(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(k, _)| {
                    !matches!(
                        k.as_str(),
                        "additionalProperties" | "pattern" | "minLength" | "maxLength"
                    )
                })
                .map(|(k, v)| (k.clone(), subset(v)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(subset).collect()),
        other => other.clone(),
    }
}

fn prefix(provider: &Provider) -> &'static str {
    let base = provider.base_url.trim_end_matches('/');
    match base
        .parse::<ureq::http::Uri>()
        .ok()
        .map(|uri| uri.path().to_owned())
    {
        Some(path) if path.is_empty() || path == "/" => "/v1beta",
        _ => "",
    }
}

impl Wire for Gemini {
    fn auth(&self, key: &str) -> Vec<(&'static str, String)> {
        vec![("x-goog-api-key", key.to_owned())]
    }
    fn models_path(&self, provider: &Provider) -> String {
        format!("{}/models", prefix(provider))
    }
    fn models(&self, response: &Value) -> Option<Vec<String>> {
        let mut names = names(response["models"].as_array()?.iter(), "name");
        for name in &mut names {
            if let Some(short) = name.strip_prefix("models/") {
                *name = short.to_owned();
            }
        }
        Some(names)
    }
}

impl ChatProvider for Gemini {
    fn chat_path(&self, provider: &Provider) -> String {
        format!(
            "{}/models/{}:generateContent",
            prefix(provider),
            provider.model
        )
    }
    fn chat_body(&self, provider: &Provider, chat: &Chat<'_>) -> Value {
        let mut config =
            json!({"temperature":provider.temperature(),"maxOutputTokens":provider.max_tokens()});
        if let Some(schema) = chat.schema {
            config["responseMimeType"] = json!("application/json");
            config["responseSchema"] = subset(schema);
        } else if provider.json_mode {
            config["responseMimeType"] = json!("application/json");
        }
        if provider.thinking == Some(false) {
            config["thinkingConfig"] = json!({"thinkingBudget":0});
        }
        json!({"systemInstruction":{"parts":[{"text":chat.system}]},
            "contents":[{"role":"user","parts":[{"text":chat.user}]}],
            "generationConfig":config})
    }
    fn chat_reply(&self, response: &Value) -> Reply {
        let candidate = &response["candidates"][0];
        let content = candidate["content"]["parts"].as_array().and_then(|parts| {
            let text: Vec<&str> = parts
                .iter()
                .filter(|p| p["thought"] != true)
                .filter_map(|p| p["text"].as_str())
                .collect();
            (!text.is_empty()).then(|| text.concat())
        });
        Reply {
            truncated: candidate["finishReason"] == "MAX_TOKENS",
            content,
        }
    }
}

impl EmbeddingProvider for Gemini {
    fn embed_path(&self, provider: &Provider, count: usize) -> String {
        let action = if count <= 1 {
            "embedContent"
        } else {
            "batchEmbedContents"
        };
        format!("{}/models/{}:{action}", prefix(provider), provider.model)
    }
    fn embed_body(&self, provider: &Provider, inputs: &[Value], query: bool) -> Value {
        let model = format!("models/{}", provider.model);
        let task = if query {
            "RETRIEVAL_QUERY"
        } else {
            "RETRIEVAL_DOCUMENT"
        };
        let entry = |text: &Value| json!({"model":model,"taskType":task,"content":{"parts":[{"text":text}]}});
        if inputs.len() == 1 {
            entry(&inputs[0])
        } else {
            json!({"requests": inputs.iter().map(entry).collect::<Vec<_>>()})
        }
    }
    fn embed_reply(&self, mut response: Value) -> Value {
        if let Some(Value::Array(rows)) = response.get_mut("embeddings").map(Value::take) {
            return indexed(
                rows.into_iter()
                    // Untrusted rows: never index mutably into a non-object.
                    .map(|mut row| row.get_mut("values").map_or(Value::Null, Value::take))
                    .collect(),
            );
        }
        if let Some(values) = response
            .get_mut("embedding")
            .and_then(|emb| emb.get_mut("values"))
            .map(Value::take)
        {
            return indexed(vec![values]);
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_schema_drops_unsupported_keywords_recursively() {
        let schema = json!({"type":"object","additionalProperties":false,
            "properties":{"a":{"type":"string","pattern":"^x$"},"b":{"type":"array",
            "items":{"type":"object","additionalProperties":false}}}});
        let out = subset(&schema).to_string();
        assert!(!out.contains("additionalProperties") && !out.contains("pattern"));
        assert!(out.contains("\"items\""));
    }
}
