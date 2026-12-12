from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

from evernook import Event, EvidenceRef, Ledger, MemoryFailure, Privacy
from evernook.memory import Draft
from evernook.models import encode, timestamp
from evernook.service import Application


class TopicTests(TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.ledger = Ledger.create(Path(temp.name) / "memory")
        self.app = Application(self.ledger)
        self.writer = self.ledger.pair("writer", {"capture"})
        self.reader = self.ledger.pair("local-reader", {"recall", "private"})

    def add(self, slot, text, topic, privacy=Privacy.NORMAL, kind="episode", *, action="assert", **options):
        source = slot if action == "assert" else f"{slot}-{action}"
        raw = self.ledger.capture(self.writer, Event("sample", source, "user", text, privacy=privacy))
        draft = Draft(kind, slot, text, (EvidenceRef(raw, 0, len(text), text),), topic=topic, action=action, **options)
        key = self.app.memory.propose(draft)
        self.app.memory.owner_decide(key, accept=True)
        return key, raw

    def revise(self, slot, text, topic, target, *, action="change", **options):
        return self.add(slot, text, topic, kind="fact", action=action, target=target, **options)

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

    def test_topic_code_priority_uses_only_the_visible_text_for_egress(self):
        topic = "事实资料"
        for scenario, code in (("current", "TT-4853"), ("alias", "KK-6271")):
            with self.subTest(scenario=scenario):
                text = "请去 https://example.org/records/" + code + " 查看。"
                focus, _ = self.add(scenario, text, topic, kind="fact")
                if scenario == "alias":
                    focus, _ = self.revise(scenario, "找前台核对。", topic, focus)
                fragment, _ = self.add(scenario + "-fragment", code + "Z", topic)
                for egress, expected in ((True, [fragment, focus]), (False, [focus, fragment])):
                    pack = self.app.memory.context(self.reader, "请查" + code, topic=topic, egress=egress,
                                                   vector_ids=(fragment, focus))
                    self.assertEqual([row["id"] for row in pack["memories"]], expected)
                    if egress:
                        self.assertNotIn("https://", encode(pack))

    def test_topic_code_fragments_never_become_whole_after_redaction_or_normalization(self):
        topic = "事实资料"
        for index, template in enumerate(("{}--EXT", "É{}", "{}é", "İ{}", "{}\u0338Y", "{}\u2011EXT",
                                           "{}https://example.org/",
                                           "https://example.org/{} {}https://example.org/")):
            for alias in (False, True):
                with self.subTest(template=template, alias=alias):
                    code = f"UC-{3410 + 11 * index + 110 * alias}"
                    slot = "fragment-" + code
                    body = template.format(code, code)
                    focus, _ = self.add(slot, body, topic, kind="fact")
                    if alias:
                        focus, _ = self.revise(slot, "去北门。", topic, focus)
                    first, _ = self.add(slot + "-other", code + "_ZZ", topic)
                    pack = self.app.memory.context(self.reader, "请查" + code, topic=topic, egress=True,
                                                   vector_ids=(first, focus))
                    self.assertEqual([row["id"] for row in pack["memories"]][:2], [first, focus])

    def test_topic_code_handles_digit_first_and_late_mentions_without_adding_candidates(self):
        topic = "事实资料"
        for index, code in enumerate(("12-AB9", "NV-3241")):
            slot = f"entry-{index}"
            old, _ = self.add(slot, code, topic, kind="fact")
            current, _ = self.revise(slot, "从右侧进入。", topic, old)
            fragment, _ = self.add(slot + "-fragment", code + "Z", topic)
            primary, _ = self.add(slot + "-primary", "编号" + code, topic)
            for prefix in ("查", "zzz " * 24):
                with self.subTest(prefix=prefix, code=code):
                    pack = self.app.memory.context(self.reader, prefix + code, topic=topic,
                                                   vector_ids=(fragment, current, primary))
                    self.assertEqual([row["id"] for row in pack["memories"]], [primary, current, fragment])
            unrelated = self.app.memory.context(self.reader, "zzz " * 24 + code, topic=topic)
            self.assertEqual(unrelated["memories"], [])

    def test_topic_code_uses_only_visible_query_codes_in_a_comparison(self):
        topic = "事实资料"
        first, _ = self.add("listed", "记录 XN-4200。", topic)
        other, _ = self.add("hidden", "记录 YT-5600。", topic)
        fragment, _ = self.add("fragment", "记录 YT-5600Z。", topic)
        question = "对比 XN-4200 和 https://example.org/YT-5600 的记录"
        # The lexical and vector ranks together put the fragment first,
        # then XN-4200 and YT-5600. Only the visible codes move ahead.
        for egress, expected in ((True, [first, fragment, other]), (False, [first, other, fragment])):
            pack = self.app.memory.context(self.reader, question, topic=topic, egress=egress,
                                           vector_ids=(fragment, other, first))
            self.assertEqual([row["id"] for row in pack["memories"]], expected)

    def test_topic_ordinary_quantities_keep_the_existing_order(self):
        topic = "事实资料"
        for quantity in ("9000", "12kg", "1e-3"):
            first, _ = self.add("value-" + quantity, quantity, topic)
            other, _ = self.add("other-" + quantity, quantity + "Z", topic)
            pack = self.app.memory.context(self.reader, "查询" + quantity, topic=topic,
                                           vector_ids=(other, first))
            self.assertEqual([row["id"] for row in pack["memories"]], [other, first])

    def test_topic_prioritizes_explicit_codes_and_han_punctuation(self):
        topic = "事实资料"
        for index, (query, code) in enumerate((("请查编号 12AB", "12ab"), ("葛\U000e0100XR-9000", "XR-9000"),
                                                ("编号——XZ-7412", "XZ-7412"), ("查VR\u20119033", "VR\u20119033"))):
            with self.subTest(query=query):
                slot = "box-" + str(index)
                exact, _ = self.add(slot, code, topic)
                old, _ = self.add(slot + "-old", code, topic, kind="fact")
                current, _ = self.revise(slot + "-old", "仍在前台", topic, old)
                fragment, _ = self.add(slot + "-partial", code + "Z", topic)
                result = self.app.memory.context(self.reader, "zzz " * 24 + query, topic=topic,
                                                 vector_ids=(fragment, current, exact))
                self.assertEqual([row["id"] for row in result["memories"]], [exact, current, fragment])

    def test_topic_alias_priority_stops_at_retraction_even_after_a_new_change(self):
        topic = "事实资料"
        code = "NV-1204"
        old, _ = self.add("entry", code, topic, kind="fact")
        gone, _ = self.revise("entry", "作废", topic, old, action="retract")
        current, _ = self.revise("entry", "改走北门", topic, gone)
        fragment, _ = self.add("other", code + "_EXT", topic)
        for query in ("查" + code, "zzz " * 24 + code):
            for egress in (False, True):
                with self.subTest(egress=egress, query=query):
                    pack = self.app.memory.context(self.reader, query, topic=topic, budget=640,
                                                   vector_ids=(fragment, current), egress=egress)
                    self.assertEqual([row["id"] for row in pack["memories"]], [fragment])

    def test_topic_query_exact_old_code_ranks_current_value_before_fragment_hits(self):
        topic = "事实资料"
        old, old_raw = self.add("venue", "过往登记，编号 VK-7310。", topic, kind="fact")
        current, current_raw = self.revise("venue", "轻舟音乐会凭证号码 CY-123。", topic, old, action="correct")
        other, other_raw = self.add("other", "合成记录分册已校对，编号 YS-8731。", topic, kind="fact")

        for query in ("VK-7310", "请查vk-7310对应的编号"):
            with self.subTest(query=query):
                full = self.app.memory.context(self.reader, query, topic=topic, deep=True, egress=True)
                self.assertEqual([item["id"] for item in full["memories"]], [current, other])
                self.assertEqual([item["id"] for item in full["evidence"]], [current_raw, other_raw])
                self.assertNotIn(old_raw, encode(full))
                self.assertNotIn("VK-7310", encode(full))

        for budget in (512, 640):
            with self.subTest(budget=budget):
                pack = self.app.memory.context(self.reader, "VK-7310", topic=topic, budget=budget,
                                               deep=True, egress=True)
                shown = {item["id"] for item in pack["memories"] + pack["evidence"]}
                self.assertTrue(shown)
                self.assertLessEqual(shown, {current, current_raw})
                self.assertLessEqual(len(encode(pack).encode()), budget)
                self.assertTrue(pack["truncated"])

    def test_topic_query_exact_codes_preserve_primary_and_alias_ties_in_hybrid(self):
        topic = "事实资料"
        code = "NV-1204"
        text = "登记编号" + code
        older, _ = self.add("first", text, topic, kind="fact")
        first_old, _ = self.add("first-alias", text, topic, kind="fact")
        first_alias, _ = self.revise("first-alias", "走东门", topic, first_old)
        second_old, _ = self.add("second-alias", text, topic, kind="fact")
        second_alias, _ = self.revise("second-alias", "走西门", topic, second_old)
        newer, _ = self.add("second", text, topic, kind="fact")
        fragments = [self.add(f"fragment-{i}", distractor, topic)[0]
                     for i, distractor in enumerate(("XNV-1204", "NV-12045", "NV-1204-EXT", "NV-1204_EXTRA"))]
        source = self.ledger.capture(self.writer, Event("sample", "quote-only", "user", code))
        quote_only = self.app.memory.propose(Draft("episode", "quote-only", "只看地图",
                                                  (EvidenceRef(source, 0, len(code), code),), topic=topic))
        self.app.memory.owner_decide(quote_only, accept=True)

        for query in (code, "请查ｎｖ－１２０４的入口"):
            with self.subTest(query=query):
                result = self.app.memory.context(self.reader, query, topic=topic, deep=True, egress=True,
                                                 vector_ids=(fragments[0],))
                self.assertEqual(result["retrieval"], "hybrid")
                hits = [item["id"] for item in result["memories"]]
                self.assertEqual(hits[:4], [newer, older, second_alias, first_alias])
                self.assertCountEqual(hits[4:], [*fragments, quote_only])

    def test_topic_query_disallowed_aliases_cannot_raise_a_vector_hit(self):
        topic = "事实资料"
        when = "2026-01-03T00:00:00Z"
        public = self.ledger.pair("public-reader", {"recall"})
        for scenario, code in (
            ("cross_topic", "AX-7012"), ("hidden_ref", "BX-7234"), ("hidden_approval", "CX-7456"),
            ("excluded_ref", "DX-7678"), ("excluded_approval", "EX-7890"), ("expired", "FX-7912"),
            ("future", "GX-7134"), ("private", "HX-7356"), ("retracted", "JX-7578"),
        ):
            with self.subTest(scenario=scenario):
                # Both visible candidates are vector hits. The longer identifier is
                # first under the original order unless the old version raises its slot.
                future = scenario == "future"
                prior_body, revised_body = ("走东门", code) if future else (code, "走东门")
                older_topic = "日常生活" if scenario == "cross_topic" else topic
                privacy = Privacy.PRIVATE if scenario == "private" else Privacy.NORMAL
                valid_at = "2026-01-04T00:00:00Z" if future else None
                expires = "2026-01-02T00:00:00Z" if scenario == "expired" else None
                with patch("evernook.memory.timestamp", side_effect=lambda value=None: timestamp(
                        value or "2026-01-01T00:00:00Z")):
                    old, raw = self.add(scenario, prior_body, older_topic, privacy, kind="fact", expires_at=expires)
                    revised, _ = self.revise(
                        scenario, revised_body, topic, old,
                        action="retract" if scenario == "retracted" else "change", privacy=privacy, valid_at=valid_at)
                    current = old if future else revised
                    fragment, _ = self.add(f"{scenario}-fragment", code + "Z", topic)
                with self.ledger.transaction() as db:
                    approval = db.execute("SELECT approval FROM memories WHERE id=?", (old,)).fetchone()["approval"]
                if scenario == "hidden_ref":
                    self.ledger.hide(raw)
                elif scenario == "hidden_approval":
                    self.ledger.hide(approval)
                exclude = {"excluded_ref": raw, "excluded_approval": approval}.get(scenario)
                with patch("evernook.memory.timestamp", return_value=timestamp(when)):
                    result = self.app.memory.context(public, code, topic=topic, egress=False,
                                                     vector_ids=(fragment, current), exclude_evidence=exclude)
                    self.assertEqual([item["id"] for item in result["memories"]],
                                     [fragment] if scenario in {"private", "retracted"} else [fragment, current])
                    if scenario == "private":
                        allowed = self.app.memory.context(self.reader, code, topic=topic,
                                                          vector_ids=(fragment, current))
                        self.assertEqual([item["id"] for item in allowed["memories"]], [current, fragment])

    def test_topic_query_ranks_unique_match_before_truncating_recent_hits(self):
        target, _ = self.add("original", "蓝盒子 ALPINE-5720", "工作项目")
        for ix in range(50):
            self.add("other" + str(ix), "蓝盒子其他样本", "工作项目")
        result = self.app.context(self.reader, "蓝盒子 ALPINE-5720", topic="工作项目")
        self.assertEqual(result["memories"][0]["id"], target)
        self.assertEqual(self.app.context(self.reader, "？", topic="工作项目")["memories"], [])

    def test_topic_query_keeps_only_current_scoped_hits_across_retrieval_paths(self):
        topic = "工作项目"
        occurred = timestamp("2026-01-01T00:00:00Z")
        originals = {}

        def publish(source, text, *, slot=None, action="assert", target=None, assigned=topic,
                    privacy=Privacy.NORMAL, quote=None):
            body = quote or text
            raw = self.ledger.capture(self.writer, Event("sample", source, "user", body, occurred, privacy))
            key = self.app.memory.propose(Draft("fact" if slot else "episode", slot or source, text,
                                               (EvidenceRef(raw, 0, len(body), body),),
                                               action=action, target=target, topic=assigned))
            self.app.memory.owner_decide(key, accept=True)
            originals[key] = {"id": raw, "kind": "original", "role": "user", "text": body,
                              "occurred_at": occurred, "pinned": False, "privacy": int(privacy)}
            return key

        old = publish("old", "saffron", slot="gate")
        current = publish("current", "Use east gate", slot="gate", action="change", target=old)
        moved = publish("moved", "saffron", slot="moved")
        publish("moved-new", "Use west gate", slot="moved", action="change", target=moved, assigned="日常生活")
        foreign = publish("foreign", "saffron", slot="foreign", assigned="日常生活")
        publish("foreign-new", "Use north gate", slot="foreign", action="change", target=foreign)
        hidden = publish("hidden", "saffron", slot="hidden")
        publish("hidden-new", "Use south gate", slot="hidden", action="change", target=hidden)
        self.ledger.hide(originals[hidden]["id"])
        retired = publish("retired", "saffron", slot="retired")
        publish("retired-new", "Closed", slot="retired", action="retract", target=retired)
        private_old = publish("private-old", "violet", slot="private", privacy=Privacy.PRIVATE)
        private = publish("private-new", "Use green gate", slot="private", action="change", target=private_old,
                          privacy=Privacy.PRIVATE)
        first = publish("first", "saffron")
        second = publish("second", "saffron")
        source_only = publish("source-only", "Outdoor map", quote="saffron")
        semantic = publish("semantic", "Check the signs")
        public_reader = self.ledger.pair("public-reader", {"recall"})

        def assert_pack(hit_ids, original_ids=(), *, reader=self.reader, query="saffron", egress=True, **filters):
            navigation = self.app.read_topic(reader, topic, egress=egress)["items"]
            items = {item["id"]: item for item in navigation}
            local_fields = {} if egress else {"entry": "writer", "session": "sample", "branch": "main"}
            actual = self.app.memory.context(reader, query, topic=topic, egress=egress, **filters)
            self.assertEqual(actual, {
                "budget_unit": "utf8_bytes", "soul": [], "user": [], "active": [], "care": [],
                "memories": [items[key] for key in hit_ids],
                "evidence": [{**originals[key], **local_fields} for key in original_ids],
                "truncated": False, "retrieval": "hybrid" if filters.get("vector_ids") else "lexical",
            })

        assert_pack([second, first, current])
        assert_pack([second, first, source_only, current], [second, first, source_only, current], deep=True)
        assert_pack([second, first], exclude_evidence=originals[old]["id"])
        assert_pack([second, first], exclude_evidence=originals[current]["id"])
        assert_pack([second, first, semantic, source_only, current], [second, first, semantic, source_only, current],
                    deep=True, vector_ids=(semantic, foreign, hidden, private, old, first))
        assert_pack([], query="violet", deep=True)
        assert_pack([], query="violet", deep=True, egress=False, reader=public_reader)
        assert_pack([private], [private], query="violet", deep=True, egress=False)

    def test_topic_query_ranks_vector_only_hits_when_terms_are_empty(self):
        topic = "工作项目"
        first, _ = self.add("first", "Check the map", topic)
        newer, _ = self.add("newer", "Check the signs", topic)
        outside, _ = self.add("outside", "Check the plan", "日常生活")
        items = {item["id"]: item for item in self.app.read_topic(self.reader, topic)["items"]}
        with patch.object(self.app.vectors, "search", return_value=[first, outside, newer]):
            result = self.app.context(self.reader, "？", topic=topic)
        self.assertEqual(result, {
            "budget_unit": "utf8_bytes", "soul": [], "user": [], "active": [], "care": [],
            "memories": [items[first], items[newer]], "evidence": [], "truncated": False, "retrieval": "hybrid",
        })

    def test_topic_query_keeps_aliases_within_effective_and_expiry_boundaries(self):
        base = "2026-01-01T00:00:00Z"
        start = "2026-01-02T00:00:00Z"
        end = "2026-01-03T00:00:00Z"
        with patch("evernook.memory.timestamp", side_effect=lambda value=None: timestamp(value or base)):
            old, _ = self.add("pass", "旧标记 saffron", "工作项目", kind="fact")
            raw = self.ledger.capture(self.writer, Event("sample", "new-pass", "user", "新标记 violet"))
            current = self.app.memory.propose(Draft("fact", "pass", "新标记 violet",
                (EvidenceRef(raw, 0, len("新标记 violet"), "新标记 violet"),),
                action="change", target=old, valid_at=start, expires_at=end, topic="工作项目"))
            self.app.memory.owner_decide(current, accept=True)
        for instant, expected in ((base, [old]), (start, [current]), (end, [])):
            with self.subTest(instant=instant), patch("evernook.memory.timestamp", return_value=timestamp(instant)):
                result = self.app.memory.context(self.reader, "saffron", topic="工作项目")
                self.assertEqual([item["id"] for item in result["memories"]], expected)
