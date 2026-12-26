from pathlib import Path
from shutil import which
import subprocess
from unittest import TestCase, skipUnless


class FrontendTest(TestCase):
    @skipUnless(which("node"), "frontend regressions require Node.js")
    def test_observer_and_desktop(self):
        subprocess.run(["node", "--test", Path(__file__).with_name("frontend.test.mjs")],
                       check=True, timeout=30)
