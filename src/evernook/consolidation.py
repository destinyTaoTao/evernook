"""Evidence and calendar checks for daily consolidation."""

from dataclasses import dataclass, replace
from datetime import date, datetime, timedelta
import re
import sqlite3

from .catalog import NO_RECEIPTS
from .lexical import normalize
from .memory import Draft, Memory
from .models import EvidenceRef, MemoryFailure, Privacy, timestamp
from .topics import TOPICS

TABLE = {"dream_merges": """CREATE TABLE IF NOT EXISTS dream_merges(
    derived TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
    parent TEXT NOT NULL UNIQUE REFERENCES memories(id) ON DELETE CASCADE,
    PRIMARY KEY(derived,parent))"""}


@dataclass(frozen=True)
class Merge:
    parents: tuple[str, ...]
    subject: str


_DAYS = {"大前天": -3, "前天": -2, "昨天": -1, "昨日": -1, "今天": 0, "今日": 0,
         "明天": 1, "明日": 1, "后天": 2, "大后天": 3,
         "yesterday": -1, "today": 0, "tomorrow": 1}
_RELATIVE = re.compile(r"大?前天|昨天|昨日|今天|今日|明天|明日|大?后天|(?<![上下])[上本这下](?:周|星期)[一二三四五六日天]|"
                       r"\b(?:yesterday|today|tomorrow)\b", re.I)
_DATE = re.compile(r"(?<!\d)\d{4}[-/.年]\d{1,2}[-/.月]\d{1,2}日?(?!\d)")


def _resolve(token: str, day: date) -> date:
    if token in _DAYS:
        return day + timedelta(days=_DAYS[token])
    week = {"上": -1, "本": 0, "这": 0, "下": 1}[token[0]]
    weekday = "一二三四五六日".index(token[-1].replace("天", "日"))
    return day + timedelta(days=week * 7 + weekday - day.weekday())


def anchor_dates(text: str, refs: tuple[EvidenceRef, ...], sources: dict[str, dict[str, str]]) -> str:
    """Only resolve quoted relative words against their own source's original offset."""
    # Keep date arithmetic local. A guessed date in the provider's summary is unsafe
    # even when it accidentally agrees with the UTC date or the night of the job.
    if any(not any(m.group() in ref.quote for ref in refs) for m in _DATE.finditer(text)):
        raise MemoryFailure("unsupported_dream_date")

    def resolve(match: re.Match[str]) -> str:
        token = match.group().casefold()
        days = set()
        for ref in refs:
            if not any(m.group().casefold() == token for m in _RELATIVE.finditer(ref.quote)):
                continue
            at = sources[ref.id].get("local_at")
            if not at:
                return match.group()
            try:
                moment = datetime.fromisoformat(at)
                if moment.utcoffset() is None:
                    return match.group()
                days.add(_resolve(token, moment.date()))
            except (ValueError, OverflowError):
                return match.group()
        return days.pop().isoformat() if len(days) == 1 else match.group()

    return _RELATIVE.sub(resolve, text)


def publish_merge(db: sqlite3.Connection, memory: Memory, draft: Draft, memory_id: str,
                  basis: frozenset[str], merge: Merge, privacy: Privacy) -> str:
    """Recheck selected parents inside the same write transaction that publishes the replacement."""
    inherited = set(basis)
    spans = {(ref.id, ref.start, ref.end) for ref in draft.refs}
    rows = []
    topics = set()
    covered: set[str] = set()
    now = timestamp()
    needle = normalize(merge.subject).strip()
    if (not 2 <= len(needle) <= 80 or not re.search(r"\w", needle) or needle in TOPICS
            or needle not in normalize(draft.text)):
        raise MemoryFailure("unsupported_merge_subject")
    for key in merge.parents:
        row = db.execute(f"""SELECT m.*,t.topic FROM memories m JOIN memory_topics t ON t.memory=m.id
                            WHERE m.id=? AND m.kind IN ('episode','insight','experience')
                            AND m.state='active' AND m.privacy=? AND (m.expires IS NULL OR m.expires>?)
                            AND {NO_RECEIPTS}""",
                         (key, int(privacy), now)).fetchone()
        if row is None or not memory._visible(db, row, int(privacy)):
            raise MemoryFailure("invalid_merge_parent")
        head = memory._head(db, row["kind"], row["slot"])
        if head is None or head["id"] != key:
            raise MemoryFailure("invalid_merge_parent")
        topics.add(row["topic"])
        quoted = db.execute("SELECT evidence,start,end FROM refs WHERE memory=?", (key,)).fetchall()
        overlaps = set()
        for q in quoted:
            for r in draft.refs:
                start, end = max(q["start"], r.start), min(q["end"], r.end)
                overlap = r.quote[start - r.start:end - r.start] if start < end else ""
                if q["evidence"] == r.id and needle in normalize(overlap):
                    overlaps.add(r.id)
        if not overlaps:
            raise MemoryFailure("unsupported_merge_parent")
        covered.update(overlaps)
        spans.update((q["evidence"], q["start"], q["end"]) for q in quoted)
        inherited.update(q["evidence"] for q in quoted)
        inherited.update(r[0] for r in db.execute("SELECT evidence FROM memory_basis WHERE memory=?", (key,)))
        if row["approval"]:
            inherited.add(row["approval"])
        rows.append(row)
    if len(covered) < 2 or len(spans) > 24 or len(topics) != 1 or (draft.topic and draft.topic not in topics):
        raise MemoryFailure("incompatible_merge")
    # A new slot prevents the summary from superseding an unrelated insight with the same model-suggested slot.
    draft = replace(draft, slot=memory_id, topic=topics.pop())
    memory._propose(db, draft, materialize=True, draft_id=memory_id, basis=frozenset(inherited))
    db.executemany("INSERT OR IGNORE INTO refs VALUES (?,?,?,?)",
                   [(memory_id, key, start, end) for key, start, end in sorted(spans)])
    for row in rows:
        db.execute("INSERT INTO dream_merges VALUES (?,?)", (memory_id, row["id"]))
        db.execute("UPDATE memories SET state='archived' WHERE id=?", (row["id"],))
        db.execute("DELETE FROM memory_search WHERE id=?", (row["id"],))
        # Retiring the head must not expose older active versions of that slot.
        db.execute("""INSERT INTO memory_blocks VALUES (?,?,?) ON CONFLICT(kind,slot) DO UPDATE
                      SET cutoff=max(cutoff,excluded.cutoff)""", (row["kind"], row["slot"], row["seq"]))
    return memory_id
