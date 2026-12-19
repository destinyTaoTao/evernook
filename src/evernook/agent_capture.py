"""Completed text turns from explicit, local host hooks. No transcript access."""

from collections.abc import Iterator
from contextlib import closing, contextmanager
from datetime import datetime
import hashlib
import json
from pathlib import Path
import sqlite3
import time
from typing import Any

from nacl.exceptions import CryptoError
from nacl.secret import SecretBox

from .ledger import LIMIT
from .models import MemoryFailure, bounded_text, encode, identifier
from .platform.paths import external, prepare_database, verify_private_directory
from .safety import credential_signal
from .service import Client


def _text(value: str) -> str:
    text = bounded_text(value, LIMIT)
    if credential_signal(text):
        raise MemoryFailure("sensitive_turn")
    return text


class Agent:
    def __init__(self, folder: Path):
        folder = external(folder)
        self.path = folder / "outbox.sqlite3"
        files = [folder / name for name in ("profile.json", "capture.json", "recall.token", "capture.token",
                                            "outbox.sqlite3", "outbox.sqlite3-journal")]
        verify_private_directory(folder, extra_files=tuple(files))
        profile = json.loads(files[0].read_bytes())
        if not isinstance(profile, dict) or not isinstance(profile.get("host"), str) or "port" not in profile:
            raise MemoryFailure("invalid_agent_profile")
        self.host: str = profile["host"]
        self.port: int = profile["port"]
        self.reader = Client(self.port, files[2].read_text(encoding="ascii"), timeout=3)
        self.capture = "off"
        self.writer: Client | None = None
        if files[1].is_file():
            settings = json.loads(files[1].read_bytes())
            if not isinstance(settings, dict) or settings.get("privacy") not in ("normal", "private"):
                raise MemoryFailure("invalid_privacy")
            self.capture = settings["privacy"]
            token = files[3].read_text(encoding="ascii")
            if not 32 <= len(token) <= 64:
                raise MemoryFailure("invalid_agent_profile")
            self.writer = Client(self.port, token, timeout=3)
            # The high-entropy pairing stays in its own owner-only file.
            key = hashlib.blake2b(b"evernook/agent-outbox/v1", key=token.encode(), digest_size=SecretBox.KEY_SIZE)
            self.box = SecretBox(key.digest())

    @contextmanager
    def _queue(self) -> Iterator[sqlite3.Connection]:
        if not self.writer:
            raise MemoryFailure("capture_not_enabled")
        path = prepare_database(self.path, existing_ok=True)
        with closing(sqlite3.connect(path, timeout=2)) as db, db:
            db.execute("PRAGMA secure_delete=ON")
            db.execute("""CREATE TABLE IF NOT EXISTS turns(
                        id TEXT PRIMARY KEY, body BLOB NOT NULL, ready INTEGER NOT NULL, staged INTEGER NOT NULL)""")
            yield db

    def status(self) -> dict[str, Any]:
        result: dict[str, Any] = {"host": self.host, "capture": self.capture, "port": self.port,
                                  "pending": 0, "ready": 0, "writer": "off"}
        if self.writer:
            with self._queue() as db:
                for ready, count in db.execute("SELECT ready,count(*) FROM turns GROUP BY ready"):
                    result["ready" if ready else "pending"] = count
            try:
                self.writer.call("capture.receipt", session="agent-check", source="probe")
                result["writer"] = "ok"
            except MemoryFailure as exc:
                result["writer"] = str(exc)
        try:
            self.reader.call("memory_map", budget=512)
            result["recall"] = "ok"
        except MemoryFailure as exc:
            result["recall"] = str(exc)
        return result

    @staticmethod
    def _key(turn: dict[str, Any]) -> str:
        return hashlib.sha256(encode([turn["session"], turn["turn"]]).encode()).hexdigest()

    def _open(self, key: str, encrypted: bytes) -> dict[str, Any]:
        try:
            item: dict[str, Any] = json.loads(self.box.decrypt(encrypted))
            if self._key(item) != key or item["privacy"] != int(self.capture == "private"):
                raise MemoryFailure("invalid_outbox")
        except (CryptoError, KeyError, TypeError, ValueError):
            raise MemoryFailure("invalid_outbox") from None
        return item

    def _insert(self, db: sqlite3.Connection, key: str, turn: dict[str, Any]) -> bytes:
        if db.execute("SELECT count(*) FROM turns").fetchone()[0] >= 256:
            raise MemoryFailure("outbox_full")
        encrypted = self.box.encrypt(encode(turn).encode())
        db.execute("INSERT INTO turns VALUES (?,?,?,?)", (key, encrypted, int("assistant" in turn), int(time.time())))
        return encrypted

    def submit(self, data: dict[str, Any]) -> dict[str, Any]:
        if set(data) != {"session", "turn", "user", "assistant"}:
            raise MemoryFailure("invalid_request")
        turn = {"session": identifier(data["session"]), "turn": identifier(data["turn"]),
                "user": _text(data["user"]), "assistant": _text(data["assistant"]),
                "privacy": int(self.capture == "private")}
        key = self._key(turn)
        with self._queue() as db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute("SELECT body FROM turns WHERE id=?", (key,)).fetchone()
            if row:
                encrypted = row[0]
                saved = self._open(key, encrypted)
                saved.pop("queued_at", None)
                if saved != turn:
                    raise MemoryFailure("source_conflict")
            else:
                turn["queued_at"] = datetime.now().astimezone().isoformat()
                encrypted = self._insert(db, key, turn)
        return self._deliver(key, encrypted)

    def flush(self) -> dict[str, int]:
        with self._queue() as db:
            keys = [row[0] for row in db.execute("SELECT id FROM turns WHERE ready=1 ORDER BY rowid")]
        counts = {"delivered": 0, "source_deleted": 0, "source_conflict": 0}
        damaged = False
        for key in keys:
            with self._queue() as db:
                row = db.execute("SELECT body FROM turns WHERE id=? AND ready=1", (key,)).fetchone()
            if row:
                try:
                    self._deliver(key, row[0])
                    counts["delivered"] += 1
                except MemoryFailure as exc:
                    if str(exc) == "invalid_outbox":
                        damaged = True
                        continue
                    if str(exc) not in ("source_conflict", "source_deleted"):
                        raise
                    counts[str(exc)] += 1
        if damaged:
            raise MemoryFailure("invalid_outbox")
        return counts

    def hook(self, data: dict[str, Any]) -> dict[str, Any]:
        if self.host not in ("codex", "claude"):
            raise MemoryFailure("unsupported_hook")
        name = data.get("hook_event_name")
        if name not in ("UserPromptSubmit", "Stop", "StopFailure", "Interrupt") or data.get("agent_id"):
            return {}
        field = "turn_id" if self.host == "codex" else "prompt_id"
        turn = {"session": identifier(data.get("session_id", "")), "turn": identifier(data.get(field, "")),
                "privacy": int(self.capture == "private")}
        key = self._key(turn)
        with self._queue() as db:
            db.execute("BEGIN IMMEDIATE")
            # Only abandoned, incomplete prompts expire. Completed turns survive an outage.
            now = int(time.time())
            db.execute("DELETE FROM turns WHERE ready=0 AND staged<?", (now - 86400,))
            row = db.execute("SELECT body,ready FROM turns WHERE id=?", (key,)).fetchone()
            try:
                if name == "UserPromptSubmit":
                    turn["user"] = _text(data.get("prompt", ""))
                    if row:
                        if self._open(key, row[0])["user"] != turn["user"]:
                            raise MemoryFailure("source_conflict")
                    else:
                        self._insert(db, key, turn)
                    return {}
                if not row:
                    return {}
                if name != "Stop" or not data.get("last_assistant_message") or data.get("stop_hook_active"):
                    db.execute("DELETE FROM turns WHERE id=? AND ready=0", (key,))
                    return {}
                turn = self._open(key, row[0])
                reply = _text(data["last_assistant_message"])
            except MemoryFailure:
                # A rejected event must not leave an older prompt eligible for a later reply.
                db.execute("DELETE FROM turns WHERE id=? AND ready=0", (key,))
                db.commit()
                raise
            if row[1] and turn["assistant"] != reply:
                raise MemoryFailure("source_conflict")
            turn["assistant"] = reply
            turn.setdefault("queued_at", datetime.now().astimezone().isoformat())
            encrypted = self.box.encrypt(encode(turn).encode())
            db.execute("UPDATE turns SET body=?,ready=1 WHERE id=?", (encrypted, key))
        self._deliver(key, encrypted)
        return {}

    def _deliver(self, key: str, encrypted: bytes) -> dict[str, Any]:
        if not self.writer:
            raise MemoryFailure("capture_not_enabled")
        payload = self._open(key, encrypted)
        try:
            result = self.writer.call("capture.turn", **payload)
            if not isinstance(result, dict) or not isinstance(result.get("ids"), dict):
                raise MemoryFailure("invalid_response")
        except MemoryFailure as exc:
            if str(exc) not in ("source_conflict", "source_deleted"):
                raise MemoryFailure("turn_queued:" + str(exc)) from None
            self._remove(key, encrypted)
            raise
        self._remove(key, encrypted)
        return result

    def _remove(self, key: str, encrypted: bytes) -> None:
        with self._queue() as db:
            db.execute("DELETE FROM turns WHERE id=? AND body=?", (key, encrypted))
