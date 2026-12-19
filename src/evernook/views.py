"""Local Markdown snapshots and optimistic write-back of the editable section."""

import hashlib
import html
from pathlib import Path
import re
import sqlite3
import sys
from tempfile import NamedTemporaryFile
from uuid import uuid4

from . import topics
from .lexical import index_terms
from .memory import Memory
from .models import MemoryFailure, bounded_text, timestamp
from .platform.paths import verify_private_directory
from .safety import credential_signal

FILES = {"SOUL": "soul", "USER": "user", "ACTIVE": "active"}
EDIT_START = "<!-- edit -->"
EDIT_END = "<!-- end edit -->"
EXPORT_STATE = {"view_exports": """CREATE TABLE IF NOT EXISTS view_exports(
    name TEXT PRIMARY KEY, digest TEXT NOT NULL)"""}


def _prior_bytes(path: Path) -> bytes | None:
    if path.is_symlink() or path.is_junction():
        raise MemoryFailure("unsafe_view_path")
    try:
        with path.open("rb") as stream:
            data = stream.read(262145)
    except FileNotFoundError:
        return None
    if len(data) > 262144:
        raise MemoryFailure("invalid_view")
    return data


def _directory(memory: Memory) -> Path:
    path = memory.ledger.root / "views"
    path.mkdir(mode=0o700 if sys.platform == "darwin" else 0o777, exist_ok=True)
    verify_private_directory(memory.ledger.root, extra_files=(path,))
    return path


def _rows(memory: Memory, db: sqlite3.Connection, kind: str) -> tuple[str, list[sqlite3.Row]]:
    rows = memory._current(db, kind, timestamp(), 0)
    owner = memory._head(db, kind, "owner")
    return memory.view_version([owner["id"] if owner else None, [r["id"] for r in rows]]), rows


def export(memory: Memory, *, automatic: bool = False) -> dict[str, Path]:
    directory = _directory(memory)
    result = {}
    memory.ledger.ensure_tables(EXPORT_STATE)
    with memory.ledger.transaction(write=True) as db:
        for name, kind in {**FILES, "MEMORY": "index"}.items():
            lines = _lines(memory, db, name, kind)
            path = directory / f"{name}.md"
            result[name] = path
            data = ("\n".join(lines) + "\n").encode()
            before = _prior_bytes(path)
            digest = hashlib.sha256(data).hexdigest()
            if automatic and before is not None and before != data:
                owned = db.execute("SELECT digest FROM view_exports WHERE name=?", (name,)).fetchone()
                if owned is None or owned[0] != hashlib.sha256(before).hexdigest():
                    continue
            if data != before:
                with NamedTemporaryFile(dir=directory, delete=False) as stream:
                    temporary = Path(stream.name)
                    stream.write(data)
                try:
                    if automatic and _prior_bytes(path) != before:
                        continue
                    temporary.replace(path)
                finally:
                    temporary.unlink(missing_ok=True)
            db.execute("INSERT OR REPLACE INTO view_exports VALUES (?,?)", (name, digest))
    return result


def _lines(memory: Memory, db: sqlite3.Connection, name: str, kind: str) -> list[str]:
    if name == "MEMORY":
        rows_by_topic = topics.index(db, 0, timestamp(), preview=True)
        lines = ["# MEMORY", "", "| 主题 | 当前条目 | 最近更新（UTC） | 最近条目摘录 |", "| --- | ---: | --- | --- |"]
        for entry in rows_by_topic:
            excerpt = re.sub(r"([\\|*\x60\[\]_~])", r"\\\1", html.escape(entry["overview"]))
            lines.append(f"| {entry['topic']} | {entry['count']} | {entry['updated_at'][:19]} | {excerpt} |")
        return lines
    version, rows = _rows(memory, db, kind)
    lines = [f"# {name}", "", f"<!-- revision {version} -->", ""]
    if name != "ACTIVE":
        manual = next((r["body"] for r in rows if r["slot"] == "owner"), "")
        lines += ["## 用户设定", "", EDIT_START, manual, EDIT_END, "", "## 已生效记忆", ""]
    for row in rows:
        if row["slot"] == "owner":
            continue
        lines.extend((f"### {row['slot']}", row["body"]))
        sources = ", ".join(ref[0] for ref in db.execute(
            "SELECT DISTINCT evidence FROM refs WHERE memory=? ORDER BY evidence", (row["id"],)))
        if sources:
            lines.append(f"来源 {sources}")
        lines.append("")
    return lines


def import_file(memory: Memory, name: str) -> str:
    if name not in {"SOUL", "USER"}:
        raise MemoryFailure("view_not_editable")
    path = _directory(memory) / f"{name}.md"
    before = _prior_bytes(path)
    if before is None:
        raise MemoryFailure("view_not_found")
    try:
        document = before.decode("utf-8").replace("\r\n", "\n")
    except UnicodeError:
        raise MemoryFailure("invalid_view") from None
    memory.ledger.ensure_tables(EXPORT_STATE)
    revision = re.search(r"^<!-- revision ([a-f0-9]{64}) -->$", document, re.M)
    chunks = document.split(EDIT_START)
    if not revision or len(chunks) != 2 or chunks[1].count(EDIT_END) != 1:
        raise MemoryFailure("invalid_view")
    text = bounded_text(chunks[1].split(EDIT_END)[0].strip(), 4096, empty=True)
    if credential_signal(text):
        raise MemoryFailure("sensitive_draft")
    kind = FILES[name]
    with memory.ledger.transaction(write=True) as db:
        version, _ = _rows(memory, db, kind)
        if revision[1] != version:
            raise MemoryFailure("view_revision_conflict")
        now, key = timestamp(), uuid4().hex
        db.execute("""INSERT INTO memories (id,kind,slot,body,action,privacy,valid,known,state,decided)
                   VALUES (?,?,'owner',?,'assert',0,?,?,'active',?)""", (key, kind, text, now, now, now))
        db.execute("INSERT INTO controls VALUES (?, 'view_edit', ?, ?)", (uuid4().hex, key, now))
        db.execute("INSERT INTO memory_search VALUES (?,?)", (key, index_terms(text)))
        db.execute("INSERT OR REPLACE INTO view_exports VALUES (?,?)", (name, hashlib.sha256(before).hexdigest()))
    return key
