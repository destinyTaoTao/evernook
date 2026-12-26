from contextlib import ExitStack
from datetime import datetime
from http.client import HTTPConnection
import json
from pathlib import Path
from socket import MSG_PEEK
from tempfile import TemporaryDirectory
from threading import Thread
from unittest import TestCase

from evernook import Event, EvidenceRef, Ledger, Privacy
from evernook.memory import Draft, Memory
from evernook.models import MemoryFailure
from evernook.service import Application, Client, server_for
from evernook.watch import viewer_server


class BrowseHostTests(TestCase):
    def setUp(self):
        stack = self.enterContext(ExitStack())
        self.ledger = Ledger.create(Path(stack.enter_context(TemporaryDirectory())) / "fixture")
        self.writer = self.ledger.pair("source", {"capture"})
        service = stack.enter_context(server_for(Application(self.ledger), 0))
        viewer = stack.enter_context(viewer_server(self.ledger, "watch-test"))
        for server in (service, viewer):
            worker = Thread(target=server.serve_forever, daemon=True)
            worker.start()
            stack.callback(worker.join)
            stack.callback(server.shutdown)
        self.port = service.server_port
        self.viewer = viewer.server_port
        self.reader = Client(self.port, self.ledger.pair("viewer", {"browse"}))

    def post(self, args, **headers):
        conn = HTTPConnection("127.0.0.1", self.viewer, timeout=4)
        try:
            conn.request("POST", "/query", json.dumps(args),
                         {"Content-Type": "application/json", "Authorization": "Bearer watch-test", **headers})
            response = conn.getresponse()
            raw = response.read()
            return response.status, json.loads(raw) if raw else None
        finally:
            conn.close()

    def test_large_graph_fits_rpc_and_web_without_partial_provenance(self):
        memory = Memory(self.ledger)
        with self.ledger.transaction(write=True) as db:
            for i in range(60):
                refs = []
                for j in range(7):
                    text = f"合成记录{i}-{j}。" + "青山绿水" * 70
                    event = Event("demo", f"sample-{i}-{j}", "user", text)
                    eid, _, _ = self.ledger._capture(db, self.writer, "source", event, idle=None)
                    refs.append(EvidenceRef(eid, 0, len(text), text))
                memory._propose(db, Draft("episode", f"set-{i}", "合成摘要", (refs[0],)),
                                materialize=True, basis=frozenset(r.id for r in refs))
        graph = self.reader.call("browse", resource="graph")
        self.assertEqual(self.post({"resource": "graph"}), (200, graph))
        self.assertTrue(graph["truncated"])
        self.assertEqual(graph["total_memories"], 60)
        self.assertTrue(0 < graph["shown_memories"] < 60)
        nodes = {n["id"] for n in graph["nodes"]}
        self.assertEqual({e[k] for e in graph["edges"] for k in ("source", "target")}, nodes)
        for node in graph["nodes"]:
            if node["type"] == "topic":
                self.assertEqual(node["count"], graph["shown_memories"])
            if node["type"] == "memory":
                links = [e["relation"] for e in graph["edges"] if e["target"] == node["id"]]
                self.assertEqual((links.count("cite"), links.count("basis")), (1, 6))

    def test_literal_search_projects_the_same_long_hit_over_web_and_rpc(self):
        before = "一页📚" * 250
        hit = "图纸_A%Xe-9"
        text = before + hit + "。<b>只作文本</b>" + "样例" * 220
        wanted = self.ledger.capture(self.writer, Event("one", "hit", "user", text))
        self.ledger.capture(self.writer, Event("one", "near", "user", "图纸.BA2Xe-9"))
        self.ledger.capture(self.writer, Event("one", "private", "user", text, privacy=Privacy.PRIVATE))
        self.ledger.capture(self.writer, Event("two", "other", "user", text))
        args = dict(resource="evidence", search="图纸_a%xE-9", session="one", entry="source",
                    day=datetime.now().astimezone().date().isoformat())
        status, page = self.post(args)
        self.assertEqual(status, 200)
        self.assertEqual(self.reader.call("browse", **args), page)
        self.assertEqual(page["total"], 1)
        row, = page["items"]
        self.assertEqual(row["id"], wanted)
        self.assertTrue(row["clipped"])
        self.assertLessEqual(len(row["text"]), 600)
        self.assertIn(hit, row["text"])
        self.assertEqual(row["text"], text[row["text_start"]:row["text_start"] + len(row["text"])])
        self.assertEqual((row["match_start"], row["match_end"]), (len(before), len(before) + len(hit)))
        self.assertNotIn("search", page)
        self.ledger.hide(wanted)
        self.assertEqual(self.post(args)[1]["items"], [])
        self.assertEqual(self.reader.call("browse", **args)["total"], 0)
        for invalid in (" ", "\0", "字" * 121, None, True, ["A"], "\udfff"):
            self.assertEqual(self.post({**args, "search": invalid})[0], 400)
        self.assertEqual(self.post(dict(resource="sessions", search="x"))[0], 400)
        self.assertEqual(self.post(dict(resource="evidence", search="' OR 1=1 --"))[1]["total"], 0)

    def test_two_consumers_first_page_then_replay_interleaved_insert_and_withdrawal(self):
        ids = [self.ledger.capture(self.writer, Event("one", str(i), "user", f"fixture {i}")) for i in range(45)]
        self.ledger.capture(self.writer, Event("two", "private", "user", "private text", privacy=Privacy.PRIVATE))
        args = {"resource": "evidence", "limit": 10}
        first = self.reader.call("browse", **args)
        status, via_web = self.post(args)
        self.assertEqual(status, 200)
        self.assertEqual(first, via_web)
        self.assertEqual(first["total"], 45)
        offline_pages = via_web
        offline_ids = {row["id"] for row in offline_pages["items"]}
        while offline_pages["next_cursor"] is not None:
            status, offline_pages = self.post({**args, "cursor":offline_pages["next_cursor"]})
            self.assertEqual(status, 200)
            offline_ids.update(row["id"] for row in offline_pages["items"])
        self.assertEqual(len(offline_ids), 45)
        withdrawn = first["items"][0]["id"]
        deleted = first["items"][1]["id"]
        self.ledger.hide(withdrawn)
        self.ledger.hide(deleted, purge=True)
        added = self.ledger.capture(self.writer, Event("two", "new", "user", "new fixture"))

        found = {row["id"] for row in first["items"]}
        page = first
        while page["next_cursor"] is not None:
            page = self.reader.call("browse", **args, cursor=page["next_cursor"])
            for row in page["items"]:
                self.assertNotIn(row["id"], found)
                found.add(row["id"])
        def replay(cache, cursor, call, limit):
            while True:
                delta = call({"resource":"changes", "cursor":cursor, "limit":limit})
                for event in delta["items"]:
                    if event["resource"] == "evidence":
                        if event["operation"] == "remove":
                            cache.discard(event["id"])
                        else:
                            cache.add(event["id"])
                cursor = delta["next_cursor"]
                if not delta["has_more"]:
                    return cache

        # The second reader went offline with its own complete pre-change copy.
        expected = (set(ids) - {withdrawn, deleted}) | {added}
        self.assertEqual(replay(found, first["checkpoint"], lambda args: self.reader.call("browse", **args), 1), expected)
        self.assertEqual(replay(offline_ids, via_web["checkpoint"], lambda args: self.post(args)[1], 2), expected)
        self.assertEqual(self.post({"resource":"evidence", "day":datetime.now().astimezone().date().isoformat()})[1]["total"], 44)
        self.assertEqual(self.post({"resource":"evidence_detail", "id":withdrawn})[0], 400)

    def test_rejected_post_sends_empty_denial_before_receiving_the_body(self):
        body = b'{"resource":"sessions"}'
        for denied in ({"Origin": "https://example.org"}, {"Authorization": "Bearer other"}):
            with self.subTest(header=next(iter(denied))):
                conn = HTTPConnection("127.0.0.1", self.viewer, timeout=4)
                try:
                    conn.putrequest("POST", "/query")
                    conn.putheader("Content-Type", "application/json")
                    conn.putheader("Content-Length", str(len(body)))
                    for key, value in {"Authorization": "Bearer watch-test", **denied}.items():
                        conn.putheader(key, value)
                    conn.endheaders()
                    # The rejection must already be on the wire. A client
                    # sending the body separately must still see that status.
                    self.assertEqual(conn.sock.recv(1, MSG_PEEK), b"H")
                    conn.send(body)
                    response = conn.getresponse()
                    self.assertEqual((response.status, response.read()), (403, b""))
                finally:
                    conn.close()
        self.assertEqual(self.post({"resource": "sessions"})[0], 200)

    def test_rejection_closes_even_if_the_client_never_sends_its_declared_body(self):
        conn = HTTPConnection("127.0.0.1", self.viewer, timeout=4)
        try:
            conn.putrequest("POST", "/query")
            conn.putheader("Content-Length", "24")
            conn.endheaders()
            # HTTPConnection closes its end on an HTTP/1.0 response. Keep a
            # handle open to check that the server ends the exchange itself.
            with conn.sock.dup() as peer:
                response = conn.getresponse()
                self.assertEqual((response.status, response.read()), (403, b""))
                peer.settimeout(2)
                self.assertEqual(peer.recv(1), b"")
        finally:
            conn.close()

    def test_dedicated_browse_scope_and_terminal_jobs_gate(self):
        with self.assertRaisesRegex(MemoryFailure, "permission_denied"):
            Client(self.port, self.ledger.pair("recall", {"recall"})).call("browse", resource="sessions")
        with self.assertRaisesRegex(MemoryFailure, "permission_denied"):
            self.reader.call("capture", session="bad", source="bad", role="user", text="bad")
        with self.assertRaisesRegex(MemoryFailure, "permission_denied"):
            self.reader.call("browse", resource="runs")
        self.assertEqual(self.post({"resource":"runs"})[0], 403)
        self.assertEqual(self.post({"resource":"evidence","ceiling":1})[0], 400)
        self.assertEqual(self.post({"resource":"sessions"}, Authorization="Bearer other")[0], 403)
        self.assertEqual(self.post({"resource":"sessions"}, Origin="https://example.org")[0], 403)
        private_id = self.ledger.capture(self.writer, Event("two", "private", "user", "private", privacy=Privacy.PRIVATE))
        reader = Client(self.port,self.ledger.pair("owner-diagnostics", {"browse","private","browse_jobs"}))
        self.assertEqual(reader.call("browse",resource="evidence_detail",id=private_id)["text"], "private")
        self.assertEqual(reader.call("browse",resource="runs")["total"], 0)
        self.assertEqual(self.post({"resource":"evidence_detail","id":private_id})[0], 400)
        status, web_graph = self.post({"resource": "graph"})
        self.assertEqual(status, 200)
        self.assertEqual(self.reader.call("browse", resource="graph"), web_graph)
        self.assertNotIn("private", json.dumps(web_graph))
