//! Ergonomic CLI helpers: default ledger path (`EVERNOOK_DATA_DIR`), output
//! formatting (`--format json|text`), local `recall` / `remember` / `facts`,
//! diagnostics (`doctor`), and `models test` (probe hook).
use evernook_host::profiles;
use evernook_memory::{self as memory, owner, render_fact_markdown, render_recall_markdown};
use evernook_storage::{
    CURRENT_SCHEMA_VERSION, DATABASE, Ledger, Result, bounded_text, now, verify_private_directory,
    verify_private_file,
};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::{
    env, fs,
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf, absolute},
    time::Duration,
};

const DEFAULT_DIR_NAME: &str = "EverNookData-0.6";
const DEFAULT_SERVICE_PORT: u16 = 8764;
const DEFAULT_LOCAL_PORT: u16 = 18765;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputFormat {
    Json,
    Text,
}

impl OutputFormat {
    pub fn parse(value: Option<&str>, default: Self) -> Result<Self> {
        match value {
            None => Ok(default),
            Some("json") => Ok(Self::Json),
            Some("text") => Ok(Self::Text),
            Some(_) => Err("invalid_arguments".into()),
        }
    }
}

/// Resolve the default ledger directory from `EVERNOOK_DATA_DIR` or platform
/// standard app-data location (`%LOCALAPPDATA%\EverNookData-0.6` on Windows,
/// `~/Library/Application Support/EverNookData-0.6` on macOS,
/// `$XDG_DATA_HOME/EverNookData-0.6` or `~/.local/share/EverNookData-0.6` on Linux).
pub fn default_ledger_dir() -> Result<PathBuf> {
    if let Some(dir) = env::var_os("EVERNOOK_DATA_DIR").filter(|v| !v.is_empty()) {
        return Ok(absolute(PathBuf::from(dir))?);
    }
    #[cfg(windows)]
    {
        if let Some(base) = env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return Ok(absolute(PathBuf::from(base).join(DEFAULT_DIR_NAME))?);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
            return Ok(absolute(
                PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join(DEFAULT_DIR_NAME),
            )?);
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return Ok(absolute(PathBuf::from(xdg).join(DEFAULT_DIR_NAME))?);
        }
        if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
            return Ok(absolute(
                PathBuf::from(home)
                    .join(".local")
                    .join("share")
                    .join(DEFAULT_DIR_NAME),
            )?);
        }
    }
    Err("data_dir_unavailable".into())
}

pub fn resolve_ledger_dir(explicit: Option<&str>) -> Result<PathBuf> {
    match explicit {
        Some(path) => Ok(absolute(path)?),
        None => default_ledger_dir(),
    }
}

pub fn render_output(op: &str, value: &Value, format: OutputFormat) -> Result<String> {
    match format {
        OutputFormat::Json => Ok(serde_json::to_string(value)?),
        OutputFormat::Text => Ok(format_text(op, value)),
    }
}

fn format_text(op: &str, value: &Value) -> String {
    match op {
        "recall" => {
            let (md, _) = render_recall_markdown(value, 16384, None);
            md
        }
        "remember" | "note" => {
            format!(
                "saved id={} memory={} created={} privacy={} topic={}",
                value["id"].as_str().unwrap_or(""),
                value["memory"].as_str().unwrap_or(""),
                value["created"].as_bool().unwrap_or(false),
                value["privacy"].as_str().unwrap_or("normal"),
                value["topic"].as_str().unwrap_or(""),
            )
        }
        "facts" => format_facts_text(value),
        "entity" => format_entity_text(value),
        "graph" => format_graph_text(value),
        "doctor" => format_doctor_text(value),
        "models" => format_models_text(value),
        _ => serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string()),
    }
}

fn format_facts_text(value: &Value) -> String {
    if value.get("fact").is_some() {
        let (md, _) = render_fact_markdown(value, 16384);
        return md;
    }
    let Some(items) = value["items"].as_array() else {
        return serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
    };
    if items.is_empty() {
        return "暂无可见现行事实。".into();
    }
    let mut out = format!("现行事实（{} 条）\n", items.len());
    for item in items {
        let slot = item["slot"].as_str().unwrap_or("");
        let text = item["text"].as_str().unwrap_or("");
        let privacy = if item["privacy"].as_i64() == Some(1) {
            "private"
        } else {
            "normal"
        };
        let topic = item["topic"].as_str().unwrap_or("");
        let valid = item["valid_at"].as_str().unwrap_or("");
        out.push_str(&format!(
            "- [{privacy}] {slot} ({topic}, 生效 {valid}): {text}\n"
        ));
    }
    out.trim_end().to_owned()
}

fn format_entity_text(value: &Value) -> String {
    let Some(entities) = value["entities"].as_array() else {
        return serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
    };
    if entities.is_empty() {
        return "未找到匹配的可见实体。".into();
    }
    let timeline_label = |row: &Value| {
        if value["timeline"] != true {
            return "";
        }
        match row["status"].as_str() {
            Some("current") => "[现行] ",
            Some("historical") => "[历史] ",
            _ => "",
        }
    };
    let mut out = String::new();
    for ent in entities {
        let canonical = ent["canonical"].as_str().unwrap_or("");
        let kind = ent["kind"].as_str().unwrap_or("");
        let id = ent["id"].as_str().unwrap_or("");
        out.push_str(&format!("实体 {canonical} [{kind}] ({id})\n"));
        if let Some(aliases) = ent["aliases"].as_array()
            && !aliases.is_empty()
        {
            let list: Vec<&str> = aliases.iter().filter_map(Value::as_str).collect();
            out.push_str(&format!("  别名: {}\n", list.join(", ")));
        }
    }
    if let Some(edges) = value["edges"].as_array()
        && !edges.is_empty()
    {
        out.push_str("关系:\n");
        for edge in edges {
            let src = edge["src_canonical"]
                .as_str()
                .or_else(|| edge["src"].as_str())
                .unwrap_or("");
            let pred = edge["predicate"].as_str().unwrap_or("");
            let dst = edge["dst_canonical"]
                .as_str()
                .or_else(|| edge["dst"].as_str())
                .unwrap_or("");
            let valid = edge["valid_from"].as_str().unwrap_or("");
            let status = timeline_label(edge);
            out.push_str(&format!(
                "  - {status}{src} --{pred}--> {dst} (生效 {valid})\n"
            ));
        }
    }
    if let Some(memories) = value["memories"].as_array()
        && !memories.is_empty()
    {
        out.push_str("相关记忆:\n");
        for mem in memories {
            let kind = mem["kind"].as_str().unwrap_or("");
            let text = mem["text"].as_str().unwrap_or("");
            let status = timeline_label(mem);
            out.push_str(&format!("  - {status}[{kind}] {text}\n"));
        }
    }
    out.trim_end().to_owned()
}

fn format_graph_text(value: &Value) -> String {
    format!(
        "图谱已重建: entities={} mentions={} edges={} links={}",
        value["entities"].as_u64().unwrap_or(0),
        value["mentions"].as_u64().unwrap_or(0),
        value["edges"].as_u64().unwrap_or(0),
        value["links"].as_u64().unwrap_or(0),
    )
}

fn format_doctor_text(value: &Value) -> String {
    let ok = value["ok"].as_bool().unwrap_or(false);
    let root = value["root"].as_str().unwrap_or("");
    let mut out = format!(
        "EverNook Doctor: {} ({root})\n",
        if ok { "OK" } else { "ISSUES FOUND" }
    );
    if let Some(checks) = value["checks"].as_array() {
        for check in checks {
            let status = check["status"].as_str().unwrap_or("unknown");
            let name = check["name"].as_str().unwrap_or("");
            let detail = check["detail"].as_str().unwrap_or("");
            out.push_str(&format!("  [{status}] {name}: {detail}\n"));
        }
    }
    out.trim_end().to_owned()
}

fn format_models_text(value: &Value) -> String {
    if let Some(results) = value["results"].as_array() {
        let mut out = String::from("Models test:\n");
        for row in results {
            let name = row["provider"].as_str().unwrap_or("default");
            let status = row["status"].as_str().unwrap_or("unknown");
            let detail = row["detail"].as_str().unwrap_or("");
            out.push_str(&format!("  [{status}] {name}: {detail}\n"));
        }
        return out.trim_end().to_owned();
    }
    if let Some(routes) = value["routes"].as_object() {
        if routes.is_empty() {
            return "未配置模型路由（仅词法模式）。".into();
        }
        let mut out = String::from("已配置模型路由:\n");
        for (task, tiers) in routes {
            if let Some(map) = tiers.as_object() {
                for (tier, info) in map {
                    let route = info["route"].as_str().unwrap_or("local");
                    let protocol = info["protocol"].as_str().unwrap_or("openai");
                    let model = info["model"].as_str().unwrap_or("");
                    out.push_str(&format!("  {task}.{tier}: {route} ({protocol}) {model}\n"));
                }
            }
        }
        return out.trim_end().to_owned();
    }
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

/// Run a local recall directly against the owner's ledger without requiring a
/// running RPC service or pairing token.
pub fn recall_local(
    book: &Ledger,
    query: &str,
    budget: usize,
    deep: bool,
    private: bool,
    topic: Option<&str>,
) -> Result<Value> {
    bounded_text(query, 4096, true)?;
    if !(512..=65536).contains(&budget) {
        return Err("invalid_budget".into());
    }
    if let Some(t) = topic
        && !memory::TOPICS.contains(&t)
    {
        return Err("invalid_topic".into());
    }
    // Use an ephemeral local read-only query over the owner's ledger via
    // memory::owner/catalog or a short-lived local recall helper.
    // To reuse the full retrieval pipeline faithfully without mutating `clients`,
    // check whether a direct query against current memories + originals fits
    // or run `memory::context` through an owner-authorized read snapshot.
    // Because `memory::context` requires a `clients` token, synthesize a local
    // read-only bundle via direct SQLite FTS + current facts/memories matching
    // `memory::context`'s output shape so `render_recall_markdown` works 1:1.
    let tier = i64::from(private);
    let at = now();
    let fts_expr = evernook_storage::lexical::query_expression(query, false);
    book.read(|db| {
        let proj = memory::projection(db)?;
        let mut memories_out = Vec::new();
        let mut evidence_out = Vec::new();

        if !fts_expr.is_empty() {
            let topic_filter = if topic.is_some() {
                " AND v.topic = ?5"
            } else {
                ""
            };
            let sql = format!(
                "{proj} SELECT v.id, v.kind, v.slot, v.body, v.action, v.privacy,
                        v.valid, v.known, v.expires, v.decided, v.topic
                 FROM memory_search s
                 JOIN visible v ON v.seq = s.rowid
                 WHERE memory_search MATCH ?4 AND v.privacy <= ?1{topic_filter}
                 ORDER BY s.rank, v.seq DESC
                 LIMIT 24"
            );
            let mut stmt = db.prepare(&sql)?;
            let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
                let id: String = r.get(0)?;
                let kind: String = r.get(1)?;
                let mut item = json!({
                    "id": id,
                    "kind": kind,
                    "slot": r.get::<_, String>(2)?,
                    "text": r.get::<_, String>(3)?,
                    "action": r.get::<_, String>(4)?,
                    "privacy": r.get::<_, i64>(5)?,
                    "valid_at": r.get::<_, String>(6)?,
                    "known_at": r.get::<_, String>(7)?,
                    "topic": r.get::<_, String>(10)?,
                    "sources": [],
                });
                if let Some(exp) = r.get::<_, Option<String>>(8)? {
                    item["expires_at"] = json!(exp);
                }
                if kind == "fact" {
                    item["fact_key"] = json!(format!("fact:{id}"));
                }
                Ok(item)
            };
            let rows: Vec<Value> = if let Some(t) = topic {
                stmt.query_map(
                    rusqlite::params![tier, &at, None::<&str>, &fts_expr, t],
                    map_row,
                )?
                .collect::<rusqlite::Result<_>>()?
            } else {
                stmt.query_map(
                    rusqlite::params![tier, &at, None::<&str>, &fts_expr],
                    map_row,
                )?
                .collect::<rusqlite::Result<_>>()?
            };
            memories_out = rows;
        }

        // Attach source references for matched memories.
        let mut ref_stmt = db.prepare(
            "SELECT r.evidence, e.role, e.occurred, r.start, r.end
             FROM refs r JOIN evidence e ON e.id = r.evidence
             WHERE r.memory = ?1 AND e.hidden = 0 AND e.privacy <= ?2
             ORDER BY e.occurred, r.evidence, r.start, r.end",
        )?;
        for item in &mut memories_out {
            if let Some(mid) = item["id"].as_str().map(str::to_owned) {
                let refs: Vec<Value> = ref_stmt
                    .query_map(rusqlite::params![mid, tier], |r| {
                        Ok(json!({
                            "id": r.get::<_, String>(0)?,
                            "role": r.get::<_, String>(1)?,
                            "occurred_at": r.get::<_, String>(2)?,
                            "start": r.get::<_, u32>(3)?,
                            "end": r.get::<_, u32>(4)?,
                        }))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                item["sources"] = Value::Array(refs);
            }
        }

        if (deep || memories_out.len() < 2) && !fts_expr.is_empty() {
            // Match the topic against current visible citations before ranking,
            // including sources whose memory summary did not match the query.
            let sql = format!(
                "{proj} SELECT e.id, e.role, e.occurred, e.privacy, e.body
                 FROM original_search s
                 JOIN evidence e ON e.rowid = s.rowid
                 WHERE original_search MATCH ?4
                   AND e.hidden = 0 AND e.privacy <= ?1
                   AND NOT EXISTS (SELECT 1 FROM approval_intents a WHERE a.evidence = e.id)
                   AND (?5 IS NULL OR e.id IN (
                       SELECT r.evidence FROM visible v JOIN refs r ON r.memory = v.id
                       WHERE v.topic = ?5
                   ))
                 ORDER BY s.rank, e.recorded DESC
                 LIMIT 12"
            );
            let mut stmt = db.prepare(&sql)?;
            evidence_out = stmt
                .query_map(
                    rusqlite::params![tier, &at, None::<&str>, &fts_expr, topic],
                    |r| {
                        Ok(json!({
                            "id": r.get::<_, String>(0)?,
                            "role": r.get::<_, String>(1)?,
                            "occurred_at": r.get::<_, String>(2)?,
                            "privacy": r.get::<_, i64>(3)?,
                            "text": r.get::<_, String>(4)?,
                        }))
                    },
                )?
                .collect::<rusqlite::Result<_>>()?;
        }

        // Enforce the requested UTF-8 byte budget.
        let mut bundle = json!({
            "soul": [],
            "user": [],
            "active": [],
            "care": [],
            "memories": [],
            "evidence": [],
            "truncated": false,
        });
        for item in memories_out {
            bundle["memories"].as_array_mut().unwrap().push(item);
            if serde_json::to_vec(&bundle)?.len() > budget {
                bundle["memories"].as_array_mut().unwrap().pop();
                bundle["truncated"] = json!(true);
                break;
            }
        }
        for item in evidence_out {
            bundle["evidence"].as_array_mut().unwrap().push(item);
            if serde_json::to_vec(&bundle)?.len() > budget {
                bundle["evidence"].as_array_mut().unwrap().pop();
                bundle["truncated"] = json!(true);
                break;
            }
        }
        Ok(bundle)
    })
}

/// Query current facts (either a specific slot or all current visible facts).
pub fn facts_local(book: &Ledger, slot: Option<&str>, private: bool) -> Result<Value> {
    let tier = i64::from(private);
    let at = now();
    if let Some(slot) = slot {
        bounded_text(slot, 160, false)?;
        return book.read(|db| {
            let resolved_slot = if let Some(mem_id) = slot.strip_prefix("fact:") {
                let proj = memory::projection(db)?;
                let found: Option<String> = db
                    .prepare(&format!(
                        "{proj} SELECT slot FROM classified
                         WHERE id = ?4 AND kind = 'fact' AND state = 'active' AND privacy <= ?1
                         LIMIT 1"
                    ))?
                    .query_row(rusqlite::params![tier, &at, None::<&str>, mem_id], |r| {
                        r.get(0)
                    })
                    .optional()?;
                match found {
                    Some(s) => s,
                    None => return Ok(json!({"slot": slot, "fact": null, "quotes": []})),
                }
            } else {
                slot.to_owned()
            };
            let Some(fact) = memory::fact_at(db, &resolved_slot, &at, &at, tier)? else {
                return Ok(json!({"slot": slot, "fact": null, "quotes": []}));
            };
            let id = fact["id"].as_str().unwrap_or_default().to_owned();
            let mut stmt = db.prepare(
                "SELECT e.id, e.role, e.occurred, e.body, r.start, r.end
                 FROM refs r JOIN evidence e ON e.id = r.evidence
                 WHERE r.memory = ?1 AND e.hidden = 0 AND e.privacy <= ?2
                 ORDER BY e.occurred, e.id, r.start, r.end",
            )?;
            let quotes: Vec<Value> = stmt
                .query_map(rusqlite::params![&id, tier], |r| {
                    let start = r.get::<_, u32>(4)? as usize;
                    let end = r.get::<_, u32>(5)? as usize;
                    let body: String = r.get(3)?;
                    let excerpt = memory::source_span(&body, start, end, false).unwrap_or(body);
                    Ok(json!({
                        "id": r.get::<_, String>(0)?,
                        "role": r.get::<_, String>(1)?,
                        "occurred_at": r.get::<_, String>(2)?,
                        "start": start,
                        "end": end,
                        "text": excerpt,
                    }))
                })?
                .collect::<rusqlite::Result<_>>()?;
            let mut fact_obj = json!({
                "id": fact["id"],
                "kind": "fact",
                "slot": fact["slot"],
                "text": fact["body"],
                "action": fact["action"],
                "privacy": fact["privacy"],
                "valid_at": fact["valid"],
                "known_at": fact["known"],
                "topic": fact["topic"],
                "fact_key": format!("fact:{id}"),
            });
            if !fact["expires"].is_null() {
                fact_obj["expires_at"] = fact["expires"].clone();
            }
            Ok(json!({"slot": slot, "fact": fact_obj, "quotes": quotes, "truncated": false}))
        });
    }
    book.read(|db| {
        let proj = memory::projection(db)?;
        let sql = format!(
            "{proj} SELECT id, slot, body, action, privacy, valid, known, expires, topic
             FROM visible
             WHERE kind = 'fact' AND privacy <= ?1
             ORDER BY decided DESC, seq DESC
             LIMIT 100"
        );
        let mut stmt = db.prepare(&sql)?;
        let items: Vec<Value> = stmt
            .query_map(rusqlite::params![tier, &at, None::<&str>], |r| {
                let id: String = r.get(0)?;
                let mut row = json!({
                    "id": id,
                    "slot": r.get::<_, String>(1)?,
                    "text": r.get::<_, String>(2)?,
                    "action": r.get::<_, String>(3)?,
                    "privacy": r.get::<_, i64>(4)?,
                    "valid_at": r.get::<_, String>(5)?,
                    "known_at": r.get::<_, String>(6)?,
                    "topic": r.get::<_, String>(8)?,
                    "fact_key": format!("fact:{id}"),
                });
                if let Some(exp) = r.get::<_, Option<String>>(7)? {
                    row["expires_at"] = json!(exp);
                }
                Ok(row)
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(json!({"items": items, "count": items.len()}))
    })
}

/// Comprehensive local diagnostics: ledger permissions, schema version, service
/// reachability, pairings/outboxes, models config, and vector index state.
pub fn doctor(root: &Path, port: Option<u16>, models_config: Option<&Path>) -> Result<Value> {
    let mut checks = Vec::new();
    let mut ok = true;

    let mut push = |name: &str, status: &str, detail: String, extra: Option<Value>| {
        if status == "fail" {
            ok = false;
        }
        let mut entry = json!({"name": name, "status": status, "detail": detail});
        if let Some(extra) = extra {
            entry["data"] = extra;
        }
        checks.push(entry);
    };

    // 1. Directory & database private permissions + read-only schema inspection
    // (never triggers a one-way v1-v3 -> v4 schema migration during diagnostics).
    let dir_exists = root.try_exists().unwrap_or(false);
    let db_path = root.join(DATABASE);
    let mut opened: Option<Ledger> = None;
    let mut summary: Option<evernook_storage::LedgerSummary> = None;
    if !dir_exists {
        push(
            "ledger_permissions",
            "fail",
            format!("ledger directory does not exist: {}", root.display()),
            None,
        );
    } else {
        let dir_check = verify_private_directory(root);
        let file_check = verify_private_file(&db_path);
        match (dir_check, file_check) {
            (Ok(()), Ok(())) => {
                push(
                    "ledger_permissions",
                    "ok",
                    "private directory and database ACL verified".into(),
                    None,
                );
                match Ledger::inspect_readonly(root) {
                    Ok(info) => {
                        if info.schema_version == CURRENT_SCHEMA_VERSION {
                            match Ledger::open(root) {
                                Ok(book) => opened = Some(book),
                                Err(e) => push(
                                    "ledger_open",
                                    "fail",
                                    format!("failed to open ledger: {e}"),
                                    None,
                                ),
                            }
                        }
                        summary = Some(info);
                    }
                    Err(e) => push(
                        "ledger_open",
                        "fail",
                        format!("failed to inspect ledger: {e}"),
                        None,
                    ),
                }
            }
            (Err(e), _) => push(
                "ledger_permissions",
                "fail",
                format!("directory permission check failed: {e}"),
                None,
            ),
            (Ok(()), Err(e)) => push(
                "ledger_permissions",
                "fail",
                format!("database file permission check failed: {e}"),
                None,
            ),
        }
    }

    // 2. Schema version & integrity metadata.
    if let Some(info) = &summary {
        let ver = info.schema_version;
        let status = if ver == CURRENT_SCHEMA_VERSION {
            "ok"
        } else {
            "warn"
        };
        let suffix = if ver < CURRENT_SCHEMA_VERSION {
            "; read-only check did not migrate"
        } else {
            ""
        };
        push(
            "schema",
            status,
            format!(
                "user_version={ver} (current={CURRENT_SCHEMA_VERSION}{suffix}), evidence={}, active_memories={}, clients={}",
                info.evidence, info.active_memories, info.clients
            ),
            Some(json!({
                "user_version": ver,
                "current_version": CURRENT_SCHEMA_VERSION,
                "evidence": info.evidence,
                "active_memories": info.active_memories,
                "clients": info.clients,
            })),
        );
    }

    // 3. Service loopback reachability.
    let probe_ports: Vec<u16> = match port {
        Some(p) => vec![p],
        None => vec![DEFAULT_SERVICE_PORT, DEFAULT_LOCAL_PORT],
    };
    let mut reachable_port = None;
    for p in &probe_ports {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, *p));
        if TcpStream::connect_timeout(&addr, Duration::from_millis(150)).is_ok() {
            reachable_port = Some(*p);
            break;
        }
    }
    match reachable_port {
        Some(p) => push(
            "service",
            "ok",
            format!("loopback listener reachable at 127.0.0.1:{p}"),
            Some(json!({"reachable": true, "port": p})),
        ),
        None => push(
            "service",
            "info",
            format!(
                "no active loopback listener detected on ports {:?} (start with `evernook serve` or `evernook local`)",
                probe_ports
            ),
            Some(json!({"reachable": false, "checked_ports": probe_ports})),
        ),
    }

    // 4. Pairings & outboxes.
    if let Some(book) = &opened {
        let check_port = reachable_port.or(port).unwrap_or(DEFAULT_SERVICE_PORT);
        match profiles(book, check_port, false, false) {
            Ok(rows) => {
                let count = rows.as_array().map_or(0, Vec::len);
                let mut pending_total = 0i64;
                if let Some(arr) = rows.as_array() {
                    for row in arr {
                        pending_total += row["pending"].as_i64().unwrap_or(0);
                    }
                }
                push(
                    "pairings",
                    "ok",
                    format!("{count} agent profile(s), {pending_total} pending outbox turn(s)"),
                    Some(
                        json!({"count": count, "pending_outbox": pending_total, "profiles": rows}),
                    ),
                );
            }
            Err(e) => push(
                "pairings",
                "warn",
                format!("unable to inspect agent profiles: {e}"),
                None,
            ),
        }
    }

    // 5. Models config state.
    let desktop_models = root.join("desktop-models.json");
    if let Some(cfg) = models_config {
        match fs::metadata(cfg) {
            Ok(m) if m.is_file() => match opened.as_ref() {
                Some(book) => match evernook_models::Models::new(book, Some(cfg)) {
                    Ok(_) => push(
                        "models_config",
                        "ok",
                        format!("validated models config {}", cfg.display()),
                        None,
                    ),
                    Err(e) => push(
                        "models_config",
                        "fail",
                        format!("invalid models config {}: {e}", cfg.display()),
                        None,
                    ),
                },
                None => {
                    let status = if summary.is_some() { "warn" } else { "fail" };
                    let detail = if summary.is_some() {
                        format!(
                            "skipped models config validation until ledger schema is upgraded ({})",
                            cfg.display()
                        )
                    } else {
                        format!(
                            "cannot validate models config {} without a readable ledger",
                            cfg.display()
                        )
                    };
                    push("models_config", status, detail, None);
                }
            },
            _ => push(
                "models_config",
                "fail",
                format!("models config file not found: {}", cfg.display()),
                None,
            ),
        }
    } else if desktop_models.is_file() {
        match verify_private_file(&desktop_models) {
            Ok(()) => push(
                "models_config",
                "ok",
                "desktop-models.json present with private permissions".into(),
                None,
            ),
            Err(e) => push(
                "models_config",
                "fail",
                format!("desktop-models.json permission check failed: {e}"),
                None,
            ),
        }
    } else {
        push(
            "models_config",
            "info",
            "no models config specified (lexical-only mode)".into(),
            None,
        );
    }

    // 6. Vector / ANN index state.
    if let Some(book) = &opened {
        let mut ann_files = Vec::new();
        if let Ok(entries) = fs::read_dir(&book.root) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if let Some(s) = name.to_str()
                    && s.starts_with("ann-")
                    && s.ends_with(".usearch")
                {
                    let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    ann_files.push(json!({"file": s, "bytes": len}));
                }
            }
        }
        let emb_info = book.read(|db| {
            if !db.table_exists(None, "ann_embeddings")? {
                return Ok((0i64, 0i64));
            }
            let embeddings: i64 =
                db.query_row("SELECT count(*) FROM ann_embeddings", [], |r| r.get(0))?;
            let snapshots: i64 = if db.table_exists(None, "ann_snapshots")? {
                db.query_row("SELECT count(*) FROM ann_snapshots", [], |r| r.get(0))?
            } else {
                0
            };
            Ok((embeddings, snapshots))
        });
        match emb_info {
            Ok((embeddings, snapshots)) => push(
                "vector_index",
                "ok",
                format!(
                    "{} index file(s), {} cached embedding(s), {} snapshot(s)",
                    ann_files.len(),
                    embeddings,
                    snapshots
                ),
                Some(json!({
                    "files": ann_files,
                    "embeddings": embeddings,
                    "snapshots": snapshots,
                })),
            ),
            Err(e) => push(
                "vector_index",
                "warn",
                format!("vector state query failed: {e}"),
                None,
            ),
        }
    }

    Ok(json!({
        "ok": ok,
        "root": root,
        "checks": checks,
    }))
}

/// List configured model routes without exposing URLs or API keys.
pub fn models_list(book: &Ledger, config: Option<&Path>) -> Result<Value> {
    let (models, source) = if let Some(cfg) = config {
        (
            evernook_models::Models::new(book, Some(cfg))?,
            Some(cfg.to_path_buf()),
        )
    } else {
        let desktop_cfg = book.root.join("desktop-models.json");
        if desktop_cfg.is_file() {
            (evernook_models::Models::desktop(book)?, Some(desktop_cfg))
        } else {
            return Ok(json!({
                "config": null,
                "routes": {},
            }));
        }
    };
    Ok(json!({
        "config": source,
        "routes": models.routes()?,
    }))
}

/// Validate and probe configured model routes via `Models::probe_all`.
pub fn models_test(book: &Ledger, config: Option<&Path>) -> Result<Value> {
    let (models, source) = if let Some(cfg) = config {
        (
            evernook_models::Models::new(book, Some(cfg))?,
            Some(cfg.to_path_buf()),
        )
    } else {
        let desktop_cfg = book.root.join("desktop-models.json");
        if desktop_cfg.is_file() {
            (evernook_models::Models::desktop(book)?, Some(desktop_cfg))
        } else {
            return Ok(json!({
                "ok": true,
                "config": null,
                "routes": {},
                "results": [{
                    "provider": "none",
                    "status": "unconfigured",
                    "detail": "no models configuration supplied (pass --models <file>)"
                }]
            }));
        }
    };
    let probes = models.probe_all()?;
    let mut results = Vec::new();
    let mut all_ok = true;
    if let Some(by_task) = probes.as_object() {
        for (task, slots) in by_task {
            if let Some(slot_map) = slots.as_object() {
                for (slot, report) in slot_map {
                    let ok = report["ok"].as_bool().unwrap_or(false);
                    all_ok &= ok;
                    let protocol = report["protocol"].as_str().unwrap_or("unknown");
                    let latency = report["latency_ms"].as_u64().unwrap_or(0);
                    let detail = if ok {
                        let avail = match report["model_available"].as_bool() {
                            Some(true) => "model available",
                            Some(false) => "reachable (configured model not listed)",
                            None => "reachable",
                        };
                        format!("{protocol} {avail} ({latency}ms)")
                    } else {
                        let err = report["error"].as_str().unwrap_or("probe_failed");
                        format!("{protocol} failed: {err} ({latency}ms)")
                    };
                    results.push(json!({
                        "provider": format!("{task}.{slot}"),
                        "status": if ok { "ok" } else { "fail" },
                        "detail": detail,
                        "report": report,
                    }));
                }
            }
        }
    }
    if results.is_empty() {
        results.push(json!({
            "provider": "none",
            "status": "unconfigured",
            "detail": "models configuration contains no active routes",
        }));
    }
    Ok(json!({
        "ok": all_ok,
        "config": source,
        "routes": probes,
        "results": results,
    }))
}

/// Query an entity and its visible relations/memories locally from the owner's ledger.
pub fn entity_local(
    book: &Ledger,
    name: &str,
    kind: Option<&str>,
    private: bool,
    timeline: bool,
) -> Result<Value> {
    bounded_text(name, 160, false)?;
    if let Some(k) = kind {
        evernook_storage::identifier(k)?;
    }
    let tier = i64::from(private);
    let at = now();
    let trimmed = name.trim();
    let norm_query = evernook_storage::lexical::normalize(trimmed);
    let source_table = if timeline { "classified" } else { "visible" };
    book.read(|db| {
        let proj = memory::projection(db)?;
        // Only admit entities backed by at least one currently visible (or
        // classified when `--timeline`) mention or edge, and resolve aliases
        // strictly via `{source_table}` with NFKC+casefold parity.
        let candidates: Vec<(String, String, String, i64)> = db
            .prepare(&format!(
                "{proj}
                 SELECT DISTINCT e.id, e.canonical, e.kind, e.privacy
                 FROM entities e
                 WHERE e.privacy <= ?1 AND (?4 IS NULL OR e.kind = ?4)
                   AND (
                       EXISTS (
                           SELECT 1 FROM entity_mentions em
                           JOIN {source_table} m ON m.id = em.memory
                           WHERE em.entity = e.id AND m.privacy <= ?1
                       )
                       OR EXISTS (
                           SELECT 1 FROM entity_edges ee
                           JOIN {source_table} m ON m.id = ee.memory
                           WHERE (ee.src = e.id OR ee.dst = e.id)
                             AND ee.privacy <= ?1 AND m.privacy <= ?1
                       )
                   )
                 ORDER BY e.privacy ASC, e.kind ASC, e.id ASC"
            ))?
            .query_map(rusqlite::params![tier, &at, None::<&str>, kind], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<rusqlite::Result<_>>()?;

        let mut alias_stmt = db.prepare(&format!(
            "{proj}
             SELECT DISTINCT a.alias FROM entity_aliases a
             JOIN {source_table} m ON m.id = a.memory
             WHERE m.privacy <= ?1 AND a.entity = ?4
             ORDER BY a.alias LIMIT 32"
        ))?;

        let mut entities: Vec<(String, String, String, i64, Vec<String>)> = Vec::new();
        for (eid, canonical, ekind, epriv) in candidates {
            let aliases: Vec<String> = alias_stmt
                .query_map(rusqlite::params![tier, &at, None::<&str>, &eid], |r| {
                    r.get(0)
                })?
                .collect::<rusqlite::Result<_>>()?;
            let matched = eid == trimmed
                || evernook_storage::lexical::normalize(&canonical) == norm_query
                || aliases
                    .iter()
                    .any(|a| evernook_storage::lexical::normalize(a) == norm_query);
            if matched {
                entities.push((eid, canonical, ekind, epriv, aliases));
                if entities.len() >= 16 {
                    break;
                }
            }
        }
        if entities.is_empty() {
            return Ok(json!({
                "query": trimmed,
                "timeline": timeline,
                "entities": [],
                "memories": [],
                "edges": [],
            }));
        }
        let ids: Vec<String> = entities.iter().map(|e| e.0.clone()).collect();
        let encoded_ids = serde_json::to_string(&ids)?;
        let ent_json: Vec<Value> = entities
            .iter()
            .map(|(eid, canonical, ekind, epriv, aliases)| {
                json!({
                    "id": eid,
                    "canonical": canonical,
                    "kind": ekind,
                    "privacy": epriv,
                    "aliases": aliases,
                })
            })
            .collect();

        let memories: Vec<Value> = db
            .prepare(&format!(
                "{proj}
                 SELECT DISTINCT m.id, m.kind, m.slot, m.body, m.state, m.privacy,
                        m.valid, coalesce(m.decided, m.known), m.topic, m.status
                 FROM entity_mentions em
                 JOIN {source_table} m ON m.id = em.memory
                 WHERE em.entity IN (SELECT value FROM json_each(?4))
                   AND m.privacy <= ?1
                 ORDER BY m.valid DESC, m.seq DESC
                 LIMIT 50"
            ))?
            .query_map(
                rusqlite::params![tier, &at, None::<&str>, &encoded_ids],
                |r| {
                    Ok(json!({
                        "id": r.get::<_, String>(0)?,
                        "kind": r.get::<_, String>(1)?,
                        "slot": r.get::<_, String>(2)?,
                        "text": r.get::<_, String>(3)?,
                        "state": r.get::<_, String>(4)?,
                        "privacy": r.get::<_, i64>(5)?,
                        "valid_at": r.get::<_, String>(6)?,
                        "known_at": r.get::<_, String>(7)?,
                        "topic": r.get::<_, String>(8)?,
                        "status": r.get::<_, String>(9)?,
                    }))
                },
            )?
            .collect::<rusqlite::Result<_>>()?;

        // The cached edge end can reflect a revision whose source is now hidden.
        // Derive it from the same readable, same-tier revisions as entity_timeline.
        let edges: Vec<Value> = db
            .prepare(&format!(
                "{proj}, revisions AS (
                     SELECT target, privacy, min(valid) AS invalid_at
                     FROM classified
                     WHERE kind='fact' AND state='active' AND decided<=?2
                       AND action IN ('change','correct','retract','dispute')
                     GROUP BY target, privacy
                 )
                 SELECT ee.src, s.canonical, ee.predicate, ee.dst, d.canonical,
                        ee.memory, ee.valid_from,
                        CASE WHEN m.expires IS NULL OR rev.invalid_at < m.expires
                            THEN rev.invalid_at ELSE m.expires END, ee.known_at, m.status
                 FROM entity_edges ee
                 JOIN entities s ON s.id = ee.src AND s.privacy <= ?1
                 JOIN entities d ON d.id = ee.dst AND d.privacy <= ?1
                 JOIN {source_table} m ON m.id = ee.memory AND m.privacy <= ?1
                 LEFT JOIN revisions rev ON rev.target=m.id AND rev.privacy=m.privacy
                 WHERE ee.privacy <= ?1
                   AND (ee.src IN (SELECT value FROM json_each(?4))
                        OR ee.dst IN (SELECT value FROM json_each(?4)))
                 ORDER BY ee.valid_from DESC, ee.known_at DESC
                 LIMIT 64"
            ))?
            .query_map(
                rusqlite::params![tier, &at, None::<&str>, &encoded_ids],
                |r| {
                    Ok(json!({
                        "src": r.get::<_, String>(0)?,
                        "src_canonical": r.get::<_, String>(1)?,
                        "predicate": r.get::<_, String>(2)?,
                        "dst": r.get::<_, String>(3)?,
                        "dst_canonical": r.get::<_, String>(4)?,
                        "memory_id": r.get::<_, String>(5)?,
                        "valid_from": r.get::<_, String>(6)?,
                        "invalid_at": r.get::<_, Option<String>>(7)?,
                        "known_at": r.get::<_, String>(8)?,
                        "status": r.get::<_, String>(9)?,
                    }))
                },
            )?
            .collect::<rusqlite::Result<_>>()?;

        Ok(json!({
            "query": trimmed,
            "timeline": timeline,
            "entities": ent_json,
            "memories": memories,
            "edges": edges,
        }))
    })
}

/// Rebuild the derived entity & memory link graph from active memories.
pub fn graph_rebuild(book: &Ledger) -> Result<Value> {
    owner(book, "rebuild_graph", &json!({}))
}

/// Remember a quick owner note directly (inline text or stdin fallback).
pub fn remember(
    book: &Ledger,
    text: &str,
    privacy: &str,
    topic: &str,
    source_id: Option<&str>,
) -> Result<Value> {
    if !matches!(privacy, "normal" | "private") {
        return Err("invalid_privacy".into());
    }
    let mut data = json!({
        "text": text,
        "topic": topic,
        "privacy": privacy,
    });
    if let Some(source) = source_id {
        data["id"] = json!(source);
    }
    owner(book, "note", &data)
}
