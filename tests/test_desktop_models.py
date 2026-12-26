from datetime import datetime, timedelta
from http.client import BadStatusLine
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Event, Thread
from time import monotonic, sleep
from unittest import TestCase
from unittest.mock import patch

from evernook import Ledger, Privacy, dream_schedule
from evernook.desktop_models import DesktopModels
from evernook.models import MemoryFailure, encode
from evernook.platform.paths import verify_private_directory
from evernook.providers import ModelRouter


STATUS = {"op": "model_status"}
ORGANIZE = {"op": "organize"}
LOCAL = dict(op="configure", mode="local", base_url="http://127.0.0.1:12345/v1", model="fixture",
             micro=True, dream=False, at="21:00", consent=False, key_env="")
REMOTE = dict(LOCAL, mode="remote", base_url="https://synthetic.invalid/v1", consent=True)
OFF = dict(LOCAL, mode="off", micro=False, base_url="", model="")
EMPTY = {"choices": [{"message": {"content": '{"drafts":[]}'}}]}


class DesktopModelsTests(TestCase):
    def setUp(self):
        root = Path(self.enterContext(TemporaryDirectory())) / "synthetic"
        self.ledger = Ledger.create(root)
        self.path = root / "desktop-models.json"
        self.token = self.ledger.pair("test", {"capture"})

    def capture(self, turn="first", privacy=Privacy.NORMAL, *, text=None):
        self.ledger.capture_turn(self.token, session=turn, turn=turn, user=text or "样本 " + turn,
                                 assistant="已收到", privacy=int(privacy))

    def wait(self, models, predicate):
        deadline = monotonic() + 5
        while True:
            state = models.command(STATUS)
            if predicate(state):
                return state
            if monotonic() >= deadline:
                self.fail(f"timed out: {state}")
            sleep(.02)

    def test_disabled_by_default_and_invalid_config_never_activates(self):
        self.capture()
        with patch.object(ModelRouter, "_request", return_value=EMPTY) as request:
            with DesktopModels(self.ledger) as models:
                state = models.command(STATUS)
                self.assertEqual((state["config"]["mode"], state["jobs"], state["running"], state["error"]),
                                 ("off", {"queued": 1}, False, None))
                with self.assertRaisesRegex(MemoryFailure, "models_disabled"):
                    models.command(ORGANIZE)
                for args in (dict(STATUS, token="unexpected"), dict(ORGANIZE, force=True),
                             dict(REMOTE, consent=False), dict(REMOTE, consent=1), dict(LOCAL, at="24:00"),
                             dict(LOCAL, micro=False), dict(LOCAL, micro=1), dict(LOCAL, dream="false"),
                             dict(REMOTE, base_url="http://synthetic.invalid"), dict(LOCAL, base_url="http://example.org"),
                             dict(LOCAL, key_env="Not a name"), dict(LOCAL, key="example"),
                             dict(LOCAL, model="sk-syntheticfixture123"),
                             dict(REMOTE, base_url="https://user:example@example.org"),
                             dict(REMOTE, base_url="https://synthetic.invalid/v1?key=example"),
                             dict(REMOTE, base_url="https://synthetic.invalid/v1#example")):
                    with self.subTest(args=args), self.assertRaises(MemoryFailure):
                        models.command(args)
                self.assertFalse(self.path.exists())
                self.assertEqual(models.command(STATUS), state)
            self.path.write_text(encode({**REMOTE, "consent": False, "key": "unsafe"}))
            with DesktopModels(self.ledger) as models:
                state = models.command(STATUS)
                self.assertEqual((state["config"]["mode"], state["error"]), ("off", "invalid_provider_config"))
                self.assertNotIn("unsafe", encode(state))
            request.assert_not_called()

    def test_local_provider_runs_off_pipe_once_and_recovers_on_restart(self):
        calls = []
        started, release = Event(), Event()

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_POST(self):
                payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                calls.append((self.path, payload["model"], self.headers.get("Authorization")))
                started.set()
                release.wait(5)
                body = encode(EMPTY).encode()
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        server = self.enterContext(ThreadingHTTPServer(("127.0.0.1", 0), Handler))
        thread = Thread(target=server.serve_forever, args=(.05,), daemon=True)
        thread.start()
        self.addCleanup(thread.join)
        self.addCleanup(server.shutdown)
        self.enterContext(patch.dict(os.environ, EVERNOOK_FIXTURE_KEY="synthetic-value"))
        self.capture()
        settings = dict(LOCAL, base_url=f"http://127.0.0.1:{server.server_port}/v1", key_env="EVERNOOK_FIXTURE_KEY")
        with DesktopModels(self.ledger) as models:
            models.command(settings)
            self.assertTrue(started.wait(5))
            try:
                self.assertTrue(models.command(STATUS)["running"])
                self.assertTrue(models.command(ORGANIZE)["running"])
                self.assertTrue(models.command(OFF)["running"])
                self.capture("next")
            finally:
                release.set()
            self.wait(models, lambda s: not s["running"] and s["jobs"].get("finished") == 1)
            self.assertEqual(models.command(STATUS)["config"]["mode"], "off")
        self.assertEqual(len(calls), 1)
        with DesktopModels(self.ledger) as models:
            self.assertEqual(models.command(STATUS)["config"]["mode"], "off")
            models.command(settings)
            self.wait(models, lambda s: s["jobs"].get("finished") == 2)
        self.capture("restart")
        with DesktopModels(self.ledger) as models:
            state = self.wait(models, lambda s: s["jobs"].get("finished") == 3)
            self.assertEqual(state["config"]["key_env"], "EVERNOOK_FIXTURE_KEY")
            self.assertNotIn("synthetic-value", encode(state))
            self.assertNotIn("synthetic-value", self.path.read_text())
            verify_private_directory(self.ledger.root, extra_files=(self.path,))
        self.assertEqual(calls, [("/v1/chat/completions", "fixture", "Bearer synthetic-value")] * 3)

    def test_dream_only_remote_skips_micro_redacts_normal_and_never_sends_private(self):
        self.capture(text="样本 normal@example.org")
        self.capture("local-only", Privacy.PRIVATE)
        tomorrow = (datetime.now().astimezone() + timedelta(minutes=5)).strftime("%H:%M")
        with patch.object(ModelRouter, "_request", return_value=EMPTY) as request, DesktopModels(self.ledger) as models:
            models.command(dict(REMOTE, dream=True, micro=False, at=tomorrow))
            models.command(ORGANIZE)
            state = self.wait(models, lambda s: s["recent"] and not s["running"])
            self.assertEqual(state["jobs"], {"queued": 2, "retry": 1})
            self.assertEqual(state["recent"][0]["partitions"], {"normal": "completed", "private": "waiting_model"})
            with self.ledger.transaction() as db:
                self.assertEqual(dream_schedule.read(db)[0], tomorrow)
            models.command(ORGANIZE)
            self.wait(models, lambda s: not s["running"])
            request.assert_called_once()
            provider, route, payload = request.call_args.args
            self.assertTrue(provider.remote)
            self.assertEqual(route, "/chat/completions")
            self.assertIn("[redacted]", encode(payload))
            self.assertNotIn("normal@example.org", encode(payload))
            self.assertNotIn("local-only", encode(payload))

    def test_disable_after_request_preparation_stops_old_page(self):
        self.capture()
        started, release = Event(), Event()
        prepare = ModelRouter._summary_request

        def pause(*args, **kwargs):
            page = prepare(*args, **kwargs)
            started.set()
            release.wait(5)
            return page

        with (patch.object(ModelRouter, "_summary_request", staticmethod(pause)),
              patch.object(ModelRouter, "_request", return_value=EMPTY) as request,
              DesktopModels(self.ledger) as models):
            models.command(REMOTE)
            self.assertTrue(started.wait(5))
            try:
                models.command(OFF)
            finally:
                release.set()
            state = self.wait(models, lambda s: not s["running"])
            self.assertEqual(state["jobs"], {"retry": 1})
            self.assertIsNone(state["error"])
            request.assert_not_called()

    def test_switch_provider_during_inflight_request_routes_next_job_only_to_new_provider(self):
        started, release = Event(), Event()
        calls = []

        def request(provider, route, payload):
            calls.append(provider.model)
            started.set()
            release.wait(5)
            return EMPTY

        self.capture()
        with patch.object(ModelRouter, "_request", side_effect=request), DesktopModels(self.ledger) as models:
            models.command(dict(REMOTE, model="old"))
            self.assertTrue(started.wait(5))
            try:
                self.capture("second")
                models.command(ORGANIZE)
                models.command(dict(LOCAL, model="new"))
            finally:
                release.set()
            self.wait(models, lambda s: s["jobs"].get("finished") == 2)
            self.assertEqual(calls, ["old", "new"])

    def test_linked_settings_file_does_not_authorize_model_or_get_replaced(self):
        self.capture()
        other = self.path.parent / "other"
        other.write_text(encode({k: v for k, v in REMOTE.items() if k != "op"}))
        self.path.hardlink_to(other)
        with patch.object(ModelRouter, "_request", return_value=EMPTY) as request, DesktopModels(self.ledger) as models:
            self.assertEqual(models.command(STATUS)["config"]["mode"], "off")
            with self.assertRaisesRegex(MemoryFailure, "unsafe_runtime_permissions"):
                models.command(LOCAL)
            self.assertTrue(self.path.samefile(other))
            request.assert_not_called()

    def test_failed_save_preserves_previous_private_configuration(self):
        with DesktopModels(self.ledger) as models:
            before = models.command(OFF)
            content = self.path.read_bytes()
            with self.ledger.transaction() as db:
                previous_schedule = dream_schedule.read(db)
            with patch.object(Path, "replace", side_effect=OSError("synthetic rename failure")):
                with self.assertRaises(OSError):
                    models.command(dict(REMOTE, dream=True, at="04:35"))
            with self.ledger.transaction() as db:
                self.assertEqual(dream_schedule.read(db), previous_schedule)
            self.assertEqual(self.path.read_bytes(), content)
            self.assertEqual(models.command(STATUS), before)

    def test_provider_failure_uses_fixed_code_and_preserves_retry_backoff(self):
        self.capture()
        with (patch.object(ModelRouter, "_request", side_effect=MemoryFailure("sensitive detail")) as request,
              DesktopModels(self.ledger) as models):
            models.command(REMOTE)
            state = self.wait(models, lambda s: s["error"])
            self.assertEqual(state["error"], "model_failed")
            self.assertNotIn("sensitive detail", encode(state))
            self.assertEqual(state["jobs"], {"retry": 1})
            models.command(ORGANIZE)
            self.wait(models, lambda s: not s["running"])
            request.assert_called_once()

    def test_invalid_http_response_ends_lease_without_logging_response(self):
        self.capture()
        with (patch.object(ModelRouter, "_request", side_effect=BadStatusLine("fixture-private-header")),
              DesktopModels(self.ledger) as models):
            models.command(REMOTE)
            state = self.wait(models, lambda s: s["error"])
            self.assertEqual(state["error"], "invalid_model_response")
            self.assertEqual(state["jobs"], {"retry": 1})
            self.assertNotIn("fixture-private-header", encode(state))
