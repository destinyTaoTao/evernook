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


@skipUnless(sys.platform == "win32", "requires native Windows ACLs")
class WindowsStorageTests(TestCase):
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
