"""Materialize exact lexical pending membership for a large checkpoint backlog."""
from __future__ import annotations

from collections.abc import Callable
import sqlite3

from . import lexical_checkpoint as checkpoint
from .models import LexicalStatus, MemoryFailure
from .runtime import MemoryRuntime, _LEXICAL_ACCELERATION_INDEX, _LEXICAL_CURRENT, _RECALLABLE, _SearchCoverage


def search_state(db: sqlite3.Connection, check: Callable[[], object]) -> _SearchCoverage | None:
    # Keep the v1 checkpoint implementation byte-identical. Its on-disk policy
    # identity includes that file, including the original small-overlay reader.
    dirty = checkpoint._DIRTY
    try:
        if not db.execute("SELECT 1 FROM main.sqlite_schema WHERE type='table' AND name=? AND sql=?",
                          (dirty, checkpoint._DEFINITIONS[dirty][2])).fetchone():
            return None
        count = db.execute(f"SELECT count(*) FROM {dirty}").fetchone()[0]
        if count <= checkpoint._QUERY_DIRTY_LIMIT:
            state = checkpoint.search_state(db, check)
            if state is None:
                return None
            return _SearchCoverage(state.status, state.valid_query, state.pending_query,
                """EXISTS (SELECT 1 FROM lexical WHERE lexical MATCH
                    ('message_id:"'||replace(messages.id,'"','""')||'" AND ('||?||')') AND message_id=messages.id)""")
        db.execute("PRAGMA temp_store=MEMORY")
        head = checkpoint._head(db, check)
        if head is None or count >= head[0]:
            return None
        return _large_state(db, check)
    except MemoryFailure as error:
        if error.code != "lexical_checkpoint_conflict":
            raise
    except sqlite3.Error as error:
        check()
        if not db.in_transaction or (not isinstance(error, sqlite3.IntegrityError)
                and (getattr(error, "sqlite_errorcode", 0) & 255) not in (
                    sqlite3.SQLITE_ERROR, sqlite3.SQLITE_CORRUPT, sqlite3.SQLITE_AUTH)):
            raise
    return None


def _large_state(db: sqlite3.Connection, check: Callable[[], object]) -> _SearchCoverage:
    pending = "temp.evernook_lexical_read_overlay"
    sources = "messages"
    if MemoryRuntime._lexical_acceleration_valid(db):
        sources += " INDEXED BY " + _LEXICAL_ACCELERATION_INDEX
    db.execute("SAVEPOINT evernook_lexical_overlay")
    try:
        db.execute(f"CREATE TEMP TABLE {pending}(message_id TEXT PRIMARY KEY) WITHOUT ROWID")
        # REPLACE on a shadow content row can silently remove an old ID or
        # dissociate its content ID from its ID posting. Keep every FTS rowid
        # for each current content ID, including duplicates.
        db.execute("CREATE TEMP TABLE evernook_lexical_postings AS SELECT message_id,rowid AS posting FROM lexical")
        db.execute("CREATE INDEX temp.evernook_lexical_postings_by_id ON evernook_lexical_postings(message_id,posting)")
        # Read versions sequentially before probing by ID. The persistent
        # lexical_docs primary-key index does not cover its version columns.
        db.execute("""CREATE TEMP TABLE evernook_lexical_versions(
            message_id TEXT PRIMARY KEY,content_version INTEGER,normalization_version INTEGER) WITHOUT ROWID""")
        db.execute("""INSERT INTO temp.evernook_lexical_versions SELECT message_id,content_version,normalization_version
            FROM lexical_docs NOT INDEXED WHERE message_id IS NOT NULL""")
        db.execute(f"""INSERT INTO {pending}
            SELECT messages.id FROM {sources} WHERE {_RECALLABLE} AND (
                NOT EXISTS (SELECT 1 FROM temp.evernook_lexical_postings x WHERE x.message_id=messages.id)
                OR NOT EXISTS (SELECT 1 FROM temp.evernook_lexical_versions d WHERE d.message_id=messages.id
                               AND {_LEXICAL_CURRENT}))""")
        check()
        counts = db.execute(f"""SELECT count(*),count(p.message_id),max(messages.received),
                max(CASE WHEN p.message_id IS NULL THEN messages.received END)
            FROM {sources} LEFT JOIN {pending} p ON p.message_id=messages.id
            WHERE {_RECALLABLE}""").fetchone()
        check()
        db.execute("RELEASE evernook_lexical_overlay")
    except BaseException:
        if db.in_transaction:
            db.execute("ROLLBACK TO evernook_lexical_overlay")
            db.execute("RELEASE evernook_lexical_overlay")
        raise
    total, missing, watermark, indexed_watermark = counts
    status = LexicalStatus("behind" if missing else "ready", total, total - missing, missing,
                           watermark, indexed_watermark)
    # Test term postings at their physical FTS rowids. This ordered lookahead
    # is equivalent to the global MATCH even if an ID posting is missing.
    ordered_match = None
    if db.execute("""SELECT 1 FROM main.sqlite_schema WHERE type='index' AND tbl_name='messages'
            AND name='message_time' AND sql='CREATE INDEX message_time ON messages(occurred,id)'""").fetchone():
        ordered_match = """EXISTS (SELECT 1 FROM temp.evernook_lexical_postings x CROSS JOIN lexical
            WHERE x.message_id=messages.id AND lexical.rowid=x.posting AND lexical MATCH ?)"""
    return _SearchCoverage(status,
        f"SELECT messages.id AS message_id FROM {sources} WHERE {_RECALLABLE} "
        f"AND messages.id NOT IN (SELECT message_id FROM {pending})",
        f"SELECT message_id FROM {pending}", ordered_match, ordered_fallback=ordered_match is not None)
