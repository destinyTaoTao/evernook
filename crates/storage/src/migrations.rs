//! Versioned SQLite schema migrations and derived-object maintenance.
use crate::{Result, lexical};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::sync::LazyLock;

pub const APPLICATION_ID: i64 = 0x45564e4b;
pub const MIN_SCHEMA_VERSION: i64 = 1;
pub const CURRENT_SCHEMA_VERSION: i64 = 4;

struct Migration {
    version: i64,
    apply: fn(&Connection) -> Result<()>,
}

const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 2,
        apply: migrate_v1_to_v2,
    },
    Migration {
        version: 3,
        apply: migrate_v2_to_v3,
    },
    Migration {
        version: 4,
        apply: migrate_v3_to_v4,
    },
];

const DERIVED_OBJECTS: [&str; 33] = [
    "catalog_generation",
    "catalog_memory_order",
    "catalog_prune_floor",
    "memory_topics",
    "evidence_clock",
    "run_attempts_job",
    "dream_schedule",
    "job_outcomes",
    "dream_merges",
    "micro_processed",
    "micro_progress",
    "dream_partitions",
    "run_memory_exposure",
    "action_facts",
    "recall_heat",
    "view_exports",
    "evidence_user_occurred",
    "memories_target",
    "memories_base",
    "memories_active_normal",
    "evidence_recorded_id",
    "entities",
    "entity_aliases",
    "entity_mentions",
    "entity_edges",
    "memory_links",
    "entities_canonical",
    "entity_aliases_alias",
    "entity_mentions_memory",
    "entity_edges_src",
    "entity_edges_dst",
    "entity_edges_memory",
    "memory_links_dst",
];

pub fn is_supported_version(version: i64) -> bool {
    (MIN_SCHEMA_VERSION..=CURRENT_SCHEMA_VERSION).contains(&version)
}

pub fn schema_version(db: &Connection) -> Result<i64> {
    Ok(db.query_row("PRAGMA user_version", [], |r| r.get(0))?)
}

fn install_v1_extensions(db: &Connection) -> Result<()> {
    db.execute_batch(include_str!("extensions.sql"))?;
    // If the floor table was lost, persist the recoverable boundary in the
    // same transaction as its recreation. Preserve any recorded exact floor.
    for ceiling in [0, 1] {
        let floor = catalog_prune_floor(db, ceiling)?;
        if floor > 0 {
            db.execute(
                "INSERT INTO catalog_prune_floor(ceiling,floor) VALUES (?1,?2)
                 ON CONFLICT(ceiling) DO NOTHING",
                params![ceiling, floor],
            )?;
        }
    }
    if !db.table_exists(None, "action_facts")? {
        db.execute_batch(
            "CREATE TABLE action_facts(
            item TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE, fact TEXT NOT NULL,
            PRIMARY KEY(item,fact));
            INSERT OR IGNORE INTO action_facts
            SELECT a.id,f.id FROM memories a JOIN refs ar ON ar.memory=a.id
            JOIN refs fr ON fr.evidence=ar.evidence AND ar.start<fr.end AND fr.start<ar.end
            JOIN memories f ON f.id=fr.memory WHERE a.kind IN ('active','care')
            AND f.kind='fact' AND f.state='active' AND f.privacy<=a.privacy;",
        )?;
    }
    Ok(())
}

fn migrate_v1_to_v2(db: &Connection) -> Result<()> {
    // Keep new indexes narrow/partial to minimize capture/write overhead (ADR 0001).
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS memories_target
            ON memories(target) WHERE target IS NOT NULL;
         CREATE INDEX IF NOT EXISTS memories_base
            ON memories(base) WHERE base IS NOT NULL;
         CREATE INDEX IF NOT EXISTS memories_active_normal
            ON memories(decided DESC, seq DESC) WHERE state = 'active' AND privacy = 0;
         CREATE INDEX IF NOT EXISTS evidence_recorded_id
            ON evidence(recorded DESC, id DESC);",
    )?;
    Ok(())
}

fn migrate_v2_to_v3(db: &Connection) -> Result<()> {
    // Rebuildable SQLite-native entity & association graph tables. Every
    // mention, alias, edge, and link is bound to memories(id) with ON DELETE
    // CASCADE and restricted to privacy IN (0, 1) so Secret never enters.
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS entities(
            id TEXT PRIMARY KEY,
            canonical TEXT NOT NULL,
            kind TEXT NOT NULL,
            privacy INTEGER NOT NULL CHECK(privacy IN (0, 1)),
            UNIQUE(canonical, kind, privacy)
        );
        CREATE INDEX IF NOT EXISTS entities_canonical
            ON entities(canonical, privacy);
        CREATE TABLE IF NOT EXISTS entity_aliases(
            entity TEXT NOT NULL REFERENCES entities(id) ON DELETE CASCADE,
            alias TEXT NOT NULL,
            memory TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
            PRIMARY KEY(entity, alias, memory)
        );
        CREATE INDEX IF NOT EXISTS entity_aliases_alias
            ON entity_aliases(alias, entity);
        CREATE TABLE IF NOT EXISTS entity_mentions(
            entity TEXT NOT NULL REFERENCES entities(id) ON DELETE CASCADE,
            memory TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
            start INTEGER NOT NULL,
            end INTEGER NOT NULL,
            PRIMARY KEY(entity, memory, start, end)
        );
        CREATE INDEX IF NOT EXISTS entity_mentions_memory
            ON entity_mentions(memory);
        CREATE TABLE IF NOT EXISTS entity_edges(
            src TEXT NOT NULL REFERENCES entities(id) ON DELETE CASCADE,
            predicate TEXT NOT NULL,
            dst TEXT NOT NULL REFERENCES entities(id) ON DELETE CASCADE,
            memory TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
            valid_from TEXT NOT NULL,
            invalid_at TEXT,
            known_at TEXT NOT NULL,
            privacy INTEGER NOT NULL CHECK(privacy IN (0, 1)),
            PRIMARY KEY(src, predicate, dst, memory)
        );
        CREATE INDEX IF NOT EXISTS entity_edges_src
            ON entity_edges(src, privacy);
        CREATE INDEX IF NOT EXISTS entity_edges_dst
            ON entity_edges(dst, privacy);
        CREATE INDEX IF NOT EXISTS entity_edges_memory
            ON entity_edges(memory);
        CREATE TABLE IF NOT EXISTS memory_links(
            src TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
            dst TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
            relation TEXT NOT NULL,
            weight REAL NOT NULL DEFAULT 1.0,
            origin TEXT NOT NULL,
            PRIMARY KEY(src, dst, relation, origin)
        );
        CREATE INDEX IF NOT EXISTS memory_links_dst
            ON memory_links(dst);",
    )?;
    Ok(())
}

fn migrate_v3_to_v4(db: &Connection) -> Result<()> {
    // Rebuild derived FTS5 tables as contentless (`content=''`,
    // `contentless_delete=1`) keyed directly by `evidence.rowid` and
    // `memories.seq`. Raw evidence and memory bodies remain authoritative in
    // `evidence` and `memories`, eliminating redundant `*_search_content`
    // storage (~50% DB footprint reduction) while retaining rowid-keyed DELETE.
    // Note: SQLite FTS5 `contentless_delete=1` already purges posting lists on
    // rowid DELETE and rejects the legacy `'secure-delete'` config command.
    db.execute_batch(
        "DROP TABLE IF EXISTS original_search;
         DROP TABLE IF EXISTS memory_search;
         CREATE VIRTUAL TABLE original_search USING fts5(terms, content='', contentless_delete=1);
         CREATE VIRTUAL TABLE memory_search USING fts5(terms, content='', contentless_delete=1);",
    )?;
    // Repopulate visible non-secret, non-receipt evidence rows.
    let mut ev_rows = db.prepare(
        "SELECT e.rowid, e.body FROM evidence e
         WHERE e.hidden = 0 AND e.privacy < 2 AND e.body IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM approval_intents a WHERE a.evidence = e.id)",
    )?;
    let mut ins_ev = db.prepare("INSERT INTO original_search(rowid, terms) VALUES (?1, ?2)")?;
    let mut cursor = ev_rows.query([])?;
    while let Some(row) = cursor.next()? {
        let rid: i64 = row.get(0)?;
        let body: String = row.get(1)?;
        let terms = lexical::index_terms(&body);
        ins_ev.execute(params![rid, terms])?;
    }
    drop(cursor);
    drop(ev_rows);
    drop(ins_ev);

    // Repopulate active non-empty non-secret memories (matching `record::index`
    // semantics; archived memories are deleted from `memory_search` on merge).
    let mut mem_rows = db.prepare(
        "SELECT seq, body FROM memories WHERE state = 'active' AND privacy < 2 AND length(body) > 0",
    )?;
    let mut ins_mem = db.prepare("INSERT INTO memory_search(rowid, terms) VALUES (?1, ?2)")?;
    let mut mcursor = mem_rows.query([])?;
    while let Some(row) = mcursor.next()? {
        let seq: i64 = row.get(0)?;
        let body: String = row.get(1)?;
        let terms = lexical::index_terms(&body);
        ins_mem.execute(params![seq, terms])?;
    }
    Ok(())
}

fn contentless_fts_present(db: &Connection) -> Result<bool> {
    let count: i64 = db.query_row(
        "SELECT count(*) FROM sqlite_master
         WHERE type = 'table' AND name IN ('original_search', 'memory_search')
           AND instr(lower(sql), 'contentless_delete=1') > 0",
        [],
        |r| r.get(0),
    )?;
    Ok(count == 2)
}

fn all_derived_objects_present(db: &Connection) -> Result<bool> {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        let names = DERIVED_OBJECTS
            .iter()
            .map(|name| format!("'{name}'"))
            .collect::<Vec<_>>()
            .join(",");
        format!("SELECT count(*) FROM sqlite_master WHERE name IN ({names})")
    });
    let installed: i64 = db.query_row(&SQL, [], |r| r.get(0))?;
    Ok(installed == DERIVED_OBJECTS.len() as i64 && contentless_fts_present(db)?)
}

/// Apply all derived extensions and versioned migrations on a freshly created
/// v1 base schema inside the caller's `IMMEDIATE` transaction.
pub(crate) fn init_schema(tx: &Connection) -> Result<()> {
    install_v1_extensions(tx)?;
    for migration in MIGRATIONS {
        (migration.apply)(tx)?;
        tx.pragma_update(None, "user_version", migration.version)?;
    }
    Ok(())
}

/// Idempotently upgrade an existing ledger to `CURRENT_SCHEMA_VERSION` and
/// restore any missing derived tables/indexes.
pub(crate) fn ensure_current(db: &mut Connection) -> Result<()> {
    let version = schema_version(db)?;
    if !is_supported_version(version) {
        return Err("unsupported_layout".into());
    }
    if version == CURRENT_SCHEMA_VERSION && all_derived_objects_present(db)? {
        return Ok(());
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut current = schema_version(&tx)?;
    if !is_supported_version(current) {
        return Err("unsupported_layout".into());
    }
    if current == CURRENT_SCHEMA_VERSION && all_derived_objects_present(&tx)? {
        tx.commit()?;
        return Ok(());
    }
    install_v1_extensions(&tx)?;
    for migration in MIGRATIONS {
        if current < migration.version {
            (migration.apply)(&tx)?;
            tx.pragma_update(None, "user_version", migration.version)?;
            current = migration.version;
        }
    }
    // If an already-current ledger is missing a derived index, table, or contentless FTS5,
    // restore it idempotently.
    if current == CURRENT_SCHEMA_VERSION && !all_derived_objects_present(&tx)? {
        migrate_v1_to_v2(&tx)?;
        migrate_v2_to_v3(&tx)?;
        if !contentless_fts_present(&tx)? {
            migrate_v3_to_v4(&tx)?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Return the safe replay boundary for `ceiling` (0 if unpruned).
/// Sync cursors with `seq < floor` have missed pruned events and must fail with
/// `invalid_cursor` to trigger a full catalog resync.
pub fn catalog_prune_floor(conn: &Connection, ceiling: i64) -> Result<i64> {
    if conn.table_exists(None, "catalog_prune_floor")?
        && let Some(floor) = conn
            .prepare_cached("SELECT floor FROM catalog_prune_floor WHERE ceiling = ?1")?
            .query_row([ceiling], |r| r.get(0))
            .optional()?
    {
        return Ok(floor);
    }
    // Older repairs recreated an empty table. Each ceiling starts at 1 and
    // pruning retains at least the newest row. With gaps, prefer a rescan to
    // accepting a cursor that might have missed a removal.
    Ok(conn
        .prepare_cached("SELECT coalesce(min(seq), 1) - 1 FROM catalog_changes WHERE ceiling = ?1")?
        .query_row([ceiling], |r| r.get(0))?)
}

/// Prune older rows from `catalog_changes` per privacy ceiling while always
/// retaining at least the latest `seq` row (watermark) for each ceiling so
/// `max(seq)` never regresses, and recording the highest deleted `seq` in
/// `catalog_prune_floor` so lagging sync cursors receive `invalid_cursor`.
pub fn prune_catalog_changes(conn: &Connection, keep_last: i64) -> Result<usize> {
    let keep = keep_last.max(1);
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS catalog_prune_floor(
            ceiling INTEGER PRIMARY KEY,
            floor INTEGER NOT NULL
        );",
    )?;
    let ceilings: Vec<i64> = {
        let mut stmt = conn.prepare_cached("SELECT DISTINCT ceiling FROM catalog_changes")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut deleted = 0usize;
    let mut cutoff_stmt = conn.prepare_cached(
        "SELECT seq FROM catalog_changes WHERE ceiling = ?1 ORDER BY seq DESC LIMIT 1 OFFSET ?2",
    )?;
    let mut max_deleted_stmt = conn
        .prepare_cached("SELECT max(seq) FROM catalog_changes WHERE ceiling = ?1 AND seq < ?2")?;
    let mut delete_stmt =
        conn.prepare_cached("DELETE FROM catalog_changes WHERE ceiling = ?1 AND seq < ?2")?;
    let mut floor_stmt = conn.prepare_cached(
        "INSERT INTO catalog_prune_floor(ceiling, floor) VALUES (?1, ?2)
         ON CONFLICT(ceiling) DO UPDATE SET floor = max(floor, excluded.floor)",
    )?;
    for ceiling in ceilings {
        let cutoff: Option<i64> = cutoff_stmt
            .query_row(params![ceiling, keep - 1], |r| r.get(0))
            .optional()?;
        if let Some(min_keep_seq) = cutoff {
            let max_deleted: Option<i64> = max_deleted_stmt
                .query_row(params![ceiling, min_keep_seq], |r| r.get(0))
                .optional()?
                .flatten();
            let removed = delete_stmt.execute(params![ceiling, min_keep_seq])?;
            if removed > 0 {
                let new_floor = max_deleted.unwrap_or_else(|| min_keep_seq.saturating_sub(1));
                floor_stmt.execute(params![ceiling, new_floor])?;
                deleted += removed;
            }
        }
    }
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Ledger;
    use tempfile::TempDir;

    #[test]
    fn dropping_catalog_prune_floor_is_detected_and_restored_on_reopen() -> Result<()> {
        let temp = TempDir::new()?;
        let root = temp.path().join("book");
        let ledger = Ledger::create(&root)?;
        ledger.write(|db| Ok(db.execute_batch("DROP TABLE catalog_prune_floor")?))?;
        assert!(!ledger.read(all_derived_objects_present)?);
        let reopened = Ledger::open(&root)?;
        assert!(reopened.read(all_derived_objects_present)?);
        Ok(())
    }
}
