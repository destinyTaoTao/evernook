from compression import zstd
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread
from unittest import TestCase
from unittest.mock import Mock

from evernook import Event, Ledger, MemoryFailure
from evernook.dsh_sync import _lines, sync_session
from evernook.models import Privacy
from evernook.service import Application, Client, server_for


def fixture():
    rows = [{"type": "session", "version": 4, "id": "fixture", "createdAt": 0,
             "isSeeded": False, "delegationDepth": 0}]

    def event(kind, data, **fields):
        rows.append({"seq": len(rows) - 1, "time": 1700000000000, "type": kind, "data": data, **fields})

    def message(role, author, text, *, turn=1, **fields):
        msg = {"role": role, "source": {"kind": author}, "content": [{"type": "text", "text": text}]}
        data = msg if role == "user" else {"turn": turn, "message": msg, **fields}
        event(role + "/message", data, surfaceOp="append")

    event("turn/start", {"turn": 1})
    message("user", "context", "synthetic injected context")
    message("user", "user", "fixture quartz question")
    message("assistant", "model", "intermediate message")
    event("tool/result", {"text": "tool output"})
    message("assistant", "model", "fixture quartz answer")
    event("turn/end", {"turn": 1, "reason": {"kind": "completed"}})
    event("turn/start", {"turn": 2})
    message("user", "user", "aborted turn")
    event("turn/end", {"turn": 2, "reason": {"kind": "aborted"}})
    return rows


def line(row):
    return json.dumps(row).encode() + b"\n"


class DshSyncTests(TestCase):
    def test_rc7_capture_fallback_preserves_the_original_instant(self):
        instants = []

        def legacy_call(operation, **payload):
            if operation == "capture":
                at = payload["occurred_at"]
                if not isinstance(at, str):
                    raise MemoryFailure("invalid_timestamp")
                instants.append(at)
                return {"id": "legacy", "saved": True}
            self.assertEqual(operation, "session.end")

        with TemporaryDirectory() as tmp:
            log = Path(tmp) / "session.v4.jsonl"
            log.write_bytes(b"".join(map(line, fixture())))
            sync_session(Mock(call=legacy_call), log, Privacy.NORMAL)
        self.assertEqual(instants, ["2023-11-14T22:13:20.000000+00:00"] * 2)

    def test_both_encodings_partial_retry_and_cross_host_withdrawal(self):
        rows = fixture()
        with TemporaryDirectory() as tmp:
            ledger = Ledger.create(Path(tmp) / "ledger")
            writer = ledger.pair("dsh-sync", {"capture"})
            reader = ledger.pair("other-host", {"recall"})
            with server_for(Application(ledger), 0) as server:
                thread = Thread(target=server.serve_forever, daemon=True)
                thread.start()
                try:
                    write, read = (Client(server.server_port, token) for token in (writer, reader))
                    compressed = Path(tmp) / "session.v4.jsonl.zstd"
                    raw = Path(tmp) / "session.v4.jsonl"
                    raw.write_bytes(b"".join(map(line, rows)))
                    compressed.write_bytes(b"".join(zstd.compress(line(row)) for row in rows))

                    def fail_on_answer(op, **args):
                        if args.get("role") == "assistant":
                            raise MemoryFailure("unavailable")
                        return write.call(op, **args)

                    with self.assertRaisesRegex(MemoryFailure, "unavailable"):
                        sync_session(Mock(call=fail_on_answer), compressed, Privacy.NORMAL)
                    for path in (raw, compressed):
                        self.assertEqual(sync_session(write, path, Privacy.NORMAL), {"completed_text_turns": 1})
                    visible = read.call("context", query="quartz", deep=True, egress=True)["evidence"]
                    self.assertEqual({(row["role"], row["text"]) for row in visible},
                                     {("user", "fixture quartz question"), ("assistant", "fixture quartz answer")})
                    self.assertTrue(all(row["occurred_at"].startswith("2023-11-14T22:13:20") for row in visible))
                    with ledger.transaction() as db:
                        self.assertEqual(db.execute("SELECT count(*) FROM evidence").fetchone()[0], 2)
                        self.assertEqual(db.execute("SELECT count(*) FROM evidence_clock").fetchone()[0], 0)
                    for row in visible:
                        ledger.hide(row["id"], purge=row["role"] == "assistant")
                    sync_session(write, raw, Privacy.NORMAL)
                    self.assertEqual(read.call("context", query="quartz", egress=True)["evidence"], [])
                    private_writer = Client(server.server_port, ledger.pair("private-sync", {"capture"}))
                    sync_session(private_writer, raw, Privacy.PRIVATE)
                    self.assertEqual(read.call("context", query="quartz", egress=True)["evidence"], [])
                    local = Client(server.server_port, ledger.pair("local", {"recall", "private"}))
                    private = local.call("context", query="quartz", egress=False)["evidence"]
                    self.assertEqual({row["privacy"] for row in private}, {1})
                finally:
                    server.shutdown()
                    thread.join()

    def test_first_sync_after_upgrade_preserves_receipt_and_unknown_historical_zone(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp) / "ledger"
            ledger = Ledger.create(root)
            writer = ledger.pair("dsh-sync", {"capture"})
            original = ledger.capture(writer, Event("fixture", "dsh-2", "user", "fixture quartz question",
                                                    occurred_at="2023-11-14T22:13:20.000+00:00"))
            # Older sync encoded the Unix instant as UTC and the ledger had no evidence_clock.
            with ledger.transaction(write=True) as db:
                db.execute("DROP TABLE evidence_clock")
            ledger = Ledger(root)
            app = Application(ledger)
            path = Path(tmp) / "session.v4.jsonl"
            path.write_bytes(b"".join(map(line, fixture())))
            sync_session(Mock(call=lambda op, **args: app.dispatch(writer, op, args)), path, Privacy.NORMAL)
            with ledger.transaction() as db:
                row = db.execute("SELECT id,occurred FROM evidence WHERE source='dsh-2'").fetchone()
                self.assertEqual(tuple(row), (original, "2023-11-14T22:13:20.000000+00:00"))
                self.assertEqual(db.execute("SELECT count(*) FROM evidence").fetchone()[0], 2)
                self.assertEqual(db.execute("SELECT count(*) FROM evidence_clock").fetchone()[0], 0)

    def test_torn_or_corrupt_frame_never_yields_a_completed_turn(self):
        frames = [zstd.compress(line(row), options={zstd.CompressionParameter.checksum_flag: 1}) for row in fixture()]
        self.assertEqual(list(_lines(iter([b"".join(frames)[:17], b"".join(frames)[17:]]), True)),
                         [line(row)[:-1] for row in fixture()])
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "session.v4.jsonl.zstd"
            for suffix in (frames[7][:-1], frames[7][:-1] + bytes([frames[7][-1] ^ 1])):
                path.write_bytes(b"".join(frames[:7]) + suffix)
                client = Mock()
                with self.assertRaises(MemoryFailure):
                    sync_session(client, path, Privacy.NORMAL)
                client.call.assert_not_called()

    def test_refuses_forks_future_formats_and_sequence_gaps(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "session.v4.jsonl"
            for update in ({"isSeeded": True}, {"origin": "subagent"}, {"version": 5}):
                rows = fixture()
                rows[0].update(update)
                path.write_bytes(b"".join(map(line, rows)))
                with self.assertRaisesRegex(MemoryFailure, "unsupported_dsh_session"):
                    sync_session(Mock(), path, Privacy.NORMAL)
            rows = fixture()
            del rows[2]
            path.write_bytes(b"".join(map(line, rows)))
            with self.assertRaisesRegex(MemoryFailure, "invalid_dsh_sequence"):
                sync_session(Mock(), path, Privacy.NORMAL)
