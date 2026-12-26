"""Trusted desktop review. Only Normal records cross the owner window's private pipe."""

import sqlite3
from typing import Any

from . import catalog
from .ledger import Ledger
from .memory import Draft, Memory
from .models import Event, EvidenceRef, MemoryFailure, bounded_text, encode, identifier
from .safety import credential_signal


def _originals(db: sqlite3.Connection, page: dict[str, Any]) -> dict[str, Any]:
    # Filter roles before counting and paging. Confirmation receipts aren't dialogue.
    limit, cursor = catalog._page_args(page, 2)
    search = page.get("search", "")
    where = f"FROM evidence e WHERE {catalog.DIALOGUE} AND e.role='user'"
    values: list[Any] = [0]
    if search:
        where += " AND instr(lower(e.body),lower(?))>0"
        values.append(search)
    total = db.execute("SELECT count(*) " + where, values).fetchone()[0]
    if cursor:
        where += " AND (e.recorded,e.id)<(?,?)"
        values.extend(cursor)
    rows = db.execute(f"""SELECT e.id,e.entry,e.role,e.occurred AS occurred_at,e.recorded,e.privacy,e.body
        {where} ORDER BY e.recorded DESC,e.id DESC LIMIT ?""", [*values, limit + 1]).fetchall()
    items = []
    for row in rows[:limit]:
        item = dict(row)
        body = item.pop("body")
        item.update(kind="evidence", state="evidence", action="assert", text=body[:600], clipped=len(body) > 600)
        if search:
            position = db.execute("SELECT instr(lower(?),lower(?))", (body, search)).fetchone()[0]
            catalog._hit(item, body, position, search)
        items.append(item)
    next_cursor = catalog._pack((items[-1]["recorded"], items[-1]["id"])) if len(rows) > limit else None
    return {"items": items, "total": total, "next_cursor": next_cursor}


def _review(db: sqlite3.Connection, data: dict[str, Any]) -> dict[str, Any]:
    required = {"op", "state", "search"}
    if not required <= data.keys() or data.keys() - required - catalog.PAGE:
        raise MemoryFailure("invalid_request")
    page = {"limit": data.get("limit", 20), "cursor": data.get("cursor")}
    search = bounded_text(data["search"], 480, empty=True).strip()
    if len(search) > 120:
        raise MemoryFailure("invalid_text")
    if search:
        page["search"] = search
    state = data["state"]
    if state == "evidence":
        return _originals(db, page)
    if state == "current":
        page["kind"] = "fact"
    elif state != "pending":
        raise MemoryFailure("invalid_request")
    return catalog.query(db, 0, "memories", state=state, **page)


def _original(db: sqlite3.Connection, key: str) -> dict[str, Any]:
    row = db.execute(f"""SELECT e.id,e.entry,e.role,e.occurred AS occurred_at,e.body AS text,e.privacy
        FROM evidence e WHERE {catalog.DIALOGUE} AND e.id=?""", (0, key)).fetchone()
    if row is None:
        raise MemoryFailure("item_unavailable")
    return dict(row)


def _inspect(db: sqlite3.Connection, key: str) -> dict[str, Any]:
    if catalog.readable_memory(db, 0, key) is None:
        item = _original(db, key)
        partner = Ledger.turn_partner(db, key)
        item.update(kind="evidence", state="evidence", action="assert", clipped=False, sources=[],
                    target=None, partner=_original(db, partner) if partner else None)
    else:
        item = catalog.query(db, 0, "memory_detail", id=key)
        if item["state"] != "pending" and not (item["state"] == "current" and item["kind"] == "fact"):
            raise MemoryFailure("item_unavailable")
        target = catalog.readable_memory(db, 0, item["target"]) if item["target"] else None
        item["target"] = {"id": target["id"], "text": target["body"]} if target else None
        item["partner"] = None
        # A preview can omit a negation or a condition outside the cited span.
        item["sources"] = [{**_original(db, ref["id"]), "start": ref["start"], "end": ref["end"]}
                           for ref in item["sources"]]
    if len(encode(item).encode()) >= 1024 * 1024:
        raise MemoryFailure("response_too_large")
    return item


def _revise(ledger: Ledger, key: str, action: str, text: str) -> dict[str, Any]:
    if action not in ("assert", "change", "correct"):
        raise MemoryFailure("invalid_request")
    bounded_text(text, 4096)
    if credential_signal(text):
        raise MemoryFailure("sensitive_draft")
    memory = Memory(ledger)
    with ledger.transaction(write=True) as db:
        # The same request after a lost response must not add another source or
        # offer an already approved/rejected proposal for a second decision.
        proposal = ledger._fingerprint(db, ["desktop.fact", key, action, text])[:16].hex()
        if db.execute("SELECT 1 FROM memories WHERE id=?", (proposal,)).fetchone():
            prior = catalog.query(db, 0, "memory_detail", id=proposal)
            return {"id": proposal, "state": prior["state"], "created": False}
        if action == "assert":
            source = _original(db, key)
            if source["role"] != "user":
                raise MemoryFailure("item_unavailable")
            slot, target = "desktop." + key, None
            ref = EvidenceRef(key, 0, len(source["text"]), source["text"])
            topic = None
        else:
            fact = catalog.query(db, 0, "memory_detail", id=key)
            if fact["kind"] != "fact" or not fact["current"]:
                raise MemoryFailure("item_unavailable")
            slot, target = fact["slot"], key
            topic = db.execute("SELECT topic FROM memory_topics WHERE memory=?", (key,)).fetchone()[0]
            origin, _, _ = ledger._capture(db, None, "@review", Event("facts", proposal, "user", text), idle=None)
            ref = EvidenceRef(origin, 0, len(text), text)
        draft = Draft("fact", slot, text, (ref,), action=action, target=target, topic=topic)
        memory._propose(db, draft, draft_id=proposal)
        return {"id": proposal, "state": "pending", "created": True}


def review_command(ledger: Ledger, data: dict[str, Any]) -> dict[str, Any]:
    op = data.get("op")
    if op == "review":
        with ledger.transaction() as db:
            return _review(db, data)
    if "id" not in data:
        raise MemoryFailure("invalid_request")
    key = identifier(data["id"])
    if op == "inspect" and set(data) == {"op", "id"}:
        with ledger.transaction() as db:
            return _inspect(db, key)
    if op == "decide" and set(data) == {"op", "id", "accept"}:
        Memory(ledger).owner_decide(key, accept=data["accept"], ceiling=0)
        return {"id": key, "accepted": data["accept"]}
    if op == "revise" and set(data) == {"op", "id", "action", "text"}:
        return _revise(ledger, key, data["action"], data["text"])
    if op == "withdraw" and set(data) == {"op", "id", "partner"}:
        partner = data["partner"]
        with ledger.transaction(write=True) as db:
            _original(db, key)
            if partner is not None:
                if ledger.turn_partner(db, key) != identifier(partner):
                    raise MemoryFailure("item_unavailable")
                ledger._suppress(db, partner)
            ledger._suppress(db, key)
        return {"id": key, "hidden": 2 if partner is not None else 1}
    raise MemoryFailure("invalid_request")
