"""Privacy-partitioned ANN with reusable embeddings and bounded background batches."""

from dataclasses import replace
import hashlib
from importlib import import_module
from pathlib import Path
import sqlite3
import struct
from tempfile import NamedTemporaryFile
from threading import Lock
from typing import Any

from .ledger import Ledger
from .memory import Memory
from .models import MemoryFailure, Privacy, encode, timestamp
from .platform.paths import verify_private_directory
from .providers import ModelRouter, Provider

_KINDS = "('episode','fact','experience','insight')"
_EMBEDDINGS = {"ann_embeddings": """CREATE TABLE IF NOT EXISTS ann_embeddings(
    space TEXT NOT NULL, seq INTEGER NOT NULL REFERENCES memories(seq) ON DELETE CASCADE,
    vector BLOB NOT NULL, PRIMARY KEY(space,seq))"""}


class VectorSearch:
    def __init__(self, ledger: Ledger, router: ModelRouter):
        self.ledger = ledger
        self.router = router
        self._lock = Lock()
        self._cache: dict[Path, tuple[tuple[int, int, int], Any]] = {}
        self._built: dict[Path, tuple[tuple[int, ...], int]] = {}
        self.ledger.ensure_tables(_EMBEDDINGS)

    def _path(self, provider: Provider, privacy: Privacy) -> Path:
        key = hashlib.sha256(encode([provider.base_url, provider.model, provider.remote,
                                     self.ledger.identity, int(privacy)]).encode()).hexdigest()
        return self.ledger.root / f"ann-{key}.usearch"

    @staticmethod
    def _library() -> Any:
        try:
            return import_module("usearch.index")
        except ImportError:
            raise MemoryFailure("ann_dependency_unavailable") from None

    @staticmethod
    def _purge_epoch(db: sqlite3.Connection) -> int:
        row = db.execute("SELECT rowid FROM controls WHERE kind='purge' ORDER BY rowid DESC LIMIT 1").fetchone()
        return int(row[0]) if row else 0

    def rebuild(self, privacy: Privacy = Privacy.NORMAL, *, max_new: int | None = None) -> int:
        provider = self.router.selected("embedding", privacy)
        if provider is None:
            raise MemoryFailure("embedding_unconfigured")
        lib = self._library()
        numpy = import_module("numpy")
        path = self._path(provider, privacy)
        with self.ledger.transaction() as db:
            epoch = self._purge_epoch(db)
            rows = db.execute(f"""SELECT * FROM memories WHERE state='active' AND privacy=? AND kind IN {_KINDS}
                AND (expires IS NULL OR expires>?) ORDER BY seq DESC LIMIT 10000""", (int(privacy), timestamp())).fetchall()
            now = timestamp()
            values = {}
            for row in rows:
                if row["kind"] == "fact":
                    current = Memory._fact(db, row["slot"], now, now, int(privacy))
                    if current is None or current["seq"] != row["seq"] or row["action"] in {"retract", "dispute"}:
                        continue
                else:
                    head = Memory._head(db, row["kind"], row["slot"])
                    if head is None or head["id"] != row["id"] or not Memory._visible(db, row, int(privacy)):
                        continue
                values[row["seq"]] = row["body"]
            existing = {row[0]: row[1] for row in db.execute("SELECT seq,vector FROM ann_embeddings WHERE space=?",
                        (path.stem,)) if row[0] in values}
        ordered = tuple(values)
        try:
            if ordered and self._built.get(path) == (ordered, path.stat().st_mtime_ns):
                return len(ordered)
        except FileNotFoundError:
            pass
        missing = [key for key in ordered if key not in existing][:max_new]
        for offset in range(0, len(missing), 16):
            batch = missing[offset:offset + 16]
            with self.ledger.transaction() as db:
                if self._purge_epoch(db) != epoch:
                    raise MemoryFailure("ann_rebuild_interrupted_by_purge")
                still_visible = []
                for key in batch:
                    row = db.execute("SELECT * FROM memories WHERE seq=?", (key,)).fetchone()
                    if row is not None and row["state"] == "active" and Memory._visible(db, row, int(privacy)):
                        still_visible.append(key)
            if not still_visible:
                continue
            vectors = self.router.embeddings(privacy, [values[key] for key in still_visible], local_only=not provider.remote)
            additions = [(path.stem, key, struct.pack(f"<{len(vector)}f", *vector))
                         for key, vector in zip(still_visible, vectors, strict=True)]
            with self.ledger.transaction(write=True) as db:
                if self._purge_epoch(db) != epoch:
                    raise MemoryFailure("ann_rebuild_interrupted_by_purge")
                db.executemany("INSERT OR REPLACE INTO ann_embeddings VALUES (?,?,?)", additions)
                existing.update((key, vector) for _, key, vector in additions)
        picked = [key for key in ordered if key in existing]
        sizes = {len(existing[key]) // 4 for key in picked}
        if len(sizes) > 1:
            raise MemoryFailure("embedding_space_changed")
        index = None
        if picked and sizes:
            index = lib.Index(ndim=sizes.pop(), metric="cos", dtype="f32")
            for offset in range(0, len(picked), 256):
                batch = picked[offset:offset + 256]
                vectors = numpy.stack([numpy.frombuffer(existing[key], dtype="<f4") for key in batch])
                index.add(numpy.asarray(batch, dtype=numpy.uint64), vectors)
        with self.ledger.transaction(write=True) as db:
            if self._purge_epoch(db) != epoch:
                raise MemoryFailure("ann_rebuild_interrupted_by_purge")
            if ordered:
                db.execute("DELETE FROM ann_embeddings WHERE space=? AND seq<?", (path.stem, min(ordered)))
            else:
                db.execute("DELETE FROM ann_embeddings WHERE space=?", (path.stem,))
            if index is None:
                path.unlink(missing_ok=True)
            else:
                with NamedTemporaryFile(dir=path.parent, delete=False) as f:
                    scratch = Path(f.name)
                try:
                    index.save(str(scratch))
                    scratch.replace(path)
                finally:
                    scratch.unlink(missing_ok=True)
            with self._lock:
                self._cache.pop(path, None)
                if index is None:
                    self._built.pop(path, None)
                else:
                    self._built[path] = (tuple(picked), path.stat().st_mtime_ns)
        return len(picked)

    def search(self, query: str, *, private: bool = False, allow_remote: bool = False) -> list[str]:
        if not query.strip():
            return []
        result = []
        for privacy in (Privacy.NORMAL, Privacy.PRIVATE) if private else (Privacy.NORMAL,):
            provider = self.router.selected("embedding", privacy, local_only=not allow_remote or private)
            if provider is None:
                continue
            path = self._path(provider, privacy)
            if not path.is_file():
                with self._lock:
                    self._cache.pop(path, None)
                continue
            try:
                verify_private_directory(self.ledger.root, extra_files=(path,))
                lib = self._library()
                numpy = import_module("numpy")
                route = "remote" if provider.remote else "local"
                timeout = min(provider.timeout, provider.query_timeout)
                caller = ModelRouter({"embedding": {route: replace(provider, timeout=timeout)}},
                                     remote_tasks=frozenset({"embedding"}) if provider.remote else frozenset())
                query_vector = caller.embeddings(privacy, [query], local_only=not provider.remote)[0]
                with self._lock:
                    stat = path.stat()
                    version = (stat.st_mtime_ns, stat.st_size, stat.st_ino)
                    cached = self._cache.get(path)
                    if cached is None or cached[0] != version:
                        index = lib.Index.restore(str(path))
                        self._cache[path] = (version, index)
                    else:
                        index = cached[1]
                    if index is None or len(query_vector) != index.ndim:
                        continue
                    matches = index.search(numpy.asarray(query_vector, dtype=numpy.float32), 12)
                    keys = [int(v) for v in matches.keys]
                with self.ledger.transaction() as db:
                    for key in keys:
                        row = db.execute("SELECT id FROM memories WHERE seq=? AND privacy=? AND state='active'",
                                         (key, int(privacy))).fetchone()
                        if row is not None:
                            result.append(str(row["id"]))
            except (MemoryFailure, OSError, ImportError, RuntimeError, ValueError):
                continue
        return result
