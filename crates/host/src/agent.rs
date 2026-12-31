//! Pair user prompts with completed turns. Only authenticated ciphertext enters
//! the outbox and no SQLite transaction waits on a network operation.
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{
    Client,
    adapters::{self, CaptureMode, HostAdapter},
    connections::{read_private, valid_entry},
};
use blake2::{Blake2bMac, digest::consts::U32};
use chrono::{Local, SecondsFormat, Utc};
use crypto_secretbox::{
    KeyInit, Nonce, XSalsa20Poly1305,
    aead::{Aead, AeadCore, OsRng},
};
use evernook_storage::{
    Error, Ledger, Result, bounded_text, create_private_file, credential_signal, external,
    identifier, verify_private_directory, verify_private_file,
};
use hmac::Mac;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const INVALID: &str = "invalid_agent_profile";
const DAMAGED: &str = "invalid_outbox";
const DISABLED: &str = "capture_not_enabled";

struct Writer {
    client: Client,
    cipher: XSalsa20Poly1305,
    private: bool,
}

pub struct Agent {
    folder: PathBuf,
    host: &'static dyn HostAdapter,
    port: u16,
    reader: Client,
    writer: Option<Writer>,
}

fn token(folder: &Path, name: &str) -> Result<String> {
    let text = read_private(&folder.join(name), 128)?;
    if !(32..=64).contains(&text.len())
        || !text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(INVALID.into());
    }
    Ok(text)
}

fn text(value: &Value) -> Result<&str> {
    let s = value.as_str().ok_or("invalid_text")?;
    bounded_text(s, 64 * 1024, false)?;
    if credential_signal(s) {
        return Err("sensitive_turn".into());
    }
    Ok(s)
}

fn key(turn: &Value) -> String {
    hex::encode(Sha256::digest(
        json!([turn["session"], turn["turn"]])
            .to_string()
            .as_bytes(),
    ))
}

fn queued_at() -> Value {
    json!(Local::now().to_rfc3339_opts(SecondsFormat::Micros, false))
}

impl Writer {
    fn new(port: u16, token: &str, private: bool) -> Result<Self> {
        // Version 1 is PyNaCl SecretBox with keyed BLAKE2b-256, *not* an
        // unkeyed digest. Keep the nonce||tag||ciphertext format for replay.
        let mut hash =
            <Blake2bMac<U32> as Mac>::new_from_slice(token.as_bytes()).map_err(|_| INVALID)?;
        hash.update(b"evernook/agent-outbox/v1");
        let cipher = XSalsa20Poly1305::new(&hash.finalize().into_bytes());
        Ok(Self {
            client: Client::agent(port, token)?,
            cipher,
            private,
        })
    }

    fn turn(&self, session: &Value, turn: &Value) -> Result<Value> {
        identifier(session.as_str().ok_or("invalid_identifier")?)?;
        identifier(turn.as_str().ok_or("invalid_identifier")?)?;
        Ok(json!({"session":session,"turn":turn,"privacy":u8::from(self.private)}))
    }

    fn encrypt(&self, value: &Value) -> Result<Vec<u8>> {
        let nonce = XSalsa20Poly1305::generate_nonce(&mut OsRng);
        let body = self
            .cipher
            .encrypt(&nonce, value.to_string().as_bytes())
            .map_err(|_| DAMAGED)?;
        Ok([nonce.as_slice(), &body].concat())
    }

    fn decrypt(&self, id: &str, encrypted: &[u8]) -> Result<Value> {
        if encrypted.len() < 40 {
            return Err(DAMAGED.into());
        }
        let (nonce, ciphertext) = encrypted.split_at(24);
        let raw = self
            .cipher
            .decrypt(Nonce::from_slice(nonce), ciphertext)
            .map_err(|_| DAMAGED)?;
        let item: Value = serde_json::from_slice(&raw).map_err(|_| DAMAGED)?;
        if key(&item) != id
            || item["privacy"] != u8::from(self.private)
            || !item["user"].is_string()
        {
            return Err(DAMAGED.into());
        }
        Ok(item)
    }

    fn insert(&self, db: &Connection, id: &str, turn: &Value) -> Result<Vec<u8>> {
        if db.query_row("SELECT count(*) FROM turns", [], |r| r.get::<_, i64>(0))? >= 256 {
            return Err("outbox_full".into());
        }
        let encrypted = self.encrypt(turn)?;
        db.execute(
            "INSERT INTO turns(id,body,ready,staged) VALUES(?,?,?,?)",
            params![
                id,
                encrypted,
                turn["assistant"].is_string(),
                Utc::now().timestamp()
            ],
        )?;
        Ok(encrypted)
    }
}

impl Agent {
    pub fn open(folder: &Path) -> Result<Self> {
        let folder = external(&std::path::absolute(folder)?)?;
        Self::checked_outbox(&folder, false)?;
        let profile: Value =
            serde_json::from_str(&read_private(&folder.join("profile.json"), 4096)?)
                .map_err(|_| INVALID)?;
        let host = profile["host"]
            .as_str()
            .and_then(adapters::find)
            .ok_or(INVALID)?;
        let entry = profile["entry"]
            .as_str()
            .filter(|s| valid_entry(s))
            .ok_or(INVALID)?;
        if folder.file_name().and_then(|n| n.to_str()) != Some(format!("agent-{entry}").as_str()) {
            return Err(INVALID.into());
        }
        let port = profile["port"]
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .ok_or(INVALID)?;
        let reader = Client::agent(port, &token(&folder, "recall.token")?)?;
        let settings = folder.join("capture.json");
        let writer = if settings.try_exists()? {
            // A read-only adapter never receives a capture credential.
            if host.capture_modes().is_empty() {
                return Err(INVALID.into());
            }
            let privacy: Value =
                serde_json::from_str(&read_private(&settings, 4096)?).map_err(|_| INVALID)?;
            let private = match privacy["privacy"].as_str() {
                Some("normal") => false,
                Some("private") => true,
                _ => return Err("invalid_privacy".into()),
            };
            Some(Writer::new(
                port,
                &token(&folder, "capture.token")?,
                private,
            )?)
        } else {
            if folder.join("capture.token").try_exists()? {
                return Err(INVALID.into());
            }
            None
        };
        Ok(Self {
            folder,
            host,
            port,
            reader,
            writer,
        })
    }

    pub(crate) fn into_dsh_writer(self, port: Option<u16>) -> Result<(Client, bool)> {
        if !self.host.supports(CaptureMode::LogSync) {
            return Err("unsupported_hook".into());
        }
        if port.is_some_and(|port| port != self.port) {
            return Err("port_mismatch".into());
        }
        let writer = self.writer.ok_or(DISABLED)?;
        Ok((writer.client, writer.private))
    }

    fn check_sidecar(path: &Path) -> Result<()> {
        // A pending delete on Windows or a zero-link snapshot on Unix cannot
        // establish access. Recheck the entire path and ACL after an I/O failure,
        // never a permission verdict. Bound extra wait to 255 ms per sidecar.
        let mut delays = [1, 2, 4, 8, 16, 32, 64, 128].into_iter();
        loop {
            match verify_private_file(path) {
                Err(e) if e.0 == "not_found" => return Ok(()),
                Err(e) if e.0 == "local_operation_failed" => {
                    let Some(ms) = delays.next() else {
                        return Err(e);
                    };
                    std::thread::sleep(Duration::from_millis(ms));
                }
                result => return result,
            }
        }
    }

    // Loading a profile checks existing files without creating a queue. Check
    // again at each use, since their permissions can change after startup.
    fn checked_outbox(folder: &Path, create: bool) -> Result<PathBuf> {
        verify_private_directory(folder)?;
        for name in [
            "outbox.sqlite3-journal",
            "outbox.sqlite3-wal",
            "outbox.sqlite3-shm",
        ] {
            Self::check_sidecar(&folder.join(name))?;
        }
        let path = folder.join("outbox.sqlite3");
        if create
            && !path.try_exists()?
            && let Err(e) = create_private_file(&path)
            && e.0 != "already_exists"
        {
            return Err(e);
        }
        if let Err(e) = verify_private_file(&path)
            && (create || e.0 != "not_found")
        {
            return Err(e);
        }
        Ok(path)
    }

    fn queue(&self) -> Result<Connection> {
        self.writer.as_ref().ok_or(DISABLED)?;
        let path = Self::checked_outbox(&self.folder, true)?;
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_NOFOLLOW
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::from_secs(2))?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA secure_delete=ON; PRAGMA trusted_schema=OFF;
            CREATE TABLE IF NOT EXISTS turns(id TEXT PRIMARY KEY, body BLOB NOT NULL, ready INTEGER NOT NULL, staged INTEGER NOT NULL)")?;
        Ok(db)
    }

    pub fn status(&self) -> Result<Value> {
        fn probe(result: Result<Value>) -> String {
            result.map_or_else(|e| e.0, |_| "ok".to_owned())
        }
        let mut summary = json!({"host":self.host.id(),"port":self.port,"capture":"off","pending":0,"ready":0,"writer":"off"});
        if let Some(writer) = &self.writer {
            let (pending, ready) = self.queue()?.query_row(
                "SELECT count(*) FILTER(WHERE ready=0),count(*) FILTER(WHERE ready=1) FROM turns",
                [],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )?;
            summary["pending"] = json!(pending);
            summary["ready"] = json!(ready);
            summary["capture"] = json!(if writer.private { "private" } else { "normal" });
            summary["writer"] = json!(probe(writer.client.call(
                "capture.receipt",
                &json!({"session":"agent-check","source":"probe"})
            )));
        }
        summary["recall"] = json!(probe(
            self.reader.call("memory_map", &json!({"budget":512}))
        ));
        Ok(summary)
    }

    pub fn submit(&self, data: &Value) -> Result<Value> {
        if data.as_object().is_none_or(|m| m.len() != 4)
            || ["session", "turn", "user", "assistant"]
                .iter()
                .any(|k| data.get(*k).is_none())
        {
            return Err("invalid_request".into());
        }
        let writer = self.writer.as_ref().ok_or(DISABLED)?;
        let mut turn = writer.turn(&data["session"], &data["turn"])?;
        turn["user"] = json!(text(&data["user"])?);
        turn["assistant"] = json!(text(&data["assistant"])?);
        let id = key(&turn);
        let mut db = self.queue()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = tx
            .query_row("SELECT body FROM turns WHERE id=?", [&id], |r| {
                r.get::<_, Vec<u8>>(0)
            })
            .optional()?;
        let encrypted = if let Some(bytes) = existing {
            let mut saved = writer.decrypt(&id, &bytes)?;
            saved.as_object_mut().ok_or(DAMAGED)?.remove("queued_at");
            if saved != turn {
                return Err("source_conflict".into());
            }
            bytes
        } else {
            turn["queued_at"] = queued_at();
            writer.insert(&tx, &id, &turn)?
        };
        tx.commit()?;
        drop(db);
        self.deliver(&id, &encrypted)
    }

    pub fn hook(&self, data: &Value) -> Result<Value> {
        let field = self
            .host
            .hook_turn_field()
            .filter(|_| self.host.supports(CaptureMode::Hooks))
            .ok_or("unsupported_hook")?;
        let Some(name @ ("UserPromptSubmit" | "Stop" | "Interrupt" | "StopFailure" | "PreCompact")) =
            data["hook_event_name"].as_str()
        else {
            return Ok(json!({}));
        };
        if !data["agent_id"].is_null() && data["agent_id"] != "" {
            return Ok(json!({}));
        }
        let writer = self.writer.as_ref().ok_or(DISABLED)?;
        if name == "PreCompact" {
            return self.before_compaction(data, field);
        }
        let mut turn = writer.turn(&data["session_id"], &data[field])?;
        let id = key(&turn);
        let mut db = self.queue()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Only incomplete prompts expire. A completed turn must survive an outage.
        tx.execute(
            "DELETE FROM turns WHERE ready=0 AND staged<?",
            [Utc::now().timestamp() - 86400],
        )?;
        let row = tx
            .query_row("SELECT body,ready FROM turns WHERE id=?", [&id], |r| {
                Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, bool>(1)?))
            })
            .optional()?;
        let next = (|| -> Result<Option<Vec<u8>>> {
            if name == "UserPromptSubmit" {
                turn["user"] = json!(text(&data["prompt"])?);
                if let Some((bytes, _)) = row {
                    if writer.decrypt(&id, &bytes)?["user"] != turn["user"] {
                        return Err("source_conflict".into());
                    }
                } else {
                    writer.insert(&tx, &id, &turn)?;
                }
                return Ok(None);
            }
            let Some((bytes, ready)) = row else {
                return Ok(None);
            };
            if name != "Stop"
                || data["last_assistant_message"].is_null()
                || data["last_assistant_message"] == ""
                || !matches!(
                    data.get("stop_hook_active"),
                    None | Some(Value::Null | Value::Bool(false))
                )
            {
                tx.execute("DELETE FROM turns WHERE id=? AND ready=0", [&id])?;
                return Ok(None);
            }
            turn = writer.decrypt(&id, &bytes)?;
            let answer = text(&data["last_assistant_message"])?;
            if ready && turn["assistant"] != answer {
                return Err("source_conflict".into());
            }
            turn["assistant"] = json!(answer);
            if turn.get("queued_at").is_none() {
                turn["queued_at"] = queued_at();
            }
            let encrypted = writer.encrypt(&turn)?;
            tx.execute(
                "UPDATE turns SET body=?,ready=1 WHERE id=?",
                params![encrypted, id],
            )?;
            Ok(Some(encrypted))
        })();
        // A rejected prompt or answer cannot leave a stale question eligible
        // for an unrelated later Stop. Never remove a completed row here.
        if next.is_err() {
            tx.execute("DELETE FROM turns WHERE id=? AND ready=0", [&id])?;
        }
        tx.commit()?;
        drop(db);
        if let Some(encrypted) = next? {
            self.deliver(&id, &encrypted)?;
        }
        Ok(json!({}))
    }

    /// Compaction may drop the turns the host still shows. If the payload also
    /// carries a completed reply for a staged turn, finalize it first; then
    /// always retry any completed turns queued during an outage. Non-fatal
    /// rejections of the current turn (e.g. sensitive text or source conflict)
    /// are swallowed after flushing so unrelated queued turns are never
    /// stranded and compaction is never blocked.
    fn before_compaction(&self, data: &Value, field: &str) -> Result<Value> {
        let has_reply = data["session_id"].is_string()
            && data[field].is_string()
            && data["last_assistant_message"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
            && matches!(
                data.get("stop_hook_active"),
                None | Some(Value::Null | Value::Bool(false))
            );
        let mut stop_err = None;
        if has_reply {
            let mut stop = data.clone();
            stop["hook_event_name"] = json!("Stop");
            if let Err(e) = self.hook(&stop)
                && !e.0.starts_with("turn_queued:")
                && !matches!(
                    e.0.as_str(),
                    "sensitive_turn" | "source_conflict" | "invalid_text" | "invalid_identifier"
                )
            {
                stop_err = Some(e);
            }
        }
        let flush_res = if !self.folder.join("outbox.sqlite3").try_exists()? {
            Self::checked_outbox(&self.folder, false)?;
            Ok(json!({}))
        } else {
            match self.flush() {
                Err(e) if !e.0.starts_with("turn_queued:") => Err(e),
                _ => Ok(json!({})),
            }
        };
        flush_res?;
        if let Some(err) = stop_err {
            return Err(err);
        }
        Ok(json!({}))
    }

    fn deliver(&self, id: &str, bytes: &[u8]) -> Result<Value> {
        let writer = self.writer.as_ref().ok_or(DISABLED)?;
        let payload = writer.decrypt(id, bytes)?;
        if !payload["assistant"].is_string() {
            return Err(DAMAGED.into());
        }
        let result = match writer.client.call("capture.turn", &payload) {
            Ok(v)
                if v["ids"]["user"].is_string()
                    && v["ids"]["assistant"].is_string()
                    && v["created"].is_boolean() =>
            {
                Ok(v)
            }
            Err(e) if matches!(e.0.as_str(), "source_deleted" | "source_conflict") => Err(e),
            Err(e) => return Err(format!("turn_queued:{e}").into()),
            Ok(_) => return Err("turn_queued:invalid_response".into()),
        };
        self.queue()?.execute(
            "DELETE FROM turns WHERE id=? AND body=?",
            params![id, bytes],
        )?;
        result
    }

    pub fn flush(&self) -> Result<Value> {
        let queue = self.queue()?;
        let ids = queue
            .prepare("SELECT id FROM turns WHERE ready=1 ORDER BY rowid")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut counts = json!({"delivered":0,"source_conflict":0,"source_deleted":0});
        let mut damaged = false;
        for id in ids {
            let row = queue
                .query_row(
                    "SELECT body FROM turns WHERE id=? AND ready=1",
                    [&id],
                    |r| r.get::<_, Vec<u8>>(0),
                )
                .optional()?;
            let Some(bytes) = row else {
                continue;
            };
            let category = match self.deliver(&id, &bytes) {
                Ok(_) => "delivered",
                Err(Error(e)) if e == DAMAGED => {
                    damaged = true;
                    continue;
                }
                Err(Error(e)) if e == "source_conflict" => "source_conflict",
                Err(Error(e)) if e == "source_deleted" => "source_deleted",
                Err(e) => return Err(e),
            };
            counts[category] = json!(counts[category].as_u64().unwrap() + 1);
        }
        if damaged {
            return Err(DAMAGED.into());
        }
        Ok(counts)
    }
}

/// Inspect only explicitly provisioned directories under this ledger.
pub fn profiles(ledger: &Ledger, port: u16, flush: bool, auto: bool) -> Result<Value> {
    let mut dirs = Vec::new();
    for child in fs::read_dir(&ledger.root)? {
        let child = child?;
        let name = child.file_name();
        let Some(entry) = name
            .to_str()
            .and_then(|s| s.strip_prefix("agent-"))
            .filter(|s| valid_entry(s))
        else {
            continue;
        };
        let path = child.path();
        if !child.file_type()?.is_dir()
            || external(&path).is_err()
            || auto && !path.join("outbox.sqlite3").is_file()
        {
            continue;
        }
        dirs.push((entry.to_owned(), path));
    }
    dirs.sort();
    let mut rows = Vec::new();
    for (entry, path) in dirs {
        let mut row = json!({"entry":entry});
        let check = (|| -> Result<()> {
            let agent = Agent::open(&path)?;
            if agent.port != port {
                return Err("port_mismatch".into());
            }
            if flush && agent.writer.is_some() {
                row.as_object_mut()
                    .unwrap()
                    .extend(agent.flush()?.as_object().unwrap().clone());
            }
            if !auto {
                row.as_object_mut()
                    .unwrap()
                    .extend(agent.status()?.as_object().unwrap().clone());
            }
            Ok(())
        })();
        if let Err(error) = check {
            row["error"] = json!(error.0);
        }
        rows.push(row);
    }
    Ok(Value::Array(rows))
}
