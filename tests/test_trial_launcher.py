import contextlib
from io import StringIO
from pathlib import Path
import runpy
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import Mock, patch

from evernook import Ledger, MemoryFailure, Privacy


class TrialLauncherTests(TestCase):
    def setUp(self):
        self.temporary = TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        script = Path(__file__).resolve().parents[1] / "examples/dsh_trial.py"
        self.launcher = runpy.run_path(str(script))
        self.launcher["setup"](self.root)

    def test_setup_preserves_pairings_and_recovers_an_empty_token_file(self):
        memory = self.root / "memory"
        reader = memory / "trial-web-recall.token"
        writer = memory / "trial-web-capture.token"
        read_token, write_token = reader.read_text(), writer.read_text()
        self.launcher["setup"](self.root)
        self.assertEqual((reader.read_text(), writer.read_text()), (read_token, write_token))
        writer.write_bytes(b"")
        self.launcher["setup"](self.root)
        ledger = Ledger(memory)
        self.assertIsNone(ledger.capture_receipt(writer.read_text(), "empty", "check"))
        self.assertEqual(reader.read_text(), read_token)
        with self.assertRaises(MemoryFailure):
            ledger.capture_receipt(read_token, "empty", "check")

    def test_capture_requires_selected_log_and_explicit_tier(self):
        log = self.root / "trial-host/dsh/sessions/project/session-id/session.v4.jsonl"
        log.parent.mkdir(parents=True)
        log.touch()
        unrelated = self.root / "other-dsh/sessions/project/other-session/session.v4.jsonl"
        unrelated.parent.mkdir(parents=True)
        unrelated.touch()
        capture = self.launcher["capture"]
        client, sync = Mock(), Mock()
        with (patch.dict(capture.__globals__, Client=client, sync_session=sync),
              patch("builtins.input", side_effect=["1", "", "1", "private"]),
              contextlib.redirect_stdout(StringIO()) as display):
            capture(self.root, 8764)
            client.assert_not_called()
            capture(self.root, 8764)
            sync.assert_called_once_with(client.return_value, log, Privacy.PRIVATE, follow=True)
            self.assertNotIn("other-session", display.getvalue())
