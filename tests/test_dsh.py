from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread
from unittest import TestCase
from unittest.mock import Mock

from evernook import Event, Ledger, MemoryFailure
from evernook.dsh import run_turn
from evernook.service import Application, Client, server_for


class DshTurnTests(TestCase):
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
