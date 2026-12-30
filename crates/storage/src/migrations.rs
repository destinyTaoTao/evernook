//! Versioned SQLite schema migrations and derived-object maintenance.
use crate::Result;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

pub const APPLICATION_ID: i64 = 0x45564e4b;
pub const MIN_SCHEMA_VERSION: i64 = 1;
pub const CURRENT_SCHEMA_VERSION: i64 = 3;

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
];

const DERIVED_OBJECTS: [&str; 32] = [
    "catalog_generation",
    "catalog_memory_order",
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

fn all_derived_objects_present(db: &Connection) -> Result<bool> {
    let installed: i64 = db.query_row(
        "SELECT count(*) FROM sqlite_master WHERE name IN
        ('catalog_generation','catalog_memory_order','memory_topics','evidence_clock',
         'run_attempts_job','dream_schedule','job_outcomes','dream_merges','micro_processed',
         'micro_progress','dream_partitions','run_memory_exposure','action_facts',
         'recall_heat','view_exports','evidence_user_occurred',
         'memories_target','memories_base','memories_active_normal','evidence_recorded_id',
         'entities','entity_aliases','entity_mentions','entity_edges','memory_links',
         'entities_canonical','entity_aliases_alias','entity_mentions_memory',
         'entity_edges_src','entity_edges_dst','entity_edges_memory','memory_links_dst')",
        [],
        |r| r.get(0),
    )?;
    Ok(installed == DERIVED_OBJECTS.len() as i64)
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
    // If an already-current ledger is missing a derived index or table, restore it idempotently.
    if current == CURRENT_SCHEMA_VERSION && !all_derived_objects_present(&tx)? {
        migrate_v1_to_v2(&tx)?;
        migrate_v2_to_v3(&tx)?;
    }
    tx.commit()?;
    Ok(())
}

/// Prune older rows from `catalog_changes` per privacy ceiling while always
/// retaining at least the latest `seq` row (watermark) for each ceiling so
/// `max(seq)` and sync cursors never regress.
pub fn prune_catalog_changes(conn: &Connection, keep_last: i64) -> Result<usize> {
    let keep = keep_last.max(1);
    let ceilings: Vec<i64> = {
        let mut stmt = conn.prepare_cached("SELECT DISTINCT ceiling FROM catalog_changes")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut deleted = 0usize;
    let mut cutoff_stmt = conn.prepare_cached(
        "SELECT seq FROM catalog_changes WHERE ceiling = ?1 ORDER BY seq DESC LIMIT 1 OFFSET ?2",
    )?;
    let mut delete_stmt =
        conn.prepare_cached("DELETE FROM catalog_changes WHERE ceiling = ?1 AND seq < ?2")?;
    for ceiling in ceilings {
        let cutoff: Option<i64> = cutoff_stmt
            .query_row(params![ceiling, keep - 1], |r| r.get(0))
            .optional()?;
        if let Some(min_keep_seq) = cutoff {
            deleted += delete_stmt.execute(params![ceiling, min_keep_seq])?;
        }
    }
    Ok(deleted)
}
