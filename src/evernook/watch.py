"""A local, read-only view of Normal evidence and current memory."""

from hmac import compare_digest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from importlib.resources import files
import secrets
import sqlite3
from typing import Any, cast
import webbrowser

from .ledger import Ledger
from .memory import Memory
from .models import MemoryFailure, encode, timestamp


def snapshot(ledger: Ledger) -> dict[str, Any]:
    now = timestamp()
    items = []
    with ledger.transaction() as db:
        db.execute("PRAGMA query_only=ON")
        # All layers, including their quotes, share a single read transaction.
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
            refs = db.execute("""SELECT e.entry,e.role,e.occurred,
                                 substr(e.body,r.start+1,min(360,r.end-r.start)) AS quote,
                                 (r.end-r.start)>360 AS clipped
                                 FROM refs r JOIN evidence e ON e.id=r.evidence
                                 WHERE r.memory=? AND e.privacy=0 AND e.hidden=0 ORDER BY e.occurred,r.start""",
                              (row["id"],))
            items.append({"id": row["id"], "kind": row["kind"], "text": row["body"],
                          "decided": row["decided"], "sources": [dict(ref) for ref in refs]})
        recent = db.execute("""SELECT e.entry,e.role,e.occurred,substr(e.body,1,600) AS text,
                               length(e.body)>600 AS clipped FROM evidence e
                               WHERE e.privacy=0 AND e.hidden=0 AND NOT EXISTS (
                                 SELECT 1 FROM approval_intents a WHERE a.evidence=e.id)
                               ORDER BY e.recorded DESC,e.rowid DESC LIMIT 30""")
        return {"memories": items, "evidence": [dict(row) for row in recent]}


ASSETS = {"/": ("index.html", "text/html"), "/watch.js": ("watch.js", "text/javascript"),
          "/watch.css": ("watch.css", "text/css")}


def viewer_server(ledger: Ledger, access: str) -> ThreadingHTTPServer:
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, format: str, *args: Any) -> None:
            pass

        def _send(self, status: int, body: bytes = b"", mime: str = "text/plain") -> None:
            self.send_response(status)
            self.send_header("Content-Type", mime + "; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Referrer-Policy", "no-referrer")
            self.send_header("X-Content-Type-Options", "nosniff")
            self.send_header("Content-Security-Policy", "default-src 'none'; script-src 'self'; style-src 'self'; "
                             "connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self) -> None:
            host = "127.0.0.1:" + str(cast(tuple[str, int], self.server.server_address)[1])
            if self.headers.get("Host") != host or self.headers.get("Origin") not in (None, "http://" + host):
                self._send(403)
                return
            if self.path in ASSETS:
                name, mime = ASSETS[self.path]
                self._send(200, files("evernook").joinpath("web", name).read_bytes(), mime)
                return
            if self.path != "/snapshot":
                self._send(404)
                return
            auth = self.headers.get("Authorization", "")
            if not auth.isascii() or not compare_digest(auth, "Bearer " + access):
                self._send(403)
                return
            try:
                body = encode(snapshot(ledger)).encode()
            except (MemoryFailure, OSError, sqlite3.Error):
                self._send(503)
                return
            self._send(200, body, "application/json")

    return ThreadingHTTPServer(("127.0.0.1", 0), Handler)


def watch(ledger: Ledger) -> None:
    access = secrets.token_urlsafe(32)
    with viewer_server(ledger, access) as server:
        url = f"http://127.0.0.1:{server.server_port}/#{access}"
        print(f"本机记忆观察页（Ctrl+C 退出）\n{url}", flush=True)
        webbrowser.open(url)
        server.serve_forever()
