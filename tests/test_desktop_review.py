"""Trusted desktop review against isolated Normal and Private records."""

from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

from evernook import Event, EvidenceRef, Ledger, MemoryFailure, Privacy
from evernook.catalog import query
from evernook.desktop_review import review_command
from evernook.memory import Draft, Memory
from evernook.models import encode
from evernook.providers import ModelRouter, Provider
from evernook.service import Application


class DesktopReviewTests(TestCase):
    def setUp(self):
        root = Path(self.enterContext(TemporaryDirectory())) / "review"
        self.ledger = Ledger.create(root)
        self.memory = Memory(self.ledger)
        self.writer = self.ledger.pair("writer", {"capture"})
        self.reader = self.ledger.pair("reader", {"recall"})

    def run_op(self, op, **args):
        return review_command(self.ledger, dict(op=op, **args))

    def page(self, state, search="", **args):
        return self.run_op("review", state=state, search=search, **args)

    def propose(self, origin, text, action="assert"):
        return self.run_op("revise", id=origin, text=text, action=action)

    def test_note_proposal_and_change_have_distinct_citations_and_require_confirmation(self):
        raw = "📚【纸样】登记号为 PQ-156。"
        note = self.memory.note(raw)
        proposal = self.propose(note["id"], raw)
        self.assertTrue(proposal["created"])
        self.assertEqual(proposal["state"], "pending")
        self.assertEqual(self.propose(note["id"], raw), {**proposal, "created": False})
        self.assertEqual(self.page("current")["total"], 0)
        item = self.run_op("inspect", id=proposal["id"])
        self.assertEqual(item["sources"][0]["text"], raw)
        self.assertEqual(item["sources"][0]["end"], len(raw))
        self.assertIsNone(item["target"])
        self.run_op("decide", id=item["id"], accept=True)
        changed = self.propose(item["id"], "登记号换成 PQ-165。", "change")
        self.assertFalse(self.propose(item["id"], "登记号换成 PQ-165。", "change")["created"])
        review = self.run_op("inspect", id=changed["id"])
        self.assertEqual(review["target"], {"id": item["id"], "text": raw})
        self.assertEqual(review["sources"][0]["text"], "登记号换成 PQ-165。")
        self.assertNotEqual(review["sources"][0]["id"], note["id"])
        self.assertEqual(self.page("current")["items"][0]["text"], raw)
        self.assertNotIn("PQ-165", encode(self.memory.context(self.reader, "PQ-165", egress=True)))
        self.run_op("decide", id=changed["id"], accept=True)
        self.assertEqual(self.propose(item["id"], "登记号换成 PQ-165。", "change")["state"], "current")
        current, = self.page("current")["items"]
        self.assertEqual(current["id"], changed["id"])
        self.assertEqual(self.memory.fact(self.reader, item["slot"], valid_at=item["valid_at"])["text"], raw)
        packed = self.memory.context(self.reader, "PQ-156", egress=True, deep=True)
        self.assertIn("PQ-165", encode(packed))
        self.assertNotIn("PQ-156", encode(packed))
        with self.ledger.transaction() as db:
            self.assertEqual(db.execute("SELECT count(*) FROM approval_intents").fetchone()[0], 2)

    def test_correcting_a_turn_filters_only_its_assistant_echo_even_after_hiding_user_source(self):
        text = "青藤展的入场码为 GT-821。"
        ids = self.ledger.capture_turn(self.writer, session="s", turn="one", user=text,
                                       assistant="明白，记下 GT-821。")["ids"]
        other = self.ledger.capture_turn(self.writer, session="other", turn="one", user="班车在哪儿停？",
                                         assistant="班车停在东区。")["ids"]
        first = self.propose(ids["user"], text)["id"]
        self.run_op("decide", id=first, accept=True)
        old = self.run_op("inspect", id=first)
        rejected = self.propose(first, "青藤展的入场码为 GT-804。", "correct")["id"]
        self.run_op("decide", id=rejected, accept=False)
        self.assertIn(ids["assistant"], encode(self.memory.context(self.reader, "GT-821", egress=True)))
        self.assertNotIn("GT-804", encode(self.memory.context(self.reader, "GT-804", egress=True)))
        self.assertEqual(self.propose(first, "青藤展的入场码为 GT-804。", "correct")["state"], "rejected")
        changed = self.propose(first, "青藤展的入场码为 GT-812。", "correct")["id"]
        self.assertEqual(self.run_op("inspect", id=changed)["valid_at"], old["valid_at"])
        self.run_op("decide", id=changed, accept=True)
        pack = self.memory.context(self.reader, "GT-821", egress=True, deep=True)
        self.assertIn("GT-812", encode(pack))
        self.assertNotIn("GT-821", encode(pack))
        self.assertIn("GT-821", self.ledger.read(self.reader, ids["assistant"])["text"])
        self.assertIn(other["assistant"], encode(self.memory.context(self.reader, "班车", egress=True)))
        self.run_op("withdraw", id=ids["user"], partner=None)
        self.assertNotIn("GT-821", encode(self.memory.context(self.reader, "GT-821", egress=True, deep=True)))
        self.assertIsNone(self.run_op("inspect", id=ids["assistant"])["partner"])

    def test_retracted_target_cannot_be_approved_from_a_stale_preview(self):
        note = self.memory.note("观测站九点开放。")
        original = self.propose(note["id"], "观测站九点开放。")["id"]
        self.run_op("decide", id=original, accept=True)
        pending = self.propose(original, "观测站八点开放。", "change")["id"]
        self.assertEqual(self.run_op("inspect", id=pending)["target"]["id"], original)
        self.run_op("withdraw", id=note["id"], partner=None)
        self.assertIsNone(self.run_op("inspect", id=pending)["target"])
        with self.assertRaisesRegex(MemoryFailure, "proposal_revision_conflict"):
            self.run_op("decide", id=pending, accept=True)
        self.assertEqual(self.page("current")["total"], 0)

    def test_purging_target_does_not_revive_rejected_desktop_revision_or_its_summaries(self):
        original, rejected = "试样编号 ABC-001。", "试样编号 ABC-002。"
        note = self.memory.note(original)
        first = self.propose(note["id"], original)["id"]
        self.run_op("decide", id=first, accept=True)
        pending = self.propose(first, rejected, "correct")["id"]
        source = self.run_op("inspect", id=pending)["sources"][0]["id"]
        self.run_op("decide", id=pending, accept=False)
        ref = EvidenceRef(source, 0, len(rejected), rejected)
        summary = self.memory.propose(Draft("episode", "sample", rejected, (ref,)))
        self.memory.owner_decide(summary, accept=True)
        independent = self.ledger.capture_turn(self.writer, session="demo", turn="other",
                                               user="独立事项 ABC-003。", assistant="已收到 ABC-003。")["ids"]

        def recall():
            return encode(self.memory.context(self.reader, "ABC-002", egress=True, deep=True))

        self.assertNotIn("ABC-002", recall())
        self.ledger.hide(note["id"])
        self.assertEqual(self.ledger.read(self.reader, source)["text"], rejected)
        self.ledger.hide(note["id"], purge=True)
        self.assertNotIn("ABC-002", recall())
        with self.ledger.transaction() as db:
            self.assertEqual(tuple(db.execute("SELECT body,hidden FROM evidence WHERE id=?", (source,)).fetchone()),
                             (rejected, 1))
            self.assertIsNone(db.execute("SELECT id FROM original_search WHERE id=?", (source,)).fetchone())
        for key in independent.values():
            self.assertIn("ABC-003", self.ledger.read(self.reader, key)["text"])
        provider = Provider("http://127.0.0.1:19111", "synthetic")
        router = ModelRouter({"dream": {"local": provider}})
        with patch.object(router, "summarize", return_value=[]) as model:
            self.assertEqual(Application(self.ledger, router).meditation.run_dream()["status"], "completed")
        self.assertIn("ABC-003", str(model.call_args))
        self.assertNotIn("ABC-002", str(model.call_args))

    def test_summary_can_ground_an_exact_echo_only_in_its_own_explicit_user_statement(self):
        router = ModelRouter({"micro": {"local": Provider("http://127.0.0.1:19111", "synthetic")}})
        app = Application(self.ledger, router)
        label, code = "藤花展领票码", "AB-711"
        statement, reply = f"{label}为 {code}。", f"收到，{label} {code}。"
        for i, user in enumerate((statement, f"{label}是 {code} 吗？", f"{label}不是 {code}。",
                                  f"灯展领票码为 {code}。", f"{label}为 {code}3。", "哪个号？")):
            session = f"dialogue-{i}"
            if i == 5:
                self.ledger.capture_turn(self.writer, session=session, turn="prior", user=statement, assistant="好。")
            ids = self.ledger.capture_turn(self.writer, session=session, turn="one", user=user, assistant=reply)["ids"]
            job = app.meditation.end_session(self.writer, session)
            echo = {"kind": "episode", "slot": "echo", "text": f"确认了{label} {code}。",
                    "sources": [{"id": ids["assistant"], "quote": reply}]}
            with patch.object(router, "summarize", return_value=[echo, {**echo, "kind": "fact"}]):
                self.assertEqual(app.meditation.run_due(job_id=job), "completed")
            run = app.meditation.status()["recent"][0]
            self.assertEqual(run["rejection_reasons"], {"unsupported_identifier": 2 if i else 1})
            if i == 0:
                item, = app.read_topic(self.reader, "共同经历")["items"]
                refs = {ref["id"]: (ref["start"], ref["end"]) for ref in item["sources"]}
                self.assertEqual(refs, {ids["user"]: (0, len(user)), ids["assistant"]: (0, len(reply))})
        self.assertEqual(len(app.read_topic(self.reader, "共同经历")["items"]), 1)
        self.assertEqual(self.page("pending")["items"], [])

    def test_corrected_turn_retires_assistant_only_summaries_and_dream_background(self):
        provider = Provider("http://127.0.0.1:19111", "synthetic")
        router = ModelRouter({task: {"local": provider} for task in ("micro", "dream")})
        app = Application(self.ledger, router)
        text, reply = "青藤展入场码为 GT-821。", "收到，青藤展入场码 GT-821。"
        ids = self.ledger.capture_turn(self.writer, session="s", turn="one", user=text, assistant=reply)["ids"]
        proposal = {"kind": "fact", "slot": "admission", "text": text,
                    "sources": [{"id": ids["user"], "quote": text}]}
        echo = {"kind": "episode", "slot": "echo", "text": "确认了青藤展入场码 GT-821。",
                "sources": [{"id": ids["assistant"], "quote": reply}]}
        with patch.object(router, "summarize", return_value=[proposal, echo]):
            self.assertEqual(app.meditation.run_due(), "completed")
        first, = self.page("pending")["items"]
        self.run_op("decide", id=first["id"], accept=True)
        episode, = app.read_topic(self.reader, "共同经历")["items"]
        corrected = self.propose(first["id"], "青藤展入场码为 GT-812。", "correct")["id"]
        self.assertIn("GT-821", encode(app.memory_map(self.reader)))
        self.run_op("decide", id=corrected, accept=True)
        with patch.object(router, "summarize", return_value=[{**echo, "kind": "insight"}]) as model:
            self.assertEqual(app.meditation.run_dream()["status"], "completed")
        # The historical corpus can contain old statements, but they cannot
        # support a new current summary or be advertised as current background.
        self.assertNotIn("GT-821", encode(model.call_args.kwargs["background"]))
        for deep in (False, True):
            packed = app.context(self.reader, "青藤展入场码", matched_profiles=True, deep=deep)
            self.assertIn("GT-812", encode(packed))
            self.assertNotIn("GT-821", encode(packed))
        self.assertNotIn("GT-821", encode(app.memory_map(self.reader)))
        self.assertEqual(app.read_topic(self.reader, "共同经历", memory_id=episode["id"])["quotes"], [])
        with self.ledger.transaction() as db:
            self.assertEqual(query(db, 0, "memory_detail", id=episode["id"])["state"], "historical")
            previous = query(db, 0, "memories", state="historical")["items"]
            self.assertEqual({row["kind"] for row in previous}, {"episode", "insight", "fact"})
            self.assertEqual(query(db, 0, "graph", state="current")["total_memories"], 1)

    def test_retiring_an_echo_does_not_cross_branches_or_privacy_partitions(self):
        text, reply = "调度室在甲楼。", "记下调度室在甲楼。"
        records = []
        for index, (branch, privacy) in enumerate((("main", 0), ("side", 0), ("hidden", 1))):
            ids = self.ledger.capture_turn(self.writer, session="s", turn="one", branch=branch, privacy=privacy,
                                           user=text, assistant=reply)["ids"]
            fact = self.memory.propose(Draft("fact", f"f-{index}", text, (EvidenceRef(ids["user"], 0, len(text), text),)))
            self.memory.owner_decide(fact, accept=True)
            ref = EvidenceRef(ids["assistant"], 0, len(reply), reply)
            summary = self.memory.propose(Draft("episode", f"e-{index}", reply, (ref,)))
            self.memory.owner_decide(summary, accept=True)
            records.append((ids, fact, summary))
        ids, first, original = records[0]
        revised = self.propose(first, "调度室改到乙楼。", "change")
        self.run_op("decide", id=revised["id"], accept=True)
        self.run_op("withdraw", id=ids["user"], partner=None)
        local = self.ledger.pair("local", {"recall", "private"})
        for ceiling, expected in ((0, {records[1][2]}), (1, {records[1][2], records[2][2]})):
            with self.ledger.transaction() as db:
                page = query(db, ceiling, "memories", state="current", kind="episode")
                self.assertEqual({r["id"] for r in page["items"]}, expected)
            result = self.memory.context(local, "调度室", egress=not ceiling, vector_ids=[original])
            self.assertEqual({m["id"] for m in result["memories"] if m["kind"] == "episode"}, expected)

    def test_large_sources_do_not_overflow_the_pipe_or_silently_clip_owner_review(self):
        text = "A" * 65536
        origin = self.ledger.capture(self.writer, Event("s", "long", "user", text))
        refs = tuple(EvidenceRef(origin, i, i + 1, "A") for i in range(16))
        pending = self.memory.propose(Draft("fact", "large", "合成引用", refs))
        with self.assertRaisesRegex(MemoryFailure, "response_too_large"):
            self.run_op("inspect", id=pending)
        self.assertEqual(self.page("pending")["total"], 1)

    def test_review_paging_literal_search_and_same_turn_recheck(self):
        ids = [self.ledger.capture_turn(self.writer, session="s", turn=str(i),
                                       user=f"AR_%🧭纸张{i}", assistant=f"收到纸张{i}")["ids"] for i in range(3)]
        first = self.page("evidence", "ar_%", limit=2)
        self.assertEqual(first["total"], 3)
        second = self.page("evidence", "ar_%", limit=2, cursor=first["next_cursor"])
        self.assertIsNone(second["next_cursor"])
        self.assertEqual({i["id"] for i in first["items"] + second["items"]}, {i["user"] for i in ids})
        preview = self.run_op("inspect", id=ids[0]["user"])
        self.assertEqual(preview["partner"]["id"], ids[0]["assistant"])
        self.assertEqual(preview["partner"]["text"], "收到纸张0")
        with self.assertRaisesRegex(MemoryFailure, "item_unavailable"):
            self.run_op("withdraw", id=ids[0]["user"], partner=ids[1]["assistant"])
        self.assertEqual(self.page("evidence")["total"], 3)
        self.assertEqual(self.run_op("withdraw", id=ids[0]["user"], partner=ids[0]["assistant"])["hidden"], 2)
        for key in ids[0].values():
            with self.assertRaises(MemoryFailure):
                self.ledger.read(self.reader, key)
        self.ledger.hide(ids[1]["assistant"])
        with self.assertRaisesRegex(MemoryFailure, "item_unavailable"):
            self.run_op("withdraw", id=ids[1]["user"], partner=ids[1]["assistant"])
        self.assertEqual(self.page("evidence")["total"], 2)

    def test_private_and_receipt_ids_cannot_be_used_as_desktop_authority(self):
        text = "仅本地授权内容"
        note = self.memory.note(text, privacy=Privacy.PRIVATE)
        pending = self.memory.propose(Draft("fact", "secret", text, (EvidenceRef(note["id"], 0, len(text), text),)))
        for state in ("pending", "current", "evidence"):
            self.assertEqual(self.page(state)["total"], 0)
        with self.assertRaises(MemoryFailure):
            self.run_op("decide", id=pending, accept=True)
        self.memory.owner_decide(pending, accept=True)
        self.assertEqual(self.page("current")["items"], [])
        with self.ledger.transaction() as db:
            approval = db.execute("SELECT evidence FROM approval_intents").fetchone()[0]
        for key in (pending, note["id"], approval):
            for op, args in (("inspect", {}), ("withdraw", {"partner": None}),
                             ("revise", {"text": "test", "action": "assert"}),
                             ("revise", {"text": "test", "action": "correct"})):
                with self.subTest(op=op), self.assertRaises(MemoryFailure):
                    self.run_op(op, id=key, **args)
        self.assertIsNotNone(self.memory.fact(self.ledger.pair("local", {"recall", "private"}), "secret"))

    def test_pending_model_proposal_displays_whole_text_and_rechecks_source_and_head(self):
        text = "🧭如果不下雨，周六带上水壶。"
        note = self.memory.note(text)
        ref = EvidenceRef(note["id"], 7, len(text), text[7:])
        model = self.memory.propose(Draft("active", "water", "周六带上水壶", (ref,)))
        self.assertEqual(self.page("pending", "水壶")["items"][0]["id"], model)
        source, = self.run_op("inspect", id=model)["sources"]
        self.assertEqual(source["text"], text)
        self.assertEqual(source["text"][source["start"]:source["end"]], ref.quote)
        self.run_op("withdraw", id=note["id"], partner=None)
        with self.assertRaisesRegex(MemoryFailure, "proposal_unavailable"):
            self.run_op("decide", id=model, accept=True)
        self.assertEqual(self.page("pending")["total"], 0)
        source_id = self.memory.note("雨具是蓝色。")["id"]
        fact = self.propose(source_id, "雨具是蓝色。")["id"]
        self.run_op("decide", id=fact, accept=True)
        updates = [self.propose(fact, text, "change")["id"] for text in ("改为红色。", "改为绿色。")]
        self.run_op("decide", id=updates[0], accept=True)
        with self.assertRaisesRegex(MemoryFailure, "proposal_revision_conflict"):
            self.run_op("decide", id=updates[1], accept=True)
        self.run_op("decide", id=updates[1], accept=False)
        self.assertEqual(self.page("current")["items"][0]["text"], "改为红色。")
        self.assertNotIn("绿色", encode(self.memory.context(self.reader, "改为绿色", egress=True)))

    def test_invalid_command_or_unreviewable_input_cannot_publish(self):
        source = self.memory.note("纸张是蓝色。")["id"]
        for command in ({"op": "review", "state": "pending", "search": "", "privacy": 1},
                        {"op": "review", "state": "all", "search": ""},
                        {"op": "review", "state": "evidence", "search": "", "limit": True},
                        {"op": "review", "state": "evidence", "search": "", "cursor": []},
                        {"op": "inspect", "id": source, "private": True},
                        {"op": "decide", "id": source, "accept": 1},
                        {"op": "revise", "id": source, "text": "x" * 4097, "action": "assert"},
                        {"op": "revise", "id": source, "text": "密码：临时", "action": "assert"},
                        {"op": "revise", "id": source, "text": "change", "action": "change"},
                        {"op": "withdraw", "id": source}, {"op": "withdraw", "id": source, "partner": ""}):
            with self.subTest(command=command["op"]), self.assertRaises(MemoryFailure):
                review_command(self.ledger, command)
        self.assertEqual(self.page("pending")["total"], 0)
        self.assertEqual(self.page("evidence")["total"], 1)
