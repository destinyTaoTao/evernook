from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

from evernook import Event, EvidenceRef, Ledger, MemoryFailure
from evernook.cli import _parser, _run
from evernook.memory import Draft, Memory
from evernook.meditation import Meditation
from evernook.providers import ModelRouter, Provider


class InboxTests(TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.ledger = Ledger.create(Path(directory.name) / "memory")
        self.memory = Memory(self.ledger)
        self.writer = self.ledger.pair("writer", {"capture"})
        self.args = _parser().parse_args(["inbox", str(self.ledger.root)])

    def propose(self, slot, original, text, quote):
        key = self.ledger.capture(self.writer, Event("s", slot, "user", original))
        start = original.index(quote)
        ref = EvidenceRef(key, start, start + len(quote), quote)
        return key, self.memory.propose(Draft("active", slot, text, (ref,)))

    def test_review_displays_whole_source_and_binds_each_decision(self):
        raw = "今天先聊点别的。周末记得提醒我交房租好吗？"
        source = self.ledger.capture(self.writer, Event("chat", "rent", "user", raw))
        router = ModelRouter({"micro": {"local": Provider("http://127.0.0.1:19001", "fixture")}})
        worker = Meditation(self.ledger, router)
        worker.end_session(self.writer, "chat")
        draft = {"kind": "active", "slot": "rent", "text": "周末交房租",
                 "sources": [{"id": source, "quote": "周末记得提醒我交房租好吗？"}]}
        with patch.object(router, "summarize", return_value=[draft]):
            self.assertEqual(worker.run_due(), "completed")
        yes, = self.memory.owner_pending_ids()
        reader = self.ledger.pair("reader", {"recall"})
        self.assertFalse(self.memory.context(reader, "")["active"])
        _, no = self.propose("ticket", "如果没放假，别提醒我买票。", "提醒买票", "提醒我买票")
        _, skipped = self.propose("later", "稍后取样。", "取样", "取样")
        _, left = self.propose("next", "下周核对清单。", "核对清单", "核对清单")
        screen = StringIO()
        with (patch("sys.stdin.isatty", return_value=True), redirect_stdout(screen),
              patch.object(screen, "isatty", return_value=True),
              patch("builtins.input", side_effect=["oops", "y", "n", "", "q"])):
            result = _run(self.args)
        self.assertIn(raw, screen.getvalue())
        self.assertIn("如果没放假，别提醒我买票。", screen.getvalue())
        self.assertEqual(result, {"approved": 1, "rejected": 1, "skipped": 1, "unavailable": 0})
        with self.ledger.transaction() as db:
            states = dict(db.execute("SELECT id,state FROM memories"))
            intents = list(db.execute("SELECT proposal,accepted FROM approval_intents ORDER BY rowid"))
        self.assertEqual(states, {yes: "active", no: "rejected", skipped: "pending", left: "pending"})
        self.assertEqual([tuple(r) for r in intents], [(yes, 1), (no, 0)])
        self.assertEqual([r["text"] for r in self.memory.context(reader, "")["active"]], ["周末交房租"])

    def test_withdrawal_during_input_and_noninteractive_call_cannot_approve(self):
        source, _ = self.propose("box", "如果天气好，再去取纸盒。", "去取纸盒", "去取纸盒")
        with patch("sys.stdin.isatty", return_value=False), self.assertRaisesRegex(MemoryFailure, "trusted_terminal"):
            _run(self.args)

        def withdraw(_prompt):
            self.ledger.hide(source)
            return "y"

        screen = StringIO()
        with (patch("sys.stdin.isatty", return_value=True), redirect_stdout(screen),
              patch.object(screen, "isatty", return_value=True), patch("builtins.input", side_effect=withdraw)):
            self.assertEqual(_run(self.args)["unavailable"], 1)
        with self.ledger.transaction() as db:
            self.assertEqual(db.execute("SELECT count(*) FROM approval_intents").fetchone()[0], 0)
