"""SQLite authority for evidence, capture identity and the single sealed vault."""

from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import asdict
import hashlib
import hmac
from importlib.resources import files
import json
from pathlib import Path
import re
import secrets
import sqlite3
from typing import Any
from uuid import uuid4

from . import changes, topics
from .lexical import index_terms
from .models import Event, MemoryFailure, Privacy, bounded_text, capture_time, encode, identifier, timestamp
from .platform.paths import external, prepare_database, provision_private_directory, verify_private_directory
from .safety import credential_signal, stream_safe_prefix
from .wire import shared_key

LIMIT = 64 * 1024
SCOPES = frozenset({"capture", "recall", "private", "confirm", "private_confirm", "browse", "browse_jobs"})
DATABASE = "evernook.sqlite3"


class Ledger:
    def __init__(self, root: Path):
        self.root = external(root)
        self.path = self.root / DATABASE
        if not self.path.is_file():
            raise MemoryFailure("unsupported_layout")
        verify_private_directory(self.root, extra_files=(self.path,))
        with self.transaction() as db:
            try:
                row = db.execute("SELECT identity FROM ledger").fetchone()
                if (db.execute("PRAGMA user_version").fetchone()[0] != 1
                        or db.execute("PRAGMA application_id").fetchone()[0] != 0x45564e4b or row is None):
                    raise MemoryFailure("unsupported_layout")
                self.identity = str(row[0])
                catalog_ready = db.execute("""SELECT count(*) FROM sqlite_master WHERE name IN
                    ('catalog_generation','catalog_memory_order')""").fetchone()[0] == 2
                topics_ready = db.execute("""SELECT count(*) FROM sqlite_master WHERE name IN
                    ('memory_topics','evidence_clock')""").fetchone()[0] == 2
            except sqlite3.DatabaseError:
                raise MemoryFailure("unsupported_layout") from None
        if not catalog_ready or not topics_ready:
            with self.transaction(write=True) as db:
                changes.install(db)
                topics.install(db)
                db.execute("""CREATE TABLE IF NOT EXISTS evidence_clock(
                    evidence TEXT PRIMARY KEY REFERENCES evidence(id) ON DELETE CASCADE, local_at TEXT NOT NULL)""")

    def ensure_tables(self, tables: dict[str, str], *, indexes: dict[str, str] | None = None) -> None:
        indexes = indexes or {}
        with self.transaction() as db:
            present = {row[0] for row in db.execute("SELECT name FROM sqlite_master WHERE type IN ('table','index')")}
        if tables.keys() - present or indexes.keys() - present:
            with self.transaction(write=True) as db:
                for objects in (tables, indexes):
                    for name in sorted(objects.keys() - present):
                        db.execute(objects[name])

    @classmethod
    def create(cls, root: Path) -> "Ledger":
        root = external(root)
        provision_private_directory(root)
        db = sqlite3.connect(prepare_database(root / DATABASE))
        try:
            db.execute("PRAGMA journal_mode=WAL")
            db.executescript(files("evernook").joinpath("schema.sql").read_text(encoding="utf-8"))
            db.execute("INSERT INTO ledger VALUES (?,?)", (uuid4().hex, secrets.token_bytes(32)))
            db.commit()
        finally:
            db.close()
        return cls(root)

    @contextmanager
    def transaction(self, *, write: bool = False, defer_write: bool = False) -> Iterator[sqlite3.Connection]:
        """Use deferred locking for a writer that can discard and replay a read snapshot."""
        # rw mode refuses a missing file rather than silently switching to an empty ledger.
        db = sqlite3.connect(self.path.as_uri() + "?mode=rw", uri=True, timeout=5, isolation_level=None)
        db.row_factory = sqlite3.Row
        try:
            db.execute("PRAGMA foreign_keys=ON")
            db.execute("PRAGMA secure_delete=ON")
            if write:
                db.execute("PRAGMA synchronous=FULL")
            db.execute("BEGIN IMMEDIATE" if write and not defer_write else "BEGIN")
            yield db
            db.commit()
        finally:
            db.close()

    def pair(self, entry: str, scopes: set[str]) -> str:
        with self.transaction(write=True) as db:
            return self._pair(db, entry, scopes)

    def _pair(self, db: sqlite3.Connection, entry: str, scopes: set[str]) -> str:
        identifier(entry)
        if not scopes or not scopes <= SCOPES:
            raise MemoryFailure("invalid_scopes")
        if "private" in scopes and not scopes & {"recall", "browse"}:
            raise MemoryFailure("invalid_scopes")
        if "browse_jobs" in scopes and "browse" not in scopes:
            raise MemoryFailure("invalid_scopes")
        if "browse" in scopes and not scopes <= {"browse", "private", "browse_jobs"}:
            raise MemoryFailure("invalid_scopes")
        if scopes & {"confirm", "private_confirm"} and scopes not in ({"confirm"}, {"private_confirm"}):
            raise MemoryFailure("confirmation_identity_required")
        if scopes == {"private_confirm"}:
            scopes = {"confirm", "private_confirm"}
        token = secrets.token_urlsafe(32)
        db.execute("INSERT INTO clients VALUES (?,?,?,?) ON CONFLICT(entry) DO UPDATE SET "
                   "token_hash=excluded.token_hash, scopes=excluded.scopes, rpc_key=excluded.rpc_key",
                   (self._token_hash(token), entry, encode(sorted(scopes)), shared_key(token)))
        return token

    @staticmethod
    def _token_hash(token: str) -> bytes:
        return hashlib.sha256(bounded_text(token, 128).encode()).digest()

    def authorize(self, db: sqlite3.Connection, token: str, scope: str) -> tuple[str, frozenset[str]]:
        record = db.execute("SELECT entry,scopes FROM clients WHERE token_hash=?", (self._token_hash(token),)).fetchone()
        scopes = frozenset(json.loads(record["scopes"])) if record else frozenset()
        if scope not in scopes:
            raise MemoryFailure("permission_denied")
        return str(record["entry"]), scopes

    @staticmethod
    def _fingerprint(db: sqlite3.Connection, value: object) -> bytes:
        key = db.execute("SELECT fingerprint_key FROM ledger").fetchone()[0]
        return hmac.digest(key, encode(value).encode(), "sha256")

    def capture(self, token: str, event: Event) -> str:
        return self.capture_result(token, event)[0]

    def capture_result(self, token: str, event: Event) -> tuple[str, bool, bool]:
        """Return the ID, whether this write inserted it, and its visible Normal status."""
        with self.transaction(write=True) as db:
            entry, _ = self.authorize(db, token, "capture")
            return self._capture(db, token, entry, event)

    def capture_turn(self, token: str, *, session: str, turn: str, user: str, assistant: str,
                     privacy: int = 0, branch: str = "main", queued_at: str | None = None) -> dict[str, Any]:
        """Commit both sides of a completed host turn or neither. No tool or approval events."""
        if type(privacy) is not int or privacy not in (0, 1):
            raise MemoryFailure("invalid_privacy")
        key = hashlib.sha256(identifier(turn).encode()).hexdigest()
        events = [Event(session, f"turn.{key}.{role}", role, bounded_text(text, LIMIT),
                        privacy=Privacy(privacy), branch=branch)
                  for role, text in (("user", user), ("assistant", assistant))]
        if any(credential_signal(event.text) for event in events):
            raise MemoryFailure("sensitive_turn")
        with self.transaction(write=True) as db:
            entry, _ = self.authorize(db, token, "capture")
            results = [self._capture(db, token, entry, event, queued_at=queued_at,
                                     idle=False if event.role == "assistant" else None) for event in events]
            if results[0][1] != results[1][1]:
                raise MemoryFailure("source_conflict")
        return {"ids": {"user": results[0][0], "assistant": results[1][0]}, "created": results[0][1]}

    def _capture(self, db: sqlite3.Connection, token: str | None, entry: str, event: Event, *,
                 queued_at: str | None = None, idle: bool | None = True) -> tuple[str, bool, bool]:
        identifier(event.session)
        identifier(event.branch)
        identifier(event.source)
        text = bounded_text(event.text, LIMIT)
        if event.role not in {"user", "assistant", "tool"} or type(event.privacy) is not Privacy or type(event.stream) is not bool:
            raise MemoryFailure("invalid_event")
        occurred, local_at = capture_time(event.occurred_at)
        privacy = Privacy.SECRET if credential_signal(text) else event.privacy
        if event.proposal is not None:
            identifier(event.proposal)
            if event.role != "user" or type(event.approve) is not bool or privacy == Privacy.SECRET:
                raise MemoryFailure("invalid_confirmation")
        elif event.approve is not None:
            raise MemoryFailure("invalid_confirmation")
        source = (entry, event.session, event.branch, event.source)
        if db.execute("SELECT 1 FROM purged_sources WHERE entry=? AND session=? AND branch=? AND source=?", source).fetchone():
            raise MemoryFailure("source_deleted")
        details = {**asdict(event), "occurred_at": occurred, "privacy": int(privacy)}
        # Queue time is transport metadata. A repeated submission keeps the first
        # timestamp and must match the same immutable source and content.
        if queued_at is not None:
            occurred, local_at = capture_time(queued_at)
        if privacy == Privacy.SECRET:
            if token is None:
                raise MemoryFailure("sensitive_note")
            # The ledger stores a token verifier, never the key used to test guesses for a secret receipt.
            fingerprint = hmac.digest(token.encode(), b"evernook secret receipt\0" + encode(details).encode(), "sha256")
        else:
            fingerprint = self._fingerprint(db, details)
        earlier = db.execute("SELECT id,fingerprint,hidden FROM evidence WHERE entry=? AND session=? AND branch=? AND source=?",
                             source).fetchone()
        if earlier:
            if not hmac.compare_digest(earlier["fingerprint"], fingerprint):
                raise MemoryFailure("source_conflict")
            return str(earlier["id"]), False, privacy == Privacy.NORMAL and not earlier["hidden"]
        chunks = db.execute("SELECT body,finished FROM stream_chunks WHERE entry=? AND session=? AND branch=? "
                            "AND source=? ORDER BY part", source).fetchall()
        if chunks or event.stream:
            if (not event.stream or not chunks or not chunks[-1]["finished"] or privacy != Privacy.NORMAL
                    or event.role != "assistant" or "".join(row["body"] for row in chunks) != text):
                raise MemoryFailure("stream_conflict")
        event_id, now = uuid4().hex, timestamp()
        db.execute("INSERT INTO evidence VALUES (?,?,?,?,?,?,?,?,?,?,?,0)",
                   (event_id, *source, event.role, occurred or now, now, int(privacy),
                    None if privacy == Privacy.SECRET else text, fingerprint))
        if privacy == Privacy.SECRET:
            from .vault import seal
            seal(db, event_id, text)
        elif event.proposal is not None:
            db.execute("INSERT INTO approval_intents VALUES (?,?,?)",
                       (event_id, event.proposal, int(bool(event.approve))))
        else:
            if local_at is not None:
                db.execute("INSERT INTO evidence_clock VALUES (?,?)", (event_id, local_at))
            db.execute("INSERT INTO original_search VALUES (?,?)", (event_id, index_terms(text)))
            if idle is not None:
                from .meditation import schedule_micro
                schedule_micro(db, entry, event.session, event.branch, now, idle=idle)
        return event_id, True, privacy == Privacy.NORMAL

    def append_stream(self, token: str, session: str, source: str, part: int, text: str, *,
                      carry: str = "", final: bool = True, branch: str = "main") -> str:
        identifier(session)
        identifier(source)
        identifier(branch)
        bounded_text(text, LIMIT, empty=True)
        bounded_text(carry, LIMIT, empty=True)
        if type(part) is not int or not 0 <= part < 1024 or type(final) is not bool:
            raise MemoryFailure("invalid_stream_part")
        combined = bounded_text(carry + text, LIMIT, empty=True)
        with self.transaction(write=True) as db:
            entry, _ = self.authorize(db, token, "capture")
            key = (entry, session, branch, source)
            if db.execute("SELECT 1 FROM purged_sources WHERE entry=? AND session=? AND branch=? AND source=?", key).fetchone():
                raise MemoryFailure("source_deleted")
            fingerprint = self._fingerprint(db, [carry, text, final])
            old = db.execute("SELECT body,fingerprint FROM stream_chunks WHERE entry=? AND session=? AND branch=? AND source=? AND part=?",
                             (*key, part)).fetchone()
            if old:
                if not hmac.compare_digest(old["fingerprint"], fingerprint):
                    raise MemoryFailure("source_conflict")
                return str(old["body"])
            if db.execute("SELECT 1 FROM evidence WHERE entry=? AND session=? AND branch=? AND source=?", key).fetchone():
                raise MemoryFailure("stream_conflict")
            previous = db.execute("SELECT part,finished,hold FROM stream_chunks WHERE entry=? AND session=? AND branch=? "
                                  "AND source=? ORDER BY part DESC LIMIT 1", key).fetchone()
            if previous is None:
                if part or carry:
                    raise MemoryFailure("stream_order")
            elif previous["finished"] or previous["part"] + 1 != part or not hmac.compare_digest(
                    previous["hold"], self._fingerprint(db, carry)):
                raise MemoryFailure("stream_order")
            if credential_signal(combined):
                raise MemoryFailure("secret_stream_rejected")
            cut = stream_safe_prefix(combined, complete=final)
            released, held = combined[:cut], combined[cut:]
            size = db.execute("SELECT coalesce(sum(length(CAST(body AS BLOB))),0) FROM stream_chunks "
                              "WHERE entry=? AND session=? AND branch=? AND source=?", key).fetchone()[0]
            if size + len(combined.encode()) > LIMIT:
                raise MemoryFailure("invalid_text")
            db.execute("INSERT INTO stream_chunks VALUES (?,?,?,?,?,?,?,?,?)",
                       (*key, part, released, fingerprint, self._fingerprint(db, held), int(final)))
            return released

    def read_stream(self, token: str, session: str, source: str, *, branch: str = "main") -> list[str]:
        with self.transaction() as db:
            entry, _ = self.authorize(db, token, "capture")
            key = (entry, identifier(session), identifier(branch), identifier(source))
            if db.execute("SELECT 1 FROM evidence WHERE entry=? AND session=? AND branch=? AND source=? AND hidden=1",
                          key).fetchone():
                raise MemoryFailure("not_found")
            return [str(row[0]) for row in db.execute("SELECT body FROM stream_chunks WHERE entry=? AND session=? "
                    "AND branch=? AND source=? ORDER BY part", key)]

    def capture_receipt(self, token: str, session: str, source: str, *, branch: str = "main") -> dict[str, str] | None:
        with self.transaction() as db:
            entry, _ = self.authorize(db, token, "capture")
            key = (entry, identifier(session), identifier(branch), identifier(source))
            row = db.execute("SELECT id,hidden FROM evidence WHERE entry=? AND session=? AND branch=? AND source=?",
                             key).fetchone()
            if row is not None and row["hidden"]:
                raise MemoryFailure("not_found")
            if row is None and db.execute("SELECT 1 FROM purged_sources WHERE entry=? AND session=? AND branch=? AND source=?",
                                          key).fetchone():
                raise MemoryFailure("source_deleted")
            return {"id": str(row["id"])} if row is not None else None

    def read(self, token: str, evidence: str) -> dict[str, Any]:
        with self.transaction() as db:
            _, scopes = self.authorize(db, token, "recall")
            row = db.execute("SELECT id,entry,session,branch,source,role,occurred,recorded,privacy,body AS text "
                             "FROM evidence WHERE id=? AND hidden=0 AND privacy<=?",
                             (identifier(evidence), int("private" in scopes))).fetchone()
            if row is None:
                raise MemoryFailure("not_found")
            return dict(row)

    def pin(self, token: str, evidence: str) -> None:
        with self.transaction(write=True) as db:
            entry, _ = self.authorize(db, token, "capture")
            if not db.execute("""SELECT 1 FROM evidence WHERE id=? AND entry=? AND role='user' AND hidden=0 AND privacy<2
                              AND NOT EXISTS (SELECT 1 FROM approval_intents WHERE approval_intents.evidence=evidence.id)""",
                              (identifier(evidence), entry)).fetchone():
                raise MemoryFailure("not_found")
            db.execute("INSERT OR IGNORE INTO pins VALUES (?)", (evidence,))

    @staticmethod
    def turn_partner_source(source: str, role: str) -> str | None:
        """Map a capture.turn source to its opposite role, with exact format validation."""
        match = re.fullmatch(r"(turn\.[a-f0-9]{64}\.)(user|assistant)", source)
        if not match or match[2] != role:
            return None
        return match[1] + ("user" if role == "assistant" else "assistant")

    @staticmethod
    def turn_partner(db: sqlite3.Connection, evidence: str, *, include_hidden: bool = False) -> str | None:
        """Match capture.turn's exact source names, never adjacent messages."""
        row = db.execute("""SELECT entry,session,branch,source,role,privacy FROM evidence e
            WHERE id=? AND hidden=0 AND privacy<2 AND NOT EXISTS
            (SELECT 1 FROM approval_intents WHERE evidence=e.id)""", (identifier(evidence),)).fetchone()
        if row is None or not (source := Ledger.turn_partner_source(row["source"], row["role"])):
            return None
        role = "user" if row["role"] == "assistant" else "assistant"
        other = db.execute("""SELECT id FROM evidence e
            WHERE entry=? AND session=? AND branch=? AND source=? AND role=? AND privacy=? AND (hidden=0 OR ?)
            AND NOT EXISTS (SELECT 1 FROM approval_intents WHERE evidence=e.id)""",
            (row["entry"], row["session"], row["branch"], source, role, row["privacy"], include_hidden)).fetchone()
        return str(other["id"]) if other else None

    def hide_turn(self, evidence: str, partner: str) -> None:
        """Only hide the exact pair reviewed by the local owner, or neither."""
        with self.transaction(write=True) as db:
            if self.turn_partner(db, evidence) != identifier(partner):
                raise MemoryFailure("item_unavailable")
            for key in (evidence, partner):
                self._suppress(db, key)

    @staticmethod
    def _suppress(db: sqlite3.Connection, evidence: str) -> None:
        db.execute("INSERT INTO controls VALUES (?,?,?,?)", (uuid4().hex, "hide", evidence, timestamp()))
        db.execute("DELETE FROM original_search WHERE id=?", (evidence,))
        db.execute("UPDATE evidence SET hidden=1 WHERE id=?", (evidence,))

    def hide(self, evidence: str, *, purge: bool = False) -> None:
        """Trusted local operation. External copies are governed by their owners."""
        with self.transaction(write=True) as db:
            row = db.execute("SELECT entry,session,branch,source FROM evidence WHERE id=?", (identifier(evidence),)).fetchone()
            if row is None:
                raise MemoryFailure("not_found")
            if purge:
                db.execute("INSERT INTO controls VALUES (?,?,?,?)", (uuid4().hex, "purge", evidence, timestamp()))
                db.execute("DELETE FROM original_search WHERE id=?", (evidence,))
                # Older ledger-only installations may never have opened the derived memory layer.
                linked_actions = ("UNION SELECT d.item FROM action_facts d JOIN affected a ON d.fact=a.id"
                                  if db.execute("SELECT 1 FROM sqlite_master WHERE name='action_facts'").fetchone()
                                  else "")
                affected = f"""WITH RECURSIVE affected(id) AS (
                SELECT memory FROM refs WHERE evidence=?
                UNION SELECT memory FROM memory_basis WHERE evidence=?
                UNION SELECT id FROM memories WHERE approval=?
                UNION SELECT m.id FROM memories m JOIN affected a ON m.target=a.id
                {linked_actions}
            ) """
                # A desktop revision's newly written source belongs to that exact
                # proposal. Without its controlling reference it would become an
                # ordinary search hit, even after rejection. Keep the raw record.
                drafts = db.execute(affected + """SELECT DISTINCT e.id FROM affected a
                    JOIN memories m ON m.id=a.id JOIN refs r ON r.memory=m.id JOIN evidence e ON e.id=r.evidence
                    WHERE m.kind='fact' AND m.action IN ('change','correct') AND m.target IS NOT NULL
                    AND e.entry='@review' AND e.session='facts' AND e.branch='main' AND e.source=m.id
                    AND e.role='user' AND e.privacy=0 AND e.hidden=0 AND e.id<>?""",
                    (evidence, evidence, evidence, evidence)).fetchall()
                for draft in drafts:
                    self._suppress(db, draft["id"])
                db.execute(affected + """INSERT INTO fact_blocks
                    SELECT m.slot,m.valid,m.decided,m.seq FROM memories m JOIN affected a ON a.id=m.id
                    WHERE m.kind='fact' AND m.state='active'""", (evidence, evidence, evidence))
                db.execute(affected + """INSERT INTO memory_blocks
                    SELECT m.kind,m.slot,m.seq FROM memories m JOIN affected a ON a.id=m.id
                    WHERE m.state='active' AND m.seq=(SELECT max(seq) FROM memories
                      WHERE kind=m.kind AND slot=m.slot AND state='active')
                    ON CONFLICT(kind,slot) DO UPDATE SET cutoff=max(cutoff,excluded.cutoff)""", (evidence, evidence, evidence))
                db.execute("INSERT INTO purged_sources VALUES (?,?,?,?)", tuple(row))
                db.execute("DELETE FROM stream_chunks WHERE entry=? AND session=? AND branch=? AND source=?", tuple(row))
                db.execute(affected + "DELETE FROM memory_search WHERE id IN (SELECT id FROM affected)",
                           (evidence, evidence, evidence))
                db.execute(affected + "DELETE FROM memories WHERE id IN (SELECT id FROM affected)",
                           (evidence, evidence, evidence))
                db.execute("DELETE FROM evidence WHERE id=?", (evidence,))
                # Derived files share the ledger's purge lock with index publication.
                for candidate in self.root.glob("ann-*.usearch"):
                    if re.fullmatch(r"ann-[0-9a-f]{64}\.usearch", candidate.name):
                        candidate.unlink()
            else:
                self._suppress(db, evidence)

    def init_vault(self, passphrase: str) -> None:
        from .vault import initialize
        with self.transaction(write=True) as db:
            initialize(db, passphrase)

    def reveal(self, evidence: str, passphrase: str) -> str:
        from .vault import reveal
        with self.transaction() as db:
            return reveal(db, identifier(evidence), passphrase)
