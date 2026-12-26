"""A local, read-only view of Normal evidence and current memory."""

from datetime import UTC, datetime, time, timedelta
from collections.abc import Callable
import errno
import hashlib
from hmac import compare_digest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from importlib.resources import files
import json
import secrets
import sqlite3
from threading import Lock
from time import monotonic
from typing import Any, cast
import webbrowser

from .browse import browse
from . import dream_schedule
from .catalog import DIALOGUE, _classifier, query, readable_memory
from .changes import checkpoint
from .ledger import Ledger
from .memory import Memory
from .meditation import Meditation
from .models import MemoryFailure, encode, timestamp
from .platform.loopback import LoopbackHTTPServer

_QUERY_LIMIT = 16 * 1024


def _quotes(db: sqlite3.Connection, memory_id: str) -> list[dict[str, Any]]:
    refs = db.execute("""SELECT e.id,e.entry,e.role,e.occurred,r.start,r.end,
                         substr(e.body,r.start+1,min(360,r.end-r.start)) AS quote,
                         (r.end-r.start)>360 AS clipped
                         FROM refs r JOIN evidence e ON e.id=r.evidence
                         WHERE r.memory=? AND e.privacy=0 AND e.hidden=0 ORDER BY e.occurred,r.start""",
                      (memory_id,))
    return [dict(ref) for ref in refs]


def _activity(db: sqlite3.Connection, now: str) -> list[dict[str, Any]]:
    today = datetime.fromisoformat(now).astimezone().date()
    days = [today - timedelta(days=i) for i in range(6, -1, -1)]
    start = datetime.combine(days[0], time.min).astimezone(UTC).isoformat(timespec="microseconds")
    counts = dict(db.execute("""SELECT date(substr(recorded,1,19),'localtime'),count(*) FROM evidence e
                                WHERE e.recorded BETWEEN ? AND ? AND e.hidden=0 AND e.privacy=0
                                AND NOT EXISTS (SELECT 1 FROM approval_intents a WHERE a.evidence=e.id)
                                GROUP BY 1""", (start, now)))
    return [{"day": day.isoformat(), "count": counts.get(day.isoformat(), 0)} for day in days]


def _totals(db: sqlite3.Connection, distribution: Callable[[sqlite3.Connection], dict[str, Any]] | None = None) -> dict[str, Any]:
    # Count only visible conversations, never paired identities or token activity.
    rows = db.execute(f"""SELECT entry, sum(messages) AS count, count(*) AS sessions,
                         max(last_at) AS last_at, count(*) OVER () AS total
                         FROM (SELECT e.entry, count(*) AS messages, max(e.recorded) AS last_at
                               FROM evidence e WHERE {DIALOGUE} GROUP BY e.entry,e.session,e.branch)
                         GROUP BY entry ORDER BY last_at DESC,entry LIMIT 6""", (0,)).fetchall()
    entries = [{field: row[field] for field in ("entry", "count", "sessions", "last_at")} for row in rows]
    return {"entries": entries, "entry_total": rows[0]["total"] if rows else 0,
            "distribution": distribution(db) if distribution else query(db, 0, "distribution"),
            "pending_total": query(db, 0, "memories", state="pending", limit=1)["total"]}


def _reviews(db: sqlite3.Connection) -> list[dict[str, Any]]:
    # Model-produced drafts have a persisted input basis. Owner edits and direct proposals do not.
    reviews = []
    classify = _classifier(db, 0)
    candidates = db.execute("""SELECT m.* FROM memories m WHERE m.state='active' AND m.privacy=0
                               AND (EXISTS (SELECT 1 FROM memory_basis b WHERE b.memory=m.id)
                               OR (m.kind='episode' AND m.slot GLOB 'note.*' AND EXISTS (
                                   SELECT 1 FROM refs r JOIN evidence e ON e.id=r.evidence
                                   WHERE r.memory=m.id AND e.entry='@notes' AND m.slot='note.'||e.id)))
                               ORDER BY m.decided DESC,m.seq DESC LIMIT 60""")
    for row in candidates:
        if readable_memory(db, 0, row["id"]) is not None:
            sources = _quotes(db, row["id"])
            manual = any(r["entry"] == "@notes" and row["slot"] == "note." + r["id"] for r in sources)
            reviews.append({"id": row["id"], "kind": row["kind"], "text": row["body"],
                            "created": row["known"], "decided": row["decided"], "confirmed": bool(row["approval"]),
                            "state": classify(row), "sources": sources, **({"manual": True} if manual else {})})
            if len(reviews) == 10:
                break
    return reviews


def _diagnostics(db: sqlite3.Connection) -> dict[str, Any]:
    configured = db.execute("SELECT 1 FROM sqlite_master WHERE name='dream_schedule'").fetchone()
    return {
        "diagnostics": Meditation.job_status(db),
        "dream_at": dream_schedule.read(db)[0] if configured else dream_schedule.DEFAULT_AT,
    }


def snapshot(ledger: Ledger, *, jobs: bool = False, previews: bool = True,
             distribution: Callable[[sqlite3.Connection], dict[str, Any]] | None = None,
             totals: Callable[[sqlite3.Connection], dict[str, Any]] | None = None) -> dict[str, Any]:
    items = []
    with ledger.transaction() as db:
        db.execute("PRAGMA query_only=ON")
        # BEGIN is deferred. Pin the snapshot before taking the activity cutoff.
        db.execute("SELECT 1 FROM ledger").fetchone()
        now = timestamp()
        # All layers, including their quotes, share a single read transaction.
        if previews:
            current = [row for kind in ("soul", "user", "active", "care", "episode", "experience", "insight")
                       for row in Memory._current(db, kind, now, 0)]
            slots = db.execute("""SELECT slot FROM memories WHERE kind='fact' AND state='active' AND privacy=0
                                  GROUP BY slot ORDER BY max(seq) DESC LIMIT 40""")
            for slot in slots:
                fact = Memory._fact(db, slot[0], now, now, 0)
                if fact is not None and fact["action"] not in {"dispute", "retract"} and (
                        fact["expires"] is None or fact["expires"] > now):
                    current.append(fact)
            for row in sorted(current, key=lambda item: item["seq"], reverse=True):
                if readable_memory(db, 0, row["id"]) is None:
                    continue
                items.append({"id": row["id"], "kind": row["kind"], "text": row["body"],
                              "decided": row["decided"], "sources": _quotes(db, row["id"])})

        reviews = _reviews(db)
        if previews:
            recent = db.execute("""SELECT e.entry,e.role,e.occurred,substr(e.body,1,600) AS text,
                                   length(e.body)>600 AS clipped FROM evidence e
                                   WHERE e.privacy=0 AND e.hidden=0 AND NOT EXISTS (
                                     SELECT 1 FROM approval_intents a WHERE a.evidence=e.id)
                                   ORDER BY e.recorded DESC,e.rowid DESC LIMIT 30""")
            originals = [dict(row) for row in recent]
        result: dict[str, Any] = {
            "activity": _activity(db, now), "reviews": reviews,
            **(totals(db) if totals else _totals(db, distribution))}
        if previews:
            result.update(memories=items, evidence=originals)
        else:
            result["checkpoint"] = checkpoint(db, 0)
        if jobs:
            result.update(_diagnostics(db))
        return result


ASSETS = {"/": ("index.html", "text/html"), "/watch.js": ("watch.js", "text/javascript"),
          "/explorer.js": ("explorer.js", "text/javascript"),
          "/graph.js": ("graph.js", "text/javascript"),
          "/watch.css": ("watch.css", "text/css")}


def viewer_server(ledger: Ledger, access: str, *, jobs: bool = False, local_mode: bool = False,
                  desktop: bool = False) -> ThreadingHTTPServer:
    cache_lock = Lock()
    cached_totals: tuple[str, dict[str, Any]] | None = None
    cached_overview: tuple[str, str, dict[str, Any], bytes | None, str | None] | None = None
    flags: dict[str, Any] = {}
    if local_mode:
        flags["local_mode"] = True
    if desktop:
        flags["desktop"] = True

    def counts(db: sqlite3.Connection) -> dict[str, Any]:
        nonlocal cached_totals
        stamp = checkpoint(db, 0)
        with cache_lock:
            previous = cached_totals
        if previous and previous[0] == stamp:
            return previous[1]
        values = _totals(db)
        with cache_lock:
            cached_totals = (stamp, values)
        return values

    def overview_body() -> tuple[bytes, str]:
        nonlocal cached_overview
        with ledger.transaction() as db:
            db.execute("PRAGMA query_only=ON")
            stamp = checkpoint(db, 0)
            now = timestamp()
            today = datetime.fromisoformat(now).astimezone().date().isoformat()
            with cache_lock:
                previous = cached_overview
            if previous is not None and previous[0] == stamp and previous[1] == today:
                if not jobs and previous[3] is not None and previous[4] is not None:
                    return previous[3], previous[4]
                base = previous[2]
            else:
                base = {
                    "activity": _activity(db, now),
                    "reviews": _reviews(db),
                    **_totals(db),
                    "checkpoint": stamp,
                    **flags,
                }
                encoded = None if jobs else encode(base).encode()
                tag = f'W/"{hashlib.sha256(encoded).hexdigest()[:24]}"' if encoded is not None else None
                with cache_lock:
                    cached_overview = (stamp, today, base, encoded, tag)
                if encoded is not None and tag is not None:
                    return encoded, tag
            payload = {**base, **_diagnostics(db)}
        body = encode(payload).encode()
        return body, f'W/"{hashlib.sha256(body).hexdigest()[:24]}"'

    class Handler(BaseHTTPRequestHandler):
        def setup(self) -> None:
            self.request.settimeout(10)
            super().setup()

        def log_message(self, format: str, *args: Any) -> None:
            pass

        def _send(self, status: int, body: bytes = b"", mime: str = "text/plain", *, etag: str | None = None) -> None:
            try:
                self._write_response(status, body, mime, etag)
            except (ConnectionError, TimeoutError):
                # A newer checkpoint can cancel this fetch during transmission.
                # Never try to write a second HTTP status to the closed stream.
                self.close_connection = True

        def _write_response(self, status: int, body: bytes, mime: str, etag: str | None) -> None:
            self.send_response(status)
            if status != 304:
                self.send_header("Content-Type", mime + "; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Referrer-Policy", "no-referrer")
            self.send_header("X-Content-Type-Options", "nosniff")
            self.send_header("Content-Security-Policy", "default-src 'none'; script-src 'self'; style-src 'self'; "
                             "connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'")
            if etag is not None:
                self.send_header("ETag", etag)
            if status != 304:
                self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            if status != 304:
                self.wfile.write(body)

        def _local(self) -> bool:
            host = "127.0.0.1:" + str(cast(tuple[str, int], self.server.server_address)[1])
            if self.headers.get("Host") != host or self.headers.get("Origin") not in (None, "http://" + host):
                self._send(403)
                return False
            return True

        def _authorized(self) -> bool:
            auth = self.headers.get("Authorization", "")
            if auth.isascii() and compare_digest(auth, "Bearer " + access):
                return True
            self._send(403)
            return False

        def do_GET(self) -> None:
            if not self._local():
                return
            if self.path in ASSETS:
                name, mime = ASSETS[self.path]
                self._send(200, files("evernook").joinpath("web", name).read_bytes(), mime)
                return
            if self.path not in {"/overview", "/snapshot"}:
                self._send(404)
                return
            if not self._authorized():
                return
            try:
                if self.path == "/overview":
                    body, etag = overview_body()
                    inm = self.headers.get("If-None-Match", "")
                    if inm and any(compare_digest(part.strip(), etag) for part in inm.split(",")):
                        self._send(304, etag=etag)
                        return
                    self._send(200, body, "application/json", etag=etag)
                    return
                overview = snapshot(ledger, jobs=jobs, previews=True, totals=counts)
                overview.update(flags)
                body = encode(overview).encode()
            except (MemoryFailure, OSError, sqlite3.Error):
                self._send(503)
                return
            self._send(200, body, "application/json")

        def _finish_denial(self) -> None:
            # The empty 403 is already sent. Closing while the client is
            # sending a separate body can reset the response on Windows.
            self.close_connection = True
            lengths = self.headers.get_all("Content-Length") or []
            if "Transfer-Encoding" in self.headers or len(lengths) != 1:
                return
            size = lengths[0]
            if not (1 <= len(size) <= 5 and size.isascii() and size.isdecimal()):
                return
            remaining = int(size)
            if remaining > _QUERY_LIMIT:
                return
            deadline = monotonic() + 0.1
            try:
                while remaining and (timeout := deadline - monotonic()) > 0:
                    self.request.settimeout(timeout)
                    chunk = self.rfile.read1(remaining)
                    if not chunk:
                        break
                    remaining -= len(chunk)
            except (ConnectionError, TimeoutError):
                # The peer may stop sending as soon as it sees the denial.
                return

        def do_POST(self) -> None:
            if not self._local() or not self._authorized():
                self._finish_denial()
                return
            if self.path != "/query":
                self._send(404)
                return
            try:
                if (self.headers.get_content_type() != "application/json" or self.headers.get("Transfer-Encoding")
                        or len(self.headers.get_all("Content-Length") or []) != 1):
                    raise MemoryFailure("invalid_request")
                length = int(self.headers["Content-Length"])
                if not 0 < length <= _QUERY_LIMIT:
                    raise MemoryFailure("invalid_request")
                args = json.loads(self.rfile.read(length))
                if not isinstance(args, dict):
                    raise MemoryFailure("invalid_request")
                with ledger.transaction() as db:
                    db.execute("PRAGMA query_only=ON")
                    result = browse(db, 0, jobs, args)
                self._send(200, encode(result).encode(), "application/json")
            except MemoryFailure as error:
                status = 403 if str(error) == "permission_denied" else 400
                self._send(status, encode({"error": str(error)}).encode(), "application/json")
            except (ValueError, OverflowError, RecursionError):
                self._send(400)
            except (OSError, sqlite3.Error):
                self._send(503)

    # A custom Windows ephemeral range can assign ports such as 2049
    # which browsers refuse. Bind directly, without a check-then-use gap.
    for _ in range(16):
        try:
            return LoopbackHTTPServer(("127.0.0.1", 49152 + secrets.randbelow(16384)), Handler)
        except OSError as error:
            if error.errno not in {errno.EADDRINUSE, errno.EACCES}:
                raise
    raise MemoryFailure("viewer_unavailable")


def watch(ledger: Ledger, *, jobs: bool = False) -> None:
    access = secrets.token_urlsafe(32)
    with viewer_server(ledger, access, jobs=jobs) as server:
        url = f"http://127.0.0.1:{server.server_port}/#{access}"
        print(f"本机记忆观察页（Ctrl+C 退出）\n{url}", flush=True)
        webbrowser.open(url)
        server.serve_forever()
