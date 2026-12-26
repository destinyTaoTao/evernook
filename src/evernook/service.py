"""Authenticated loopback host service. Owner-only operations use the local CLI."""

from collections.abc import Callable, Iterator
from contextlib import contextmanager
from datetime import datetime, timedelta
import errno
import hmac
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import re
import socket
import sqlite3
import sys
from threading import Event as StopEvent, Thread
from typing import Any, cast
from urllib.error import HTTPError, URLError
from urllib.request import ProxyHandler, Request, build_opener

from . import topics
from .browse import browse
from .catalog import readable_memory
from .ledger import Ledger
from .meditation import Meditation
from .memory import DEFAULT_BUDGET, Memory
from .models import Event, MemoryFailure, Privacy, bounded_text, encode, identifier, timestamp
from .platform.loopback import LoopbackHTTPServer
from .prompt import is_fact_key
from .providers import ModelRouter, NoRedirect, source_span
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
                exclude_evidence: str | None = None, topic: str | None = None,
                matched_profiles: bool = False) -> dict[str, Any]:
        bounded_text(query, 4096, empty=True)
        if type(egress) is not bool or (egress and credential_signal(query)):
            raise MemoryFailure("unsafe_query")
        if type(remote_embedding) is not bool or (remote_embedding and not egress):
            raise MemoryFailure("invalid_remote_embedding")
        if type(matched_profiles) is not bool:
            raise MemoryFailure("invalid_matched_profiles")
        if exclude_evidence is not None:
            identifier(exclude_evidence)
        with self.ledger.transaction() as db:
            _, scopes = self.ledger.authorize(db, token, "recall")
        if topic is not None:
            topics.validate(topic)
        # A query from an explicitly local-only request must never use a remote provider.
        # The ANN itself only uses providers attested as local by trusted configuration.
        # Private queries do not target the normal index.
        vector_ids = (self.vectors.search(query, private=not egress and "private" in scopes,
                                          allow_remote=remote_embedding)
                      if not credential_signal(query) else [])
        return self.memory.context(token, query, budget=budget, deep=deep, vector_ids=vector_ids, egress=egress,
                                   exclude_evidence=exclude_evidence, topic=topic, matched_profiles=matched_profiles)

    def _read_ceiling(self, db: sqlite3.Connection, token: str, budget: int, egress: bool) -> int:
        _, scopes = self.ledger.authorize(db, token, "recall")
        if type(budget) is not int or not 512 <= budget <= 65536 or type(egress) is not bool:
            raise MemoryFailure("invalid_arguments")
        return int(not egress and "private" in scopes)

    def memory_map(self, token: str, *, budget: int = 4096, egress: bool = True) -> dict[str, Any]:
        with self.ledger.transaction() as db:
            ceiling = self._read_ceiling(db, token, budget, egress)
            return topics.bounded_index(topics.index(db, ceiling, timestamp(), preview=True, egress=egress), budget)

    def _add_quotes(self, db: sqlite3.Connection, result: dict[str, Any], memory_id: str,
                    ceiling: int, budget: int, egress: bool, *, reserve: int = 1) -> bool:
        all_fit = True
        for ref in db.execute("""SELECT e.id,e.role,e.occurred,e.body,r.start,r.end FROM refs r
                JOIN evidence e ON e.id=r.evidence WHERE r.memory=? AND e.hidden=0 AND e.privacy<=?
                ORDER BY e.occurred,e.id,r.start,r.end""", (memory_id, ceiling)):
            try:
                quote = source_span(ref["body"], ref["start"], ref["end"], egress)
            except MemoryFailure:
                result["truncated"] = True
                all_fit = False
                continue
            item = {"id": ref["id"], "role": ref["role"], "occurred_at": ref["occurred"],
                    "start": ref["start"], "end": ref["end"], "text": quote}
            if not self.memory._add(result, "quotes", item, budget, budget, egress=egress, reserve=reserve):
                all_fit = False
        return all_fit

    def _add_fact_with_quotes(self, db: sqlite3.Connection, result: dict[str, Any], item: dict[str, Any],
                              ceiling: int, budget: int, egress: bool) -> None:
        # Measure using the actual response and the shorter status of a partial result.
        result["truncated"] = True
        if egress:
            try:
                self.memory._egress_item("items", item)
            except MemoryFailure:
                return
        result["fact"] = item
        if len(encode(result).encode()) > budget:
            result["fact"] = None
            return
        if self._add_quotes(db, result, item["id"], ceiling, budget, egress, reserve=0):
            result["truncated"] = False
            if len(encode(result).encode()) > budget:
                result["truncated"] = True
                if result["quotes"]:
                    result["quotes"].pop()
                else:
                    result["fact"] = None

    def read_topic(self, token: str, topic: str, *, budget: int = 8192, egress: bool = True,
                   memory_id: str | None = None) -> dict[str, Any]:
        result: dict[str, Any] = {"topic": topics.validate(topic), "items": [], "truncated": False}
        with self.ledger.transaction() as db:
            ceiling = self._read_ceiling(db, token, budget, egress)
            if memory_id is not None:
                result["quotes"] = []
                if not topics.contains_current(db, ceiling, timestamp(), topic, identifier(memory_id)):
                    return result
                self._add_quotes(db, result, memory_id, ceiling, budget, egress)
                return result
            for position, row in enumerate(topics.items(db, ceiling, timestamp(), topic)):
                if position == 50:
                    result["truncated"] = True
                    break
                self.memory._add(result, "items", self.memory._item(db, row), budget, budget, egress=egress)
        return result

    def read_fact(self, token: str, slot: str, *, valid_at: str | None = None, known_at: str | None = None,
                  previous: bool = False, include_quotes: bool = False, budget: int = 8192,
                  egress: bool = True) -> dict[str, Any]:
        identifier(slot)
        if type(previous) is not bool or type(include_quotes) is not bool:
            raise MemoryFailure("invalid_arguments")
        result: dict[str, Any] = {"fact": None, "truncated": False}
        if include_quotes:
            result["quotes"] = []
        effective, known = timestamp(valid_at), timestamp(known_at)
        with self.ledger.transaction() as db:
            ceiling = self._read_ceiling(db, token, budget, egress)
            if is_fact_key(slot):
                anchor = readable_memory(db, ceiling, slot[5:])
                if anchor is None or anchor["kind"] != "fact" or anchor["state"] != "active":
                    return result
                slot = anchor["slot"]
            row = self.memory._fact(db, slot, effective, known, ceiling)
            if row is None or readable_memory(db, ceiling, row["id"]) is None:
                return result
            if previous:
                # Query effective time just before this version. Following target directly
                # could resurrect a corrected statement that was never true.
                try:
                    before = datetime.fromisoformat(row["valid"]) - timedelta(microseconds=1)
                except OverflowError:
                    return result
                effective = timestamp(before.isoformat())
                row = self.memory._fact(db, slot, effective, known, ceiling)
                if (row is None or row["action"] in {"dispute", "retract"}
                        or readable_memory(db, ceiling, row["id"]) is None):
                    return result
            item = self.memory._item(db, row)
            if include_quotes:
                self._add_fact_with_quotes(db, result, item, ceiling, budget, egress)
                return result
            frame: dict[str, Any] = {"items": [], "truncated": False}
            self.memory._add(frame, "items", item, budget, budget, egress=egress)
            result.update(fact=next(iter(frame["items"]), None), truncated=frame["truncated"])
        return result

    def capture(self, token: str, *, receipt_details: bool = False, **payload: Any) -> dict[str, Any]:
        if type(receipt_details) is not bool:
            raise MemoryFailure("invalid_arguments")
        tier = payload.get("privacy", 0)
        if type(tier) is not int or not 0 <= tier <= 2:
            raise MemoryFailure("invalid_privacy")
        payload["privacy"] = Privacy(tier)
        key, created, normal_visible = self.ledger.capture_result(token, Event(**payload))
        result: dict[str, Any] = {"id": key, "saved": True}
        if receipt_details:
            result.update(created=created, normal_visible=normal_visible)
        return result

    def dispatch(self, token: str, operation: str, arguments: dict[str, Any]) -> Any:
        if operation == "browse":
            with self.ledger.transaction() as db:
                db.execute("PRAGMA query_only=ON")
                _, scopes = self.ledger.authorize(db, token, "browse")
                return browse(db, int("private" in scopes), "browse_jobs" in scopes, arguments)
        methods: dict[str, Callable[..., Any]] = {
            "capture": self.capture,
            "capture.turn": self.ledger.capture_turn,
            "capture.receipt": self.ledger.capture_receipt,
            "stream.append": self.ledger.append_stream,
            "stream.read": self.ledger.read_stream,
            "pin": self.ledger.pin,
            "evidence": self.ledger.read,
            "context": self.context,
            "read_topic": self.read_topic,
            "memory_map": self.memory_map,
            "read_fact": self.read_fact,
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


class _RPCServer(LoopbackHTTPServer):
    # Darwin needs SO_REUSEADDR to restart during TIME_WAIT. Keep a single listener.
    allow_reuse_address = sys.platform == "darwin"

    def server_bind(self) -> None:
        if hasattr(socket, "SO_EXCLUSIVEADDRUSE"):
            self.socket.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
        super().server_bind()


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
            try:
                self.end_headers()
                self.wfile.write(body)
            except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
                # A capture may already be committed. Only the client can retry by source.
                self.close_connection = True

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

    return _RPCServer(("127.0.0.1", port), Handler)


class Client:
    def __init__(self, port: int, token: str, *, timeout: float = 10):
        if type(port) is not int or not 0 < port <= 65535:
            raise MemoryFailure("invalid_port")
        self.endpoint = f"http://127.0.0.1:{port}/rpc"
        self.timeout = timeout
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
            with build_opener(ProxyHandler({}), NoRedirect()).open(request, timeout=self.timeout) as response:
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
    with host(Ledger(root), port, router) as server:
        server.serve_forever()


@contextmanager
def host(ledger: Ledger, port: int, router: ModelRouter) -> Iterator[ThreadingHTTPServer]:
    """Keep maintenance and any explicitly configured workers tied to the server lifetime."""
    app = Application(ledger, router)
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

    try:
        server = server_for(app, port)
    except OSError as exc:
        if exc.errno in (errno.EADDRINUSE, errno.EACCES):
            raise MemoryFailure(f"port_in_use_or_reserved 127.0.0.1:{port}") from None
        raise
    with server:
        workers.append(Thread(target=maintenance, name="evernook-maintenance", daemon=True))
        if {"micro", "dream"} & router.providers.keys():
            workers.append(Thread(target=background, name="evernook-meditation", daemon=True))
        if "embedding" in router.providers:
            workers.append(Thread(target=maintain_ann, name="evernook-ann", daemon=True))
        for worker in workers:
            worker.start()
        try:
            yield server
        finally:
            stop.set()
            for worker in workers:
                worker.join(timeout=1)
            app.memory.flush_heat()
