from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase

from evernook import Event, Ledger, MemoryFailure, Privacy
from evernook.backup import backup, restore


class BackupTests(TestCase):
    def test_authenticate_restore_and_repair_clients(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            ledger = Ledger.create(root / "first")
            access = ledger.pair("owner", {"capture", "recall"})
            ledger.init_vault("synthetic-vault-password")
            normal = ledger.capture(access, Event("s", "1", "user", "合成备份记录"))
            protected = ledger.capture(access, Event("s", "2", "user", "synthetic-vault-content", privacy=Privacy.SECRET))
            path = root / "snapshot.enk"
            backup(ledger, path, "synthetic-backup-password")
            self.assertNotIn("合成备份记录".encode(), path.read_bytes())
            with self.assertRaisesRegex(MemoryFailure, "snapshot_exists"):
                backup(ledger, path, "synthetic-backup-password")
            with self.assertRaisesRegex(MemoryFailure, "snapshot_authentication_failed"):
                restore(path, root / "failed", "synthetic-wrong-password")
            self.assertFalse((root / "failed").exists())
            restored = restore(path, root / "second", "synthetic-backup-password")
            with self.assertRaisesRegex(MemoryFailure, "permission_denied"):
                restored.read(access, normal)
            new_host = restored.pair("new", {"recall"})
            self.assertEqual(restored.read(new_host, normal)["text"], "合成备份记录")
            self.assertEqual(restored.reveal(protected, "synthetic-vault-password"), "synthetic-vault-content")
