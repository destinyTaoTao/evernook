//! Evidence and derived receipts commit together. User text is never an instruction.
use crate::*;
use chrono::{DateTime, Datelike, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

pub(crate) const LIMIT: usize = 64 * 1024;
pub(crate) fn main_branch() -> String {
    "main".into()
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Event {
    session: String,
    source: String,
    role: String,
    text: String,
    #[serde(default)]
    occurred_at: Value,
    #[serde(default)]
    privacy: u8,
    #[serde(default)]
    stream: bool,
    #[serde(default = "main_branch")]
    branch: String,
    proposal: Option<String>,
    approve: Option<bool>,
}
impl Event {
    fn parse(value: &Value) -> Result<Self> {
        let mut value = value.clone();
        if let Some(obj) = value.as_object_mut() {
            if obj
                .remove("receipt_details")
                .is_some_and(|v| !v.is_boolean())
            {
                return Err("invalid_arguments".into());
            }
            if obj
                .get("privacy")
                .is_some_and(|v| !matches!(v.as_u64(), Some(0..=2)))
            {
                return Err("invalid_privacy".into());
            }
        }
        serde_json::from_value(value).map_err(|_| "invalid_arguments".into())
    }
    fn source<'a>(&'a self, entry: &'a str) -> [&'a str; 4] {
        [entry, &self.session, &self.branch, &self.source]
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Turn {
    session: String,
    turn: String,
    user: String,
    assistant: String,
    #[serde(default)]
    privacy: u8,
    #[serde(default = "main_branch")]
    branch: String,
    #[serde(default)]
    queued_at: Value,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reference {
    evidence: String,
}

struct Receipt {
    id: String,
    created: bool,
    visible: bool,
}
impl Receipt {
    fn value(self, details: bool) -> Value {
        let mut value = json!({"id":self.id,"saved":true});
        if details {
            value["created"] = json!(self.created);
            value["normal_visible"] = json!(self.visible);
        }
        value
    }
}
fn capture_time(input: &Value) -> Result<(Option<String>, Option<String>)> {
    if input.is_null() {
        return Ok((None, None));
    }
    if let Some(s) = input.as_str() {
        let moment =
            DateTime::parse_from_rfc3339(s).map_err(|_| Error::from("invalid_timestamp"))?;
        let fmt = if moment.timestamp_subsec_micros() == 0 {
            SecondsFormat::Secs
        } else {
            SecondsFormat::Micros
        };
        return Ok((
            Some(timestamp(s)?),
            Some(moment.to_rfc3339_opts(fmt, false)),
        ));
    }
    let moment = input
        .as_i64()
        .and_then(DateTime::<Utc>::from_timestamp_millis)
        .filter(|t| (1..=9999).contains(&t.year()))
        .ok_or("invalid_timestamp")?;
    Ok((
        Some(moment.to_rfc3339_opts(SecondsFormat::Micros, false)),
        None,
    ))
}

pub(crate) fn reject_deleted(db: &Connection, key: [&str; 4]) -> Result<()> {
    if db
        .prepare(
            "SELECT 1 FROM purged_sources WHERE entry=? AND session=? AND branch=? AND source=?",
        )?
        .exists(key)?
    {
        return Err("source_deleted".into());
    }
    Ok(())
}

fn save(
    db: &Connection,
    entry: &str,
    token: Option<&str>,
    mut e: Event,
    queued: &Value,
    idle: Option<bool>,
) -> Result<Receipt> {
    for id in [&e.session, &e.branch, &e.source] {
        identifier(id)?
    }
    bounded_text(&e.text, LIMIT, false)?;
    if !matches!(e.role.as_str(), "user" | "assistant" | "tool") {
        return Err("invalid_event".into());
    }
    let (mut occurred, mut local) = capture_time(&e.occurred_at)?;
    e.occurred_at = json!(occurred);
    if credential_signal(&e.text) {
        e.privacy = 2
    }
    if let Some(proposal) = &e.proposal {
        identifier(proposal)?;
        if e.role != "user" || e.approve.is_none() || e.privacy == 2 {
            return Err("invalid_confirmation".into());
        }
    } else if e.approve.is_some() {
        return Err("invalid_confirmation".into());
    }
    let key = e.source(entry);
    reject_deleted(db, key)?;
    // Queue time is delivery metadata, not part of the immutable source fingerprint.
    if !queued.is_null() {
        (occurred, local) = capture_time(queued)?;
    }
    let detail = serde_json::to_value(&e)?;
    let stamp = if e.privacy == 2 {
        let credential = token.ok_or("sensitive_note")?;
        let mut bytes = b"evernook secret receipt\0".to_vec();
        bytes.extend(canonical(&detail)?);
        mac(credential.as_bytes(), &bytes).to_vec()
    } else {
        fingerprint(db, &detail)?
    };
    let earlier = db
        .query_row(
            "SELECT id,fingerprint,hidden FROM evidence
        WHERE entry=? AND session=? AND branch=? AND source=?",
            key,
            |r| Ok((r.get(0)?, r.get::<_, Vec<u8>>(1)?, r.get::<_, bool>(2)?)),
        )
        .optional()?;
    if let Some((id, previous, hidden)) = earlier {
        if !bool::from(previous.ct_eq(&stamp)) {
            return Err("source_conflict".into());
        }
        return Ok(Receipt {
            id,
            created: false,
            visible: e.privacy == 0 && !hidden,
        });
    }
    let mut chunks = db.prepare(
        "SELECT body,finished FROM stream_chunks
        WHERE entry=? AND session=? AND branch=? AND source=? ORDER BY part",
    )?;
    let mut rows = chunks.query(key)?;
    let mut joined = String::new();
    let mut finished = None;
    while let Some(row) = rows.next()? {
        joined.push_str(&row.get::<_, String>(0)?);
        finished = Some(row.get::<_, bool>(1)?);
    }
    if (e.stream || finished.is_some())
        && (!e.stream
            || finished != Some(true)
            || e.privacy != 0
            || e.role != "assistant"
            || joined != e.text)
    {
        return Err("stream_conflict".into());
    }
    let key = id();
    let recorded = now();
    let body = (e.privacy != 2).then_some(&e.text);
    db.execute(
        "INSERT INTO evidence VALUES (?,?,?,?,?,?,?,?,?,?,?,0)",
        params![
            key,
            entry,
            e.session,
            e.branch,
            e.source,
            e.role,
            occurred.as_ref().unwrap_or(&recorded),
            recorded,
            e.privacy,
            body,
            stamp
        ],
    )?;
    if e.privacy == 2 {
        vault::seal(db, &key, &e.text)?;
    } else if let Some(proposal) = e.proposal {
        db.execute(
            "INSERT INTO approval_intents VALUES(?,?,?)",
            params![key, proposal, e.approve],
        )?;
    } else {
        let rowid = db.last_insert_rowid();
        if let Some(calendar) = local {
            db.execute("INSERT INTO evidence_clock VALUES (?,?)", [&key, &calendar])?;
        }
        db.execute(
            "INSERT INTO original_search(rowid, terms) VALUES(?,?)",
            params![rowid, lexical::index_terms(&e.text)],
        )?;
        if let Some(idle) = idle {
            schedule_micro(db, entry, &e.session, &e.branch, &recorded, idle)?;
        }
    }
    Ok(Receipt {
        id: key,
        created: true,
        visible: e.privacy == 0,
    })
}

pub fn capture_local(db: &Connection, entry: &str, event: &Value) -> Result<(String, bool)> {
    if !matches!(entry, "@notes" | "@review") {
        return Err("invalid_identifier".into());
    }
    let event = Event::parse(event)?;
    let queued = if event.occurred_at.is_null() {
        json!(chrono::Local::now().to_rfc3339_opts(SecondsFormat::Micros, false))
    } else {
        Value::Null
    };
    let receipt = save(db, entry, None, event, &queued, None)?;
    Ok((receipt.id, receipt.created))
}

impl Ledger {
    fn record(&self, token: &str, event: &Value) -> Result<Receipt> {
        let e = Event::parse(event)?;
        self.write(|db| {
            let client = authorize(db, token, "capture")?;
            save(db, &client.entry, Some(token), e, &Value::Null, Some(true))
        })
    }
    pub fn capture(&self, token: &str, event: &Value) -> Result<Value> {
        Ok(self.record(token, event)?.value(true))
    }
    pub fn capture_turn(&self, token: &str, event: &Value) -> Result<Value> {
        if event
            .get("privacy")
            .is_some_and(|v| !matches!(v.as_u64(), Some(0..=1)))
        {
            return Err("invalid_privacy".into());
        }
        let turn: Turn =
            serde_json::from_value(event.clone()).map_err(|_| Error::from("invalid_arguments"))?;
        identifier(&turn.turn)?;
        for text in [&turn.user, &turn.assistant] {
            bounded_text(text, LIMIT, false)?;
            if credential_signal(text) {
                return Err("sensitive_turn".into());
            }
        }
        let digest = format!("{:x}", Sha256::digest(turn.turn.as_bytes()));
        self.write(|db| {
            let client = authorize(db, token, "capture")?;
            let side = |role: &str, text: String, idle| {
                save(
                    db,
                    &client.entry,
                    Some(token),
                    Event {
                        session: turn.session.clone(),
                        source: format!("turn.{digest}.{role}"),
                        role: role.into(),
                        text,
                        privacy: turn.privacy,
                        branch: turn.branch.clone(),
                        occurred_at: Value::Null,
                        stream: false,
                        proposal: None,
                        approve: None,
                    },
                    &turn.queued_at,
                    idle,
                )
            };
            let user = side("user", turn.user, None)?;
            let assistant = side("assistant", turn.assistant, Some(false))?;
            if user.created != assistant.created {
                return Err("source_conflict".into());
            }
            Ok(json!({"ids":{"user":user.id,"assistant":assistant.id},"created":user.created}))
        })
    }
    pub fn rpc(&self, token: &str, op: &str, args: &Value) -> Result<Value> {
        match op {
            "capture" => Ok(self
                .record(token, args)?
                .value(args["receipt_details"] == true)),
            "capture.turn" => self.capture_turn(token, args),
            "pin" | "evidence" => {
                let key = serde_json::from_value::<Reference>(args.clone())
                    .map_err(|_| Error::from("invalid_arguments"))?
                    .evidence;
                identifier(&key)?;
                if op == "pin" {
                    self.write(|db|{
                        let client=authorize(db,token,"capture")?;
                        if !db.prepare("SELECT 1 FROM evidence WHERE id=? AND entry=? AND role='user' AND hidden=0 AND privacy<2
                            AND NOT EXISTS(SELECT 1 FROM approval_intents WHERE approval_intents.evidence=evidence.id)")?.exists([&key,&client.entry])? {
                            return Err("not_found".into())
                        }
                        db.execute("INSERT OR IGNORE INTO pins VALUES(?)",[key])?;
                        Ok(Value::Null)
                    })
                } else {
                    self.read(|db|{
                        let client=authorize(db,token,"recall")?;
                        Ok(db.query_row("SELECT id,entry,session,branch,source,role,occurred,recorded,privacy,body
                            FROM evidence WHERE id=? AND hidden=0 AND privacy<=?",params![key,i64::from(client.scopes.contains("private"))],|r|
                            Ok(json!({"id":r.get::<_,String>(0)?,"entry":r.get::<_,String>(1)?,"session":r.get::<_,String>(2)?,
                                "branch":r.get::<_,String>(3)?,"source":r.get::<_,String>(4)?,"role":r.get::<_,String>(5)?,
                                "occurred":r.get::<_,String>(6)?,"recorded":r.get::<_,String>(7)?,"privacy":r.get::<_,i64>(8)?,"text":r.get::<_,String>(9)?})))?)
                    })
                }
            }
            _ => stream::dispatch(self, token, op, args),
        }
    }
}
