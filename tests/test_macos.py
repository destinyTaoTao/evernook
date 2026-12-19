"""Acceptance on a native Mac volume. All accounts, paths and prompts are synthetic."""

from contextlib import closing
import json
import os
from pathlib import Path
import sqlite3
import stat
import subprocess
import sys
from tempfile import TemporaryDirectory
from unittest import TestCase, skipUnless

from evernook import Ledger, MemoryFailure
from evernook.agent_capture import Agent
from evernook.backup import backup, restore
from evernook.connections import connect
from evernook.memory import Memory
from evernook.views import export


@skipUnless(sys.platform == "darwin", "requires native macOS filesystem APIs")
class MacStorageTests(TestCase):
    def setUp(self):
        self.home = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.root = self.home / "纸样 ' $name 账本"
        self.ledger = Ledger.create(self.root)

    def private(self, path):
        self.assertEqual(path.stat().st_uid, os.geteuid())
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o700 if path.is_dir() else 0o600, path)

    def test_private_modes_cover_live_journals_profiles_and_restored_backup(self):
        previous = os.umask(0o022)
        try:
            profile = Path(connect(self.ledger, "codex", None, 18765, "normal")["profile"])
            # Open the queue without contacting a running agent or service.
            Agent(profile).hook({"hook_event_name": "UserPromptSubmit", "session_id": "test",
                                 "turn_id": "one", "prompt": "临时合成纸样"})
            with closing(sqlite3.connect(profile / "outbox.sqlite3")) as queue:
                queue.execute("UPDATE turns SET staged=staged+1")
                self.private(profile / "outbox.sqlite3-journal")
                Agent(profile)
            export(Memory(self.ledger))
            with self.ledger.transaction(write=True) as db:
                db.execute("UPDATE ledger SET identity=identity")
                for suffix in ("", "-wal", "-shm"):
                    self.private(self.root / ("evernook.sqlite3" + suffix))
                self.assertEqual(Ledger(self.root).identity, self.ledger.identity)
            for path in [self.root, *self.root.rglob("*")]:
                self.private(path)
            snapshot = self.home / "snapshot.enk"
            backup(self.ledger, snapshot, "synthetic-password")
            other = restore(snapshot, self.home / "恢复", "synthetic-password")
            for path in (snapshot, other.root, other.path):
                self.private(path)
            self.assertEqual(Ledger(other.root).identity, self.ledger.identity)
        finally:
            os.umask(previous)

    def test_rejects_open_modes_links_and_non_files_without_repair(self):
        for path, mode in ((self.root, 0o750), (self.ledger.path, 0o644)):
            previous = path.stat().st_mode
            path.chmod(mode)
            with self.assertRaisesRegex(MemoryFailure, "unsafe_runtime_permissions"):
                Ledger(self.root)
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), mode)
            path.chmod(previous)
        link = self.home / "link"
        link.symlink_to(self.root)
        with self.assertRaisesRegex(MemoryFailure, "unsafe_runtime_path"):
            Ledger(link)
        other = self.home / "duplicate"
        os.link(self.ledger.path, other)
        with self.assertRaisesRegex(MemoryFailure, "unsafe_runtime_permissions"):
            Ledger(self.root)
        other.unlink()
        journal = self.root / "evernook.sqlite3-wal"
        os.mkfifo(journal, 0o600)
        with self.assertRaisesRegex(MemoryFailure, "unsafe_runtime_permissions"):
            Ledger(self.root)
        journal.unlink()
        journal.symlink_to(self.home / "absent")
        with self.assertRaisesRegex(MemoryFailure, "unsafe_runtime"):
            Ledger(self.root)

    def test_rejects_extra_mac_acl_even_with_owner_only_mode(self):
        subprocess.run(["/bin/chmod", "+a", "everyone allow read", self.ledger.path], check=True)
        self.private(self.ledger.path)
        with self.assertRaisesRegex(MemoryFailure, "unsafe_runtime_permissions"):
            Ledger(self.root)

    def test_codex_shell_round_trip_and_unsafe_credentials_are_rejected(self):
        folder = Path(connect(self.ledger, "codex", None, 18765, "normal")["profile"])
        hooks = json.loads((folder / "hooks.json").read_bytes())["hooks"]
        item = hooks["UserPromptSubmit"][0]["hooks"][0]
        self.assertNotIn("commandWindows", item)
        payload = {"hook_event_name": "UserPromptSubmit", "session_id": "test", "turn_id": "one",
                   "prompt": "合成纸样 PP-945"}
        result = subprocess.run(["/bin/sh", "-c", item["command"]], input=json.dumps(payload).encode(),
                                cwd=self.home, capture_output=True, timeout=12)
        self.assertEqual(result.returncode, 0, result.stderr[:160])
        self.assertTrue((folder / "outbox.sqlite3").is_file())
        for name in ("outbox.sqlite3", "capture.token", "recall.token", "profile.json"):
            path = folder / name
            path.chmod(0o640)
            with self.assertRaisesRegex(MemoryFailure, "unsafe_runtime_permissions"):
                Agent(folder)
            if name == "recall.token":
                cmd = [sys.executable, "-I", "-B", "-m", "evernook.cli", "mcp", "--token-file", path]
                rejected = subprocess.run(cmd, input=b"", capture_output=True, timeout=12)
                self.assertNotEqual(rejected.returncode, 0)
                self.assertIn(b"unsafe_runtime_permissions", rejected.stderr)
            path.chmod(0o600)
        token = folder / "recall.token"
        saved = folder / "saved"
        token.rename(saved)
        token.symlink_to(saved)
        with self.assertRaisesRegex(MemoryFailure, "unsafe_runtime"):
            Agent(folder)
