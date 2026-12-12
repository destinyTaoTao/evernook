import json
from importlib.util import find_spec
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase, skipUnless
from unittest.mock import patch

from evernook import Event, EvidenceRef, Ledger, MemoryFailure, Privacy
from evernook import consolidation
from evernook.catalog import query
from evernook.memory import Draft
from evernook.meditation import Meditation
from evernook.models import timestamp
from evernook.providers import ModelRouter, Provider
from evernook.vector import VectorSearch


class ConsolidationTests(TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.ledger = Ledger.create(Path(temp.name) / "fixture")
        self.token = self.ledger.pair("fixture", {"capture", "recall"})
        model = Provider("http://127.0.0.1:19111", "synthetic")
        self.router = ModelRouter({"dream": {"local": model}, "micro": {"local": model}})
        self.worker = Meditation(self.ledger, self.router)

    def parent(self, slot, text, *, kind="episode", topic="工作项目", at=None, basis=(), level=Privacy.NORMAL):
        key = self.ledger.capture(self.token, Event("fixture", slot, "user", text, occurred_at=at, privacy=level))
        ref = EvidenceRef(key, 0, len(text), text)
        with self.ledger.transaction(write=True) as db:
            item = self.worker.memory._propose(db, Draft(kind, slot, text, (ref,), topic=topic),
                                               materialize=True, basis=frozenset(basis))
        if kind == "experience":
            self.worker.memory.owner_decide(item, accept=True)
        return item, {"id": key, "quote": text}

    @staticmethod
    def merge(parents, slot="aggregate"):
        return {"kind": "insight", "slot": slot, "text": "样例索引采用分段构建。",
                "sources": [p[1] for p in parents], "merge_subject": "样例索引", "merge_of": [p[0] for p in parents]}

    def read(self, resource, **args):
        with self.ledger.transaction() as db:
            return query(db, 0, resource, **args)

    def run_daily(self, drafts):
        with patch.object(self.router, "summarize", return_value=drafts):
            return self.worker.run_dream()

    def test_dream_can_verify_a_shared_method_cited_past_the_first_window(self):
        quote = "样例索引要先分段构建。"
        prefix = "前半段。" * 200
        raw = self.ledger.capture(self.token, Event("fixture", "long", "user", prefix + quote))
        ref = EvidenceRef(raw, len(prefix), len(prefix + quote), quote)
        with self.ledger.transaction(write=True) as db:
            key = self.worker.memory._propose(db, Draft("episode", "long", quote, (ref,), topic="工作项目"),
                                              materialize=True)
        other = self.parent("second", "样例索引通过分段构建验证。")
        draft = self.merge([(key, {"id": raw, "quote": quote}), other])
        reply = {"choices": [{"message": {"content": json.dumps({"drafts": [draft]})}}]}
        with patch.object(self.router, "_request", return_value=reply) as request:
            self.assertEqual(self.worker.run_dream()["status"], "completed")
        payload = json.loads(request.call_args.args[2]["messages"][-1]["content"])
        window = next(row["text"] for row in payload["sources"] if row["id"] == raw)
        self.assertIn(quote, window)
        self.assertLessEqual(len(window), 560)
        current, = self.read("memories")["items"]
        self.assertEqual(current["kind"], "insight")
        with self.ledger.transaction() as db:
            self.assertIsNotNone(db.execute("SELECT 1 FROM refs WHERE memory=? AND evidence=? AND start=? AND end=?",
                                            (current["id"], raw, ref.start, ref.end)).fetchone())

    def test_zero_offset_dream_resolves_quote_repeated_outside_the_visible_window(self):
        quote = "样例索引采用分段构建。"
        raw = self.ledger.capture(self.token, Event("fixture", "repeat", "user", quote + "甲" * 800 + quote))
        with self.ledger.transaction(write=True) as db:
            parent = self.worker.memory._propose(db, Draft("episode", "repeat", quote,
                (EvidenceRef(raw, 0, len(quote), quote),), topic="工作项目"), materialize=True)
        other = self.parent("other", "样例索引的分段构建已经完成。")
        merged = self.merge([(parent, {"id": raw, "quote": quote}), other])
        self.assertEqual(self.run_daily([merged])["status"], "completed")
        with self.ledger.transaction() as db:
            result = db.execute("""SELECT r.start,r.end FROM refs r JOIN memories m ON m.id=r.memory
                                   WHERE m.kind='insight' AND r.evidence=?""", (raw,)).fetchall()
        self.assertEqual([tuple(row) for row in result], [(0, len(quote))])

    def test_shared_long_source_only_advertises_the_parent_visible_in_its_one_window(self):
        first, last = "紫色卡片", "青色卡片"
        text = first + "甲" * 800 + last
        source = self.ledger.capture(self.token, Event("fixture", "long", "user", text))
        for slot, quote in (("first", first), ("last", last)):
            pos = text.index(quote)
            ref = EvidenceRef(source, pos, pos + len(quote), quote)
            with self.ledger.transaction(write=True) as db:
                self.worker.memory._propose(db, Draft("episode", slot, quote, (ref,), topic="工作项目"), materialize=True)
        reply = {"choices": [{"message": {"content": '{"drafts":[]}'}}]}
        with patch.object(self.router, "_request", return_value=reply) as request:
            self.assertEqual(self.worker.run_dream()["status"], "completed")
        payload = json.loads(request.call_args.args[2]["messages"][-1]["content"])
        window, = payload["sources"]
        self.assertEqual(len(payload["background"]), 2)
        self.assertNotEqual(first in window["text"], last in window["text"])
        for parent in payload["background"]:
            self.assertEqual(source in parent["source_ids"], parent["text"] in window["text"])

    def test_merge_archives_all_parents_preserves_lineage_and_inherited_withdrawal(self):
        extra = self.ledger.capture(self.token, Event("background", "0", "user", "样例索引的独立依据"))
        parents = [self.parent("one", "昨天启动样例索引的分段构建", at="2026-01-01T00:30:00+08:00",
                               basis=[extra]),
                   self.parent("two", "样例索引完成分段构建", kind="experience"),
                   self.parent("three", "样例索引通过分段构建验证", kind="insight")]
        draft = {**self.merge(parents), "text": "昨天启动样例索引的分段构建，随后验证通过。"}
        reply = {"choices": [{"message": {"content": json.dumps({"drafts": [draft]})}}]}
        with patch.object(self.router, "_request", return_value=reply) as request:
            self.assertEqual(self.worker.run_dream()["status"], "completed")
            payload = json.loads(request.call_args.args[2]["messages"][-1]["content"])
            self.assertEqual({r["id"] for r in payload["background"]}, {p[0] for p in parents})
            self.assertEqual(next(r["day"] for r in payload["sources"] if r["id"] == parents[0][1]["id"]),
                             "2026-01-01")
        current, = self.read("memories")["items"]
        self.assertIn("2025-12-31启动", current["text"])
        history = self.read("memories", state="historical")["items"]
        self.assertEqual({r["id"] for r in history}, {p[0] for p in parents})
        detail = self.read("memory_detail", id=current["id"])
        self.assertEqual(set(detail["merge_of"]), {p[0] for p in parents})
        self.assertEqual({r["id"] for r in detail["sources"]}, {p[1]["id"] for p in parents})
        for key, citation in parents:
            self.assertTrue(self.read("memory_detail", id=key)["archived"])
            self.assertEqual(self.read("evidence_detail", id=citation["id"])["text"], citation["quote"])
        with self.ledger.transaction() as db:
            # Emulate a still-loaded ANN file returning only old sequence numbers.
            stale = self.worker.memory._memory_candidates(db, [], [p[0] for p in parents], 0)
            self.assertFalse(stale)
            basis = {row[0] for row in db.execute("SELECT evidence FROM memory_basis WHERE memory=?", (current["id"],))}
            approval = db.execute("SELECT approval FROM memories WHERE id=?", (parents[1][0],)).fetchone()[0]
            self.assertIn(approval, basis)
            self.assertIn(extra, basis)
        self.ledger.hide(extra)
        self.assertEqual(self.read("memories")["items"], [])
        self.ledger.hide(extra, purge=True)
        with self.ledger.transaction() as db:
            self.assertIsNone(db.execute("SELECT id FROM memories WHERE id=?", (current["id"],)).fetchone())

    def test_invalid_cross_topic_private_and_missing_citations_leave_parents_current(self):
        a = self.parent("a", "样例索引分批验证")
        b = self.parent("b", "样例索引完成验证")
        c = self.parent("c", "样例索引课程笔记", topic="学习研究")
        unrelated = self.parent("other", "绘画展览开放入场")
        private = self.parent("private", "样例索引本机信息", level=Privacy.PRIVATE)
        invalid = [self.merge([a, c], "cross"), self.merge([a, unrelated], "unrelated"),
                   self.merge([a, private]), self.merge([a, a]),
                   {**self.merge([a, b]), "sources": [a[1]]}]
        self.assertEqual(self.run_daily(invalid)["status"], "completed")
        self.assertEqual({r["id"] for r in self.read("memories")["items"]}, {a[0], b[0], c[0], unrelated[0]})
        self.assertEqual(self.read("memories", state="historical")["items"], [])

    def test_overlapping_merges_archive_only_first_eligible_group(self):
        a = self.parent("a", "样例索引分段构建")
        b = self.parent("b", "样例索引支持分段恢复")
        c = self.parent("c", "样例索引验证分段读取")
        self.run_daily([self.merge([a, b]), self.merge([b, c], slot="another")])
        self.assertEqual({r["id"] for r in self.read("memories", state="historical")["items"]}, {a[0], b[0]})
        self.assertEqual(self.worker.status()["recent"][0]["rejected"], 1)
        self.assertIn(c[0], {r["id"] for r in self.read("memories")["items"]})

    def test_interrupted_commit_rolls_back_archives_and_replay_runs_once(self):
        parents = [self.parent("one", "样例索引分段构建"), self.parent("two", "样例索引分段校验")]
        job = self.worker.queue_daily()
        with patch.object(self.router, "summarize", return_value=[self.merge(parents)]):
            with patch("evernook.meditation.runs.finish", side_effect=RuntimeError("simulated crash")):
                with self.assertRaisesRegex(RuntimeError, "simulated crash"):
                    self.worker.run_due(job_id=job)
            with self.ledger.transaction(write=True) as db:
                self.assertEqual(db.execute("SELECT count(*) FROM dream_merges").fetchone()[0], 0)
                self.assertEqual(db.execute("SELECT count(*) FROM memories WHERE state='active'").fetchone()[0], 2)
                db.execute("UPDATE jobs SET lease_until=due WHERE id=?", (job,))
            self.worker = Meditation(Ledger(self.ledger.root), self.router)
            self.assertEqual(self.worker.run_due(job_id=job), "completed")
            self.assertEqual(self.worker.run_due(job_id=job), "idle")
        self.assertEqual(len(self.read("memories")["items"]), 1)

    @skipUnless(find_spec("usearch"), "optional ANN dependency")
    def test_loaded_ann_filters_retired_parents_before_and_after_rebuild(self):
        parents = [self.parent("one", "样例索引分段构建"), self.parent("two", "样例索引分段校验")]
        model = Provider("http://127.0.0.1:19112", "synthetic")
        vectors = VectorSearch(self.ledger, ModelRouter({"embedding": {"local": model}}))
        with patch.object(ModelRouter, "embeddings", side_effect=lambda tier, texts, **kw: [[1., 0.] for _ in texts]):
            self.assertEqual(vectors.rebuild(), 2)
            self.assertEqual(set(vectors.search("样例索引")), {p[0] for p in parents})
            self.run_daily([self.merge(parents)])
            self.assertEqual(vectors.search("样例索引"), [])
            self.assertEqual(vectors.rebuild(), 1)
            self.assertEqual(vectors.search("样例索引"), [self.read("memories")["items"][0]["id"]])

    def test_withdrawal_while_model_runs_rejects_entire_merge(self):
        parents = [self.parent("one", "样例索引分段构建"), self.parent("two", "样例索引分段校验")]
        def delayed(*args, **kwargs):
            self.ledger.hide(parents[0][1]["id"])
            return [self.merge(parents)]

        with patch.object(self.router, "summarize", side_effect=delayed):
            self.assertEqual(self.worker.run_dream()["status"], "completed")
        self.assertEqual([r["id"] for r in self.read("memories")["items"]], [parents[1][0]])
        self.assertEqual(self.read("memories", state="historical")["items"], [])

    def _retire_location(self, source, quote):
        memory = self.worker.memory
        old = memory.propose(Draft("fact", "location", quote, (EvidenceRef(source, 0, len(quote), quote),)))
        memory.owner_decide(old, accept=True)
        text = "样例索引改到南厅保存。"
        key = self.ledger.capture(self.token, Event("revision", "second", "user", text))
        changed = memory.propose(Draft("fact", "location", text, (EvidenceRef(key, 0, len(text), text),),
                                       action="change", target=old))
        memory.owner_decide(changed, accept=True)

    def test_dream_filters_superseded_summaries_before_selecting_eight(self):
        keep = {self.parent(f"keep-{i}", f"样例索引第 {i} 页已校对。")[0] for i in range(8)}
        old, source = self.parent("old", "样例索引放在东厅。")
        self._retire_location(source["id"], source["quote"])
        with self.ledger.transaction(write=True) as db:
            # Outside the recent window, the original can only arrive through a selected parent.
            db.execute("UPDATE evidence SET recorded='2001-01-01T00:00:00Z' WHERE id=?", (source["id"],))
        with patch.object(self.router, "summarize", return_value=[]) as model:
            self.assertEqual(self.worker.run_dream()["status"], "completed")
        self.assertEqual({row["id"] for row in model.call_args.kwargs["background"]}, keep)
        self.assertNotIn(source["id"], {row["id"] for row in model.call_args.args[2]})
        self.assertEqual(self.read("memory_detail", id=old)["state"], "historical")
        self.assertEqual(self.ledger.read(self.token, source["id"])["text"], source["quote"])

    def test_revision_during_dream_does_not_archive_independent_parent(self):
        old = self.parent("old", "样例索引放在东厅。")
        live = self.parent("live", "样例索引分段校对。")

        def respond(*args, background, **kwargs):
            self.assertEqual({row["id"] for row in background}, {old[0], live[0]})
            self._retire_location(old[1]["id"], old[1]["quote"])
            return [self.merge([old, live])]

        with patch.object(self.router, "summarize", side_effect=respond):
            self.assertEqual(self.worker.run_dream()["status"], "completed")
        self.assertTrue(self.read("memory_detail", id=live[0])["current"])
        self.assertFalse(self.read("memory_detail", id=old[0])["archived"])
        self.assertEqual(self.worker.status()["recent"][0]["rejected"], 1)
        with self.ledger.transaction() as db:
            self.assertEqual(db.execute("SELECT count(*) FROM dream_merges").fetchone()[0], 0)

    def test_wider_merge_quote_cannot_retire_two_supported_parents(self):
        old, valid = "样例索引放在东厅。", "样例索引分段校对。"
        key = self.ledger.capture(self.token, Event("fixture", "one", "user", old + valid))
        self._retire_location(key, old)
        ref = EvidenceRef(key, len(old), len(old + valid), valid)
        with self.ledger.transaction(write=True) as db:
            first = self.worker.memory._propose(db, Draft("episode", "one", valid, (ref,), topic="工作项目"),
                                                materialize=True)
        second = self.parent("two", "样例索引分段构建。")
        parents = [(first, {"id": key, "quote": old + valid}), second]
        self.assertEqual(self.run_daily([self.merge(parents)])["status"], "completed")
        self.assertEqual({row["id"] for row in self.read("memories", kind="episode")["items"]},
                         {first, second[0]})
        self.assertEqual(self.worker.status()["recent"][0]["rejection_reasons"], {"unsupported_merge_parent": 1})
        self.assertFalse(self.read("memories", state="all", kind="insight")["items"])

    def test_merge_cannot_depend_on_the_parent_it_will_archive(self):
        memory = self.worker.memory
        old = "入口是 A13。"
        source = self.ledger.capture(self.token, Event("door", "old", "user", old))
        original = memory.propose(Draft("fact", "entry", old, (EvidenceRef(source, 0, len(old), old),)))
        memory.owner_decide(original, accept=True)
        ticket = "样例索引凭据是 TK82。"
        raw = "入口由 A13 改为 B27，" + ticket
        key = self.ledger.capture(self.token, Event("door", "change", "user", raw))
        start = raw.index("B27")
        ref = EvidenceRef(key, start, start + 3, "B27")
        change = memory.propose(Draft("fact", "entry", "改为 B27。", (ref,), action="change", target=original))
        memory.owner_decide(change, accept=True)
        side = EvidenceRef(key, raw.index(ticket), len(raw), ticket)
        first = memory.propose(Draft("episode", "receipt", ticket, (side,), topic="工作项目"))
        memory.owner_decide(first, accept=True)
        second = self.parent("index", "样例索引已经完成校对。")
        parents = [(first, {"id": key, "quote": ticket}), second]
        self.assertTrue(self.read("memory_detail", id=first)["current"])
        self.assertEqual(self.run_daily([self.merge(parents)])["status"], "completed")
        self.assertEqual({row["id"] for row in self.read("memories", kind="episode")["items"]},
                         {first, second[0]})
        self.assertEqual(self.worker.status()["recent"][0]["rejection_reasons"], {"unsupported_merge_parent": 1})
        self.assertFalse(self.read("memories", state="all", kind="insight")["items"])

    def test_historical_approval_text_and_noncurrent_parent_are_excluded(self):
        first = self.parent("one", "样例索引先检查页码")
        second = self.parent("two", "样例索引随后检查色标")
        approval_text = "这是一条内部确认回执"
        approval = self.ledger.capture(self.token, Event("fixture", "owner", "user", approval_text,
                                                        proposal=first[0], approve=True))
        with self.ledger.transaction(write=True) as db:
            legacy = self.worker.memory._propose(db, Draft("insight", "legacy", approval_text, (
                EvidenceRef(approval, 0, len(approval_text), approval_text),)), materialize=True)

        def changed(*args, **kw):
            self.assertNotIn(approval, {s["id"] for s in args[2]})
            self.assertNotIn(legacy, {p["id"] for p in kw["background"]})
            ref = second[1]
            with self.ledger.transaction(write=True) as db:
                self.worker.memory._propose(db, Draft("episode", "two", "新版本",
                    (EvidenceRef(ref["id"], 0, len(ref["quote"]), ref["quote"]),)), materialize=True)
            return [self.merge([first, second])]

        with patch.object(self.router, "summarize", side_effect=changed):
            self.assertEqual(self.worker.run_dream()["status"], "completed")
        with self.ledger.transaction() as db:
            self.assertEqual(db.execute("SELECT count(*) FROM dream_merges").fetchone()[0], 0)
            self.assertEqual(db.execute("SELECT state FROM memories WHERE id=?", (first[0],)).fetchone()[0], "active")

    def test_micro_cannot_merge_or_archive(self):
        parents = [self.parent("one", "样例索引分段构建"), self.parent("two", "样例索引完成构建")]
        job = self.worker.end_session(self.token, "fixture")
        with patch.object(self.router, "summarize", return_value=[{**self.merge(parents), "kind": "episode"}]):
            self.assertEqual(self.worker.run_due(job_id=job), "completed")
        self.assertEqual({r["id"] for r in self.read("memories")["items"]}, {p[0] for p in parents})

    def test_calendar_anchors_never_use_job_clock_or_assume_a_timezone(self):
        ref = EvidenceRef("one", 0, 0, "下周一交接，明天检查记录")
        two = EvidenceRef("two", 0, 0, "明天记录")
        sources = {"one": {"local_at": "2026-01-01T00:01:00+14:00"}, "two": {}}
        self.assertEqual(consolidation.anchor_dates("下周一交接，明天检查", (ref,), sources), "2026-01-05交接，2026-01-02检查")
        self.assertEqual(consolidation.anchor_dates("明天记录", (ref, two), sources), "明天记录")
        sources["two"]["local_at"] = "2025-12-31T23:59:00-10:00"
        self.assertEqual(consolidation.anchor_dates("明天记录", (ref, two), sources), "明天记录")
        with self.assertRaisesRegex(MemoryFailure, "unsupported_dream_date"):
            consolidation.anchor_dates("2026-05-10记录", (two,), sources)

    def test_dream_accepts_unique_source_derived_iso_day_and_reports_wrong_day(self):
        source = self.parent("calendar", "昨天完成样例校对", at="2026-01-01T00:30:00+14:00")[1]
        draft = {"kind": "insight", "slot": "correct", "text": "2025-12-31完成样例校对", "sources": [source]}
        self.run_daily([draft, {**draft, "slot": "incorrect", "text": "2026-01-01完成样例校对"}])
        recent = self.worker.status()["recent"][0]
        self.assertEqual((recent["accepted"], recent["rejected"]), (1, 1))
        self.assertEqual(recent["rejection_reasons"], {"unsupported_dream_date": 1})

    def test_written_date_requires_unambiguous_cited_relative_day(self):
        refs = (EvidenceRef("a", 0, 2, "明天"), EvidenceRef("b", 0, 2, "明天"))
        for second in ({}, {"local_at": "2026-01-02T12:00:00+08:00"}):
            with self.subTest(second=second), self.assertRaisesRegex(MemoryFailure, "unsupported_dream_date"):
                consolidation.anchor_dates("2026-01-02取样", refs, {"a": {"local_at": "2026-01-01T23:00:00-10:00"},
                                                             "b": second})

    def test_dream_can_merge_cross_week_parents_with_a_full_recent_window(self):
        parents = [self.parent("old-a", "样例索引按批次校对"), self.parent("old-b", "样例索引通过校对")]
        with self.ledger.transaction(write=True) as db:
            for key, source in parents:
                db.execute("UPDATE memories SET decided='2001-01-01T00:00:00Z' WHERE id=?", (key,))
                db.execute("UPDATE evidence SET recorded='2001-01-01T00:00:00Z' WHERE id=?", (source["id"],))
        for i in range(12):
            self.parent(f"recent-{i}", f"合成课堂记录 {i}", topic="学习研究")

        def summarize(task, privacy, sources, *, facts, active, background):
            self.assertLessEqual(len(background), 8)
            self.assertLessEqual(len(sources), 24)
            self.assertTrue({key for key, _ in parents} <= {item["id"] for item in background})
            self.assertTrue({ref["id"] for _, ref in parents} <= {s["id"] for s in sources})
            return [self.merge(parents)]

        with patch.object(self.router, "summarize", side_effect=summarize):
            self.assertEqual(self.worker.run_dream()["status"], "completed")
        self.assertEqual({r["id"] for r in self.read("memories", state="historical")["items"]},
                         {key for key, _ in parents})

    def test_dream_fills_unused_historical_places_with_recent_sources(self):
        _, anchor = self.parent("older", "合成的历史引文")
        recent = [self.ledger.capture(self.token, Event("recent", str(i), "user", f"合成原话 {i}"))
                  for i in range(24)]
        with patch.object(self.router, "summarize", return_value=[]) as model:
            self.assertEqual(self.worker.run_dream()["status"], "completed")
        sources = model.call_args.args[2]
        self.assertCountEqual([row["id"] for row in sources], [anchor["id"], *recent[1:]])

    def test_old_context_alone_cannot_restart_a_withdrawn_partition(self):
        _, anchor = self.parent("old", "合成的旧引文")
        with self.ledger.transaction(write=True) as db:
            db.execute("UPDATE evidence SET recorded='2001-01-01T00:00:00Z' WHERE id=?", (anchor["id"],))
        recent = self.ledger.capture(self.token, Event("recent", "one", "user", "本次合成输入"))
        job = self.worker.queue_daily()
        select = self.router.selected

        def withdraw_before_recheck(task, privacy):
            if privacy == Privacy.NORMAL:
                self.ledger.hide(recent)
            return select(task, privacy)

        with patch.object(self.router, "selected", side_effect=withdraw_before_recheck), \
             patch.object(self.router, "summarize", return_value=[]) as model:
            self.assertEqual(self.worker.run_due(job_id=job), "completed")
            model.assert_not_called()
        self.assertEqual(self.worker.status()["recent"][0]["partitions"]["normal"], "no_visible_sources")

    def test_older_topics_rotate_without_exposing_hidden_or_private_parents(self):
        hidden = self.parent("hidden", "合成的旧条目")
        self.parent("private", "另一个合成条目", level=Privacy.PRIVATE)
        first = {self.parent(str(i), f"项目样例 {i}")[0] for i in range(4)}
        second = {self.parent(f"study-{i}", f"学习样例 {i}", topic="学习研究")[0] for i in range(2)}
        with self.ledger.transaction(write=True) as db:
            db.execute("UPDATE memories SET decided='2001-01-01T00:00:00Z'")
        self.ledger.hide(hidden[1]["id"])
        self.run_daily([])
        with self.ledger.transaction() as db:
            seen = {row[0] for row in db.execute("""SELECT rm.memory FROM run_memories rm
                JOIN memories m ON m.id=rm.memory WHERE rm.role='context' AND m.privacy=0""")}
            self.assertEqual(seen, first)
            now = timestamp()
            self.assertEqual({row["id"] for row in consolidation.history_candidates(db, Privacy.NORMAL, now, now)},
                             second)
