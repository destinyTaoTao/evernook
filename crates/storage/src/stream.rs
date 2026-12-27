//! A possible credential prefix stays with the caller until disambiguated.
//! SQLite stores only a keyed fingerprint of that withheld suffix.
use crate::{
    capture::{LIMIT, main_branch, reject_deleted},
    *,
};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::LazyLock;
use subtle::ConstantTimeEq;

fn prefixes(s: &str) -> String {
    let parts: Vec<_> = s
        .char_indices()
        .skip(1)
        .map(|(i, _)| regex::escape(&s[..i]))
        .chain(std::iter::once(regex::escape(s)))
        .collect();
    format!("(?:{})", parts.join("|"))
}
fn undecided() -> Regex {
    let words = [
        "password",
        "passwd",
        "pwd",
        "secret",
        "authorization",
        "密码",
        "口令",
        "密钥",
        "令牌",
    ];
    let mut patterns: Vec<_> = words.iter().map(|s| prefixes(s)).collect();
    patterns.push(format!(r#"(?:{})[\s"']*"#, words.join("|")));
    for (head, tail) in [("api", "key"), ("access", "token"), ("private", "key")] {
        patterns.push(prefixes(head));
        patterns.push(format!(r"{head}[_ -]?"));
        patterns.push(format!(r"{head}[_ -]?{}", prefixes(tail)));
        patterns.push(format!(r#"{head}[_ -]?{tail}[\s"']*"#));
    }
    patterns.extend([
        format!(r"{CREDENTIAL_EDGE}{}", prefixes("bearer")),
        format!(r"{CREDENTIAL_EDGE}bearer\s*"),
        [CREDENTIAL_EDGE, r"(?:s|sk|sk-[A-Za-z0-9_-]{0,11}|g|gh|gh[pousr]|gh[pousr]_[A-Za-z0-9]{0,11}|A|AK|AKI|AKIA[A-Z0-9]{0,15})"].concat(),
        prefixes("-----BEGIN "),r"-----BEGIN [A-Z]*".into(),r"-----BEGIN [A-Z]+ ".into(),
        format!(r"-----BEGIN (?:[A-Z]+ )?{}",prefixes("PRIVATE KEY-----")),
        r"[a-z][a-z0-9+.-]{0,31}(?::/?|://[^\s/@:]*(?::[^\s/@]*)?)?".into()
    ]);
    Regex::new(&format!("(?i)(?:{})$", patterns.join("|"))).expect("finite prefix pattern")
}
pub fn stream_safe_prefix(s: &str, complete: bool) -> usize {
    static PENDING: LazyLock<Regex> = LazyLock::new(undecided);
    if credential_signal(s) {
        return 0;
    }
    if complete {
        return s.len();
    }
    PENDING.find(s).map_or(s.len(), |m| m.start())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    session: String,
    source: String,
    #[serde(default = "main_branch")]
    branch: String,
}
impl Source {
    fn key<'a>(&'a self, entry: &'a str) -> Result<[&'a str; 4]> {
        for s in [&self.session, &self.branch, &self.source] {
            identifier(s)?;
        }
        Ok([entry, &self.session, &self.branch, &self.source])
    }
}
struct Chunk<'a> {
    part: u32,
    text: &'a str,
    carry: &'a str,
    complete: bool,
}

pub fn dispatch(ledger: &Ledger, token: &str, op: &str, args: &Value) -> Result<Value> {
    if !matches!(op, "capture.receipt" | "stream.read" | "stream.append") {
        return Err("unknown_operation".into());
    }
    let mut data = args.clone();
    let mut part = None;
    if op == "stream.append" {
        let obj = data.as_object_mut().ok_or("invalid_arguments")?;
        let n = obj
            .remove("part")
            .and_then(|v| v.as_u64())
            .filter(|i| *i < 1024)
            .ok_or("invalid_stream_part")?;
        let complete = obj
            .remove("final")
            .unwrap_or(json!(true))
            .as_bool()
            .ok_or("invalid_stream_part")?;
        obj.remove("carry");
        obj.remove("text");
        part = Some(Chunk {
            part: n as u32,
            text: args["text"].as_str().ok_or("invalid_text")?,
            carry: args
                .get("carry")
                .map_or(Some(""), Value::as_str)
                .ok_or("invalid_text")?,
            complete,
        });
    }
    let source: Source =
        serde_json::from_value(data).map_err(|_| Error::from("invalid_arguments"))?;
    if let Some(chunk) = part {
        return ledger.write(|db| {
            let client = authorize(db, token, "capture")?;
            append(db, source.key(&client.entry)?, chunk)
        });
    }
    ledger.read(|db|{
        let client=authorize(db,token,"capture")?;
        let key=source.key(&client.entry)?;
        let row=db.query_row("SELECT id,hidden FROM evidence WHERE entry=? AND session=? AND branch=? AND source=?",key,
            |r|Ok((r.get::<_,String>(0)?,r.get::<_,bool>(1)?))).optional()?;
        if matches!(row,Some((_,true))){return Err("not_found".into())}
        if op=="capture.receipt"{
            if let Some((id,_))=row{return Ok(json!({"id":id}))}
            reject_deleted(db,key)?;
            return Ok(Value::Null);
        }
        let rows=db.prepare("SELECT body FROM stream_chunks WHERE entry=? AND session=? AND branch=? AND source=? ORDER BY part")?
            .query_map(key,|r|r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(json!(rows))
    })
}
fn append(db: &Connection, key: [&str; 4], chunk: Chunk<'_>) -> Result<Value> {
    let Chunk {
        part,
        text,
        carry,
        complete,
    } = chunk;
    let joined = format!("{carry}{text}");
    bounded_text(&joined, LIMIT, true)?;
    reject_deleted(db, key)?;
    let stamp = fingerprint(db, &json!([carry, text, complete]))?;
    let [entry, session, branch, source] = key;
    if let Some((body, old)) = db
        .query_row(
            "SELECT body,fingerprint FROM stream_chunks
        WHERE entry=? AND session=? AND branch=? AND source=? AND part=?",
            params![entry, session, branch, source, part],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?
    {
        if !bool::from(stamp.ct_eq(&old)) {
            return Err("source_conflict".into());
        }
        return Ok(json!(body));
    }
    if db
        .prepare("SELECT 1 FROM evidence WHERE entry=? AND session=? AND branch=? AND source=?")?
        .exists(key)?
    {
        return Err("stream_conflict".into());
    }
    let previous=db.query_row("SELECT part,finished,hold FROM stream_chunks WHERE entry=? AND session=? AND branch=? AND source=?
        ORDER BY part DESC LIMIT 1",key,|r|Ok((r.get::<_,u32>(0)?,r.get::<_,bool>(1)?,r.get::<_,Vec<u8>>(2)?))).optional()?;
    let ordered = match previous {
        Some((n, done, hold)) => {
            !done && n + 1 == part && bool::from(hold.ct_eq(&fingerprint(db, &json!(carry))?))
        }
        None => part == 0 && carry.is_empty(),
    };
    if !ordered {
        return Err("stream_order".into());
    }
    if credential_signal(&joined) {
        return Err("secret_stream_rejected".into());
    }
    let (released, held) = joined.split_at(stream_safe_prefix(&joined, complete));
    let size: i64 = db.query_row(
        "SELECT coalesce(sum(length(CAST(body AS BLOB))),0) FROM stream_chunks
        WHERE entry=? AND session=? AND branch=? AND source=?",
        key,
        |r| r.get(0),
    )?;
    if size as usize + joined.len() > LIMIT {
        return Err("invalid_text".into());
    }
    db.execute(
        "INSERT INTO stream_chunks VALUES(?,?,?,?,?,?,?,?,?)",
        params![
            entry,
            session,
            branch,
            source,
            part,
            released,
            stamp,
            fingerprint(db, &json!(held))?,
            complete
        ],
    )?;
    Ok(json!(released))
}
