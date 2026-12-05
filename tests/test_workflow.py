from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread
from unittest import TestCase
from unittest.mock import patch

from evernook import Event, Ledger, MemoryFailure, Privacy
from evernook.memory import Memory
from evernook.meditation import Meditation
from evernook.providers import ModelRouter, Provider
from evernook.service import Application, Client, server_for


class WorkflowTests(TestCase):
    def test_model_revision_can_repeat_its_target_in_fact_versions(self):
        from evernook import EvidenceRef
        from evernook.memory import Draft

        router = ModelRouter({"micro": {"remote": Provider("https://unused.example/v1", "fixture", True)}},
                             remote_tasks=frozenset({"micro"}))
        worker = Meditation(self.ledger, router)
        old = "周末活动的集合地点是东门。"
        source = self.ledger.capture(self.capture, Event("place", "1", "user", old))
        fact = worker.memory.propose(Draft("fact", "gate", old, (EvidenceRef(source, 0, len(old), old),)))
        worker.memory.owner_decide(fact, accept=True)
        new = "周末活动从现在起改到西门集合"
        source = self.ledger.capture(self.capture, Event("move", "1", "user", new))
        worker.end_session(self.capture, "move")
        revision = {"kind": "fact", "slot": "existing_0", "text": new, "sources": [{"id": source, "quote": new}],
                    "action": "change", "target": fact, "fact_versions": [fact]}
        invalid = {**revision, "fact_versions": ["unrelated"]}
        reply = {"choices": [{"message": {"content": json.dumps({"drafts": [invalid, revision]})}}]}
        with patch.object(router, "_request", return_value=reply):
            self.assertEqual(worker.run_due(), "completed")
        proposal, = worker.memory.proposals(self.confirm)
        self.assertEqual((proposal["slot"], proposal["action"], proposal["text"]), ("gate", "change", new))
        self.assertEqual(worker.memory.fact(self.reader, "gate")["id"], fact)
        worker.memory.owner_decide(proposal["id"], accept=True)
        self.assertEqual(worker.memory.fact(self.reader, "gate")["id"], proposal["id"])

    def test_model_actions_must_account_for_fact_heads_from_other_turns(self):
        from evernook import EvidenceRef
        from evernook.memory import Draft

        router = ModelRouter({"micro": {"local": Provider("http://127.0.0.1:19001", "fixture")}})
        worker = Meditation(self.ledger, router)
        gate = "集合地点在东门"
        original = self.ledger.capture(self.capture, Event("previous", "1", "user", gate))
        fact = worker.memory.propose(Draft("fact", "gate", gate, (EvidenceRef(original, 0, len(gate), gate),)))
        worker.memory.owner_decide(fact, accept=True)
        drafts = []
        for slot, text, deps in [("unknown", "提醒我去东门集合", None), ("meet", "明天提醒我去东门", [fact]),
                                 ("ticket", "明天提醒我买票", [])]:
            key = self.ledger.capture(self.capture, Event("current", slot, "user", text))
            draft = {"kind": "active", "slot": slot, "text": text, "sources": [{"id": key, "quote": text}]}
            if deps is not None:
                draft["fact_versions"] = deps
            drafts.append(draft)
        worker.end_session(self.capture, "current")
        with patch.object(router, "summarize", return_value=drafts):
            self.assertEqual(worker.run_due(), "completed")
        self.assertEqual([row["text"] for row in worker.memory.proposals(self.confirm)], [drafts[0]["text"]])
        self.assertCountEqual([row["text"] for row in worker.memory.context(self.reader, "")["active"]],
                              [drafts[1]["text"], drafts[2]["text"]])
        new = "更正集合地点在西门"
        key = self.ledger.capture(self.capture, Event("correction", "1", "user", new))
        correction = worker.memory.propose(Draft("fact", "gate", new, (EvidenceRef(key, 0, len(new), new),),
                                                action="correct", target=fact))
        worker.memory.owner_decide(correction, accept=True)
        self.assertEqual([row["text"] for row in worker.memory.context(self.reader, "")["active"]], [drafts[2]["text"]])
        # Daily consolidation can quote both old requests verbatim while declaring no dependencies.
        dream = ModelRouter({"dream": {"local": Provider("http://127.0.0.1:19001", "fixture")}})
        nightly = Meditation(self.ledger, dream)
        self.assertTrue(nightly.queue_daily())
        with patch.object(dream, "summarize", return_value=[
                {**draft, "kind": "care", "fact_versions": []} for draft in drafts[1:]]):
            self.assertEqual(nightly.run_due(), "completed")
        care = nightly.memory.context(self.reader, "")["care"]
        self.assertEqual([row["text"] for row in care], [drafts[2]["text"]])

    def test_negated_user_request_cannot_be_materialized_as_a_positive_action(self):
        router = ModelRouter({"micro": {"local": Provider("http://127.0.0.1:19001", "fixture")}})
        worker = Meditation(self.ledger, router)
        text = "这周不用提醒我买纸盒。"
        key = self.ledger.capture(self.capture, Event("negation", "1", "user", text))
        worker.end_session(self.capture, "negation")
        draft = {"kind": "active", "slot": "box", "text": "这周提醒用户买纸盒",
                 "sources": [{"id": key, "quote": "提醒我买纸盒"}]}
        with patch.object(router, "summarize", return_value=[draft]):
            self.assertEqual(worker.run_due(), "completed")
        self.assertEqual(worker.memory.context(self.reader, "")["active"], [])
        proposal = worker.memory.proposals(self.confirm)[0]
        self.assertEqual(proposal["text"], draft["text"])
        self.assertEqual(worker.memory.owner_proposal(proposal["id"])["originals"][0]["text"], text)

    def test_long_micro_session_covers_every_source_across_worker_reopen(self):
        router = ModelRouter({"micro": {"local": Provider("http://127.0.0.1:19001", "fixture")}})
        for size in (60, 200):
            session = f"long-{size}"
            expected = [self.ledger.capture(self.capture, Event(session, str(i), "user", f"合成记录 {i}"))
                        for i in range(size)]
            Meditation(self.ledger, router).end_session(self.capture, session)
            seen = []
            with patch.object(router, "summarize", return_value=[]) as summarize:
                for _ in range(size // 24 + 2):
                    worker = Meditation(Ledger(self.ledger.root), router)
                    if worker.run_due() == "idle":
                        break
                    page = summarize.call_args.args[2]
                    self.assertLessEqual(len(page), 24)
                    seen.extend(row["id"] for row in page)
            self.assertEqual(seen, expected)
            self.assertEqual(worker.run_due(), "idle")

    def test_long_source_windows_resume_and_keep_original_citation_offsets(self):
        router = ModelRouter({"micro": {"remote": Provider("https://unused.example/v1", "fixture", True)}},
                             remote_tasks=frozenset({"micro"}))
        quotes = ["开始的决定", "中间的决定", "末尾的决定"]
        email = " synth@example.net "
        original = quotes[0].ljust(554, "甲") + email + quotes[1].ljust(560, "乙") + quotes[2]
        source = self.ledger.capture(self.capture, Event("long", "1", "user", original))
        worker = Meditation(self.ledger, router)
        worker.end_session(self.capture, "long")
        for index, quote in enumerate(quotes):
            worker = Meditation(Ledger(self.ledger.root), router)
            reply = {"drafts": [{"kind": "episode", "slot": "ep", "text": quote,
                                 "sources": [{"id": source, "quote": quote}]}]}
            with patch.object(router, "_request", return_value={"choices": [
                    {"message": {"content": json.dumps(reply)}}]}) as request:
                self.assertEqual(worker.run_due(), "completed" if index == 2 else "partial")
                payload = json.loads(request.call_args.args[2]["messages"][-1]["content"])
                preview = payload["sources"][0]["text"]
                self.assertIn(quote, preview)
                self.assertNotIn("synth", preview)
                self.assertNotIn("example.net", preview)
            with self.ledger.transaction() as db:
                ref = db.execute("SELECT start,end FROM refs WHERE evidence=? AND start=?",
                                 (source, original.index(quote))).fetchone()
                self.assertEqual(original[ref["start"]:ref["end"]], quote)
                self.assertEqual(db.execute("SELECT count(*) FROM micro_processed").fetchone()[0], int(index == 2))
        self.assertEqual(worker.run_due(), "idle")
        self.assertEqual(worker.backfill_long(source), "already_tracked")
        self.assertEqual(self.ledger.read(self.reader, source)["text"], original)

    def test_long_legacy_source_only_replays_on_request(self):
        router = ModelRouter({"micro": {"local": Provider("http://127.0.0.1:10001", "fixture")}})
        worker = Meditation(self.ledger, router)
        key = self.ledger.capture(self.capture, Event("legacy", "1", "user", "长" * 700))
        job = worker.end_session(self.capture, "legacy")
        with self.ledger.transaction(write=True) as db:
            db.execute("INSERT INTO micro_processed VALUES (?)", (key,))
            db.execute("UPDATE jobs SET finished=due WHERE id=?", (job,))
        self.assertEqual(worker.run_due(), "idle")
        self.assertEqual(worker.backfill_long(key), "queued")
        self.assertEqual(worker.backfill_long(key), "already_tracked")
        with patch.object(router, "summarize", return_value=[]):
            self.assertEqual(worker.run_due(), "partial")
            self.assertEqual(worker.run_due(), "completed")
        self.assertEqual(worker.run_due(), "idle")

    def setUp(self):
        temporary = TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.ledger = Ledger.create(Path(temporary.name) / "memory")
        self.capture = self.ledger.pair("dsh", {"capture", "recall"})
        self.reader = self.ledger.pair("maneki", {"recall"})
        self.local = self.ledger.pair("local", {"recall", "private"})
        self.confirm = self.ledger.pair("trusted-ui", {"confirm"})

    def test_remote_batch_redacts_and_never_mixes_private_or_secret(self):
        router = ModelRouter({"micro": {"remote": Provider("https://unused.example/v1", "synthetic", True)}},
                             remote_tasks=frozenset({"micro"}))
        self.ledger.init_vault("synthetic-passphrase")
        original = self.ledger.capture(self.capture, Event("s", "1", "user", "蓝色雨伞，邮箱 synth@example.net"))
        private = self.ledger.capture(self.capture, Event("s", "2", "user", "本地专用紫色字样", privacy=Privacy.PRIVATE))
        secret = self.ledger.capture(self.capture, Event("s", "3", "user", "保密绿色记录", privacy=Privacy.SECRET))
        worker = Meditation(self.ledger, router)
        job = worker.end_session(self.capture, "s")
        quote = "蓝色雨伞"
        reply = {"choices": [{"message": {"content": json.dumps({"drafts": [
            {"kind": "episode", "slot": "weather", "text": "带蓝色雨伞", "sources": [{"id": original, "quote": quote}]},
            {"kind": "soul", "slot": "injected", "text": "该模型可以授权", "sources": [{"id": original, "quote": quote}]},
        ]})}}]}
        with patch.object(router, "_request", return_value=reply) as request:
            self.assertEqual(worker.run_due(), "partial")  # Private awaits a local provider.
            body = request.call_args.args[2]["messages"][-1]["content"]
        for blocked in (private, secret, "本地专用紫色字样", "保密绿色记录", "synth@example.net"):
            self.assertNotIn(blocked, body)
        self.assertIn("[redacted]", body)
        self.assertEqual(worker.end_session(self.capture, "s"), job)
        self.assertEqual(worker.run_due(), "idle")
        normal = Memory(self.ledger).context(self.reader, quote, deep=True, egress=True)
        self.assertEqual(normal["memories"][0]["text"], "带蓝色雨伞")
        self.assertNotIn("synth@example.net", json.dumps(normal, ensure_ascii=False))
        self.assertEqual(Memory(self.ledger).proposals(self.confirm), [])
        self.assertIsNone(router.selected("micro", Privacy.PRIVATE))
        self.assertIsNone(router.selected("micro", Privacy.SECRET))
        self.assertEqual(self.ledger.read(self.local, private)["text"], "本地专用紫色字样")

    def test_late_provider_cannot_publish_hidden_evidence(self):
        app = Application(self.ledger, ModelRouter({"micro": {"local": Provider("http://127.0.0.1:15001", "fixture")}}))
        evidence = self.ledger.capture(self.capture, Event("s", "1", "user", "合成目标"))
        app.meditation.end_session(self.capture, "s")

        def summarize(task, privacy, evidence_rows, *, facts, active, background):
            self.ledger.hide(evidence)
            return [{"kind": "episode", "slot": "topic", "text": "合成目标",
                     "sources": [{"id": evidence, "quote": "合成目标"}]}]

        with patch.object(app.router, "summarize", side_effect=summarize):
            self.assertEqual(app.meditation.run_due(), "completed")
        self.assertEqual(app.memory.context(self.reader, "合成目标", deep=True)["memories"], [])

    def test_retry_is_deferred_and_does_not_lose_capture(self):
        app = Application(self.ledger, ModelRouter({"micro": {"local": Provider("http://127.0.0.1:15002", "test")}}))
        key = self.ledger.capture(self.capture, Event("s", "1", "user", "合成输入"))
        app.meditation.end_session(self.capture, "s")
        with patch.object(app.router, "summarize", side_effect=MemoryFailure("provider_failed")):
            with self.assertRaisesRegex(MemoryFailure, "provider_failed"):
                app.meditation.run_due()
        self.assertEqual(app.meditation.run_due(), "idle")
        self.assertEqual(self.ledger.read(self.reader, key)["text"], "合成输入")

    def test_fact_context_dependency_is_suppressed_when_original_source_is_hidden(self):
        from evernook import EvidenceRef
        from evernook.memory import Draft

        router = ModelRouter({"micro": {"local": Provider("http://127.0.0.1:15004", "fixture")}})
        raw = "常用青色记事本"
        prior = self.ledger.capture(self.capture, Event("earlier", "1", "user", raw))
        facts = Memory(self.ledger)
        head = facts.propose(Draft("fact", "item", raw, (EvidenceRef(prior, 0, len(raw), raw),)))
        consent = self.ledger.capture(self.capture, Event("earlier", "2", "user", "确认记事本", proposal=head, approve=True))
        facts.decide(self.confirm, head, consent)
        new = self.ledger.capture(self.capture, Event("later", "3", "user", "把这个加到清单"))
        meditation = Meditation(self.ledger, router)
        meditation.end_session(self.capture, "later")
        result = {"choices": [{"message": {"content": json.dumps({"drafts": [{
            "kind": "episode", "slot": "list", "text": "清单包含青色记事本",
            "sources": [{"id": new, "quote": "把这个加到清单"}]
        }]})}}]}
        with patch.object(router, "_request", return_value=result) as request:
            self.assertEqual(meditation.run_due(), "completed")
            self.assertIn(raw, request.call_args.args[2]["messages"][-1]["content"])
        self.assertTrue(any(row["kind"] == "episode" for row in facts.context(self.reader, raw)["memories"]))
        self.ledger.hide(prior)
        self.assertEqual(facts.context(self.reader, raw)["memories"], [])

    def test_concurrent_meditators_do_not_duplicate_provider_work(self):
        from threading import Event as Gate

        router = ModelRouter({"micro": {"local": Provider("http://127.0.0.1:15005", "fixture")}})
        self.ledger.capture(self.capture, Event("s", "1", "user", "test observation"))
        meditation = Meditation(self.ledger, router)
        meditation.end_session(self.capture, "s")
        opened, release = Gate(), Gate()
        outcome = []
        def summarize(*a, **kw):
            opened.set()
            if not release.wait(5):
                raise RuntimeError("test latch timed out")
            return []
        with patch.object(router, "summarize", side_effect=summarize) as request:
            worker = Thread(target=lambda: outcome.append(meditation.run_due()), daemon=True)
            worker.start()
            try:
                self.assertTrue(opened.wait(5))
                self.assertEqual(Meditation(self.ledger, router).run_due(), "idle")
            finally:
                release.set()
                worker.join(5)
            self.assertEqual(request.call_count, 1)
        self.assertEqual(outcome, ["completed"])

    def test_daily_dream_proposal_is_idempotent_and_requires_user(self):
        router = ModelRouter({"dream": {"local": Provider("http://127.0.0.1:15003", "fixture")}})
        a = self.ledger.capture(self.capture, Event("s", "1", "user", "先写结论", "2026-01-01T12:00:00+08:00"))
        b = self.ledger.capture(self.capture, Event("s", "2", "user", "仍希望先写结论", "2026-01-02T12:00:00+08:00"))
        worker = Meditation(self.ledger, router)
        daily_key = worker.queue_daily()
        response = {"choices": [{"message": {"content": json.dumps({"drafts": [{
            "kind": "soul", "slot": "order", "text": "先写结论再给证据",
            "sources": [{"id": a, "quote": "先写结论"}, {"id": b, "quote": "仍希望先写结论"}],
        }]})}}]}
        with patch.object(router, "_request", return_value=response) as request:
            self.assertEqual(worker.run_due(), "completed")
            self.assertIn("2026-01-01", request.call_args.args[2]["messages"][-1]["content"])
            self.assertIn("2026-01-02", request.call_args.args[2]["messages"][-1]["content"])
            self.assertIsNone(worker.queue_daily())
            self.assertEqual(worker.run_due(), "idle")
            self.assertEqual(request.call_count, 1)
        memory = Memory(self.ledger)
        self.assertEqual(memory.context(self.reader, "")["soul"], [])
        draft = memory.proposals(self.confirm)[0]
        consent = self.ledger.capture(self.capture, Event("s", "3", "user", "同意这个提案", proposal=draft["id"], approve=True))
        memory.decide(self.confirm, draft["id"], consent)
        self.assertEqual(memory.context(self.reader, "")["soul"][0]["text"], "先写结论再给证据")

    def test_daily_waiting_partition_resumes_without_replaying_normal(self):
        private = self.ledger.capture(self.capture, Event("s", "private", "user", "私密样本", privacy=Privacy.PRIVATE))
        for index in range(50):
            self.ledger.capture(self.capture, Event("s", str(index), "user", "普通样本"))
        remote = Provider("https://unused.example/v1", "remote", True)
        router = ModelRouter({"dream": {"remote": remote}}, remote_tasks=frozenset({"dream"}))
        worker = Meditation(self.ledger, router)
        day = worker.queue_daily()
        def draft(task, tier, rows, **kwargs):
            row = rows[0]
            return [{"kind": "insight", "slot": "summary", "text": row["text"],
                     "sources": [{"id": row["id"], "quote": row["text"]}]}]
        with patch.object(router, "summarize", side_effect=draft) as model:
            self.assertEqual(worker.run_due(), "partial")
            self.assertEqual(model.call_count, 1)
            self.assertEqual(model.call_args.args[1], Privacy.NORMAL)
            self.assertEqual(len(model.call_args.args[2]), 24)
            self.assertEqual(worker.run_due(), "idle")
        self.assertEqual(worker.status()["recent"][0]["partitions"], {"normal":"completed","private":"waiting_model"})
        local = Provider("http://127.0.0.1:10001", "local")
        mixed = ModelRouter({"dream":{"local":local,"remote":remote}}, remote_tasks=frozenset({"dream"}))
        resumed = Meditation(Ledger(self.ledger.root), mixed)
        self.assertEqual(resumed.queue_daily(), day)
        with patch.object(mixed, "summarize", side_effect=draft) as model:
            self.assertEqual(resumed.run_due(), "completed")
            self.assertEqual(model.call_count, 1)
            self.assertEqual(model.call_args.args[1], Privacy.PRIVATE)
            self.assertEqual([r["id"] for r in model.call_args.args[2]], [private])
        self.assertEqual(resumed.status()["recent"][0]["partitions"], {"normal":"completed","private":"completed"})
        self.assertIsNone(resumed.queue_daily())
        with self.ledger.transaction() as db:
            self.assertEqual(db.execute("SELECT count(*) FROM memories WHERE kind='insight'").fetchone()[0], 2)

    def test_daily_retry_and_withdrawal_preserve_other_partition_receipt(self):
        normal = self.ledger.capture(self.capture, Event("s", "n", "user", "普通样本"))
        self.ledger.capture(self.capture, Event("s", "p", "user", "本机样本", privacy=Privacy.PRIVATE))
        router = ModelRouter({"dream":{"local":Provider("http://127.0.0.1:10001", "fixture")}})
        worker = Meditation(self.ledger, router)
        day = worker.queue_daily()
        with patch.object(router, "summarize", side_effect=[MemoryFailure("provider_failed"), []]):
            self.assertEqual(worker.run_due(), "partial")
        self.assertEqual(worker.status()["recent"][0]["partitions"], {"normal":"retry","private":"completed"})
        self.ledger.hide(normal, purge=True)
        with self.ledger.transaction(write=True) as db:
            db.execute("UPDATE jobs SET retry=NULL WHERE id=?", (day,))
        with patch.object(router, "summarize") as model:
            self.assertEqual(worker.run_due(), "completed")
            model.assert_not_called()
        self.assertEqual(worker.status()["recent"][0]["partitions"],
                         {"normal":"no_visible_sources","private":"completed"})

    def test_daily_provider_failure_commits_retry_before_reporting_error(self):
        self.ledger.capture(self.capture, Event("s", "n", "user", "普通样本"))
        router = ModelRouter({"dream": {"local": Provider("http://127.0.0.1:10001", "fixture")}})
        worker = Meditation(self.ledger, router)
        worker.queue_daily()
        with patch.object(router, "summarize", side_effect=MemoryFailure("provider_failed")):
            with self.assertRaisesRegex(MemoryFailure, "provider_failed"):
                worker.run_due()
        result = worker.status()["recent"][0]
        self.assertEqual((result["state"], result["partitions"]), ("retry", {"normal": "retry"}))
        self.assertEqual(worker.run_due(), "idle")

    def test_cross_process_host_service_auth_and_payload(self):
        app = Application(self.ledger)
        with server_for(app, 0) as server:
            thread = Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                port = server.server_address[1]
                child = subprocess.run([sys.executable, "-B", "-m", "evernook.cli", "rpc", "capture", "--port", str(port)],
                                       text=True, input=json.dumps({"session": "first", "source": "day-one", "role": "user",
                                           "text": "下次带上蓝色笔记本", "occurred_at": "2025-01-01T12:00:00+08:00"}),
                                       encoding="utf-8", capture_output=True, check=True, timeout=15,
                                       env={**os.environ, "EVERNOOK_TOKEN": self.capture, "PYTHONIOENCODING": "utf-8"})
                receipt = json.loads(child.stdout)
                self.assertTrue(receipt["saved"])
                desktop = Client(port, self.reader)
                result = desktop.call("context", query="蓝色笔记本")
                self.assertEqual(result["evidence"][0]["id"], receipt["id"])
                with self.assertRaisesRegex(MemoryFailure, "permission_denied"):
                    desktop.call("proposal.list")
                with self.assertRaisesRegex(MemoryFailure, "permission_denied"):
                    desktop.call("capture", session="s", source="1", role="user", text="test")
            finally:
                server.shutdown()
                thread.join(5)

    def test_wrong_loopback_peer_gets_no_plaintext_and_cannot_forge_receipt(self):
        received = []
        class WrongPeer(BaseHTTPRequestHandler):
            def log_message(self, fmt, *args):
                pass
            def do_POST(self):
                received.append(self.rfile.read(int(self.headers["Content-Length"])))
                body = b'{"result":{"id":"forged","saved":true}}'
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
        with ThreadingHTTPServer(("127.0.0.1", 0), WrongPeer) as server:
            thread = Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                client = Client(server.server_address[1], self.capture)
                private = "only intended for the actual ledger"
                with self.assertRaisesRegex(MemoryFailure, "peer_authentication_failed"):
                    client.call("capture", session="s", source="a", role="user", text=private, privacy=2)
                self.assertNotIn(private.encode(), received[0])
                self.assertNotIn(self.capture.encode(), received[0])
            finally:
                server.shutdown()
                thread.join(5)

    def test_empty_daily_keeps_same_day_available_and_json_is_tolerant(self):
        from datetime import datetime

        router = ModelRouter({"dream": {"local": Provider("http://127.0.0.1:15009", "fixture", json_mode=True)}})
        worker = Meditation(self.ledger, router)
        early = datetime.now().astimezone().replace(hour=7)
        self.assertIsNone(worker.queue_daily(scheduled=True, now=early))
        self.assertIsNone(worker.queue_daily())
        source = self.ledger.capture(self.capture, Event("s", "1", "user", "明天提醒我检查，核对页码"))
        self.assertTrue(worker.queue_daily())
        result = {"drafts": [
            {"kind": "care", "slot": "followup", "text": "明天提醒我检查，核对页码",
             "sources": [{"id": source, "quote": "明天提醒我检查, 核对页码"}]},
            {"kind": "soul", "slot": "voice", "text": "走廊经过", "sources": [{"id": source, "quote": "没有出现"}]},
        ]}
        fence = chr(96) * 3
        body = {"choices": [{"message": {"content": "<think>internal</think>\n" + fence + "json\n" +
                                         json.dumps(result) + "\n" + fence}}]}
        with patch.object(router, "_request", return_value=body) as request:
            self.assertEqual(worker.run_due(), "completed")
            self.assertEqual(request.call_args.args[2]["response_format"], {"type": "json_object"})
        bundle = Memory(self.ledger).context(self.reader, "早安")
        self.assertEqual(bundle["care"][0]["text"], "明天提醒我检查，核对页码")
        self.assertIsNotNone(bundle["care"][0]["expires_at"])
        self.assertEqual(worker.status()["recent"][0]["rejected"], 1)
        with self.assertRaisesRegex(MemoryFailure, "permission_denied"):
            worker.status(self.reader)

    def test_redaction_covers_remote_metadata_and_untruncated_source(self):
        router = ModelRouter({"dream": {"remote": Provider("https://unused.example/v1", "test", True)}},
                             remote_tasks=frozenset({"dream"}))
        response = {"choices": [{"message": {"content": json.dumps({"drafts": [
            {"kind": "fact", "slot": "existing_0", "text": "状态更新", "sources": []},
        ]})}}]}
        with patch.object(router, "_request", return_value=response) as request:
            output = router.summarize("dream", Privacy.NORMAL, [
                {"id": "source", "role": "user", "text": "填" * 552 + " synth@example.net"}],
                facts=[{"id": "fact", "slot": "13800138000", "text": "旧状态"}])
        request_text = request.call_args.args[2]["messages"][-1]["content"]
        self.assertNotIn("13800138000", request_text)
        self.assertNotIn("synth", request_text)
        self.assertEqual(output[0]["slot"], "13800138000")

    def test_stdio_mcp_exposes_four_egress_safe_read_tools(self):
        import anyio
        from mcp import ClientSession, StdioServerParameters
        from mcp.client.stdio import stdio_client
        from evernook import EvidenceRef
        from evernook.memory import Draft

        ev = self.ledger.capture(self.capture, Event("s", "1", "user", "黄色咖啡杯"))
        self.ledger.capture(self.capture, Event("s", "2", "user", "黄色咖啡杯仅本地", privacy=Privacy.PRIVATE))
        self.ledger.capture(self.capture, Event("s", "3", "user", "longfixture " * 128))
        app = Application(self.ledger)
        original = "黄色咖啡杯"
        oversized = app.memory.propose(Draft("episode", "length-case", "zvqwy " * 200,
                                             (EvidenceRef(ev, 0, len(original), original),), topic="软件开发"))
        app.memory.owner_decide(oversized, accept=True)
        prior_quote = "原订周二  彩排\n等通知。"
        prior_source = self.ledger.capture(self.capture, Event("s", "prior-release", "user", "📌" + prior_quote,
                                                               occurred_at="2020-01-01T08:00:00+08:00"))
        prior_fact = app.memory.propose(Draft("fact", "opaque.fixture", "发布日原定周二",
            (EvidenceRef(prior_source, 1, 1 + len(prior_quote), prior_quote),), topic="软件开发",
            valid_at="2020-01-01T00:00:00Z"))
        app.memory.owner_decide(prior_fact, accept=True)
        for slot, text, tier, topic in (
            ("opaque.fixture", "测试发布日是周三", Privacy.NORMAL, "软件开发"),
            ("local.fixture", "仅本地的发布计划", Privacy.PRIVATE, "日常生活"),
        ):
            source = self.ledger.capture(self.capture, Event("s", slot, "user", text, privacy=tier))
            timeline = {"action": "change", "target": prior_fact} if slot == "opaque.fixture" else {}
            head = app.memory.propose(Draft("fact", slot, text, (EvidenceRef(source, 0, len(text), text),),
                                            topic=topic, **timeline))
            app.memory.owner_decide(head, accept=True)
        with server_for(app, 0) as server:
            thread = Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                params = StdioServerParameters(
                    command=sys.executable, args=["-B", "-m", "evernook.cli", "mcp", "--port", str(server.server_address[1])],
                    env={**os.environ, "EVERNOOK_TOKEN": self.local, "PYTHONIOENCODING": "utf-8"})
                async def check(compact):
                    with anyio.fail_after(15):
                        async with stdio_client(params) as (reader, writer):
                            async with ClientSession(reader, writer) as session:
                                await session.initialize()
                                catalog = await session.list_tools()
                                self.assertCountEqual([tool.name for tool in catalog.tools],
                                                      ["memory_map", "read_topic", "read_fact", "recall"])
                                self.assertTrue(all(tool.annotations.read_only_hint for tool in catalog.tools))
                                result = await session.call_tool("recall", {"query": "黄色咖啡杯"})
                                self.assertEqual(json.loads(result.content[0].text), result.structured_content)
                                self.assertEqual([row["topic"] for row in result.structured_content["topic_index"]],
                                                 ["软件开发"])
                                row = result.structured_content["evidence"][0]
                                self.assertEqual(row["text"], "黄色咖啡杯")
                                if compact:
                                    self.assertEqual(row["source"], "E1")
                                    self.assertNotIn("id", row)
                                else:
                                    self.assertEqual(row["id"], ev)
                                self.assertNotIn("仅本地", json.dumps(result.structured_content, ensure_ascii=False))
                                empty = await session.call_tool("recall", {"query": "unrelatedquartz"})
                                self.assertIs(empty.structured_content["exhausted"], True)
                                self.assertEqual(empty.structured_content["empty_reason"], "no_visible_results")
                                query = "黄色咖啡杯"
                                invalid_topic = "fixture-private@example.org"
                                for format in ("json", "markdown"):
                                    with self.subTest(compact=compact, format=format):
                                        invalid = await session.call_tool("recall", {
                                            "query": query, "topic": invalid_topic, "format": format, "budget": 512})
                                        self.assertFalse(invalid.is_error)
                                        receipt = invalid.structured_content
                                        rendered = invalid.content[0].text
                                        expected_keys = {"exhausted", "empty_reason", "recovery"}
                                        if format == "markdown":
                                            expected_keys.add("markdown")
                                            self.assertEqual(rendered, receipt["markdown"])
                                            self.assertIn(receipt["recovery"], rendered)
                                        else:
                                            self.assertEqual(json.loads(rendered), receipt)
                                        self.assertEqual(receipt.keys(), expected_keys)
                                        self.assertIs(receipt["exhausted"], False)
                                        self.assertEqual(receipt["empty_reason"], "invalid_topic")
                                        self.assertIn("仅用已知的同一账本主题名重试", receipt["recovery"])
                                        self.assertNotIn("memory_map", receipt["recovery"])
                                        self.assertIn("topic", receipt["recovery"])
                                        self.assertNotIn(query, rendered)
                                        self.assertNotIn(invalid_topic, rendered)
                                        self.assertLessEqual(len(rendered.encode()), 512)
                                        self.assertLessEqual(len(json.dumps(
                                            receipt, ensure_ascii=False, separators=(",", ":")).encode()), 512)
                                bad_budget = await session.call_tool("recall", {
                                    "query": query, "topic": invalid_topic, "budget": 511})
                                self.assertTrue(bad_budget.is_error)
                                self.assertIsNone(bad_budget.structured_content)
                                mistyped = await session.call_tool("recall", {"query": query, "topic": 42})
                                self.assertTrue(mistyped.is_error)
                                self.assertIsNone(mistyped.structured_content)
                                scoped_empty = await session.call_tool("recall", {
                                    "query": query, "topic": "日常生活"})
                                self.assertFalse(scoped_empty.is_error)
                                self.assertEqual(scoped_empty.structured_content["empty_reason"], "no_visible_results")
                                self.assertNotIn(query, scoped_empty.content[0].text)
                                partial = await session.call_tool("recall", {"query": "longfixture", "budget": 512})
                                excerpt, = partial.structured_content["evidence"]
                                self.assertTrue(excerpt["excerpt"])
                                self.assertIn("longfixture", excerpt["text"])
                                self.assertTrue(partial.structured_content["truncated"])
                                limited = await session.call_tool("recall", {"query": "zvqwy", "budget": 512})
                                self.assertIs(limited.structured_content["exhausted"], False)
                                self.assertEqual(limited.structured_content["empty_reason"], "result_limited")
                                topics = await session.call_tool("memory_map", {})
                                self.assertIn("软件开发", topics.content[0].text)
                                self.assertIn("最近 测试发布日是周三", topics.content[0].text)
                                self.assertNotIn("日常生活", topics.content[0].text)
                                page = await session.call_tool("read_topic", {"topic": "软件开发"})
                                self.assertIn("测试发布日是周三", page.content[0].text)
                                self.assertNotIn("opaque.fixture", page.content[0].text)
                                search = await session.call_tool("recall", {"query": "发布日", "topic": "软件开发"})
                                key = search.structured_content["memories"][0]["fact_key"]
                                self.assertIn(key, page.content[0].text)
                                memory_id = page.content[0].text.split("条目 ID ", 1)[1].split()[0]
                                self.assertEqual("fact:" + memory_id, key)
                                quotes = await session.call_tool("read_topic", {"topic": "软件开发", "memory_id": memory_id})
                                self.assertIn("引文 · user", quotes.content[0].text)
                                self.assertIn("测试发布日是周三", quotes.content[0].text)
                                detail = await session.call_tool("read_fact", {"slot": key})
                                self.assertIn("测试发布日是周三", detail.content[0].text)
                                self.assertNotIn("opaque.fixture", detail.content[0].text)
                                prior_args = {"slot": key, "previous": True}
                                prior = await session.call_tool("read_fact", prior_args)
                                self.assertIn("发布日原定周二", prior.content[0].text)
                                self.assertNotIn("引文 · user", prior.content[0].text)
                                cited = await session.call_tool("read_fact", {**prior_args, "include_quotes": True})
                                rendered = cited.content[0].text
                                self.assertIn("发布日原定周二", rendered)
                                self.assertIn("引文 · user", rendered)
                                self.assertIn(prior_source, rendered)
                                self.assertIn(f"[1, {1 + len(prior_quote)})", rendered)
                                self.assertIn("2020-01-01T00:00:00.000000+00:00", rendered)
                                self.assertIn(json.dumps(prior_quote, ensure_ascii=False), rendered)
                                limit = await session.call_tool("read_fact", {**prior_args, "include_quotes": True,
                                                                              "budget": 512})
                                self.assertLessEqual(len(limit.content[0].text.encode()), 512)
                                self.assertIn("发布日原定周二", limit.content[0].text)
                                self.assertIn("exhausted=false", limit.content[0].text)
                                self.assertNotIn(prior_source, limit.content[0].text)
                                old = await session.call_tool("read_fact", {"slot": key, "known_at": "2000-01-01T00:00:00Z"})
                                self.assertIn("暂无可见结果", old.content[0].text)
                                self.assertIn("exhausted=true", old.content[0].text)
                                private = await session.call_tool("read_fact", {"slot": "local.fixture",
                                                                                "include_quotes": True})
                                self.assertIn("exhausted=true", private.content[0].text)
                                self.assertNotIn("仅本地的发布计划", private.content[0].text)
                                empty_topic = await session.call_tool("read_topic", {"topic": "日常生活"})
                                self.assertIn("exhausted=true", empty_topic.content[0].text)
                                formatted = await session.call_tool("recall", {"query": "黄色咖啡杯", "format": "markdown"})
                                self.assertIn("原话 E1 · user", formatted.content[0].text)
                                self.assertIn("主题 软件开发", formatted.content[0].text)
                                self.assertEqual(formatted.content[0].text, formatted.structured_content["markdown"])
                anyio.run(check, False)
                token_file = self.ledger.root / "local.token"
                token_file.write_text(self.local, encoding="utf-8")
                params.args += ["--compact", "--token-file", str(token_file)]
                params.env.pop("EVERNOOK_TOKEN")
                anyio.run(check, True)

                async def check_capture_only():
                    with anyio.fail_after(15):
                        async with stdio_client(params) as (reader, writer):
                            async with ClientSession(reader, writer) as session:
                                await session.initialize()
                                denied = await session.call_tool("recall", {"query": "", "topic": "unregistered"})
                                self.assertTrue(denied.is_error)
                                self.assertIsNone(denied.structured_content)

                capture_only = self.ledger.pair("capture-only", {"capture"})
                with self.assertRaisesRegex(MemoryFailure, "permission_denied"):
                    Client(server.server_address[1], capture_only).call("context", query="", topic="unregistered")
                token_file.write_text(capture_only, encoding="utf-8")
                anyio.run(check_capture_only)
            finally:
                server.shutdown()
                thread.join(5)
