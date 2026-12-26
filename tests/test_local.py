"""Trusted local entry points in a fresh, private workspace."""

from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from unittest import TestCase

from evernook import Ledger
from evernook.service import Application, Client
from evernook.watch import snapshot


class LocalTests(TestCase):
    def setUp(self):
        self.home = Path(self.enterContext(TemporaryDirectory()))
        self.root = self.home / "纸样 笔记"
        self.ledger = Ledger.create(self.root)
        self.app = Application(self.ledger)
        self.reader = self.ledger.pair("another", {"recall"})
        self.browser = self.ledger.pair("browser", {"browse"})
        self.body = "纸样封面🪴使用青色油墨，样本号 JM-735。"

    def command(self, action, *args):
        return [sys.executable, "-I", "-B", "-m", "evernook.cli", action, str(self.root), *args]

    def note(self, text, *args, failure=None):
        child = subprocess.run(self.command("note", *args), cwd=self.home, timeout=15,
                               input=(text + "\r\n").encode(), capture_output=True)
        self.assertNotIn(text.encode(), child.stdout + child.stderr)
        self.assertEqual(child.returncode, int(failure is not None), child.stderr[:250])
        if failure:
            self.assertIn(failure.encode(), child.stderr)
            self.assertFalse(child.stdout)
            return None
        self.assertFalse(child.stderr)
        return json.loads(child.stdout)

    def test_note_works_without_a_model_and_traces_to_an_exact_original(self):
        args = ("--id", "stable", "--topic", "工作项目")
        with ThreadPoolExecutor(max_workers=2) as pool:
            results = list(pool.map(lambda _: self.note(self.body, *args), range(2)))
        self.assertEqual(sum(x["created"] for x in results), 1)
        saved, repeated = results
        self.assertEqual(saved["id"], repeated["id"])
        self.assertEqual(saved["memory"], repeated["memory"])
        app = Application(Ledger(self.root))
        content = app.context(self.reader, query="JM-735", topic="工作项目")
        self.assertEqual([m["text"] for m in content["memories"]], [self.body])
        original = app.dispatch(self.browser, "browse", {"resource": "evidence", "entry": "@notes"})
        self.assertEqual(original["total"], 1)
        self.assertEqual(original["items"][0]["text"], self.body)
        self.assertEqual(original["items"][0]["id"], saved["id"])
        with self.ledger.transaction() as db:
            self.assertEqual(db.execute("SELECT count(*) FROM jobs").fetchone()[0], 0)
            self.assertEqual(db.execute("SELECT count(*) FROM approval_intents").fetchone()[0], 0)
            self.assertEqual([tuple(r) for r in db.execute("SELECT kind,state FROM memories")], [("episode","active")])
            self.assertEqual([tuple(r) for r in db.execute("SELECT memory,evidence,start,end FROM refs")],
                             [(saved["memory"], saved["id"], 0, len(self.body))])
            self.assertIsNotNone(datetime.fromisoformat(db.execute("SELECT local_at FROM evidence_clock").fetchone()[0]).tzinfo)
        self.note("另一份纸样", *args, failure="source_conflict")
        self.note(self.body, "--id", "stable", "--topic", "日常生活", failure="source_conflict")
        self.ledger.hide(saved["id"])
        self.assertFalse(self.note(self.body, *args)["created"])
        self.assertNotIn("JM-735", str(app.context(self.reader, query="JM-735")))
        self.ledger.hide(saved["id"], purge=True)
        self.note(self.body, *args, failure="source_deleted")
        self.assertEqual(snapshot(self.ledger)["reviews"], [])

    def test_manual_trace_skips_private_and_hides_without_waiting_for_a_background_job(self):
        from evernook import MemoryFailure

        private = self.note("仅本人核对纸样 LX-146。", "--privacy", "private")
        local = self.ledger.pair("offline", {"private", "recall"})
        self.assertNotIn("LX-146", str(self.app.context(local, query="LX-146")))
        self.assertIn("LX-146", str(self.app.context(local, query="LX-146", egress=False)))
        self.assertNotIn("LX-146", str(snapshot(self.ledger)))
        self.assertEqual(private["privacy"], "private")
        saved = self.note(self.body)
        overview = snapshot(self.ledger, previews=False)
        self.assertEqual(len(overview["reviews"]), 1)
        review = overview["reviews"][0]
        self.assertEqual((review["manual"], review["confirmed"], review["text"]), (True, False, self.body))
        self.assertEqual(review["sources"][0]["quote"], self.body)
        self.assertEqual(review["sources"][0]["id"], saved["id"])
        self.ledger.hide(saved["id"])
        self.assertEqual(snapshot(self.ledger)["reviews"], [])
        self.assertNotIn("LX-146", str(snapshot(self.ledger, jobs=True)))
        with self.assertRaisesRegex(MemoryFailure, "invalid_identifier"):
            self.ledger.pair("@notes", {"capture"})
        with self.assertRaises(MemoryFailure):
            self.app.dispatch(self.reader, "note", {"text": "外部入口不可手写"})
        self.note("临时密码：仅测试", failure="sensitive_note")
        self.note(self.body, "--topic", "未配置的主题", failure="invalid_topic")
        self.note("A" * 4097, failure="invalid_text")
        with self.ledger.transaction() as db:
            self.assertEqual(db.execute("SELECT count(*) FROM evidence").fetchone()[0], 2)

    def test_local_window_provisions_empty_ledger_and_saves_without_model_settings(self):
        root = self.home / "独立空目录"
        command = self.command("local", "--no-open", "--port", "0")
        command[command.index(str(self.root))] = str(root)
        result = subprocess.run(command, cwd=self.home, timeout=25, input=("1\n" + self.body + "\n0\n").encode(),
                                capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr[:250])
        self.assertNotIn(self.body.encode(), result.stdout + result.stderr)
        self.assertTrue((root / "evernook.sqlite3").is_file())
        saved = snapshot(Ledger(root))
        self.assertEqual(saved["reviews"][0]["text"], self.body)
        self.assertEqual(saved["entry_total"], 1)
        self.assertEqual(snapshot(self.ledger)["entry_total"], 0)
        self.assertFalse(any(root.glob("*.token")))

    def test_local_service_rejects_a_second_owner_and_releases_both_ports(self):
        from contextlib import closing
        from socket import AF_INET, SOCK_STREAM, socket
        from urllib.error import HTTPError
        from urllib.parse import urlsplit
        from urllib.request import ProxyHandler, Request, build_opener

        with socket(AF_INET, SOCK_STREAM) as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        args = self.command("local", "--no-open", "--port", str(port))
        with subprocess.Popen(args, cwd=self.home, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE) as process:
            try:
                def read_url():
                    for line in process.stdout:
                        if line.startswith(b"http://127.0.0.1:"):
                            return urlsplit(line.strip().decode())
                    raise AssertionError("no local viewer address")
                with ThreadPoolExecutor(max_workers=1) as pool:
                    address = pool.submit(read_url).result(timeout=12)
                self.assertNotEqual(address.port, port)
                opener = build_opener(ProxyHandler({}))
                url = f"http://{address.netloc}/overview"
                with self.assertRaises(HTTPError) as failure:
                    opener.open(url, timeout=3)
                self.assertEqual(failure.exception.code, 403)
                failure.exception.close()
                headers = {"Authorization": "Bearer " + address.fragment}
                with closing(opener.open(Request(url, headers=headers), timeout=4)) as response:
                    data = json.load(response)
                self.assertTrue(data["local_mode"])
                self.assertNotIn("diagnostics", data)
                self.assertEqual(data["entry_total"], 0)
                competing = subprocess.run(args, cwd=self.home, input=b"0\n", capture_output=True, timeout=12)
                self.assertEqual(competing.returncode, 1)
                self.assertIn(b"port_in_use", competing.stderr)
                self.assertNotIn(b"/#", competing.stdout)
                self.assertEqual(Client(port, self.reader).call("memory_map")["topic_index"], [])
            finally:
                process.communicate(input=b"0\n", timeout=12)
        self.assertEqual(process.returncode, 0)
        for bound in (address.port, port):
            with socket(AF_INET, SOCK_STREAM) as probe:
                probe.settimeout(.2)
                self.assertNotEqual(probe.connect_ex(("127.0.0.1", bound)), 0)

    def test_connection_menu_is_opt_in_and_flushes_completed_offline_turns_on_restart(self):
        from socket import socket
        from evernook import MemoryFailure
        from evernook.agent_capture import Agent

        with socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        args = self.command("local", "--no-open", "--port", str(port))

        def menu(text):
            result = subprocess.run(args, cwd=self.home, input=text.encode(), capture_output=True, timeout=20)
            self.assertEqual(result.returncode, 0, result.stderr[:200])
            return result.stdout.decode()

        output = menu("2\n1\n\n\n2\n5\n1\nreader-test\n3\n0\n")
        readonly = self.root / "agent-codex"
        writer = self.root / "agent-reader-test"
        self.assertTrue((readonly / "config.toml").is_file())
        self.assertFalse((readonly / "capture.token").exists())
        self.assertTrue((writer / "capture.token").is_file())
        self.assertNotIn((writer / "capture.token").read_text(), output)
        self.assertNotIn((readonly / "recall.token").read_text(), output)
        self.assertIn("codex  召回可用 · 未开启采集", output)
        self.assertIn("reader-test  召回可用 · Normal 采集可用", output)
        actor = Agent(writer)
        self.assertEqual((actor.port, actor.capture), (port, "normal"))
        with self.assertRaisesRegex(MemoryFailure, "turn_queued:service_unavailable"):
            actor.submit({"session": "demo", "turn": "1", "user": self.body, "assistant": "收到。"})
        self.assertEqual(snapshot(self.ledger)["entry_total"], 0)
        replayed = menu("3\n0\n")
        self.assertNotIn(self.body, replayed)
        self.assertIn("reader-test", replayed)
        self.assertEqual(snapshot(self.ledger)["entries"][0]["count"], 2)
        menu("0\n")
        self.assertEqual(snapshot(self.ledger)["entries"][0]["count"], 2)

    def test_private_lookup_and_hide_require_a_trusted_terminal(self):
        sensitive = self.note("私密纸样 XQ-165", "--privacy", "private")
        output = subprocess.run(self.command("local", "--no-open", "--port", "0"), cwd=self.home,
                                input=f"5\n6\n{sensitive['id']}\n0\n".encode(), capture_output=True, timeout=12)
        self.assertEqual(output.returncode, 0)
        self.assertNotIn("私密纸样".encode(), output.stdout + output.stderr)
        self.assertEqual(output.stdout.count(b"trusted_terminal_required"), 2)
        owner = self.ledger.pair("local-read", {"recall", "private"})
        self.assertIn("XQ-165", str(self.app.context(owner, query="XQ-165", egress=False)))

    def test_confirmed_turn_hides_both_roles_only_in_the_previewed_branch(self):
        from contextlib import redirect_stdout
        from io import StringIO
        from unittest.mock import patch
        from evernook import MemoryFailure
        from evernook.local import _originals

        writer = self.ledger.pair("writer", {"capture"})
        data = dict(session="work", turn="stable", user="原话 HG-771", assistant="复述 HG-771")
        ids = self.ledger.capture_turn(writer, **data)["ids"]
        extra = self.ledger.capture_turn(writer, **data, branch="side", privacy=1)["ids"]
        other = self.ledger.capture_turn(self.ledger.pair("second", {"capture"}), **data)["ids"]

        def preview(confirmation):
            output = StringIO()
            with redirect_stdout(output), patch("sys.stdin.isatty", return_value=True), \
                    patch("sys.stdout.isatty", return_value=True), \
                    patch("builtins.input", side_effect=[ids["assistant"], confirmation]):
                _originals(self.ledger, hide=True)
            return output.getvalue()

        shown = preview("")
        self.assertIn("原话 HG-771", shown)
        self.assertIn("复述 HG-771", shown)
        self.assertNotIn(extra["user"], shown)
        with self.assertRaises(MemoryFailure):
            self.ledger.hide_turn(ids["assistant"], other["user"])
        self.assertEqual(len(self.app.context(self.reader, query="HG-771")["evidence"]), 4)
        preview("hide-turn")
        self.assertFalse(self.ledger.capture_turn(writer, **data)["created"])
        local = self.ledger.pair("trusted", {"private", "recall"})
        visible = self.app.context(local, query="HG-771", egress=False)["evidence"]
        self.assertEqual({row["id"] for row in visible}, {*extra.values(), *other.values()})
        with self.assertRaises(MemoryFailure):
            self.ledger.hide_turn(ids["assistant"], ids["user"])
