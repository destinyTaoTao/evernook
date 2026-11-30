from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread
from unittest import TestCase
from unittest.mock import Mock

from evernook import Event, EvidenceRef, Ledger, MemoryFailure
from evernook.dsh import run_turn
from evernook.memory import Draft
from evernook.service import Application, Client, server_for


class DshTurnTests(TestCase):
    def test_retry_after_model_failure_does_not_recall_current_question(self):
        with TemporaryDirectory() as temporary:
            ledger = Ledger.create(Path(temporary) / "memory")
            writer = ledger.pair("writer", {"capture"})
            dsh = ledger.pair("dsh", {"capture", "recall"})
            older = ledger.capture(writer, Event("previous", "1", "user", "合成证据：纸盒编号 R-34"))
            model = Mock(side_effect=[MemoryFailure("dsh_turn_failed"), "R-34"])
            app = Application(ledger)
            with server_for(app, 0) as server:
                thread = Thread(target=server.serve_forever, daemon=True)
                thread.start()
                try:
                    client = Client(server.server_address[1], dsh)
                    question = "纸盒编号是什么？"
                    with self.assertRaisesRegex(MemoryFailure, "dsh_turn_failed"):
                        run_turn(client, "current", "1", question, model)
                    receipt = client.call("capture.receipt", session="current", source="1:user")
                    ledger.pin(dsh, receipt["id"])
                    draft = app.memory.propose(Draft("episode", "retry", "纸盒编号待核验",
                                                     (EvidenceRef(receipt["id"], 0, len(question), question),)))
                    app.memory.owner_decide(draft, accept=True)
                    self.assertIn(draft, {item["id"] for item in client.call("context", query=question)["memories"]})
                    result = run_turn(client, "current", "1", question, model)
                    self.assertEqual(result["user_id"], receipt["id"])
                    self.assertIn(older, model.call_args.args[0])
                    self.assertNotIn(receipt["id"], model.call_args.args[0])
                    self.assertNotIn(draft, model.call_args.args[0])
                finally:
                    server.shutdown()
                    thread.join()

    def test_remembered_turn_publication_is_idempotent_and_does_not_expose_secret(self):
        with TemporaryDirectory() as temporary:
            ledger = Ledger.create(Path(temporary) / "memory")
            owner = ledger.pair("writer", {"capture"})
            dsh = ledger.pair("dsh", {"capture", "recall"})
            ledger.capture(owner, Event("previous", "1", "user", "合成证据：纸盒编号 R-34"))
            model = Mock(return_value="R-34")
            with server_for(Application(ledger), 0) as server:
                thread = Thread(target=server.serve_forever, daemon=True)
                thread.start()
                try:
                    client = Client(server.server_address[1], dsh)
                    argument = "纸盒编号是什么？"
                    first = run_turn(client, "current", "1", argument, model)
                    self.assertIn("R-34", model.call_args.args[0])
                    again = run_turn(client, "current", "1", argument, model)
                    self.assertTrue(again["replayed"])
                    self.assertEqual(again["assistant_id"], first["assistant_id"])
                    self.assertEqual(model.call_count, 1)
                    with self.assertRaisesRegex(MemoryFailure, "unsafe_model_input"):
                        run_turn(client, "current", "2", "api key: synthetic-bearer-1", model)
                    self.assertEqual(model.call_count, 1)
                    with self.assertRaisesRegex(MemoryFailure, "source_conflict"):
                        run_turn(client, "current", "1", "改写的问题", model)
                    ledger.hide(first["assistant_id"])
                    with self.assertRaisesRegex(MemoryFailure, "not_found"):
                        run_turn(client, "current", "1", argument, model)
                finally:
                    server.shutdown()
                    thread.join()
