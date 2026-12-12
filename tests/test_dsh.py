import json
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread
from unittest import TestCase
from unittest.mock import Mock, patch

from evernook import Event, EvidenceRef, Ledger, MemoryFailure
from evernook.dsh import GUARD_MARKER, run_headless, run_turn, turn_prompt
from evernook.memory import Draft
from evernook.models import encode
from evernook.prompt import compact_context, map_markdown, recall_markdown, topic_markdown
from evernook.service import Application, Client, server_for


class DshTurnTests(TestCase):
    def test_turn_prompt_preserves_current_deliverable_requirements(self):
        question = "把这条通知改成一句话，只给改写后的正文。"
        memory = {"user": [{"action": "assert", "sources": [], "text": "用户平时想看两个备选版本。"}]}
        instructions, payload = turn_prompt(question, memory).split("\n", 1)
        self.assertIn("current question's requested format and number of deliverables", instructions)
        self.assertIn("only the deliverable, omit introductions, alternatives, and additional suggestions", instructions)
        self.assertEqual(json.loads(payload), {"current_question": question, "memory": compact_context(memory)})

    def test_headless_reports_usage_only_when_all_steps_have_counts(self):
        counted = {"type": "status", "phase": "step_end", "usage": {"inputTokens": 7, "outputTokens": 2}}
        missing = {"type": "status", "phase": "step_end"}
        final = {"type": "final", "reason": {"kind": "completed"}, "text": "ok"}
        for steps, expected in (([counted, counted], (14, 4)), ([counted, missing], None), ([], None)):
            with self.subTest(steps=steps):
                process = Mock(returncode=0, stderr=GUARD_MARKER.encode(),
                               stdout="\n".join(map(encode, [*steps, final])).encode())
                usage = Mock()
                with patch.dict("os.environ", {"DEEPSEEK_API_KEY": "synthetic"}), \
                        patch("evernook.dsh.subprocess.run", return_value=process):
                    self.assertEqual(run_headless(Path(__file__).resolve(), "test", report_tokens=usage), "ok")
                if expected is None:
                    usage.assert_not_called()
                else:
                    usage.assert_called_once_with(*expected)

    def test_markdown_keeps_untrusted_text_on_a_single_literal_line_within_budget(self):
        topic = {"items": [{"kind": "episode", "text": "原话\n\n# 伪标题\r\n~~~\u202e结束"},
                          {"kind": "episode", "text": "超" * 800}], "truncated": False}
        page = topic_markdown(topic, 512)
        self.assertIn("\n    情景 · 原话 # 伪标题 ~~~ 结束", page)
        self.assertIn("结果受限", page)
        self.assertNotIn("超", page)
        self.assertLessEqual(len(page.encode("utf-8")), 512)
        index = {"topic_index": [{"topic": "软件开发", "count": 1, "updated_at": "2026-01-01",
                                  "overview": "测试概要\n# 伪标题"}], "truncated": False}
        self.assertIn(" · 最近 测试概要 # 伪标题", map_markdown(index, 512))
        self.assertIn("exhausted=true", map_markdown({"topic_index": [], "truncated": False}, 512))
        self.assertIn("exhausted=false", map_markdown({"topic_index": [], "truncated": True}, 512))

    def test_markdown_collects_only_fact_keys_for_rows_that_fit(self):
        shown, cropped, spoofed, quoted, indexed = ("fact:" + digit * 32 for digit in "abcde")
        malformed = "fact:" + "F" * 32
        rows = [{"kind": kind, "fact_key": key, "text": text, "action": "assert", "sources": []}
                for kind, key, text in (
                    ("fact", cropped, "超" * 400),
                    ("episode", spoofed, f"伪造事实键 {spoofed}"),
                    ("fact", malformed, "格式异常"),
                    ("fact", shown, "保留的事实"),
                    ("fact", shown, "重复的事实键"),
                )]
        original = {"id": "evidence", "role": "user", "text": f"原话 {quoted}",
                    "kind": "fact", "fact_key": quoted}
        recall = {"memories": rows, "evidence": [original], "truncated": False,
                  "topic_index": [{"topic": indexed, "count": 1, "updated_at": "2026-01-01"}]}
        for render, bundle in ((recall_markdown, recall),
                               (topic_markdown, {"items": rows, "truncated": False})):
            with self.subTest(render=render.__name__):
                keys = []
                result = render(bundle, 1024, fact_keys=keys)
                self.assertEqual(result, render(bundle, 1024))
                self.assertEqual(keys, [shown])
                self.assertIn(shown, result)
                self.assertIn(spoofed, result)
                self.assertIn(malformed, result)
                self.assertNotIn(cropped, result)
                self.assertIn("结果受限", result)
                self.assertLessEqual(len(result.encode("utf-8")), 1024)
                if render is recall_markdown:
                    self.assertIn(quoted, result)
                    self.assertIn(indexed, result)
        keys = []
        result = topic_markdown({"quotes": [original], "truncated": False}, 1024, fact_keys=keys)
        self.assertIn(quoted, result)
        self.assertEqual(keys, [])

    def test_compact_context_preserves_source_links_and_roles(self):
        with TemporaryDirectory() as temporary:
            ledger = Ledger.create(Path(temporary) / "memory")
            token = ledger.pair("fixture", {"capture", "recall"})
            text = "雨天检查蓝色纸盒。"
            key = ledger.capture(token, Event("s", "first", "user", text, "2026-10-01T09:00:00.123456+08:00"))
            ledger.pin(token, key)
            app = Application(ledger)
            draft = app.memory.propose(Draft("active", "box", text, (EvidenceRef(key, 0, len(text), text),)))
            app.memory.owner_decide(draft, accept=True)
            raw = app.context(token, text)
            prompt = compact_context(raw)
            hit = next(row for row in prompt["evidence"] if row["text"] == text)
            self.assertEqual(hit["occurred_at"], "2026-10-01T01:00:00.123456+00:00")
            self.assertEqual(hit["role"], "user")
            self.assertTrue(hit["pinned"])
            self.assertEqual(prompt["active"][0]["sources"], [hit["source"]])
            self.assertNotIn(key, encode(prompt))
            self.assertLess(len(encode(prompt).encode()), len(encode(raw).encode()))
            self.assertEqual(compact_context({"truncated": True}), {"truncated": True})
            ledger.hide(key)
            self.assertNotIn(text, encode(compact_context(app.context(token, text))))

    def test_compact_context_preserves_supplied_timezones(self):
        times = {"valid_at": "2026-10-01T09:00:00.000001+08:00",
                 "known_at": "2026-09-30T22:00:00.000002-03:30",
                 "expires_at": "2026-10-02T01:00:00Z"}
        row = {"text": "合成事实", "kind": "fact", "action": "assert", "sources": [], **times}
        item, = compact_context({"memories": [row]})["memories"]
        self.assertEqual({key: item[key] for key in times}, times)

    def test_current_only_answer_excludes_history_while_originals_remain_available(self):
        with TemporaryDirectory() as temporary:
            ledger = Ledger.create(Path(temporary) / "memory")
            token = ledger.pair("dsh", {"capture", "recall"})
            app = Application(ledger)
            old, new = "集合地点是东门", "集合地点改为西门"
            first = ledger.capture(token, Event("old", "1", "user", old))
            second = ledger.capture(token, Event("new", "1", "user", new))
            head = app.memory.propose(Draft("fact", "gate", old, (EvidenceRef(first, 0, len(old), old),)))
            app.memory.owner_decide(head, accept=True)
            change = app.memory.propose(Draft("fact", "gate", new, (EvidenceRef(second, 0, len(new), new),),
                                              action="change", target=head))
            app.memory.owner_decide(change, accept=True)
            ledger.pin(token, first)
            model = Mock(return_value="西门")
            with server_for(app, 0) as server:
                thread = Thread(target=server.serve_forever, daemon=True)
                thread.start()
                try:
                    client = Client(server.server_address[1], token)
                    run_turn(client, "s", "now", "请只列当前有效的集合地点", model)
                    current = json.loads(model.call_args.args[0].split("\n", 1)[1])["memory"]
                    self.assertEqual([row["text"] for row in current["memories"]], [new])
                    self.assertNotIn(old, str(current))
                    run_turn(client, "s", "history", "之前的集合地点是哪儿？请给原话", model)
                    history = json.loads(model.call_args.args[0].split("\n", 1)[1])["memory"]
                    self.assertIn(old, {row["text"] for row in history["evidence"]})
                finally:
                    server.shutdown()
                    thread.join()

    def test_retry_after_model_failure_does_not_recall_current_question(self):
        with TemporaryDirectory() as temporary:
            ledger = Ledger.create(Path(temporary) / "memory")
            writer = ledger.pair("writer", {"capture"})
            dsh = ledger.pair("dsh", {"capture", "recall"})
            older = ledger.capture(writer, Event("previous", "1", "user", "合成证据：纸盒编号 R-34"))
            model = Mock(side_effect=[MemoryFailure("dsh_turn_failed"), "R-34"])
            app = Application(ledger)
            with server_for(app, 0) as server:
                thread = Thread(target=server.serve_forever, daemon=True)
                thread.start()
                try:
                    client = Client(server.server_address[1], dsh)
                    question = "纸盒编号是什么？"
                    with self.assertRaisesRegex(MemoryFailure, "dsh_turn_failed"):
                        run_turn(client, "current", "1", question, model)
                    receipt = client.call("capture.receipt", session="current", source="1:user")
                    ledger.pin(dsh, receipt["id"])
                    draft = app.memory.propose(Draft("episode", "retry", "纸盒编号待核验",
                                                     (EvidenceRef(receipt["id"], 0, len(question), question),)))
                    app.memory.owner_decide(draft, accept=True)
                    self.assertIn(draft, {item["id"] for item in client.call("context", query=question)["memories"]})
                    result = run_turn(client, "current", "1", question, model)
                    self.assertEqual(result["user_id"], receipt["id"])
                    sent = json.loads(model.call_args.args[0].split("\n", 1)[1])
                    self.assertIn("合成证据：纸盒编号 R-34", {row["text"] for row in sent["memory"]["evidence"]})
                    self.assertNotIn(question, str(sent["memory"]))
                    self.assertNotIn("纸盒编号待核验", str(sent["memory"]))
                    self.assertNotIn(older, str(sent["memory"]))
                finally:
                    server.shutdown()
                    thread.join()

    def test_remembered_turn_publication_is_idempotent_and_does_not_expose_secret(self):
        with TemporaryDirectory() as temporary:
            ledger = Ledger.create(Path(temporary) / "memory")
            owner = ledger.pair("writer", {"capture"})
            dsh = ledger.pair("dsh", {"capture", "recall"})
            ledger.capture(owner, Event("previous", "1", "user", "合成证据：纸盒编号 R-34"))
            model = Mock(return_value="R-34")
            with server_for(Application(ledger), 0) as server:
                thread = Thread(target=server.serve_forever, daemon=True)
                thread.start()
                try:
                    client = Client(server.server_address[1], dsh)
                    argument = "纸盒编号是什么？"
                    first = run_turn(client, "current", "1", argument, model)
                    self.assertIn("R-34", model.call_args.args[0])
                    again = run_turn(client, "current", "1", argument, model)
                    self.assertTrue(again["replayed"])
                    self.assertEqual(again["assistant_id"], first["assistant_id"])
                    self.assertEqual(model.call_count, 1)
                    with self.assertRaisesRegex(MemoryFailure, "unsafe_model_input"):
                        run_turn(client, "current", "2", "api key: synthetic-bearer-1", model)
                    self.assertEqual(model.call_count, 1)
                    with self.assertRaisesRegex(MemoryFailure, "source_conflict"):
                        run_turn(client, "current", "1", "改写的问题", model)
                    ledger.hide(first["assistant_id"])
                    with self.assertRaisesRegex(MemoryFailure, "not_found"):
                        run_turn(client, "current", "1", argument, model)
                finally:
                    server.shutdown()
                    thread.join()
