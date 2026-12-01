from compression import zstd
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from unittest import TestCase, skipUnless
from unittest.mock import Mock, patch

from evernook import Ledger, MemoryFailure, Privacy
from evernook.dsh import run_turn
from evernook.dsh_sync import sync_session
from evernook.maneki import normal_receipt, say
from evernook.service import Application


class ManekiDisplayTests(TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.ledger = Ledger.create(self.root / "ledger")
        self.app = Application(self.ledger)
        self.token = self.ledger.pair("dsh", {"capture", "recall"})
        self.client = Mock(call=lambda op, **args: self.app.dispatch(self.token, op, args))
        self.cred = self.root / "express.json"

    def test_only_the_first_write_returns_a_fresh_normal_receipt(self):
        payload = dict(session="race", source="1", role="assistant", text="合成答复", receipt_details=True)
        with ThreadPoolExecutor(2) as pool:
            receipts = list(pool.map(lambda _: self.client.call("capture", **payload), range(2)))
        self.assertEqual(sum(normal_receipt(row, fresh=True) for row in receipts), 1)
        self.assertEqual(receipts[0]["id"], receipts[1]["id"])
        self.ledger.hide(receipts[0]["id"])
        self.assertFalse(normal_receipt(self.client.call("capture", **payload)))
        self.assertFalse(normal_receipt(self.client.call("capture", **{**payload, "source": "2", "privacy": 1})))
        self.ledger.init_vault("synthetic-only-passphrase")
        sealed = self.client.call("capture", **{**payload, "source": "3", "text": "api key: synthetic-example"})
        self.assertFalse(normal_receipt(sealed))
        self.assertFalse(normal_receipt({"id": "x", "saved": True, "created": True, "normal_visible": True}))

    def test_turn_retries_failure_and_legacy_receipts(self):
        with patch("evernook.dsh.say", return_value=False) as show:
            for _ in range(2):
                result = run_turn(self.client, "chat", "a", "合成问题", lambda _: "合成答复",
                                  recall=False, maneki_token_file=self.cred)
                self.assertEqual(result["text"], "合成答复")
            show.assert_called_once_with(self.cred, "合成答复")
            run_turn(self.client, "chat", "b", "合成问题", lambda _: "默认关闭", recall=False)
            legacy = self.client.call

            def old_server(op, **args):
                if "receipt_details" in args:
                    raise MemoryFailure("invalid_arguments")
                return legacy(op, **args)

            result = run_turn(Mock(call=old_server), "chat", "c", "合成问题", lambda _: "旧回执",
                              recall=False, maneki_token_file=self.cred)
            self.assertEqual(result["text"], "旧回执")
            show.assert_called_once()
            def fail_after_save(op, **args):
                if op == "session.end":
                    raise MemoryFailure("service_unavailable")
                return legacy(op, **args)

            with self.assertRaisesRegex(MemoryFailure, "service_unavailable"):
                run_turn(Mock(call=fail_after_save), "chat", "d", "合成问题", lambda _: "本轮未确认结束",
                         recall=False, maneki_token_file=self.cred)
            retry = run_turn(self.client, "chat", "d", "合成问题", lambda _: "unused",
                             recall=False, maneki_token_file=self.cred)
            self.assertTrue(retry["replayed"])
            show.assert_called_once()

    def test_follow_skips_backlog_inflight_and_historical_append_in_both_encodings(self):
        for compressed in (False, True):
            with self.subTest(compressed=compressed):
                path = self.root / ("session.zstd" if compressed else "session.jsonl")
                header = {"type": "session", "version": 4, "id": f"test{compressed}",
                          "isSeeded": False, "delegationDepth": 0}
                lines = []

                def append(kind, data, at):
                    lines.append({"seq": len(lines), "time": at, "type": kind, "data": data, "surfaceOp": "append"})

                for turn, at in enumerate((2000, 2000, 1999, 2000)):
                    append("turn/start", {"turn": turn}, at)
                    append("user/message", {"role": "user", "source": {"kind": "user"},
                                            "content": [{"type": "text", "text": "合成问题"}]}, at)
                    answer = {"role": "assistant", "source": {"kind": "model"},
                              "content": [{"type": "text", "text": f"合成答复{turn}"}]}
                    append("assistant/message", {"turn": turn, "message": answer}, at)
                    append("turn/end", {"turn": turn, "reason": {"kind": "completed"}}, at)

                def pack(row):
                    data = json.dumps(row).encode() + b"\n"
                    return zstd.compress(data) if compressed else data

                parts = list(map(pack, [header, *lines]))
                # Start watching halfway through the second turn's start record/frame.
                path.write_bytes(b"".join(parts[:5]) + parts[5][:7])
                tail = parts[5][7:] + b"".join(parts[6:])

                def append_then_stop(_seconds):
                    nonlocal tail
                    if not tail:
                        raise KeyboardInterrupt
                    with path.open("ab") as log:
                        log.write(tail)
                    tail = b""

                with (patch("evernook.dsh_sync.say") as show, patch("evernook.dsh_sync.time.time_ns", return_value=2_000_000_000),
                      patch("evernook.dsh_sync.time.sleep", side_effect=append_then_stop), self.assertRaises(KeyboardInterrupt)):
                    sync_session(self.client, path, Privacy.NORMAL, follow=True, maneki_token_file=self.cred)
                show.assert_called_once_with(self.cred, "合成答复3")
                with patch("evernook.dsh_sync.say") as show:
                    self.assertEqual(sync_session(self.client, path, Privacy.NORMAL, maneki_token_file=self.cred),
                                     {"completed_text_turns": 4})
                    show.assert_not_called()

    def test_credentials_and_unsafe_text_cannot_trigger_a_network_call(self):
        base = {"clientId": "client-123456789abc", "instanceId": "rt-123456789abc", "token": "a" * 40,
                "scopes": ["express"], "baseUrl": "http://127.0.0.1:1234"}
        with patch("evernook.maneki.HTTPConnection") as connect:
            for updates, text in [({"scopes": ["express", "remind"]}, "fixture"), ({"baseUrl": "https://example.org"}, "fixture"),
                                  ({}, "api key: synthetic-fixture"), ({"clientId": "root"}, "fixture")]:
                self.cred.write_text(json.dumps({**base, **updates}), encoding="utf-8")
                self.assertFalse(say(self.cred, text))
            connect.assert_not_called()

    def test_unproven_peer_never_gets_the_bearer_or_answer(self):
        self.cred.write_text(json.dumps({"clientId": "client-123456789abc", "instanceId": "rt-123456789abc",
                                        "token": "a" * 40, "scopes": ["express"]}), encoding="utf-8")
        with patch("evernook.maneki.HTTPConnection") as factory:
            connection = factory.return_value
            response = connection.getresponse.return_value
            response.status = 200
            response.read.return_value = b'{"status":"ok","protocolVersion":2,"instanceId":"rt-123456789abc","clientProof":"invalid"}'
            self.assertFalse(say(self.cred, "only goes to the proven runtime"))
            self.assertEqual(connection.request.call_count, 1)
            health = connection.request.call_args
            self.assertEqual(health.args, ("GET", "/v1/health"))
            self.assertEqual(set(health.kwargs["headers"]), {"x-maneki-client-id", "x-maneki-challenge"})

    @skipUnless(os.environ.get("EVERNOOK_TEST_MANEKI_RUNTIME"), "requires a built Maneki v2 runtime")
    def test_real_runtime_receives_one_sanitized_expression_for_a_new_turn(self):
        entry = Path(os.environ["EVERNOOK_TEST_MANEKI_RUNTIME"]).resolve(strict=True)
        # The Node fixture owns a fresh Runtime root, an ephemeral port and the admin pairing step.
        # Only the resulting express credential is passed to the EverNook client.
        client_script = self.root / "turn.py"
        client_script.write_text("""
import sys
from pathlib import Path
from unittest.mock import Mock
from evernook import Ledger
from evernook.dsh import run_turn
from evernook.service import Application
root = Path(sys.argv[1])
ledger = Ledger.create(root / "display-smoke")
app = Application(ledger)
token = ledger.pair("synthetic", {"capture", "recall"})
client = Mock(call=lambda op, **args: app.dispatch(token, op, args))
for _ in range(2):
    run_turn(client, "synthetic", "first", "fixture", lambda _: "hello\\nworld\\u202e " + "🌲" * 100,
             recall=False, maneki_token_file=root / "express.json")
""", encoding="utf-8")
        bootstrap = """
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
const [entry, root, python] = process.argv.slice(1);
const { startRuntime } = await import(entry);
const rt = await startRuntime({configDir: join(root, 'runtime'), port: 0,
  notifier: {notify: async () => ({status: 'accepted'})}});
try {
  const baseUrl = 'http://127.0.0.1:' + rt.port;
  const response = await fetch(baseUrl + '/v1/pair', {method:'POST',
    headers: {authorization:'Bearer ' + rt.rootToken,'content-type':'application/json'},
    body: JSON.stringify({name:'evernook-fixture',scopes:'express'})});
  if (response.status !== 200) throw Error('pairing failed');
  const paired = await response.json();
  await writeFile(join(root, 'express.json'), JSON.stringify({...paired,instanceId:rt.instanceId,baseUrl}));
  const events = [];
  rt.feed.subscribe(e => {if (e.kind === 'expression.say') events.push(e.payload.text)});
  await promisify(execFile)(python, [join(root,'turn.py'),root], {timeout:15000,windowsHide:true});
  if (events.length !== 1 || !events[0].startsWith('hello world ') || !events[0].endsWith('…') ||
      events[0].includes('\\u202e') || events[0].length > 160) throw Error('unexpected display event');
} finally { await rt.stop(); }
"""
        env = {k: os.environ[k] for k in ("PATH", "SystemRoot", "WINDIR", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP")
               if k in os.environ}
        env["PYTHONPATH"] = str(Path(__file__).resolve().parents[1] / "src")
        result = subprocess.run(["node", "--input-type=module", "-e", bootstrap, entry.as_uri(), str(self.root),
                                 sys.executable], cwd=self.root, env=env, capture_output=True, timeout=35)
        self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace"))
