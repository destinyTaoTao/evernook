"""Read-only catalog projections. All queries share their caller's authorized transaction."""

import base64
import binascii
from collections.abc import Callable, Iterator
import json
import sqlite3
from typing import Any

from . import topics
from .citations import CONTROLS, LITERAL, PRIOR_JOIN, SOURCE_VISIBLE, catalog_supports
from .ledger import Ledger
from .memory import ACTION_KINDS, KINDS, USER_CONFLICT, Memory, _explicit_action
from .memory import NO_RECEIPTS as NO_RECEIPTS
from .models import MemoryFailure, bounded_text, encode, timestamp

PAGE = {"limit", "cursor"}
SCOPE = {"entry", "session", "branch", "since", "until"}
ARGS = {
    "sessions": PAGE | SCOPE, "evidence": PAGE | SCOPE | {"search"}, "evidence_detail": {"id"},
    "memories": PAGE | SCOPE | {"state", "kind", "search"}, "memory_detail": {"id"},
    "fact_dependencies": PAGE | {"id"}, "distribution": SCOPE | {"kind"}, "fact_versions": PAGE | {"slot"}, "related": PAGE | {"id"},
    "graph": {"state", "kind", "topic", "limit", "focus_id"},
}
STATES = {"all", "current", "historical", "adopted", "pending", "rejected"}
DIALOGUE = """e.hidden=0 AND e.privacy<=? AND NOT EXISTS
    (SELECT 1 FROM approval_intents a WHERE a.evidence=e.id)"""
EV_FIELDS = "e.id,e.entry,e.session,e.branch,e.source,e.role,e.occurred AS occurred_at,e.recorded AS recorded_at,e.privacy"


def _pack(key: tuple[str, ...]) -> str:
    return base64.urlsafe_b64encode(encode(key).encode()).decode().rstrip("=")


def _page_args(args: dict[str, Any], size: int) -> tuple[int, tuple[str, ...] | None]:
    limit = args.get("limit", 25)
    if type(limit) is not int or not 1 <= limit <= 50:
        raise MemoryFailure("invalid_limit")
    raw = args.get("cursor")
    if raw is None:
        return limit, None
    if not isinstance(raw, str) or not 1 <= len(raw) <= 1024:
        raise MemoryFailure("invalid_cursor")
    try:
        key = json.loads(base64.b64decode(raw + "=" * (-len(raw) % 4), altchars=b"-_", validate=True))
    except (ValueError, UnicodeError, binascii.Error, RecursionError):
        raise MemoryFailure("invalid_cursor") from None
    if type(key) is not list or len(key) != size or any(type(x) is not str or not x.isascii() or not 1 <= len(x) <= 160 for x in key):
        raise MemoryFailure("invalid_cursor")
    return limit, tuple(key)


def _scope(args: dict[str, Any], *, time: str) -> tuple[list[str], list[str]]:
    conditions, values = [], []
    for name, comparison in (("since", ">="), ("until", "<=")):
        if name in args:
            conditions.append(f"{time}{comparison}?")
            values.append(args[name])
    return conditions, values


def _origin(args: dict[str, Any]) -> tuple[list[str], list[str]]:
    keys = [key for key in ("entry", "session", "branch") if key in args]
    return [f"e.{key}=?" for key in keys], [args[key] for key in keys]


def _hit(item: dict[str, Any], body: str, position: int, search: str) -> None:
    """SQLite instr is 1-based. Expose absolute Unicode offsets like evidence refs."""
    start = position - 1
    left = max(0, min(start - (600 - len(search)) // 2, len(body) - 600))
    item.update(text=body[left:left + 600], clipped=len(body) > 600, text_start=left, text_length=len(body),
                match_start=start, match_end=start + len(search))


def _evidence(db: sqlite3.Connection, ceiling: int, resource: str, args: dict[str, Any]) -> dict[str, Any]:
    origin, ids = _origin(args)
    times, dates = _scope(args, time="e.recorded")
    where = " AND ".join([DIALOGUE, *origin, *times])
    params: list[Any] = [ceiling, *ids, *dates]
    if resource == "evidence_detail":
        row = db.execute(f"SELECT {EV_FIELDS},e.body AS text,0 AS clipped FROM evidence e WHERE {where} AND e.id=?",
                         [*params, args["id"]]).fetchone()
        if row is None:
            raise MemoryFailure("item_unavailable")
        return dict(row)

    sessions = resource == "sessions"
    limit, cursor = _page_args(args, 3 if sessions else 2)
    keys: tuple[str, ...]
    if sessions:
        projection = f"""SELECT e.entry,e.session,e.branch,count(*) AS count,min(e.recorded) AS first_at,
            max(e.recorded) AS last_at FROM evidence e WHERE {where} GROUP BY e.entry,e.session,e.branch"""
        order = "entry,session,branch"
        boundary = "(entry,session,branch)>(?,?,?)"
        keys = ("entry", "session", "branch")
    else:
        if "search" in args:
            # Match literal text, including '%' and '_'. Use the same SQLite
            # expression for filtering and locating the first hit.
            projection = f"""SELECT * FROM (SELECT {EV_FIELDS},e.body AS text,
                instr(lower(e.body),lower(?)) AS position FROM evidence e WHERE {where}) WHERE position>0"""
            params.insert(0, args["search"])
        else:
            projection = f"""SELECT {EV_FIELDS},substr(e.body,1,600) AS text,length(e.body)>600 AS clipped
                             FROM evidence e WHERE {where}"""
        order = "recorded_at DESC,id DESC"
        boundary = "(recorded_at,id)<(?,?)"
        keys = ("recorded_at", "id")
    total = db.execute(f"SELECT count(*) FROM ({projection})", params).fetchone()[0]
    statement = f"SELECT * FROM ({projection})"
    if cursor:
        statement += " WHERE " + boundary
        params.extend(cursor)
    rows = db.execute(statement + " ORDER BY " + order + " LIMIT ?", [*params, limit + 1]).fetchall()
    items = [dict(r) for r in rows[:limit]]
    if "search" in args:
        for item in items:
            _hit(item, item["text"], item.pop("position"), args["search"])
    return {"total": total, "items": items,
            "next_cursor": _pack(tuple(rows[limit-1][key] for key in keys)) if len(rows) > limit else None}


def _memory_item(row: sqlite3.Row, state: str, *, full: bool = False) -> dict[str, Any]:
    body = row["body"]
    return {"id": row["id"], "kind": row["kind"], "slot": row["slot"], "text": body if full else body[:600],
            "clipped": not full and len(body) > 600, "action": row["action"], "state": state,
            "current": state == "current", "valid_at": row["valid"], "created_at": row["known"],
            "decided_at": row["decided"], "expires_at": row["expires"], "privacy": row["privacy"],
            "confirmed": bool(row["approval"])}


def _classifier(db: sqlite3.Connection, ceiling: int) -> Callable[[sqlite3.Row], str]:
    current = Memory._current_lookup(db, timestamp(), ceiling, None)

    def classify(row: sqlite3.Row) -> str:
        if row["state"] == "archived":
            return "historical"
        if row["state"] != "active":
            return str(row["state"])
        head = current(row["kind"], row["slot"])
        return "current" if head is not None and head["id"] == row["id"] else "historical"

    return classify


def _visible(db: sqlite3.Connection, row: sqlite3.Row, ceiling: int) -> bool:
    if not Memory._visible(db, row, ceiling):
        return False
    if row["kind"] in ACTION_KINDS:
        for dep in Memory._fact_dependencies(db, row):
            if db.execute("""SELECT 1 FROM refs r JOIN approval_intents a ON a.evidence=r.evidence
                             WHERE r.memory=? LIMIT 1""", (dep["fact"],)).fetchone():
                return False
    return True


def readable_memory(db: sqlite3.Connection, ceiling: int, key: str) -> sqlite3.Row | None:
    row = db.execute(f"SELECT m.* FROM memories m WHERE m.id=? AND m.privacy<=? AND {NO_RECEIPTS}",
                     (key, ceiling)).fetchone()
    return row if row is not None and _visible(db, row, ceiling) else None


def _dependencies(db: sqlite3.Connection, ceiling: int, row: sqlite3.Row) -> Iterator[sqlite3.Row]:
    if row["kind"] in ACTION_KINDS:
        for dep in Memory._fact_dependencies(db, row):
            fact = readable_memory(db, ceiling, dep["fact"])
            if fact is not None:
                yield fact


def _dependency_page(db: sqlite3.Connection, ceiling: int, args: dict[str, Any]) -> dict[str, Any]:
    row = readable_memory(db, ceiling, args["id"])
    if row is None:
        raise MemoryFailure("item_unavailable")
    limit, cursor = _page_args(args, 1)
    classify = _classifier(db, ceiling)
    items: list[dict[str, Any]] = []
    total, more = 0, False
    for fact in _dependencies(db, ceiling, row):
        total += 1
        if cursor and fact["id"] <= cursor[0]:
            continue
        if len(items) == limit:
            more = True
            continue
        items.append(_memory_item(fact, classify(fact)))
    return {"total": total, "items": items, "next_cursor": _pack((items[-1]["id"],)) if more else None}


def _memory_detail(db: sqlite3.Connection, ceiling: int, key: str) -> dict[str, Any]:
    row = readable_memory(db, ceiling, key)
    if row is None:
        raise MemoryFailure("item_unavailable")
    item = _memory_item(row, _classifier(db, ceiling)(row), full=True)
    item["archived"] = row["state"] == "archived"
    if db.execute("SELECT 1 FROM sqlite_master WHERE name='dream_merges'").fetchone():
        item["merge_of"] = [parent for (parent,) in db.execute(
            "SELECT parent FROM dream_merges WHERE derived=? ORDER BY parent", (key,))
            if readable_memory(db, ceiling, parent) is not None]
    else:
        item["merge_of"] = []
    meta = "e.id,e.entry,e.session,e.branch,e.role,e.occurred AS occurred_at"
    item["sources"] = [dict(r) for r in db.execute(f"""SELECT {meta},r.start,r.end,
        substr(e.body,r.start+1,min(360,r.end-r.start)) AS quote,(r.end-r.start)>360 AS clipped
        FROM refs r JOIN evidence e ON e.id=r.evidence WHERE r.memory=? ORDER BY e.occurred,e.id,r.start,r.end""",
        (key,))]
    item["basis"] = [dict(r) for r in db.execute(f"""SELECT {meta} FROM memory_basis b JOIN evidence e ON e.id=b.evidence
        WHERE b.memory=? AND NOT EXISTS (SELECT 1 FROM approval_intents a WHERE a.evidence=e.id)
        ORDER BY e.occurred,e.id""", (key,))]
    item["fact_versions"] = []
    item["fact_versions_clipped"] = False
    for fact in _dependencies(db, ceiling, row):
        if len(item["fact_versions"]) == 96:
            item["fact_versions_clipped"] = True
            break
        item["fact_versions"].append(fact["id"])
    item["approval_id"] = row["approval"]
    item["target"] = row["target"] if row["target"] and readable_memory(db, ceiling, row["target"]) else None
    return item


# The head and fact candidates are chosen before applying the reader's visibility.
# A hidden or Private replacement still prevents the older value becoming current.
_SOURCE_VISIBLE = SOURCE_VISIBLE

_LATEST_ACTIVE = """m.seq>coalesce((SELECT cutoff FROM memory_blocks WHERE kind=m.kind AND slot=m.slot),0)
    AND m.seq=(SELECT max(h.seq) FROM memories h WHERE h.kind=m.kind AND h.slot=m.slot AND h.state='active')"""

_VERSION = f"""CASE WHEN m.state='archived' THEN 'historical' WHEN m.state!='active' THEN m.state
    WHEN m.body='' OR m.action IN ('close','retract','dispute') OR m.valid>?2 OR m.expires<=?2 THEN 'historical'
    WHEN m.kind='fact' THEN CASE WHEN m.id IN (SELECT id FROM effective) THEN 'current' ELSE 'historical' END
    WHEN NOT ({_LATEST_ACTIVE})
      OR (m.kind='user' AND EXISTS ({USER_CONFLICT.format(ceiling="?1", now="?2")}))
    THEN 'historical' ELSE 'current' END"""

_STATUS = f"""CASE WHEN m.state='active' AND m.kind IN ('episode','experience','insight')
    AND m.id IN (SELECT memory FROM unsupported) THEN 'historical' ELSE ({_VERSION}) END"""

# Legacy reads infer the same fact dependencies as Memory's citation-overlap migration.
_LEGACY_DEPENDENCIES = """SELECT DISTINCT ar.memory AS item,f.id AS fact
    FROM refs ar JOIN memories a ON a.id=ar.memory
    JOIN refs fr ON fr.evidence=ar.evidence AND ar.start<fr.end AND fr.start<ar.end
    JOIN memories f ON f.id=fr.memory WHERE a.kind IN ('active','care')
    AND f.kind='fact' AND f.state='active' AND f.privacy<=a.privacy"""


def _catalog_ctes(db: sqlite3.Connection, *, inclusion: str = "1") -> str:
    # Only catalog scans need this working set. SQLite allocates pages on demand
    # and Ledger closes this connection at the end of the transaction.
    db.execute("PRAGMA main.cache_size=-8192")
    db.create_function("catalog_explicit_action", 1, _explicit_action, deterministic=True)
    db.create_function("catalog_supports", 4, catalog_supports, deterministic=True)
    db.create_function("catalog_turn_partner", 2, Ledger.turn_partner_source, deterministic=True)
    deps = ("SELECT item,fact FROM action_facts" if
            db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='action_facts'").fetchone()
            else _LEGACY_DEPENDENCIES)
    live = f"({_VERSION})='current' AND {_SOURCE_VISIBLE} AND {_ACTION_VISIBLE} AND ({inclusion})"
    # A live verbatim whole-source revision does not restrict its source. For a
    # narrow revision, a single live verbatim controller preserves the quoted
    # range even when the surrounding sentence or an old identifier is retired.
    # The span calculation is still needed for other ranges or controllers.
    # Here m belongs to the other reference. Only r comes from the outer query.
    competing = f"""SELECT 1 FROM refs other JOIN memories m ON m.id=other.memory
        WHERE other.evidence=r.evidence AND (other.start<>r.start OR other.end<>r.end
          OR (other.memory<>r.memory AND m.privacy<=?1 AND {CONTROLS}))"""
    exact_revision = f"""r.start>=0 AND r.end-r.start=length(m.body) AND EXISTS (
        SELECT 1 FROM evidence e WHERE e.id=r.evidence AND (
            (r.start=0 AND m.body=e.body) OR (
              m.body=substr(e.body,r.start+1,r.end-r.start) AND NOT EXISTS ({competing}))))"""
    return f"""WITH candidates AS (
        SELECT f.id,f.slot,f.action,f.valid,f.decided,f.seq,f.target FROM memories f
        WHERE f.kind='fact' AND f.state='active' AND f.decided<=?2 AND f.seq>coalesce((
          SELECT max(cutoff) FROM fact_blocks WHERE slot=f.slot AND valid<=?2 AND known<=?2),0)),
      ranked AS (SELECT id,row_number() OVER (PARTITION BY slot ORDER BY valid DESC,decided DESC,seq DESC) AS rank
        FROM candidates WHERE valid<=?2 AND id NOT IN (
          SELECT target FROM candidates WHERE action='correct' AND target IS NOT NULL)),
      effective AS (SELECT id FROM ranked WHERE rank=1),
      usable AS (SELECT m.id FROM memories m JOIN effective f ON f.id=m.id
        WHERE m.action NOT IN ('retract','dispute') AND (m.expires IS NULL OR m.expires>?2) AND {_SOURCE_VISIBLE}),
      deps AS ({deps}),
      restricted AS (
        SELECT DISTINCT r.evidence FROM memories m CROSS JOIN refs r ON r.memory=m.id
        WHERE m.privacy<=?1 AND {CONTROLS} AND (EXISTS (
            SELECT 1 FROM refs linked JOIN memories s ON s.id=linked.memory
            WHERE linked.evidence=r.evidence AND s.kind IN ('episode','experience','insight')
              AND s.state='active' AND s.privacy<=?1)
          OR EXISTS (SELECT 1 FROM evidence u WHERE u.id=r.evidence AND u.role='user'
                     AND u.privacy<=?1 AND u.source GLOB 'turn.*.user'))
          AND (({live}) IS NOT TRUE OR (m.kind IN ('fact','user') AND m.base IS NOT NULL
            AND NOT ({exact_revision})))),
      controls AS (
        SELECT r.evidence,json_group_array(json_array(r.start,r.end,
            CASE WHEN {live} THEN 1 ELSE 0 END,
            CASE WHEN m.kind IN ('fact','user') AND m.base IS NOT NULL THEN m.body END,prior.body,
            CASE WHEN m.kind IN ('episode','experience','insight') THEN m.body END,m.id)) AS spans
        FROM restricted CROSS JOIN refs r ON r.evidence=restricted.evidence
        CROSS JOIN memories m ON m.id=r.memory {PRIOR_JOIN}
        WHERE m.privacy<=?1 AND (({CONTROLS}) OR ({LITERAL}))
        GROUP BY r.evidence),
      unsupported AS MATERIALIZED (
        SELECT r.memory FROM controls c CROSS JOIN evidence e ON e.id=c.evidence
        LEFT JOIN evidence a ON e.role='user' AND a.role='assistant' AND a.hidden=0 AND a.privacy=e.privacy
          AND a.entry=e.entry AND a.session=e.session AND a.branch=e.branch
          AND a.source=catalog_turn_partner(e.source,e.role)
          AND NOT EXISTS (SELECT 1 FROM approval_intents WHERE evidence IN (e.id,a.id))
        CROSS JOIN refs r ON r.evidence IN (c.evidence,a.id)
        CROSS JOIN memories s ON s.id=r.memory
        WHERE s.kind IN ('episode','experience','insight') AND s.state='active'
          AND s.privacy<=?1 AND e.privacy<=?1 AND CASE
            WHEN e.hidden THEN r.evidence=a.id
            WHEN r.evidence=a.id THEN NOT catalog_supports(e.body,c.spans,NULL,NULL)
            ELSE NOT catalog_supports(e.body,c.spans,r.start,r.end) END)"""


_ACTION_VISIBLE = """(m.kind NOT IN ('active','care') OR (
    (m.state<>'active' OR m.approval IS NOT NULL OR
      (m.action='assert' AND catalog_explicit_action(m.body)
       AND 1=(SELECT count(*) FROM refs r WHERE r.memory=m.id)
       AND EXISTS (SELECT 1 FROM refs r JOIN evidence e ON e.id=r.evidence WHERE r.memory=m.id
                   AND e.role='user' AND e.body=m.body AND r.start=0 AND r.end=length(e.body))))
    AND NOT EXISTS (SELECT 1 FROM deps d WHERE d.item=m.id AND d.fact NOT IN (SELECT id FROM usable))))"""


def _memories(db: sqlite3.Connection, ceiling: int, resource: str, args: dict[str, Any]) -> dict[str, Any]:
    limit, cursor = _page_args(args, 2)
    state = args.get("state", "all" if resource in {"related", "fact_versions"} else "current")
    conditions = [_SOURCE_VISIBLE, _ACTION_VISIBLE]
    params: list[Any] = []
    hit = ""
    if "search" in args:
        # The CTE reserves ?1 and ?2 for the reader and the clock.
        position = "instr(lower(m.body),lower(?3))"
        conditions.append(position + ">0")
        params.append(args["search"])
        hit = f",{position} AS position"
    if state in {"adopted", "historical"}:
        conditions.append("m.state IN ('active','archived')")
    elif state == "current":
        conditions.append("m.state='active'")
    elif state in {"pending", "rejected"}:
        conditions.append("m.state=?")
        params.append(state)
    if "kind" in args:
        conditions.append("m.kind=?")
        params.append(args["kind"])
    origin, ids = _origin(args)
    if origin:
        conditions.append("""EXISTS (SELECT 1 FROM evidence e WHERE """ + " AND ".join(origin) + """
            AND NOT EXISTS (SELECT 1 FROM approval_intents a WHERE a.evidence=e.id)
            AND e.id IN (SELECT evidence FROM refs WHERE memory=m.id
                         UNION ALL SELECT evidence FROM memory_basis WHERE memory=m.id))""")
        params.extend(ids)
    times, dates = _scope(args, time="m.known")
    conditions.extend(times)
    params.extend(dates)
    relation = "NULL"
    if resource == "related":
        if not db.execute(f"SELECT 1 FROM evidence e WHERE {DIALOGUE} AND e.id=?", (ceiling, args["id"])).fetchone():
            raise MemoryFailure("item_unavailable")
        conditions.append("""m.id IN (SELECT memory FROM refs WHERE evidence=?
                                      UNION ALL SELECT memory FROM memory_basis WHERE evidence=?)""")
        params.extend([args["id"], args["id"]])
        relation = "CASE WHEN EXISTS (SELECT 1 FROM refs r WHERE r.memory=m.id AND r.evidence=?) THEN 'citation' ELSE 'basis' END"

    if resource == "fact_versions":
        conditions.extend(["m.kind='fact'", "m.slot=?"])
        params.append(args["slot"])
    ctes = _catalog_ctes(db)
    where = " AND ".join(conditions)
    scope = " FROM memories m WHERE " + where
    if state in {"current", "historical"}:
        scope += f" AND ({_STATUS})=?"
        params.append(state)
    values = [ceiling, timestamp(), *params]
    if resource == "distribution":
        counts = dict.fromkeys(sorted(KINDS), 0)
        counts.update(db.execute(ctes + " SELECT m.kind,count(*)" + scope + " GROUP BY m.kind", values))
        return {"counts": counts, "total": sum(counts.values())}

    if cursor is None:
        # Single-pass CTE avoids evaluating visibility and unsupported controls twice on page 1.
        matched_where = where + (f" AND ({_STATUS})=?" if state in {"current", "historical"} else "")
        known_status = state in {"current", "historical", "pending", "rejected"}
        status_expr = "?" if known_status else f"({_STATUS})"
        extra_values: list[Any] = [state] if known_status else []
        if resource == "related":
            extra_values.append(args["id"])
        extra_values.append(limit + 1)
        rows = db.execute(
            ctes
            + f""", matched AS MATERIALIZED (SELECT m.id,m.known FROM memories m WHERE {matched_where})
            SELECT m.*,{status_expr} AS status,{relation} AS relation{hit},(SELECT count(*) FROM matched) AS _total
            FROM (SELECT id,known FROM matched ORDER BY known DESC,id DESC LIMIT ?) f
            JOIN memories m ON m.id=f.id ORDER BY f.known DESC,f.id DESC""",
            [*values, *extra_values],
        ).fetchall()
        total = int(rows[0]["_total"]) if rows else 0
    else:
        # Both statements use the same transaction and clock. Only page rows cross the SQL/Python boundary.
        total = db.execute(ctes + " SELECT count(*)" + scope, values).fetchone()[0]
        scope += " AND (m.known,m.id)<(?,?)"
        values.extend(cursor)
        if resource == "related":
            # ?1 and ?2 always carry the ceiling and time. The CASE appears before scope's anonymous parameters.
            values.insert(2, args["id"])
        projection = f" SELECT m.*,({_STATUS}) AS status,{relation} AS relation{hit}"
        rows = db.execute(ctes + projection + scope + " ORDER BY m.known DESC,m.id DESC LIMIT ?",
                          [*values, limit + 1]).fetchall()
    items = []
    for row in rows[:limit]:
        item = _memory_item(row, row["status"])
        if "search" in args:
            _hit(item, row["body"], row["position"], args["search"])
        if resource == "related":
            item["relation"] = row["relation"]
        items.append(item)
    last = rows[limit - 1] if len(rows) > limit else None
    return {"total": total, "items": items, "next_cursor": _pack((last["known"], last["id"])) if last else None}


def _short_label(text: str, width: int = 34) -> str:
    compact = " ".join(text.split())
    return compact[:width] + "…" if len(compact) > width else compact


def _ev_node(row: sqlite3.Row) -> dict[str, Any]:
    body = row["text"]
    return {
        "id": "e:" + row["id"],
        "raw_id": row["id"],
        "type": "evidence",
        "entry": row["entry"],
        "session": row["session"],
        "branch": row["branch"],
        "role": row["role"],
        "occurred_at": row["occurred_at"],
        "recorded_at": row["recorded_at"],
        "label": _short_label(body),
        "text": body[:280],
        "clipped": len(body) > 280,
    }


def _graph_neighbors(has_merges: bool, has_action_facts: bool, *, siblings: bool) -> str:
    """One expansion from the current visible frontier. Selection applies scope before LIMIT."""
    dependencies = "action_facts" if has_action_facts else f"({_LEGACY_DEPENDENCIES})"
    links = [
        "SELECT target FROM memories WHERE id IN frontier",
        "SELECT base FROM memories WHERE id IN frontier",
        "SELECT id FROM memories WHERE target IN frontier OR base IN frontier",
        f"SELECT item FROM {dependencies} WHERE fact IN frontier",
        f"SELECT fact FROM {dependencies} WHERE item IN frontier",
    ]
    if has_merges:
        links.extend(("SELECT parent FROM dream_merges WHERE derived IN frontier",
                      "SELECT derived FROM dream_merges WHERE parent IN frontier"))
    if siblings:
        links.append("""SELECT r2.memory FROM refs r1 JOIN refs r2 ON r2.evidence=r1.evidence
                        WHERE r1.memory IN frontier""")
    return ("m.id IN (WITH frontier AS (SELECT value FROM json_each(?)) " + " UNION ALL ".join(links)
            + ") AND m.id NOT IN (SELECT value FROM json_each(?))")


def _graph(db: sqlite3.Connection, ceiling: int, args: dict[str, Any]) -> dict[str, Any]:
    """Bounded, read-only knowledge graph of readable memories, topics, evidence and provenance links."""
    limit = args.get("limit", 60)
    if type(limit) is not int or not 1 <= limit <= 120:
        raise MemoryFailure("invalid_limit")
    state = args.get("state", "all")
    tables = {r[0] for r in db.execute("SELECT name FROM sqlite_master WHERE type='table'")}
    has_merges = "dream_merges" in tables
    has_action_facts = "action_facts" in tables
    has_topics = "memory_topics" in tables
    conditions = [_SOURCE_VISIBLE, _ACTION_VISIBLE]
    params: list[Any] = [ceiling, timestamp()]
    if state in {"adopted", "historical"}:
        conditions.append("m.state IN ('active','archived')")
    elif state == "current":
        conditions.append("m.state='active'")
    elif state in {"pending", "rejected"}:
        conditions.append("m.state=?")
        params.append(state)
    if "kind" in args:
        conditions.append("m.kind=?")
        params.append(args["kind"])
    if "topic" in args:
        if has_topics:
            conditions.append("EXISTS (SELECT 1 FROM memory_topics t WHERE t.memory=m.id AND t.topic=?)")
            params.append(args["topic"])
        else:
            kinds = [kind for kind, topic in topics.DEFAULTS.items() if topic == args["topic"]]
            conditions.append("m.kind IN (SELECT value FROM json_each(?))")
            params.append(encode(kinds))
    if state in {"current", "historical"}:
        conditions.append(f"({_STATUS})=?")
        params.append(state)
    ctes = _catalog_ctes(db)
    where = " AND ".join(conditions)
    known_status = state in {"current", "historical", "pending", "rejected"}
    status_expr = "?" if known_status else f"({_STATUS})"
    topic_col = "(SELECT topic FROM memory_topics WHERE memory=m.id)" if has_topics else "NULL"
    selected: dict[str, sqlite3.Row] = {}

    def select(scope: str, keys: list[str], *, global_view: bool = False) -> int:
        # Count all matches only for the global view. A focus needs one extra visible
        # match to detect truncation, even when the anchor filled the last slot.
        remaining = limit - len(selected)
        count = "(SELECT count(*) FROM matched)" if global_view else "NULL"
        rows = db.execute(
            ctes
            + f""", matched AS MATERIALIZED (SELECT m.id,m.known FROM memories m WHERE {where} AND {scope})
            SELECT m.*,{status_expr} AS status,{topic_col} AS topic,{count} AS _total
            FROM (SELECT id,known FROM matched ORDER BY known DESC,id DESC LIMIT ?) f
            JOIN memories m ON m.id=f.id ORDER BY f.known DESC,f.id DESC""",
            [*params, *keys, *([state] if known_status else []), remaining + int(not global_view)],
        ).fetchall()
        for row in rows[:remaining]:
            selected[row["id"]] = row
        return int(rows[0]["_total"]) if global_view and rows else len(rows)

    focus_node: str | None = None
    ev_nodes: dict[str, dict[str, Any]] = {}
    if "focus_id" not in args:
        total = select("1", [], global_view=True)
    else:
        focus_id = args["focus_id"]
        total = select("m.id=?", [focus_id])
        if selected:
            focus_node = "m:" + focus_id
        else:
            ev_row = db.execute(
                f"SELECT {EV_FIELDS},substr(e.body,1,281) AS text FROM evidence e WHERE {DIALOGUE} AND e.id=?",
                (ceiling, focus_id),
            ).fetchone()
            if ev_row is None:
                raise MemoryFailure("item_unavailable")
            focus_node = "e:" + focus_id
            ev_nodes[focus_id] = _ev_node(ev_row)
            total = select("""m.id IN (SELECT memory FROM refs WHERE evidence=?
                                       UNION ALL SELECT memory FROM memory_basis WHERE evidence=?)""",
                           [focus_id, focus_id])
        frontier = list(selected)
        for hop in range(3):
            if not frontier or total > limit:
                break
            seen = list(selected)
            total += select(_graph_neighbors(has_merges, has_action_facts, siblings=hop == 0),
                            [encode(frontier), encode(seen)])
            frontier = list(selected)[len(seen):]
    return _graph_projection(db, ceiling, selected, total, focus_node, ev_nodes, has_merges, has_action_facts)


def _graph_links(db: sqlite3.Connection, selected: dict[str, sqlite3.Row], has_merges: bool,
                 has_action_facts: bool) -> dict[str, list[dict[str, Any]]]:
    # Charge each relation to the later endpoint. Any prefix of this graph is then closed.
    order = {mid: i for i, mid in enumerate(selected)}
    links: dict[str, list[dict[str, Any]]] = {mid: [] for mid in selected}

    def add(src: str, dst: str, relation: str, **extra: Any) -> None:
        if src != dst:
            later = src if order[src] > order[dst] else dst
            links[later].append({"source": "m:" + src, "target": "m:" + dst, "relation": relation, **extra})

    for mid, row in selected.items():
        prior = row["target"] if row["target"] in selected else row["base"]
        if prior in selected:
            add(prior, mid, "revise", action=row["action"])
    if selected and has_merges:
        for parent, derived in db.execute(
            """SELECT parent,derived FROM dream_merges WHERE derived IN (SELECT value FROM json_each(?1))
               AND parent IN (SELECT value FROM json_each(?1)) ORDER BY parent,derived""", (encode(list(selected)),)
        ):
            add(parent, derived, "merge")

    action_ids = [mid for mid, row in selected.items() if row["kind"] in ACTION_KINDS]
    fact_ids = [mid for mid, row in selected.items() if row["kind"] == "fact"]
    if action_ids and fact_ids:
        deps = "action_facts" if has_action_facts else f"({_LEGACY_DEPENDENCIES})"
        for item_id, fact_id in db.execute(
            f"""SELECT item,fact FROM {deps} WHERE item IN (SELECT value FROM json_each(?))
                AND fact IN (SELECT value FROM json_each(?)) ORDER BY item,fact""",
            (encode(action_ids), encode(fact_ids)),
        ):
            add(fact_id, item_id, "depend")
    return links


def _graph_sources(db: sqlite3.Connection, ceiling: int, ids: list[str]) -> Iterator[tuple[str, list[sqlite3.Row]]]:
    # Read in selection order, including memories without sources. Never sort full evidence bodies.
    rows = db.execute(
        f"""SELECT l.memory,l.start,l.end,{EV_FIELDS},substr(e.body,1,281) AS text
            FROM (SELECT i.key AS pos,r.memory,r.evidence,r.start,r.end
                  FROM json_each(?1) i JOIN refs r ON r.memory=i.value
                  UNION ALL
                  SELECT i.key,b.memory,b.evidence,NULL,NULL
                  FROM json_each(?1) i JOIN memory_basis b ON b.memory=i.value) l
            JOIN evidence e ON e.id=l.evidence WHERE {DIALOGUE}
            ORDER BY l.pos,e.occurred,e.id,l.start,l.end""", (encode(ids), ceiling),
    )
    row = next(rows, None)
    for mid in ids:
        group = []
        while row is not None and row["memory"] == mid:
            group.append(row)
            row = next(rows, None)
        yield mid, group


def _graph_projection(db: sqlite3.Connection, ceiling: int, selected: dict[str, sqlite3.Row], total: int,
                      focus_node: str | None, ev_nodes: dict[str, dict[str, Any]],
                      has_merges: bool, has_action_facts: bool) -> dict[str, Any]:
    links = _graph_links(db, selected, has_merges, has_action_facts)
    nodes: list[dict[str, Any]] = []
    edges: list[dict[str, Any]] = []
    topic_counts: dict[str, int] = {}
    # Leave 12 KiB of the 512 KiB RPC limit for the 11 topic nodes, counters,
    # checkpoint, JSON wrapper and wire overhead. Include each memory with all its sources.
    remaining = 500 * 1024 - len(encode(list(ev_nodes.values())).encode())
    for mid, sources in _graph_sources(db, ceiling, list(selected)):
        row = selected[mid]
        body = row["body"]
        topic_name = row["topic"] or topics.DEFAULTS[row["kind"]]
        node = {
            "id": "m:" + mid,
            "raw_id": mid,
            "type": "memory",
            "kind": row["kind"],
            "state": row["status"],
            "current": row["status"] == "current",
            "action": row["action"],
            "slot": row["slot"],
            "topic": topic_name,
            "label": _short_label(body),
            "text": body[:280],
            "clipped": len(body) > 280,
            "created_at": row["known"],
            "valid_at": row["valid"],
            "decided_at": row["decided"],
            "expires_at": row["expires"],
            "confirmed": bool(row["approval"]),
            "archived": row["state"] == "archived",
        }
        new_edges = links[mid]
        new_edges.append({"source": "t:" + topic_name, "target": "m:" + mid, "relation": "topic"})
        evidence: dict[str, dict[str, Any]] = {}
        spans: dict[str, list[list[int]]] = {}
        for source in sources:
            eid = source["id"]
            if eid not in ev_nodes and eid not in evidence:
                evidence[eid] = _ev_node(source)
            ranges = spans.setdefault(eid, [])
            if source["start"] is not None:
                ranges.append([source["start"], source["end"]])
        for eid, ranges in spans.items():
            edge: dict[str, Any] = {"source": "e:" + eid, "target": "m:" + mid, "relation": "basis"}
            if ranges:
                edge.update(relation="cite", start=ranges[0][0], end=ranges[0][1], ranges=ranges)
            new_edges.append(edge)
        remaining -= len(encode([node, *evidence.values(), *new_edges]).encode())
        if remaining < 0:
            break
        nodes.append(node)
        edges.extend(new_edges)
        ev_nodes.update(evidence)
        topic_counts[topic_name] = topic_counts.get(topic_name, 0) + 1

    shown = len(nodes)
    for topic_name, count in sorted(topic_counts.items(), key=lambda kv: (-kv[1], kv[0])):
        nodes.append({
            "id": "t:" + topic_name,
            "raw_id": topic_name,
            "type": "topic",
            "label": topic_name,
            "count": count,
        })
    nodes.extend(ev_nodes.values())
    result: dict[str, Any] = {
        "nodes": nodes,
        "edges": edges,
        "total_memories": total,
        "shown_memories": shown,
        "truncated": total > shown,
    }
    if focus_node is not None:
        result["focus"] = focus_node
    return result


def query(db: sqlite3.Connection, ceiling: int, resource: str, **args: Any) -> dict[str, Any]:
    if type(ceiling) is not int or ceiling not in (0, 1):
        raise MemoryFailure("invalid_privacy")
    if not isinstance(resource, str) or resource not in ARGS or args.keys() - ARGS[resource]:
        raise MemoryFailure("invalid_arguments")
    if "search" in args and len(bounded_text(args["search"], 480)) > 120:
        raise MemoryFailure("invalid_text")
    if "topic" in args:
        topics.validate(args["topic"])
    for field in {"entry", "session", "branch", "id", "slot", "focus_id"} & args.keys():
        if not isinstance(args[field], str) or not args[field].isascii() or not 1 <= len(args[field]) <= 160:
            raise MemoryFailure("invalid_identifier")
    if ({"id", "slot"} & ARGS[resource]) - args.keys():
        raise MemoryFailure("invalid_arguments")
    for field in ("since", "until"):
        if field in args:
            if not isinstance(args[field], str):
                raise MemoryFailure("invalid_timestamp")
            args[field] = timestamp(args[field])
    if "since" in args and "until" in args and args["since"] > args["until"]:
        raise MemoryFailure("invalid_time_range")
    for field, allowed in (("state", STATES), ("kind", KINDS)):
        if field in args and (not isinstance(args[field], str) or args[field] not in allowed):
            raise MemoryFailure("invalid_arguments")
    if resource in {"sessions", "evidence", "evidence_detail"}:
        return _evidence(db, ceiling, resource, args)
    if resource == "fact_dependencies":
        return _dependency_page(db, ceiling, args)
    if resource == "memory_detail":
        return _memory_detail(db, ceiling, args["id"])
    if resource == "graph":
        return _graph(db, ceiling, args)
    return _memories(db, ceiling, resource, args)
