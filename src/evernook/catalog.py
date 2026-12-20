"""Read-only catalog projections. All queries share their caller's authorized transaction."""

import base64
import binascii
from collections.abc import Callable, Iterator
import json
import sqlite3
from typing import Any

from . import topics
from .citations import CONTROLS, LITERAL, PRIOR_JOIN, SOURCE_VISIBLE, catalog_supports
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
        WHERE m.privacy<=?1 AND {CONTROLS} AND EXISTS (
            SELECT 1 FROM refs linked JOIN memories s ON s.id=linked.memory
            WHERE linked.evidence=r.evidence AND s.kind IN ('episode','experience','insight')
              AND s.state='active' AND s.privacy<=?1)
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
        SELECT r.memory FROM controls c CROSS JOIN refs r ON r.evidence=c.evidence
        CROSS JOIN memories s ON s.id=r.memory CROSS JOIN evidence e ON e.id=c.evidence
        WHERE s.kind IN ('episode','experience','insight') AND s.state='active'
          AND s.privacy<=?1 AND e.privacy<=?1 AND e.hidden=0
          AND NOT catalog_supports(e.body,c.spans,r.start,r.end))"""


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


def _bulk_topics(db: sqlite3.Connection, ids: list[str], has_topics: bool) -> dict[str, str]:
    if not ids or not has_topics:
        return {}
    marks = ",".join("?" for _ in ids)
    return {str(row[0]): str(row[1]) for row in db.execute(
        f"SELECT memory,topic FROM memory_topics WHERE memory IN ({marks})", ids
    )}


def _focus_graph_selection(
    db: sqlite3.Connection, ceiling: int, focus_id: str, limit: int,
    has_topics: bool, has_merges: bool, has_action_facts: bool,
) -> tuple[dict[str, tuple[sqlite3.Row, str, str]], str, dict[str, dict[str, Any]], bool]:
    """Expand a bounded 3-hop bidirectional ego-graph around a readable memory or evidence anchor."""
    classify = _classifier(db, ceiling)
    ev_nodes: dict[str, dict[str, Any]] = {}
    selected_rows: dict[str, sqlite3.Row] = {}
    frontier: list[str] = []
    truncated = False

    anchor_mem = readable_memory(db, ceiling, focus_id)
    if anchor_mem is not None:
        focus_node = "m:" + focus_id
        selected_rows[focus_id] = anchor_mem
        frontier = [focus_id]
    else:
        ev_row = db.execute(
            f"SELECT {EV_FIELDS},e.body AS text FROM evidence e WHERE {DIALOGUE} AND e.id=?",
            (ceiling, focus_id),
        ).fetchone()
        if ev_row is None:
            raise MemoryFailure("item_unavailable")
        focus_node = "e:" + focus_id
        ev_nodes[focus_id] = _ev_node(ev_row)
        linked = db.execute(
            """SELECT DISTINCT memory FROM (
                   SELECT memory FROM refs WHERE evidence=?
                   UNION ALL SELECT memory FROM memory_basis WHERE evidence=?)""",
            (focus_id, focus_id),
        ).fetchall()
        for (mid,) in linked:
            if len(selected_rows) >= limit:
                truncated = True
                break
            mem = readable_memory(db, ceiling, mid)
            if mem is not None and mid not in selected_rows:
                selected_rows[mid] = mem
                frontier.append(mid)

    for hop in range(3):
        if not frontier or len(selected_rows) >= limit:
            break
        marks = ",".join("?" for _ in frontier)
        candidates: list[str] = []
        for mid in frontier:
            row = selected_rows[mid]
            for ref_key in (row["target"], row["base"]):
                if ref_key and ref_key not in selected_rows:
                    candidates.append(ref_key)
        for (child_id,) in db.execute(
            f"SELECT id FROM memories WHERE (target IN ({marks}) OR base IN ({marks})) AND privacy<=?",
            [*frontier, *frontier, ceiling],
        ):
            if child_id not in selected_rows:
                candidates.append(child_id)
        if has_merges:
            for parent, derived in db.execute(
                f"SELECT parent,derived FROM dream_merges WHERE derived IN ({marks}) OR parent IN ({marks})",
                [*frontier, *frontier],
            ):
                for key in (parent, derived):
                    if key not in selected_rows:
                        candidates.append(key)
        dep_sql = (
            f"SELECT item,fact FROM action_facts WHERE item IN ({marks}) OR fact IN ({marks})"
            if has_action_facts else
            f"SELECT item,fact FROM ({_LEGACY_DEPENDENCIES}) WHERE item IN ({marks}) OR fact IN ({marks})"
        )
        for item_id, fact_id in db.execute(dep_sql, [*frontier, *frontier]):
            for key in (item_id, fact_id):
                if key not in selected_rows:
                    candidates.append(key)
        if hop == 0:
            for (sibling_id,) in db.execute(
                f"""SELECT DISTINCT r2.memory FROM refs r1
                    JOIN evidence e ON e.id=r1.evidence
                    JOIN refs r2 ON r2.evidence=r1.evidence
                    WHERE r1.memory IN ({marks}) AND {DIALOGUE} LIMIT 24""",
                [*frontier, ceiling],
            ):
                if sibling_id not in selected_rows:
                    candidates.append(sibling_id)
        next_frontier: list[str] = []
        for key in dict.fromkeys(candidates):
            if len(selected_rows) >= limit:
                truncated = True
                break
            mem = readable_memory(db, ceiling, key)
            if mem is not None and key not in selected_rows:
                selected_rows[key] = mem
                next_frontier.append(key)
        frontier = next_frontier

    topic_map = _bulk_topics(db, list(selected_rows), has_topics)
    selected = {
        mid: (row, classify(row), topic_map.get(mid) or topics.DEFAULTS.get(row["kind"], row["kind"]))
        for mid, row in selected_rows.items()
    }
    return selected, focus_node, ev_nodes, truncated


def _graph(db: sqlite3.Connection, ceiling: int, args: dict[str, Any]) -> dict[str, Any]:
    """Bounded, read-only knowledge graph of readable memories, topics, evidence and provenance links."""
    limit = args.get("limit", 60)
    if type(limit) is not int or not 1 <= limit <= 120:
        raise MemoryFailure("invalid_limit")
    state = args.get("state", "all")
    has_topics = bool(db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='memory_topics'").fetchone())
    has_merges = bool(db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='dream_merges'").fetchone())
    has_action_facts = bool(db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='action_facts'").fetchone())

    focus_node: str | None = None
    ev_nodes: dict[str, dict[str, Any]] = {}
    selected: dict[str, tuple[sqlite3.Row, str, str]] = {}
    truncated = False

    if "focus_id" in args:
        selected, focus_node, ev_nodes, truncated = _focus_graph_selection(
            db, ceiling, args["focus_id"], limit, has_topics, has_merges, has_action_facts,
        )
        total = len(selected)
    else:
        conditions = [_SOURCE_VISIBLE, _ACTION_VISIBLE]
        params: list[Any] = []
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
                matching_kinds = [k for k, t in topics.DEFAULTS.items() if t == args["topic"]]
                if not matching_kinds:
                    return {"nodes": [], "edges": [], "total_memories": 0, "shown_memories": 0, "truncated": False}
                marks = ",".join("?" for _ in matching_kinds)
                conditions.append(f"m.kind IN ({marks})")
                params.extend(matching_kinds)

        ctes = _catalog_ctes(db)
        where = " AND ".join(conditions)
        matched_where = where
        if state in {"current", "historical"}:
            matched_where += f" AND ({_STATUS})=?"
            params.append(state)
        known_status = state in {"current", "historical", "pending", "rejected"}
        status_expr = "?" if known_status else f"({_STATUS})"
        topic_col = "coalesce((SELECT topic FROM memory_topics WHERE memory=m.id), '') AS topic" if has_topics else "'' AS topic"
        values = [ceiling, timestamp(), *params, *([state] if known_status else []), limit]
        rows = db.execute(
            ctes
            + f""", matched AS MATERIALIZED (SELECT m.id,m.known FROM memories m WHERE {matched_where})
            SELECT m.*,{status_expr} AS status,{topic_col},(SELECT count(*) FROM matched) AS _total
            FROM (SELECT id,known FROM matched ORDER BY known DESC,id DESC LIMIT ?) f
            JOIN memories m ON m.id=f.id ORDER BY f.known DESC,f.id DESC""",
            values,
        ).fetchall()
        total = int(rows[0]["_total"]) if rows else 0
        truncated = total > len(rows)

        for row in rows:
            topic_name = row["topic"] or topics.DEFAULTS.get(row["kind"], row["kind"])
            selected[row["id"]] = (row, row["status"], topic_name)

        # Pull immediate readable revision, merge, and dependency neighbors so provenance chains stay connected.
        if selected and state == "all" and "kind" not in args and "topic" not in args:
            classify = _classifier(db, ceiling)
            neighbor_ids: list[str] = []
            ids_list = list(selected)
            marks = ",".join("?" for _ in ids_list)
            for row, _, _ in selected.values():
                for ref_key in (row["target"], row["base"]):
                    if ref_key and ref_key not in selected:
                        neighbor_ids.append(ref_key)
            if has_merges:
                for parent, derived in db.execute(
                    f"SELECT parent,derived FROM dream_merges WHERE derived IN ({marks}) OR parent IN ({marks})",
                    [*ids_list, *ids_list],
                ):
                    for key in (parent, derived):
                        if key not in selected:
                            neighbor_ids.append(key)
            if has_action_facts:
                action_ids = [mid for mid, (row, _, _) in selected.items() if row["kind"] in ACTION_KINDS]
                fact_ids = [mid for mid, (row, _, _) in selected.items() if row["kind"] == "fact"]
                if action_ids:
                    a_marks = ",".join("?" for _ in action_ids)
                    for (fact_id,) in db.execute(f"SELECT fact FROM action_facts WHERE item IN ({a_marks})", action_ids):
                        if fact_id not in selected:
                            neighbor_ids.append(fact_id)
                if fact_ids:
                    f_marks = ",".join("?" for _ in fact_ids)
                    for (item_id,) in db.execute(f"SELECT item FROM action_facts WHERE fact IN ({f_marks})", fact_ids):
                        if item_id not in selected:
                            neighbor_ids.append(item_id)
            extra_rows: dict[str, sqlite3.Row] = {}
            for key in dict.fromkeys(neighbor_ids):
                if len(extra_rows) >= 40:
                    break
                extra = readable_memory(db, ceiling, key)
                if extra is not None:
                    extra_rows[key] = extra
            extra_topics = _bulk_topics(db, list(extra_rows), has_topics)
            for key, extra in extra_rows.items():
                topic_name = extra_topics.get(key) or topics.DEFAULTS.get(extra["kind"], extra["kind"])
                selected[key] = (extra, classify(extra), topic_name)

    if not selected and not ev_nodes:
        return {"nodes": [], "edges": [], "total_memories": total, "shown_memories": 0, "truncated": False}

    nodes: list[dict[str, Any]] = []
    edges: list[dict[str, Any]] = []
    topic_counts: dict[str, int] = {}
    mem_ids = list(selected)
    marks = ",".join("?" for _ in mem_ids)

    for mid, (row, status, topic_name) in selected.items():
        body = row["body"]
        topic_counts[topic_name] = topic_counts.get(topic_name, 0) + 1
        nodes.append({
            "id": "m:" + mid,
            "raw_id": mid,
            "type": "memory",
            "kind": row["kind"],
            "state": status,
            "current": status == "current",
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
        })
        edges.append({"source": "t:" + topic_name, "target": "m:" + mid, "relation": "topic"})

    for topic_name, count in sorted(topic_counts.items(), key=lambda kv: (-kv[1], kv[0])):
        nodes.append({
            "id": "t:" + topic_name,
            "raw_id": topic_name,
            "type": "topic",
            "label": topic_name,
            "count": count,
        })

    if mem_ids:
        # Memory -> Memory provenance edges (revisions, merges, fact dependencies)
        seen_mem_edges: set[tuple[str, str, str]] = set()

        def add_mem_edge(src: str, dst: str, relation: str, **extra: Any) -> None:
            if src == dst or src not in selected or dst not in selected:
                return
            key = (src, dst, relation)
            if key not in seen_mem_edges:
                seen_mem_edges.add(key)
                edges.append({"source": "m:" + src, "target": "m:" + dst, "relation": relation, **extra})

        for mid, (row, _, _) in selected.items():
            prior = row["target"] if row["target"] in selected else (row["base"] if row["base"] in selected else None)
            if prior:
                add_mem_edge(prior, mid, "revise", action=row["action"])

        if has_merges:
            for parent, derived in db.execute(
                f"SELECT parent,derived FROM dream_merges WHERE derived IN ({marks}) AND parent IN ({marks})",
                [*mem_ids, *mem_ids],
            ):
                add_mem_edge(parent, derived, "merge")

        action_ids = [mid for mid, (row, _, _) in selected.items() if row["kind"] in ACTION_KINDS]
        fact_ids = [mid for mid, (row, _, _) in selected.items() if row["kind"] == "fact"]
        if action_ids and fact_ids:
            a_marks = ",".join("?" for _ in action_ids)
            f_marks = ",".join("?" for _ in fact_ids)
            dep_sql = (f"SELECT item,fact FROM action_facts WHERE item IN ({a_marks}) AND fact IN ({f_marks})"
                       if has_action_facts else
                       f"SELECT item,fact FROM ({_LEGACY_DEPENDENCIES}) WHERE item IN ({a_marks}) AND fact IN ({f_marks})")
            for item_id, fact_id in db.execute(dep_sql, [*action_ids, *fact_ids]):
                add_mem_edge(fact_id, item_id, "depend")

        # Visible raw evidence backing these memories (direct citations first, then un-cited model basis)
        cited_pairs: set[tuple[str, str]] = set()
        for row in db.execute(
            f"""SELECT r.memory,r.start,r.end,{EV_FIELDS},e.body AS text
                FROM refs r JOIN evidence e ON e.id=r.evidence
                WHERE r.memory IN ({marks}) AND {DIALOGUE}
                ORDER BY e.occurred,e.id,r.start,r.end""",
            [*mem_ids, ceiling],
        ):
            eid, mid = row["id"], row["memory"]
            if eid not in ev_nodes:
                ev_nodes[eid] = _ev_node(row)
            pair = (eid, mid)
            if pair not in cited_pairs:
                cited_pairs.add(pair)
                edges.append({"source": "e:" + eid, "target": "m:" + mid, "relation": "cite",
                              "start": row["start"], "end": row["end"]})

        seen_basis: set[tuple[str, str]] = set()
        for row in db.execute(
            f"""SELECT b.memory,{EV_FIELDS},e.body AS text
                FROM memory_basis b JOIN evidence e ON e.id=b.evidence
                WHERE b.memory IN ({marks}) AND {DIALOGUE}
                ORDER BY e.occurred,e.id""",
            [*mem_ids, ceiling],
        ):
            eid, mid = row["id"], row["memory"]
            pair = (eid, mid)
            if pair in cited_pairs or pair in seen_basis:
                continue
            seen_basis.add(pair)
            if eid not in ev_nodes:
                ev_nodes[eid] = _ev_node(row)
            edges.append({"source": "e:" + eid, "target": "m:" + mid, "relation": "basis"})

    nodes.extend(ev_nodes.values())
    result: dict[str, Any] = {
        "nodes": nodes,
        "edges": edges,
        "total_memories": total,
        "shown_memories": len(selected),
        "truncated": truncated,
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
