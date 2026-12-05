from contextlib import ExitStack, contextmanager
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread
import unittest
from unittest.mock import patch

from evernook import EvidenceRef, Ledger, Privacy
from evernook.catalog import query as catalog_query
from evernook.changes import checkpoint, query_changes
from evernook.dsh import turn_prompt
from evernook.memory import Draft
from evernook.models import encode, timestamp
from evernook.service import Application, Client, server_for


class ProfileRecallTest(unittest.TestCase):
    budget = 1536
    profile_text = "窑烧建议按清理时间排序。"
    profile_query = "怎么安排窑烧建议？"
    unrelated_query = "海底地震仪放在哪里？"

    def setUp(self):
        temporary = self.enterContext(TemporaryDirectory())
        self.ledger = Ledger.create(Path(temporary) / "memory")
        self.app = Application(self.ledger)
        server = self.enterContext(server_for(self.app, 0))
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(thread.join, 5)
        self.addCleanup(server.shutdown)
        port = server.server_address[1]
        self.writer = Client(port, self.ledger.pair("capture-host", {"capture"}))
        self.reader = Client(port, self.ledger.pair("recall-host", {"recall"}))
        self.local_reader = Client(port, self.ledger.pair("trusted-local-host", {"recall", "private"}))
        self.counter = 0

    def capture(self, text, *, privacy=Privacy.NORMAL):
        self.counter += 1
        receipt = self.writer.call("capture", session="fixture", source=str(self.counter), role="user",
                                   text=text, privacy=int(privacy))
        return EvidenceRef(receipt["id"], 0, len(text), text)

    def profile(self, slot, text, *, original=None, privacy=Privacy.NORMAL, approve=True, **draft_args):
        ref = self.capture(original or text, privacy=privacy)
        key = self.app.memory.propose(Draft("user", slot, text, (ref,), **draft_args))
        if approve:
            self.app.memory.owner_decide(key, accept=True)
        return key, ref.id

    def recall(self, query, *, reader=None, budget=None, **options):
        budget = self.budget if budget is None else budget
        bundle = (reader or self.reader).call("context", query=query, budget=budget, **options)
        self.assertLessEqual(len(encode(bundle).encode()), budget)
        self.assertLessEqual(len(encode(bundle["user"]).encode()), budget // 4)
        return bundle

    @contextmanager
    def clock(self, at):
        with ExitStack() as stack:
            for module in ("memory", "catalog", "service", "views", "changes"):
                stack.enter_context(patch(f"evernook.{module}.timestamp",
                                          side_effect=lambda value=None: timestamp(value or at)))
            yield

    def current_catalog(self, ceiling=0):
        with self.ledger.transaction() as db:
            return {item["id"] for item in catalog_query(db, ceiling, "memories", kind="user", limit=50)["items"]}

    def seed_crowded_profiles(self):
        target, _ = self.profile("kiln", self.profile_text, original="我想让窑烧建议按事后清理的时间长短排序。")
        another, _ = self.profile("paper", "折纸课程优先用方纸。")
        for number in range(42):
            latest, _ = self.profile(f"fixture-{number}", f"合成拼图练习 {number} 先按颜色分类。")
        return target, another, latest

    def test_prioritizes_older_matches_within_the_existing_layer_budget(self):
        target, another, latest = self.seed_crowded_profiles()
        for query, expected in [(self.profile_query, target), ("折纸课程怎么准备？", another),
                                (self.unrelated_query, latest), ("", latest)]:
            with self.subTest(query=query):
                bundle = self.recall(query)
                self.assertEqual([row["id"] for row in bundle["user"]], [expected])
                if expected == target:
                    self.assertTrue(bundle["evidence"])
                    payload = json.loads(turn_prompt(query, bundle).split("\n", 1)[1])
                    self.assertEqual([item["text"] for item in payload["memory"]["user"]], [self.profile_text])
                    self.assertNotIn(self.profile_text, [item["text"] for item in payload["memory"]["evidence"]])
                    self.assertNotIn("slot", bundle["user"][0])

        bundle = self.recall(self.profile_query, budget=4096)
        ids = [row["id"] for row in bundle["user"]]
        self.assertEqual(ids[:2], [target, latest])
        self.assertEqual(len(ids), len(set(ids)))

    def test_competing_expired_replaced_and_withdrawn_profiles_are_not_prioritized(self):
        self.profile("kiln", "原窑烧建议用长清单。")
        current, source = self.profile("kiln", self.profile_text)
        _, pending_source = self.profile("kiln", "窑烧建议按费用排序。", approve=False)
        self.profile("expired", "已过期的窑烧建议。", valid_at="2020-01-01T00:00:00Z",
                     expires_at="2020-01-02T00:00:00Z")
        bystander, _ = self.profile("mosaic", "拼图练习先按颜色分类。")
        self.assertEqual([row["id"] for row in self.recall(self.profile_query)["user"]], [bystander])
        self.ledger.hide(pending_source)
        self.assertEqual([row["id"] for row in self.recall(self.profile_query)["user"]], [current])
        self.assertEqual([row["id"] for row in self.recall(self.profile_query, exclude_evidence=source)["user"]],
                         [bystander])
        for purge in (False, True):
            with self.subTest(purge=purge):
                self.ledger.hide(source, purge=purge)
                bundle = self.recall(self.profile_query, budget=4096)
                self.assertEqual([row["id"] for row in bundle["user"]], [bystander])
                self.assertNotIn(source, {row["id"] for row in bundle["evidence"]})

    def test_unavailable_hits_do_not_consume_the_profile_candidate_limit(self):
        target, _ = self.profile("kiln", self.profile_text)
        for number in range(33):
            _, source = self.profile(f"withdrawn-{number}", "怎么安排窑烧建议？")
            self.ledger.hide(source)
        self.assertEqual([row["id"] for row in self.recall(self.profile_query)["user"]], [target])

    def test_private_profiles_do_not_consume_the_recent_limit_for_a_normal_reader(self):
        older, _ = self.profile("paper", "折纸课程优先用方纸。")
        target, source = self.profile("kiln", self.profile_text)
        self.profile("paint", "画具按颜色整理。")
        self.profile("paint", "画具按大小整理。", privacy=Privacy.PRIVATE)
        for number in range(40):
            latest_private, _ = self.profile(f"private-{number}", f"合成拼图练习 {number} 先按颜色分类。",
                                             privacy=Privacy.PRIVATE)

        self.assertEqual(self.current_catalog(), {older, target})
        self.assertEqual([row["id"] for row in self.recall(self.profile_query)["user"]], [target])
        for query in ("", self.unrelated_query):
            with self.subTest(query=query):
                self.assertEqual([row["id"] for row in self.recall(query, egress=False)["user"]], [target])
                self.assertEqual([row["id"] for row in self.recall(query, reader=self.local_reader)["user"]],
                                 [target])
                self.assertEqual([row["id"] for row in self.recall(
                    query, reader=self.local_reader, egress=False)["user"]], [latest_private])
                self.assertEqual([row["id"] for row in self.recall(query, exclude_evidence=source)["user"]],
                                 [older])

    def test_approval_receipt_cited_as_source_is_absent_from_both_profile_paths(self):
        approved, origin = self.profile("kiln", self.profile_text)
        with self.ledger.transaction() as db:
            receipt = db.execute("""SELECT e.id,e.body FROM memories m JOIN evidence e ON e.id=m.approval
                                    WHERE m.id=?""", (approved,)).fetchone()
        control = EvidenceRef(receipt["id"], 0, len(receipt["body"]), receipt["body"])
        invalid = self.app.memory.propose(Draft("user", "receipt", self.profile_query, (control,)))
        self.app.memory.owner_decide(invalid, accept=True)
        self.assertEqual(self.current_catalog(), {approved})
        for path, query in [("recent", ""), ("lexical", self.profile_query)]:
            if path == "lexical":
                for number in range(41):
                    self.profile(f"filler-{number}", f"合成拼图练习 {number} 先按颜色分类。")
            with self.subTest(path=path):
                bundle = self.recall(query)
                self.assertEqual([item["id"] for item in bundle["user"]], [approved])
                self.assertEqual([ref["id"] for ref in bundle["user"][0]["sources"]], [origin])
                self.assertNotIn(control.id, encode(bundle))

    def test_scheduled_profiles_enter_context_topics_catalog_and_user_view_at_the_boundary(self):
        activation = "2099-01-01T00:00:00Z"
        only_future, _ = self.profile("paper", "折纸课程优先用方纸。", valid_at=activation)
        previous, _ = self.profile("kiln", self.profile_text)
        new_text = "窑烧建议按器件大小排序。"
        scheduled, source = self.profile("kiln", new_text, valid_at=activation)
        for number in range(41):
            latest, _ = self.profile(f"filler-{number}", f"合成拼图练习 {number} 先按颜色分类。")

        self.assertEqual([item["id"] for item in self.recall("折纸课程")["user"]], [latest])
        self.assertEqual([item["id"] for item in self.recall(self.profile_query)["user"]], [latest])
        self.assertEqual(self.recall(self.profile_query, topic="沟通偏好")["memories"], [])
        self.assertTrue({previous, only_future, scheduled}.isdisjoint(self.current_catalog()))
        with self.ledger.transaction() as db:
            self.assertFalse(catalog_query(db, 0, "memory_detail", id=previous)["current"])
            self.assertFalse(catalog_query(db, 0, "memory_detail", id=scheduled)["current"])
            cursor = checkpoint(db, 0)

        with self.clock(activation):
            self.assertEqual([item["id"] for item in self.recall("折纸课程")["user"]], [only_future])
            self.assertEqual([item["id"] for item in self.recall(self.profile_query)["user"]], [scheduled])
            self.assertEqual([item["id"] for item in
                              self.recall(self.profile_query, topic="沟通偏好")["memories"]], [scheduled])
            self.assertNotIn(previous, self.current_catalog())
            self.assertTrue({only_future, scheduled}.issubset(self.current_catalog()))
            self.assertEqual([item["id"] for item in
                              self.recall(self.profile_query, exclude_evidence=source)["user"]], [latest])
            with self.ledger.transaction() as db:
                self.assertFalse(catalog_query(db, 0, "memory_detail", id=previous)["current"])
                self.assertTrue(catalog_query(db, 0, "memory_detail", id=scheduled)["current"])
                changed = query_changes(db, 0, cursor=cursor)
                self.assertTrue(changed["refresh_memories"])
                self.assertEqual(changed["items"], [])
                self.assertFalse(query_changes(db, 0, cursor=changed["next_cursor"])["refresh_memories"])

        self.profile("owner", "用户偏好采用长清单。")
        view_next, _ = self.profile("owner", "用户偏好采用短清单。", valid_at=activation)
        user_view = self.app.memory.export_views()["USER"]
        contents = user_view.read_text(encoding="utf-8")
        self.assertNotIn("用户偏好采用长清单。", contents)
        self.assertNotIn("用户偏好采用短清单。", contents)
        self.assertEqual([item["id"] for item in self.recall("")["user"]], [latest])
        with self.clock(activation):
            self.assertEqual([item["id"] for item in self.recall("")["user"]], [view_next])
            self.app.memory.export_views()
            contents = user_view.read_text(encoding="utf-8")
            self.assertIn("用户偏好采用短清单。", contents)
            self.assertNotIn("用户偏好采用长清单。", contents)

    def test_scheduled_private_replacement_stays_absent_for_normal_at_time_boundary(self):
        activation = "2099-01-01T00:00:00Z"
        self.profile("kiln", self.profile_text)
        local, _ = self.profile("kiln", "窑烧建议先试烧。", privacy=Privacy.PRIVATE, valid_at=activation)
        with self.ledger.transaction() as db:
            cursor = checkpoint(db, 0)
            local_cursor = checkpoint(db, 1)
        self.assertEqual(self.recall("")["user"], [])
        self.assertEqual(self.recall("", reader=self.local_reader, egress=False)["user"], [])
        self.assertEqual(self.current_catalog(), set())
        self.assertEqual(self.current_catalog(1), set())
        with self.clock(activation):
            self.assertEqual(self.recall(self.profile_query)["user"], [])
            self.assertEqual([item["id"] for item in self.recall(
                self.profile_query, reader=self.local_reader, egress=False)["user"]], [local])
            self.assertEqual(self.current_catalog(), set())
            self.assertEqual(self.current_catalog(1), {local})
            with self.ledger.transaction() as db:
                self.assertFalse(query_changes(db, 0, cursor=cursor)["refresh_memories"])
                self.assertTrue(query_changes(db, 1, cursor=local_cursor)["refresh_memories"])

    def test_preserves_kind_privacy_and_redaction(self):
        public, _ = self.profile("kiln", self.profile_text)
        private_text = "私有窑烧建议先试烧。"
        private, _ = self.profile("private-kiln", private_text, privacy=Privacy.PRIVATE)
        local_head, _ = self.profile("kiln", private_text, privacy=Privacy.PRIVATE)
        ref = self.capture(self.profile_text)
        episode = self.app.memory.propose(Draft("episode", "kiln", self.profile_text, (ref,)))
        self.app.memory.owner_decide(episode, accept=True)
        redacted, _ = self.profile("contact", "窑烧建议发送到 kiln@example.test。")

        for reader in (self.reader, self.local_reader):
            bundle = self.recall(self.profile_query, reader=reader, budget=4096)
            self.assertEqual([row["id"] for row in bundle["user"]], [redacted])
            self.assertIn(episode, {row["id"] for row in bundle["memories"]})
            self.assertIn("[redacted]", bundle["user"][0]["text"])
            self.assertNotIn("kiln@example.test", encode(bundle))
            self.assertNotIn(private_text, turn_prompt(self.profile_query, bundle))

        bundle = self.recall(self.profile_query, reader=self.local_reader, budget=4096, egress=False)
        self.assertCountEqual([row["id"] for row in bundle["user"]], [local_head, private, redacted])
        self.assertNotIn(public, {row["id"] for row in bundle["user"]})
