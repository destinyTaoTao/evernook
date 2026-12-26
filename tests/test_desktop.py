"""Drive the desktop core through its actual pipes, RPC and read-only viewer."""

from contextlib import contextmanager
import json
from pathlib import Path
from socket import socket
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Timer
from unittest import TestCase
from unittest.mock import patch
from urllib.parse import urlsplit
from urllib.request import build_opener, ProxyHandler, Request

from evernook.local import session
from evernook.models import MemoryFailure
from evernook.service import Client


class DesktopTests(TestCase):
    def setUp(self):
        self.home = Path(self.enterContext(TemporaryDirectory()))
        self.root = self.home / "桌面 记忆"
        self.command = [sys.executable, "-I", "-B", "-m", "evernook.cli", "desktop", str(self.root)]

    def test_offline_startup_never_needs_reverse_dns(self):
        with patch("socket.getfqdn", side_effect=AssertionError("local startup attempted reverse DNS")):
            with session(self.root, 0, desktop=True) as (_, port, viewer):
                self.assertGreater(port, 0)
                self.assertEqual(urlsplit(viewer).hostname, "127.0.0.1")

    @contextmanager
    def running(self, port=0):
        with subprocess.Popen([*self.command, "--port", str(port)], cwd=self.home,
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
            guard = Timer(30, child.kill)
            guard.start()
            try:
                line = child.stdout.readline()
                self.assertTrue(line, child.stderr.read()[:256] if not line else "")
                self.ready = json.loads(line)
                self.child = child
                yield
            finally:
                child.stdin.close()
                try:
                    child.wait(10)
                finally:
                    guard.cancel()
                    if child.poll() is None:
                        child.kill()
        self.assertEqual(child.returncode, 0)

    def test_startup_reports_a_protected_viewer_and_eof_releases_both_ports(self):
        with self.running():
            self.assertTrue(self.root.samefile(self.ready["root"]))
            address = urlsplit(self.ready["viewer"])
            self.assertEqual(address.hostname, "127.0.0.1")
            port = self.ready["port"]
            self.assertNotEqual(address.port, port)
            request = Request(f"http://{address.netloc}/overview", headers={"Authorization": "Bearer " + address.fragment})
            with build_opener(ProxyHandler({})).open(request, timeout=3) as response:
                self.assertTrue(json.load(response)["desktop"])
            other = subprocess.run([*self.command, "--port", str(port)], cwd=self.home,
                                   input=b"", capture_output=True, timeout=10)
            self.assertEqual(other.returncode, 1)
            self.assertIn(b"port_in_use", other.stderr)
            self.assertNotIn(b"/#", other.stdout)
        for bound in (port, address.port):
            with socket() as probe:
                probe.settimeout(.2)
                self.assertNotEqual(probe.connect_ex(("127.0.0.1", bound)), 0)

    def send(self, payload):
        line = payload if isinstance(payload, bytes) else json.dumps(payload, ensure_ascii=False).encode()
        self.child.stdin.write(line + b"\n")
        self.child.stdin.flush()
        return json.loads(self.child.stdout.readline())

    def test_notes_require_explicit_privacy_and_idempotent_retry_does_not_duplicate(self):
        with self.running():
            normal = {"op": "note", "id": "desk.one", "privacy": "normal", "text": "样纸🧭\n试印编码 NK-712"}
            private = {"op": "note", "id": "desk.two", "privacy": "private", "text": "内部样纸 NK-713"}
            first = self.send(normal)
            self.assertTrue(first["created"])
            self.assertNotIn("text", first)
            self.assertFalse(self.send(normal)["created"])
            self.assertEqual(self.send({**normal, "text": "changed"})["error"], "source_conflict")
            self.assertTrue(self.send(private)["created"])
            for bad in (b'{"not a request":', b"\xff", b"x" * 34000, [], {"op": "hide", "id": first["id"]},
                        {**private, "privacy": None}, {**private, "privacy": "secret"}, {**normal, "unsafe": True}):
                self.assertEqual(self.send(bad), {"error": "invalid_request"})
            address = urlsplit(self.ready["viewer"])
            request = Request(f"http://{address.netloc}/snapshot", headers={"Authorization": "Bearer " + address.fragment})
            with build_opener(ProxyHandler({})).open(request, timeout=4) as response:
                data = response.read().decode()
                self.assertIn("NK-712", data)
                self.assertNotIn("NK-713", data)
            self.assertEqual(self.send({"op": "ping"}), {"ok": True})

    def test_owner_review_survives_restart_and_stays_off_the_rpc_surface(self):
        with self.running():
            port = self.ready["port"]
            self.send({"op": "connect", "host": "generic", "capture": "off"})
            client = Client(port, (self.root / "agent-generic" / "recall.token").read_text())
            for op in ("review", "inspect", "revise", "decide", "withdraw", "configure", "organize", "model_status"):
                with self.assertRaisesRegex(MemoryFailure, "unknown_operation"):
                    client.call(op)
            self.assertEqual(self.send({"op": "model_status"})["config"]["mode"], "off")
            self.assertEqual(self.send({"op": "organize"}), {"error": "models_disabled"})
            note = self.send({"op": "note", "id": "first", "text": "纸船计划在西码头集合", "privacy": "normal"})
            secret = self.send({"op": "note", "id": "next", "text": "纸船计划私密信息", "privacy": "private"})
            listing = {"op": "review", "state": "evidence", "search": "纸船计划", "cursor": None}
            evidence, = self.send(listing)["items"]
            self.assertEqual(evidence["id"], note["id"])
            self.assertIn("error", self.send({"op": "inspect", "id": secret["id"]}))
            proposal = {"op": "revise", "action": "assert", "id": evidence["id"], "text": "纸船计划集合地点为西码头"}
            item = self.send(proposal)
            self.assertEqual(item["state"], "pending")
        with self.running(port):
            self.assertEqual(self.send(proposal)["id"], item["id"])
            pending, = self.send({**listing, "state": "pending"})["items"]
            self.assertEqual(pending["id"], item["id"])
            self.assertIsNone(client.call("read_fact", slot="fact:" + item["id"])["fact"])
            self.assertTrue(self.send({"op": "decide", "id": item["id"], "accept": True})["accepted"])
            self.assertEqual(client.call("read_fact", slot="fact:" + item["id"])["fact"]["text"], proposal["text"])
            hidden = self.send({"op": "withdraw", "id": evidence["id"], "partner": None})
            self.assertEqual(hidden["hidden"], 1)
            self.assertIsNone(client.call("read_fact", slot="fact:" + item["id"])["fact"])
            self.assertNotIn("西码头", str(client.call("context", query="纸船计划", deep=True)))

    def test_profiles_are_scoped_and_completed_offline_turns_resume_on_start(self):
        with self.running():
            port = self.ready["port"]
            self.assertEqual(self.send({"op": "profiles"}), {"profiles": []})
            self.assertEqual(self.send({"op": "connect", "host": "../other", "capture": "off"}),
                             {"error": "invalid_request"})
            for host in ("codex", "claude", "opencode", "dsh", "generic"):
                result = self.send({"op": "connect", "host": host, "capture": "off"})
                self.assertEqual(result["capture"], "off")
                self.assertFalse((Path(result["profile"]) / "capture.token").exists())
            writer = self.send({"op": "connect", "host": "generic", "capture": "normal"})
            self.assertEqual(writer["capture"], "normal")
            self.assertEqual(self.send({"op": "connect", "host": "generic", "capture": "off"}),
                             {"error": "capture_already_enabled"})
            token = (self.root / "agent-codex" / "recall.token").read_text()
            report = self.send({"op": "profiles"})
            self.assertNotIn(token, str(report))
            self.assertEqual(sorted(row["writer"] for row in report["profiles"]), ["off"] * 4 + ["ok"])
        args = [*self.command[:-2], "agent-submit", writer["profile"]]
        turn = {"session": "offline", "turn": "turn1", "user": "试印编号 NP-113", "assistant": "已收到样本"}
        result = subprocess.run(args, input=json.dumps(turn).encode(), capture_output=True, timeout=12)
        self.assertIn(b"turn_queued", result.stderr)
        with self.running(port):
            report = self.send({"op": "profiles"})
            self.assertTrue(all(row["recall"] == "ok" and row["ready"] == 0 for row in report["profiles"]))
            self.assertIn("NP-113", str(Client(port, token).call("context", query="试印编号 NP-113")))
            self.assertEqual(sum(r.get("delivered", 0) for r in self.send({"op": "flush"})["profiles"]), 0)
