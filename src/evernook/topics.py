"""Topic assignments and bounded navigation over the current authorized catalog."""

from collections.abc import Iterable, Sequence
import sqlite3
from typing import Any

from .lexical import normalize, topic_codes
from .models import MemoryFailure, encode

DEFAULTS = {"soul": "助理设定", "user": "沟通偏好", "active": "待办事项", "care": "待办事项",
            "episode": "共同经历", "fact": "事实资料", "insight": "经验方法", "experience": "经验方法"}
TOPICS = ("工作项目", "软件开发", "学习研究", "日常生活", "个人兴趣", *dict.fromkeys(DEFAULTS.values()))


def validate(topic: str) -> str:
    if not isinstance(topic, str) or topic not in TOPICS:
        raise MemoryFailure("invalid_topic")
    return topic


def install(db: sqlite3.Connection) -> None:
    if db.execute("SELECT 1 FROM sqlite_master WHERE name='memory_topics'").fetchone():
        return
    db.execute("""CREATE TABLE memory_topics(memory TEXT PRIMARY KEY REFERENCES memories(id) ON DELETE CASCADE,
               topic TEXT NOT NULL)""")
    db.execute("CREATE INDEX topics_by_name ON memory_topics(topic,memory)")
    cases = " ".join(f"WHEN '{kind}' THEN '{topic}'" for kind, topic in DEFAULTS.items())
    db.execute(f"INSERT INTO memory_topics SELECT id, CASE kind {cases} END FROM memories")
    # Covers owner-edited views and older clients writing after an upgrade.
    db.execute(f"""CREATE TRIGGER assign_memory_topic AFTER INSERT ON memories BEGIN
               INSERT INTO memory_topics VALUES (NEW.id, CASE NEW.kind {cases} END); END""")


def _current(db: sqlite3.Connection, *, exclude: str | None = None) -> str:
    from . import catalog
    where = [catalog._SOURCE_VISIBLE, catalog._ACTION_VISIBLE, f"({catalog._STATUS})='current'"]
    inclusion = "1"
    if exclude is not None:
        inclusion = """m.approval IS NOT ?3 AND NOT EXISTS (
            SELECT 1 FROM refs WHERE memory=m.id AND evidence=?3
            UNION ALL SELECT 1 FROM memory_basis WHERE memory=m.id AND evidence=?3
            UNION ALL SELECT 1 FROM deps d JOIN refs r ON r.memory=d.fact WHERE d.item=m.id AND r.evidence=?3
            UNION ALL SELECT 1 FROM deps d JOIN memory_basis b ON b.memory=d.fact WHERE d.item=m.id AND b.evidence=?3
            UNION ALL SELECT 1 FROM deps d JOIN memories f ON f.id=d.fact WHERE d.item=m.id AND f.approval=?3)"""
        where.append(inclusion)
    return catalog._catalog_ctes(db, inclusion=inclusion) + """, current_topics AS (
        SELECT m.*,t.topic FROM memory_topics t JOIN memories m ON m.id=t.memory
        WHERE m.state='active' AND """ + " AND ".join(where) + ") "


def _params(ceiling: int, now: str, exclude: str | None) -> list[Any]:
    return [ceiling, now] if exclude is None else [ceiling, now, exclude]


def index(db: sqlite3.Connection, ceiling: int, now: str, exclude: str | None = None, *,
          preview: bool = False, egress: bool = False) -> list[dict[str, Any]]:
    sql = _current(db, exclude=exclude)
    if not preview:
        sql += """SELECT topic,count(*) AS count,max(decided) AS updated_at
                  FROM current_topics GROUP BY topic ORDER BY updated_at DESC,topic"""
        return [dict(row) for row in db.execute(sql, _params(ceiling, now, exclude))]
    sql += """, latest AS (
        SELECT topic,id,decided,count(*) OVER (PARTITION BY topic) AS count,
               row_number() OVER (PARTITION BY topic ORDER BY decided DESC,seq DESC) AS pos FROM current_topics)
        SELECT l.topic,l.count,l.decided AS updated_at,m.body FROM latest l JOIN memories m ON m.id=l.id
        WHERE l.pos=1 ORDER BY l.decided DESC,l.topic"""
    from .providers import redact_for_egress
    entries = []
    for row in db.execute(sql, _params(ceiling, now, exclude)):
        entry = dict(row)
        body = entry.pop("body")
        try:
            text = redact_for_egress(body) if egress else body
        except MemoryFailure:
            text = ""
        entry["overview"] = " ".join(text.split())[:72]
        entries.append(entry)
    return entries


def _code_order(db: sqlite3.Connection, query: str, egress: bool, alias_filter: str) -> str:
    from .providers import redact_for_egress

    codes = topic_codes(normalize(redact_for_egress(query) if egress else query))
    if not codes:
        return ""
    single = next(iter(codes)) if len(codes) == 1 else None

    def code_match(body: str) -> bool:
        normalized = normalize(body)
        if single and single not in normalized:
            return False
        if codes.isdisjoint(topic_codes(normalized, include_ambiguous=True)):
            return False
        if not egress:
            return True
        try:
            visible = redact_for_egress(body)
        except MemoryFailure:
            return False
        return visible == body or not codes.isdisjoint(topic_codes(normalize(visible), include_ambiguous=True))

    db.create_function("topic_code_match", 1, code_match, deterministic=True)
    # Look up older versions only for ranked slots. A code at the end of a
    # long question may not be in the bounded FTS expression at all.
    return f"""CASE WHEN topic_code_match(m.body) THEN 2
        WHEN s.kind='fact' AND EXISTS (
            SELECT 1 FROM memories m JOIN memory_topics t ON t.memory=m.id AND t.topic=s.topic
            WHERE m.slot=s.slot AND m.seq<s.seq AND {alias_filter}
            AND (m.expires IS NULL OR m.expires>?2) AND topic_code_match(m.body)
            AND NOT EXISTS (SELECT 1 FROM memories x WHERE x.kind='fact' AND x.slot=s.slot
                AND x.state='active' AND x.seq>m.seq AND x.seq<s.seq AND x.action='retract'
                AND x.valid<=?2 AND x.decided<=?2)) THEN 1 ELSE 0 END DESC,"""


def items(db: sqlite3.Connection, ceiling: int, now: str, topic: str, *, query: str = "", expression: str = "",
          deep: bool = False, vector_ids: Sequence[str] = (), exclude: str | None = None,
          egress: bool = False) -> Iterable[sqlite3.Row]:
    values = _params(ceiling, now, exclude)
    sql = _current(db, exclude=exclude)
    values.append(validate(topic))
    if not expression and not vector_ids:
        if query.strip():
            return ()
        return db.execute(sql + "SELECT * FROM current_topics WHERE topic=? ORDER BY decided DESC,seq DESC", values)

    # Share authorization checks across the lexical ranking paths without copying memory bodies.
    materialized = " MATERIALIZED" if expression else ""
    sql += f", scoped AS{materialized} (SELECT id,kind,slot,seq,topic FROM current_topics WHERE topic=?)"
    # Rank within the topic before the caller caps its candidates. Recency breaks ties.
    hits = []
    priority = ""
    if expression:
        from .catalog import _SOURCE_VISIBLE
        from .memory import FACT_ALIAS
        sql += ", lexical AS MATERIALIZED (SELECT id,rank FROM memory_search WHERE memory_search MATCH ?)"
        values.append(expression)
        hits.append("""SELECT s.id, row_number() OVER (ORDER BY f.rank,s.seq DESC)
                       FROM lexical f JOIN scoped s ON s.id=f.id""")
        # Old wording may locate a short correction. Both versions must be
        # readable within this topic, and only the effective ID enters ranking.
        # Bind the old version before probing the scoped (kind, slot) index.
        omitted = "" if exclude is None else """AND m.approval IS NOT ?3 AND NOT EXISTS (
            SELECT 1 FROM refs WHERE memory=m.id AND evidence=?3
            UNION ALL SELECT 1 FROM memory_basis WHERE memory=m.id AND evidence=?3)"""
        alias_filter = f"""m.kind='fact' AND m.state='active'
            AND {FACT_ALIAS.format(now="?2")} AND {_SOURCE_VISIBLE} {omitted}"""
        priority = _code_order(db, query, egress, alias_filter)
        hits.append(f"""SELECT s.id, row_number() OVER (ORDER BY f.rank,s.seq DESC)
            FROM lexical f CROSS JOIN memories m ON m.id=f.id
            CROSS JOIN scoped s ON s.kind='fact' AND s.slot=m.slot AND s.id<>m.id
            JOIN memory_topics t ON t.memory=m.id AND t.topic=s.topic
            WHERE {alias_filter}""")
        if deep:
            hits.append("""SELECT s.id, row_number() OVER (ORDER BY f.rank,s.seq DESC)
                           FROM original_search f JOIN refs r ON r.evidence=f.id JOIN scoped s ON s.id=r.memory
                           WHERE original_search MATCH ?""")
            values.append(expression)
    if vector_ids:
        hits.extend("SELECT ?, " + str(pos) for pos, _ in enumerate(vector_ids, 1))
        values.extend(vector_ids)
    sql += ", hits(id,pos) AS (" + " UNION ALL ".join(hits) + f"""), topic_rank AS (
        SELECT id,min(pos) AS best FROM hits GROUP BY id)
        SELECT m.*,s.topic FROM topic_rank r JOIN scoped s ON s.id=r.id JOIN memories m ON m.id=s.id
        ORDER BY {priority}(instr(lower(m.body),lower(?))>0) DESC,r.best,m.decided DESC,m.seq DESC"""
    return db.execute(sql, [*values, query])


def contains_current(db: sqlite3.Connection, ceiling: int, now: str, topic: str, key: str) -> bool:
    sql = _current(db) + "SELECT 1 FROM current_topics WHERE topic=? AND id=?"
    return db.execute(sql, (ceiling, now, topic, key)).fetchone() is not None


def bounded_index(rows: list[dict[str, Any]], budget: int) -> dict[str, Any]:
    result: dict[str, Any] = {"topic_index": [], "truncated": False}
    for row in rows:
        result["topic_index"].append(row)
        if len(encode(result).encode()) > budget:
            result["topic_index"].pop()
            result["truncated"] = True
            break
    return result
