use crate::*;
use rusqlite::{Connection, OptionalExtension, params};
use std::fs;

pub fn turn_partner_source(source: &str, role: &str) -> Option<String> {
    let (pair, side) = source.rsplit_once('.')?;
    let hash = pair.strip_prefix("turn.")?;
    if side != role
        || hash.len() != 64
        || !hash
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return None;
    }
    let opposite = match side {
        "user" => "assistant",
        "assistant" => "user",
        _ => return None,
    };
    Some(format!("{pair}.{opposite}"))
}

pub fn turn_partner(db: &Connection, key: &str, include_hidden: bool) -> Result<Option<String>> {
    identifier(key)?;
    let Some((source, role)) = db
        .query_row(
            "SELECT source,role FROM evidence e WHERE id=? AND hidden=0 AND privacy<2
        AND NOT EXISTS(SELECT 1 FROM approval_intents WHERE evidence=e.id)",
            [key],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let Some(source) = turn_partner_source(&source, &role) else {
        return Ok(None);
    };
    let side = if role == "user" { "assistant" } else { "user" };
    Ok(db
        .query_row(
            "SELECT b.id FROM evidence a JOIN evidence b
        ON b.entry=a.entry AND b.session=a.session AND b.branch=a.branch AND b.privacy=a.privacy
        WHERE a.id=? AND b.source=? AND b.role=? AND (b.hidden=0 OR ?)
        AND NOT EXISTS(SELECT 1 FROM approval_intents WHERE evidence=b.id)",
            params![key, source, side, include_hidden],
            |r| r.get(0),
        )
        .optional()?)
}

pub fn suppress(db: &Connection, key: &str) -> Result<()> {
    db.execute(
        "INSERT INTO controls VALUES (?,'hide',?,?)",
        params![id(), key, now()],
    )?;
    db.execute(
        "DELETE FROM original_search WHERE rowid IN (SELECT rowid FROM evidence WHERE id=?)",
        [key],
    )?;
    // contentless_delete=1 records tombstones until segment merge; optimize
    // scrubs deleted hex-gram tokens out of original_search_data immediately.
    db.execute(
        "INSERT INTO original_search(original_search) VALUES('optimize')",
        [],
    )?;
    if db.execute("UPDATE evidence SET hidden=1 WHERE id=?", [key])? != 1 {
        return Err("not_found".into());
    }
    Ok(())
}

impl Ledger {
    pub fn hide_turn(&self, key: &str, partner: &str) -> Result<()> {
        identifier(partner)?;
        self.write(|db| {
            if turn_partner(db, key, false)?.as_deref() != Some(partner) {
                return Err("item_unavailable".into());
            }
            suppress(db, key)?;
            suppress(db, partner)
        })
    }

    /// Only the trusted owner can request a purge. Retain a source tombstone so
    /// an offline queue cannot bring the deleted evidence or an older fact back.
    pub fn hide(&self, key: &str, purge: bool) -> Result<()> {
        identifier(key)?;
        if !purge {
            return self.write(|db| suppress(db, key));
        }
        self.write(|db|{
            if db.execute("INSERT INTO purged_sources SELECT entry,session,branch,source FROM evidence WHERE id=?",[key])?!=1 {
                // A previous attempt may have committed before checkpointing
                // (busy WAL reader, process exit, or lost reply).
                if db.prepare("SELECT 1 FROM controls WHERE kind='purge' AND target=?")?.exists([key])? {
                    return Ok(());
                }
                return Err("not_found".into())
            }
            db.execute("INSERT INTO controls VALUES (?,'purge',?,?)",params![id(),key,now()])?;
            db.execute("DELETE FROM original_search WHERE rowid IN (SELECT rowid FROM evidence WHERE id=?)",[key])?;
            db.execute("DELETE FROM stream_chunks WHERE (entry,session,branch,source) IN
                (SELECT entry,session,branch,source FROM evidence WHERE id=?)",[key])?;
            // Materialize once so cascades cannot change the set between steps.
            // Drop any prior temp table so repeated purges work on pooled writer handles.
            db.execute("DROP TABLE IF EXISTS temp.affected", [])?;
            db.execute("CREATE TEMP TABLE affected AS WITH RECURSIVE chain(id) AS (
                SELECT memory FROM refs WHERE evidence=?1
                UNION SELECT memory FROM memory_basis WHERE evidence=?1
                UNION SELECT id FROM memories WHERE approval=?1
                UNION SELECT m.id FROM memories m JOIN chain a ON m.target=a.id
                UNION SELECT d.item FROM action_facts d JOIN chain a ON d.fact=a.id)
                SELECT id FROM chain",[key])?;
            let drafts=db.prepare("SELECT DISTINCT e.id FROM affected a JOIN memories m ON m.id=a.id
                JOIN refs r ON r.memory=m.id JOIN evidence e ON e.id=r.evidence
                WHERE m.kind='fact' AND m.action IN ('change','correct') AND m.target IS NOT NULL
                AND e.entry='@review' AND e.session='facts' AND e.branch='main' AND e.source=m.id
                AND e.role='user' AND e.privacy=0 AND e.hidden=0 AND e.id<>?")?
                .query_map([key],|r|r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
            for draft in drafts{suppress(db,&draft)?;}
            db.execute_batch("INSERT INTO fact_blocks
                SELECT m.slot,m.valid,m.decided,m.seq FROM memories m JOIN affected a ON a.id=m.id
                WHERE m.kind='fact' AND m.state='active';
                INSERT INTO memory_blocks
                SELECT m.kind,m.slot,m.seq FROM memories m JOIN affected a ON a.id=m.id
                WHERE m.state='active' AND m.seq=(SELECT max(seq) FROM memories
                    WHERE kind=m.kind AND slot=m.slot AND state='active')
                ON CONFLICT(kind,slot) DO UPDATE SET cutoff=max(cutoff,excluded.cutoff);
                DELETE FROM memory_search WHERE rowid IN (
                    SELECT m.seq FROM memories m JOIN affected a ON a.id=m.id);
                INSERT INTO original_search(original_search) VALUES('optimize');
                INSERT INTO memory_search(memory_search) VALUES('optimize');
                DELETE FROM memories WHERE id IN (SELECT id FROM affected);
                DELETE FROM entities
                WHERE NOT EXISTS (SELECT 1 FROM entity_mentions WHERE entity=entities.id)
                  AND NOT EXISTS (SELECT 1 FROM entity_edges WHERE src=entities.id OR dst=entities.id)
                  AND NOT EXISTS (SELECT 1 FROM entity_aliases WHERE entity=entities.id);
                DROP TABLE IF EXISTS temp.affected;")?;
            db.execute("DELETE FROM evidence WHERE id=?",[key])?;
            for dirent in fs::read_dir(&self.root)?{
                let dirent = match dirent {
                    Ok(entry) => entry,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(err) => return Err(err.into()),
                };
                let filename=dirent.file_name();
                let Some(name)=filename.to_str() else { continue; };
                let is_ann_index = name.strip_prefix("ann-")
                    .and_then(|s| s.strip_suffix(".usearch"))
                    .is_some_and(|hash| hash.len()==64 && hash.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
                let is_ann_temp = name.starts_with(".ann-") && name.ends_with(".tmp")
                    && match dirent.file_type() {
                        Ok(ft) => ft.is_file(),
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
                        Err(err) => return Err(err.into()),
                    };
                if is_ann_index || is_ann_temp {
                    match fs::remove_file(dirent.path()) {
                        Ok(()) => {}
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                        Err(err) => return Err(err.into()),
                    }
                }
            }
            Ok(())
        })?;
        // Flush and truncate WAL outside the write txn so pooled services that
        // hold SQLite handles open do not retain purged plaintext or FTS tokens
        // in `evernook.sqlite3-wal` or stale uncheckpointed main-DB pages.
        self.checkpoint_truncate()
    }
}
