from contextlib import redirect_stdout
from io import StringIO
import json
import os
from pathlib import Path
from subprocess import CompletedProcess, TimeoutExpired
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

from scripts import eval_profile_use as runner
from scripts import smoke_profile_recall as native


class ProfileUseTest(TestCase):
    def test_native_probes_are_opt_in_and_case_names_repeat_attempts(self):
        self.assertEqual(native.probe_plan(paired=False, cases=None), [(probe, 1) for probe in runner.PROBES])
        paired = native.probe_plan(paired=True, cases=None)
        self.assertEqual([probe for probe, _ in paired], list(runner.PAIRED_PROBES))
        self.assertEqual([repeats for _, repeats in paired], [3, 1, 1, 3, 1])

        cases = [
            "requested_expansion", "requested_expansion", "requested_expansion",
            "atomic_reworded", "atomic_reworded", "atomic_reworded",
            "requested_two_and_invite", "requested_two_and_invite", "implicit",
        ]
        plan = native.probe_plan(paired=False, cases=cases)
        self.assertEqual([(probe.name, attempts) for probe, attempts in plan], [
            ("implicit", 1), ("requested_expansion", 3), ("atomic_reworded", 3), ("requested_two_and_invite", 2),
        ])
        self.assertEqual(native.probe_plan(paired=True, cases=["implicit", "implicit"]), [(runner.PROBES[0], 4)])
        additional_cases = [
            "distinct_sample_and_seal", "reading_copy_and_change", "distinct_sample_and_seal",
            "proof_and_envelope_checks", "proof_and_envelope_checks",
        ]
        additional_plan = native.probe_plan(paired=False, cases=additional_cases)
        self.assertEqual([(probe.name, attempts) for probe, attempts in additional_plan], [
            ("proof_and_envelope_checks", 2), ("distinct_sample_and_seal", 2), ("reading_copy_and_change", 1),
        ])

    def test_native_manifest_records_scoring_for_selected_expansion_cases(self):
        for case in ("implicit", "requested_expansion", "atomic_reworded", "requested_two_and_invite"):
            plan = native.probe_plan(paired=False, cases=[case])
            with self.subTest(case), patch.object(runner, "dsh_info", return_value={}):
                scoring = native.manifest(Path("bin.js"), guard=native.GUARD,
                                          preflight_only=True, plan=plan)["scoring"]
                self.assertEqual({key: scoring[key] for key in runner.SCORING}, runner.SCORING)
                if case == "implicit":
                    self.assertEqual(scoring, runner.SCORING)
                else:
                    self.assertCountEqual(scoring["expansion"], ["scope", "independent_points", "closing", "recall"])

    def test_invalid_native_events_keep_the_next_case_and_drop_untrusted_payload(self):
        final = {"type": "final", "sessionId": "fixture", "reason": {"kind": "completed"}, "text": "收到。"}
        observed = {"sessionId": "fixture", "guard": True, "guard_prompt": True,
                    "registered": [], "declared": [], "ready": True}
        setup = CompletedProcess([], 0, json.dumps(final).encode(),
                                 native.OBSERVATION + json.dumps(observed).encode())
        tools = sorted(native.TOOLS)
        followup = CompletedProcess([], 0, setup.stdout, native.OBSERVATION + json.dumps({
            **observed, "registered": tools, "declared": tools,
        }).encode())
        malformed = CompletedProcess([], 0, b'{"raw": "sensitive-fixture"', b"")
        incomplete = CompletedProcess([], 0, setup.stdout, native.OBSERVATION + b'{"raw":"sensitive-fixture"}')
        plan = [(probe, 1) for probe in runner.PROBES[:2]]
        for label, bad in (("malformed stdout", malformed), ("incomplete observation", incomplete)):
            with self.subTest(label), TemporaryDirectory() as temp, \
                    patch.object(native, "run_process", side_effect=[bad, setup, followup]) as processes, \
                    redirect_stdout(StringIO()) as stdout, self.assertRaisesRegex(RuntimeError, "recorded errors"):
                out = StringIO()
                native.run(Path(temp) / "bin.js", Path(temp), out, guard_path=native.GUARD,
                           preflight_only=True, plan=plan)
            self.assertEqual(processes.call_count, 3)
            self.assertNotIn("sensitive-fixture", out.getvalue() + stdout.getvalue())
            rows = [json.loads(line) for line in out.getvalue().splitlines()]
            samples = [row for row in rows if row["type"] == "sample"]
            self.assertEqual([row["case"] for row in samples], ["implicit", "topic_switch"])
            self.assertEqual(samples[0]["error"], "Invalid dsh protocol event for implicit/setup")
            self.assertEqual(samples[1]["answer"], final["text"])

    def test_native_timeout_preserves_complete_events_and_keeps_the_next_case(self):
        final = {"type": "final", "sessionId": "fixture", "reason": {"kind": "completed"}, "text": "收到。"}
        observed = {"sessionId": "fixture", "guard": True, "guard_prompt": True,
                    "registered": [], "declared": [], "ready": True}
        tools = sorted(native.TOOLS)
        recall_observed = {**observed, "registered": tools, "declared": tools}
        setup = CompletedProcess([], 0, json.dumps(final).encode(),
                                 native.OBSERVATION + json.dumps(observed).encode())
        observation = native.OBSERVATION + json.dumps(recall_observed).encode()
        followup = CompletedProcess([], 0, setup.stdout, observation)
        call = {"type": "tool_call", "callId": "fixture-call", "tool": "mcp__evernook__recall", "input": {}}
        result = {"type": "tool_result", "callId": "fixture-call", "status": "completed", "result": "fixture"}
        usage = {"inputTokens": 21, "outputTokens": 3}
        status = {"type": "status", "phase": "step_end", "usage": {**usage, "extra": "unprojected-usage"}}
        malformed_call = {"type": "tool_call", "tool": "mcp__evernook__recall", "raw": "invalid-stdout"}
        complete_stdout = b"\n".join(json.dumps(event).encode() for event in (malformed_call, call, result, status)) + b"\n"
        for label, stdout_tail in (
                ("partial JSON", b'{"type":"final","text":"truncated-stdout"'),
                ("missing newline", json.dumps({**final, "text": "truncated-stdout"}).encode())):
            timeout = TimeoutExpired(["node"], 120, output=complete_stdout + stdout_tail,
                                     stderr=native.OBSERVATION + b'{"raw":"invalid-stderr"}\n' + observation
                                     + b"\r\n" + native.OBSERVATION + b'{"raw":"truncated-stderr"')
            with self.subTest(label), TemporaryDirectory() as temp, \
                    patch.object(native, "run_process", side_effect=[setup, timeout, setup, followup]), \
                    patch.object(native, "perf_counter", side_effect=[0, 1, 2, 122.25, 123, 124, 125, 126]), \
                    redirect_stdout(StringIO()) as stdout, self.assertRaisesRegex(RuntimeError, "recorded errors"):
                out = StringIO()
                native.run(Path(temp) / "bin.js", Path(temp), out, guard_path=native.GUARD,
                           preflight_only=True, plan=[(probe, 1) for probe in runner.PROBES[:2]])
            self.assertNotRegex(out.getvalue() + stdout.getvalue(), "truncated-|unprojected-usage|invalid-(stdout|stderr)")
            rows = [json.loads(line) for line in out.getvalue().splitlines()]
            timed_out_turn = [row for row in rows if row["case"] == "implicit" and row.get("phase") == "followup"]
            self.assertEqual(timed_out_turn, [
                {"case": "implicit", "attempt": 1, "phase": "followup", **event} for event in (
                    {"type": "tools_observed", **recall_observed}, call, result, {"type": "step_end", "usage": usage},
                    {"type": "process", "seconds": 120.25, "exit_code": None, "timed_out": True},
                )
            ])
            samples = [row for row in rows if row["type"] == "sample"]
            self.assertEqual([row["case"] for row in samples], ["implicit", "topic_switch"])
            self.assertEqual(samples[0]["error"], "dsh timed out for implicit/followup")
            self.assertEqual(samples[1]["answer"], final["text"])
            self.assertEqual(rows[-2], {"type": "process", "case": "topic_switch", "attempt": 1,
                                        "phase": "followup", "seconds": 1, "exit_code": 0})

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
