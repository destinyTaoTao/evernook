"""Evidence and calendar checks for daily consolidation."""

from collections import Counter
from collections.abc import Sequence
from dataclasses import dataclass, replace
from datetime import date, datetime, timedelta
import re
import sqlite3

from .catalog import NO_RECEIPTS, _LATEST_ACTIVE, _SOURCE_VISIBLE, _STATUS, _catalog_ctes
from .citations import spans_supported
from .lexical import FactClues, complete_words, conflicting_code_subject, normalize, prior_codes
from .memory import Draft, Memory
from .models import EvidenceRef, MemoryFailure, Privacy, timestamp
from .providers import PII, SOURCE_WINDOW, model_preview, source_preview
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
    """Resolve calendar words at the original offset of each cited span."""
    quoted_dates = {m.group() for ref in refs for m in _DATE.finditer(ref.quote)}
    by_token: dict[str, set[str | None]] = {}
    for ref in refs:
        for word in _RELATIVE.finditer(ref.quote):
            token = word.group().casefold()
            resolved = None
            try:
                moment = datetime.fromisoformat(sources[ref.id].get("local_at", ""))
                if moment.utcoffset() is not None:
                    resolved = _resolve(token, moment.date()).isoformat()
            except (ValueError, OverflowError):
                pass
            by_token.setdefault(token, set()).add(resolved)

    # With several possible days, a prewritten date loses its link to a particular word.
    supported_days = {day for days in by_token.values() for day in days} | quoted_dates
    for written in _DATE.finditer(text):
        if written.group() not in quoted_dates and supported_days != {written.group()}:
            raise MemoryFailure("unsupported_dream_date")

    def resolve(match: re.Match[str]) -> str:
        days = by_token.get(match.group().casefold())
        if days and len(days) == 1:
            return next(iter(days)) or match.group()
        return match.group()

    return _RELATIVE.sub(resolve, text)


FACT_HEAD_LIMIT = 12
RELATED_HEAD_LIMIT = 3
MAX_PHRASE_HEADS = 3
_FACT_HEAD_VISIBLE = f"""m.privacy=?1 AND {_SOURCE_VISIBLE} AND m.action<>'retract'
    AND (m.expires IS NULL OR m.expires>?2)"""


def context_deadline(db: sqlite3.Connection, privacy: Privacy, start: str, until: str, *, history: bool) -> str:
    """Bound a page by the next possible time change, even without a WAL write."""
    # After a clock rollback, even committed approvals and purge blocks may
    # have future knowledge dates. Non-fact items use validity independently
    # of approval time, and pending preferences can affect a summary's quotes.
    edges: Sequence[str | None] = db.execute("""
        SELECT min(m.valid) FILTER (WHERE m.valid>?1),
            min(m.expires) FILTER (WHERE m.expires>?1),
            min(m.decided) FILTER (WHERE m.kind='fact' AND m.decided>?1),
            (SELECT min(max(valid,known)) FROM fact_blocks WHERE max(valid,known)>?1)
        FROM memories m WHERE (m.state='active' OR
            (?2 AND m.kind='user' AND m.state='pending' AND m.base IS NOT NULL))
        AND (m.privacy<=?3 OR (m.kind='fact' AND EXISTS (
            SELECT 1 FROM memories p WHERE p.kind='fact' AND p.slot=m.slot AND p.state='active' AND p.privacy=0)))""",
        (start, history, int(privacy))).fetchone()
    return min(edge for edge in (*edges, until) if edge)


def fact_heads(db: sqlite3.Connection, privacy: Privacy, now: str) -> list[sqlite3.Row]:
    """Choose the effective version before partitioning. Only revisable disputes are useful anchors."""
    return db.execute(_catalog_ctes(db) + f""", heads AS (
        SELECT m.*, ({_LATEST_ACTIVE}) AS revisable FROM memories m JOIN effective f ON f.id=m.id
        WHERE {_FACT_HEAD_VISIBLE})
        SELECT * FROM heads WHERE action<>'dispute' OR revisable
        ORDER BY decided DESC,seq DESC LIMIT ?3""", (int(privacy), now, FACT_HEAD_LIMIT)).fetchall()


def code_subject(statement: str) -> str | None:
    """Subject of a short standalone affirmative code declaration, if explicit."""
    statement = normalize(statement).strip().rstrip("。.")
    codes = prior_codes(statement)
    if len(codes) != 1:
        return None
    prefix, _, suffix = statement.partition(next(iter(codes)))
    prefix = prefix.rstrip()
    if (suffix or not prefix.isalpha() or re.search(r"提醒|待办|不|可能|还是|或者|是否|假如|假设|如果|好像|也许|据说", prefix)):
        return None
    for verb in ("是", "为", "改成", "换成"):
        if prefix.endswith(verb) and len(prefix) >= len(verb) + 3:
            return prefix.removesuffix(verb)
    return None


def competing_heads(heads: Sequence[sqlite3.Row], inputs: Sequence[dict[str, str]], *, remote: bool) -> set[str]:
    """Only narrow a complete, single-subject declaration before sending a micro page."""
    users = [item for item in inputs if item["role"] == "user"]
    if (not heads or len(users) != 1 or users[0].get("offset", "0") != "0"
            or len(users[0]["text"]) > SOURCE_WINDOW):
        return set()
    try:
        statement = source_preview(users[0], remote)
        if not code_subject(statement):
            return set()
        return {row["id"] for row in heads if row["action"] != "dispute" and len(row["body"]) <= 360
                and conflicting_code_subject(model_preview(row["body"], remote, 360), [statement])}
    except MemoryFailure:
        # Leave validation and retries to the ordinary provider call.
        return set()


def related_fact_heads(db: sqlite3.Connection, privacy: Privacy, now: str, recent: Sequence[sqlite3.Row],
                       boundary: sqlite3.Row, inputs: list[dict[str, str]], *,
                       remote: bool) -> tuple[set[str], list[sqlite3.Row]]:
    """Search past the recency boundary, then recheck the text the provider can see."""
    try:
        windows = []
        for item in inputs:
            if item["role"] == "user":
                offset = int(item.get("offset", "0"))
                windows.append(complete_words(source_preview(item, remote), left=offset > 0,
                                              right=offset + SOURCE_WINDOW < len(item["text"])))
        clues = FactClues(windows)
    except MemoryFailure:
        # The ordinary provider call handles unsafe inputs and partition retries.
        return set(), []
    if not clues.expression:
        return set(), []

    def matches(row: sqlite3.Row) -> set[str]:
        if row["action"] == "dispute":
            return set()
        text = row["body"]
        # Exclude false hits before the more expensive full credential check.
        # Only the provider's actual validated rendering can admit a match.
        preview = PII.sub("[redacted]", text) if remote else text
        overlap = clues.matches(complete_words(preview[:360], right=len(preview) > 360))
        if not overlap or not remote:
            return overlap
        try:
            if model_preview(text, remote, 360) != preview[:360]:
                return set()
        except MemoryFailure:
            return set()
        return overlap

    # The effective set must not be ranked anew for every common FTS hit.
    rows = db.execute(_catalog_ctes(db) + f"""SELECT m.*,1 AS revisable FROM memory_search s
        CROSS JOIN memories m ON m.id=s.id WHERE memory_search MATCH ?3 AND (m.decided,m.seq)<(?4,?5)
          AND m.id IN (SELECT id FROM effective) AND {_FACT_HEAD_VISIBLE} AND m.action<>'dispute' AND ({_LATEST_ACTIVE})
        ORDER BY m.decided DESC,m.seq DESC""",
                      (int(privacy), now, clues.expression, boundary["decided"], boundary["seq"]))
    recent_matches = {row["id"]: matches(row) for row in recent}
    scored = []
    for row in rows:
        # Redacted, truncated and partial hits cannot consume a candidate place.
        if overlap := matches(row):
            scored.append((overlap, row))
            if len(scored) == 96:
                break
    all_matches = [*recent_matches.values(), *(terms for terms, _ in scored)]
    counts = Counter(phrase for overlap in all_matches for phrase in overlap)
    frequent = {phrase for phrase, count in counts.items() if count > MAX_PHRASE_HEADS}
    for overlap in all_matches:
        overlap.difference_update(frequent)
    # A shorter piece of the same phrase is weak evidence for a different head.
    related = [(overlap, row) for overlap, row in scored if overlap
               and not any(overlap <= other for other in recent_matches.values())
               and not any(overlap < other for other, _ in scored)]
    related.sort(key=lambda item: len(item[0]), reverse=True)
    return {key for key, overlap in recent_matches.items() if overlap}, [row for _, row in related]


def history_candidates(db: sqlite3.Connection, privacy: Privacy, cutoff: str, now: str) -> list[sqlite3.Row]:
    """Reserve up to four of eight places for one older topic, rotating by actual exposure."""
    week = timestamp((datetime.fromisoformat(cutoff) - timedelta(days=7)).isoformat())
    eligible = f"""SELECT m.id,m.seq,m.decided,t.topic FROM memories m JOIN memory_topics t ON t.memory=m.id
        WHERE m.kind IN ('episode','experience','insight') AND m.state='active' AND m.privacy=?1
        AND m.decided<=?2 AND {_SOURCE_VISIBLE} AND ({_STATUS})='current'"""
    sql = _catalog_ctes(db) + f""", eligible AS ({eligible}), older AS MATERIALIZED (
        SELECT e.*,coalesce((SELECT max(run) FROM run_memories WHERE role='context' AND memory=e.id),0) AS seen
        FROM eligible e
        WHERE e.decided<?3
    ), backlog AS (
        SELECT id,seq FROM older WHERE topic=(SELECT topic FROM older ORDER BY seen,seq LIMIT 1)
        ORDER BY seen,seq LIMIT 4
    ), recent AS (
        SELECT id,seq FROM eligible WHERE decided>=?3 ORDER BY decided DESC,seq DESC
        LIMIT (8-(SELECT count(*) FROM backlog))
    ), chosen AS (
        SELECT id,0 AS priority FROM backlog UNION ALL SELECT id,1 FROM recent
    ) SELECT m.*,t.topic FROM chosen c JOIN memories m ON m.id=c.id JOIN memory_topics t ON t.memory=m.id
      ORDER BY c.priority,m.decided DESC,m.seq DESC"""
    return db.execute(sql, (int(privacy), now, week)).fetchall()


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
                            AND m.state='active' AND m.privacy=? AND m.valid<=? AND (m.expires IS NULL OR m.expires>?)
                            AND {NO_RECEIPTS}""",
                         (key, int(privacy), now, now)).fetchone()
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
    # A premise can change while the model runs, or a new quote can extend
    # beyond a still-valid parent. Check the exact union before any writes.
    current = memory._current_lookup(db, now, int(privacy), None)
    if not spans_supported(db, spans, current, int(privacy), retiring=merge.parents):
        raise MemoryFailure("unsupported_merge_parent")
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
