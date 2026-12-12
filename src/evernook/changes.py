"""Durable invalidation journal for the authorized catalog (never stores payloads)."""

from datetime import datetime, timedelta
import hashlib
import hmac
import re
import sqlite3
from typing import Any

from .models import MemoryFailure, timestamp


def install(db: sqlite3.Connection) -> None:
    """Called under the migration write lock. Existing records come from the initial scan."""
    db.execute("CREATE INDEX IF NOT EXISTS catalog_memory_order ON memories(known DESC,id DESC)")
    if db.execute("SELECT 1 FROM sqlite_master WHERE name='catalog_generation'").fetchone():
        return
    db.execute("CREATE TABLE catalog_generation (key BLOB NOT NULL)")
    db.execute("INSERT INTO catalog_generation VALUES (randomblob(32))")
    db.execute("""CREATE TABLE catalog_changes (
        ceiling INTEGER NOT NULL, seq INTEGER NOT NULL, resource TEXT NOT NULL,
        operation TEXT NOT NULL, id TEXT, PRIMARY KEY (ceiling, seq)) WITHOUT ROWID""")
    # Each ceiling has an independent contiguous sequence; Normal clients cannot count Private writes.
    for ceiling in (0, 1):
        def record(resource: str, operation: str, key: str) -> str:
            return f"""INSERT INTO catalog_changes VALUES ({ceiling},
                (SELECT coalesce(max(seq),0)+1 FROM catalog_changes WHERE ceiling={ceiling}),
                '{resource}','{operation}',{key});"""

        for table, resource in (("evidence", "evidence"), ("memories", "memory")):
            for event, timing, row, op in (("INSERT", "AFTER", "NEW", "upsert"),
                                           ("UPDATE", "AFTER", "NEW", "upsert"),
                                           ("DELETE", "BEFORE", "OLD", "remove")):
                condition = f"{row}.privacy<={ceiling}"
                if table == "evidence":
                    if event == "UPDATE":
                        condition += " AND NEW.hidden<>OLD.hidden"
                        op = "remove"
                    if event != "INSERT":
                        condition += f" AND NOT EXISTS(SELECT 1 FROM approval_intents WHERE evidence={row}.id)"
                db.execute(f"""CREATE TRIGGER catalog_{table}_{event}_{ceiling} {timing} {event} ON {table}
                    WHEN {condition} BEGIN {record(resource, op, f'{row}.id')} END""")

        # Approval receipts are classified immediately after capture in the same transaction.
        db.execute(f"""CREATE TRIGGER catalog_approval_{ceiling} AFTER INSERT ON approval_intents
            BEGIN DELETE FROM catalog_changes WHERE ceiling={ceiling}
            AND seq=(SELECT max(seq) FROM catalog_changes WHERE ceiling={ceiling})
            AND resource='evidence' AND id=NEW.evidence AND operation='upsert'; END""")
        # A receipt is omitted from evidence pages but withdrawing it invalidates approved
        # memories and may also invalidate other drafts whose model inputs included the receipt.
        for event in ("UPDATE OF hidden", "DELETE"):
            changed = "AND NEW.hidden<>OLD.hidden" if event != "DELETE" else ""
            db.execute(f"""CREATE TRIGGER catalog_receipt_{event.split()[0]}_{ceiling}
                BEFORE {event} ON evidence WHEN OLD.privacy<={ceiling} {changed}
                AND EXISTS (SELECT 1 FROM approval_intents WHERE evidence=OLD.id)
                AND EXISTS (SELECT 1 FROM memories m WHERE m.privacy<={ceiling} AND (m.approval=OLD.id
                    OR m.id IN (SELECT memory FROM refs WHERE evidence=OLD.id)
                    OR m.id IN (SELECT memory FROM memory_basis WHERE evidence=OLD.id)))
                BEGIN {record('projection', 'invalidate', 'NULL')} END""")

        if ceiling == 0:
            # A Private active head can shadow an older Normal version of the same slot.
            # Invalidate the projection without exposing the Private ID or slot.
            for event, row in (("INSERT", "NEW"), ("UPDATE", "NEW"), ("DELETE", "OLD")):
                db.execute(f"""CREATE TRIGGER catalog_shadow_{event} AFTER {event} ON memories
                    WHEN {row}.privacy=1 AND {row}.state='active' AND EXISTS(
                    SELECT 1 FROM memories WHERE kind={row}.kind AND slot={row}.slot
                    AND state='active' AND privacy=0)
                    BEGIN {record('projection', 'invalidate', 'NULL')} END""")

    # Future valid/expiry boundaries can change both current and history (fact-dependent actions)
    # in the absence of a write. Indexed lookups avoid rescanning the whole catalog on idle polls.
    for field in ("valid", "expires"):
        db.execute(f"""CREATE INDEX catalog_future_{field} ON memories(privacy,{field})
            WHERE state='active' AND {field}>decided""")
    db.execute("CREATE INDEX catalog_future_blocks ON fact_blocks(valid DESC) WHERE valid>known")


def _ceiling(ceiling: int) -> None:
    if type(ceiling) is not int or ceiling not in (0, 1):
        raise MemoryFailure("invalid_privacy")


def _latest(db: sqlite3.Connection, ceiling: int) -> int:
    return int(db.execute("SELECT coalesce(max(seq),0) FROM catalog_changes WHERE ceiling=?", (ceiling,)).fetchone()[0])


def _clock(db: sqlite3.Connection, ceiling: int, key: bytes) -> str:
    # A one-way tag keeps the times of higher-privacy shadowing facts out of the cursor.
    now = timestamp()
    latest = ""
    for field in ("valid", "expires"):
        # A pending alternative can suspend or release a preference without a decision.
        pending = db.execute(f"""SELECT max({field}) FROM memories
            WHERE kind='user' AND state='pending' AND base IS NOT NULL
            AND privacy<=? AND {field}>known AND {field}<=?""", (ceiling, now)).fetchone()
        latest = max(latest, pending[0] or "")
        for tier in (0, 1):
            shadow = ("""AND m.kind='fact' AND EXISTS (SELECT 1 FROM memories p WHERE p.kind=m.kind
                AND p.slot=m.slot AND p.state='active' AND p.privacy=0)""" if tier > ceiling else "")
            row = db.execute(f"""SELECT max({field}) FROM memories m WHERE m.privacy=? AND m.state='active'
                AND m.{field}>m.decided AND m.{field}<=? {shadow}""", (tier, now)).fetchone()
            latest = max(latest, row[0] or "")
    # A purged future revision leaves a block that suppresses earlier fact versions at
    # its effective time. Its memory row no longer exists. Only signal blocks that could
    # remove a readable fact from this ceiling's current projection.
    from .catalog import readable_memory
    from .memory import Memory
    blocks = db.execute("""SELECT b.slot,b.valid,b.cutoff FROM fact_blocks b
        WHERE b.valid>b.known AND b.valid>? AND b.valid<=? AND EXISTS (
            SELECT 1 FROM memories m WHERE m.kind='fact' AND m.state='active' AND m.slot=b.slot
            AND m.privacy<=? AND m.seq<=b.cutoff AND m.valid<b.valid)
        ORDER BY b.valid DESC""", (latest, now, ceiling))
    for block in blocks:
        before = (datetime.fromisoformat(block["valid"]) - timedelta(microseconds=1)).isoformat(timespec="microseconds")
        prior = Memory._fact(db, block["slot"], before, now, ceiling)
        if (prior is not None and prior["seq"] <= block["cutoff"]
                and readable_memory(db, ceiling, prior["id"]) is not None):
            latest = block["valid"]
            break
    return hmac.digest(key, b"clock:" + latest.encode(), hashlib.sha256).hex()[:32]


def _token(key: bytes, ceiling: int, seq: int, clock: str) -> str:
    data = f"{ceiling}.{seq}.{clock}"
    return data + "." + hmac.digest(key, data.encode(), hashlib.sha256).hex()[:32]


def checkpoint(db: sqlite3.Connection, ceiling: int) -> str:
    """Take the bootstrap boundary in the same read transaction as the first catalog page."""
    _ceiling(ceiling)
    key = db.execute("SELECT key FROM catalog_generation").fetchone()[0]
    return _token(key, ceiling, _latest(db, ceiling), _clock(db, ceiling, key))


def query_changes(db: sqlite3.Connection, ceiling: int, *, cursor: str | None = None,
                  limit: int = 50) -> dict[str, Any]:
    _ceiling(ceiling)
    if type(limit) is not int or not 1 <= limit <= 100:
        raise MemoryFailure("invalid_limit")
    key = db.execute("SELECT key FROM catalog_generation").fetchone()[0]
    clock = _clock(db, ceiling, key)
    seq, old_clock = 0, clock
    if cursor is not None:
        if not isinstance(cursor, str) or not re.fullmatch(r"[01]\.(0|[1-9][0-9]{0,18})\.[0-9a-f]{32}\.[0-9a-f]{32}", cursor):
            raise MemoryFailure("invalid_cursor")
        _, position, old_clock, _ = cursor.split(".")
        seq = int(position)
        if not hmac.compare_digest(cursor, _token(key, ceiling, seq, old_clock)) or seq > _latest(db, ceiling):
            raise MemoryFailure("invalid_cursor")
    rows = db.execute("""SELECT seq,resource,operation,id FROM catalog_changes
        WHERE ceiling=? AND seq>? ORDER BY seq LIMIT ?""", (ceiling, seq, limit + 1)).fetchall()
    from .catalog import readable_memory
    items = []
    for row in rows[:limit]:
        if row["resource"] == "memory" and readable_memory(db, ceiling, row["id"]) is None:
            # Its ID might never have been visible, e.g. a draft citing a confirmation receipt.
            # A full replacement of derived state also evicts formerly readable rows.
            items.append({"resource": "projection", "operation": "invalidate", "id": None})
        else:
            items.append({"resource": row["resource"], "operation": row["operation"], "id": row["id"]})
    last = rows[len(items) - 1]["seq"] if items else seq
    return {"items": items, "next_cursor": _token(key, ceiling, last, clock), "has_more": len(rows) > limit,
            "refresh_memories": bool(items) or old_clock != clock}
