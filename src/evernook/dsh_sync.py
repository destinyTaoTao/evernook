"""Read one explicitly selected dsh v4 conversation through its durable log."""

from collections.abc import Iterator
from compression import zstd
from datetime import UTC, datetime
import json
import os
from pathlib import Path
import time
from typing import Any, BinaryIO

from .ledger import LIMIT
from .models import Event, MemoryFailure, Privacy, bounded_text, identifier
from .service import Client

MAX_BATCH = 16 * 1024 * 1024


def _chunks(stream: BinaryIO, path: Path, follow: bool) -> Iterator[bytes]:
    while True:
        if chunk := stream.read(65536):
            yield chunk
        elif not follow:
            return
        else:
            stat = path.stat()
            if stat.st_size < stream.tell() or not os.path.samestat(stat, os.fstat(stream.fileno())):
                raise MemoryFailure("dsh_log_replaced")
            time.sleep(0.5)


def _lines(chunks: Iterator[bytes], compressed: bool) -> Iterator[bytes]:
    pending = bytearray()
    decoder: zstd.ZstdDecompressor | None = None
    for chunk in chunks:
        if compressed:
            while chunk:
                if decoder is None:
                    decoder = zstd.ZstdDecompressor(options={zstd.DecompressionParameter.window_log_max: 24})
                pending.extend(decoder.decompress(chunk, MAX_BATCH + 1 - len(pending)))
                if len(pending) > MAX_BATCH:
                    raise MemoryFailure("dsh_batch_too_large")
                if not decoder.eof:
                    break
                # dsh writes complete newline-terminated batches in individually checksummed frames.
                if not pending.endswith(b"\n"):
                    raise MemoryFailure("invalid_dsh_batch")
                yield from bytes(pending[:-1]).split(b"\n")
                chunk = decoder.unused_data
                pending.clear()
                decoder = None
        else:
            pending.extend(chunk)
            start = 0
            while (end := pending.find(b"\n", start)) >= 0:
                if end - start > MAX_BATCH:
                    raise MemoryFailure("dsh_batch_too_large")
                yield bytes(pending[start:end])
                start = end + 1
            del pending[:start]
            if len(pending) > MAX_BATCH:
                raise MemoryFailure("dsh_batch_too_large")
    if pending or decoder is not None:
        raise MemoryFailure("dsh_log_incomplete")


def _record(line: bytes) -> dict[str, Any]:
    value = json.loads(line)
    if not isinstance(value, dict):
        raise MemoryFailure("invalid_dsh_record")
    return value


def _message(row: dict[str, Any], session: str, role: str, privacy: Privacy) -> Event | None:
    data = row["data"]
    message = data if role == "user" else data.get("message")
    if not isinstance(message, dict) or message.get("role") != role or row.get("surfaceOp") != "append":
        return None
    source = message.get("source")
    if not isinstance(source, dict) or source.get("kind") != ("user" if role == "user" else "model"):
        return None
    blocks = message.get("content")
    if not isinstance(blocks, list) or not all(isinstance(block, dict) for block in blocks):
        raise MemoryFailure("invalid_dsh_message")
    allowed = ("text",) if role == "user" else ("text", "reasoning")
    if data.get("interrupted") or any(block.get("type") not in allowed for block in blocks):
        return None
    text = "".join(block["text"] for block in blocks if block.get("type") == "text")
    if not text.strip():
        return None
    occurred = row.get("time")
    if type(occurred) is not int or occurred < 0:
        raise MemoryFailure("invalid_dsh_time")
    at = datetime.fromtimestamp(occurred / 1000, UTC).isoformat(timespec="milliseconds")
    return Event(session, f"dsh-{row['seq']}", role, bounded_text(text, LIMIT), at, privacy)


def _completed_turns(lines: Iterator[bytes], privacy: Privacy) -> Iterator[list[Event]]:
    first = next(lines, b"")
    if not first:
        raise MemoryFailure("dsh_header_required")
    header = _record(first)
    if (header.get("type") != "session" or header.get("version") != 4 or header.get("isSeeded") is not False
            or "parentSession" in header or "origin" in header or header.get("delegationDepth") != 0):
        raise MemoryFailure("unsupported_dsh_session")
    session = identifier(header.get("id", ""))
    turn: int | None = None
    users: list[Event] = []
    answer: Event | None = None
    for seq, line in enumerate(lines):
        row = _record(line)
        kind, data = row.get("type"), row.get("data")
        if type(row.get("seq")) is not int or row["seq"] != seq or not isinstance(kind, str):
            raise MemoryFailure("invalid_dsh_sequence")
        if kind in {"tool/call", "tool/result"}:
            answer = None
        if kind not in {"turn/start", "turn/end", "user/message", "assistant/message"}:
            continue
        if not isinstance(data, dict):
            raise MemoryFailure("invalid_dsh_record")
        if kind == "turn/start":
            if turn is not None or type(data.get("turn")) is not int:
                raise MemoryFailure("invalid_dsh_turn")
            turn = data["turn"]
            users, answer = [], None
        elif kind == "turn/end":
            if turn is None or data.get("turn") != turn or not isinstance(data.get("reason"), dict):
                raise MemoryFailure("invalid_dsh_turn")
            if data["reason"].get("kind") == "completed" and users:
                yield users + ([answer] if answer else [])
            turn = None
            users, answer = [], None
        elif turn is not None and kind == "user/message":
            if user := _message(row, session, "user", privacy):
                if len(users) >= 64:
                    raise MemoryFailure("dsh_turn_too_large")
                users.append(user)
        elif turn is not None and kind == "assistant/message" and data.get("turn") == turn:
            answer = _message(row, session, "assistant", privacy)


def sync_session(client: Client, path: Path, privacy: Privacy, *, follow: bool = False) -> dict[str, int]:
    turns = 0
    with path.open("rb") as stream:
        lines = _lines(_chunks(stream, path, follow), path.suffix == ".zstd")
        try:
            for events in _completed_turns(lines, privacy):
                for event in events:
                    try:
                        client.call("capture", session=event.session, source=event.source, role=event.role,
                                    text=event.text, occurred_at=event.occurred_at, privacy=int(privacy))
                    except MemoryFailure as exc:
                        if str(exc) != "source_deleted":
                            raise
                try:
                    client.call("session.end", session=events[0].session)
                except MemoryFailure as exc:
                    if str(exc) != "session_empty":  # All evidence was purged or sealed.
                        raise
                turns += 1
        except (KeyError, TypeError, OverflowError, zstd.ZstdError, json.JSONDecodeError):
            raise MemoryFailure("invalid_dsh_log") from None
    return {"completed_text_turns": turns}
