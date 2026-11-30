"""A replaceable local ANN projection of eligible L2/L3 rows."""

from dataclasses import replace
import hashlib
import sqlite3
from importlib import import_module
from pathlib import Path
from tempfile import NamedTemporaryFile
from threading import Lock
from typing import Any

from .ledger import Ledger
from .memory import Memory
from .models import MemoryFailure, Privacy, encode, timestamp
from .platform.paths import verify_private_directory
from .providers import ModelRouter, Provider

_INDEXED_KINDS = "('episode','fact','experience','insight','care')"


class VectorSearch:
    def __init__(self, ledger: Ledger, router: ModelRouter):
        self.ledger = ledger
        self.router = router
        self._lock = Lock()
        self._cache: dict[Path, tuple[tuple[int, int, int], Any]] = {}

    def _path(self, provider: Provider, privacy: Privacy) -> Path:
        key = hashlib.sha256(encode([provider.base_url, provider.model, self.ledger.identity, int(privacy)]).encode()).hexdigest()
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

    def rebuild(self, privacy: Privacy = Privacy.NORMAL) -> int:
        provider = self.router.selected("embedding", privacy, local_only=True)
        if provider is None or privacy == Privacy.SECRET:
            raise MemoryFailure("local_embedding_required")
        library = self._library()
        numpy = import_module("numpy")
        path = self._path(provider, privacy)
        with self.ledger.transaction() as db:
            epoch = self._purge_epoch(db)
            rows = db.execute(f"""SELECT * FROM memories WHERE state='active' AND privacy=? AND kind IN {_INDEXED_KINDS}
                AND (expires IS NULL OR expires>?) ORDER BY seq DESC LIMIT 10000""", (int(privacy), timestamp())).fetchall()
            values = [(r["seq"], r["body"]) for r in rows if Memory._visible(db, r, int(privacy))]
        if not values:
            with self._lock:
                path.unlink(missing_ok=True)
                self._cache.pop(path, None)
            return 0
        index = None
        dimensions = 0
        for start in range(0, len(values), 16):
            batch = values[start:start + 16]
            vectors = self.router.embeddings(privacy, [text for _, text in batch], local_only=True)
            if index is None:
                dimensions = len(vectors[0])
                index = library.Index(ndim=dimensions, metric="cos", dtype="f32")
            if len(vectors[0]) != dimensions:
                raise MemoryFailure("embedding_space_changed")
            index.add(numpy.asarray([key for key, _ in batch], dtype=numpy.uint64),
                      numpy.asarray(vectors, dtype=numpy.float32))
        if index is None:
            raise MemoryFailure("ann_build_failed")
        with self.ledger.transaction(write=True) as db:
            if self._purge_epoch(db) != epoch:
                raise MemoryFailure("ann_rebuild_interrupted_by_purge")
            with NamedTemporaryFile(dir=path.parent, delete=False) as f:
                scratch = Path(f.name)
            try:
                index.save(str(scratch))
                with self._lock:
                    scratch.replace(path)
                    self._cache.pop(path, None)
            finally:
                scratch.unlink(missing_ok=True)
        return len(values)

    def search(self, query: str, *, private: bool = False) -> list[str]:
        if not query.strip():
            return []
        result = []
        for privacy in (Privacy.NORMAL, Privacy.PRIVATE) if private else (Privacy.NORMAL,):
            provider = self.router.selected("embedding", privacy, local_only=True)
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
                caller = ModelRouter({"embedding": {"local": replace(provider, timeout=min(provider.timeout, 0.35))}})
                query_vector = caller.embeddings(privacy, [query], local_only=True)[0]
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
                        row = db.execute("SELECT id FROM memories WHERE seq=? AND privacy=?", (key, int(privacy))).fetchone()
                        if row is not None:
                            result.append(str(row["id"]))
            except (MemoryFailure, OSError, ImportError, RuntimeError, ValueError):
                # The SQLite layers remain authoritative and available without an index.
                continue
        return result
