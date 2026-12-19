"""A local round-trip with a synthetic file. No GitHub access or signing identity."""

import hashlib
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from unittest import TestCase


class TransferTests(TestCase):
    def test_opt_in_receiver_requires_the_matching_key_digest_and_fresh_target(self):
        home = Path(self.enterContext(TemporaryDirectory()))
        script = Path(__file__).resolve().parents[1] / "scripts/dmg_transfer.py"

        def run(*args, success=True):
            result = subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", script, *args], cwd=home,
                                    capture_output=True, timeout=15, encoding="utf-8")
            self.assertEqual(result.returncode == 0, success, result.stderr[:200])
            return result.stdout.strip()

        box = home / "recipient"
        public = run("prepare", box)
        self.assertEqual(len(bytes.fromhex(public)), 32)
        run("prepare", box, success=False)
        other = home / "other"
        run("prepare", other)
        content = "合成样包 ".encode() * 256
        original = home / "fixture.dmg"
        original.write_bytes(content)
        expected = hashlib.sha256(content).hexdigest()
        sealed = home / "fixture.dmg.sealed"
        run("seal", original, "invalid", success=False)
        self.assertFalse(sealed.exists())
        self.assertEqual(run("seal", original, public), expected)
        self.assertNotIn(content[:64], sealed.read_bytes())
        target = home / "本地 结果.dmg"
        run("receive", other, sealed, expected, target, success=False)
        run("receive", box, sealed, "0" * 64, target, success=False)
        encrypted = sealed.read_bytes()
        sealed.write_bytes(encrypted[:-1])
        run("receive", box, sealed, expected, target, success=False)
        self.assertFalse(target.exists())
        sealed.write_bytes(encrypted)
        self.assertEqual(run("receive", box, sealed, expected, target), expected)
        self.assertEqual(target.read_bytes(), content)
        target.write_bytes(b"keep")
        run("receive", box, sealed, expected, target, success=False)
        self.assertEqual(target.read_bytes(), b"keep")
