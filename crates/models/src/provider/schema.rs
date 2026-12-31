//! JSON Schema for the drafts object. It narrows generation to the shape the
//! decoder and `drafts::checked` accept; it never replaces their validation.
use evernook_memory::TOPICS;
use serde_json::{Value, json};

/// Upper bounds mirror `page::Request::decode` (12 drafts) and
/// `drafts::checked` (1..=12 sources, 2..=8 merge parents, <=12 versions,
/// identifier-shaped slots, fixed topic vocabulary and actions).
pub fn drafts(task: &str) -> Option<Value> {
    let kinds: &[&str] = match task {
        "micro" => &["episode", "active", "fact", "user"],
        "dream" => &["insight", "care", "experience", "soul", "user", "fact"],
        _ => return None,
    };
    let strings = |min: usize, max: usize| json!({"type":"array","minItems":min,"maxItems":max,"items":{"type":"string"}});
    let mut properties = json!({
        "kind": {"type":"string","enum":kinds},
        "slot": {"type":"string","pattern":"^[A-Za-z0-9_.:-]{1,160}$"},
        "text": {"type":"string","minLength":1},
        "topic": {"type":"string","enum":TOPICS},
        "sources": {"type":"array","minItems":1,"maxItems":12,"items":{
            "type":"object",
            "properties":{"id":{"type":"string"},"quote":{"type":"string","minLength":1}},
            "required":["id","quote"],"additionalProperties":false}},
        "action": {"type":"string","enum":["assert","correct","change","dispute","retract","close"]},
        "target": {"type":"string"},
        "valid_at": {"type":"string"},
        "expires_at": {"type":"string"},
        "fact_versions": strings(0, 12),
    });
    if task == "dream" {
        properties["merge_of"] = strings(2, 8);
        properties["merge_subject"] = json!({"type":"string","minLength":1});
    }
    Some(json!({
        "type":"object",
        "properties":{"drafts":{"type":"array","maxItems":12,"items":{
            "type":"object","properties":properties,
            "required":["kind","slot","text","sources"],"additionalProperties":false}}},
        "required":["drafts"],
        "additionalProperties":false
    }))
}

/// JSON Schema for the optional dream contradiction-reflection pass.
pub fn reflection() -> Value {
    json!({
        "type":"object",
        "properties":{"contradictions":{"type":"array","maxItems":8,"items":{
            "type":"object",
            "properties":{
                "target_id":{"type":"string","minLength":1},
                "other_id":{"type":"string","minLength":1},
                "text":{"type":"string","minLength":1},
                "sources":{"type":"array","minItems":2,"maxItems":12,"items":{
                    "type":"object",
                    "properties":{
                        "id":{"type":"string","minLength":1},
                        "quote":{"type":"string","minLength":1}
                    },
                    "required":["id","quote"],
                    "additionalProperties":false
                }}
            },
            "required":["target_id","other_id","text","sources"],
            "additionalProperties":false
        }}},
        "required":["contradictions"],
        "additionalProperties":false
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_is_task_specific_and_matches_decoder_limits() {
        assert!(drafts("embedding").is_none());
        let micro = drafts("micro").unwrap();
        let dream = drafts("dream").unwrap();
        let item = |s: &Value| s["properties"]["drafts"]["items"].clone();
        assert_eq!(micro["properties"]["drafts"]["maxItems"], 12);
        assert_eq!(
            item(&micro)["properties"]["kind"]["enum"],
            json!(["episode", "active", "fact", "user"])
        );
        assert!(item(&micro)["properties"].get("merge_of").is_none());
        assert_eq!(item(&dream)["properties"]["merge_of"]["minItems"], 2);
        assert_eq!(item(&dream)["properties"]["merge_of"]["maxItems"], 8);
        assert_eq!(item(&dream)["properties"]["sources"]["maxItems"], 12);
        assert_eq!(
            item(&dream)["required"],
            json!(["kind", "slot", "text", "sources"])
        );
        assert_eq!(
            item(&dream)["properties"]["topic"]["enum"]
                .as_array()
                .unwrap()
                .len(),
            TOPICS.len()
        );
    }
}
