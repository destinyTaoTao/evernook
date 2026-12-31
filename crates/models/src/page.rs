//! The model sees a deliberately small projection of a prepared page. Never
//! serialize storage rows directly: slots, dependencies and offsets stay local.
use crate::{
    SOURCE_WINDOW, prompt,
    provider::{Chat, Protocol, schema},
    providers::{Provider, Router},
    runs::tier_name,
    transport::{Call, SUMMARY_BYTES, may_start},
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
    /// RFC 3339 snapshot start from selection (for clock-rollback checks).
    pub start: Option<String>,
    /// RFC 3339 instant from selection after which the prepared context may
    /// be stale or the lease lost. No retry starts after it.
    pub deadline: Option<String>,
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
    protocol: Protocol,
    structured: bool,
}

#[derive(serde::Serialize)]
struct Input {
    active_items: Vec<Value>,
    background: Vec<Value>,
    fact_heads: Vec<Value>,
    sources: Vec<Value>,
}

// The input is serialized twice: once as JSON and again as message content.
// Count the escaped item without its enclosing string quotes, plus its comma.
fn remove_item<T>(rows: &mut Vec<T>, projected: &mut Vec<Value>, index: usize) -> usize {
    rows.remove(index);
    let item = projected.remove(index);
    Value::String(item.to_string()).to_string().len() - 2 + usize::from(!rows.is_empty())
}

const INVALID: &str = "invalid_model_response";

pub(crate) fn decode_json_object(protocol: Protocol, response: Value) -> Result<Value> {
    static THINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)^\s*<think\b[^>]*>.*?</think>\s*").unwrap());
    static FENCE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)^\x60{3}(?:json)?\s*(.*?)\s*\x60{3}$").unwrap());
    let reply = protocol.chat().chat_reply(&response);
    if reply.truncated {
        return Err("model_output_truncated".into());
    }
    let content = reply
        .content
        .filter(|s| s.chars().count() <= 65536)
        .ok_or(INVALID)?;
    let content = content.trim_start().trim_start_matches('\u{feff}');
    let cleaned = THINK.replace(content, "");
    let cleaned = cleaned.trim().trim_start_matches('\u{feff}').trim();
    let data = FENCE
        .captures(cleaned)
        .and_then(|c| c.get(1))
        .map_or(cleaned, |c| c.as_str());
    let parsed: Value = serde_json::from_str(data).map_err(|_| INVALID)?;
    if !parsed.is_object() {
        return Err(INVALID.into());
    }
    Ok(parsed)
}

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
        let mut parsed = decode_json_object(self.protocol, response)?;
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

    fn project(
        &self,
        task: &str,
        privacy: i64,
        provider: &Provider,
        facts: &[Value],
        structured: bool,
    ) -> Result<(Request, Input)> {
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
        let input = Input {
            sources,
            fact_heads: heads,
            active_items: active,
            background: history,
        };
        let system = prompt::system_for(task, provider.prompt_profile())?;
        let user = serde_json::to_string(&input)?;
        let schema = if structured {
            Some(schema::drafts(task).ok_or("invalid_model_task")?)
        } else {
            None
        };
        let chat = Chat {
            system: &system,
            user: &user,
            schema: schema.as_ref(),
        };
        req.protocol = provider.protocol();
        req.structured = structured;
        req.payload = req.protocol.chat().chat_body(provider, &chat);
        Ok((req, input))
    }

    fn build(
        &self,
        task: &str,
        privacy: i64,
        provider: &Provider,
        facts: &[Value],
    ) -> Result<Request> {
        self.project(task, privacy, provider, facts, provider.structured())
            .map(|(request, _)| request)
    }

    pub fn fit_budget(&mut self, task: &str, privacy: i64, provider: &Provider, anchors: usize) {
        // Validation failures must still go through the worker's normal
        // audited failure path. Never omit a source to bypass a refusal.
        // Budget with the schema: the plain fallback is never larger.
        let Ok((request, mut input)) =
            self.project(task, privacy, provider, &self.facts, provider.structured())
        else {
            return;
        };
        let mut bytes = request.payload.to_string().len();
        if task == "dream" {
            // The prefix holds cited windows (including nonzero offsets).
            // Keep it intact and prefer the newest of the recent messages.
            while bytes > SUMMARY_BYTES && self.sources.len() > anchors + 1 {
                bytes -= remove_item(&mut self.sources, &mut input.sources, anchors);
            }
        } else {
            // Only retained windows get a progress receipt, so the next claim
            // can resume the rest in order, including the full deferred turn.
            while bytes > SUMMARY_BYTES && self.sources.len() > 2 {
                let last = self.sources.len() - 1;
                let paired =
                    self.pairs.get(&self.sources[last].id) == Some(&self.sources[last - 1].id);
                bytes -= remove_item(&mut self.sources, &mut input.sources, last);
                if paired {
                    bytes -= remove_item(&mut self.sources, &mut input.sources, last - 1);
                }
            }
        }
        // Keep the newest head so missing fact_versions still requires review.
        for (rows, projected, keep) in [
            (&mut self.active, &mut input.active_items, 0),
            (&mut self.facts, &mut input.fact_heads, 1),
            (&mut self.history, &mut input.background, 0),
        ] {
            while bytes > SUMMARY_BYTES && rows.len() > keep {
                bytes -= remove_item(rows, projected, rows.len() - 1);
            }
        }
    }

    pub fn fits(&self, task: &str, privacy: i64, provider: &Provider, facts: &[Value]) -> bool {
        self.build(task, privacy, provider, facts)
            .is_ok_and(|r| r.payload.to_string().len() <= SUMMARY_BYTES)
    }

    pub fn summarize(
        &self,
        router: &Router,
        task: &str,
        privacy: i64,
        verify: Option<&dyn Fn() -> bool>,
    ) -> Result<Vec<Value>> {
        let provider = router
            .selected(task, privacy, false)
            .ok_or("provider_unconfigured")?;
        let deadline = self.deadline.as_deref();
        let request = self.build(task, privacy, provider, &self.facts)?;
        match router.call(
            provider,
            &Call::chat(provider, &request.payload, deadline, verify),
        ) {
            Ok(response) => request.decode(response),
            // The endpoint refused the schema without processing it: retry
            // once in JSON mode or plain text, still within lease/deadline.
            Err(failure)
                if request.structured && failure.rejected() && may_start(deadline, verify) =>
            {
                let (plain, _) = self.project(task, privacy, provider, &self.facts, false)?;
                let response = router.call(
                    provider,
                    &Call::chat(provider, &plain.payload, deadline, verify),
                )?;
                plain.decode(response)
            }
            Err(failure) => Err(failure.into()),
        }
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
            let bom_before_think = "\u{feff}<think>reasoning</think>\n{\"drafts\":[{\"kind\":\"fact\",\"slot\":\"existing_0\"}]}";
            let bom_rows = req.decode(response(bom_before_think))?;
            assert_eq!(bom_rows.len(), 1);
            assert_eq!(bom_rows[0]["slot"], "sensitive-id");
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
