from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import subprocess
import sqlite3
import sys
from tempfile import TemporaryDirectory
from threading import Event as ThreadEvent, Thread
from unittest import TestCase
from unittest.mock import patch

from evernook import Event, Ledger
from evernook import dream_schedule
from evernook.meditation import Meditation
from evernook.models import timestamp
from evernook.providers import ModelRouter, Provider


def local(day, hour):
    return datetime.fromisoformat(f"2025-05-{day:02}T{hour}:00+08:00")


class DreamScheduleTests(TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.ledger = Ledger.create(Path(tmp.name) / "book")
        provider = Provider("http://127.0.0.1:10001", "fixture")
        self.router = ModelRouter({task: {"local": provider} for task in ("micro", "dream")})
        self.worker = Meditation(self.ledger, self.router)
        self.capture = self.ledger.pair("fixture", {"capture"})

    def record(self, key, at):
        source = self.ledger.capture(self.capture, Event("s", key, "user", "合成证据 " + key))
        with self.ledger.transaction(write=True) as db:
            db.execute("UPDATE evidence SET recorded=? WHERE id=?", (timestamp(at.isoformat()), source))

    def tick(self, at):
        return self.worker.queue_daily(scheduled=True, now=at)

    def test_custom_boundary_restart_and_new_evidence_after_empty_or_completed_slot(self):
        dream_schedule.set_time(self.ledger, "07:35", local(1, "07:00"))
        self.assertIsNone(self.tick(local(1, "07:34")))
        self.assertIsNone(self.tick(local(1, "07:35")))  # Empty slot is consumed.
        self.record("late", local(1, "08:00"))
        self.assertIsNone(self.tick(local(1, "23:00")))
        self.worker = Meditation(Ledger(self.ledger.root), self.router)
        self.assertIsNone(self.tick(local(2, "07:34")))
        key = self.tick(local(2, "07:35"))
        self.assertEqual(key, "dream:2025-05-02")
        with patch.object(self.router, "summarize", return_value=[]) as model:
            self.assertEqual(self.worker.run_due(job_id=key), "completed")
            self.assertIsNone(self.tick(local(2, "07:35")))
            self.assertIsNone(self.tick(local(2, "12:00")))
            self.assertEqual(model.call_count, 1)
        self.assertIsNone(self.tick(local(3, "07:35")))

    def test_wake_after_midnight_or_after_several_days_coalesces_and_preserves_pre_sleep_evidence(self):
        self.assertIsNone(self.tick(local(1, "20:59")))  # Arm legacy 21:00.
        self.record("before-sleep", local(1, "20:59"))
        self.worker = Meditation(Ledger(self.ledger.root), self.router)
        self.assertEqual(self.tick(local(2, "06:00")), "dream:2025-05-01")
        self.assertIsNone(self.tick(local(2, "06:00")))
        self.record("next", local(2, "12:00"))
        with ThreadPoolExecutor(max_workers=2) as pool:
            results = list(pool.map(self.tick, [local(20, "22:00")] * 2))
        self.assertCountEqual(results, ["dream:2025-05-20", None])
        with self.ledger.transaction() as db:
            rows = db.execute("SELECT id,cutoff FROM jobs WHERE kind='dream' ORDER BY id").fetchall()
        self.assertEqual([(r["id"], r["cutoff"]) for r in rows],
                         [("dream:2025-05-01", timestamp(local(1, "20:59").isoformat())),
                          ("dream:2025-05-20", timestamp(local(2, "12:00").isoformat()))])

    def test_schedule_cursor_rolls_back_with_failed_enqueue(self):
        self.record("before", local(1, "20:00"))
        self.assertIsNone(self.tick(local(1, "20:55")))
        with self.ledger.transaction(write=True) as db:
            db.execute("""CREATE TRIGGER fail_dream BEFORE INSERT ON jobs WHEN NEW.kind='dream'
                          BEGIN SELECT RAISE(ABORT,'synthetic'); END""")
        with self.assertRaises(sqlite3.IntegrityError):
            self.tick(local(1, "21:10"))
        with self.ledger.transaction(write=True) as db:
            db.execute("DROP TRIGGER fail_dream")
        self.assertEqual(self.tick(local(1, "21:15")), "dream:2025-05-01")

    def test_off_pauses_pending_dream_and_manual_claim_skips_older_micro(self):
        self.ledger.capture(self.capture, Event("s", "one", "user", "合成证据"))
        micro = self.worker.end_session(self.capture, "s")
        day = self.worker.queue_daily()
        dream_schedule.set_time(self.ledger, None, datetime.now().astimezone())
        with patch.object(self.router, "summarize", return_value=[]) as model:
            result = self.worker.run_dream()
            self.assertEqual((result["status"], result["day"]), ("completed", day[6:]))
            self.assertEqual(model.call_args.args[0], "dream")
            self.assertEqual(self.worker.run_dream()["status"], "already_completed")
            with self.ledger.transaction() as db:
                self.assertIsNone(db.execute("SELECT finished FROM jobs WHERE id=?", (micro,)).fetchone()[0])
            self.assertEqual(self.worker.run_due(automatic=True), "completed")
            self.assertEqual(model.call_args.args[0], "micro")
        # A queued dream survives a disabled background worker.
        self.record("later", local(3, "12:00"))
        with self.ledger.transaction(write=True) as db:
            db.execute("INSERT INTO jobs(id,kind,due,cutoff) VALUES ('dream:2025-05-03','dream',?,?)",
                       (timestamp(local(3,"21:00").isoformat()), timestamp(local(3,"12:00").isoformat())))
        self.assertEqual(self.worker.run_due(automatic=True), "idle")
        self.assertIsNone(self.tick(local(20, "23:59")))
        with patch.object(self.router, "summarize", return_value=[]):
            self.assertEqual(self.worker.run_dream()["day"], "2025-05-03")

    def test_cli_settings_validation_and_manual_results(self):
        def cli(command, *args, check=True):
            return subprocess.run([sys.executable, "-B", "-m", "evernook.cli", command, str(self.ledger.root), *args],
                                  capture_output=True, text=True, encoding="utf-8", timeout=15, check=check)
        self.assertEqual(json.loads(cli("dream-schedule").stdout)["at"], "21:00")
        self.assertEqual(json.loads(cli("dream-schedule", "--at", "02:15").stdout)["at"], "02:15")
        self.assertNotEqual(cli("dream-schedule", "--at", "24:15", check=False).returncode, 0)
        self.assertNotEqual(cli("dream-schedule", "--off", "--at", "00:00", check=False).returncode, 0)
        self.assertEqual(json.loads(cli("dream-schedule").stdout)["at"], "02:15")
        self.assertFalse(json.loads(cli("dream-schedule", "--off").stdout)["enabled"])
        self.assertEqual(json.loads(cli("run-dream").stdout)["status"], "no_new_evidence")
        self.ledger.capture(self.capture, Event("s", "one", "user", "合成证据"))
        self.worker.end_session(self.capture, "s")
        result = json.loads(cli("run-dream").stdout)
        self.assertEqual(result["partitions"], {"normal": "waiting_model"})
        self.assertEqual(result["status"], "waiting_model")
        self.assertEqual(json.loads(cli("run-dream").stdout)["status"], "waiting_model")
        requests = []

        class Model(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_POST(self):
                requests.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
                content = json.dumps({"choices": [{"message": {"content": '{"drafts":[]}'}}]}).encode()
                self.send_response(200)
                self.send_header("Content-Length", str(len(content)))
                self.end_headers()
                self.wfile.write(content)

        with ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
            thread = Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                config = self.ledger.root.parent / "models.json"
                config.write_text(json.dumps({"providers": {"dream": {"local": {
                    "model": "fixture", "base_url": f"http://127.0.0.1:{server.server_port}/v1"}}}}))
                result = json.loads(cli("run-dream", "--models", str(config)).stdout)
                self.assertEqual((result["status"], result["partitions"]), ("completed", {"normal": "completed"}))
                self.assertEqual(json.loads(cli("run-dream", "--models", str(config)).stdout)["status"], "already_completed")
                self.assertEqual(len(requests), 1)
            finally:
                server.shutdown()
                thread.join(5)
        self.assertTrue(json.loads(cli("dream-schedule", "--at", "00:00").stdout)["enabled"])

    def test_manual_dream_respects_active_lease_and_disable_during_execution(self):
        self.ledger.capture(self.capture, Event("s", "one", "user", "合成证据"))
        self.worker.queue_daily()
        entered, release = ThreadEvent(), ThreadEvent()

        def summarize(*args, **kwargs):
            entered.set()
            if not release.wait(10):
                raise AssertionError("fixture was not released")
            return []

        with patch.object(self.router, "summarize", side_effect=summarize) as model, ThreadPoolExecutor() as pool:
            active = pool.submit(self.worker.run_due, automatic=True)
            try:
                self.assertTrue(entered.wait(5))
                dream_schedule.set_time(self.ledger, None, datetime.now().astimezone())
                self.assertEqual(self.worker.run_dream()["status"], "running")
            finally:
                release.set()
            self.assertEqual(active.result(timeout=5), "completed")
            self.assertEqual(self.worker.run_dream()["status"], "already_completed")
            self.assertEqual(model.call_count, 1)

    def test_reenable_after_scheduled_time_starts_at_next_slot(self):
        dream_schedule.set_time(self.ledger, None, local(1, "08:00"))
        self.record("during_pause", local(2, "21:00"))
        self.assertIsNone(self.tick(local(2, "22:00")))
        dream_schedule.set_time(self.ledger, "06:30", local(3, "09:00"))
        self.assertIsNone(self.tick(local(3, "09:00")))
        self.assertIsNone(self.tick(local(4, "06:29")))
        self.assertEqual(self.tick(local(4, "06:30")), "dream:2025-05-04")
        self.assertIsNone(self.tick(local(4, "06:15")))  # Local clock moved back.
        self.assertIsNone(self.tick(local(4, "06:30")))
