from http.client import HTTPConnection
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread
from unittest import TestCase

from evernook import Event, EvidenceRef, Ledger, Privacy
from evernook.memory import Draft, Memory
from evernook.watch import snapshot, viewer_server


class WatchTests(TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.ledger = Ledger.create(Path(temp.name) / "ledger")
        self.writer = self.ledger.pair("fixture", {"capture"})

    def test_snapshot_tracks_sources_and_current_fact_after_revision(self):
        self.assertEqual(snapshot(self.ledger), {"memories": [], "evidence": []})
        memory = Memory(self.ledger)

        def record(slot, text):
            key = self.ledger.capture(self.writer, Event("demo", slot, "user", text))
            return EvidenceRef(key, 0, len(text), text)

        first = record("old", "合成展会在东门")
        fact = memory.propose(Draft("fact", "gate", first.quote, (first,)))
        memory.owner_decide(fact, accept=True)
        item = memory.propose(Draft("active", "meet", "到东门集合", (first,), fact_versions=(fact,)))
        memory.owner_decide(item, accept=True)
        self.ledger.capture(self.writer, Event("demo", "private", "user", "仅本机 PVT", privacy=Privacy.PRIVATE))
        proposed = memory.propose(Draft("soul", "voice", "等待批准", (first,)))
        before = snapshot(self.ledger)
        self.assertEqual([row["id"] for row in before["memories"]], [item, fact])
        self.assertEqual(before["memories"][0]["sources"][0]["quote"], first.quote)
        self.assertNotIn(proposed, str(before))
        self.assertNotIn("PVT", str(before))
        changed = record("new", "现在改到西门")
        revision = memory.propose(Draft("fact", "gate", changed.quote, (changed,), action="change", target=fact))
        memory.owner_decide(revision, accept=True)
        self.assertEqual([row["id"] for row in snapshot(self.ledger)["memories"]], [revision])
        self.ledger.hide(changed.id)
        after = snapshot(self.ledger)
        self.assertFalse(after["memories"])
        self.assertEqual([r["text"] for r in after["evidence"]], [first.quote])

    def test_only_local_authenticated_reader_gets_snapshot(self):
        with viewer_server(self.ledger, "fixture-access") as server:
            thread = Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                def read(path, headers):
                    conn = HTTPConnection("127.0.0.1", server.server_port, timeout=3)
                    try:
                        conn.request("GET", path, headers=headers)
                        response = conn.getresponse()
                        return response.status, response.read(), response.getheader("Cache-Control")
                    finally:
                        conn.close()

                auth = {"Authorization": "Bearer fixture-access"}
                self.assertEqual(read("/snapshot", {})[0], 403)
                self.assertEqual(read("/snapshot", {**auth, "Origin": "https://example.org"})[0], 403)
                self.assertEqual(read("/snapshot", {**auth, "Host": "example.org"})[0], 403)
                self.assertEqual(read("/snapshot", auth), (200, b'{"evidence":[],"memories":[]}', "no-store"))
                self.assertEqual(read("/rpc", auth)[0], 404)
                self.assertNotIn(b"fixture-access", read("/", {})[1])
            finally:
                server.shutdown()
                thread.join()
