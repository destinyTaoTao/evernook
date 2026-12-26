"""Evidence-backed layers, time queries, proposals and bounded context."""

from collections.abc import Iterator, Sequence
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from functools import lru_cache
import hashlib
from itertools import islice
from math import log1p
from pathlib import Path
import re
import sqlite3
from threading import Lock
from typing import Any, cast
from uuid import uuid4

from . import topics
from .citations import CurrentLookup, Span, original_match, summary_supported
from .ledger import Ledger
from .lexical import (CodeQuery, excerpt_bounds, han_bigrams, index_terms, normalize, object_query, prior_codes,
                      profile_pair_matches, query_expression, query_grams, rival_code_matches, weak_original_matches,
                      weak_profile_matches, weak_profile_source_matches)
from .models import Event, EvidenceRef, MemoryFailure, Privacy, bounded_text, encode, identifier, timestamp
from .providers import redact_for_egress, source_span
from .safety import credential_signal

KINDS = frozenset({"soul", "user", "active", "episode", "fact", "experience", "insight", "care"})
MAX_BASIS = 96
MIN_RECALL_BUDGET = 512
DEFAULT_BUDGET = 16384
MAX_RECALL_BUDGET = 65536
RECALL_HEAT = {"recall_heat": """CREATE TABLE IF NOT EXISTS recall_heat(
    id TEXT PRIMARY KEY REFERENCES memories(id) ON DELETE CASCADE, hits INTEGER NOT NULL, seen TEXT NOT NULL)"""}
SAFE_SLOTS = {
    "soul": frozenset({"owner", "tone", "voice", "identity", "boundary", "boundaries", "address", "greeting", "order"}),
    "user": frozenset({"owner", "answer_detail", "answer_format", "technology_tool", "general_interest"}),
}
FACT_ACTIONS = frozenset({"assert", "change", "correct", "retract", "dispute"})
ACTION_KINDS = {"active", "care"}
SUMMARY_KINDS = {"episode", "experience", "insight"}
ACTION_FACTS = """CREATE TABLE action_facts(
    item TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE, fact TEXT NOT NULL,
    PRIMARY KEY(item,fact))"""
# The approval column records consent. Direct refs may not cite control receipts.
NO_RECEIPTS = """NOT EXISTS (SELECT 1 FROM refs r JOIN approval_intents a ON a.evidence=r.evidence WHERE r.memory=m.id)"""
FACT_ALIAS = """m.valid<={now} AND m.decided<={now} AND m.action NOT IN ('dispute','retract')
    AND m.seq>coalesce((SELECT max(cutoff) FROM fact_blocks WHERE slot=m.slot
        AND valid<={now} AND known<={now}),0)"""
_SOURCES_UNAVAILABLE = """SELECT 1 FROM refs r JOIN evidence e ON e.id=r.evidence
    WHERE r.memory=m.id AND (e.hidden=1 OR e.privacy>:ceiling OR e.id=:exclude)
    UNION ALL SELECT 1 FROM memory_basis b JOIN evidence e ON e.id=b.evidence
    WHERE b.memory=m.id AND (e.hidden=1 OR e.privacy>:ceiling OR e.id=:exclude)
    UNION ALL SELECT 1 FROM evidence e WHERE e.id=m.approval
    AND (e.hidden=1 OR e.privacy>:ceiling OR e.id=:exclude)"""
USER_CONFLICT = """SELECT 1 FROM memories p WHERE p.kind='user' AND p.slot=m.slot AND p.state='pending'
    AND p.base=m.id AND p.body<>m.body AND p.privacy<={ceiling}
    AND p.valid<={now} AND (p.expires IS NULL OR p.expires>{now}) AND NOT EXISTS (
        SELECT 1 FROM refs x JOIN evidence e ON e.id=x.evidence WHERE x.memory=p.id AND e.hidden=1
        UNION ALL SELECT 1 FROM memory_basis x JOIN evidence e ON e.id=x.evidence WHERE x.memory=p.id AND e.hidden=1
    )"""
_USER_CONTESTED = USER_CONFLICT.format(ceiling=":ceiling", now=":now")
# Resolve the head across all active versions, including those outside the reader's privacy ceiling.
_ELIGIBLE_USER = f"""m.body<>'' AND m.action<>'close' AND (m.expires IS NULL OR m.expires>:now)
    AND m.valid<=:now
    AND m.seq=(SELECT max(b.seq) FROM memories b
               WHERE b.kind=m.kind AND b.slot=m.slot AND b.state='active')
    AND m.seq>coalesce((SELECT cutoff FROM memory_blocks WHERE kind=m.kind AND slot=m.slot),0)
    AND {NO_RECEIPTS} AND NOT EXISTS ({_SOURCES_UNAVAILABLE}) AND NOT EXISTS ({_USER_CONTESTED})"""


def _link_citations(db: sqlite3.Connection, *, item: str | None = None, fact: str | None = None) -> None:
    # Match cited spans, not every source that happened to be in the model's input.
    query = """INSERT OR IGNORE INTO action_facts
        SELECT a.id,f.id FROM memories a JOIN refs ar ON ar.memory=a.id
        JOIN refs fr ON fr.evidence=ar.evidence AND ar.start<fr.end AND fr.start<ar.end
        JOIN memories f ON f.id=fr.memory WHERE a.kind IN ('active','care')
        AND f.kind='fact' AND f.state='active' AND f.privacy<=a.privacy"""
    if item is not None:
        db.execute(query + " AND a.id=?", (item,))
    elif fact is not None:
        db.execute(query + " AND f.id=?", (fact,))
    else:
        db.execute(query)


_WHEN = (r"(?:(?:在)?(?:今天|明天|后天|(?:下|这)?周[一二三四五六日天末]?|届时))?"
         r"(?:早上|上午|中午|下午|晚上)?(?:[零一两二三四五六七八九十\d]{1,3}点(?:半)?)?")
_REQUEST = re.compile(
    rf"{_WHEN}(?:(?:请问)?(?P<modal>(?:你)?(?:能不能|可不可以|能否|可以|能))(?:麻烦你)?|请你?|麻烦你?)?"
    rf"{_WHEN}(?:记得)?(?:帮我)?(?:提醒我|问我)(?!的|们|家|爸|妈|哥|姐|弟|妹|朋友|同事|同学|孩子)(?:一下)?")
_ACTION_DOUBT = re.compile(
    r"不|别|没|未|无须|无需|取消|作废|算了|撤销|收回|如果|要是|假如|假设|除非|的话|要看|"
    r"也许|可能|或许|是否|还是|谁|为何|怎么|哪|说|举例|例如|示例|开玩笑|"
    r"[吗嘛呢么？?。！!；;：:\"“”‘’\n\r]|"
    r"\b(?:not|never|if|unless|cancel|maybe|perhaps|instead|example|said|whether|but|actually)\b"
    r"|n['’]t\b", re.I)
_SENSITIVE_ACTION = re.compile(
    r"密码|口令|令牌|密钥|身份证|银行卡|病历|病情|诊断|复诊|服药|吃药|处方|"
    r"\b(?:password|token|diagnosis|prescription|medication)\b", re.I)


def _explicit_action(text: str) -> bool:
    # Consume the polite frame first. A question mark alone does not establish intent.
    sentence = text.removesuffix("。").removesuffix("!").removesuffix("！")
    question = sentence.endswith(("?", "？"))
    if question:
        sentence = sentence[:-1]
    request = _REQUEST.match(sentence)
    if request:
        payload = sentence[request.end():]
        ending = re.search(r"(?:[，,]?(?:好吗|好么|可以吗|行吗)|吗)$", payload)
        if ending:
            if ending.group() == "吗" and (not request["modal"] or payload.endswith("了吗")):
                return False
            payload = payload[:ending.start()]
        elif question and not request["modal"]:
            return False
    else:
        english = re.match(r"(?:(?P<modal>can|could|would) you )?(?:please )?remind me to ", sentence, re.I)
        if english:
            if question and not english["modal"]:
                return False
            payload = sentence[english.end():].removesuffix(".")
        else:
            commitment = re.match(rf"{_WHEN}(?:我会|我计划|我要)", sentence)
            if question or not commitment:
                return False
            payload = sentence[commitment.end():]
    # A second clause may qualify or withdraw the request. Allow enumerated check steps.
    return (bool(payload.strip()) and not _ACTION_DOUBT.search(payload) and not _SENSITIVE_ACTION.search(payload)
            and not re.search(r"[，,](?!\s*(?:检查|核对|确认))|\.(?!\d)", payload)
            and not credential_signal(text) and redact_for_egress(text) == text)


_PREFER = r"我(?:平时|通常|一般)?(?:更|比较)?(?:喜欢|偏好|倾向于|习惯)"
_DETAIL = r"(?:简洁|简短|详细|精简)"
_FORMAT = r"(?:列表|表格|Markdown)"
_TOOL = r"(?:Python|Java|Git|VS Code|TypeScript)"
_INTEREST = r"(?:阅读|看书|散步|绘画|画画|摄影|音乐)"
SAFE_PREFERENCES = {
    "answer_detail": re.compile(rf"(?:{_PREFER}(?:{_DETAIL}(?:一?点)?(?:的(?:回答|回复))?"
                               rf"|(?:回答|回复)(?:得)?{_DETAIL}(?:一?点)?)"
                               rf"|以后(?:回答|回复)(?:我)?(?:时)?[，,]?(?:请)?(?:尽量)?{_DETAIL}(?:一?点)?)[。！!]?"),
    "answer_format": re.compile(rf"{_PREFER}(?:用)? *{_FORMAT} *(?:格式|排版|回答|回复|的回答)?[。！!]?", re.I),
    "technology_tool": re.compile(rf"(?:{_PREFER}(?:使用|用)?|我(?:平时|通常|一般)(?:常用|使用|用)|我常用)"
                                  rf"\s*{_TOOL}[。！!]?", re.I),
    "general_interest": re.compile(rf"(?:{_PREFER}{_INTEREST}|我对{_INTEREST}(?:很|比较)?感兴趣)[。！!]?"),
}


@dataclass(frozen=True)
class Draft:
    kind: str
    slot: str
    text: str
    refs: tuple[EvidenceRef, ...]
    action: str = "assert"
    target: str | None = None
    valid_at: str | None = None
    expires_at: str | None = None
    fact_versions: tuple[str, ...] = ()
    review_required: bool = False
    topic: str | None = None


class Memory:
    def __init__(self, ledger: Ledger):
        self.ledger = ledger
        self._accesses: dict[str, int] = {}
        self._access_lock = Lock()
        self.ledger.ensure_tables(RECALL_HEAT)
        with self.ledger.transaction() as db:
            existing = db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='action_facts'").fetchone()
        if not existing:
            with self.ledger.transaction(write=True) as db:
                if not db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='action_facts'").fetchone():
                    db.execute(ACTION_FACTS)
                    _link_citations(db)

    @staticmethod
    def _head(db: sqlite3.Connection, kind: str, slot: str) -> sqlite3.Row | None:
        return cast(sqlite3.Row | None, db.execute("""SELECT m.* FROM memories m WHERE kind=? AND slot=? AND state='active'
            AND seq>coalesce((SELECT cutoff FROM memory_blocks WHERE kind=m.kind AND slot=m.slot),0)
            ORDER BY seq DESC LIMIT 1""", (kind, slot)).fetchone())

    @staticmethod
    def _check_refs(db: sqlite3.Connection, refs: tuple[EvidenceRef, ...]) -> tuple[Privacy, set[str]]:
        if not 1 <= len(refs) <= 24:
            raise MemoryFailure("invalid_evidence")
        privacy, roles = Privacy.NORMAL, set()
        for ref in refs:
            row = db.execute("SELECT role,body,privacy,hidden FROM evidence WHERE id=?", (identifier(ref.id),)).fetchone()
            if (row is None or row["hidden"] or row["privacy"] == Privacy.SECRET
                    or type(ref.start) is not int or type(ref.end) is not int
                    or not 0 <= ref.start < ref.end <= len(row["body"])
                    or row["body"][ref.start:ref.end] != ref.quote):
                raise MemoryFailure("invalid_evidence")
            roles.add(str(row["role"]))
            privacy = max(privacy, Privacy(row["privacy"]))
        return privacy, roles

    @staticmethod
    def _visible(db: sqlite3.Connection, row: sqlite3.Row, ceiling: int, exclude_evidence: str | None = None,
                 *, now: str | None = None) -> bool:
        if row["privacy"] > ceiling:
            return False
        if row["kind"] in ACTION_KINDS:
            if row["state"] == "active" and not row["approval"]:
                if not Memory._literal_action(db, row["id"], row["action"], row["body"]):
                    return False
            now = now or timestamp()
            for dep in Memory._fact_dependencies(db, row):
                # Keep legacy proposals reviewable, but control receipts cannot back a live action.
                current = Memory._fact(db, dep["slot"], now, now, ceiling,
                                       reviewing=row["state"] == "pending") if dep["slot"] else None
                if current is None or current["id"] != dep["fact"] or current["action"] in {"retract", "dispute"}:
                    return False
                if exclude_evidence is not None and not Memory._visible(db, current, ceiling, exclude_evidence):
                    return False
        return db.execute(f"""WITH m(id,approval) AS (VALUES (:id,:approval))
            SELECT 1 FROM m WHERE EXISTS ({_SOURCES_UNAVAILABLE})""",
            {"id": row["id"], "approval": row["approval"], "ceiling": ceiling,
             "exclude": exclude_evidence}).fetchone() is None

    @staticmethod
    def _fact_dependencies(db: sqlite3.Connection, row: sqlite3.Row) -> sqlite3.Cursor:
        if db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='action_facts'").fetchone():
            return db.execute("""SELECT d.fact,m.slot FROM action_facts d LEFT JOIN memories m ON m.id=d.fact
                                 WHERE d.item=? ORDER BY d.fact""", (row["id"],))
        # Read-only consumers can open a ledger before Memory has backfilled action_facts.
        # Reproduce the same citation overlap join used by _link_citations during upgrade.
        return db.execute("""SELECT DISTINCT f.id AS fact,f.slot FROM refs ar
            JOIN refs fr ON fr.evidence=ar.evidence AND ar.start<fr.end AND fr.start<ar.end
            JOIN memories f ON f.id=fr.memory WHERE ar.memory=? AND f.kind='fact'
            AND f.state='active' AND f.privacy<=? ORDER BY f.id""", (row["id"], row["privacy"]))

    @staticmethod
    def _literal_action(db: sqlite3.Connection, item: str, action: str, text: str) -> bool:
        if action != "assert" or not _explicit_action(text):
            return False
        refs = db.execute("""SELECT e.body,e.role,r.start,r.end FROM refs r JOIN evidence e ON e.id=r.evidence
                             WHERE r.memory=?""", (item,)).fetchall()
        return (len(refs) == 1 and refs[0]["role"] == "user" and refs[0]["body"] == text
                and refs[0]["start"] == 0 and refs[0]["end"] == len(text))

    @staticmethod
    def _index(db: sqlite3.Connection, memory_id: str, text: str) -> None:
        db.execute("INSERT INTO memory_search VALUES (?,?)", (memory_id, index_terms(text)))

    def note(self, text: str, *, source: str | None = None, topic: str = "共同经历",
             privacy: Privacy = Privacy.NORMAL) -> dict[str, Any]:
        """Save an owner's verbatim note and its cited episode together. Local use only."""
        bounded_text(text, 4096)
        topics.validate(topic)
        if type(privacy) is not Privacy or privacy == Privacy.SECRET or credential_signal(text):
            raise MemoryFailure("sensitive_note")
        event = Event("notes", source if source is not None else uuid4().hex, "user", text, privacy=privacy)
        with self.ledger.transaction(write=True) as db:
            # The @ prefix is reserved for local actions. A paired host cannot claim this identity.
            evidence, created, _ = self.ledger._capture(
                db, None, "@notes", event, queued_at=datetime.now().astimezone().isoformat(), idle=None)
            slot = "note." + evidence
            if created:
                draft = Draft("episode", slot, text, (EvidenceRef(evidence, 0, len(text), text),), topic=topic)
                memory = self._propose(db, draft, materialize=True)
            else:
                previous = db.execute("""SELECT m.id,t.topic FROM refs r JOIN memories m ON m.id=r.memory
                    JOIN memory_topics t ON t.memory=m.id WHERE r.evidence=? AND m.kind='episode' AND m.slot=?""",
                    (evidence, slot)).fetchone()
                if previous is None or previous["topic"] != topic:
                    raise MemoryFailure("source_conflict")
                memory = previous["id"]
        return {"id": evidence, "memory": memory, "source": event.source, "created": created,
                "privacy": privacy.name.lower(), "topic": topic}

    def propose(self, draft: Draft) -> str:
        """Trusted local or worker entry point. Drafts do not confer write authority."""
        with self.ledger.transaction(write=True) as db:
            return self._propose(db, draft)

    def _propose(self, db: sqlite3.Connection, draft: Draft, *, materialize: bool = False,
                 draft_id: str | None = None, basis: frozenset[str] = frozenset()) -> str:
        if (not isinstance(draft.kind, str) or draft.kind not in KINDS or not isinstance(draft.action, str)
                or draft.action not in FACT_ACTIONS | {"close"}):
            raise MemoryFailure("invalid_draft")
        identifier(draft.slot)
        if draft.topic is not None:
            topics.validate(draft.topic)
        body = bounded_text(draft.text, 4096)
        if credential_signal(body):
            raise MemoryFailure("sensitive_draft")
        if draft.kind == "fact" and draft.action not in FACT_ACTIONS:
            raise MemoryFailure("invalid_draft")
        if draft.kind != "fact" and (draft.target is not None or (
                draft.action != "assert" and (draft.kind, draft.action) != ("active", "close"))):
            raise MemoryFailure("invalid_draft")
        privacy, roles = self._check_refs(db, draft.refs)
        if len(basis) > MAX_BASIS:
            raise MemoryFailure("too_many_model_sources")
        for evidence in basis:
            row = db.execute("SELECT privacy,hidden FROM evidence WHERE id=?", (evidence,)).fetchone()
            if row is None or row["hidden"] or row["privacy"] == Privacy.SECRET:
                raise MemoryFailure("invalid_evidence")
            privacy = max(privacy, Privacy(row["privacy"]))
        head = self._head(db, draft.kind, draft.slot)
        base = head["id"] if head else None
        now = timestamp()
        valid = timestamp(draft.valid_at) if draft.valid_at else now
        expires = timestamp(draft.expires_at) if draft.expires_at else None
        if draft.kind in {"active", "care"} and expires is None:
            expires = timestamp((datetime.now(UTC) + timedelta(days=7 if draft.kind == "active" else 2)).isoformat())
        if draft.kind == "active" and draft.action == "close" and head is None:
            raise MemoryFailure("active_item_missing")
        if draft.kind == "fact":
            if roles != {"user"}:
                raise MemoryFailure("fact_user_source_required")
            if draft.action == "assert":
                if base is not None or draft.target is not None:
                    raise MemoryFailure("fact_already_exists")
            elif head is None or draft.target != base:
                raise MemoryFailure("fact_revision_conflict")
            elif draft.action == "correct":
                if draft.valid_at and valid != head["valid"]:
                    raise MemoryFailure("invalid_correction_date")
                valid = head["valid"]
            elif valid < head["valid"]:
                raise MemoryFailure("invalid_change_date")
            if head is not None:
                privacy = max(privacy, Privacy(head["privacy"]))
        # A correction inherits the target's effective instant, not the proposal time.
        if expires and expires <= valid:
            raise MemoryFailure("invalid_timestamp")
        can_auto = self._automatic_user(db, draft, privacy, head, now)
        if draft.fact_versions and (draft.kind not in ACTION_KINDS or len(draft.fact_versions) > 12):
            raise MemoryFailure("invalid_fact_dependency")
        for fact in draft.fact_versions:
            if not db.execute("SELECT 1 FROM memories WHERE id=? AND kind='fact' AND state='active' AND privacy<=?",
                              (identifier(fact), int(privacy))).fetchone():
                raise MemoryFailure("invalid_fact_dependency")
        publish = can_auto or (materialize and draft.kind in {"episode", "insight"})
        state = "active" if publish else "pending"
        memory_id = draft_id or uuid4().hex
        db.execute("""INSERT INTO memories (id,kind,slot,body,action,privacy,valid,known,expires,target,state,base,decided)
                   VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)""",
                   (memory_id, draft.kind, draft.slot, body, draft.action, int(privacy), valid, now, expires,
                    draft.target, state, base, now if publish else None))
        db.executemany("INSERT OR IGNORE INTO refs VALUES (?,?,?,?)",
                       [(memory_id, r.id, r.start, r.end) for r in draft.refs])
        if draft.topic is not None:
            db.execute("UPDATE memory_topics SET topic=? WHERE memory=?", (draft.topic, memory_id))
        db.executemany("INSERT INTO memory_basis VALUES (?,?)", [(memory_id, evidence) for evidence in sorted(basis)])
        if draft.kind in ACTION_KINDS:
            _link_citations(db, item=memory_id)
            if materialize and len(draft.refs) == 1:
                # Reprocessing the same literal request in a later job must retain its fact dependencies.
                ref = draft.refs[0]
                db.execute("""INSERT OR IGNORE INTO action_facts
                    SELECT ?,d.fact FROM refs r JOIN memories m ON m.id=r.memory
                    JOIN action_facts d ON d.item=m.id
                    WHERE r.evidence=? AND r.start=? AND r.end=? AND m.state='active'
                    AND m.kind IN ('active','care') AND m.privacy<=? AND m.body=? AND m.id<>?""",
                           (memory_id, ref.id, ref.start, ref.end, int(privacy), body, memory_id))
            db.executemany("INSERT OR IGNORE INTO action_facts VALUES (?,?)",
                           [(memory_id, fact) for fact in draft.fact_versions])
            if (materialize and privacy == Privacy.NORMAL and not draft.review_required
                    and self._literal_action(db, memory_id, draft.action, body)):
                db.execute("UPDATE memories SET state='active',decided=? WHERE id=?", (now, memory_id))
                publish = True
        if publish:
            self._index(db, memory_id, body)
        return memory_id

    @staticmethod
    def _automatic_user(db: sqlite3.Connection, draft: Draft, privacy: Privacy, head: sqlite3.Row | None,
                        now: str) -> bool:
        pattern = SAFE_PREFERENCES.get(draft.slot)
        if draft.kind != "user" or privacy != Privacy.NORMAL or not pattern or len(draft.refs) != 1:
            return False
        # The literal preference grammar cannot attest to separately supplied dates.
        if draft.valid_at is not None or draft.expires_at is not None:
            return False
        quote = draft.refs[0]
        row = db.execute("SELECT role,body FROM evidence WHERE id=?", (quote.id,)).fetchone()
        original = row["body"]
        if row["role"] != "user" or quote.quote != original or draft.text != original:
            return False
        if not pattern.fullmatch(original.strip()):
            return False
        if head and normalize(head["body"]) != normalize(draft.text):
            return False
        return db.execute("""SELECT 1 FROM memories WHERE kind='user' AND slot=? AND state='pending' AND base IS ?
                          AND (expires IS NULL OR expires>?)""",
                          (draft.slot, head["id"] if head else None, now)).fetchone() is None

    def decide(self, token: str, memory_id: str, approval_id: str, *, accept: bool = True) -> None:
        if type(accept) is not bool:
            raise MemoryFailure("invalid_decision")
        with self.ledger.transaction(write=True) as db:
            _, scopes = self.ledger.authorize(db, token, "confirm")
            self._decide(db, memory_id, approval_id, accept, int("private_confirm" in scopes))

    def owner_pending_ids(self) -> Iterator[str]:
        with self.ledger.transaction() as db:
            last = db.execute("SELECT coalesce(max(seq),0) FROM memories").fetchone()[0]
        cursor = 0
        while cursor < last:
            with self.ledger.transaction() as db:
                batch = db.execute("""SELECT seq,id FROM memories WHERE state='pending'
                    AND seq>? AND seq<=? ORDER BY seq LIMIT 30""", (cursor, last)).fetchall()
            if not batch:
                return
            cursor = batch[-1]["seq"]
            yield from (row["id"] for row in batch)

    def owner_proposal(self, memory_id: str) -> dict[str, Any]:
        with self.ledger.transaction() as db:
            row = db.execute("SELECT * FROM memories WHERE id=? AND state='pending'", (identifier(memory_id),)).fetchone()
            if row is None or not self._visible(db, row, 1):
                raise MemoryFailure("proposal_unavailable")
            item = self._item(db, row)
            # Show the full cited utterance so the owner can see omitted qualifiers.
            item["originals"] = [dict(source) for source in db.execute(
                """SELECT DISTINCT e.id,e.role,e.occurred AS occurred_at,e.body AS text FROM evidence e JOIN refs r ON r.evidence=e.id
                   WHERE r.memory=? ORDER BY e.id""", (memory_id,))]
            return item

    def owner_decide(self, memory_id: str, *, accept: bool, ceiling: int = 1) -> None:
        """Use only after the trusted local owner confirms the displayed proposal."""
        if type(accept) is not bool or type(ceiling) is not int or ceiling not in (0, 1):
            raise MemoryFailure("invalid_decision")
        with self.ledger.transaction(write=True) as db:
            proposal = db.execute(f"""SELECT privacy,target FROM memories m WHERE id=? AND privacy<=?
                AND (?=1 OR {NO_RECEIPTS})""", (identifier(memory_id), ceiling, ceiling)).fetchone()
            if proposal is None:
                raise MemoryFailure("proposal_unavailable")
            if accept and proposal["target"] and ceiling == 0:
                target = db.execute("SELECT * FROM memories WHERE id=?", (proposal["target"],)).fetchone()
                if target is None or not self._visible(db, target, ceiling):
                    raise MemoryFailure("proposal_revision_conflict")
            approval, now = uuid4().hex, timestamp()
            text = f"Local user {'approved' if accept else 'rejected'} {memory_id}"
            db.execute("INSERT INTO evidence VALUES (?,?,?,?,?,?,?,?,?,?,?,0)",
                       (approval, "@owner", "review", "main", approval, "user", now, now,
                        proposal["privacy"], text, Ledger._fingerprint(db, [text, now])))
            db.execute("INSERT INTO approval_intents VALUES (?,?,?)", (approval, memory_id, int(accept)))
            self._decide(db, memory_id, approval, accept, ceiling)

    def _decide(self, db: sqlite3.Connection, memory_id: str, approval_id: str, accept: bool, ceiling: int) -> None:
        memory = db.execute("SELECT * FROM memories WHERE id=?", (identifier(memory_id),)).fetchone()
        if memory is None or memory["privacy"] > ceiling:
            raise MemoryFailure("proposal_unavailable")
        ev = db.execute("""SELECT e.role,e.recorded,e.privacy,e.hidden,a.proposal,a.accepted
            FROM evidence e JOIN approval_intents a ON a.evidence=e.id WHERE e.id=?""", (identifier(approval_id),)).fetchone()
        expected = "active" if accept else "rejected"
        if memory and memory["state"] == expected and memory["approval"] == approval_id:
            return
        if memory["state"] != "pending" or not self._visible(db, memory, ceiling):
            raise MemoryFailure("proposal_unavailable")
        if (ev is None or ev["role"] != "user" or ev["hidden"] or ev["privacy"] > memory["privacy"]
                or ev["proposal"] != memory_id or ev["accepted"] != int(accept) or ev["recorded"] < memory["known"]
                or db.execute("SELECT 1 FROM memories WHERE approval=?", (approval_id,)).fetchone()):
            raise MemoryFailure("invalid_confirmation")
        head = self._head(db, memory["kind"], memory["slot"])
        if accept and (head["id"] if head else None) != memory["base"]:
            raise MemoryFailure("proposal_revision_conflict")
        db.execute("UPDATE memories SET state=?,approval=?,decided=? WHERE id=?",
                   (expected, approval_id, timestamp(), memory_id))
        if accept:
            self._index(db, memory_id, memory["body"])
            if memory["kind"] == "fact":
                _link_citations(db, fact=memory_id)

    def proposals(self, token: str) -> list[dict[str, Any]]:
        with self.ledger.transaction() as db:
            _, scopes = self.ledger.authorize(db, token, "confirm")
            ceiling = int("private_confirm" in scopes)
            rows = db.execute("SELECT * FROM memories WHERE state='pending' AND privacy<=? ORDER BY seq LIMIT 30",
                              (ceiling,)).fetchall()
            return [self._item(db, row) for row in rows if self._visible(db, row, ceiling)]

    def fact(self, token: str, slot: str, *, valid_at: str | None = None,
             known_at: str | None = None) -> dict[str, Any] | None:
        effective, known = timestamp(valid_at), timestamp(known_at)
        with self.ledger.transaction() as db:
            _, scopes = self.ledger.authorize(db, token, "recall")
            row = self._fact(db, identifier(slot), effective, known, int("private" in scopes))
            return self._item(db, row) if row is not None else None

    @staticmethod
    def _fact(db: sqlite3.Connection, slot: str, valid: str, known: str, ceiling: int, *,
              reviewing: bool = False) -> sqlite3.Row | None:
        # Rank version metadata first. An expired or invisible winner leaves a gap.
        row = db.execute(f"""WITH versions AS (
            SELECT id,seq,valid,decided,action,target FROM memories WHERE kind='fact' AND slot=?1
            AND state='active' AND decided<=?3 AND seq>coalesce((SELECT max(cutoff)
                FROM fact_blocks WHERE slot=?1 AND valid<=?2 AND known<=?3),0))
            SELECT m.* FROM memories m WHERE seq=(SELECT seq FROM versions WHERE valid<=?2
                AND id NOT IN (SELECT target FROM versions WHERE action='correct' AND target IS NOT NULL)
                ORDER BY valid DESC,decided DESC,seq DESC LIMIT 1)
            AND (expires IS NULL OR expires>?2) AND (?4 OR {NO_RECEIPTS})""",
                         (slot, valid, known, reviewing)).fetchone()
        return row if row is not None and Memory._visible(db, row, ceiling) else None

    @staticmethod
    def _item(db: sqlite3.Connection, row: sqlite3.Row) -> dict[str, Any]:
        sources = [{"id": ref[0], "start": ref[1], "end": ref[2]} for ref in db.execute(
            "SELECT evidence,start,end FROM refs WHERE memory=? ORDER BY evidence,start,end", (row["id"],))]
        return {"id": row["id"], "kind": row["kind"], "slot": row["slot"], "text": row["body"],
                "valid_at": row["valid"], "known_at": row["decided"], "expires_at": row["expires"],
                "action": row["action"], "privacy": row["privacy"], "sources": sources}

    @staticmethod
    def _current(db: sqlite3.Connection, kind: str, now: str, ceiling: int,
                 exclude_evidence: str | None = None) -> list[sqlite3.Row]:
        if kind == "user":
            return db.execute(f"""SELECT m.* FROM memories m WHERE m.kind='user' AND m.state='active'
                AND m.privacy<=:ceiling AND {_ELIGIBLE_USER} ORDER BY m.seq DESC LIMIT 40""",
                {"now": now, "ceiling": ceiling, "exclude": exclude_evidence}).fetchall()
        rows = db.execute(f"""SELECT m.* FROM memories m WHERE kind=? AND state='active'
            AND valid<=? AND (expires IS NULL OR expires>?) AND privacy<=? AND {NO_RECEIPTS}
            AND seq=(SELECT max(b.seq) FROM memories b
            WHERE b.kind=m.kind AND b.slot=m.slot AND b.state='active') ORDER BY seq DESC""",
            (kind, now, now, ceiling))
        blocked = {row["slot"]: row["cutoff"] for row in db.execute(
            "SELECT slot,cutoff FROM memory_blocks WHERE kind=?", (kind,))}
        visible = (r for r in rows if r["body"] and r["action"] != "close" and r["seq"] > blocked.get(r["slot"], 0)
                   and Memory._visible(db, r, ceiling, exclude_evidence, now=now))
        return list(islice(visible, 40))

    @staticmethod
    def _uncontested(db: sqlite3.Connection, r: sqlite3.Row, ceiling: int, now: str) -> bool:
        return r["kind"] != "user" or not db.execute(
            f"""WITH m(id,slot,body) AS (VALUES (:id,:slot,:body))
                SELECT 1 FROM m WHERE EXISTS ({_USER_CONTESTED})""",
            {"id": r["id"], "slot": r["slot"], "body": r["body"], "ceiling": ceiling, "now": now}).fetchone()

    @staticmethod
    def _current_lookup(db: sqlite3.Connection, now: str, ceiling: int, exclude: str | None) -> CurrentLookup:
        """Cache current values only within this authorized read transaction."""
        @lru_cache(maxsize=256)
        def direct(kind: str, slot: str) -> sqlite3.Row | None:
            if kind == "fact":
                row = Memory._fact(db, slot, now, now, ceiling)
            else:
                row = Memory._head(db, kind, slot)
            if (row is None or not row["body"] or row["action"] in {"dispute", "retract", "close"}
                    or row["valid"] > now or row["expires"] is not None and row["expires"] <= now
                    or not Memory._uncontested(db, row, ceiling, now)
                    or not Memory._visible(db, row, ceiling, exclude, now=now)):
                return None
            if kind != "fact" and not db.execute(
                    f"SELECT 1 FROM memories m WHERE m.id=? AND {NO_RECEIPTS}", (row["id"],)).fetchone():
                return None
            return row

        @lru_cache(maxsize=256)
        def lookup(kind: str, slot: str) -> sqlite3.Row | None:
            row = direct(kind, slot)
            if row and kind in SUMMARY_KINDS and not summary_supported(db, row["id"], direct, ceiling):
                return None
            return row

        return lookup

    @staticmethod
    def _lexical_candidates(db: sqlite3.Connection, expression: str, now: str, ceiling: int,
                            exclude_evidence: str | None, current: CurrentLookup, codes: CodeQuery
                            ) -> tuple[list[sqlite3.Row], list[sqlite3.Row], int, frozenset[str]]:
        if not expression:
            return [], [], 0, frozenset()
        params = {"expression": expression, "now": now, "ceiling": ceiling, "exclude": exclude_evidence}
        profiles = []
        if db.execute("""SELECT 1 FROM memories WHERE kind='user' AND state='active' AND privacy<=?
                      AND valid<=? LIMIT 1""", (ceiling, now)).fetchone():
            profiles = db.execute(f"""SELECT m.* FROM memory_search s CROSS JOIN memories m ON m.id=s.id
                WHERE memory_search MATCH :expression AND m.kind='user' AND m.state='active'
                AND m.privacy<=:ceiling AND {_ELIGIBLE_USER}
                ORDER BY rank,m.seq DESC LIMIT 32""", params).fetchall()

        # The cutoff counts eligible slots, not revisions. A visible former wording
        # can locate a fact, but never supply its value, key or source to the caller.
        columns = "SELECT m.id,m.kind,m.slot,m.seq,m.expires"
        selection = f""" FROM memory_search s
            CROSS JOIN memories m ON m.id=s.id
            WHERE memory_search MATCH :expression AND m.state='active' AND m.privacy<=:ceiling
            AND m.kind IN ('episode','fact','experience','insight') AND m.valid<=:now
            AND (m.kind<>'fact' OR ({FACT_ALIAS.format(now=":now")}
                AND {NO_RECEIPTS} AND NOT EXISTS ({_SOURCES_UNAVAILABLE})))"""
        seen: set[str] = set()
        memories: list[sqlite3.Row] = []
        order = " ORDER BY rank,m.seq DESC"
        blocked_echoes = codes.codes.difference(codes.indexed)
        if codes:
            aliases: dict[str, sqlite3.Row] = {}
            matches = db.execute(columns + ",m.body" + selection + " AND code_match(m.body)" + order,
                                 {**params, "expression": codes.expression()})
            for row in matches:
                head = current(row["kind"], row["slot"])
                # Test each old code even if there is no usable head or
                # another term has already selected the current version.
                if (row["kind"] == "fact" and (head is None or head["id"] != row["id"])
                        and blocked_echoes != codes.codes):
                    old = codes.codes if codes.single else codes.matched_codes(row["body"])
                    live = codes.matched_codes(head["body"]) if head is not None else set()
                    blocked_echoes.update(old - live)
                if head is None or head["id"] in seen:
                    continue
                if head["id"] != row["id"]:
                    if (row["kind"] == "fact" and len(aliases) < 32 and row["seq"] < head["seq"]
                            and (row["expires"] is None or row["expires"] > now)
                            and not db.execute("""SELECT 1 FROM memories WHERE kind='fact' AND slot=?
                                AND state='active' AND seq>? AND seq<? AND action='retract'
                                AND valid<=? AND decided<=?""",
                                (row["slot"], row["seq"], head["seq"], now, now)).fetchone()):
                        aliases[head["id"]] = head
                    continue
                seen.add(head["id"])
                memories.append(head)
                if len(memories) == 32:
                    # The unread tail may contain superseded versions. Do not
                    # treat the cutoff as proof that a reply is current.
                    return profiles, memories, len(memories), frozenset(codes.codes)
            for key, head in aliases.items():
                if key not in seen:
                    seen.add(key)
                    memories.append(head)
                    if len(memories) == 32:
                        return profiles, memories, len(memories), frozenset(blocked_echoes)
        prioritized = len(memories)
        for row in db.execute(columns + selection + order, params):
            head = current(row["kind"], row["slot"])
            if head is None or head["id"] in seen or row["kind"] != "fact" and head["id"] != row["id"]:
                continue
            seen.add(head["id"])
            memories.append(head)
            if len(memories) == 32:
                break
        return profiles, memories, prioritized, frozenset(blocked_echoes)

    @staticmethod
    def _recent_profiles(query: str, hits: Sequence[sqlite3.Row], recent: Sequence[sqlite3.Row],
                         matched_only: bool) -> list[sqlite3.Row]:
        """Supplement FTS only from the same visibility-checked recent window."""
        seen = {row["id"] for row in hits}
        remaining = [row for row in recent if row["id"] not in seen]
        if not matched_only:
            return remaining
        direct, approximate = [], []
        matches = profile_pair_matches(query, [row["body"] for row in remaining])
        for row, (literal, shared) in zip(remaining, matches):
            if literal:
                direct.append(row)
            elif shared:
                approximate.append((row, len(shared)))
        # One abbreviated pair is weak evidence when there is already a direct match.
        return direct + [row for row, count in approximate if count > 1 or not (hits or direct)]

    @staticmethod
    def _select_profiles(db: sqlite3.Connection, query: str, rows: list[sqlite3.Row]) -> tuple[list[sqlite3.Row], set[str]]:
        weak = weak_profile_matches(query, [row["body"] for row in rows])
        if not weak:
            return rows, set()
        # A rejected profile's source might also support another selected profile.
        # Only withhold exclusive sources from the automatic original search.
        rejected = {rows[i]["id"] for i in weak}
        sources: set[str] = set()
        shared: set[str] = set()
        marks = ",".join("?" for _ in rows)
        for memory, evidence in db.execute(f"SELECT memory,evidence FROM refs WHERE memory IN ({marks})",
                                           [row["id"] for row in rows]):
            (sources if memory in rejected else shared).add(evidence)
        return [row for row in rows if row["id"] not in rejected], sources - shared

    def context(self, token: str, query: str, *, budget: int = DEFAULT_BUDGET, deep: bool = False,
                vector_ids: Sequence[str] = (), egress: bool = False,
                exclude_evidence: str | None = None, topic: str | None = None,
                matched_profiles: bool = False) -> dict[str, Any]:
        bounded_text(query, 4096, empty=True)
        if type(budget) is not int or not MIN_RECALL_BUDGET <= budget <= MAX_RECALL_BUDGET or type(deep) is not bool:
            raise MemoryFailure("invalid_budget")
        if type(matched_profiles) is not bool:
            raise MemoryFailure("invalid_matched_profiles")
        if egress and credential_signal(query):
            raise MemoryFailure("unsafe_query")
        expression = query_expression(query)
        exact = bool(re.search(r"编号|原话|逐字|原文|金额|预算|日期|几号|多少钱|"
                               r"\b(?:serial|identifier|verbatim|amount|date|budget)\b", normalize(query)))
        bundle: dict[str, Any] = {"budget_unit": "utf8_bytes", "soul": [], "user": [], "active": [],
                  "care": [], "memories": [], "evidence": [], "truncated": False,
                  "retrieval": "hybrid" if vector_ids else "lexical"}
        now = timestamp()
        with self.ledger.transaction() as db:
            _, scopes = self.ledger.authorize(db, token, "recall")
            ceiling = int("private" in scopes and not egress)
            current = self._current_lookup(db, now, ceiling, exclude_evidence)
            if topic is not None:
                rows = topics.items(db, ceiling, now, topic, query=query, expression=expression, deep=deep,
                                    vector_ids=vector_ids[:24], exclude=exclude_evidence, egress=egress)
                seen: set[str] = set()
                for position, row in enumerate(rows):
                    if position == 48:
                        bundle["truncated"] = True
                        break
                    item = self._item(db, row)
                    self._add(bundle, "memories", item, budget, budget, egress=egress)
                    if deep:
                        for ref in item["sources"]:
                            if ref["id"] in seen:
                                continue
                            seen.add(ref["id"])
                            original = db.execute("SELECT * FROM evidence WHERE id=? AND hidden=0 AND privacy<=?",
                                                  (ref["id"], ceiling)).fetchone()
                            if original is not None:
                                span = original_match(db, original, query, current) if egress else None
                                if not egress or span:
                                    self._add_original_match(bundle, original, query, budget, budget, egress, span)
                return bundle
            codes = CodeQuery(query, egress)
            if codes:
                exact = True
                db.create_function("code_match", 1, codes.matches, deterministic=True)
            matching_profiles, matching_memories, prioritized, blocked_echoes = self._lexical_candidates(
                db, expression, now, ceiling, exclude_evidence, current, codes)
            preface_budget = budget - budget // 3 if exact else budget
            skipped_sources: set[str] = set()
            for layer in ("soul", "user", "active"):
                limit = budget // (3 if layer == "soul" else 4)
                rows = self._current(db, layer, now, ceiling, exclude_evidence)
                if layer == "user" and (matching_profiles or matched_profiles):
                    rows = matching_profiles + self._recent_profiles(query, matching_profiles, rows, matched_profiles)
                    if matched_profiles:
                        rows, skipped_sources = self._select_profiles(db, query, rows)
                for row in rows:
                    self._add(bundle, layer, self._item(db, row), preface_budget, limit, egress=egress)
            profile_sources: dict[str, set[str]] = {}
            originals: dict[str, str] | None = None
            if matched_profiles:
                originals = {}
                for item in bundle["user"]:
                    for ref in item["sources"]:
                        profile_sources.setdefault(ref["id"], set()).add(item["text"])
            recent = timestamp((datetime.now(UTC) - timedelta(days=2)).isoformat())
            care = [row for row in self._current(db, "care", now, ceiling, exclude_evidence) if row["known"] >= recent]
            for row in care[:3]:
                self._add(bundle, "care", self._item(db, row), preface_budget, budget // 8, egress=egress)
            pinned = db.execute("""SELECT e.id,e.role,e.body,e.entry,e.session,e.branch,e.occurred,e.privacy FROM evidence e
                JOIN pins p ON p.id=e.id WHERE e.hidden=0 AND e.privacy<=? AND e.id IS NOT ?
                ORDER BY e.recorded DESC LIMIT 8""", (ceiling, exclude_evidence)).fetchall()
            for row in pinned:
                self._add(bundle, "evidence", self._original_item(row, pinned=True), budget, min(budget // 4, 2048),
                          egress=egress)
            raw = None
            if exact and expression:
                raw = self._original_candidates(db, query, expression, ceiling, exclude_evidence, egress, current, codes,
                                                directed=matched_profiles, blocked_echoes=blocked_echoes)
                priority = [(row, span) for row, span in raw if codes.matches(row["body"], *span)] if codes else raw
                # With no exact structured match, keep room for the source
                # itself before considering summaries of similar identifiers.
                original_limit = budget if codes and not prioritized else budget // 2
                self._add_originals(bundle, priority, query, budget, original_limit, egress, skipped_sources,
                                    originals=originals, profile_sources=profile_sources)
            candidates = self._memory_candidates(db, matching_memories, vector_ids, ceiling, current)
            if prioritized:
                # A vector hit can also be the last occurrence of an exact
                # match. Do not let fusion or popularity demote that match.
                leading = matching_memories[:prioritized]
                for row in leading:
                    self._add(bundle, "memories", self._item(db, row), budget, budget, egress=egress)
                selected = {row["id"] for row in leading}
                # When the exact item exceeds the budget, a shorter lookalike
                # would otherwise be the only structured value in the answer.
                candidates = [r for r in candidates if r["id"] not in selected] if bundle["memories"] else []
            # A later user turn can still be waiting for consolidation. Give one
            # strong hit room ahead of summaries, never ahead of a confirmed fact.
            ranked = self._rank(db, candidates)
            supplemented = False
            if expression and not exact and (newer := self._newer_user_original(
                    db, query, matching_memories, ceiling, exclude_evidence, egress, current)):
                split = max((i + 1 for i, r in enumerate(ranked) if r["kind"] == "fact"), default=0)
                for row in ranked[:split]:
                    self._add(bundle, "memories", self._item(db, row), budget, budget, egress=egress)
                ranked = ranked[split:]
                before = len(bundle["evidence"])
                total = budget if deep else min(budget, len(encode(bundle).encode()) + 1024)
                self._add_originals(bundle, [newer], query, total, total, egress, skipped_sources,
                                    originals=originals, profile_sources=profile_sources)
                supplemented = len(bundle["evidence"]) > before
            for row in ranked:
                self._add(bundle, "memories", self._item(db, row), budget, budget, egress=egress)
            sparse = len(bundle["memories"]) < 2 and (not supplemented or len(candidates) < 2)
            if expression and (deep or sparse or exact and not bundle["evidence"]):
                if raw is None:
                    raw = self._original_candidates(db, query, expression, ceiling, exclude_evidence, egress, current,
                                                    codes, directed=matched_profiles)
                self._add_originals(bundle, raw, query, budget, budget, egress, skipped_sources,
                                    originals=originals, profile_sources=profile_sources)
            if profile_sources and originals:
                self._filter_profile_sources(db, bundle, query, originals, profile_sources, now, ceiling, exclude_evidence)
            if matched_profiles and not codes:
                # Only displayed matches may disambiguate an unrelated summary
                # that happens to mention the same attribute.
                shown = [(item["text"], item["text"]) for item in bundle["memories"] + bundle["evidence"]]
                weak = weak_original_matches(query, shown)
                if weak:
                    bundle["memories"] = [item for i, item in enumerate(bundle["memories"])
                                          if i not in weak or item["kind"] not in SUMMARY_KINDS]
                if originals is not None:
                    items = bundle["memories"] + bundle["evidence"]
                    rivals = rival_code_matches(query, [(originals.get(i["id"], i["text"]), i["text"]) for i in items])
                    if rivals:
                        bundle["memories"] = [m for i, m in enumerate(bundle["memories"]) if i not in rivals]
                        self._omit_originals(bundle, {items[i]["id"] for i in rivals
                                                      if items[i]["kind"] == "original" and not items[i]["pinned"]}
                                             - profile_sources.keys())
            # Give original evidence priority. Add navigation only in the remaining budget.
            bundle["topic_index"] = []
            if len(encode(bundle).encode()) >= budget:
                del bundle["topic_index"]
            else:
                for entry in topics.index(db, ceiling, now, exclude_evidence):
                    bundle["topic_index"].append(entry)
                    if len(encode(bundle).encode()) > budget:
                        bundle["topic_index"].pop()
                        break
        with self._access_lock:
            if len(self._accesses) > 4096:
                self._accesses.clear()
            for item in bundle["memories"]:
                self._accesses[item["id"]] = min(64, self._accesses.get(item["id"], 0) + 1)
        return bundle

    def flush_heat(self) -> None:
        with self._access_lock:
            pending, self._accesses = self._accesses, {}
        if not pending:
            return
        try:
            with self.ledger.transaction(write=True) as db:
                now = timestamp()
                db.executemany("""INSERT INTO recall_heat SELECT ?,?,? WHERE EXISTS (SELECT 1 FROM memories WHERE id=?)
                    ON CONFLICT(id) DO UPDATE SET hits=min(64,hits+excluded.hits),seen=excluded.seen""",
                               [(key, hits, now, key) for key, hits in pending.items()])
        except sqlite3.Error:
            with self._access_lock:
                for key, hits in pending.items():
                    self._accesses[key] = min(64, hits + self._accesses.get(key, 0))
            raise

    def _rank(self, db: sqlite3.Connection, candidates: list[sqlite3.Row]) -> list[sqlite3.Row]:
        if not candidates:
            return []
        now = datetime.now(UTC)
        marks = ",".join("?" for _ in candidates)
        heat = {row["id"]: row for row in db.execute(
            f"SELECT * FROM recall_heat WHERE id IN ({marks})", tuple(row["id"] for row in candidates))}
        with self._access_lock:
            ranked = []
            for position, row in enumerate(candidates):
                age = max(0, (now - datetime.fromisoformat(row["known"])).days)
                relevance = 1 / (1 + position)
                recency = 0.08 / (1 + age / 7)
                recorded = heat.get(row["id"])
                seen_age = max(0, (now - datetime.fromisoformat(recorded["seen"])).days) if recorded else 0
                recent = recorded["hits"] / (1 + seen_age / 7) if recorded else 0
                frequency = 0.012 * log1p(min(64, recent + self._accesses.get(row["id"], 0)))
                ranked.append((relevance + recency + frequency, position, row))
        return [row for _, _, row in sorted(ranked, key=lambda value: (-value[0], value[1]))]

    @staticmethod
    def _newer_user_original(db: sqlite3.Connection, query: str, memories: Sequence[sqlite3.Row], ceiling: int,
                             exclude: str | None, egress: bool, current: CurrentLookup) -> tuple[sqlite3.Row, Span] | None:
        """Supplement older summaries with evidence, without inferring a change of fact."""
        if not any(row["kind"] in SUMMARY_KINDS for row in memories):
            return None
        phrases = object_query(query)
        words = re.findall(r"\w+", phrases)
        if not words or sum(map(len, words)) < 3:
            return None

        def matches(text: str, span: Span) -> bool:
            try:
                visible = normalize(source_span(text, *span, egress))
            except MemoryFailure:
                return False
            return all(word in visible for word in words)

        # Use occurrence time, not the time a delayed summary or import was written.
        anchors = [row["id"] for row in memories if matches(row["body"], (0, len(row["body"])))]
        latest = ""
        if anchors:
            marks = ",".join("?" for _ in anchors)
            latest = db.execute(f"""SELECT coalesce(max(e.occurred),'') FROM refs r JOIN evidence e ON e.id=r.evidence
                WHERE r.memory IN ({marks})""", anchors).fetchone()[0]
        # Require all indexed terms up front so unrelated attribute hits or
        # repeated notes cannot exhaust the ordinary twelve-source window.
        hits = db.execute("""SELECT e.id FROM original_search s JOIN evidence e ON e.id=s.id
            WHERE original_search MATCH ? AND e.hidden=0 AND e.privacy<=? AND e.id IS NOT ?
            AND e.role='user' AND e.entry<>'@notes' AND e.occurred>?
            ORDER BY e.occurred DESC,e.recorded DESC,e.rowid DESC LIMIT 12""",
            (query_expression(phrases, require_all=True), ceiling, exclude, latest))
        for key, in hits:
            row = db.execute("SELECT * FROM evidence WHERE id=?", (key,)).fetchone()
            span = original_match(db, row, query, current) if egress else (0, len(row["body"]))
            if span and matches(row["body"], span):
                return row, span
        return None

    @staticmethod
    def _original_candidates(db: sqlite3.Connection, query: str, expression: str, ceiling: int,
                             exclude: str | None, egress: bool, current: CurrentLookup, codes: CodeQuery, *,
                             directed: bool, blocked_echoes: frozenset[str] = frozenset(),
                             ) -> list[tuple[sqlite3.Row, Span]]:
        # Sort IDs, not the full messages. Both budget passes share the same twelve eligible matches.
        selection = """SELECT e.id
            FROM original_search s JOIN evidence e ON e.id=s.id WHERE original_search MATCH ?
            AND e.hidden=0 AND e.privacy<=? AND e.id IS NOT ?"""
        candidates: list[tuple[sqlite3.Row, Span]] = []
        seen: set[str] = set()
        for priority, terms in ((True, codes.expression()), (False, expression)):
            if not terms:
                continue
            match = " AND code_match(e.body)" if priority else ""
            for key, in db.execute(selection + match + " ORDER BY rank,e.recorded DESC", (terms, ceiling, exclude)):
                if key in seen:
                    continue
                row = db.execute("SELECT * FROM evidence WHERE id=?", (key,)).fetchone()
                span = original_match(db, row, query, current, codes) if egress else (0, len(row["body"]))
                if span is None or (priority and span != (0, len(row["body"])) and not codes.matches(row["body"], *span)):
                    continue
                # A prior answer can repeat an old lookup indefinitely. Filter before
                # the candidate cap so repeated answers cannot crowd out the user.
                if directed and row["role"] == "assistant":
                    matched = codes.matched_codes(row["body"], *span)
                    try:
                        visible = source_span(row["body"], *span, egress)
                    except MemoryFailure:
                        continue
                    if matched & blocked_echoes or prior_codes(normalize(visible)) - matched:
                        continue
                seen.add(key)
                candidates.append((row, span))
                if len(candidates) == 12:
                    return candidates
        return candidates

    @staticmethod
    def _add_originals(bundle: dict[str, Any], rows: Sequence[tuple[sqlite3.Row, Span]], query: str,
                       budget: int, limit: int, egress: bool, skipped_sources: set[str],
                       *, originals: dict[str, str] | None, profile_sources: dict[str, set[str]]) -> None:
        skip = {item["id"] for item in bundle["evidence"]}
        for row, span in rows:
            visible = row["body"][span[0]:span[1]]
            if originals is not None:
                originals[row["id"]] = visible
            if row["id"] in skip:
                continue
            if row["id"] in skipped_sources:
                # A source may contain more than the quoted preference, for
                # instance an independently requested receipt number.
                body = normalize(visible)
                literal = any(term.isascii() and term in body for term in query_grams(query))
                if not literal and len(han_bigrams(query) & han_bigrams(body)) < 2:
                    continue
            Memory._add_original_match(bundle, row, query, budget, limit, egress, span)
        if originals is not None:
            # Compare only text actually packed, including a prior exact pass.
            packed = [item for item in bundle["evidence"] if not item["pinned"] and item["id"] in originals]
            weak = weak_original_matches(query, [(originals[item["id"]], item["text"]) for item in packed])
            Memory._omit_originals(bundle, {packed[index]["id"] for index in weak} - profile_sources.keys())

    @staticmethod
    def _filter_profile_sources(db: sqlite3.Connection, bundle: dict[str, Any], query: str, originals: dict[str, str],
                                profiles: dict[str, set[str]], now: str, ceiling: int, exclude: str | None) -> None:
        texts = {item["id"]: (originals[item["id"]], item["text"]) for item in bundle["evidence"]
                 if not item["pinned"] and item["id"] in originals}
        protected = {ref["id"] for layer in ("soul", "active", "care", "memories")
                     for item in bundle[layer] for ref in item["sources"]}
        weak = weak_profile_source_matches(query, texts, profiles) - protected
        if not weak:
            return
        # Drive the lookup from packed original IDs, independent of the profile candidate window.
        names = {f"evidence{i}": key for i, key in enumerate(sorted(weak))}
        values = ",".join(f"(:{name})" for name in names)
        rejected = {row[0] for row in db.execute(f"""WITH candidates(evidence) AS (VALUES {values})
            SELECT c.evidence FROM candidates c WHERE EXISTS (
                SELECT 1 FROM refs r INDEXED BY refs_evidence CROSS JOIN memories m ON m.id=r.memory
                WHERE r.evidence=c.evidence AND m.kind='user' AND m.state='active'
                  AND m.privacy<=:ceiling AND {_ELIGIBLE_USER})""",
            {**names, "now": now, "ceiling": ceiling, "exclude": exclude})}
        Memory._omit_originals(bundle, rejected)

    @staticmethod
    def _omit_originals(bundle: dict[str, Any], rejected: set[str]) -> None:
        if rejected:
            bundle["evidence"] = [item for item in bundle["evidence"] if item["id"] not in rejected]

    @staticmethod
    def _add_original_match(bundle: dict[str, Any], row: sqlite3.Row, query: str,
                            budget: int, limit: int, egress: bool,
                            span: tuple[int, int] | None = None) -> None:
        before = len(bundle["evidence"])
        item = Memory._original_item(row)
        lo, hi = span or (0, len(row["body"]))
        if lo or hi != len(row["body"]):
            try:
                item.update(text=source_span(row["body"], lo, hi, egress), excerpt=True, start=lo, end=hi)
            except MemoryFailure:
                return
        Memory._add(bundle, "evidence", item, budget, limit, egress=egress)
        if len(bundle["evidence"]) > before:
            return
        if limit < budget and len(encode(row["body"][lo:hi]).encode()) < budget:
            # A later pass with the full budget can still return this original intact.
            return
        item = Memory._original_item(row)
        # Reserve the actual envelope and metadata; _add checks serialized bytes again after redaction.
        item.update(text="", excerpt=True, start=0, end=len(row["body"]))
        remaining = min(budget - len(encode(bundle).encode()), limit - len(encode(bundle["evidence"]).encode()))
        width = min(240, (remaining - len(encode(item).encode()) - 8) // 4)
        if width < 24:
            return
        code = CodeQuery(query, egress).find(row["body"], lo, hi)
        if code:
            if code[1] - code[0] > width:
                return
            start = max(lo, min(hi - width, (code[0] + code[1] - width) // 2))
            end = min(hi, start + width)
        else:
            span = excerpt_bounds(row["body"][lo:hi], query_grams(query), width)
            if span is None:
                return
            start, end = lo + span[0], lo + span[1]
        try:
            item.update(text=source_span(row["body"], start, end, egress), start=start, end=end)
        except MemoryFailure:
            return
        Memory._add(bundle, "evidence", item, budget, limit, egress=egress)

    @staticmethod
    def _original_item(row: sqlite3.Row, *, pinned: bool = False) -> dict[str, Any]:
        return {"id": row["id"], "kind": "original", "role": row["role"], "text": row["body"], "entry": row["entry"], "branch": row["branch"],
                "session": row["session"], "occurred_at": row["occurred"], "pinned": pinned, "privacy": row["privacy"]}

    @staticmethod
    def _egress_item(layer: str, item: dict[str, Any]) -> None:
        item["text"] = redact_for_egress(item["text"])
        for field in ("entry", "session", "branch"):
            item.pop(field, None)
        if item.get("slot") not in SAFE_SLOTS.get(layer, frozenset()):
            item.pop("slot", None)
        if item.get("kind") == "fact":
            item["fact_key"] = "fact:" + item["id"]

    @staticmethod
    def _add(bundle: dict[str, Any], layer: str, item: dict[str, Any], total: int, limit: int,
             *, egress: bool, reserve: int = 1) -> bool:
        if egress:
            try:
                Memory._egress_item(layer, item)
            except MemoryFailure:
                bundle["truncated"] = True
                return False
        bundle[layer].append(item)
        if len(encode(bundle[layer]).encode()) > limit or len(encode(bundle).encode()) > total - reserve:
            bundle[layer].pop()
            bundle["truncated"] = True
            return False
        return True

    @staticmethod
    def _memory_candidates(db: sqlite3.Connection, lexical_rows: Sequence[sqlite3.Row], vector_ids: Sequence[str],
                           ceiling: int, current: CurrentLookup | None = None) -> list[sqlite3.Row]:
        if current is None:
            current = Memory._current_lookup(db, timestamp(), ceiling, None)
        found: dict[str, sqlite3.Row] = {row["id"]: row for row in lexical_rows}
        for candidate in vector_ids[:24]:
            row = db.execute("""SELECT * FROM memories WHERE id=? AND state='active' AND privacy<=?
                AND kind IN ('episode','fact','experience','insight')""", (candidate, ceiling)).fetchone()
            if (row is not None and (head := current(row["kind"], row["slot"])) is not None
                    and head["id"] == row["id"]):
                found.setdefault(row["id"], row)
        # Interleave semantic candidates with lexical hits before applying the context budget.
        fused = [key for key in vector_ids[:24] if key in found]
        for position, key in enumerate(found):
            if key not in fused:
                fused.insert(min(2 * position, len(fused)), key)
        return [found[key] for key in fused[:48]]

    def export_views(self, *, automatic: bool = False) -> dict[str, Path]:
        from .views import export
        return export(self, automatic=automatic)

    def import_view(self, name: str) -> str:
        from .views import import_file
        return import_file(self, name)

    @staticmethod
    def view_version(items: object) -> str:
        return hashlib.sha256(encode(items).encode()).hexdigest()
