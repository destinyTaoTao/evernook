"""Durable, source-fenced micro and daily model jobs."""

from collections import Counter
from collections.abc import Callable, Sequence
from dataclasses import dataclass, replace
from datetime import UTC, datetime, timedelta
import unicodedata
import hashlib
import sqlite3
from typing import Any, Literal
from uuid import uuid4

from .ledger import Ledger
from .lexical import conflicting_code_subject, draft_codes, normalize, quoted_codes
from .memory import ACTION_KINDS, Draft, MAX_BASIS, Memory
from .models import EvidenceRef, MemoryFailure, Privacy, bounded_text, encode, identifier, timestamp
from .providers import ModelRouter, Provider, SOURCE_WINDOW, source_preview
from . import consolidation, dream_schedule, runs
from .topics import TOPICS

IDLE = timedelta(minutes=3)
FACT_REVISIONS = ("change", "correct", "dispute", "retract")
DIAGNOSTICS = {"job_outcomes": """CREATE TABLE IF NOT EXISTS job_outcomes(
    id TEXT PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
    state TEXT NOT NULL, at TEXT NOT NULL, cutoff TEXT NOT NULL,
    accepted INTEGER NOT NULL, rejected INTEGER NOT NULL, error TEXT)""",
    "micro_processed": """CREATE TABLE IF NOT EXISTS micro_processed(
        evidence TEXT PRIMARY KEY REFERENCES evidence(id) ON DELETE CASCADE)""",
    "micro_progress": """CREATE TABLE IF NOT EXISTS micro_progress(
        evidence TEXT PRIMARY KEY REFERENCES evidence(id) ON DELETE CASCADE,
        next_offset INTEGER NOT NULL CHECK(next_offset>=0))""",
    "dream_partitions": """CREATE TABLE IF NOT EXISTS dream_partitions(
        job TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
        privacy INTEGER NOT NULL CHECK(privacy IN (0,1)), state TEXT NOT NULL,
        PRIMARY KEY(job,privacy))"""}


def _quote_bounds(original: str, quote: str, preview: str) -> tuple[int, int]:
    if not quote.strip() or "[redacted]" in quote:
        raise MemoryFailure("invalid_evidence")
    start = original.find(quote)
    if start >= 0 and quote in preview and original.find(quote, start + 1) < 0:
        return start, start + len(quote)

    def normalized(value: str) -> tuple[str, list[int]]:
        offsets = []
        parts = []
        for index, char in enumerate(value):
            for piece in unicodedata.normalize("NFKC", char).casefold():
                if not piece.isspace() and not unicodedata.category(piece).startswith("P"):
                    parts.append(piece)
                    offsets.append(index)
        return "".join(parts), offsets

    wanted, _ = normalized(quote)
    visible, _ = normalized(preview)
    # Refuse fuzzy references to a name or a short repeated fragment.
    if len(wanted) < 4 or visible.count(wanted) != 1:
        raise MemoryFailure("invalid_evidence")
    text, offsets = normalized(original)
    start = text.find(wanted)
    if start < 0 or text.find(wanted, start + 1) >= 0:
        raise MemoryFailure("invalid_evidence")
    return offsets[start], offsets[start + len(wanted) - 1] + 1


def _key(prefix: str, *parts: str) -> str:
    return prefix + ":" + hashlib.sha256(encode(parts).encode()).hexdigest()[:40]


def _context_basis(db: sqlite3.Connection, row: sqlite3.Row) -> set[str]:
    linked = {item[0] for item in db.execute(
        "SELECT evidence FROM refs WHERE memory=? UNION SELECT evidence FROM memory_basis WHERE memory=?",
        (row["id"], row["id"]))}
    if row["approval"]:
        linked.add(row["approval"])
    return linked


def _duplicate_revision(db: sqlite3.Connection, target: sqlite3.Row, draft: Draft) -> bool:
    if (draft.action not in ("change", "correct") or target["action"] == "dispute"
            or draft.text != target["body"] or draft.valid_at is not None
            or draft.expires_at is not None or target["expires"] is not None):
        return False
    if draft.topic is not None and not db.execute(
            "SELECT 1 FROM memory_topics WHERE memory=? AND topic=?", (target["id"], draft.topic)).fetchone():
        return False
    citations = db.execute("SELECT evidence,start,end FROM refs WHERE memory=?", (target["id"],))
    return {tuple(row) for row in citations} == {(ref.id, ref.start, ref.end) for ref in draft.refs}


def _fact_inputs(heads: list[sqlite3.Row]) -> list[dict[str, str]]:
    return [{"id": row["id"], "slot": row["slot"], "status": "disputed", "text": ""}
            if row["action"] == "dispute" else
            {"id": row["id"], "slot": row["slot"], "text": row["body"]} for row in heads]


def _supplement_fact_heads(db: sqlite3.Connection, selected: list[sqlite3.Row], context: dict[str, set[str]],
                           matched: set[str], related: list[sqlite3.Row],
                           fits: Callable[[list[dict[str, str]]], bool]) -> None:
    replaceable = [row for row in selected if row["action"] != "dispute" and row["id"] not in matched]
    added = 0
    for row in related:
        if len(selected) == consolidation.FACT_HEAD_LIMIT and not replaceable:
            break
        evicted = replaceable[-1]["id"] if len(selected) == consolidation.FACT_HEAD_LIMIT else None
        linked = _context_basis(db, row)
        combined = linked.union(*(sources for key, sources in context.items() if key != evicted))
        proposed = [head for head in selected if head["id"] != evicted] + [row]
        if len(combined) > MAX_BASIS - 24 or not fits(_fact_inputs(proposed)):
            continue
        if evicted:
            replaceable.pop()
            del context[evicted]
        selected[:] = proposed
        context[row["id"]] = linked
        added += 1
        if added == consolidation.RELATED_HEAD_LIMIT:
            break


def schedule_micro(db: sqlite3.Connection, entry: str, session: str, branch: str, now: str,
                   *, idle: bool) -> str:
    job = _key("micro", entry, session, branch)
    due = timestamp((datetime.fromisoformat(now) + IDLE).isoformat()) if idle else now
    earlier = db.execute("SELECT finished,cutoff,due,retry FROM jobs WHERE id=?", (job,)).fetchone()
    occurrence = db.execute("SELECT max(recorded) FROM evidence WHERE entry=? AND session=? AND branch=? AND privacy<2",
                            (entry, session, branch)).fetchone()[0]
    if occurrence is None:
        raise MemoryFailure("session_empty")
    if not idle and earlier is not None and earlier["cutoff"] == occurrence and (
        earlier["finished"] or earlier["due"] <= now
    ):
        return job
    db.execute("""INSERT INTO jobs (id,kind,entry,session,branch,due,cutoff) VALUES (?,'micro',?,?,?,?,?)
               ON CONFLICT(id) DO UPDATE SET due=excluded.due,cutoff=excluded.cutoff,finished=NULL,
               failures=0,retry=NULL,lease=NULL,lease_until=NULL""", (job, entry, session, branch, due, occurrence))
    return job


@dataclass
class _PreparedPage:
    sources: list[dict[str, str]]
    facts: list[dict[str, str]]
    active: list[dict[str, str]]
    history: list[dict[str, Any]]
    context_ids: tuple[str, ...]
    basis: frozenset[str]
    fact_ids: set[str]
    revision_targets: set[str]
    paired_users: dict[str, str]


def _echo_source(page: _PreparedPage, source: dict[str, dict[str, str]], citation: EvidenceRef,
                 body: str, codes: set[str], remote: bool) -> EvidenceRef | None:
    """A cited reply can repeat its own user's whole, visible declaration."""
    user = source.get(page.paired_users.get(citation.id, ""))
    if not user or user["role"] != "user" or len(codes) != 1:
        return None
    text = user["text"]
    if user["offset"] != "0" or len(text) > SOURCE_WINDOW or source_preview(user, remote) != text:
        return None
    subject = consolidation.code_subject(text)
    if not subject or subject not in normalize(body) or subject not in normalize(citation.quote):
        return None
    answer = source[citation.id]["text"]
    if draft_codes(text) == codes == quoted_codes(answer, citation.start, citation.end):
        return EvidenceRef(user["id"], 0, len(text), text)
    return None


class Meditation:
    def __init__(self, ledger: Ledger, router: ModelRouter):
        self.ledger, self.memory, self.router = ledger, Memory(ledger), router
        self.ledger.ensure_tables(DIAGNOSTICS | runs.RUN_TABLES | dream_schedule.TABLE | consolidation.TABLE,
                                  indexes=runs.RUN_INDEXES)

    def end_session(self, token: str, session: str, *, branch: str = "main") -> str:
        with self.ledger.transaction(write=True) as db:
            entry, _ = self.ledger.authorize(db, token, "capture")
            now = timestamp()
            key = schedule_micro(db, entry, identifier(session), identifier(branch), now, idle=False)
            job = db.execute("SELECT * FROM jobs WHERE id=?", (key,)).fetchone()
            # A pre-pagination completion has no per-source receipts. Allow explicit replay.
            if job["finished"] and self._sources(db, job):
                db.execute("UPDATE jobs SET finished=NULL,due=?,retry=NULL WHERE id=?", (now, key))
            return key

    def backfill_long(self, evidence: str) -> str:
        """Explicitly revisit a long source completed by a prefix-only worker."""
        with self.ledger.transaction(write=True) as db:
            row = db.execute("""SELECT entry,session,branch FROM evidence
                WHERE id=? AND hidden=0 AND privacy<2 AND length(body)>?""",
                (identifier(evidence), SOURCE_WINDOW)).fetchone()
            if row is None:
                raise MemoryFailure("long_source_unavailable")
            if db.execute("SELECT 1 FROM micro_progress WHERE evidence=?", (evidence,)).fetchone():
                return "already_tracked"
            if not db.execute("DELETE FROM micro_processed WHERE evidence=?", (evidence,)).rowcount:
                return "not_completed_by_legacy_worker"
            db.execute("INSERT INTO micro_progress VALUES (?,0)", (evidence,))
            job = schedule_micro(db, row["entry"], row["session"], row["branch"], timestamp(), idle=False)
            db.execute("UPDATE jobs SET finished=NULL,due=?,retry=NULL,lease=NULL,lease_until=NULL WHERE id=?",
                       (timestamp(), job))
            return "queued"

    def queue_daily(self, *, scheduled: bool = False, now: datetime | None = None) -> str | None:
        local = now or datetime.now().astimezone()
        if scheduled:
            with self.ledger.transaction() as db:
                if not dream_schedule.pending(db, local):
                    return None
        with self.ledger.transaction(write=True) as db:
            day, earliest = local.date().isoformat(), local - timedelta(days=7)
            if scheduled:
                slot = dream_schedule.advance(db, local)
                if slot is None:
                    return None
                day, earliest = slot
            job = "dream:" + day
            due = timestamp(local.isoformat())
            partitions = self._dream_states(db, job)
            if partitions:
                if not any(state in {"retry", "waiting_model"} for state in partitions.values()):
                    return None
                if not scheduled:
                    self._wake_configured(db, job, partitions)
                return job
            cutoff = db.execute("""SELECT max(recorded) FROM evidence WHERE hidden=0 AND privacy<2
                AND recorded BETWEEN ? AND ? AND NOT EXISTS (
                SELECT 1 FROM approval_intents a WHERE a.evidence=evidence.id)""",
                (timestamp(earliest.isoformat()), due)).fetchone()[0]
            previous = db.execute("SELECT max(cutoff) FROM jobs WHERE kind='dream' AND id<>?", (job,)).fetchone()[0]
            if cutoff is None or (previous and cutoff <= previous):
                return None
            db.execute("""INSERT INTO jobs (id,kind,due,cutoff) VALUES (?,'dream',?,?)
                ON CONFLICT(id) DO UPDATE SET cutoff=excluded.cutoff,due=excluded.due,retry=NULL
                 WHERE jobs.finished IS NULL AND jobs.lease IS NULL AND jobs.cutoff<excluded.cutoff
                 AND NOT EXISTS (SELECT 1 FROM dream_partitions p WHERE p.job=jobs.id)""", (job, due, cutoff))
        return job

    def _wake_configured(self, db: sqlite3.Connection, job: str, partitions: dict[Privacy, str]) -> None:
        if "retry" not in partitions.values() and any(
            state == "waiting_model" and self.router.selected("dream", tier) for tier, state in partitions.items()
        ):
            db.execute("UPDATE jobs SET retry=NULL WHERE id=? AND lease IS NULL AND finished IS NULL", (job,))

    def run_dream(self) -> dict[str, Any]:
        """Run one eligible dream, including older unfinished days. Never claim a micro job."""
        local = datetime.now().astimezone()
        self.queue_daily(now=local)
        now = timestamp()
        with self.ledger.transaction(write=True) as db:
            # A prior day's Private partition may now have a local provider.
            waiting = db.execute("""SELECT DISTINCT p.job FROM dream_partitions p JOIN jobs j ON j.id=p.job
                WHERE j.finished IS NULL AND j.lease IS NULL AND j.retry>? AND p.state='waiting_model'""", (now,))
            for (key,) in waiting.fetchall():
                self._wake_configured(db, key, self._dream_states(db, key))
            job = db.execute("""SELECT id FROM jobs WHERE kind='dream' AND finished IS NULL
                ORDER BY (due<=? AND (retry IS NULL OR retry<=?) AND (lease_until IS NULL OR lease_until<=?)) DESC,
                due,id LIMIT 1""", (now, now, now)).fetchone()
            key = job["id"] if job else "dream:" + local.date().isoformat()
        outcome = self.run_due(job_id=key)
        with self.ledger.transaction() as db:
            row = db.execute("SELECT finished,lease_until,retry FROM jobs WHERE id=?", (key,)).fetchone()
            parts = {tier.name.lower(): state for tier, state in self._dream_states(db, key).items()}
        if outcome == "model_unconfigured":
            outcome = "waiting_model"
        elif outcome == "idle":
            if row is None:
                outcome = "no_new_evidence"
            elif row["finished"]:
                outcome = "already_completed"
            elif row["lease_until"] and row["lease_until"] > now:
                outcome = "running"
            elif "waiting_model" in parts.values() and "retry" not in parts.values():
                outcome = "waiting_model"
            else:
                outcome = "deferred"
        return {"status": outcome, "day": key.removeprefix("dream:"), "partitions": parts,
                "retry_at": row["retry"] if row and not row["finished"] else None}

    @staticmethod
    def _dream_states(db: sqlite3.Connection, job: str) -> dict[Privacy, str]:
        return {Privacy(row[0]): row[1] for row in db.execute(
            "SELECT privacy,state FROM dream_partitions WHERE job=?", (job,))}

    @staticmethod
    def _outcome(db: sqlite3.Connection, run: int, job: sqlite3.Row, state: str, outputs: Sequence[str] = (),
                 conversion_rejected: Counter[str] | None = None, validation_rejected: Counter[str] | None = None,
                 error: str | None = None,
                 retry_at: str | None = None) -> None:
        at = timestamp()
        conversion = conversion_rejected or Counter()
        validation = validation_rejected or Counter()
        reasons = conversion + validation
        runs.finish(db, run, state, at, outputs, conversion.total(), validation.total(), error, retry_at)
        db.executemany("INSERT INTO run_rejections VALUES (?,?,?)",
                       [(run, reason, count) for reason, count in reasons.items()])
        if state != "stale":
            db.execute("""INSERT OR REPLACE INTO job_outcomes VALUES (?,?,?,?,?,?,?)""",
                       (job["id"], state, at, job["cutoff"], len(outputs), reasons.total(),
                        runs.safe_error(error)))

    def status(self, token: str | None = None) -> dict[str, Any]:
        with self.ledger.transaction() as db:
            if token is not None:
                self.ledger.authorize(db, token, "confirm")
            return self.job_status(db)

    @staticmethod
    def job_status(db: sqlite3.Connection) -> dict[str, Any]:
        now = timestamp()
        counts = {row[0]: row[1] for row in db.execute(
            "SELECT CASE WHEN finished IS NOT NULL THEN 'finished' WHEN lease_until>? THEN 'leased' "
            "WHEN retry>? THEN 'retry' ELSE 'queued' END AS stage,count(*) FROM jobs GROUP BY stage", (now, now))}
        recent = []
        if db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='job_outcomes'").fetchone():
            has_partitions = db.execute("SELECT 1 FROM sqlite_master WHERE name='dream_partitions'").fetchone()
            has_reasons = db.execute("SELECT 1 FROM sqlite_master WHERE name='run_rejections'").fetchone()
            recent = [dict(row) for row in db.execute("""SELECT j.id,j.kind,o.state,o.at,o.accepted,o.rejected,o.error
                FROM job_outcomes o JOIN jobs j ON j.id=o.id ORDER BY o.at DESC LIMIT 10""")]
            for item in recent:
                job = item.pop("id")
                if item["rejected"] and has_reasons:
                    reasons = db.execute("""SELECT d.reason,d.count FROM run_rejections d WHERE d.run=(
                        SELECT a.seq FROM run_attempts a JOIN run_results r ON r.run=a.seq
                        WHERE a.job=? AND r.at=? AND r.state=? ORDER BY a.seq DESC LIMIT 1)""",
                        (job, item["at"], item["state"])).fetchall()
                    if reasons:
                        item["rejection_reasons"] = dict(reasons)
                if item["kind"] == "dream" and has_partitions:
                    item["day"] = job.removeprefix("dream:")
                    item["partitions"] = {tier.name.lower(): state
                                          for tier, state in Meditation._dream_states(db, job).items()}
                item["error"] = runs.safe_error(item["error"])
        return {"jobs": counts, "recent": recent}

    def run_due(self, *, automatic: bool = False, job_id: str | None = None) -> str:
        now = timestamp()
        lease = uuid4().hex
        expires = timestamp((datetime.now(UTC) + timedelta(minutes=10)).isoformat())
        with self.ledger.transaction(write=True) as db:
            micro_only = automatic and ("dream" not in self.router.providers or dream_schedule.read(db)[0] is None)
            job = db.execute("""SELECT * FROM jobs WHERE finished IS NULL AND due<=? AND (retry IS NULL OR retry<=?)
                              AND (lease_until IS NULL OR lease_until<=?) AND (? IS NULL OR id=?)
                              AND (NOT ? OR kind='micro') ORDER BY due,id LIMIT 1""",
                             (now, now, now, job_id, job_id, micro_only)).fetchone()
            if job is None:
                return "idle"
            db.execute("UPDATE jobs SET lease=?,lease_until=? WHERE id=?", (lease, expires, job["id"]))
            run = runs.start(db, job["id"], lease, now)
            sources = self._sources(db, job)
            daily = job["kind"] == "dream"
            partitions = self._dream_states(db, job["id"]) if daily else {}
        partition_error: MemoryFailure | None = None
        drafts: list[tuple[Draft, consolidation.Merge | None, frozenset[str], Privacy]] = []
        conversion_rejected: Counter[str] = Counter()
        processed_windows: dict[str, tuple[int, int]] = {}
        lease_unusable = False
        try:
            for privacy in (Privacy.NORMAL, Privacy.PRIVATE):
                if daily and partitions.get(privacy) in {"completed", "no_visible_sources"}:
                    continue
                batch = [row for row in sources if row["privacy"] == privacy]
                provider = self.router.selected(job["kind"], privacy)
                if not batch or provider is None:
                    if daily and batch:
                        partitions[privacy] = "waiting_model"
                    elif daily and privacy in partitions:
                        partitions[privacy] = "no_visible_sources"
                    continue
                page = self._prepare_page(job, run, lease, privacy, provider, {row["id"] for row in batch})
                if isinstance(page, str):
                    # Commit any finished partition and leave only this page for a new lease.
                    if daily:
                        partitions[privacy] = "retry"
                    if page == "stale":
                        lease_unusable = True
                        break
                    continue
                if page is None:
                    if daily:
                        partitions[privacy] = "no_visible_sources"
                    continue
                try:
                    output = self.router.summarize(job["kind"], privacy, page.sources, facts=page.facts,
                                                   active=page.active, background=page.history)
                except MemoryFailure as failure:
                    if not daily:
                        raise
                    partitions[privacy] = "retry"
                    partition_error = failure
                    continue
                if daily:
                    partitions[privacy] = "completed"
                if job["kind"] == "micro":
                    processed_windows.update({row["id"]: (int(row["offset"]), len(row["text"])) for row in page.sources})
                converted = self._convert(job, privacy, page, output, provider.remote, conversion_rejected)
                drafts.extend((draft, merge, page.basis, privacy) for draft, merge in converted)
        except MemoryFailure as failure:
            with self.ledger.transaction(write=True) as db:
                next_retry = timestamp((datetime.now(UTC) + timedelta(seconds=min(3600, 30 * 2 ** min(job["failures"], 7)))).isoformat())
                updated = db.execute("UPDATE jobs SET failures=failures+1,retry=?,lease=NULL,lease_until=NULL "
                                     "WHERE id=? AND lease=? AND finished IS NULL", (next_retry, job["id"], lease))
                if updated.rowcount:
                    self._outcome(db, run, job, "retry", conversion_rejected=conversion_rejected,
                                  error=str(failure), retry_at=next_retry)
                else:
                    self._outcome(db, run, job, "stale", conversion_rejected=conversion_rejected)
            raise
        pending_state: str | None = None
        with self.ledger.transaction(write=True) as db:
            latest = db.execute("SELECT * FROM jobs WHERE id=?", (job["id"],)).fetchone()
            if (latest["finished"] or latest["lease"] != lease or latest["cutoff"] != job["cutoff"]
                    or (lease_unusable and not processed_windows and "completed" not in partitions.values())):
                self._outcome(db, run, job, "stale", conversion_rejected=conversion_rejected)
                return "stale"
            if not daily and sources and not any(self.router.selected(job["kind"], Privacy(row["privacy"])) for row in sources):
                # Keep the task for a future model configuration while allowing unrelated work.
                retry = timestamp((datetime.now(UTC) + timedelta(hours=1)).isoformat())
                db.execute("UPDATE jobs SET retry=?,lease=NULL,lease_until=NULL WHERE id=?", (retry, job["id"]))
                self._outcome(db, run, job, "model_unconfigured", retry_at=retry)
                return "model_unconfigured"
            if daily and not partitions:
                retry = timestamp((datetime.now(UTC) + timedelta(minutes=15)).isoformat())
                db.execute("UPDATE jobs SET retry=?,lease=NULL,lease_until=NULL WHERE id=?", (retry, job["id"]))
                self._outcome(db, run, job, "no_evidence", retry_at=retry)
                return "no_evidence"
            outputs = []
            validation_rejected: Counter[str] = Counter()
            page_sources = [f"{key}@{offset}" if offset else key for key, (offset, _) in processed_windows.items()]
            batch_key = _key("page", *page_sources) if job["kind"] == "micro" else job["cutoff"]
            commit_now = timestamp()
            for index, (draft, merge, basis, privacy) in enumerate(drafts):
                try:
                    # A resumed partition can start at index zero in a later attempt.
                    draft_page = _key("dream-page", batch_key, *sorted(basis)) if daily else batch_key
                    memory_id = _key("memory", job["id"], draft_page, str(index))
                    if merge:
                        consolidation.publish_merge(db, self.memory, draft, memory_id, basis, merge, privacy)
                    else:
                        if draft.kind == "fact" and draft.action in FACT_REVISIONS:
                            target = self.memory._fact(db, draft.slot, commit_now, commit_now, int(privacy))
                            if target is None or target["id"] != draft.target or target["privacy"] != int(privacy):
                                raise MemoryFailure("fact_revision_conflict")
                            if _duplicate_revision(db, target, draft):
                                raise MemoryFailure("duplicate_fact_revision")
                        self.memory._propose(db, draft, materialize=True, draft_id=memory_id, basis=basis)
                    outputs.append(memory_id)
                except MemoryFailure as failure:
                    # Reject only the invalid claim. Source edits and competing proposals can change eligibility.
                    validation_rejected[runs.draft_error(str(failure))] += 1
            if daily:
                db.executemany("INSERT OR REPLACE INTO dream_partitions VALUES (?,?,?)",
                               [(job["id"], int(tier), state) for tier, state in partitions.items()])
                retry_pending = "retry" in partitions.values()
                if "waiting_model" in partitions.values() or retry_pending:
                    delay = 0 if retry_pending else 3600
                    if partition_error:
                        delay = min(3600, 30 * 2 ** min(job["failures"], 7))
                    retry = timestamp((datetime.now(UTC) + timedelta(seconds=delay)).isoformat())
                    db.execute("UPDATE jobs SET failures=failures+?,lease=NULL,lease_until=NULL,retry=? WHERE id=?",
                               (int(partition_error is not None), retry, job["id"]))
                    state = "partial" if "completed" in partitions.values() else (
                        "retry" if retry_pending else "model_unconfigured")
                    self._outcome(db, run, job, state, outputs, conversion_rejected, validation_rejected,
                                  error=str(partition_error) if partition_error else None, retry_at=retry)
                    pending_state = state
            else:
                for key, (offset, length) in processed_windows.items():
                    end = min(offset + SOURCE_WINDOW, length)
                    if length > SOURCE_WINDOW:
                        db.execute("""INSERT OR REPLACE INTO micro_progress(evidence,next_offset)
                            SELECT id,? FROM evidence WHERE id=? AND hidden=0""", (end, key))
                    if end == length:
                        db.execute("INSERT INTO micro_processed SELECT id FROM evidence WHERE id=?", (key,))
                remaining = self._sources(db, job)
                if remaining:
                    ready = any(self.router.selected("micro", Privacy(row["privacy"])) for row in remaining)
                    next_page_retry = None if ready else timestamp((datetime.now(UTC) + timedelta(hours=1)).isoformat())
                    db.execute("UPDATE jobs SET lease=NULL,lease_until=NULL,retry=?,due=?,failures=0 WHERE id=?",
                               (next_page_retry, timestamp(), job["id"]))
                    self._outcome(db, run, job, "partial", outputs, conversion_rejected, validation_rejected,
                                  retry_at=next_page_retry)
                    return "partial"
            if pending_state is None:
                db.execute("UPDATE jobs SET finished=?,lease=NULL,lease_until=NULL WHERE id=?", (timestamp(), job["id"]))
                self._outcome(db, run, job, "completed", outputs, conversion_rejected, validation_rejected)
        if pending_state == "retry" and partition_error is not None:
            raise partition_error
        return pending_state or "completed"

    def _prepare_page(self, job: sqlite3.Row, run: int, lease: str, privacy: Privacy, provider: Provider,
                      source_ids: set[str]) -> _PreparedPage | Literal["stale", "refresh"] | None:
        # On a conflict, take the write lock once and omit the optional scan.
        for optimistic in (True, False):
            try:
                with self.ledger.transaction(write=True, defer_write=optimistic) as db:
                    # BEGIN alone has no read snapshot. A writer may still commit
                    # a new fact up to the first read, so sample time after it.
                    held = db.execute("""SELECT lease_until FROM jobs
                        WHERE id=? AND lease=? AND cutoff=? AND finished IS NULL""",
                                      (job["id"], lease, job["cutoff"])).fetchone()
                    now = timestamp()
                    if not held or not held["lease_until"] or held["lease_until"] <= now:
                        return "stale"
                    page = self._select_page(db, job, privacy, provider, source_ids, now, supplement_facts=optimistic)
                    if page is None:
                        return None
                    until = held["lease_until"]
                    deadline = (consolidation.context_deadline(db, privacy, now, until, history=bool(page.history))
                                if page.context_ids else until)
                    inputs = [(run, row["id"]) for row in page.sources]
                    context = [(run, key) for key in page.context_ids]
                    db.executemany("INSERT INTO run_inputs VALUES (?,?)", inputs)
                    db.executemany("INSERT INTO run_memories VALUES (?,'context',?)", context)
                    ready = timestamp()
                    if not now <= ready < deadline:
                        db.rollback()
                        if ready >= until:
                            return "stale"
                        continue
            except sqlite3.OperationalError as failure:
                if not optimistic or getattr(failure, "sqlite_errorcode", None) not in {
                    sqlite3.SQLITE_BUSY, sqlite3.SQLITE_BUSY_SNAPSHOT
                }:
                    raise
                continue
            # A synchronous commit can itself cross an expiry. Withdraw only
            # this unsent page's links, never those of a completed partition.
            committed = timestamp()
            if now <= committed < deadline:
                return page
            with self.ledger.transaction(write=True) as db:
                db.executemany("DELETE FROM run_inputs WHERE run=? AND evidence=?", inputs)
                db.executemany("DELETE FROM run_memories WHERE run=? AND role='context' AND memory=?", context)
            if committed >= until:
                return "stale"
        return "refresh"

    def _select_page(self, db: sqlite3.Connection, job: sqlite3.Row, privacy: Privacy, provider: Provider,
                     source_ids: set[str], now: str, *, supplement_facts: bool) -> _PreparedPage | None:
        batch = [row for row in self._sources(db, job) if row["privacy"] == privacy and row["id"] in source_ids]
        if not batch:
            return None
        recent = consolidation.fact_heads(db, privacy, now)
        active_rows = [row for row in self.memory._current(db, "active", now, int(privacy))
                       if row["privacy"] == int(privacy)][:12]
        dependencies: set[str] = set()
        context_sources: dict[str, set[str]] = {}
        selected_heads: list[sqlite3.Row] = []
        active: list[dict[str, str]] = []
        history: list[dict[str, Any]] = []
        anchor_offsets: dict[str, int] = {}
        citation_spans: dict[tuple[str, str], tuple[int, int]] = {}
        historical = consolidation.history_candidates(db, privacy, job["cutoff"], now) if job["kind"] == "dream" else []
        for row in [*recent, *active_rows, *historical]:
            if row["kind"] == "fact" and row["action"] == "dispute":
                # The slot and version address a clarification without supplying the disputed value.
                selected_heads.append(row)
                context_sources[row["id"]] = set()
                continue
            linked = _context_basis(db, row)
            if len(dependencies | linked) > MAX_BASIS - 24:
                continue
            dependencies.update(linked)
            context_sources[row["id"]] = linked
            if row["kind"] == "fact":
                selected_heads.append(row)
            elif row["kind"] == "active":
                active.append({"slot": row["slot"].removeprefix(f"{privacy.name.lower()}:"),
                               "text": row["body"]})
            else:
                anchors = db.execute("""SELECT * FROM (
                    SELECT e.id,c.local_at,r.start,r.end,length(e.body) AS size,e.occurred,
                        row_number() OVER (PARTITION BY e.id ORDER BY r.start,r.end) AS position
                    FROM refs r JOIN evidence e ON e.id=r.evidence
                    LEFT JOIN evidence_clock c ON c.evidence=e.id
                    WHERE r.memory=? AND e.privacy=? AND e.recorded<=?)
                    WHERE position=1 ORDER BY occurred DESC,id LIMIT 2""",
                    (row["id"], int(privacy), job["cutoff"])).fetchall()
                for ref in anchors:
                    citation_spans[row["id"], ref["id"]] = (ref["start"], ref["end"])
                    # One model window per original. Give the first selected parent's citation priority.
                    anchor_offsets.setdefault(ref["id"], min(ref["start"], max(0, ref["size"] - SOURCE_WINDOW)))
                history.append({"id": row["id"], "kind": row["kind"], "topic": row["topic"],
                                "day": (anchors[0]["local_at"] or "")[:10] if anchors else "",
                                "source_ids": [ref["id"] for ref in anchors], "text": row["body"]})
        # Give each candidate one citation before spending the remaining historical budget.
        historical_sources = list(dict.fromkeys(row["source_ids"][i] for i in range(2)
            for row in history if len(row["source_ids"]) > i))[:10]
        if historical_sources:
            for item in history:
                item["source_ids"] = [key for key in item["source_ids"] if key in historical_sources
                                      and citation_spans[item["id"], key][0] >= anchor_offsets[key]
                                      and citation_spans[item["id"], key][1] <= anchor_offsets[key] + SOURCE_WINDOW]
            marks = ",".join("?" for _ in historical_sources)
            older = db.execute(f"""SELECT id,role,body,privacy,recorded,
                (SELECT local_at FROM evidence_clock WHERE evidence=evidence.id) AS local_at FROM evidence
                WHERE id IN ({marks}) AND hidden=0 AND privacy=? AND recorded<=?
                AND NOT EXISTS (SELECT 1 FROM approval_intents a WHERE a.evidence=evidence.id)
                ORDER BY recorded DESC""", (*historical_sources, int(privacy), job["cutoff"])).fetchall()
            selected = [row for row in batch if row["id"] not in historical_sources]
            batch = [*selected[:24 - len(older)], *older]
        ordered = batch if job["kind"] == "micro" else list(reversed(batch))
        batch_inputs = [{"id": row["id"], "role": row["role"], "text": row["body"],
                         "local_at": row["local_at"] or ""}
                        for row in ordered][:24]
        if job["kind"] == "micro":
            offsets = {row["id"]: row["next_offset"] for row in batch}
        else:
            offsets = {key: anchor_offsets[key] for key in historical_sources}
        for item in batch_inputs:
            item["offset"] = str(offsets.get(item["id"], 0))
        if supplement_facts and len(recent) == consolidation.FACT_HEAD_LIMIT:
            # Freeze the source windows and background first. Related heads
            # can use spare basis or exchange it with the head they replace.
            matched, related = consolidation.related_fact_heads(
                db, privacy, now, selected_heads, recent[-1], batch_inputs, remote=provider.remote)
            if related:
                def fits(proposed: list[dict[str, str]]) -> bool:
                    return self.router.summary_fits(job["kind"], provider, batch_inputs, proposed, active, history)

                _supplement_fact_heads(db, selected_heads, context_sources, matched, related, fits)
                dependencies = set().union(*context_sources.values())
        if job["kind"] == "micro":
            rivals = consolidation.competing_heads(selected_heads, batch_inputs, remote=provider.remote)
            if rivals:
                selected_heads = [row for row in selected_heads if row["id"] not in rivals]
                for key in rivals:
                    del context_sources[key]
                dependencies = set().union(*context_sources.values())
        facts = _fact_inputs(selected_heads)
        fact_ids = {row["id"] for row in selected_heads if row["action"] != "dispute"}
        # A scheduled successor can be private. Keep write eligibility local.
        revision_targets = {row["id"] for row in selected_heads if row["revisable"]}
        basis = frozenset(dependencies | {row["id"] for row in batch_inputs})
        # Pair within this page only. Never expose the mapping to a provider.
        pairs = {item["id"]: partner for item in batch_inputs if item["role"] == "assistant"
                 and (partner := Ledger.turn_partner(db, item["id"])) is not None}
        return _PreparedPage(batch_inputs, facts, active, history, tuple(context_sources), basis, fact_ids,
                             revision_targets, pairs)

    @staticmethod
    def _sources(db: sqlite3.Connection, job: sqlite3.Row) -> list[sqlite3.Row]:
        clock = "(SELECT local_at FROM evidence_clock WHERE evidence=evidence.id) AS local_at"
        common = """ FROM evidence WHERE hidden=0 AND privacy<2 AND recorded<=?
                    AND NOT EXISTS (SELECT 1 FROM approval_intents WHERE approval_intents.evidence=evidence.id)"""
        if job["kind"] == "micro":
            rows: list[sqlite3.Row] = []
            for privacy in (Privacy.NORMAL, Privacy.PRIVATE):
                rows.extend(db.execute(f"""SELECT id,role,body,privacy,recorded,{clock},
                    coalesce((SELECT next_offset FROM micro_progress WHERE evidence=evidence.id),0) AS next_offset"""
                    + common + """ AND entry=? AND session=? AND branch=? AND privacy=?
                    AND NOT EXISTS (SELECT 1 FROM micro_processed p WHERE p.evidence=evidence.id)
                    ORDER BY recorded,rowid LIMIT 24""",
                    (job["cutoff"], job["entry"], job["session"], job["branch"], int(privacy))))
            return rows
        earliest = timestamp((datetime.fromisoformat(job["cutoff"]) - timedelta(days=7)).isoformat())
        return [row for privacy in (Privacy.NORMAL, Privacy.PRIVATE)
                for row in db.execute(f"SELECT id,role,body,privacy,recorded,{clock}" + common +
                                      " AND privacy=? AND recorded>=? ORDER BY recorded DESC,rowid DESC LIMIT 24",
                                      (job["cutoff"], int(privacy), earliest))]

    @staticmethod
    def _convert(job: sqlite3.Row, privacy: Privacy, page: _PreparedPage,
                 output: list[dict[str, Any]], remote: bool,
                 rejected: Counter[str]) -> list[tuple[Draft, consolidation.Merge | None]]:
        rows, fact_ids, revision_targets = page.sources, page.fact_ids, page.revision_targets
        history_ids = {row["id"] for row in page.history}
        heads = {row["id"]: row["text"] for row in page.facts}
        source = {row["id"]: row for row in rows}
        result = []
        slots = set()
        for item in output:
            try:
                kind = item["kind"]
                allowed = {"episode", "active", "fact", "user"} if job["kind"] == "micro" else {
                    "insight", "care", "experience", "soul", "user", "fact"
                }
                if not isinstance(kind, str) or kind not in allowed:
                    raise MemoryFailure("invalid_draft")
                topic = item.get("topic")
                if topic is not None and (not isinstance(topic, str) or topic not in TOPICS):
                    raise MemoryFailure("invalid_topic")
                merge = None
                if "merge_of" in item:
                    parents = item["merge_of"]
                    if (job["kind"] != "dream" or kind != "insight" or not isinstance(parents, list)
                            or not 2 <= len(parents) <= 8 or not isinstance(item.get("merge_subject"), str)
                            or item.get("valid_at") is not None or item.get("expires_at") is not None
                            or any(not isinstance(key, str) or key not in history_ids for key in parents)
                            or len(set(parents)) != len(parents)):
                        raise MemoryFailure("invalid_merge")
                    merge = consolidation.Merge(tuple(parents), item["merge_subject"])
                slot = identifier(item["slot"])
                if kind == "episode":
                    page_id = rows[0]["id"]
                    if rows[0].get("offset", "0") != "0":
                        page_id += "@" + rows[0]["offset"]
                    slot = _key("session", job["id"], str(privacy), page_id)
                elif kind in {"active", "care", "insight"}:
                    slot = f"{privacy.name.lower()}:{slot}"
                if (kind, slot) in slots or slot == "owner":
                    raise MemoryFailure("duplicate_slot" if (kind, slot) in slots else "invalid_draft")
                citations = item["sources"]
                if not isinstance(citations, list) or not 1 <= len(citations) <= 12:
                    raise MemoryFailure("invalid_evidence")
                refs = []
                for ref in citations:
                    row = source[ref["id"]]
                    quote = bounded_text(ref["quote"], 4096)
                    offset = int(row.get("offset", "0"))
                    original = row["text"][offset:offset + SOURCE_WINDOW] if "offset" in row else row["text"]
                    start, end = _quote_bounds(original, quote, source_preview(row, remote))
                    refs.append(EvidenceRef(row["id"], offset + start, offset + end, original[start:end]))
                action, target = item.get("action", "assert"), item.get("target")
                revision = kind == "fact" and action in FACT_REVISIONS
                body = bounded_text(item["text"], 4096)
                if revision:
                    if (not isinstance(target, str) or target not in revision_targets
                            or target not in fact_ids and action not in ("change", "correct")
                            or conflicting_code_subject(heads[target], [body, *(r.quote for r in refs)])):
                        raise MemoryFailure("fact_revision_conflict")
                versions = item.get("fact_versions", [])
                if not isinstance(versions, list) or len(versions) > 12:
                    raise MemoryFailure("invalid_fact_dependency")
                # Some providers repeat a revision's target as its sole dependency.
                # The ledger tracks that relationship through target on fact revisions.
                if revision and versions == [target]:
                    versions = []
                if any(not isinstance(version, str) or version not in fact_ids for version in versions):
                    raise MemoryFailure("invalid_fact_dependency")
                missing = draft_codes(body)
                if missing:
                    for citation in refs:
                        origin = source[citation.id]
                        if origin["role"] == "user":
                            missing.difference_update(quoted_codes(origin["text"], citation.start, citation.end))
                    if missing:
                        echo = (_echo_source(page, source, refs[0], body, missing, remote)
                                if kind in {"episode", "insight"} and len(refs) == 1 and merge is None else None)
                        if echo is None:
                            raise MemoryFailure("unsupported_identifier")
                        refs.append(echo)
                if job["kind"] == "dream" and kind in {"insight", "experience"}:
                    body = consolidation.anchor_dates(body, tuple(refs), source)
                draft = Draft(kind, slot, body, tuple(refs), action, target,
                              item.get("valid_at"), item.get("expires_at"), tuple(versions),
                              review_required=(kind in ACTION_KINDS and bool(fact_ids or revision_targets)
                                               and "fact_versions" not in item),
                              topic=topic)
                if kind == "user" and isinstance(draft.text, str):
                    draft = replace(draft, text=draft.text.strip())
                result.append((draft, merge))
                slots.add((kind, slot))
            except MemoryFailure as failure:
                rejected[runs.draft_error(str(failure))] += 1
            except (KeyError, TypeError):
                rejected["invalid_draft"] += 1
        return result
