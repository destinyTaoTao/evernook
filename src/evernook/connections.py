"""Owner-provisioned local connector files. Never inspect or change host settings."""

import json
from pathlib import Path
import re
import shlex
import sqlite3
import sys
from typing import Any

from .ledger import Ledger
from .models import MemoryFailure, encode
from .platform.paths import private_opener, provision_private_directory, verify_private_directory


def _credential(ledger: Ledger, db: sqlite3.Connection, folder: Path, entry: str, scope: str) -> str | None:
    path = folder / f"{scope}.token"
    verify_private_directory(folder, extra_files=(path,))
    if path.exists():
        try:
            pair = ledger.authorize(db, path.read_text(encoding="ascii"), scope)
        except (MemoryFailure, ValueError):
            raise MemoryFailure("pairing_conflict") from None
        if pair != (entry, frozenset({scope})):
            raise MemoryFailure("pairing_conflict")
        return None
    if db.execute("SELECT 1 FROM clients WHERE entry=?", (entry,)).fetchone():
        raise MemoryFailure("pairing_conflict")
    return ledger._pair(db, entry, {scope})


def _arguments(*args: str) -> list[str]:
    # In a frozen build sys.executable is already the CLI, not a Python interpreter.
    if getattr(sys, "frozen", False):
        return list(args)
    return ["-I", "-B", "-m", "evernook.cli", *args]


def _config(folder: Path, host: str, port: int) -> dict[str, str]:
    exe = sys.executable
    args = _arguments("mcp", "--compact", "--matched-profiles",
                      "--port", str(port), "--token-file", str(folder / "recall.token"))
    mcp = {"command": exe, "args": args}
    if host == "codex":
        return {"config.toml": f"[mcp_servers.evernook]\ncommand = {encode(exe)}\nargs = {encode(args)}\n"}
    if host == "opencode":
        config: Any = {"mcp": {"servers": {"evernook": {"type": "local", "command": [exe, *args]}}}}
        name = "opencode.json"
    elif host == "dsh":
        config = [{"insert": [{"id": "evernook-recall", "name": "@deepseek-ai/dsh-mcp-client",
                                "config": {"serverName": "evernook", "transport": "stdio",
                                           "failOnStartupError": True, **mcp}}]}]
        name = "dsh.json"
    else:
        config = {"mcpServers": {"evernook": mcp}}
        name = ".mcp.json" if host == "claude" else "mcp.json"
    return {name: json.dumps(config, indent=2, ensure_ascii=False) + "\n"}


def _hooks(folder: Path, host: str) -> dict[str, str]:
    args = _arguments("agent-hook", str(folder))
    if host == "claude":
        command: dict[str, Any] = {"command": sys.executable, "args": args}
        name, cancel = "settings.json", "StopFailure"
    elif host == "codex":
        # Codex runs a shell command. No payload or credential is interpolated.
        words = [sys.executable, *args]
        if sys.platform == "darwin":
            command = {"command": shlex.join(words)}
        else:
            if any(re.search(r'["$%!`\r\n]', word) for word in words):
                raise MemoryFailure("unsupported_hook_path")
            line = " ".join('"' + word.replace("\\", "/") + '"' for word in words)
            # PowerShell needs its call operator for an executable in quotes.
            command = {"command": line, "commandWindows": "& " + line}
        name, cancel = "hooks.json", "Interrupt"
    else:
        return {}
    hooks = {event: [{"hooks": [{"type": "command", **command, "timeout": 3 if event == cancel else 8}]}]
             for event in ("UserPromptSubmit", "Stop", cancel)}
    return {name: json.dumps({"hooks": hooks}, indent=2, ensure_ascii=False) + "\n"}


def connect(ledger: Ledger, host: str, name: str | None, port: int, capture: str | None) -> dict[str, Any]:
    entry = name if name is not None else host
    if not re.fullmatch(r"[a-z0-9][a-z0-9_-]{0,47}", entry):
        raise MemoryFailure("invalid_identifier")
    if not 1 <= port <= 65535:
        raise MemoryFailure("invalid_port")
    folder = ledger.root / ("agent-" + entry)
    if not folder.exists():
        provision_private_directory(folder)
    settings = folder / "capture.json"
    token_file = folder / "capture.token"
    verify_private_directory(folder, extra_files=(settings, token_file))
    if settings.exists() or token_file.exists():
        if not settings.is_file() or not token_file.is_file():
            raise MemoryFailure("agent_profile_conflict")
        existing = json.loads(settings.read_bytes())
        if not isinstance(existing, dict) or existing.get("privacy") not in ("normal", "private"):
            raise MemoryFailure("agent_profile_conflict")
        if capture == "off":
            raise MemoryFailure("capture_already_enabled")
        capture = capture or existing["privacy"]
    elif capture == "off":
        capture = None
    snippets = _config(folder, host, port)
    profile = {"host": host, "entry": entry, "port": port}
    files = {"profile.json": encode(profile), **snippets}
    if capture:
        templates = _hooks(folder, host)
        snippets.update(templates)
        files.update(templates)
        files["capture.json"] = encode({"privacy": capture})
    verify_private_directory(folder, extra_files=tuple(folder / key for key in files))
    for key, body in files.items():
        path = folder / key
        if path.exists() and path.read_text(encoding="utf-8") != body:
            raise MemoryFailure("agent_profile_conflict")
    with ledger.transaction(write=True) as db:
        credentials = {"recall": _credential(ledger, db, folder, entry + ".recall", "recall")}
        if capture:
            credentials["capture"] = _credential(ledger, db, folder, entry, "capture")
        for scope, token in credentials.items():
            if token:
                files[f"{scope}.token"] = token
        for key, body in files.items():
            path = folder / key
            if not path.exists():
                with open(path, "x", encoding="utf-8", opener=private_opener) as output:
                    output.write(body)
    return {**profile, "profile": str(folder), "capture": capture or "off", "files": list(snippets)}
