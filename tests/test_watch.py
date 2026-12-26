from datetime import UTC, datetime, time, timedelta
from http.client import HTTPConnection
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread
from unittest import TestCase
from unittest.mock import patch

from evernook import Event, EvidenceRef, Ledger, Privacy
from evernook.memory import Draft, Memory
from evernook.meditation import Meditation
from evernook.providers import ModelRouter, Provider
from evernook.watch import snapshot, viewer_server
from evernook import dream_schedule


class WatchTests(TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.ledger = Ledger.create(Path(temp.name) / "ledger")
        self.writer = self.ledger.pair("fixture", {"capture"})

    def test_snapshot_tracks_sources_and_current_fact_after_revision(self):
        blank = snapshot(self.ledger)
        for key in ("memories", "evidence", "reviews"):
            self.assertEqual(blank[key], [])
        self.assertEqual([r["count"] for r in blank["activity"]], [0] * 7)
        self.assertNotIn("diagnostics", blank)
        self.assertNotIn("dream_at", blank)
        self.assertEqual(blank["pending_total"], 0)
        self.assertEqual(snapshot(self.ledger, jobs=True)["dream_at"], "21:00")
        self.assertEqual(snapshot(self.ledger, jobs=True)["diagnostics"], {"jobs": {}, "recent": []})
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
        self.assertEqual(before["pending_total"], 1)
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

    def test_overview_lists_only_sources_that_delivered_visible_dialogue(self):
        second = self.ledger.pair("agent-two", {"capture"})
        other = self.ledger.pair("private-only", {"capture"})
        self.ledger.capture(other, Event("p", "one", "user", "私有", privacy=Privacy.PRIVATE))
        self.assertEqual(snapshot(self.ledger, previews=False)["entries"], [])
        first = self.ledger.capture(self.writer, Event("one", "first", "user", "展览安排"))
        self.ledger.capture(self.writer, Event("one", "second", "assistant", "已收到"))
        self.ledger.capture(self.writer, Event("two", "same", "user", "另一份展品"))
        Memory(self.ledger).owner_decide(Memory(self.ledger).propose(Draft(
            "fact", "exhibit", "有展览安排", (EvidenceRef(first, 0, 4, "展览安排"),))), accept=True)
        latest = self.ledger.capture(second, Event("test", "reply", "assistant", "合成材料"))
        view = snapshot(self.ledger, previews=False)
        self.assertEqual(view["entry_total"], 2)
        self.assertEqual([(e["entry"], e["count"], e["sessions"]) for e in view["entries"]],
                         [("agent-two", 1, 1), ("fixture", 3, 2)])
        self.assertNotIn("private-only", str(view))
        self.assertNotIn("合成材料", str(view))
        self.assertNotIn("@owner", str(view))
        self.ledger.hide(latest)
        self.assertEqual(snapshot(self.ledger, previews=False)["entry_total"], 1)
        for n in range(9):
            token = self.ledger.pair(f"agent-{n}", {"capture"})
            self.ledger.capture(token, Event("test", "one", "user", "合成批次"))
        view = snapshot(self.ledger, previews=False)
        self.assertEqual(view["entry_total"], 10)
        self.assertEqual(len(view["entries"]), 6)
        self.assertEqual(view["entries"][0]["entry"], "agent-8")

    def test_overview_pending_count_follows_visibility_and_schedule_is_privileged(self):
        memory = Memory(self.ledger)
        for privacy in (Privacy.NORMAL, Privacy.PRIVATE):
            text = "合成画像建议"
            key = self.ledger.capture(self.writer, Event("fixture", privacy.name, "user", text, privacy=privacy))
            memory.propose(Draft("user", privacy.name, text, (EvidenceRef(key, 0, len(text), text),)))
            if privacy == Privacy.NORMAL:
                normal = key
        self.assertEqual(snapshot(self.ledger, previews=False)["pending_total"], 1)
        self.ledger.hide(normal)
        self.assertEqual(snapshot(self.ledger, previews=False)["pending_total"], 0)
        self.ledger.ensure_tables(dream_schedule.TABLE)
        for at in ("02:15", None):
            dream_schedule.set_time(self.ledger, at, datetime.now().astimezone())
            self.assertEqual(snapshot(self.ledger, jobs=True)["dream_at"], at)
            self.assertNotIn("dream_at", snapshot(self.ledger))

    def test_viewer_uses_browser_reachable_dynamic_port_and_retries_busy_bind(self):
        from secrets import randbelow
        attempts = []

        with viewer_server(self.ledger, "occupied") as occupied:
            def choose(limit):
                offset = randbelow(limit) if attempts else occupied.server_port - 49152
                attempts.append(49152 + offset)
                return offset

            with patch("evernook.watch.secrets.randbelow", side_effect=choose):
                with viewer_server(self.ledger, "fixture") as server:
                    self.assertEqual(server.server_address[0], "127.0.0.1")
                    self.assertTrue(49152 <= server.server_port <= 65535)
                    self.assertNotEqual(server.server_port, occupied.server_port)
                    self.assertEqual(server.server_port, attempts[-1])
        self.assertGreaterEqual(len(attempts), 2)
        self.assertTrue(all(49152 <= port <= 65535 for port in attempts))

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
                status, body, cache = read("/snapshot", auth)
                self.assertEqual((status, cache), (200, "no-store"))
                self.assertEqual(json.loads(body), snapshot(self.ledger))
                self.assertEqual(read("/snapshot?jobs=1", auth)[0], 404)
                self.assertEqual(read("/rpc", auth)[0], 404)
                self.assertEqual(read("/graph.js", {})[0], 200)
                self.assertNotIn(b"fixture-access", read("/", {})[1])
            finally:
                server.shutdown()
                thread.join()

    def test_activity_counts_local_receipt_days_beyond_recent_list(self):
        today = datetime.now().astimezone().date()
        start = datetime.combine(today - timedelta(days=6), time.min).astimezone(UTC)
        ids = []
        for i in range(34):
            ids.append(self.ledger.capture(self.writer, Event("sample", str(i), "user", "同一句样例", "2020-01-01T00:00:00Z")))
        with self.ledger.transaction(write=True) as db:
            for key, when in zip(ids, (start - timedelta(microseconds=1), start)):
                db.execute("UPDATE evidence SET recorded=? WHERE id=?", (when.isoformat(timespec="microseconds"), key))
        self.ledger.hide(ids[-1])
        self.ledger.capture(self.writer, Event("sample", "private", "user", "私密标记", privacy=Privacy.PRIVATE))
        view = snapshot(self.ledger)
        self.assertEqual(len(view["evidence"]), 30)
        self.assertEqual(view["activity"][0], {"day": (today - timedelta(days=6)).isoformat(), "count": 1})
        self.assertEqual(view["activity"][-1], {"day": today.isoformat(), "count": 31})

    def test_model_output_review_distinguishes_saved_drafts_from_adoption(self):
        router = ModelRouter({"micro": {"local": Provider("http://127.0.0.1:19001", "fixture")}})
        worker = Meditation(self.ledger, router)
        text = "样纸展台开在东门。"
        key = self.ledger.capture(self.writer, Event("show", "first", "user", text))
        source = [{"id": key, "quote": text}]
        worker.end_session(self.writer, "show")
        with patch.object(router, "summarize", return_value=[
                {"kind":"episode", "slot":"visit", "text":"确认了展台位置。", "sources":source},
                {"kind":"fact", "slot":"gate", "text":text, "sources":source}]):
            self.assertEqual(worker.run_due(), "completed")
        view = snapshot(self.ledger, jobs=True)
        self.assertEqual(view["diagnostics"]["recent"][0]["accepted"], 2)
        auto, = view["reviews"]
        self.assertFalse(auto["confirmed"])
        self.assertEqual(auto["sources"][0]["quote"], text)
        pending, = worker.memory.owner_pending_ids()
        worker.memory.owner_decide(pending, accept=True)
        view = snapshot(self.ledger)
        self.assertTrue(next(row for row in view["reviews"] if row["kind"] == "fact")["confirmed"])
        self.assertEqual(sum(row["count"] for row in view["activity"]), 1)
        self.assertEqual({row["state"] for row in view["reviews"]}, {"current"})
        update = "展台改到北门。"
        new = self.ledger.capture(self.writer, Event("show", "new", "user", update))
        current = worker.memory.propose(Draft("fact", "gate", update, (EvidenceRef(new, 0, len(update), update),),
                                              action="change", target=pending))
        worker.memory.owner_decide(current, accept=True)
        self.assertEqual(next(row["state"] for row in snapshot(self.ledger)["reviews"]
                              if row["id"] == pending), "historical")
        self.ledger.hide(key)
        self.assertFalse(snapshot(self.ledger)["reviews"])

    def test_review_respects_uncited_inputs_and_private_model_batches(self):
        router = ModelRouter({"micro": {"local": Provider("http://127.0.0.1:19001", "fixture")}})
        worker = Meditation(self.ledger, router)
        for session, privacy in (("public", Privacy.NORMAL), ("personal", Privacy.PRIVATE)):
            text = "样本来源 " + session
            key = self.ledger.capture(self.writer, Event(session, "a", "user", text, privacy=privacy))
            other = self.ledger.capture(self.writer, Event(session, "b", "user", "补充输入", privacy=privacy))
            if privacy == Privacy.NORMAL:
                uncited = other
            worker.end_session(self.writer, session)
            with patch.object(router, "summarize", return_value=[{"kind": "episode", "slot": "notes", "text": text,
                              "sources": [{"id": key, "quote": text}]}]):
                self.assertEqual(worker.run_due(), "completed")
        self.assertEqual([r["text"] for r in snapshot(self.ledger)["reviews"]], ["样本来源 public"])
        self.ledger.hide(uncited)
        for jobs in (False, True):
            view = snapshot(self.ledger, jobs=jobs)
            self.assertEqual(view["reviews"], [])
            self.assertNotIn("样本来源 personal", str(view))

    def test_overview_counts_a_commit_just_before_opening_the_snapshot(self):
        from evernook.local import _running

        memory = Memory(self.ledger)
        transaction = self.ledger.transaction
        inserted = False

        def concurrent_commit(**kwargs):
            nonlocal inserted
            if not inserted:
                inserted = True
                memory.note("并发入账的合成手记")
            return transaction(**kwargs)

        with viewer_server(self.ledger, "test") as server, _running(server):
            conn = HTTPConnection("127.0.0.1", server.server_port, timeout=5)
            self.addCleanup(conn.close)
            headers = {"Authorization": "Bearer test"}
            with patch.object(self.ledger, "transaction", side_effect=concurrent_commit):
                conn.request("GET", "/overview", headers=headers)
                response = conn.getresponse()
                self.assertEqual(response.status, 200)
                page = json.loads(response.read())
            self.assertEqual(page["entries"][0]["count"], 1)
            self.assertEqual(page["activity"][-1]["count"], 1)
            headers["If-None-Match"] = response.getheader("ETag")
            conn.request("GET", "/overview", headers=headers)
            self.assertEqual(conn.getresponse().status, 304)

    def test_overview_cache_reuses_unchanged_checkpoint_and_refreshes_on_write_or_schedule(self):
        self.ledger.ensure_tables(dream_schedule.TABLE)
        with viewer_server(self.ledger, "cache-token", jobs=True) as server:
            thread = Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                def fetch_overview(etag=None):
                    conn = HTTPConnection("127.0.0.1", server.server_port, timeout=3)
                    try:
                        headers = {"Authorization": "Bearer cache-token"}
                        if etag:
                            headers["If-None-Match"] = etag
                        conn.request("GET", "/overview", headers=headers)
                        response = conn.getresponse()
                        raw = response.read()
                        return response.status, response.getheader("ETag"), json.loads(raw) if raw else None
                    finally:
                        conn.close()

                with patch("evernook.watch._reviews", wraps=__import__("evernook.watch", fromlist=["_reviews"])._reviews) as reviews_spy:
                    status1, etag1, first = fetch_overview()
                    self.assertEqual(status1, 200)
                    self.assertTrue(etag1 and etag1.startswith('W/"'))
                    status2, etag2, second = fetch_overview()
                    self.assertEqual((status2, etag2, second), (200, etag1, first))
                    self.assertEqual(reviews_spy.call_count, 1)

                    status304, etag304, empty = fetch_overview(etag1)
                    self.assertEqual((status304, etag304, empty), (304, etag1, None))
                    self.assertEqual(reviews_spy.call_count, 1)

                    dream_schedule.set_time(self.ledger, "03:30", datetime.now().astimezone())
                    status_sched, etag_sched, updated_schedule = fetch_overview(etag1)
                    self.assertEqual(status_sched, 200)
                    self.assertNotEqual(etag_sched, etag1)
                    self.assertEqual(updated_schedule["dream_at"], "03:30")
                    self.assertEqual(reviews_spy.call_count, 1)

                    Memory(self.ledger).note("合成缓存失效样例 JM-901")
                    status_write, etag_write, after_write = fetch_overview(etag_sched)
                    self.assertEqual(status_write, 200)
                    self.assertNotEqual(etag_write, etag_sched)
                    self.assertEqual(after_write["entry_total"], 1)
                    self.assertEqual(len(after_write["reviews"]), 1)
                    self.assertEqual(reviews_spy.call_count, 2)
            finally:
                server.shutdown()
                thread.join()
