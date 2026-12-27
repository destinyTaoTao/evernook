//! Markdown is a replaceable Normal-only snapshot. Owner edits are explicit,
//! revision-checked changes in the ledger, never inferred from a refresh.
use crate::{
    arguments as args,
    record::{Record, head, ids, index},
    search, topics,
    visibility::Scope,
};
use evernook_storage::{
    Ledger, Result, bounded_text, create_private_file, credential_signal, id, now,
    provision_private_directory, verify_private_directory, verify_private_file,
};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

const START: &str = "<!-- edit -->";
const END: &str = "<!-- end edit -->";
const LIMIT: usize = 262144;

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn directory(ledger: &Ledger) -> Result<PathBuf> {
    verify_private_directory(&ledger.root)?;
    let path = ledger.root.join("views");
    if !path.try_exists()?
        && let Err(error) = provision_private_directory(&path)
        && error.0 != "already_exists"
    {
        return Err(error);
    }
    verify_private_directory(&path)?;
    Ok(path)
}

fn prior(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
        Ok(meta) if !meta.is_file() || meta.is_symlink() => return Err("unsafe_view_path".into()),
        _ => (),
    }
    verify_private_file(path).map_err(|_| "unsafe_view_path")?;
    let mut bytes = Vec::new();
    File::open(path)?
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT {
        return Err("invalid_view".into());
    }
    Ok(Some(bytes))
}

// Recheck the destination *after* flushing the temporary file. An editor may
// have saved a new draft in the time it took to write the snapshot.
fn replace(path: &Path, data: &[u8], before: Option<&[u8]>, automatic: bool) -> Result<bool> {
    let parent = path.parent().ok_or("unsafe_view_path")?;
    let temp = parent.join(format!(".{}.tmp", id()));
    let mut file = create_private_file(&temp)?;
    let result = (|| -> Result<bool> {
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        if automatic && prior(path)?.as_deref() != before {
            return Ok(false);
        }
        fs::rename(&temp, path)?;
        #[cfg(unix)]
        File::open(parent)?.sync_all()?;
        Ok(true)
    })();
    if !matches!(result, Ok(true)) {
        let _ = fs::remove_file(temp);
    }
    result
}

fn view_records(scope: &Scope<'_>) -> Result<HashMap<String, Vec<Record>>> {
    let mut groups = search::recent(scope)?;
    // The editable section and its revision must survive the recent-list cap.
    // Use the same Normal scope as the other rows, never the unrestricted head.
    for kind in ["soul", "user"] {
        let records = groups.entry(kind.to_owned()).or_default();
        if !records.iter().any(|r| r.slot == "owner")
            && let Some(manual) = scope.current(kind, "owner")?
        {
            records.push(manual);
        }
    }
    Ok(groups)
}

fn revision(db: &Connection, kind: &str, records: &[Record]) -> Result<String> {
    let owner = head(db, kind, "owner")?.map(|m| m.id);
    let visible: Vec<_> = records.iter().map(|m| &m.id).collect();
    Ok(digest(&serde_json::to_vec(&(owner, visible))?))
}

fn render(db: &Connection, name: &str, kind: &str, records: &[Record]) -> Result<String> {
    let version = revision(db, kind, records)?;
    let mut text = format!("# {name}\n\n<!-- revision {version} -->\n\n");
    if name != "ACTIVE" {
        let manual = records
            .iter()
            .find(|r| r.slot == "owner")
            .map(|r| r.body.as_str())
            .unwrap_or("");
        text.push_str(&format!(
            "## 用户设定\n\n{START}\n{manual}\n{END}\n\n## 已生效记忆\n\n"
        ));
    }
    for row in records.iter().filter(|r| r.slot != "owner") {
        text.push_str(&format!("### {}\n{}\n", row.slot, row.body));
        let sources = ids(
            db,
            "SELECT DISTINCT evidence FROM refs WHERE memory=? ORDER BY evidence",
            [&row.id],
        )?;
        if !sources.is_empty() {
            text.push_str(&format!("来源 {}\n", sources.join(", ")));
        }
        text.push('\n');
    }
    Ok(text)
}

fn overview(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            '\\' | '|' | '*' | '\u{0060}' | '[' | ']' | '_' | '~' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

fn directory_text(scope: &Scope<'_>) -> Result<String> {
    let mut text = String::from(
        "# MEMORY\n\n| 主题 | 当前条目 | 最近更新（UTC） | 最近条目摘录 |\n| --- | ---: | --- | --- |\n",
    );
    for entry in topics::index(scope, true, false)? {
        let topic = args::string(&entry, "topic")?;
        let updated = args::string(&entry, "updated_at")?;
        let updated = updated.get(..19).ok_or("invalid_timestamp")?;
        let preview = overview(args::string(&entry, "overview")?);
        text.push_str(&format!(
            "| {topic} | {} | {updated} | {preview} |\n",
            entry["count"]
        ));
    }
    Ok(text)
}

fn remember(db: &Connection, name: &str, bytes: &[u8]) -> Result<()> {
    db.execute(
        "INSERT INTO view_exports(name,digest) VALUES (?,?)
         ON CONFLICT(name) DO UPDATE SET digest=excluded.digest
         WHERE view_exports.digest<>excluded.digest",
        (name, digest(bytes)),
    )?;
    Ok(())
}

pub(crate) fn export(ledger: &Ledger, data: &Value) -> Result<Value> {
    args::fields(data, &[], &["automatic"])?;
    let automatic = args::boolean(data, "automatic", false)?;
    let dir = directory(ledger)?;
    ledger.write(|db| {
        let mut paths = json!({});
        let at = now();
        let scope = Scope::new(db, &at, 0, None);
        let groups = view_records(&scope)?;
        for (name, kind) in [
            ("SOUL", "soul"),
            ("USER", "user"),
            ("ACTIVE", "active"),
            ("MEMORY", "index"),
        ] {
            let text = if name == "MEMORY" {
                directory_text(&scope)?
            } else {
                render(
                    db,
                    name,
                    kind,
                    groups.get(kind).map(Vec::as_slice).unwrap_or_default(),
                )?
            };
            let path = dir.join(format!("{name}.md"));
            paths[name] = json!(path);
            let before = prior(&path)?;
            let bytes = text.as_bytes();
            if before.as_deref() != Some(bytes) {
                if automatic && let Some(old) = &before {
                    let last: Option<String> = db
                        .query_row(
                            "SELECT digest FROM view_exports WHERE name=?",
                            [name],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if last.is_none_or(|owned| owned != digest(old)) {
                        continue;
                    }
                }
                if !replace(&path, bytes, before.as_deref(), automatic)? {
                    continue;
                }
            }
            remember(db, name, bytes)?;
        }
        Ok(paths)
    })
}

pub(crate) fn import(ledger: &Ledger, data: &Value) -> Result<Value> {
    args::fields(data, &["view"], &[])?;
    let name = args::string(data, "view")?;
    let kind = match name {
        "SOUL" => "soul",
        "USER" => "user",
        _ => return Err("view_not_editable".into()),
    };
    let path = directory(ledger)?.join(format!("{name}.md"));
    let before = prior(&path)?.ok_or("view_not_found")?;
    let document = std::str::from_utf8(&before)
        .map_err(|_| "invalid_view")?
        .replace("\r\n", "\n");
    let revision_line = re!(r"(?m)^<!-- revision ([a-f0-9]{64}) -->$")
        .captures(&document)
        .ok_or("invalid_view")?;
    if document.matches(START).count() != 1 || document.matches(END).count() != 1 {
        return Err("invalid_view".into());
    }
    let text = document
        .split_once(START)
        .and_then(|(_, rest)| rest.split_once(END))
        .ok_or("invalid_view")?
        .0
        .trim();
    bounded_text(text, 4096, true)?;
    if credential_signal(text) {
        return Err("sensitive_draft".into());
    }
    ledger.write(|db| {
        let at = now();
        let groups = view_records(&Scope::new(db, &at, 0, None))?;
        let visible = groups.get(kind).map(Vec::as_slice).unwrap_or_default();
        if revision_line[1] != revision(db, kind, visible)? {
            return Err("view_revision_conflict".into());
        }
        let key = id();
        db.execute(
            "INSERT INTO memories(id,kind,slot,body,action,privacy,valid,known,state,decided)
            VALUES (?1,?2,'owner',?3,'assert',0,?4,?4,'active',?4)",
            (&key, kind, text, &at),
        )?;
        db.execute(
            "INSERT INTO controls VALUES (?,'view_edit',?,?)",
            (id(), &key, &at),
        )?;
        index(db, &key, text)?;
        remember(db, name, &before)?;
        Ok(json!({"id":key}))
    })
}
