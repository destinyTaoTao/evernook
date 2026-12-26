"""Local desktop commands on the parent's private stdin/stdout pipes."""

import json
from pathlib import Path
import sqlite3
import sys

from .connections import connect
from .desktop_models import DesktopModels
from .desktop_review import review_command
from .ledger import Ledger
from .local import profiles, session
from .memory import Memory
from .models import MemoryFailure, Privacy, encode, identifier


def _reply(data: object) -> None:
    sys.stdout.buffer.write(encode(data).encode("utf-8") + b"\n")
    sys.stdout.buffer.flush()


def _command(ledger: Ledger, port: int, models: DesktopModels, data: object) -> object:
    if not isinstance(data, dict):
        raise MemoryFailure("invalid_request")
    if data == {"op": "ping"}:
        return {"ok": True}
    if data.get("op") in ("model_status", "configure", "organize"):
        return models.command(data)
    if data.get("op") in ("review", "inspect", "decide", "revise", "withdraw"):
        return review_command(ledger, data)
    if data in ({"op": "profiles"}, {"op": "flush"}):
        return {"profiles": profiles(ledger, port, flush=data["op"] == "flush")}
    if (data.get("op") == "connect" and set(data) == {"op", "host", "capture"}
            and data["host"] in ("codex", "claude", "opencode", "dsh", "generic")
            and data["capture"] in ("off", "normal", "private")):
        return connect(ledger, data["host"], None, port, data["capture"])
    if (data.get("op") == "note" and set(data) == {"op", "id", "text", "privacy"}
            and data["privacy"] in ("normal", "private")):
        return Memory(ledger).note(data["text"], source=identifier(data["id"]), privacy=Privacy[data["privacy"].upper()])
    raise MemoryFailure("invalid_request")


def run(root: Path, port: int) -> None:
    with session(root, port, desktop=True) as (ledger, bound, url), DesktopModels(ledger) as models:
        _reply({"root": str(ledger.root), "port": bound, "viewer": url})
        profiles(ledger, bound, flush=True, automatic=True)
        stream = sys.stdin.buffer
        while line := stream.readline(32769):
            if len(line) > 32768 or not line.endswith(b"\n"):
                # Never interpret the tail of a rejected frame as a new command.
                while line and not line.endswith(b"\n"):
                    line = stream.readline(32769)
                _reply({"error": "invalid_request"})
                continue
            try:
                result = _command(ledger, bound, models, json.loads(line.decode("utf-8")))
            except MemoryFailure as failure:
                result = {"error": str(failure)}
            except (ValueError, RecursionError):
                result = {"error": "invalid_request"}
            except (OSError, sqlite3.Error):
                result = {"error": "local_operation_failed"}
            _reply(result)
