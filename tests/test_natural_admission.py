import json
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

from evernook import Event, EvidenceRef, Ledger, Privacy
from evernook.memory import Draft, Memory, _explicit_action
from evernook.meditation import Meditation
from evernook.providers import ModelRouter, Provider


class NaturalAdmissionTests(TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.ledger = Ledger.create(Path(directory.name) / "synthetic")
        self.writer = self.ledger.pair("writer", {"capture"})
        self.reader = self.ledger.pair("reader", {"recall"})
        self.memory = Memory(self.ledger)

    def test_micro_admits_full_polite_requests_and_standalone_preferences(self):
        router = ModelRouter({"micro": {"local": Provider("http://127.0.0.1:19001", "fixture")}})
        worker = Meditation(self.ledger, router)
        requests = {"sample": "明天能不能提醒我核对样本吗？", "box": "周末记得提醒我取纸盒，好吗？"}
        preferences = {"answer_detail": "以后回答时，尽量简短一点。", "answer_format": "我比较喜欢用表格回答。",
                       "technology_tool": "我平时用 Python。", "general_interest": "我对摄影很感兴趣。"}
        drafts = []
        for kind, entries in (("active", requests), ("user", preferences)):
            for slot, text in entries.items():
                key = self.ledger.capture(self.writer, Event("synthetic", slot, "user", text))
                drafts.append({"kind": kind, "slot": slot, "text": text, "sources": [{"id": key, "quote": text}]})
        worker.end_session(self.writer, "synthetic")
        response = {"choices": [{"message": {"content": json.dumps({"drafts": drafts})}}]}
        with patch.object(router, "_request", return_value=response) as request:
            self.assertEqual(worker.run_due(), "completed")
        prompt = request.call_args.args[2]["messages"][0]["content"]
        for slot in preferences:
            self.assertIn(slot, prompt)
        bundle = self.memory.context(self.reader, "")
        self.assertCountEqual([entry["text"] for entry in bundle["active"]], requests.values())
        self.assertCountEqual([entry["text"] for entry in bundle["user"]], preferences.values())
        self.assertEqual(list(self.memory.owner_pending_ids()), [])

    def test_politeness_does_not_override_cancellation_conditions_or_reported_speech(self):
        for text in ("可以明天提醒我取样吗？", "明天下午麻烦你提醒我交样本。",
                     "请问你能在周五提醒我带纸盒吗？", "Could you please remind me to check the sample?"):
            with self.subTest(affirmative=text):
                self.assertTrue(_explicit_action(text))
        for text in ("你明天提醒我取样了吗？", "可不可以提醒我取样，如果下雨就算了？",
                     "明天提醒我取样？", "朋友说能不能提醒我取样？", "请提醒我取样。这只是个例子。",
                     "可以提醒我取样，算了。", "请提醒我取样的话该怎么回复？", "能提醒我复诊吗？",
                     "能提醒我朋友取纸盒吗？", "能提醒我的同事开会吗？", "能提醒我样品在哪儿吗？",
                     "Could you remind me to send the sample to test@example.org?",
                     "Could you remind me to collect the sample if it arrives?"):
            with self.subTest(ambiguous=text):
                self.assertFalse(_explicit_action(text))

    def test_review_preserves_full_source_role_privacy_and_explicit_consent(self):
        cases = [
            ("user", "answer_detail", "assistant", "我比较喜欢简短的回答。", None, Privacy.NORMAL),
            ("user", "answer_detail", "user", " 我比较喜欢简短的回答。 ", "我比较喜欢简短的回答。", Privacy.NORMAL),
            ("user", "technology_tool", "user", "我平时用 Python。", None, Privacy.PRIVATE),
            ("user", "general_interest", "user", "我喜欢讨论自己的诊断。", None, Privacy.NORMAL),
            ("active", "negated", "user", "别提醒我取纸盒，好吗？", "提醒我取纸盒，好吗？", Privacy.NORMAL),
            ("care", "private", "user", "能提醒我取纸盒吗？", None, Privacy.PRIVATE),
            ("care", "assistant", "assistant", "能提醒我取纸盒吗？", None, Privacy.NORMAL),
        ]
        for index, (kind, slot, role, original, excerpt, privacy) in enumerate(cases):
            with self.subTest(slot=slot, original=original):
                source = self.ledger.capture(self.writer, Event("review", str(index), role, original, privacy=privacy))
                quote = excerpt or original
                start = original.index(quote)
                ref = EvidenceRef(source, start, start + len(quote), quote)
                with self.ledger.transaction(write=True) as db:
                    item = self.memory._propose(db, Draft(kind, slot, quote, (ref,)), materialize=True)
                proposal = self.memory.owner_proposal(item)
                self.assertEqual(proposal["originals"][0]["text"], original)
                self.assertEqual(proposal["originals"][0]["role"], role)
                self.memory.owner_decide(item, accept=False)
