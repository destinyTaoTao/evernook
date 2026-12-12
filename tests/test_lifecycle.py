from datetime import UTC, datetime, timedelta
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

from evernook import Event, EvidenceRef, Ledger, MemoryFailure, Privacy
from evernook.catalog import query
from evernook.memory import Draft
from evernook.service import Application


class LifecycleTests(TestCase):
    def setUp(self):
        temp = self.enterContext(TemporaryDirectory())
        self.now = datetime(2025, 6, 1, 12, tzinfo=UTC)

        class Clock(datetime):
            @classmethod
            def now(cls, tz=None):
                return self.now.astimezone(tz) if tz is not None else self.now.replace(tzinfo=None)

        self.enterContext(patch("evernook.models.datetime", Clock))
        self.enterContext(patch("evernook.memory.datetime", Clock))
        self.ledger = Ledger.create(Path(temp) / "memory")
        self.app = Application(self.ledger)
        self.writer = self.ledger.pair("fixture-writer", {"capture"})
        self.reader = self.ledger.pair("fixture-reader", {"recall"})
        self.local = self.ledger.pair("fixture-local", {"recall", "private"})
        self.browser = self.ledger.pair("fixture-browser", {"browse"})
        self.local_browser = self.ledger.pair("fixture-local-browser", {"browse", "private"})
        self.source_count = 0

    def draft(self, kind, slot, body, *, privacy=Privacy.NORMAL, **kwargs):
        self.source_count += 1
        event = Event("fixture", str(self.source_count), "user", body, privacy=privacy)
        evidence = self.ledger.capture(self.writer, event)
        return self.app.memory.propose(Draft(kind, slot, body, (EvidenceRef(evidence, 0, len(body), body),), **kwargs))

    def accept(self, *args, **kwargs):
        key = self.draft(*args, **kwargs)
        self.app.memory.owner_decide(key, accept=True)
        return key

    def browse(self, resource, *, private=False, **kwargs):
        token = self.local_browser if private else self.browser
        return self.app.dispatch(token, "browse", {"resource": resource, **kwargs})

    def assert_fact(self, slot, at, expected, *, known_at=None):
        args = {"slot": slot, "valid_at": at.isoformat(), "known_at": known_at}
        for operation in ("fact", "read_fact"):
            with self.subTest(operation=operation, at=at, known_at=known_at):
                result = self.app.dispatch(self.reader, operation, args)
                item = result["fact"] if operation == "read_fact" else result
                self.assertEqual(item and item["id"], expected)

    def test_superseded_citations_retire_summaries_across_current_views_only(self):
        def adopt(kind, slot, text, ref, **options):
            key = self.app.memory.propose(Draft(kind, slot, text, (ref,), **options))
            self.app.memory.owner_decide(key, accept=True)
            return key

        old = "风铃岛看展的入口在东厅 W42。"
        current = "风铃岛看展入口改在南楼 N26。"
        note = "另有联票 TT82。"
        raw = self.ledger.capture(self.writer, Event("update", "first", "user", old))
        revised = self.ledger.capture(self.writer, Event("update", "second", "user", current + note))
        before = EvidenceRef(raw, 0, len(old), old)
        after = EvidenceRef(revised, 0, len(current), current)
        gate = adopt("fact", "entrance", old, before)
        stale = adopt("episode", "old-entrance", old, before)
        adopt("fact", "entrance", current, after, action="correct", target=gate)
        live = adopt("episode", "new-entrance", current, after)

        result = self.app.context(self.reader, "风铃岛看展", egress=True, deep=True)
        self.assertIn(live, {row["id"] for row in result["memories"]})
        self.assertIn("N26", str(result["evidence"]))
        self.assertNotIn("W42", str(result))
        self.assertIn("TT82", str(self.app.context(self.reader, "联票 TT82", egress=True)))
        for index in (result["topic_index"], self.app.memory_map(self.reader)["topic_index"]):
            self.assertEqual([v["count"] for v in index if v["topic"] == "共同经历"], [1])
        topic = self.app.read_topic(self.reader, "共同经历")
        self.assertEqual([item["id"] for item in topic["items"]], [live])
        self.assertEqual(self.browse("distribution")["counts"]["episode"], 1)
        self.assertEqual([v["id"] for v in self.browse("memories", kind="episode")["items"]], [live])
        with self.ledger.transaction() as db:
            statements = []
            db.set_trace_callback(statements.append)
            page = query(db, 0, "memories", kind="episode", limit=1)
            self.assertLessEqual(len(statements), 4)
            self.assertEqual((page["total"], page["items"][0]["id"]), (1, live))
        self.assertEqual(self.browse("memory_detail", id=stale)["state"], "historical")
        self.assertEqual(self.app.read_topic(self.reader, "共同经历", memory_id=stale)["quotes"], [])
        self.assertEqual(self.ledger.read(self.reader, raw)["text"], old)
        self.assertEqual(self.ledger.read(self.reader, revised)["text"], current + note)
        self.assertEqual(self.app.read_topic(self.reader, "共同经历", memory_id=live)["quotes"][0]["text"], current)

        # Removing the only supported episode must not restore an older preview.
        self.ledger.hide(revised)
        self.assertNotIn("共同经历", str(self.app.memory_map(self.reader)))
        self.assertNotIn("W42", self.app.memory.export_views()["MEMORY"].read_text(encoding="utf-8"))

    def test_control_receipt_cannot_support_a_current_fact_or_its_reminder(self):
        seed = self.accept("fact", "seed", "报名从今天开始。")
        with self.ledger.transaction() as db:
            key, body = db.execute("""SELECT e.id,e.body FROM memories m JOIN evidence e ON e.id=m.approval
                                     WHERE m.id=?""", (seed,)).fetchone()
        item = self.app.memory.propose(Draft("fact", "bad-source", "领取凭证 RQ91。",
                                             (EvidenceRef(key, 0, len(body), body),)))
        self.app.memory.owner_decide(item, accept=True)
        self.accept("active", "reminder", "提醒我领取凭证 RQ91。", fact_versions=(item,))
        self.assertIsNone(self.app.memory.fact(self.reader, "bad-source"))
        self.assertIsNone(self.app.read_fact(self.reader, "bad-source")["fact"])
        self.assertNotIn("RQ91", str(self.app.context(self.reader, "领取凭证 RQ91", egress=True, deep=True)))
        self.assertFalse(self.app.read_topic(self.reader, "待办事项")["items"])

    def test_fact_interval_is_half_open_and_expiry_does_not_revive_prior_version(self):
        moment = timedelta(microseconds=1)
        start = self.now + timedelta(hours=1)
        end = start + timedelta(hours=1)
        old = self.accept("fact", "venue", "青石门集合")
        new = self.accept("fact", "venue", "白塔门集合", action="change", target=old,
                          valid_at=start.isoformat(), expires_at=end.isoformat())
        for at, key in ((start - moment, old), (start, new), (end - moment, new), (end, None),
                        (end + moment, None)):
            self.assert_fact("venue", at, key)

    def test_correction_validates_expiry_against_inherited_effective_time(self):
        start = self.now + timedelta(hours=1)
        end = start + timedelta(hours=1)
        old = self.accept("fact", "venue", "青石门集合")
        wrong = self.accept("fact", "venue", "白塔门集合", action="change", target=old,
                            valid_at=start.isoformat())
        with self.subTest("empty effective interval"), self.assertRaisesRegex(MemoryFailure, "invalid_timestamp"):
            self.draft("fact", "venue", "空区间更正", action="correct", target=wrong, expires_at=start.isoformat())

        cutoff = self.now.isoformat()
        self.now = end + timedelta(hours=1)
        corrected = self.accept("fact", "venue", "玉兰门集合", action="correct", target=wrong,
                                expires_at=end.isoformat())
        self.assert_fact("venue", start - timedelta(microseconds=1), old)
        self.assert_fact("venue", start, corrected)
        self.assert_fact("venue", start, wrong, known_at=cutoff)
        self.assert_fact("venue", end, None)

    def test_actions_follow_own_start_and_fact_expiry_across_current_views(self):
        boundary = self.now + timedelta(hours=12)
        later = boundary + timedelta(hours=12)
        fact = self.accept("fact", "venue", "枫桥活动在青石门集合", expires_at=boundary.isoformat())
        dependency = {"fact_versions": (fact,), "expires_at": later.isoformat(), "topic": "工作项目"}
        schedule = {"valid_at": boundary.isoformat(), "expires_at": later.isoformat(), "topic": "日常生活"}
        active_body, care_body = "提醒我走青石门", "问我是否到了青石门"
        future_active_body, future_care_body = "提醒我领票", "问我彩排情况"
        independent_body = "提醒我带纸笔"
        active = self.accept("active", "rally", active_body, **dependency)
        care = self.accept("care", "rally", care_body, **dependency)
        future_active = self.accept("active", "tickets", future_active_body, **schedule)
        future_care = self.accept("care", "rehearsal", future_care_body, **schedule)
        independent = self.accept("active", "supplies", independent_body, expires_at=later.isoformat())

        for at, (active_id, care_id), (active_text, care_text), topic, absent_topic in (
                (boundary - timedelta(microseconds=1), (active, care), (active_body, care_body), "工作项目", "日常生活"),
                (boundary, (future_active, future_care), (future_active_body, future_care_body), "日常生活", "工作项目")):
            self.now = at
            context = self.app.context(self.reader, "")
            with self.subTest(at=at, surface="context.active"):
                self.assertEqual({r["id"] for r in context["active"]}, {active_id, independent})
            with self.subTest(at=at, surface="context.care"):
                self.assertEqual({r["id"] for r in context["care"]}, {care_id})
            with self.subTest(at=at, surface="topics"):
                self.assertEqual({r["id"] for r in self.app.read_topic(self.reader, topic)["items"]}, {active_id, care_id})
                self.assertEqual(self.app.read_topic(self.reader, absent_topic)["items"], [])
            with self.subTest(at=at, surface="memory_map"):
                topic_counts = {r["topic"]: r["count"] for r in self.app.memory_map(self.reader)["topic_index"]}
                self.assertEqual(topic_counts[topic], 2)
                self.assertEqual(topic_counts["待办事项"], 1)
                self.assertNotIn(absent_topic, topic_counts)
            with self.subTest(at=at, surface="browse"):
                current = {r["id"] for r in self.browse("memories", state="current")["items"]
                           if r["kind"] in {"active", "care"}}
                self.assertEqual(current, {active_id, care_id, independent})
            paths = self.app.memory.export_views()
            with self.subTest(at=at, surface="Markdown"):
                reminders = paths["ACTIVE"].read_text(encoding="utf-8")
                index = paths["MEMORY"].read_text(encoding="utf-8")
                self.assertIn(active_text, reminders)
                self.assertIn(independent_body, reminders)
                self.assertNotIn(future_active_body if active_id == active else active_body, reminders)
                self.assertIn(topic, index)
                self.assertIn("待办事项", index)
                self.assertNotIn(absent_topic, index)
                # Care was the most recently written item under each of the two topics.
                self.assertIn(care_text, index)

        self.assert_fact("venue", boundary - timedelta(microseconds=1), fact)
        history, = self.browse("fact_versions", slot="venue")["items"]
        self.assertEqual((history["id"], history["state"]), (fact, "historical"))
        self.assertFalse(self.browse("memory_detail", id=fact)["current"])

    def test_expired_conflict_restores_reads_but_does_not_authorize_unsourced_dates(self):
        slot = "answer_detail"
        current = self.draft("user", slot, "我喜欢简洁")
        end = self.now + timedelta(hours=1)
        conflict = self.draft("user", slot, "我更喜欢详细", expires_at=end.isoformat())
        self.assertEqual(self.app.context(self.reader, "", egress=False)["user"], [])
        self.now = end
        repeat = self.draft("user", slot, "我喜欢简洁", valid_at=(end + timedelta(days=1)).isoformat())
        self.assertCountEqual(self.app.memory.owner_pending_ids(), [conflict, repeat])
        self.assertEqual([row["id"] for row in self.app.context(self.reader, "", egress=False)["user"]], [current])

    def test_automatic_preference_cannot_add_an_unstated_expiry(self):
        key = self.draft("user", "answer_detail", "我喜欢简洁", expires_at=(self.now + timedelta(days=1)).isoformat())
        self.assertEqual(list(self.app.memory.owner_pending_ids()), [key])
        self.assertEqual(self.app.context(self.reader, "", egress=False)["user"], [])

    def test_expired_private_proposal_does_not_change_normal_automatic_approval(self):
        slot = "answer_detail"
        self.draft("user", slot, "我喜欢简洁")
        end = self.now + timedelta(hours=1)
        private = self.draft("user", slot, "我更喜欢详细", expires_at=end.isoformat(), privacy=Privacy.PRIVATE)
        self.now = end
        repeat = self.draft("user", slot, "我喜欢简洁")
        self.assertEqual(list(self.app.memory.owner_pending_ids()), [private])
        self.assertEqual([row["id"] for row in self.app.context(self.reader, "", egress=True)["user"]], [repeat])

    def test_profile_conflict_expiry_refreshes_only_readers_who_saw_the_conflict(self):
        public_end = self.now + timedelta(hours=1)
        private_end = public_end + timedelta(hours=1)
        public = self.accept("user", "format", "画册用横版")
        shadowed = self.accept("user", "palette", "纸样用群青")
        self.draft("user", "format", "画册用竖版", expires_at=public_end.isoformat())
        self.draft("user", "palette", "纸样用朱砂", privacy=Privacy.PRIVATE, expires_at=private_end.isoformat())

        def assert_current(private, expected):
            token = self.local if private else self.reader
            for surface, rows in (
                    ("context", self.app.context(token, "", egress=False)["user"]),
                    ("topic", self.app.read_topic(token, "沟通偏好", egress=False)["items"]),
                    ("catalog", self.browse("memories", private=private, state="current", kind="user")["items"])):
                with self.subTest(at=self.now, authorized_private=private, surface=surface):
                    self.assertEqual({r["id"] for r in rows}, expected)
            for key in (public, shadowed):
                with self.subTest(at=self.now, authorized_private=private, surface="detail", profile=key):
                    self.assertEqual(self.browse("memory_detail", private=private, id=key)["current"], key in expected)

        assert_current(False, {shadowed})
        assert_current(True, set())
        cursors = {private: self.browse("memories", private=private)["checkpoint"] for private in (False, True)}
        self.now = public_end
        assert_current(False, {public, shadowed})
        assert_current(True, {public})
        for private, cursor in cursors.items():
            page = self.browse("changes", private=private, cursor=cursor)
            with self.subTest(at=self.now, authorized_private=private, surface="changes"):
                self.assertEqual(page["items"], [])
                self.assertTrue(page["refresh_memories"])
            cursors[private] = page["next_cursor"]

        self.now = private_end
        assert_current(False, {public, shadowed})
        assert_current(True, {public, shadowed})
        for private, cursor in cursors.items():
            page = self.browse("changes", private=private, cursor=cursor)
            with self.subTest(at=self.now, authorized_private=private, surface="changes"):
                self.assertEqual(page["items"], [])
                self.assertEqual(page["refresh_memories"], private)
                self.assertEqual(page["next_cursor"] != cursor, private)
