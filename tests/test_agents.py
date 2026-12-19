"""Public host paths using only temporary identities and synthetic messages."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from datetime import UTC, datetime
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread
from unittest import TestCase

from evernook import Ledger, MemoryFailure
from evernook.service import Application, Client, server_for


class AgentTests(TestCase):
    def setUp(self):
        self.temp = Path(self.enterContext(TemporaryDirectory()))
        self.ledger = Ledger.create(self.temp / "合成 agent 账本")
        self.app = Application(self.ledger)
        self.reader = self.ledger.pair("browser", {"browse", "private"})
        self.port = self.start()
        self.turn = dict(session="gate", turn="turn-1", user="请保留样盒编号 TX-961。", assistant="收到这条样盒记录。")

    def start(self, port=0):
        self.stack = self.enterContext(ExitStack())
        server = self.stack.enter_context(server_for(self.app, port))
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.stack.callback(thread.join)
        self.stack.callback(server.shutdown)
        return server.server_port

    def page(self):
        return Client(self.port, self.reader).call("browse", resource="evidence")

    def test_capture_turn_is_atomic_idempotent_and_preserves_withdrawals(self):
        client = Client(self.port, self.ledger.pair("native", {"capture"}))
        with ThreadPoolExecutor(max_workers=3) as pool:
            replies = list(pool.map(lambda _: client.call("capture.turn", **self.turn), range(3)))
        self.assertEqual(sum(r["created"] for r in replies), 1)
        ids = replies[0]["ids"]
        self.assertTrue(all(r["ids"] == ids for r in replies))
        self.assertEqual([r["id"] for r in self.page()["items"]], [ids["assistant"], ids["user"]])
        with self.ledger.transaction() as db:
            self.assertEqual(db.execute("SELECT count(*) FROM jobs WHERE entry='native'").fetchone()[0], 1)
        with self.assertRaisesRegex(MemoryFailure, "source_conflict"):
            client.call("capture.turn", **{**self.turn, "assistant": "另一个答复"})
        for fields in ({"assistant": ""}, {"assistant": "口令：合成占位"}, {"privacy": 2},
                       {"privacy": True}, {"proposal": "a"}, {"role": "tool"}):
            with self.assertRaises(MemoryFailure):
                client.call("capture.turn", **{**self.turn, "turn": "new", **fields})
        with self.assertRaisesRegex(MemoryFailure, "permission_denied"):
            Client(self.port, self.reader).call("capture.turn", **self.turn)
        self.assertEqual(self.page()["total"], 2)
        self.ledger.hide(ids["user"])
        self.assertFalse(client.call("capture.turn", **self.turn)["created"])
        self.assertEqual(self.page()["total"], 1)
        self.ledger.hide(ids["assistant"], purge=True)
        with self.assertRaisesRegex(MemoryFailure, "source_deleted"):
            client.call("capture.turn", **self.turn)
        self.assertEqual(self.page()["total"], 0)

    def cli(self, *args, payload=None, failure=None):
        child = subprocess.run([sys.executable, "-I", "-B", "-m", "evernook.cli", *map(str, args)],
                               input=json.dumps(payload, ensure_ascii=False).encode() if payload is not None else b"",
                               capture_output=True, timeout=30, cwd=self.temp)
        self.assertEqual(child.returncode, int(failure is not None), child.stderr.decode(errors="replace"))
        if failure:
            self.assertIn(failure.encode(), child.stderr)
            self.assertFalse(child.stdout)
            return None
        self.assertFalse(child.stderr, child.stderr)
        return json.loads(child.stdout)

    def connect(self, host, *args, **options):
        return self.cli("connect", self.ledger.root, host, "--port", self.port, *args, **options)

    def test_connect_generates_read_only_configs_without_rotating_or_disclosing_tokens(self):
        import tomllib

        profiles = {}
        for host in ("codex", "claude", "opencode", "generic", "dsh"):
            result = self.connect(host)
            self.assertEqual(result["capture"], "off")
            profiles[host] = root = Path(result["profile"])
            self.assertTrue(root.is_relative_to(self.ledger.root))
            self.assertFalse((root / "capture.token").exists())
            token = (root / "recall.token").read_text()
            self.assertNotIn(token, json.dumps(result))
            self.assertEqual(Client(self.port, token).call("memory_map")["topic_index"], [])
            with self.assertRaisesRegex(MemoryFailure, "permission_denied"):
                Client(self.port, token).call("capture.turn", **self.turn)
            name, = result["files"]
            contents = (root / name).read_text(encoding="utf-8")
            self.assertNotIn(token, contents)
            if host == "codex":
                mcp = tomllib.loads(contents)["mcp_servers"]["evernook"]
            elif host == "dsh":
                mcp = json.loads(contents)[0]["insert"][0]["config"]
            elif host == "opencode":
                command = json.loads(contents)["mcp"]["servers"]["evernook"]["command"]
                mcp = {"command": command[0], "args": command[1:]}
            else:
                mcp = json.loads(contents)["mcpServers"]["evernook"]
            self.assertEqual(mcp["command"], sys.executable)
            self.assertIn("mcp", mcp["args"])
            self.assertIn("--matched-profiles", mcp["args"])
            self.assertNotIn("capture", " ".join(mcp["args"]))
        self.assertEqual(len(set(profiles.values())), len(profiles))
        original = (profiles["codex"] / "recall.token").read_text()
        self.connect("codex")
        self.assertEqual(original, (profiles["codex"] / "recall.token").read_text())
        self.assertEqual(self.page()["total"], 0)
        other = self.ledger.pair("codex", {"capture"})
        self.connect("codex", "--capture", "normal", failure="pairing_conflict")
        self.assertTrue(Client(self.port, other).call("capture.turn", **self.turn)["created"])

    def test_native_hooks_pair_by_real_turn_without_feeding_pending_text_to_recall(self):
        for host, field in [("codex", "turn_id"), ("claude", "prompt_id")]:
            config = self.connect(host, "--capture", "normal")
            folder = Path(config["profile"])
            snippets = "".join((folder / f).read_text(encoding="utf-8") for f in config["files"])
            writer, reader = [(folder / name).read_text() for name in ("capture.token", "recall.token")]
            self.assertNotEqual(writer, reader)
            self.assertNotIn(writer, snippets)
            self.assertNotIn(reader, snippets)
            self.assertNotIn("capture.token", snippets)
            self.assertIn("UserPromptSubmit", snippets)
            self.assertIn("Stop", snippets)
            self.connect(host, "--capture", "private", failure="agent_profile_conflict")
            hook = ("agent-hook", folder)
            metadata = {"session_id": "demo", field: "turn-123", "transcript_path": "never-read-this-file"}
            start = dict(metadata, hook_event_name="UserPromptSubmit", prompt="记录纸样编号 AK-887",
                         tool_response="合成工具正文", permission_mode="fixture")
            stop = dict(metadata, hook_event_name="Stop", last_assistant_message="答复不含推理。", stop_hook_active=False)
            before = self.page()["total"]
            self.assertEqual(self.cli(*hook, payload=start), {})
            self.assertEqual(self.cli(*hook, payload=start), {})
            self.assertEqual(self.cli(*hook, payload={**stop, field: "different"}), {})
            self.assertEqual(self.cli(*hook, payload={**stop, "session_id": "other"}), {})
            self.assertEqual(self.cli(*hook, payload={**stop, "agent_id": "subtask"}), {})
            self.assertEqual(self.page()["total"], before)
            self.assertEqual(self.cli(*hook, payload=stop), {})
            self.assertEqual(self.cli(*hook, payload=stop), {})
            rows = self.page()["items"]
            self.assertEqual(len(rows), before + 2)
            self.assertEqual([(r["role"], r["text"], r["entry"]) for r in rows[:2]], [
                ("assistant", stop["last_assistant_message"], host), ("user", start["prompt"], host)])
            self.assertNotIn("合成工具正文", str(rows))
            self.assertIn("AK-887", str(Client(self.port, reader).call("context", query="AK-887", egress=True)))
            self.assertEqual(self.cli("agent-status", folder)["ready"], 0)

    def test_offline_private_turn_is_encrypted_and_flushes_after_restart(self):
        config = self.connect("generic", "--name", "notebook", "--capture", "private")
        folder = Path(config["profile"])
        self.stack.close()
        self.cli("agent-submit", folder, payload=self.turn, failure="turn_queued:service_unavailable")
        first_attempt = datetime.now(UTC)
        self.cli("agent-submit", folder, payload=self.turn, failure="turn_queued:service_unavailable")
        self.cli("agent-submit", folder, payload={**self.turn, "user": "冲突内容"}, failure="source_conflict")
        self.cli("agent-submit", folder, payload={**self.turn, "role": "tool"}, failure="invalid_request")
        self.cli("agent-submit", folder, payload={**self.turn, "turn": "secret", "user": "密码：合成"},
                 failure="sensitive_turn")
        for path in folder.iterdir():
            self.assertNotIn(b"TX-961", path.read_bytes())
            self.assertNotIn(self.turn["assistant"].encode(), path.read_bytes())
        self.app = Application(Ledger(self.ledger.root))
        self.assertEqual(self.port, self.start(self.port))
        status = self.cli("agent-status", folder)
        self.assertEqual((status["pending"], status["ready"], status["recall"], status["writer"]), (0, 1, "ok", "ok"))
        self.assertEqual(self.page()["items"], [])
        self.assertEqual(self.cli("agent-flush", folder)["delivered"], 1)
        self.assertEqual(self.cli("agent-flush", folder)["delivered"], 0)
        self.assertFalse(self.cli("agent-submit", folder, payload=self.turn)["created"])
        rows = self.page()["items"]
        self.assertEqual([r["privacy"] for r in rows], [1, 1])
        for row in rows:
            self.assertLessEqual(datetime.fromisoformat(row["occurred_at"]), first_attempt)
            self.assertGreater(datetime.fromisoformat(row["recorded_at"]), first_attempt)
        self.assertEqual({r["entry"] for r in rows}, {"notebook"})
        reader = Client(self.port, self.ledger.pair("another", {"recall", "private"}))
        self.assertNotIn("TX-961", str(reader.call("context", query="TX-961", egress=True)))
        self.assertIn("TX-961", str(reader.call("context", query="TX-961", egress=False)))
        self.ledger.hide(rows[0]["id"], purge=True)
        self.cli("agent-submit", folder, payload=self.turn, failure="source_deleted")
        self.assertEqual(self.cli("agent-status", folder)["ready"], 0)
        self.assertEqual(self.page()["total"], 1)

    def test_reconnect_preserves_capture_and_refuses_untrusted_edits_or_revoked_tokens(self):
        config = self.connect("claude", "--name", "rights", "--capture", "private")
        folder = Path(config["profile"])
        self.assertEqual(self.connect("claude", "--name", "rights"), config)
        self.connect("codex", "--name", "rights", failure="agent_profile_conflict")
        path = folder / "settings.json"
        original = path.read_bytes()
        path.write_text("{}")
        self.connect("claude", "--name", "rights", failure="agent_profile_conflict")
        self.assertEqual(path.read_text(), "{}")
        path.write_bytes(original)
        self.ledger.pair("rights", {"capture"})
        self.connect("claude", "--name", "rights", failure="pairing_conflict")
        self.assertEqual(self.cli("agent-status", folder)["writer"], "peer_authentication_failed")
        readonly = Path(self.connect("generic")["profile"])
        self.cli("agent-submit", readonly, payload=self.turn, failure="capture_not_enabled")
        self.assertFalse((readonly / "outbox.sqlite3").exists())

    def test_interrupted_and_conflicting_prompts_cannot_attach_to_a_later_reply(self):
        config = self.connect("codex", "--capture", "normal")
        hook = ("agent-hook", config["profile"])
        submit = dict(hook_event_name="UserPromptSubmit", session_id="main", turn_id="a", prompt="原问题")
        stop = dict(hook_event_name="Stop", session_id="main", turn_id="a", last_assistant_message="答复")
        self.cli(*hook, payload=submit)
        self.cli(*hook, payload=dict(stop, hook_event_name="Interrupt"))
        self.cli(*hook, payload=stop)
        self.assertEqual(self.page()["total"], 0)
        self.cli(*hook, payload=submit)
        self.cli(*hook, payload=dict(submit, prompt="冲突问题"), failure="source_conflict")
        self.cli(*hook, payload=stop)
        self.assertEqual(self.page()["total"], 0)
        self.cli(*hook, payload=submit)
        self.cli(*hook, payload=dict(stop, last_assistant_message="密码：临时"), failure="sensitive_turn")
        self.cli(*hook, payload=stop)
        self.assertEqual(self.page()["total"], 0)
        self.assertEqual(self.cli("agent-status", config["profile"])["pending"], 0)

    def test_generic_writer_reaches_another_hosts_generated_mcp_and_withdraws(self):
        import anyio
        from mcp import ClientSession, StdioServerParameters
        from mcp.client.stdio import stdio_client

        profile = Path(self.connect("generic", "--capture", "normal")["profile"])
        local = Path(self.connect("generic", "--name", "local", "--capture", "private")["profile"])
        readonly = Path(self.connect("claude")["profile"])
        saved = self.cli("agent-submit", profile, payload=self.turn)
        self.cli("agent-submit", local, payload={**self.turn, "user": "TX-961 本机专用记录"})
        config = json.loads((readonly / ".mcp.json").read_bytes())["mcpServers"]["evernook"]

        async def check():
            with anyio.fail_after(25):
                async with stdio_client(StdioServerParameters(**config)) as (reader, writer):
                    async with ClientSession(reader, writer) as session:
                        await session.initialize()
                        tools = (await session.list_tools()).tools
                        self.assertCountEqual([t.name for t in tools], ["recall", "read_fact", "memory_map", "read_topic"])
                        self.assertTrue(all(t.annotations.read_only_hint for t in tools))
                        found = await session.call_tool("recall", {"query": "TX-961"})
                        self.assertFalse(found.is_error)
                        self.assertIn(self.turn["user"], found.content[0].text)
                        self.assertNotIn("本机专用", str(found.structured_content))
                        self.ledger.hide(saved["ids"]["user"])
                        self.assertFalse(self.cli("agent-submit", profile, payload=self.turn)["created"])
                        hidden = await session.call_tool("recall", {"query": "TX-961"})
                        self.assertFalse(hidden.is_error)
                        self.assertNotIn("TX-961", str(hidden.structured_content))
                        self.assertNotIn("TX-961", hidden.content[0].text)
        anyio.run(check)

    def test_generated_command_captures_unicode_stdin_in_native_shell(self):
        folder = Path(self.connect("codex", "--capture", "normal")["profile"])
        hooks = json.loads((folder / "hooks.json").read_bytes())["hooks"]
        for name, payload in [("UserPromptSubmit", {"prompt": self.turn["user"]}),
                              ("Stop", {"last_assistant_message": self.turn["assistant"]})]:
            item = hooks[name][0]["hooks"][0]
            data = {"hook_event_name": name, "session_id": "demo", "turn_id": "test", **payload}
            command = (["/bin/sh", "-c", item["command"]] if sys.platform == "darwin" else
                       ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", item["commandWindows"]])
            run = subprocess.run(command, input=json.dumps(data, ensure_ascii=False).encode(), cwd=self.temp,
                                 capture_output=True, timeout=15)
            self.assertEqual(run.returncode, 0, run.stderr[:160])
            self.assertEqual(json.loads(run.stdout), {})
        self.assertEqual([row["text"] for row in self.page()["items"]], [self.turn["assistant"], self.turn["user"]])

    def test_only_selected_dsh_v4_session_is_replayed_with_profile_privacy(self):
        from test_dsh_sync import fixture, line

        folder = Path(self.connect("dsh", "--capture", "private")["profile"])
        log = self.temp / "session.v4.jsonl"
        log.write_bytes(b"".join(map(line, fixture())))
        (self.temp / "unrelated.jsonl").write_bytes(b"not a session")
        for _ in range(2):
            self.assertEqual(self.cli("agent-sync", folder, log), {"completed_text_turns": 1})
        rows = self.page()["items"]
        self.assertEqual([(item["privacy"], item["entry"], item["text"]) for item in rows],
                         [(1, "dsh", "fixture quartz answer"), (1, "dsh", "fixture quartz question")])
        wrong = self.connect("generic", "--capture", "normal")["profile"]
        self.cli("agent-sync", wrong, log, failure="unsupported_hook")

    def test_corrupt_queue_record_cannot_be_replayed_or_block_other_sessions(self):
        import sqlite3
        from contextlib import closing

        folder = Path(self.connect("generic", "--capture", "normal")["profile"])
        self.stack.close()
        for session in ("first", "second"):
            self.cli("agent-submit", folder, payload={**self.turn, "session": session},
                     failure="turn_queued:service_unavailable")
        with closing(sqlite3.connect(folder / "outbox.sqlite3")) as db, db:
            db.execute("UPDATE turns SET body=zeroblob(length(body)) WHERE rowid=1")
        self.start(self.port)
        self.cli("agent-flush", folder, failure="invalid_outbox")
        self.assertEqual(self.cli("agent-status", folder)["ready"], 1)
        self.assertEqual([row["session"] for row in self.page()["items"]], ["second", "second"])
