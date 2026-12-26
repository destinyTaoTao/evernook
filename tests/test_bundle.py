"""Exercise the portable installer before it can create an environment."""

import hashlib
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
from unittest import TestCase


class BundleTests(TestCase):
    def setUp(self):
        self.home = Path(self.enterContext(TemporaryDirectory()))
        self.bundle = self.home / "本机构建 demo"
        self.target = self.home / "installation"
        self.bundle.mkdir()
        self.installer = self.bundle / "install.py"
        windows = Path(__file__).resolve().parents[1] / "examples" / "windows"
        shutil.copyfile(windows / "install.py", self.installer)
        for name in ("Install.cmd", "templates/Open-EverNook.cmd", "Guide.txt", "requirements.txt", "LICENSE",
                     "dsh-recall.yml", "evernook-0.0.1-py3-none-any.whl", "wheels/sample-1-py3-none-any.whl",
                     "examples/dsh_trial.py", "examples/dsh_trial_guard.mjs", "examples/Open-Trial.cmd",
                     "examples/trial_daily.py", "examples/Open-Daily.cmd",
                     "examples/Open-Watch.cmd", "examples/Review-Inbox.cmd", "examples/Capture-Session.cmd",
                     "examples/models.example.json", "docs/hosts.md", "docs/trial.md"):
            path = self.bundle / name
            path.parent.mkdir(exist_ok=True)
            path.write_bytes(b"fixture")
        self.manifest = self.bundle / "SHA256SUMS"
        self.manifest.write_text("".join(
            f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.relative_to(self.bundle).as_posix()}\n"
            for p in sorted(self.bundle.rglob("*")) if p.is_file()), encoding="ascii")

    def check(self, *args, error=None):
        child = subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", self.installer, "--target", self.target, *args],
                               cwd=self.home, capture_output=True, timeout=10)
        self.assertEqual(child.returncode, 1 if error else 0, child.stderr[:240])
        if error:
            self.assertIn(error.encode(), child.stderr)

    def test_hash_verification_precedes_install_and_covers_dependencies_and_launcher(self):
        self.check("--verify")
        self.assertFalse(self.target.exists())
        for name in ("wheels/sample-1-py3-none-any.whl", "templates/Open-EverNook.cmd",
                     "examples/Open-Daily.cmd", "examples/trial_daily.py",
                     "examples/dsh_trial_guard.mjs", "evernook-0.0.1-py3-none-any.whl"):
            item = self.bundle / name
            item.write_bytes(b"changed")
            self.check(error="checksum_mismatch")
            self.assertFalse(self.target.exists())
            item.write_bytes(b"fixture")
        extra = self.bundle / "wheels/extra-1-py3-none-any.whl"
        extra.write_bytes(b"unexpected")
        self.check(error="unexpected_file")
        self.assertFalse(self.target.exists())

    def test_manifest_rejects_parent_paths_and_never_overwrites_an_existing_installation(self):
        self.target.mkdir()
        keep = self.target / "keep.txt"
        keep.write_bytes(b"existing")
        self.check(error="target_exists")
        self.assertEqual([p.name for p in self.target.iterdir()], ["keep.txt"])
        self.assertEqual(keep.read_bytes(), b"existing")
        self.manifest.write_text("0" * 64 + "  ../outside\n", encoding="ascii")
        self.check("--verify", error="invalid_manifest")

    def test_incomplete_examples_and_unsafe_target_are_rejected_before_creating_anything(self):
        self.target = self.bundle / "installed"
        self.check(error="choose_a_separate_directory")
        self.assertFalse(self.target.exists())
        checkout = self.home / "source"
        (checkout / ".git").mkdir(parents=True)
        self.target = checkout / "app"
        self.check(error="choose_a_separate_directory")
        self.assertFalse(self.target.exists())
        (self.bundle / "examples/dsh_trial_guard.mjs").unlink()
        lines = self.manifest.read_text(encoding="ascii").splitlines(keepends=True)
        self.manifest.write_text("".join(s for s in lines if "dsh_trial_guard" not in s), encoding="ascii")
        self.check("--verify", error="incomplete_bundle")

    def test_missing_daily_entry_is_rejected_even_when_absent_from_manifest(self):
        (self.bundle / "examples/trial_daily.py").unlink()
        lines = self.manifest.read_text(encoding="ascii").splitlines(keepends=True)
        self.manifest.write_text("".join(s for s in lines if "trial_daily.py" not in s), encoding="ascii")
        self.check("--verify", error="incomplete_bundle")
