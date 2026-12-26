"""Project direct citations for automatic model inputs without rewriting evidence."""

from collections.abc import Callable, Iterable
import json
import re
import sqlite3
from typing import NamedTuple

from .ledger import Ledger
from .lexical import CodeQuery, normalize, prior_codes, query_grams, topic_codes

CurrentLookup = Callable[[str, str], sqlite3.Row | None]
Span = tuple[int, int]
_END = re.compile(r"[。！？!?；;\n]|\.(?=\s|$)")
SOURCE_VISIBLE = """m.privacy<=?1 AND NOT EXISTS (
    SELECT 1 FROM refs r JOIN evidence e ON e.id=r.evidence
    LEFT JOIN approval_intents a ON a.evidence=r.evidence
    WHERE r.memory=m.id AND (e.hidden=1 OR e.privacy>?1 OR a.evidence IS NOT NULL))
    AND NOT EXISTS (SELECT 1 FROM memory_basis b JOIN evidence e ON e.id=b.evidence
        WHERE b.memory=m.id AND (e.hidden=1 OR e.privacy>?1))
    AND NOT EXISTS (SELECT 1 FROM evidence e WHERE e.id=m.approval AND (e.hidden=1 OR e.privacy>?1))"""
PRIOR_JOIN = f"""LEFT JOIN (SELECT m.id,m.body FROM memories m WHERE m.state='active'
    AND m.kind IN ('fact','user') AND {SOURCE_VISIBLE}) prior ON prior.id=m.base"""
LITERAL = """m.kind IN ('episode','experience','insight') AND m.approval IS NOT NULL AND m.state='active'
    AND 1=(SELECT count(*) FROM refs x WHERE x.memory=m.id)"""
CONTROLS = """m.kind IN ('fact','user','active','care')
    AND (m.state='active' OR (m.kind IN ('user','fact') AND m.base IS NOT NULL
                               AND m.state IN ('pending','rejected')))"""


class Citation(NamedTuple):
    """Direct lookup and catalog JSON use the same field order."""
    start: int
    end: int
    live: bool
    revision: str | None
    previous: str | None
    literal: str | None
    memory: str


def _clause(text: str, start: int, end: int) -> Span:
    left = 0
    # Trailing spaces in a citation do not join it to the next sentence.
    last = end
    while last > start and text[last - 1].isspace():
        last -= 1
    for stop in _END.finditer(text):
        if stop.end() <= start:
            left = stop.end()
        if stop.end() >= last:
            return left, max(end, stop.end())
    return left, len(text)


def _codes(text: str, *, require_label_for_ambiguous: bool = False) -> set[str]:
    normalized = normalize(text).replace("\u2010", "-")
    legacy = {token for token in re.findall(r"[a-z0-9_]+(?:-[a-z0-9_]+)*", normalized)
              if token.lstrip("_")[:1].isalpha() and any(c.isdigit() for c in token)}
    # A shared quantity such as 12kg cannot establish an old identifier.
    # Once a prior version labels 12AB as a code, later mentions need no label.
    return legacy | (prior_codes(normalized) if require_label_for_ambiguous
                     else topic_codes(normalized, include_ambiguous=True))


def _repeated_codes(text: str, old: set[str]) -> Iterable[Span]:
    """A comparison can repeat a known old identifier in a different sentence."""
    start = 0
    for stop in _END.finditer(text):
        if old & _codes(text[start:stop.end()]):
            yield start, stop.end()
        start = stop.end()
    if old & _codes(text[start:]):
        yield start, len(text)


def _available(db: sqlite3.Connection, evidence: str, current: CurrentLookup, ceiling: int = 0,
               retiring: tuple[str, ...] = ()) -> list[Span] | None:
    """None means unrestricted. Automatic original projection uses Normal only."""
    refs = db.execute(f"""SELECT m.kind,m.slot,m.id,r.start,r.end,prior.body AS previous,
        CASE WHEN m.kind IN ('episode','experience','insight') THEN m.body END AS literal FROM refs r
        JOIN memories m ON m.id=r.memory {PRIOR_JOIN}
        WHERE r.evidence=?2 AND m.privacy<=?1 AND (({CONTROLS}) OR ({LITERAL}))""", (ceiling, evidence)).fetchall()
    if not any(ref["literal"] is None for ref in refs):
        return None
    text = db.execute("SELECT body FROM evidence WHERE id=?", (evidence,)).fetchone()[0]
    revised_source = any(ref["previous"] is not None and (ref["start"] or ref["end"] != len(text)) for ref in refs)
    citations = []
    for kind, slot, key, start, end, previous, literal in refs:
        if literal is not None and (not revised_source or key in retiring):
            continue
        head = current(kind, slot)
        live = head is not None and head["id"] == key
        revised = head["body"] if head and head["base"] and kind in {"fact", "user"} else None
        citations.append(Citation(start, end, live, revised, previous, literal, key))
    return _spans(text, citations)


def _spans(text: str, citations: Iterable[Citation]) -> list[Span] | None:
    retired: list[Span] = []
    verified: list[Span] = []
    controls: list[Span] = []
    independent: list[Span] = []
    prior: set[str] = set()
    replaced: dict[str, set[str]] = {}
    for ref in citations:
        start, end = ref.start, ref.end
        if ref.literal is not None:
            if ref.live and text[start:end] == ref.literal:
                independent.append((start, end))
            continue
        controls.append((start, end))
        if not ref.live:
            retired.append((start, end))
            continue
        # Even a verbatim revision can cite just one of two values in the sentence.
        # Do not turn a narrow citation into an automatic whole-source quote.
        if ref.revision is not None:
            whole = start == 0 and end == len(text)
            clause = (start, end) if whole else _clause(text, start, end)
            if ref.previous and not whole:
                prior.add(ref.previous)
                if ref.memory not in replaced:
                    replaced[ref.memory] = _codes(ref.previous, require_label_for_ambiguous=True)
            if text[start:end] not in ref.revision:
                retired.append(clause)
                continue
            # A code retained by another slot does not renew this revision's old value.
            if ref.previous and not whole:
                retained = replaced[ref.memory] & _codes(text[start:end])
                # The reference can end just before the final digit of the
                # replacement. A clipped prefix is neither retained nor quotable.
                if retained and not retained <= _codes(text[max(0, start - 1):end + 1]):
                    retired.append(clause)
                    continue
                replaced[ref.memory].difference_update(retained)
            if clause != (start, end):
                retired.append(clause)
        verified.append((start, end))
    repeated: list[Span] = []
    if prior:
        old = set().union(*replaced.values())
        if old:
            repeated.extend(_repeated_codes(text, old))
        # Only an independently approved, literal quote can support a disjoint
        # part of a comparison. It cannot override any controlling citation.
        for start, end in independent:
            quote = text[start:end]
            if (not any(a < end and b > start for a, b in controls)
                    and not any(quote in body for body in prior) and _codes(quote).isdisjoint(old)):
                verified.append((start, end))
    if not retired and not repeated:
        return None
    result: list[Span] = []
    cursor = 0
    for start, end in sorted(retired + repeated):
        if cursor < start:
            result.append((cursor, start))
        cursor = max(cursor, end)
    if cursor < len(text):
        result.append((cursor, len(text)))
    # An old citation can cover several statements. Rescue a narrower,
    # independently supported quote, never a span that straddles a stale one.
    for start, end in verified:
        overlaps = [(a, b) for a, b in retired if start < b and end > a]
        # Repeated codes are a cue to narrow the surrounding text, never a
        # reason to split an explicitly backed span crossing a sentence break.
        if ((overlaps or any(start < b and end > a for a, b in repeated))
                and all(a <= start and end <= b and (a, b) != (start, end) for a, b in overlaps)):
            result.append((start, end))
    return result


def catalog_supports(text: str, citations: str, start: int | None, end: int | None) -> bool:
    """Set queries supply all controlling spans together. No per-row SQL in the callback."""
    spans = _spans(text, (Citation(*fields) for fields in json.loads(citations)))
    # A reply has no offsets into the user's wording. It needs unrestricted support.
    return spans is None or (start is not None and end is not None and any(a <= start and end <= b for a, b in spans))


def _restricted_answer(db: sqlite3.Connection, evidence: str, current: CurrentLookup, ceiling: int,
                       retiring: tuple[str, ...] = ()) -> bool:
    user = Ledger.turn_partner(db, evidence, include_hidden=True)
    if user is None:
        return False
    control = db.execute(f"""SELECT e.hidden FROM evidence e JOIN refs r ON e.id=r.evidence
        JOIN memories m ON m.id=r.memory WHERE e.id=? AND e.role='user' AND m.privacy<=? AND {CONTROLS} LIMIT 1""",
        (user, ceiling)).fetchone()
    # Never read a hidden partner's body or infer a reply from adjacency.
    return control is not None and (bool(control["hidden"]) or _available(db, user, current, ceiling, retiring) is not None)


def spans_supported(db: sqlite3.Connection, refs: Iterable[tuple[str, int, int]],
                    current: CurrentLookup, ceiling: int, *, retiring: tuple[str, ...] = ()) -> bool:
    """Check stored summaries and proposed merges against the same source intervals."""
    for evidence, start, end in refs:
        if _restricted_answer(db, evidence, current, ceiling, retiring):
            return False
        spans = _available(db, evidence, current, ceiling, retiring)
        if spans is not None and not any(a <= start and end <= b for a, b in spans):
            return False
    return True


def summary_supported(db: sqlite3.Connection, key: str, current: CurrentLookup, ceiling: int) -> bool:
    refs = db.execute("SELECT evidence,start,end FROM refs WHERE memory=?", (key,))
    return spans_supported(db, refs, current, ceiling)


def original_match(db: sqlite3.Connection, row: sqlite3.Row, query: str, current: CurrentLookup,
                   codes: CodeQuery | None = None) -> Span | None:
    """Choose one contiguous match so raw offsets and whole-source redaction still apply."""
    if row["role"] == "assistant" and row["source"].startswith("turn.") and _restricted_answer(db, row["id"], current, 0):
        return None
    spans = _available(db, row["id"], current)
    if spans is None:
        return 0, len(row["body"])
    terms = query_grams(query)
    best, score = None, 0
    for start, end in spans:
        body = normalize(row["body"][start:end])
        hits = sum(term in body for term in terms) if terms else int(bool(body.strip()))
        if codes and codes.matches(row["body"], start, end):
            hits += len(terms) + 1
        if hits > score:
            best, score = (start, end), hits
    return best
