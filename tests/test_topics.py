from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase

from evernook import Event, EvidenceRef, Ledger, MemoryFailure, Privacy
from evernook.memory import Draft
from evernook.models import encode
from evernook.service import Application


class TopicTests(TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.ledger = Ledger.create(Path(temp.name) / "memory")
        self.app = Application(self.ledger)
        self.writer = self.ledger.pair("writer", {"capture"})
        self.reader = self.ledger.pair("local-reader", {"recall", "private"})

    def add(self, slot, text, topic, privacy=Privacy.NORMAL, kind="episode"):
        raw = self.ledger.capture(self.writer, Event("sample", slot, "user", text, privacy=privacy))
        draft = Draft(kind, slot, text, (EvidenceRef(raw, 0, len(text), text),), topic=topic)
        key = self.app.memory.propose(draft)
        self.app.memory.owner_decide(key, accept=True)
        return key, raw

    def test_selected_topic_quotes_are_current_scoped_and_redacted_across_boundaries(self):
        text = "仅供核对；联系人 contact@example.org，另有无关笔记。"
        raw = self.ledger.capture(self.writer, Event("sample", "address", "user", text))
        start = text.index("contact")
        key = self.app.memory.propose(Draft("episode", "address", "合成联系人",
            (EvidenceRef(raw, start, start + 7, "contact"),), topic="工作项目"))
        self.app.memory.owner_decide(key, accept=True)
        def quotes(topic, **kwargs):
            return self.app.dispatch(self.reader, "read_topic", {"topic": topic, "memory_id": key, **kwargs})["quotes"]
        self.assertEqual([q["text"] for q in quotes("工作项目")], ["[redacted]"])
        self.assertEqual([q["text"] for q in quotes("工作项目", egress=False)], ["contact"])
        self.assertEqual(quotes("日常生活"), [])
        self.ledger.hide(raw)
        self.assertEqual(quotes("工作项目"), [])
        private, _ = self.add("local", "合成私人引文", "工作项目", Privacy.PRIVATE)
        self.assertEqual(self.app.read_topic(self.reader, "工作项目", memory_id=private)["quotes"], [])
        with self.assertRaises(MemoryFailure):
            self.app.read_topic(self.writer, "工作项目", memory_id=private)

    def test_selected_quote_fits_as_a_whole_and_old_fact_leaves_current_topic(self):
        old, _ = self.add("venue", "合成约定" * 100, "工作项目", kind="fact")
        limited = self.app.read_topic(self.reader, "工作项目", memory_id=old, budget=512)
        self.assertEqual(limited["quotes"], [])
        self.assertTrue(limited["truncated"])
        self.assertLessEqual(len(encode(limited).encode()), 512)
        source = self.ledger.capture(self.writer, Event("sample", "changed", "user", "改到西门"))
        new = self.app.memory.propose(Draft("fact", "venue", "改到西门", (EvidenceRef(source, 0, 4, "改到西门"),),
                                           action="change", target=old, topic="工作项目"))
        self.app.memory.owner_decide(new, accept=True)
        self.assertEqual(self.app.read_topic(self.reader, "工作项目", memory_id=old)["quotes"], [])
        self.assertEqual(self.app.read_topic(self.reader, "工作项目", memory_id=new)["quotes"][0]["text"], "改到西门")

    def test_hidden_private_and_excluded_sources_leave_all_topic_surfaces(self):
        key, raw = self.add("one", "蓝盒验收记录", "工作项目")
        self.add("two", "蓝盒日程", "日常生活", Privacy.PRIVATE)
        self.add("three", "蓝盒样本教学", "学习研究")
        self.assertEqual({r["topic"] for r in self.app.memory_map(self.reader)["topic_index"]},
                         {"工作项目", "学习研究"})
        self.assertEqual(len(self.app.memory_map(self.reader, egress=False)["topic_index"]), 3)
        pack = self.app.context(self.reader, "蓝盒", deep=True, topic="工作项目")
        self.assertEqual([i["id"] for i in pack["memories"]], [key])
        self.assertEqual([i["id"] for i in pack["evidence"]], [raw])
        self.assertEqual(self.app.context(self.reader, "", topic="日常生活")["memories"], [])
        excluded = self.app.context(self.reader, "", exclude_evidence=raw)
        self.assertNotIn("工作项目", str(excluded["topic_index"]))
        path = self.app.memory.export_views()["MEMORY"]
        self.assertLessEqual(len(path.read_text(encoding="utf-8").splitlines()), 150)
        self.assertNotIn("日常生活", path.read_text(encoding="utf-8"))
        self.ledger.hide(raw)
        self.assertEqual(self.app.read_topic(self.reader, "工作项目")["items"], [])
        self.assertNotIn("工作项目", str(self.app.memory_map(self.reader)))
        self.app.memory.export_views(automatic=True)
        self.assertNotIn("工作项目", path.read_text(encoding="utf-8"))
        with self.assertRaises(MemoryFailure):
            self.app.read_topic(self.writer, "工作项目")

    def test_fact_navigation_redaction_and_budget(self):
        key, raw = self.add("internal.project.slot", "合成收件人为 contact@example.org", "工作项目", kind="fact")
        item = self.app.read_topic(self.reader, "工作项目")["items"][0]
        self.assertEqual(item["fact_key"], "fact:" + key)
        self.assertNotIn("slot", item)
        self.assertNotIn("@example.org", item["text"])
        overview = self.app.memory_map(self.reader)["topic_index"][0]["overview"]
        self.assertIn("[redacted]", overview)
        self.assertNotIn("@example.org", overview)
        self.assertEqual(self.app.read_fact(self.reader, item["fact_key"])["fact"]["id"], key)
        for ix in range(5):
            self.add("case" + str(ix), "预算核对" * 45, "工作项目")
        for result in (self.app.read_topic(self.reader, "工作项目", budget=512),
                       self.app.context(self.reader, "核对", budget=512, topic="工作项目", deep=True),
                       self.app.context(self.reader, "核对", budget=512)):
            self.assertLessEqual(len(encode(result).encode()), 512)
            self.assertTrue(result["truncated"])
        self.ledger.hide(raw, purge=True)
        self.assertIsNone(self.app.read_fact(self.reader, item["fact_key"])["fact"])
        with self.assertRaisesRegex(MemoryFailure, "invalid_topic"):
            self.app.context(self.reader, "", topic="invalid")

    def test_previous_fact_uses_effective_history_and_keeps_knowledge_cutoff(self):
        def version(source, body, **kwargs):
            raw = self.ledger.capture(self.writer, Event("venue", source, "user", body))
            mid = self.app.memory.propose(Draft("fact", "venue", body, (EvidenceRef(raw, 0, len(body), body),), **kwargs))
            self.app.memory.owner_decide(mid, accept=True)
            return mid, raw
        first, raw = version("first", "东门", valid_at="2020-01-01T00:00:00Z")
        second, _ = version("second", "南门", action="change", target=first, valid_at="2020-03-01T00:00:00Z")
        cutoff = self.app.read_fact(self.reader, "venue")["fact"]["known_at"]
        third, _ = version("third", "西门", action="correct", target=second)
        self.assertEqual(self.app.read_fact(self.reader, "fact:" + third, previous=True)["fact"]["id"], first)
        self.assertEqual(self.app.read_fact(self.reader, "venue", known_at=cutoff, previous=True)["fact"]["id"], first)
        self.assertIsNone(self.app.read_fact(self.reader, "venue", valid_at="2020-02-01T00:00:00Z",
                                            previous=True)["fact"])
        self.ledger.hide(raw)
        self.assertIsNone(self.app.read_fact(self.reader, "venue", previous=True)["fact"])
        with self.assertRaisesRegex(MemoryFailure, "invalid_arguments"):
            self.app.dispatch(self.reader, "read_fact", {"slot": "venue", "previous": "true"})

    def test_upgrade_backfills_legacy_records_and_is_repeatable(self):
        key, _ = self.add("sample", "旧账本的合成项目", None)
        with self.ledger.transaction(write=True) as db:
            db.execute("DROP TRIGGER assign_memory_topic")
            db.execute("DROP TABLE memory_topics")
            db.execute("DROP TABLE evidence_clock")
        for _ in range(2):
            upgraded = Application(Ledger(self.ledger.root))
            self.assertEqual([i["id"] for i in upgraded.read_topic(self.reader, "共同经历")["items"]], [key])
            self.assertEqual(upgraded.memory_map(self.reader)["topic_index"][0]["count"], 1)

    def test_fact_lookup_respects_valid_time_expiry_and_omits_confirmation_receipts(self):
        text = "合成票据适用期限"
        raw = self.ledger.capture(self.writer, Event("sample", "dated", "user", text))
        ref = EvidenceRef(raw, 0, len(text), text)
        key = self.app.memory.propose(Draft("fact", "dated", text, (ref,), valid_at="2020-01-01T00:00:00Z",
                                            expires_at="2020-01-03T00:00:00Z"))
        self.app.memory.owner_decide(key, accept=True)
        self.assertEqual(self.app.read_fact(self.reader, "dated", valid_at="2020-01-02T00:00:00Z")["fact"]["id"], key)
        self.assertIsNone(self.app.read_fact(self.reader, "dated")["fact"])
        approval = self.ledger.capture(self.writer, Event("sample", "confirm", "user", "收到", proposal=key, approve=True))
        draft = Draft("fact", "receipt", "收到", (EvidenceRef(approval, 0, 2, "收到"),))
        receipt_fact = self.app.memory.propose(draft)
        self.app.memory.owner_decide(receipt_fact, accept=True)
        for slot in ("receipt", "fact:" + receipt_fact):
            self.assertIsNone(self.app.read_fact(self.reader, slot)["fact"])

    def test_topic_query_ranks_unique_match_before_truncating_recent_hits(self):
        target, _ = self.add("original", "蓝盒子 ALPINE-5720", "工作项目")
        for ix in range(50):
            self.add("other" + str(ix), "蓝盒子其他样本", "工作项目")
        result = self.app.context(self.reader, "蓝盒子 ALPINE-5720", topic="工作项目")
        self.assertEqual(result["memories"][0]["id"], target)
        self.assertEqual(self.app.context(self.reader, "？", topic="工作项目")["memories"], [])
