"""Consolidation attempts. Starts, selected inputs and committed outcomes are recorded separately."""

from collections.abc import Sequence
import re
import sqlite3
from typing import Any

from .catalog import DIALOGUE, readable_memory
from .models import MemoryFailure, timestamp


RUN_TABLES = {
    "run_attempts": """CREATE TABLE IF NOT EXISTS run_attempts(
        seq INTEGER PRIMARY KEY, job TEXT NOT NULL REFERENCES jobs(id), lease TEXT NOT NULL,
        started TEXT NOT NULL)""",
    "run_results": """CREATE TABLE IF NOT EXISTS run_results(
        run INTEGER PRIMARY KEY REFERENCES run_attempts(seq), state TEXT NOT NULL, at TEXT NOT NULL,
        accepted INTEGER NOT NULL, conversion_rejected INTEGER NOT NULL, validation_rejected INTEGER NOT NULL,
        error TEXT, retry_at TEXT)""",
    "run_inputs": """CREATE TABLE IF NOT EXISTS run_inputs(
        run INTEGER NOT NULL REFERENCES run_attempts(seq),
        evidence TEXT NOT NULL REFERENCES evidence(id) ON DELETE CASCADE, PRIMARY KEY(run,evidence))""",
    "run_memories": """CREATE TABLE IF NOT EXISTS run_memories(
        run INTEGER NOT NULL REFERENCES run_attempts(seq), role TEXT NOT NULL,
        memory TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE, PRIMARY KEY(run,role,memory))""",
    "run_rejections": """CREATE TABLE IF NOT EXISTS run_rejections(
        run INTEGER NOT NULL REFERENCES run_attempts(seq), reason TEXT NOT NULL, count INTEGER NOT NULL,
        PRIMARY KEY(run,reason))""",
}
RUN_INDEXES = {
    "run_memory_exposure": """CREATE INDEX IF NOT EXISTS run_memory_exposure ON run_memories(memory,run DESC)
                              WHERE role='context'""",
    "run_attempts_job": "CREATE INDEX IF NOT EXISTS run_attempts_job ON run_attempts(job,seq DESC)",
}

STATES = {"running", "interrupted", "stale", "retry", "partial", "completed", "no_evidence", "model_unconfigured"}
ERRORS = {"invalid_model_response", "invalid_model_task", "model_input_too_large", "model_output_truncated",
          "model_response_too_large", "provider_failed", "provider_key_unavailable", "provider_timeout",
          "provider_unconfigured", "unsafe_model_input"}

# Diagnostics may be visible across privacy partitions. Only persist fixed ledger codes.
_DRAFT_ERRORS = {"unsupported_dream_date", "unsupported_merge_subject", "unsupported_merge_parent",
                 "invalid_merge_parent", "incompatible_merge", "invalid_merge", "invalid_evidence",
                 "invalid_topic", "invalid_fact_dependency", "invalid_timestamp", "duplicate_slot", "unsupported_identifier",
                 "fact_revision_conflict", "fact_already_exists", "proposal_revision_conflict", "duplicate_fact_revision",
                 "invalid_change_date", "invalid_correction_date", "fact_user_source_required",
                 "sensitive_draft", "too_many_model_sources", "active_item_missing"}


def draft_error(code: str) -> str:
    return code if code in _DRAFT_ERRORS else "invalid_draft"


def safe_error(code: str | None) -> str | None:
    return code if code is None or code in ERRORS else "model_failed"


def start(db: sqlite3.Connection, job: str, lease: str, now: str) -> int:
    row = db.execute("INSERT INTO run_attempts(job,lease,started) VALUES (?,?,?) RETURNING seq",
                     (job, lease, now)).fetchone()
    return int(row[0])


def finish(db: sqlite3.Connection, run: int, state: str, at: str, outputs: Sequence[str],
           conversion_rejected: int, validation_rejected: int, error: str | None, retry_at: str | None) -> None:
    db.execute("INSERT INTO run_results VALUES (?,?,?,?,?,?,?,?)",
               (run, state, at, len(outputs), conversion_rejected, validation_rejected, safe_error(error), retry_at))
    db.executemany("INSERT INTO run_memories VALUES (?,'output',?)", [(run, key) for key in outputs])


def _number(value: str | None) -> int | None:
    if value is None:
        return None
    if not isinstance(value, str) or not re.fullmatch(r"[1-9][0-9]{0,18}", value) or int(value) >= 2**63:
        raise MemoryFailure("invalid_cursor")
    return int(value)


def query_runs(db: sqlite3.Connection, ceiling: int, *, limit: int = 20, cursor: str | None = None,
               kind: str | None = None, state: str | None = None, run_id: str | None = None) -> dict[str, Any]:
    """Privileged all-ledger counts. All IDs for source and memory links are independently reauthorized."""
    if type(ceiling) is not int or ceiling not in (0, 1):
        raise MemoryFailure("invalid_privacy")
    if type(limit) is not int or not 1 <= limit <= 25:
        raise MemoryFailure("invalid_limit")
    if kind is not None and (not isinstance(kind, str) or kind not in {"micro", "dream"}):
        raise MemoryFailure("invalid_kind")
    if state is not None and (not isinstance(state, str) or state not in STATES):
        raise MemoryFailure("invalid_state")
    before, selected = _number(cursor), _number(run_id)
    if not db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='run_attempts'").fetchone():
        return {"items": [], "total": 0, "next_cursor": None, "recorded_since": None}
    since = db.execute("SELECT started FROM run_attempts ORDER BY seq LIMIT 1").fetchone()
    view = """WITH history AS (
        SELECT a.seq,j.kind,a.started AS started_at,r.at,r.accepted,r.conversion_rejected,r.validation_rejected,
            r.error,r.retry_at,coalesce(r.state,CASE WHEN j.lease=a.lease AND j.lease_until>?
            THEN 'running' ELSE 'interrupted' END) AS state
        FROM run_attempts a JOIN jobs j ON j.id=a.job LEFT JOIN run_results r ON r.run=a.seq)
        """
    filters = " WHERE 1=1"
    args: list[str | int] = [timestamp()]
    for field, value in (("kind", kind), ("state", state), ("seq", selected)):
        if value is not None:
            filters += f" AND {field}=?"
            args.append(value)
    total = db.execute(view + "SELECT count(*) FROM history" + filters, args).fetchone()[0]
    if before is not None:
        filters += " AND seq<?"
        args.append(before)
    rows = db.execute(view + "SELECT * FROM history" + filters + " ORDER BY seq DESC LIMIT ?",
                      [*args, limit + 1]).fetchall()
    items = []
    has_reasons = db.execute("SELECT 1 FROM sqlite_master WHERE name='run_rejections'").fetchone()
    for row in rows[:limit]:
        seq = row["seq"]
        inputs = [link[0] for link in db.execute(f"""SELECT e.id FROM run_inputs i JOIN evidence e ON e.id=i.evidence
            WHERE i.run=? AND {DIALOGUE} ORDER BY i.rowid""", (seq, ceiling))]
        context: list[str] = []
        outputs: list[str] = []
        for role, key in db.execute("SELECT role,memory FROM run_memories WHERE run=? ORDER BY rowid", (seq,)):
            if readable_memory(db, ceiling, key) is not None:
                (outputs if role == "output" else context).append(key)
        conversion, validation = row["conversion_rejected"], row["validation_rejected"]
        items.append({"id": str(seq), "kind": row["kind"], "state": row["state"], "finalized": row["at"] is not None,
                      "started_at": row["started_at"],
                      "at": row["at"], "retry_at": row["retry_at"], "error": safe_error(row["error"]),
                      "accepted": row["accepted"], "rejected": None if conversion is None else conversion + validation,
                      "rejection_counts": {"conversion": conversion, "validation": validation},
                      "input_ids": inputs, "context_ids": context, "output_ids": outputs})
        if has_reasons and items[-1]["rejected"]:
            reasons = dict(db.execute("SELECT reason,count FROM run_rejections WHERE run=?", (seq,)))
            if reasons:
                items[-1]["rejection_reasons"] = reasons
    return {"items": items, "total": total, "next_cursor": str(rows[limit-1]["seq"]) if len(rows) > limit else None,
            "recorded_since": since[0] if since else None}
