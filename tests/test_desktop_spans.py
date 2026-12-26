"""Desktop assertions bind to the reviewed part of a Normal user utterance."""

from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase

from evernook import Event, EvidenceRef, Ledger, MemoryFailure, Privacy
from evernook.desktop_review import review_command
from evernook.memory import Draft, Memory
from evernook.models import encode
from evernook.service import Application


class DesktopSpanTests(TestCase):
    def setUp(self):
        self.ledger = Ledger.create(Path(self.enterContext(TemporaryDirectory())) / "synthetic")
        self.writer = self.ledger.pair("writer", {"capture"})
        self.reader = self.ledger.pair("reader", {"recall"})

    def source(self, text, **kwargs):
        return self.ledger.capture(self.writer, Event("s", "case", "user", text, **kwargs))

    def propose(self, key, text, **kwargs):
        return review_command(self.ledger, {"op": "revise", "id": key, "action": "assert", "text": text, **kwargs})

    def inspect(self, proposal):
        return review_command(self.ledger, {"op": "inspect", "id": proposal["id"]})

    def decide(self, proposal, accept=True):
        return review_command(self.ledger, {"op": "decide", "id": proposal["id"], "accept": accept})

    def test_revising_a_temporary_fact_does_not_extend_its_lifetime(self):
        text = "本期展会在西门取票。"
        evidence = self.source(text)
        memory = Memory(self.ledger)
        expiry = "2099-03-01T00:00:00.000000+00:00"
        key = memory.propose(Draft("fact", "tickets", text, (EvidenceRef(evidence, 0, len(text), text),),
                                   expires_at=expiry))
        memory.owner_decide(key, accept=True)
        for action, location in (("correct", "东门"), ("change", "南门")):
            proposal = self.propose(key, f"本期展会在{location}取票。", action=action)
            self.assertEqual(self.inspect(proposal)["expires_at"], expiry)
            self.decide(proposal)
            key = proposal["id"]
            self.assertEqual(memory.fact(self.reader, "tickets")["id"], key)
            self.assertIsNone(memory.fact(self.reader, "tickets", valid_at=expiry))

    def test_long_message_supports_independent_facts_and_precise_quote_readback(self):
        app = Application(self.ledger)
        first, last = "合成展会批号 ABC-188。", "民乐厅储物柜编号 XYZ-500。"
        raw = first + "🧭背景说明。" * 1200 + last
        key = self.source(raw)
        proposal = self.propose(key, last)
        item = self.inspect(proposal)
        source, = item["sources"]
        self.assertEqual((source["text"], source["start"], source["end"]), (raw, raw.index(last), len(raw)))
        self.decide(proposal)
        result = app.read_fact(self.reader, item["slot"], include_quotes=True)
        self.assertFalse(result["truncated"])
        self.assertEqual([r["text"] for r in result["quotes"]], [last])
        self.assertFalse(self.propose(key, last, quote=last)["created"])
        correction = self.propose(proposal["id"], "民乐厅储物柜编号 XYZ-501。", action="correct")
        self.decide(correction)
        for deep in (False, True):
            self.assertIn("ABC-188", encode(app.context(self.reader, "ABC-188", deep=deep)))
            packed = encode(app.context(self.reader, "XYZ-500", deep=deep))
            self.assertNotIn("XYZ-500", packed)
            self.assertIn("XYZ-501", packed)
        other = self.propose(key, first)
        self.assertNotEqual(self.inspect(other)["slot"], item["slot"])
        self.decide(other)
        self.assertEqual(self.propose(key, last)["state"], "historical")
        self.assertEqual(self.propose(key, first, quote=first)["state"], "current")

    def test_explicit_span_keeps_spacing_and_raw_offsets_across_windows_line_endings(self):
        quote = "  第一行📚\r\n第二行  "
        raw = "开场🧭" + quote + "末尾"
        key = self.source(raw)
        proposal = self.propose(key, "两行资料", quote=quote.replace("\r\n", "\n"))
        source, = self.inspect(proposal)["sources"]
        self.assertEqual(source["text"][source["start"]:source["end"]], quote)
        self.assertEqual(self.propose(key, "两行资料", quote=quote), {**proposal, "created": False})
        self.decide(proposal, False)
        self.assertEqual(self.propose(key, "两行资料", quote=quote)["state"], "rejected")

    def test_same_text_with_independent_quotes_preserves_distinct_replays(self):
        left, right = "甲组\r\n八点出发", "乙组\n八点出发"
        key = self.source(left + "。另有甲组\n八点出发。" + right + "。")
        with self.assertRaisesRegex(MemoryFailure, "quote_ambiguous"):
            self.propose(key, "八点出发", quote="甲组\n八点出发")
        first = self.propose(key, "八点出发", quote=left)
        second = self.propose(key, "八点出发", quote=right)
        self.assertNotEqual(self.inspect(first)["slot"], self.inspect(second)["slot"])
        self.decide(first, False)
        self.decide(second)
        self.assertEqual(self.propose(key, "八点出发", quote=left)["state"], "rejected")
        self.assertEqual(self.propose(key, "八点出发", quote=right)["state"], "current")

    def test_long_unresolved_text_and_nonunique_or_invalid_quotes_cannot_fall_back(self):
        key = self.source("甲" * 1500 + "乙丙丁")
        for kwargs, failure in (({}, "quote_required"), ({"quote": None}, "quote_required"),
                                ({"quote": "甲甲"}, "quote_ambiguous"), ({"quote": "戊"}, "quote_not_found"),
                                ({"quote": ""}, "invalid_quote"), ({"quote": " "}, "invalid_quote"),
                                ({"quote": 1}, "invalid_quote"), ({"quote": "甲" * 1400}, "invalid_quote")):
            with self.subTest(failure=failure), self.assertRaisesRegex(MemoryFailure, failure):
                self.propose(key, "整理后的结论", **kwargs)
        with self.ledger.transaction() as db:
            self.assertEqual(db.execute("SELECT count(*) FROM memories").fetchone()[0], 0)
        proposal = self.propose(key, "整理后的结论", quote="乙丙丁")
        self.assertEqual(self.inspect(proposal)["sources"][0]["start"], 1500)

    def test_short_fallback_and_scope_replay_do_not_allow_two_heads(self):
        raw = "甲甲甲，另有乙。"
        key = self.source(raw)
        proposal = self.propose(key, "甲甲")
        source, = self.inspect(proposal)["sources"]
        self.assertEqual((source["start"], source["end"]), (0, len(raw)))
        with self.assertRaisesRegex(MemoryFailure, "quote_ambiguous"):
            self.propose(key, "甲甲", quote="甲甲")
        self.decide(proposal, False)
        first = self.propose(key, "另有乙", quote="另有乙")
        self.assertEqual(self.propose(key, "另有乙"), {**first, "created": False})
        competing = self.propose(key, "改述乙", quote="另有乙")
        self.decide(first)
        with self.assertRaisesRegex(MemoryFailure, "proposal_revision_conflict"):
            self.decide(competing)
        with self.assertRaisesRegex(MemoryFailure, "fact_already_exists"):
            self.propose(key, "另一改述", quote="另有乙")
        with self.assertRaisesRegex(MemoryFailure, "invalid_request"):
            self.propose(first["id"], "更正乙", action="change", quote="另有乙")
        self.ledger.hide(key)
        with self.assertRaisesRegex(MemoryFailure, "item_unavailable"):
            self.propose(key, "另有乙", quote="另有乙")

    def test_legacy_whole_source_replay_keeps_original_decision(self):
        raw = "资料。" * 900 + "登记结论。"
        key = self.source(raw)
        text = "登记结论。"
        memory = Memory(self.ledger)
        with self.ledger.transaction(write=True) as db:
            old = self.ledger._fingerprint(db, ["desktop.fact", key, "assert", text])[:16].hex()
            draft = Draft("fact", "desktop." + key, text, (EvidenceRef(key, 0, len(raw), raw),))
            memory._propose(db, draft, draft_id=old)
        memory.owner_decide(old, accept=True)
        self.assertEqual(self.propose(key, text), {"id": old, "state": "current", "created": False})

    def test_private_source_does_not_disclose_quote_matches(self):
        key = self.source("保密段落", privacy=Privacy.PRIVATE)
        for quote in ("保密", "公开"):
            with self.assertRaisesRegex(MemoryFailure, "item_unavailable"):
                self.propose(key, "整理", quote=quote)
