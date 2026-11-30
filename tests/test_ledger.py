from dataclasses import asdict, replace
from pathlib import Path

from tempfile import TemporaryDirectory
from unittest import TestCase

from evernook import Event, Ledger, MemoryFailure, Privacy


class LedgerTests(TestCase):
    def setUp(self):
        temporary = TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name) / "memory"
        self.ledger = Ledger.create(self.root)
        self.capture = self.ledger.pair("dsh", {"capture"})
        self.recall = self.ledger.pair("pet", {"recall"})
        self.event = Event("session", "event", "user", "合成记录：周末带蓝色笔记本", "2026-01-01T12:00:00+08:00")

    def test_idempotency_and_cross_host(self):
        event_id = self.ledger.capture(self.capture, self.event)
        reopened = Ledger(self.root)
        self.assertEqual(reopened.capture(self.capture, self.event), event_id)
        self.assertEqual(reopened.read(self.recall, event_id)["text"], self.event.text)
        with self.assertRaisesRegex(MemoryFailure, "source_conflict"):
            reopened.capture(self.capture, replace(self.event, text="changed"))
        with self.assertRaisesRegex(MemoryFailure, "permission_denied"):
            reopened.capture(self.recall, self.event)

    def test_private_and_vault_never_enter_ordinary_recall(self):
        private = self.ledger.capture(self.capture, replace(self.event, privacy=Privacy.PRIVATE))
        with self.assertRaisesRegex(MemoryFailure, "not_found"):
            self.ledger.read(self.recall, private)
        self.ledger.init_vault("synthetic-passphrase")
        secret = "synthetic-credential-0X"
        secret_id = self.ledger.capture(self.capture, replace(self.event, source="secret", text=secret, privacy=Privacy.SECRET))
        self.assertEqual(self.ledger.reveal(secret_id, "synthetic-passphrase"), secret)
        event = replace(self.event, source="secret", text=secret, privacy=Privacy.SECRET)
        self.assertEqual(self.ledger.capture(self.capture, event), secret_id)
        from evernook.models import timestamp
        with self.ledger.transaction() as db:
            receipt = db.execute("SELECT fingerprint FROM evidence WHERE id=?", (secret_id,)).fetchone()[0]
            possible = self.ledger._fingerprint(db, {**asdict(event), "occurred_at": timestamp(event.occurred_at)})
            self.assertNotEqual(receipt, possible)
        for file in self.root.glob("*.sqlite3*"):
            self.assertNotIn(secret.encode(), file.read_bytes())
        with self.assertRaisesRegex(MemoryFailure, "not_found"):
            self.ledger.read(self.recall, secret_id)

    def test_persisted_stream_replays_after_reopen(self):
        text = "蓝色笔记"
        self.assertEqual(self.ledger.append_stream(self.capture, "s", "a", 0, text), text)
        reopened = Ledger(self.root)
        self.assertEqual(reopened.append_stream(self.capture, "s", "a", 0, text), text)
        self.assertEqual(reopened.read_stream(self.capture, "s", "a"), [text])
        event_id = reopened.capture(self.capture, Event("s", "a", "assistant", text, stream=True))
        self.assertEqual(reopened.read(self.recall, event_id)["text"], text)

    def test_credential_split_never_releases_sensitive_part(self):
        prefix = "测试内容：api"
        released = self.ledger.append_stream(self.capture, "s", "secret-stream", 0, prefix, final=False)
        self.assertEqual(released, "测试内容：")
        carry = prefix[len(released):]
        with self.assertRaisesRegex(MemoryFailure, "secret_stream_rejected"):
            self.ledger.append_stream(self.capture, "s", "secret-stream", 1, " key: synth-opaque", carry=carry)
        self.assertEqual(self.ledger.read_stream(self.capture, "s", "secret-stream"), [released])
        for file in self.root.glob("*.sqlite3*"):
            self.assertNotIn(b"synth-opaque", file.read_bytes())

    def test_old_layout_refused(self):
        old = self.root.parent / "old"
        old.mkdir()
        (old / "runtime.json").write_text("{}")
        with self.assertRaisesRegex(MemoryFailure, "unsupported_layout"):
            Ledger(old)

    def test_suppression_is_rechecked_after_pin(self):
        evidence = self.ledger.capture(self.capture, self.event)
        self.ledger.pin(self.capture, evidence)
        self.ledger.hide(evidence)
        with self.assertRaisesRegex(MemoryFailure, "not_found"):
            self.ledger.read(self.recall, evidence)
        with self.ledger.transaction() as db:
            self.assertEqual(db.execute("SELECT body FROM evidence WHERE id=?", (evidence,)).fetchone()[0], self.event.text)
