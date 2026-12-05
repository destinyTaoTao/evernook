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
            original = "📌：" + body + "。"
            raw = self.ledger.capture(self.writer, Event("venue", source, "user", original,
                                                        occurred_at="2019-12-31T23:00:00+08:00"))
            mid = self.app.memory.propose(Draft("fact", "venue", body, (EvidenceRef(raw, 2, 2 + len(body), body),),
                                               **kwargs))
            self.app.memory.owner_decide(mid, accept=True)
            return mid, raw
        first, raw = version("first", "东门", valid_at="2020-01-01T00:00:00Z")
        second, wrong_raw = version("second", "南门", action="change", target=first, valid_at="2020-03-01T00:00:00Z")
        cutoff = self.app.read_fact(self.reader, "venue")["fact"]["known_at"]
        third, corrected_raw = version("third", "西门", action="correct", target=second)
        legacy = self.app.read_fact(self.reader, "venue", previous=True)
        self.assertEqual(set(legacy), {"fact", "truncated"})
        self.assertEqual(self.app.read_fact(self.reader, "venue", previous=True, include_quotes=False), legacy)
        prior = self.app.read_fact(self.reader, "fact:" + third, previous=True, include_quotes=True)
        self.assertEqual(prior, {**legacy, "quotes": [{"id": raw, "role": "user",
            "occurred_at": "2019-12-31T15:00:00.000000+00:00", "start": 2, "end": 4, "text": "东门"}]})
        for filters, expected_version, expected_source in (
            ({"known_at": cutoff, "previous": True}, first, raw),
            ({"known_at": cutoff}, second, wrong_raw),
            ({}, third, corrected_raw),
            ({"valid_at": "2020-02-01T00:00:00Z"}, first, raw),
        ):
            result = self.app.read_fact(self.reader, "venue", include_quotes=True, **filters)
            self.assertEqual(result["fact"]["id"], expected_version)
            self.assertEqual([quote["id"] for quote in result["quotes"]], [expected_source])
        empty = {"fact": None, "quotes": [], "truncated": False}
        self.assertEqual(self.app.read_fact(self.reader, "venue", valid_at="2020-02-01T00:00:00Z",
                                            previous=True, include_quotes=True), empty)
        self.assertEqual(self.app.read_fact(self.reader, "unknown", include_quotes=True), empty)
        self.ledger.hide(raw)
        self.assertEqual(self.app.read_fact(self.reader, "venue", previous=True, include_quotes=True), empty)
        for flag in ("previous", "include_quotes"):
            with self.assertRaisesRegex(MemoryFailure, "invalid_arguments"):
                self.app.dispatch(self.reader, "read_fact", {"slot": "venue", flag: "true"})

    def test_fact_quotes_fit_the_full_response_and_share_egress_filtering(self):
        original = "仅供核对 contact@example.org"
        raw = self.ledger.capture(self.writer, Event("sample", "contact", "user", original,
                                                    occurred_at="2020-01-01T00:00:00Z"))
        start = original.index("contact")
        long = "合成原话" * 80
        large = self.ledger.capture(self.writer, Event("sample", "long", "user", long))
        key = self.app.memory.propose(Draft("fact", "contact", "合成联系人", (
            EvidenceRef(raw, start, start + 7, "contact"), EvidenceRef(large, 0, len(long), long))))
        self.app.memory.owner_decide(key, accept=True)
        shown = self.app.read_fact(self.reader, "contact", include_quotes=True)
        self.assertEqual(shown["quotes"][0]["text"], "[redacted]")
        self.assertEqual(shown["quotes"][0]["end"] - shown["quotes"][0]["start"], 7)
        local = self.app.read_fact(self.reader, "contact", include_quotes=True, egress=False)
        self.assertEqual([quote["text"] for quote in local["quotes"]], ["contact", long])
        limited = self.app.read_fact(self.reader, "contact", include_quotes=True, budget=700)
        self.assertEqual(limited, {"fact": shown["fact"], "quotes": [shown["quotes"][0]], "truncated": True})
        self.assertLessEqual(len(encode(limited).encode()), 700)
        self.add("long-summary", long, "工作项目", kind="fact")
        self.assertEqual(self.app.read_fact(self.reader, "long-summary", include_quotes=True, budget=512),
                         {"fact": None, "quotes": [], "truncated": True})
        private, _ = self.add("private", "合成私人事实", "工作项目", Privacy.PRIVATE, kind="fact")
        no_private = self.ledger.pair("public-reader", {"recall"})
        empty = {"fact": None, "quotes": [], "truncated": False}
        self.assertEqual(self.app.read_fact(self.reader, "private", include_quotes=True), empty)
        self.assertEqual(self.app.read_fact(no_private, "private", include_quotes=True, egress=False), empty)
        result = self.app.read_fact(self.reader, "private", include_quotes=True, egress=False)
        self.assertEqual(result["fact"]["id"], private)
        self.assertEqual([quote["text"] for quote in result["quotes"]], ["合成私人事实"])
        with self.assertRaisesRegex(MemoryFailure, "permission_denied"):
            self.app.read_fact(self.writer, "contact", include_quotes=True)

    def test_fact_quotes_do_not_expose_hidden_model_basis(self):
        text = "合成事实依据"
        raw = self.ledger.capture(self.writer, Event("sample", "reference", "user", text))
        basis = self.ledger.capture(self.writer, Event("sample", "basis", "user", "其他上下文依据"))
        draft = Draft("fact", "basis", "合成事实", (EvidenceRef(raw, 0, len(text), text),))
        with self.ledger.transaction(write=True) as db:
            key = self.app.memory._propose(db, draft, basis=frozenset({basis}))
        self.app.memory.owner_decide(key, accept=True)
        shown = self.app.read_fact(self.reader, "basis", include_quotes=True)
        self.assertEqual([quote["id"] for quote in shown["quotes"]], [raw])
        self.ledger.hide(basis)
        self.assertEqual(self.app.read_fact(self.reader, "basis", include_quotes=True),
                         {"fact": None, "quotes": [], "truncated": False})

    def test_fact_quotes_pack_to_the_last_response_byte(self):
        text = "合成事实摘要和背景" * 24
        refs = []
        for i, quote in enumerate(("第一条简短引文", "第二条较长引文" * 6), start=1):
            raw = self.ledger.capture(self.writer, Event("sample", f"edge-{i}", "user", quote,
                                                        occurred_at=f"2020-01-0{i}T00:00:00Z"))
            refs.append(EvidenceRef(raw, 0, len(quote), quote))
        key = self.app.memory.propose(Draft("fact", "exact-budget", text, tuple(refs)))
        self.app.memory.owner_decide(key, accept=True)

        full = self.app.read_fact(self.reader, "exact-budget", include_quotes=True)
        self.assertEqual(len(full["quotes"]), 2)
        self.assertFalse(full["truncated"])
        fact_only = {**full, "quotes": [], "truncated": True}
        first_quote = {**full, "quotes": full["quotes"][:1], "truncated": True}
        empty = {**fact_only, "fact": None}
        fact_bytes = len(encode(fact_only).encode())
        first_bytes = len(encode(first_quote).encode())
        full_bytes = len(encode(full).encode())
        for budget, expected in (
            (fact_bytes - 1, empty),
            (fact_bytes, fact_only),
            (fact_bytes + 1, fact_only),
            (first_bytes - 1, fact_only),
            (first_bytes, first_quote),
            (full_bytes - 1, first_quote),
            (full_bytes, full),
        ):
            with self.subTest(budget=budget):
                result = self.app.read_fact(self.reader, "exact-budget", include_quotes=True, budget=budget)
                self.assertEqual(result, expected)
                self.assertLessEqual(len(encode(result).encode()), budget)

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
        empty = {"fact": None, "quotes": [], "truncated": False}
        self.assertEqual(self.app.read_fact(self.reader, "dated", include_quotes=True), empty)
        dated = self.app.read_fact(self.reader, "dated", valid_at="2020-01-02T00:00:00Z", include_quotes=True)
        self.assertEqual([quote["id"] for quote in dated["quotes"]], [raw])
        approval = self.ledger.capture(self.writer, Event("sample", "confirm", "user", "收到", proposal=key, approve=True))
        draft = Draft("fact", "receipt", "收到", (EvidenceRef(approval, 0, 2, "收到"),))
        receipt_fact = self.app.memory.propose(draft)
        self.app.memory.owner_decide(receipt_fact, accept=True)
        for slot in ("receipt", "fact:" + receipt_fact):
            self.assertEqual(self.app.read_fact(self.reader, slot, include_quotes=True), empty)

    def test_topic_query_ranks_unique_match_before_truncating_recent_hits(self):
        target, _ = self.add("original", "蓝盒子 ALPINE-5720", "工作项目")
        for ix in range(50):
            self.add("other" + str(ix), "蓝盒子其他样本", "工作项目")
        result = self.app.context(self.reader, "蓝盒子 ALPINE-5720", topic="工作项目")
        self.assertEqual(result["memories"][0]["id"], target)
        self.assertEqual(self.app.context(self.reader, "？", topic="工作项目")["memories"], [])
