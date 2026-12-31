//! Structured receipts carry only what the model could actually see.
use super::{Session, tool_result};
use evernook_memory::{
    compact_context, fact_key, han_bigrams, is_fact_key, map_markdown, object_query,
    render_fact_markdown, render_recall_markdown, topic_markdown,
};
use evernook_storage::{
    Result,
    lexical::{normalize, query_grams},
};
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::HashSet, sync::LazyLock};

const LAYERS: [&str; 6] = ["soul", "user", "active", "care", "memories", "evidence"];

fn rows(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

// A shared property name can retrieve independent locations. Keep unrelated
// originals if pinned, excerpted, or still referenced by any retained record.
fn focus_place(bundle: &mut Value, query: &str) {
    static LOOKUP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([\u3400-\u4dbf\u4e00-\u9fff]{3,32})\s*(地点|地址|集合点|位置)$").unwrap()
    });
    static STATEMENT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^([\u3400-\u4dbf\u4e00-\u9fff]{3,32})的(地点|地址|集合点|位置)(?:是|为|在|:)\s*[^，,。！？!?；;\n]{1,64}[。.]?$").unwrap()
    });
    if query.contains(['和', '与', '及', '或'])
        || ["分别", "还有", "所有", "全部"]
            .iter()
            .any(|t| query.contains(t))
    {
        return;
    }
    let query = object_query(query);
    let Some(lookup) = LOOKUP.captures(&query) else {
        return;
    };
    let subject = &lookup[1];
    let pairs = han_bigrams(subject, false);
    let mut matched = false;
    let mut omit = HashSet::new();
    let mut copies = HashSet::new();
    for row in rows(&bundle["memories"]).filter(|r| r["kind"] == "fact") {
        let Some(text) = row["text"].as_str() else {
            continue;
        };
        let normalized = normalize(text);
        let Some(stmt) = STATEMENT.captures(&normalized) else {
            continue;
        };
        if stmt[2] != lookup[2] {
            continue;
        }
        let name = &stmt[1];
        if name.contains(subject) {
            matched = true;
        }
        if ["这", "那", "该", "本次", "同一", "上述", "更正", "补充"]
            .iter()
            .any(|p| name.starts_with(p))
            || name.contains(['和', '与', '及', '或'])
            || !pairs.is_disjoint(&han_bigrams(text, false))
        {
            continue;
        }
        let Some(id) = row["id"].as_str() else {
            continue;
        };
        omit.insert(id.to_owned());
        for source in rows(&row["sources"]) {
            copies.insert((source["id"].clone(), row["text"].clone()));
        }
    }
    if !matched || omit.is_empty() {
        return;
    }
    if let Some(memories) = bundle["memories"].as_array_mut() {
        memories.retain(|row| !row["id"].as_str().is_some_and(|id| omit.contains(id)));
    }
    let kept: HashSet<Value> = LAYERS[..5]
        .iter()
        .flat_map(|k| rows(&bundle[*k]))
        .flat_map(|row| rows(&row["sources"]))
        .map(|s| s["id"].clone())
        .collect();
    if let Some(evidence) = bundle["evidence"].as_array_mut() {
        evidence.retain(|row| {
            row["pinned"] == true
                || row["excerpt"] == true
                || kept.contains(&row["id"])
                || !copies.contains(&(row["id"].clone(), row["text"].clone()))
        });
    }
}

fn current_item(bundle: &Value, keys: &[String], query: &str, rendered: &str) -> Option<Value> {
    if bundle["truncated"] != false
        || ["soul", "active", "care"]
            .iter()
            .any(|k| rows(&bundle[*k]).next().is_some())
    {
        return None;
    }
    let mut items = rows(&bundle["memories"]).chain(rows(&bundle["user"]));
    let row = items.next()?;
    let is_fact = rows(&bundle["memories"]).next().is_some();
    if items.next().is_some() || is_fact && (keys.len() != 1 || keys[0] != fact_key(row)?) {
        return None;
    }
    let sources: HashSet<_> = rows(&row["sources"])
        .filter_map(|source| source["id"].as_str())
        .collect();
    if sources.is_empty()
        || rows(&bundle["evidence"]).any(|r| {
            r["pinned"] == true || !r["id"].as_str().is_some_and(|id| sources.contains(id))
        })
    {
        return None;
    }
    let text = row["text"].as_str()?;
    let body = normalize(text);
    (rendered.contains(text) && query_grams(query).iter().any(|term| body.contains(term)))
        .then(|| json!({"kind":if is_fact {"fact"} else {"user"},"text":text}))
}

fn history(args: &Value, bundle: &Value) -> Option<Value> {
    let slot = args["slot"].as_str()?;
    let fact = &bundle["fact"];
    let key = fact_key(fact)?;
    if args["previous"] != true
        || args["include_quotes"] != true
        || !is_fact_key(slot)
        || slot == key
        || bundle["truncated"] != false
    {
        return None;
    }
    let sources = fact["sources"].as_array()?;
    let quotes = bundle["quotes"].as_array()?;
    if quotes.is_empty() || sources.len() != quotes.len() {
        return None;
    }
    fn span(row: &Value) -> Option<(&str, u64, u64)> {
        let start = row["start"].as_u64()?;
        let end = row["end"].as_u64()?;
        (start < end).then_some((row["id"].as_str()?, start, end))
    }
    let mut spans: HashSet<_> = sources.iter().map(span).collect::<Option<_>>()?;
    let mut visible = Vec::new();
    for quote in quotes {
        if !spans.remove(&span(quote)?) {
            return None;
        }
        visible.push(
            json!({"id":quote["id"],"role":quote["role"].as_str()?,"start":quote["start"],
            "end":quote["end"],"text":quote["text"].as_str()?}),
        );
    }
    Some(
        json!({"history":{"slot":slot,"fact_key":key,"text":fact["text"].as_str()?,"quotes":visible}}),
    )
}

pub(super) fn invalid_topic(markdown: bool) -> Result<Value> {
    let recovery = "原请求未限定主题时，可省略 topic 重试。原请求明确限定主题时，仅用已知的同一账本主题名重试，无法确定时请用户澄清。";
    let mut reply = json!({"exhausted":false,"empty_reason":"invalid_topic","recovery":recovery});
    let text = if markdown {
        let note = format!("指定的 topic 无效（invalid_topic）。{recovery}");
        reply["markdown"] = json!(note);
        note
    } else {
        serde_json::to_string_pretty(&reply)?
    };
    Ok(tool_result(text, Some(reply)))
}

impl Session<'_> {
    pub(super) fn present(
        &self,
        name: &str,
        args: &Value,
        budget: usize,
        mut bundle: Value,
    ) -> Result<Value> {
        let mut keys = Vec::new();
        match name {
            "memory_map" => return Ok(tool_result(map_markdown(&bundle, budget), None)),
            "read_topic" => {
                let rendered = topic_markdown(&bundle, budget, self.matched.then_some(&mut keys));
                let receipt = (!keys.is_empty()).then(|| json!({"fact_keys":keys}));
                return Ok(tool_result(rendered, receipt));
            }
            "read_fact" => {
                let (rendered, truncated) = render_fact_markdown(&bundle, budget);
                if truncated && args["previous_for"].is_string() {
                    let (notice, _) = render_fact_markdown(&json!({"truncated":true}), budget);
                    return Ok(tool_result(notice, None));
                }
                let receipt = if self.matched && !truncated {
                    history(args, &bundle)
                } else {
                    None
                };
                return Ok(tool_result(rendered, receipt));
            }
            _ => {}
        }
        let query = args["query"].as_str().unwrap_or_default();
        let slim = matches!(args["detail"].as_str(), Some("index" | "summary"));
        let historical = args["as_of"].is_string() || bundle["as_of"].is_string();
        let general = self.compact && args["topic"].is_null() && !historical && !slim;
        if general {
            focus_place(&mut bundle, query);
        }
        let markdown = args["format"] == "markdown";
        let (mut reply, text) = if markdown {
            let (rendered, truncated) =
                render_recall_markdown(&bundle, budget, self.matched.then_some(&mut keys));
            let mut result = json!({"markdown":rendered});
            if truncated {
                result["truncated"] = json!(true);
            }
            (result, Some(rendered))
        } else {
            (
                if self.compact && !slim {
                    compact_context(&bundle)
                } else {
                    bundle.clone()
                },
                None,
            )
        };
        for field in ["as_of", "detail"] {
            if bundle[field].is_string() {
                reply[field] = bundle[field].clone();
            }
        }
        if LAYERS
            .iter()
            .all(|k| bundle[*k].as_array().is_none_or(Vec::is_empty))
        {
            let limited = bundle["truncated"] == true;
            reply["exhausted"] = json!(!limited);
            reply["empty_reason"] = json!(if limited {
                "result_limited"
            } else {
                "no_visible_results"
            });
        }
        let rendered = match text {
            Some(text) => text,
            None => serde_json::to_string_pretty(&reply)?,
        };
        if self.matched && !markdown {
            for key in rows(&reply["memories"]).filter_map(fact_key) {
                if !keys.iter().any(|k| k == key) {
                    keys.push(key.into());
                }
            }
        }
        if !keys.is_empty() {
            reply["fact_keys"] = json!(keys);
        }
        if general
            && self.matched
            && reply["truncated"] != true
            && let [slot] = keys.as_slice()
            && let Some(check) = evernook_memory::previous_request(query, &bundle)
            && check["slot"] == *slot
        {
            reply["previous_check"] =
                json!({"slot":slot,"query":query,"include_quotes":check["include_quotes"]});
        }
        if general
            && self.matched
            && reply["truncated"] != true
            && let Some(item) = current_item(&bundle, &keys, query, &rendered)
        {
            reply["current_item"] = item;
        }
        Ok(tool_result(rendered, Some(reply)))
    }
}
