import contextlib
import json
import os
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

    def test_optional_config_uses_only_explicit_model_file(self):
        command = self.launcher["service_command"]
        config = self.root / "models.json"
        example = Path(__file__).resolve().parents[1] / "examples/models.example.json"
        (self.root / example.name).write_bytes(example.read_bytes())
        self.assertNotIn("--models", command(self.root, 8764))
        config.write_bytes(example.read_bytes())
        self.assertEqual(command(self.root, 8764)[-2:], ["--models", str(config)])
        config.write_text("[", encoding="utf-8")
        with self.assertRaisesRegex(MemoryFailure, "invalid_provider_config"):
            command(self.root, 8764)

    def test_validates_credentials_only_for_enabled_routes(self):
        remote = {"base_url": "https://example.invalid", "model": "example", "remote": True,
                  "key_env": "TRIAL_MODEL_KEY"}
        config = {"providers": {"micro": {"remote": remote}, "dream": {"local": {
            "base_url": "http://127.0.0.1:11434/v1", "model": "example"}}}, "remote_tasks": []}
        path = self.root / "models.json"
        command = self.launcher["service_command"]
        with patch.dict(os.environ), contextlib.redirect_stdout(StringIO()) as output:
            os.environ.pop("TRIAL_MODEL_KEY", None)
            path.write_text(json.dumps(config))
            command(self.root, 8764)
            config["remote_tasks"].append("micro")
            path.write_text(json.dumps(config))
            for value in ("", "invalid key"):
                os.environ["TRIAL_MODEL_KEY"] = value
                with self.assertRaisesRegex(MemoryFailure, "TRIAL_MODEL_KEY"):
                    command(self.root, 8764)
            os.environ["TRIAL_MODEL_KEY"] = "synthetic-test-value"
            command(self.root, 8764)
            self.assertIn("micro/NORMAL=远端", output.getvalue())
            self.assertNotIn("micro/PRIVATE", output.getvalue())
            self.assertNotIn("synthetic-test-value", output.getvalue())
