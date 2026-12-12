"""Project direct citations for automatic model inputs without rewriting evidence."""

from collections.abc import Callable, Iterable
import json
import re
import sqlite3

from .lexical import normalize, query_grams

CurrentLookup = Callable[[str, str], sqlite3.Row | None]
Span = tuple[int, int]
Citation = tuple[int, int, bool, str | None]
_END = re.compile(r"[。！？!?；;\n]|\.(?=\s|$)")
CONTROLS = """m.kind IN ('fact','user','active','care')
    AND (m.state='active' OR (m.kind IN ('user','fact') AND m.base IS NOT NULL
                               AND m.state IN ('pending','rejected')))"""


def _clause(text: str, start: int, end: int) -> Span:
    left = 0
    for stop in _END.finditer(text):
        if stop.end() <= start:
            left = stop.end()
        if stop.end() >= end:
            return left, stop.end()
    return left, len(text)


def _available(db: sqlite3.Connection, evidence: str, current: CurrentLookup, ceiling: int = 0) -> list[Span] | None:
    """None means unrestricted. Automatic original projection uses Normal only."""
    refs = db.execute(f"""SELECT m.kind,m.slot,m.id,r.start,r.end FROM refs r
        JOIN memories m ON m.id=r.memory WHERE r.evidence=? AND m.privacy<=? AND {CONTROLS}""",
                      (evidence, ceiling)).fetchall()
    if not refs:
        return None
    text = db.execute("SELECT body FROM evidence WHERE id=?", (evidence,)).fetchone()[0]
    citations = []
    for kind, slot, key, start, end in refs:
        head = current(kind, slot)
        live = head is not None and head["id"] == key
        revised = head["body"] if head and head["base"] and kind in {"fact", "user"} else None
        citations.append((start, end, live, revised))
    return _spans(text, citations)


def _spans(text: str, citations: Iterable[Citation]) -> list[Span] | None:
    retired: list[Span] = []
    verified: list[Span] = []
    for start, end, live, revised in citations:
        if not live:
            retired.append((start, end))
            continue
        # A revision may repeat both values in one sentence. Only reuse the
        # confirmed quote inside that sentence, retaining other sentences.
        if revised is not None and text != revised:
            clause = _clause(text, start, end)
            if text[start:end] not in revised:
                retired.append(clause)
                continue
            if clause != (start, end):
                retired.append(clause)
        verified.append((start, end))
    if not retired:
        return None
    result: list[Span] = []
    cursor = 0
    for start, end in sorted(retired):
        if cursor < start:
            result.append((cursor, start))
        cursor = max(cursor, end)
    if cursor < len(text):
        result.append((cursor, len(text)))
    # An old citation can cover several statements. Rescue a narrower,
    # independently supported quote, never a span that straddles a stale one.
    for start, end in verified:
        overlaps = [(a, b) for a, b in retired if start < b and end > a]
        if overlaps and all(a <= start and end <= b and (a, b) != (start, end) for a, b in overlaps):
            result.append((start, end))
    return result


def catalog_supports(text: str, citations: str, start: int, end: int) -> bool:
    """Set queries supply all controlling spans together. No per-row SQL in the callback."""
    spans = _spans(text, json.loads(citations))
    return spans is None or any(a <= start and end <= b for a, b in spans)


def summary_supported(db: sqlite3.Connection, key: str, current: CurrentLookup, ceiling: int) -> bool:
    for evidence, start, end in db.execute("SELECT evidence,start,end FROM refs WHERE memory=?", (key,)):
        spans = _available(db, evidence, current, ceiling)
        if spans is not None and not any(a <= start and end <= b for a, b in spans):
            return False
    return True


def original_match(db: sqlite3.Connection, row: sqlite3.Row, query: str, current: CurrentLookup) -> Span | None:
    """Choose one contiguous match so raw offsets and whole-source redaction still apply."""
    spans = _available(db, row["id"], current)
    if spans is None:
        return 0, len(row["body"])
    terms = query_grams(query)
    best, score = None, 0
    for start, end in spans:
        body = normalize(row["body"][start:end])
        hits = sum(term in body for term in terms) if terms else int(bool(body.strip()))
        if hits > score:
            best, score = (start, end), hits
    return best
