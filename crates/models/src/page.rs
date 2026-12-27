//! The model sees a deliberately small projection of a prepared page. Never
//! serialize storage rows directly: slots, dependencies and offsets stay local.
use crate::{
    SOURCE_WINDOW, prompt,
    providers::{Provider, Router},
    runs::tier_name,
    transport::SUMMARY_BYTES,
};
use evernook_memory::{redact_for_egress, source_span};
use evernook_storage::Result;
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    sync::LazyLock,
};

#[derive(Debug)]
pub struct Source {
    pub id: String,
    pub role: String,
    pub text: String,
    pub local_at: String,
    pub offset: usize,
    pub privacy: i64,
}

impl Source {
    pub fn preview(&self, remote: bool) -> Result<String> {
        source_span(
            &self.text,
            self.offset,
            (self.offset + SOURCE_WINDOW).min(self.text.chars().count()),
            remote,
        )
    }
    pub fn page_key(&self) -> String {
        if self.offset == 0 {
            self.id.clone()
        } else {
            format!("{}@{}", self.id, self.offset)
        }
    }
}

#[derive(Default)]
pub struct Page {
    pub sources: Vec<Source>,
    pub facts: Vec<Value>,
    pub active: Vec<Value>,
    pub history: Vec<Value>,
    pub basis: BTreeSet<String>,
    pub pairs: HashMap<String, String>,
}

pub fn preview(text: &str, remote: bool, width: usize) -> Result<String> {
    if remote {
        Ok(redact_for_egress(text)?.chars().take(width).collect())
    } else {
        Ok(text.chars().take(width).collect())
    }
}

#[derive(Default)]
struct Request {
    payload: Value,
    aliases: HashMap<(String, String), String>,
}

const INVALID: &str = "invalid_model_response";

impl Request {
    fn slot(&mut self, kind: &str, remote: bool, idx: usize, slot: &str) -> String {
        if !remote {
            return slot.into();
        }
        let alias = format!("existing_{idx}");
        self.aliases
            .insert((kind.into(), alias.clone()), slot.into());
        alias
    }
    fn decode(&self, response: Value) -> Result<Vec<Value>> {
        static THINK: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?is)^\s*<think\b[^>]*>.*?</think>\s*").unwrap());
        static FENCE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?is)^\x60{3}(?:json)?\s*(.*?)\s*\x60{3}$").unwrap());
        let choice = &response["choices"][0];
        if choice["finish_reason"] == "length" {
            return Err("model_output_truncated".into());
        }
        let content = choice["message"]["content"]
            .as_str()
            .filter(|s| s.chars().count() <= 65536)
            .ok_or(INVALID)?;
        let cleaned = THINK.replace(content, "");
        let cleaned = cleaned.trim().trim_start_matches('\u{feff}');
        let data = FENCE
            .captures(cleaned)
            .and_then(|c| c.get(1))
            .map_or(cleaned, |c| c.as_str());
        let mut parsed: Value = serde_json::from_str(data).map_err(|_| INVALID)?;
        let mut drafts = parsed
            .get_mut("drafts")
            .and_then(Value::as_array_mut)
            .map(std::mem::take)
            .ok_or(INVALID)?;
        if drafts.len() > 12 || !drafts.iter().all(Value::is_object) {
            return Err(INVALID.into());
        }
        for draft in &mut drafts {
            if let (Some(kind), Some(slot)) = (draft["kind"].as_str(), draft["slot"].as_str())
                && let Some(original) = self.aliases.get(&(kind.into(), slot.into()))
            {
                draft["slot"] = json!(original);
            }
        }
        Ok(drafts)
    }
}

impl Page {
    pub fn context_ids(&self) -> impl Iterator<Item = &str> {
        self.facts
            .iter()
            .chain(&self.active)
            .chain(&self.history)
            .filter_map(|item| item["id"].as_str())
    }

    fn build(
        &self,
        task: &str,
        privacy: i64,
        provider: &Provider,
        facts: &[Value],
    ) -> Result<Request> {
        let remote = provider.remote;
        if !matches!(privacy, 0 | 1)
            || (remote && privacy != 0)
            || self.sources.iter().any(|source| source.privacy != privacy)
            || facts
                .iter()
                .chain(&self.active)
                .chain(&self.history)
                .any(|item| item["privacy"] != privacy)
        {
            return Err("unsafe_model_input".into());
        }
        let mut req = Request::default();
        let mut sources = Vec::new();
        for source in &self.sources {
            let day = source.local_at.get(..10).unwrap_or("");
            sources.push(
                json!({"id":source.id,"role":source.role,"day":day,"text":source.preview(remote)?}),
            );
        }
        let mut heads = Vec::new();
        for (index, fact) in facts.iter().enumerate() {
            let slot = req.slot(
                "fact",
                remote,
                index,
                fact["slot"].as_str().ok_or("invalid_model_task")?,
            );
            let item = if fact["action"] == "dispute" {
                json!({"id":fact["id"],"slot":slot,"status":"disputed","text":""})
            } else {
                json!({"id":fact["id"],"slot":slot,"text":preview(fact["body"].as_str().ok_or("invalid_model_task")?,remote,360)?})
            };
            heads.push(item);
        }
        let mut active = Vec::new();
        let prefix = format!("{}:", tier_name(privacy));
        for (index, item) in self.active.iter().enumerate() {
            let raw = item["slot"].as_str().ok_or("invalid_model_task")?;
            let slot = req.slot(
                "active",
                remote,
                index,
                raw.strip_prefix(&prefix).unwrap_or(raw),
            );
            active.push(json!({"slot":slot,"text":preview(item["body"].as_str().ok_or("invalid_model_task")?,remote,240)?}));
        }
        let mut history = Vec::new();
        for item in &self.history {
            history.push(json!({"id":item["id"],"kind":item["kind"],"topic":item["topic"],"day":item["day"],
                "source_ids":item["source_ids"],"text":preview(item["body"].as_str().ok_or("invalid_model_task")?,remote,420)?}));
        }
        let input = json!({"sources":sources,"fact_heads":heads,"active_items":active,"background":history});
        req.payload = json!({"model":provider.model,"temperature":0,"max_tokens":2400,
            "messages":[{"role":"system","content":prompt::system(task)?},{"role":"user","content":input.to_string()}]});
        if provider.json_mode {
            req.payload["response_format"] = json!({"type":"json_object"});
        }
        if let Some(thinking) = provider.thinking {
            req.payload["thinking"] = json!({"type":if thinking{"enabled"}else{"disabled"}});
        }
        Ok(req)
    }

    pub fn fits(&self, task: &str, privacy: i64, provider: &Provider, facts: &[Value]) -> bool {
        self.build(task, privacy, provider, facts)
            .is_ok_and(|r| r.payload.to_string().len() <= SUMMARY_BYTES)
    }

    pub fn summarize(&self, router: &Router, task: &str, privacy: i64) -> Result<Vec<Value>> {
        let provider = router
            .selected(task, privacy, false)
            .ok_or("provider_unconfigured")?;
        let request = self.build(task, privacy, provider, &self.facts)?;
        request.decode(router.request(provider, &request.payload, false, false)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn remote() -> Provider {
        serde_json::from_value(
            json!({"base_url":"https://synthetic.invalid","model":"fixture",
            "remote":true,"json_mode":true,"thinking":false}),
        )
        .unwrap()
    }
    fn response(text: &str) -> Value {
        json!({"choices":[{"message":{"content":text}}]})
    }
    #[test]
    fn request_hides_raw_metadata_and_pii_across_windows_and_decodes_only_aliases() -> Result<()> {
        let text = format!("{} fixture@example.org", "甲".repeat(550));
        let mut page = Page {
            sources: vec![Source {
                id: "source".into(),
                role: "user".into(),
                text,
                local_at: "2025-04-09T12:12:00+08:00".into(),
                offset: 0,
                privacy: 0,
            }],
            facts: vec![
                json!({"id":"a","body":"联系 fixture@example.org","action":"assert","slot":"sensitive-id","privacy":0}),
                json!({"id":"b","body":"disputed-private-body","action":"dispute","slot":"hidden-slot","privacy":0}),
            ],
            active: vec![
                json!({"id":"c","body":"核对时间","slot":"normal:sensitive-action","privacy":0}),
            ],
            ..Page::default()
        };
        for offset in [0, 560] {
            page.sources[0].offset = offset;
            let req = page.build("dream", 0, &remote(), &page.facts)?;
            let body = &req.payload["messages"][1]["content"].as_str().unwrap();
            assert!(!body.contains("fixture"));
            assert!(!body.contains("example.org"));
            assert!(!body.contains("sensitive"));
            assert!(!body.contains("disputed-private-body"));
            assert!(!body.contains("offset"));
            assert!(body.contains("[redacted]"));
            assert!(body.contains("2025-04-09"));
            assert_eq!(req.payload["response_format"]["type"], "json_object");
            assert_eq!(req.payload["thinking"]["type"], "disabled");
            let content = "<think>internal</think>\u{feff}\x60\x60\x60json\n{\"drafts\":[{\"kind\":\"fact\",\"slot\":\"existing_0\"},{\"kind\":\"active\",\"slot\":\"existing_0\"}]}\n\x60\x60\x60";
            let rows = req.decode(response(content))?;
            assert_eq!(rows[0]["slot"], "sensitive-id");
            assert_eq!(rows[1]["slot"], "sensitive-action");
        }
        page.sources[0].privacy = 1;
        assert!(page.build("dream", 0, &remote(), &page.facts).is_err());
        assert!(page.build("dream", 1, &remote(), &page.facts).is_err());
        page.sources[0].privacy = 0;
        page.sources[0].text.push_str(" secret=synthetic");
        page.sources[0].offset = 0;
        assert!(page.build("micro", 0, &remote(), &page.facts).is_err());
        Ok(())
    }
    #[test]
    fn reject_untrusted_malformed_and_truncated_model_content() {
        let request = Request::default();
        for raw in [
            "[]",
            "{}",
            "{\"drafts\":[\"unexpected\"]}",
            "nonsense",
            "prefix {\"drafts\":[]}",
        ] {
            assert_eq!(request.decode(response(raw)).unwrap_err().0, INVALID);
        }
        assert!(
            request
                .decode(response(&json!({"drafts":vec![json!({});13]}).to_string()))
                .is_err()
        );
        assert_eq!(
            request
                .decode(json!({"choices":[{"finish_reason":"length"}]}))
                .unwrap_err()
                .0,
            "model_output_truncated"
        );
    }
}
