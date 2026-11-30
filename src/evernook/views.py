"""Local Markdown snapshots and optimistic write-back of the editable section."""

from pathlib import Path
import re
import sqlite3
from tempfile import NamedTemporaryFile
from uuid import uuid4

from .lexical import index_terms
from .memory import Memory
from .models import MemoryFailure, bounded_text, timestamp
from .platform.paths import verify_private_directory
from .safety import credential_signal

FILES = {"SOUL": "soul", "USER": "user", "ACTIVE": "active"}
EDIT_START = "<!-- edit -->"
EDIT_END = "<!-- end edit -->"


def _directory(memory: Memory) -> Path:
    path = memory.ledger.root / "views"
    path.mkdir(exist_ok=True)
    verify_private_directory(memory.ledger.root, extra_files=(path,))
    return path


def _rows(memory: Memory, db: sqlite3.Connection, kind: str) -> tuple[str, list[sqlite3.Row]]:
    rows = memory._current(db, kind, timestamp(), 0)
    owner = memory._head(db, kind, "owner")
    return memory.view_version([owner["id"] if owner else None, [r["id"] for r in rows]]), rows


def export(memory: Memory) -> dict[str, Path]:
    directory = _directory(memory)
    result = {}
    with memory.ledger.transaction() as db:
        for name, kind in FILES.items():
            version, rows = _rows(memory, db, kind)
            lines = [f"# {name}", "", f"<!-- revision {version} -->", ""]
            if name != "ACTIVE":
                manual = next((r["body"] for r in rows if r["slot"] == "owner"), "")
                lines += ["## 用户设定", "", EDIT_START, manual, EDIT_END, "", "## 已生效记忆", ""]
            for row in rows:
                if row["slot"] == "owner":
                    continue
                lines.append(f"### {row['slot']}")
                lines.append(row["body"])
                sources = ", ".join(ref[0] for ref in db.execute(
                    "SELECT DISTINCT evidence FROM refs WHERE memory=? ORDER BY evidence", (row["id"],)))
                if sources:
                    lines.append(f"来源 {sources}")
                lines.append("")
            path = directory / f"{name}.md"
            with NamedTemporaryFile("w", encoding="utf-8", newline="\n", dir=directory, delete=False) as f:
                temporary = Path(f.name)
                f.write("\n".join(lines) + "\n")
            try:
                temporary.replace(path)
            finally:
                temporary.unlink(missing_ok=True)
            result[name] = path
    return result


def import_file(memory: Memory, name: str) -> str:
    if name not in {"SOUL", "USER"}:
        raise MemoryFailure("view_not_editable")
    path = _directory(memory) / f"{name}.md"
    if path.is_symlink() or path.is_junction():
        raise MemoryFailure("unsafe_view_path")
    with path.open(encoding="utf-8") as f:
        document = f.read(262145)
    if len(document) > 262144:
        raise MemoryFailure("invalid_view")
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
    return key
