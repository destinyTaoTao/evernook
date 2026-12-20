"""Windows NTFS regression coverage when loading an existing desktop profile."""

import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from unittest import TestCase, skipUnless

from evernook import Ledger, MemoryFailure
from evernook.agent_capture import Agent
from evernook.connections import connect
from evernook.platform.paths import provision_private_directory
from evernook.platform.windows_acl import current_user_sid, verify_dacl


@skipUnless(sys.platform == "win32", "requires native Windows ACLs")
class WindowsStorageTests(TestCase):
    def test_private_directory_is_created_atomically_with_protected_owner_dacl(self):
        home = Path(self.enterContext(TemporaryDirectory()))
        target = home / "合成 私有目录"
        provision_private_directory(target)
        sid = current_user_sid()
        verify_dacl(target, sid, protected=True)
        child = target / "child.txt"
        child.write_text("ok", encoding="utf-8")
        verify_dacl(child, sid, protected=False)
        with self.assertRaises(FileExistsError):
            provision_private_directory(target)

    def test_extra_ace_on_directory_database_or_pairing_is_rejected_without_repair(self):
        home = Path(self.enterContext(TemporaryDirectory()))
        ledger = Ledger.create(home / "合成 账本")
        profile = Path(connect(ledger, "generic", None, 18765, "off")["profile"])
        self.assertEqual(Agent(profile).capture, "off")
        acl = Path(os.environ["SystemRoot"]) / "System32/icacls.exe"
        for path, load, folder in ((profile / "recall.token", Agent, profile),
                                   (ledger.path, Ledger, ledger.root), (ledger.root, Ledger, ledger.root)):
            with self.subTest(name=path.name):
                # Add a read-only Local System ACE only on this synthetic object.
                subprocess.run([acl, path, "/grant", "*S-1-5-18:R"], check=True, capture_output=True)
                before = subprocess.check_output([acl, path])
                with self.assertRaisesRegex(MemoryFailure, "unsafe_runtime_permissions"):
                    load(folder)
                self.assertEqual(subprocess.check_output([acl, path]), before)
