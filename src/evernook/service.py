"""Authenticated loopback host service. Owner-only operations use the local CLI."""

from collections.abc import Callable
import hmac
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import re
import sqlite3
from threading import Event as StopEvent, Thread
from typing import Any, cast
from urllib.error import HTTPError, URLError
from urllib.request import ProxyHandler, Request, build_opener

from .browse import browse
from .ledger import Ledger
from .meditation import Meditation
from .memory import DEFAULT_BUDGET, Memory
from .models import Event, MemoryFailure, Privacy, bounded_text, encode, identifier
from .providers import ModelRouter, NoRedirect
from .safety import credential_signal
from .vector import VectorSearch
from .wire import NONCE_SIZE, REQUEST, RESPONSE, open_envelope, seal, shared_key

MAX_REQUEST = 512 * 1024


class Application:
    def __init__(self, ledger: Ledger, router: ModelRouter | None = None):
        self.ledger = ledger
        self.router = router or ModelRouter()
        self.memory = Memory(ledger)
        self.meditation = Meditation(ledger, self.router)
        self.vectors = VectorSearch(ledger, self.router)

    def context(self, token: str, query: str, *, budget: int = DEFAULT_BUDGET, deep: bool = False,
                egress: bool = True, remote_embedding: bool = False,
                exclude_evidence: str | None = None) -> dict[str, Any]:
        bounded_text(query, 4096, empty=True)
        if type(egress) is not bool or (egress and credential_signal(query)):
            raise MemoryFailure("unsafe_query")
        if type(remote_embedding) is not bool or (remote_embedding and not egress):
            raise MemoryFailure("invalid_remote_embedding")
        if exclude_evidence is not None:
            identifier(exclude_evidence)
        with self.ledger.transaction() as db:
            _, scopes = self.ledger.authorize(db, token, "recall")
        # A query from an explicitly local-only request must never use a remote provider.
        # The ANN itself only uses providers attested as local by trusted configuration.
        # Private queries do not target the normal index.
        vector_ids = (self.vectors.search(query, private=not egress and "private" in scopes,
                                          allow_remote=remote_embedding)
                      if not credential_signal(query) else [])
        return self.memory.context(token, query, budget=budget, deep=deep, vector_ids=vector_ids, egress=egress,
                                   exclude_evidence=exclude_evidence)

    def capture(self, token: str, **payload: Any) -> dict[str, Any]:
        tier = payload.get("privacy", 0)
        if type(tier) is not int or not 0 <= tier <= 2:
            raise MemoryFailure("invalid_privacy")
        payload["privacy"] = Privacy(tier)
        return {"id": self.ledger.capture(token, Event(**payload)), "saved": True}

    def dispatch(self, token: str, operation: str, arguments: dict[str, Any]) -> Any:
        if operation == "browse":
            with self.ledger.transaction() as db:
                db.execute("PRAGMA query_only=ON")
                _, scopes = self.ledger.authorize(db, token, "browse")
                return browse(db, int("private" in scopes), "browse_jobs" in scopes, arguments)
        methods: dict[str, Callable[..., Any]] = {
            "capture": self.capture,
            "capture.receipt": self.ledger.capture_receipt,
            "stream.append": self.ledger.append_stream,
            "stream.read": self.ledger.read_stream,
            "pin": self.ledger.pin,
            "evidence": self.ledger.read,
            "context": self.context,
            "fact": self.memory.fact,
            "session.end": self.meditation.end_session,
            "proposal.list": self.memory.proposals,
            "status": self.meditation.status,
            "proposal.decide": self.memory.decide,
        }
        method = methods.get(operation)
        if method is None:
            raise MemoryFailure("unknown_operation")
        try:
            return method(token, **arguments)
        except (TypeError, KeyError):
            raise MemoryFailure("invalid_arguments") from None


def server_for(application: Application, port: int) -> ThreadingHTTPServer:
    class Handler(BaseHTTPRequestHandler):
        def setup(self) -> None:
            self.request.settimeout(10)
            super().setup()

        def log_message(self, format: str, *args: Any) -> None:
            return

        def _reply(self, status: int, body: bytes = b"") -> None:
            self.send_response(status)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_POST(self) -> None:
            bound = cast(tuple[str, int], self.server.server_address)
            expected_host = f"127.0.0.1:{bound[1]}"
            if self.path != "/rpc" or self.headers.get("Host") != expected_host or self.headers.get("Origin"):
                self._reply(403)
                return
            client = self.headers.get("X-Evernook-Client", "")
            if not re.fullmatch(r"[a-f0-9]{64}", client):
                self._reply(403)
                return
            identity = bytes.fromhex(client)
            try:
                if (self.headers.get_content_type() != "application/octet-stream" or self.headers.get("Transfer-Encoding")
                        or len(self.headers.get_all("Content-Length") or []) != 1):
                    raise MemoryFailure("invalid_request")
                length = int(self.headers["Content-Length"])
                if not 0 < length <= MAX_REQUEST:
                    raise MemoryFailure("invalid_request")
                with application.ledger.transaction() as db:
                    row = db.execute("SELECT rpc_key FROM clients WHERE token_hash=?", (identity,)).fetchone()
                if row is None:
                    raise MemoryFailure("permission_denied")
                key = row["rpc_key"]
                envelope = self.rfile.read(length)
                decoded = open_envelope(key, REQUEST, identity, envelope)
                request = json.loads(decoded)
                if (not isinstance(request, dict) or set(request) != {"token", "op", "args"}
                        or not isinstance(request["op"], str) or not isinstance(request["args"], dict)
                        or not hmac.compare_digest(Ledger._token_hash(request["token"]), identity)):
                    raise MemoryFailure("invalid_request")
            except (MemoryFailure, TypeError, ValueError, TimeoutError, RecursionError):
                self._reply(403)
                return
            except (sqlite3.Error, OSError):
                self._reply(503)
                return
            try:
                body = {"result": application.dispatch(request["token"], request["op"], request["args"])}
            except MemoryFailure as failure:
                body = {"error": str(failure)}
            except (ValueError, RecursionError):
                body = {"error": "invalid_request"}
            except (sqlite3.Error, OSError):
                body = {"error": "storage_unavailable"}
            self._reply(200, seal(key, RESPONSE, identity, encode(body).encode(), request_nonce=envelope[:NONCE_SIZE]))

    return ThreadingHTTPServer(("127.0.0.1", port), Handler)


class Client:
    def __init__(self, port: int, token: str):
        if type(port) is not int or not 0 < port <= 65535:
            raise MemoryFailure("invalid_port")
        self.endpoint = f"http://127.0.0.1:{port}/rpc"
        self.token = token
        self.identity = Ledger._token_hash(token)
        self.key = shared_key(token)

    def call(self, operation: str, **args: Any) -> Any:
        payload = encode({"token": self.token, "op": operation, "args": args}).encode()
        envelope = seal(self.key, REQUEST, self.identity, payload)
        if len(envelope) > MAX_REQUEST:
            raise MemoryFailure("invalid_request")
        request = Request(self.endpoint, data=envelope,
                          headers={"Content-Type": "application/octet-stream", "X-Evernook-Client": self.identity.hex()})
        try:
            with build_opener(ProxyHandler({}), NoRedirect()).open(request, timeout=10) as response:
                reply = response.read(MAX_REQUEST + 1)
                if len(reply) > MAX_REQUEST:
                    raise MemoryFailure("invalid_response")
            result = json.loads(open_envelope(
                self.key, RESPONSE, self.identity, reply, request_nonce=envelope[:NONCE_SIZE]))
        except HTTPError as error:
            error.close()
            raise MemoryFailure("peer_authentication_failed") from None
        except MemoryFailure:
            raise
        except (OSError, URLError, ValueError, KeyError, TypeError):
            raise MemoryFailure("service_unavailable") from None
        if not isinstance(result, dict):
            raise MemoryFailure("invalid_response")
        if "error" in result:
            raise MemoryFailure(result["error"])
        if "result" not in result:
            raise MemoryFailure("invalid_response")
        return result["result"]


def serve(root: Path, port: int, config: Path | None = None) -> None:
    router = ModelRouter.from_file(config) if config else ModelRouter()
    app = Application(Ledger(root), router)
    stop = StopEvent()
    workers: list[Thread] = []

    def background() -> None:
        while not stop.is_set():
            try:
                if "dream" in router.providers:
                    app.meditation.queue_daily(scheduled=True)
                app.meditation.run_due(automatic=True)
            except (MemoryFailure, sqlite3.Error):
                # Jobs retain retry status. The server never logs dialogue or provider payloads.
                pass
            stop.wait(5)

    def maintenance() -> None:
        while not stop.is_set():
            try:
                app.memory.flush_heat()
                app.memory.export_views(automatic=True)
            except (MemoryFailure, sqlite3.Error, OSError):
                pass
            stop.wait(15)

    def maintain_ann() -> None:
        while not stop.is_set():
            for privacy in (Privacy.NORMAL, Privacy.PRIVATE):
                if stop.is_set() or router.selected("embedding", privacy) is None:
                    continue
                try:
                    app.vectors.rebuild(privacy, max_new=32)
                except (MemoryFailure, sqlite3.Error, OSError, RuntimeError, ValueError):
                    pass
            stop.wait(30)

    with server_for(app, port) as server:
        workers.append(Thread(target=maintenance, name="evernook-maintenance", daemon=True))
        if {"micro", "dream"} & router.providers.keys():
            workers.append(Thread(target=background, name="evernook-meditation", daemon=True))
        if "embedding" in router.providers:
            workers.append(Thread(target=maintain_ann, name="evernook-ann", daemon=True))
        for worker in workers:
            worker.start()
        try:
            server.serve_forever()
        finally:
            stop.set()
            for worker in workers:
                worker.join(timeout=1)
            app.memory.flush_heat()
