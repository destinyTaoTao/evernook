//! Typed ledger rows. SQL helpers only serialize explicitly selected columns.
use evernook_storage::{Result, lexical::index_terms};
use rusqlite::{Connection, OptionalExtension, Params, Row, types::ValueRef};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;

pub(crate) const KINDS: &[&str] = &[
    "soul",
    "user",
    "active",
    "care",
    "episode",
    "fact",
    "experience",
    "insight",
];
pub(crate) const SUMMARIES: &[&str] = &["episode", "experience", "insight"];
pub(crate) const ACTIONS: &[&str] = &["active", "care"];

pub(crate) fn json_row(r: &Row<'_>) -> rusqlite::Result<Value> {
    let mut out = serde_json::Map::new();
    for (i, name) in r.as_ref().column_names().enumerate() {
        let value = match r.get_ref(i)? {
            ValueRef::Null => Value::Null,
            ValueRef::Integer(v) => json!(v),
            ValueRef::Real(v) => json!(v),
            ValueRef::Text(_) => Value::String(r.get(i)?),
            ValueRef::Blob(_) => {
                return Err(rusqlite::Error::InvalidColumnType(
                    i,
                    name.to_owned(),
                    rusqlite::types::Type::Blob,
                ));
            }
        };
        out.insert(name.to_owned(), value);
    }
    Ok(Value::Object(out))
}

pub(crate) fn rows(db: &Connection, sql: &str, params: impl Params) -> Result<Vec<Value>> {
    let mut stmt = db.prepare_cached(sql)?;
    Ok(stmt
        .query_map(params, json_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

pub(crate) fn ids(db: &Connection, sql: &str, params: impl Params) -> Result<Vec<String>> {
    let mut stmt = db.prepare_cached(sql)?;
    Ok(stmt
        .query_map(params, |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

pub(crate) fn exists(db: &Connection, sql: &str, params: impl Params) -> Result<bool> {
    Ok(db.prepare_cached(sql)?.exists(params)?)
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Record {
    pub seq: i64,
    pub id: String,
    pub kind: String,
    pub slot: String,
    pub body: String,
    pub action: String,
    pub privacy: i64,
    pub valid: String,
    pub known: String,
    pub expires: Option<String>,
    pub target: Option<String>,
    pub state: String,
    pub approval: Option<String>,
    pub decided: Option<String>,
    pub base: Option<String>,
    pub topic: String,
}

impl Record {
    pub fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            seq: row.get("seq")?,
            id: row.get("id")?,
            kind: row.get("kind")?,
            slot: row.get("slot")?,
            body: row.get("body")?,
            action: row.get("action")?,
            privacy: row.get("privacy")?,
            valid: row.get("valid")?,
            known: row.get("known")?,
            expires: row.get("expires")?,
            target: row.get("target")?,
            state: row.get("state")?,
            approval: row.get("approval")?,
            decided: row.get("decided")?,
            base: row.get("base")?,
            topic: row.get("topic")?,
        })
    }

    pub fn item_with_sources(&self, sources: Vec<Value>) -> Value {
        json!({"id":self.id,"kind":self.kind,"slot":self.slot,"text":self.body,
            "valid_at":self.valid,"known_at":self.decided,"expires_at":self.expires,
            "action":self.action,"privacy":self.privacy,"sources":sources})
    }

    pub fn item(&self, db: &Connection) -> Result<Value> {
        let sources = rows(
            db,
            "SELECT evidence AS id,start,end FROM refs WHERE memory=? ORDER BY evidence,start,end",
            [&self.id],
        )?;
        Ok(self.item_with_sources(sources))
    }
}

pub(crate) fn fetch_refs(db: &Connection, keys: &[&str]) -> Result<HashMap<String, Vec<Value>>> {
    let mut grouped: HashMap<String, Vec<Value>> = HashMap::new();
    if keys.is_empty() {
        return Ok(grouped);
    }
    let encoded = serde_json::to_string(keys)?;
    let mut stmt = db.prepare_cached(
        "SELECT memory,evidence,start,end FROM refs
        WHERE memory IN (SELECT value FROM json_each(?))
        ORDER BY memory,evidence,start,end",
    )?;
    let mut cursor = stmt.query([encoded])?;
    while let Some(row) = cursor.next()? {
        let memory: String = row.get(0)?;
        let evidence: String = row.get(1)?;
        let start: i64 = row.get(2)?;
        let end: i64 = row.get(3)?;
        grouped
            .entry(memory)
            .or_default()
            .push(json!({"id":evidence,"start":start,"end":end}));
    }
    Ok(grouped)
}

pub(crate) fn items(db: &Connection, records: &[Record]) -> Result<Vec<Value>> {
    match records {
        [] => Ok(Vec::new()),
        [single] => Ok(vec![single.item(db)?]),
        _ => {
            let keys: Vec<&str> = records.iter().map(|r| r.id.as_str()).collect();
            let refs = fetch_refs(db, &keys)?;
            Ok(records
                .iter()
                .map(|row| row.item_with_sources(refs.get(&row.id).cloned().unwrap_or_default()))
                .collect())
        }
    }
}

pub(crate) fn by_id(db: &Connection, key: &str) -> Result<Option<Record>> {
    Ok(db
        .prepare_cached(
            "SELECT m.*,t.topic FROM memories m JOIN memory_topics t ON t.memory=m.id WHERE m.id=?",
        )?
        .query_row([key], Record::from_row)
        .optional()?)
}

pub(crate) fn head(db: &Connection, kind: &str, slot: &str) -> Result<Option<Record>> {
    Ok(db
        .prepare_cached(
            "SELECT m.*,t.topic FROM memories m JOIN memory_topics t ON t.memory=m.id
        WHERE m.kind=? AND m.slot=? AND m.state='active' AND m.seq>coalesce(
            (SELECT cutoff FROM memory_blocks WHERE kind=m.kind AND slot=m.slot),0)
        ORDER BY m.seq DESC LIMIT 1",
        )?
        .query_row([kind, slot], Record::from_row)
        .optional()?)
}

pub(crate) fn index(db: &Connection, key: &str, body: &str) -> Result<()> {
    let seq: i64 = db
        .prepare_cached("SELECT seq FROM memories WHERE id=?")?
        .query_row([key], |r| r.get(0))?;
    db.prepare_cached("INSERT INTO memory_search(rowid, terms) VALUES (?1, ?2)")?
        .execute(rusqlite::params![seq, index_terms(body)])?;
    Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct Span {
    pub id: String,
    pub start: usize,
    pub end: usize,
}

pub(crate) fn spans(db: &Connection, key: &str) -> Result<Vec<Span>> {
    Ok(db
        .prepare_cached(
            "SELECT evidence,start,end FROM refs WHERE memory=? ORDER BY evidence,start,end",
        )?
        .query_map([key], |r| {
            Ok(Span {
                id: r.get(0)?,
                start: r.get::<_, u32>(1)? as usize,
                end: r.get::<_, u32>(2)? as usize,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}
