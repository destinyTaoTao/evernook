use chrono::Utc;
use evernook_storage::{Result, bounded_text, identifier};
use serde_json::{Value, json};

#[derive(Default)]
pub(super) struct Conversation {
    session: Option<String>,
    seq: u64,
    turn: Option<i64>,
    users: Vec<Value>,
    answer: Option<Value>,
    live: bool,
}

pub(super) struct Turn {
    pub events: Vec<Value>,
    pub live: bool,
}

impl Conversation {
    pub(super) fn started(&self) -> bool {
        self.session.is_some()
    }

    pub(super) fn record(
        &mut self,
        line: &[u8],
        private: bool,
        live_since: Option<i64>,
    ) -> Result<Option<Turn>> {
        if !self.started() && line.is_empty() {
            return Err("dsh_header_required".into());
        }
        let row: Value = serde_json::from_slice(line).map_err(|_| "invalid_dsh_log")?;
        if !row.is_object() {
            return Err("invalid_dsh_record".into());
        }
        let Some(session) = &self.session else {
            if row["type"] != "session"
                || row["version"] != 4
                || row["isSeeded"] != false
                || row.get("parentSession").is_some()
                || row.get("origin").is_some()
                || row["delegationDepth"] != 0
            {
                return Err("unsupported_dsh_session".into());
            }
            let id = row["id"].as_str().ok_or("invalid_identifier")?;
            identifier(id)?;
            self.session = Some(id.to_owned());
            return Ok(None);
        };
        let kind = row["type"].as_str().ok_or("invalid_dsh_sequence")?;
        if row["seq"].as_u64() != Some(self.seq) {
            return Err("invalid_dsh_sequence".into());
        }
        self.seq += 1;
        match kind {
            "tool/call" | "tool/result" => {
                self.answer = None;
                return Ok(None);
            }
            "turn/start" | "turn/end" | "user/message" | "assistant/message" => {}
            _ => return Ok(None),
        }
        let data = &row["data"];
        if !data.is_object() {
            return Err("invalid_dsh_record".into());
        }
        let live = live_since.is_some_and(|since| {
            row["time"]
                .as_i64()
                .is_some_and(|at| at >= since && at <= Utc::now().timestamp_millis())
        });
        self.live &= live;
        match kind {
            "turn/start" => {
                if self.turn.is_some() {
                    return Err("invalid_dsh_turn".into());
                }
                self.turn = Some(data["turn"].as_i64().ok_or("invalid_dsh_turn")?);
                self.live = live;
            }
            "turn/end" => {
                if self.turn.is_none()
                    || data["turn"].as_i64() != self.turn
                    || !data["reason"].is_object()
                {
                    return Err("invalid_dsh_turn".into());
                }
                self.turn = None;
                let mut events = std::mem::take(&mut self.users);
                let answer = self.answer.take();
                if data["reason"]["kind"] == "completed" && !events.is_empty() {
                    events.extend(answer);
                    return Ok(Some(Turn {
                        events,
                        live: self.live,
                    }));
                }
            }
            "user/message" if self.turn.is_some() => {
                if let Some(user) = message(&row, session, "user", private)? {
                    if self.users.len() >= 64 {
                        return Err("dsh_turn_too_large".into());
                    }
                    self.users.push(user);
                }
            }
            "assistant/message" if self.turn.is_some() && self.turn == data["turn"].as_i64() => {
                self.answer = message(&row, session, "assistant", private)?;
            }
            _ => {}
        }
        Ok(None)
    }
}

fn message(row: &Value, session: &str, role: &str, private: bool) -> Result<Option<Value>> {
    let data = &row["data"];
    let user = role == "user";
    let message = if user { data } else { &data["message"] };
    let source = if user { "user" } else { "model" };
    if row["surfaceOp"] != "append"
        || message["role"] != role
        || message["source"]["kind"] != source
    {
        return Ok(None);
    }
    let blocks = message["content"]
        .as_array()
        .filter(|b| b.iter().all(Value::is_object))
        .ok_or("invalid_dsh_message")?;
    if data
        .get("interrupted")
        .is_some_and(|v| !v.is_null() && v != false)
        || blocks
            .iter()
            .any(|b| b["type"] != "text" && (user || b["type"] != "reasoning"))
    {
        return Ok(None);
    }
    let mut text = String::new();
    for block in blocks.iter().filter(|b| b["type"] == "text") {
        text.push_str(block["text"].as_str().ok_or("invalid_dsh_log")?);
    }
    if text.trim().is_empty() {
        return Ok(None);
    }
    let occurred = row["time"]
        .as_i64()
        .filter(|t| *t >= 0)
        .ok_or("invalid_dsh_time")?;
    bounded_text(&text, 64 * 1024, false)?;
    Ok(Some(
        json!({"session":session,"source":format!("dsh-{}",row["seq"]),"role":role,
        "text":text,"occurred_at":occurred,"privacy":u8::from(private)}),
    ))
}
