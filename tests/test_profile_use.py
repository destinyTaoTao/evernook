from contextlib import redirect_stdout
from io import StringIO
import json
import os
from pathlib import Path
from subprocess import CompletedProcess
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

from scripts import eval_profile_use as runner


class ProfileUseTest(TestCase):
    def test_metadata_uses_only_an_isolated_host(self):
        config = (b"- id: agent-default-model\n  config:\n"
                  b"    provider: fixture-provider\n    model: fixture-model\n")
        responses = [CompletedProcess([], 0, b"0.2.2-rc.5\n"), CompletedProcess([], 0, config)]
        with TemporaryDirectory() as outer:
            env = {"PATH": "fixture-path", "DSH_HOME": outer, "USERPROFILE": outer,
                   "DEEPSEEK_API_KEY": "fixture", "OTHER_PROVIDER_TOKEN": "fixture"}
            with patch.dict(os.environ, env, clear=True), \
                    patch("scripts.eval_profile_use.subprocess.run", side_effect=responses) as run:
                details = runner.dsh_info(Path(outer) / "bin.js")

            self.assertEqual(details, {"dsh_version": "0.2.2-rc.5",
                                       "headless_default_model": "fixture-provider/fixture-model"})
            self.assertEqual(run.call_count, 2)
            self.assertEqual(list(Path(outer).iterdir()), [])
            for call in run.call_args_list:
                options = call.kwargs
                cwd = options["cwd"]
                child = options["env"]
                self.assertFalse(cwd.is_relative_to(outer))
                self.assertFalse(cwd.exists())
                self.assertEqual(Path(child["DSH_HOME"]), cwd / "dsh-home")
                self.assertEqual(Path(child["USERPROFILE"]), cwd)
                self.assertEqual(child["PATH"], "fixture-path")
                self.assertNotIn("DEEPSEEK_API_KEY", child)
                self.assertNotIn("OTHER_PROVIDER_TOKEN", child)
                self.assertEqual(options["timeout"], 15)

    def test_budget_failure_keeps_other_offline_arms_and_exits_nonzero(self):
        with TemporaryDirectory() as outer:
            log_path = Path(outer) / "record" / "results.jsonl"
            with patch.object(runner, "mkdtemp", return_value=outer), \
                    patch.object(runner, "size", side_effect=[runner.BUDGET + 1, 2, 1000]), \
                    patch.object(runner, "run_headless") as paid_call, \
                    patch("sys.argv", ["eval_profile_use.py", "--probe", "implicit"]), \
                    redirect_stdout(StringIO()), self.assertRaises(SystemExit) as failed:
                runner.main()
            paid_call.assert_not_called()
            self.assertIsInstance(failed.exception.code, str)
            manifest, *rows = map(json.loads, log_path.read_text(encoding="utf-8").splitlines())
            self.assertFalse(manifest["online"])
            self.assertEqual([row["arm"] for row in rows], ["current", "no_recall", "oracle"])
            self.assertEqual(rows[0]["error"], "context_budget_exceeded")
            self.assertTrue(all("error" not in row and row["answer"] is None for row in rows[1:]))
