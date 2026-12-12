from contextlib import redirect_stdout
from hashlib import sha256
from io import StringIO
import json
import os
from pathlib import Path
from shutil import which
from subprocess import CompletedProcess, TimeoutExpired, run
from tempfile import TemporaryDirectory
from unittest import TestCase, skipUnless
from unittest.mock import patch

from evernook import Ledger
from evernook.prompt import compact_context, fact_markdown, recall_markdown
from evernook.service import Application, Client
from scripts import eval_profile_use as runner
from scripts import smoke_applicability as applicability
from scripts import smoke_profile_recall as native


class ProfileUseTest(TestCase):
    def test_applicability_distinguishes_access_evidence_and_unrelated_profiles(self):
        lookup, direct = applicability.CASES[:2]
        self.assertTrue(applicability.observe(direct, [])["route_ok"])
        self.assertFalse(applicability.observe(lookup, [])["route_ok"])
        events = [{"type": "tool_call", "tool": "mcp__evernook__memory_map"}]
        self.assertFalse(applicability.observe(direct, events)["route_ok"])
        self.assertFalse(applicability.observe(lookup, events)["target_present"])
        events.append({"type": "tool_result", "status": "completed",
                       "result": runner.PROFILE + applicability.PREFERENCES["decoy"][0]})
        observed = applicability.observe(lookup, events)
        self.assertTrue(observed["route_ok"])
        self.assertTrue(observed["target_present"])
        self.assertEqual(observed["unrelated_profiles"], ["decoy"])
        browse_map, browse_topic = applicability.BROWSE
        self.assertTrue(applicability.observe(browse_map, events)["route_ok"])
        self.assertFalse(applicability.observe(browse_topic, events)["route_ok"])

    def test_applicability_pairs_have_a_positive_and_a_no_read_control(self):
        cases = applicability.CASES
        self.assertEqual(len({c.name for c in cases}), 14)
        self.assertEqual([c.route == "lookup" for c in cases], [True, False] * 7)
        self.assertEqual([c.name for c in cases if c.route == "lookup" and not c.target], ["missing"])
        for case in cases:
            if case.target:
                self.assertIn(case.target, applicability.ORIGINALS.keys() | applicability.PREFERENCES.keys())

    def test_history_case_recalls_current_key_then_reads_the_previous_quote(self):
        query = "木棉排练集合点"
        prior, current = applicability.HISTORY_VERSIONS
        with TemporaryDirectory() as outer:
            app = Application(Ledger.create(Path(outer) / "memory"))
            with runner.running_port(app) as port:
                applicability.seed(app, port)
                reader = Client(port, app.ledger.pair("history-test", {"recall"}))
                self.assertFalse(reader.call("context", query=query)["memories"])
                fact_key, prior_source = applicability.seed_history(app, port)
                bundle = reader.call("context", query=query, matched_profiles=True)
                fact, = bundle["memories"]
                self.assertEqual(fact["text"], current["text"])
                self.assertEqual(fact["action"], "change")
                self.assertEqual(fact["fact_key"], fact_key)
                args = {"slot": fact["fact_key"], "previous": True, "include_quotes": True}
                result = reader.call("read_fact", **args)
                self.assertEqual(result["fact"]["text"], prior["text"])
                quote, = result["quotes"]
                self.assertEqual((quote["id"], quote["role"], quote["text"]),
                                 (prior_source, "user", prior["original"]))

        recall_call = {"type": "tool_call", "tool": "mcp__evernook__recall", "callId": "lookup",
                       "input": {"query": query}}
        read_call = {"type": "tool_call", "tool": "mcp__evernook__read_fact", "callId": "read", "input": args}
        recall_result = {"type": "tool_result", "callId": "lookup", "status": "completed"}
        read_result = {"type": "tool_result", "callId": "read", "status": "completed",
                       "result": fact_markdown(result, 8192)}
        failed_lookup = [
            {**recall_call, "callId": "invalid"},
            {**recall_result, "callId": "invalid", "result": '{"empty_reason": "invalid_topic"}'},
        ]
        for rendered in (json.dumps(compact_context(bundle), ensure_ascii=False), recall_markdown(bundle, 8192)):
            lookup_receipt = {**recall_result, "result": rendered}
            events = [recall_call, lookup_receipt, read_call, read_result]
            observed = applicability.observe_history(events, fact_key, prior_source)
            self.assertEqual(observed, {
                "tools": ["mcp__evernook__recall", "mcp__evernook__read_fact"],
                "expected_fact_key": fact_key, "lookup_receipt_has_key": True, "fact_key": fact_key,
                "previous": True, "include_quotes": True, "old_quote_present": True, "route_ok": True,
            })
            self.assertTrue(applicability.observe_history(failed_lookup + events, fact_key, prior_source)["route_ok"])
            host_call = {**read_call, "origin": "host"}
            host_result = {**read_result, "origin": "host"}
            host_events = [recall_call, lookup_receipt, host_call, host_result]
            self.assertTrue(applicability.observe_history(host_events, fact_key, prior_source,
                                                          require_host=True)["route_ok"])
            for invalid_host_events in ([recall_call, lookup_receipt, read_call, host_result],
                                        [recall_call, lookup_receipt, host_call, read_result],
                                        failed_lookup + host_events):
                self.assertFalse(applicability.observe_history(invalid_host_events, fact_key, prior_source,
                                                               require_host=True)["route_ok"])
            wrong_key = "fact:" + "0" * 32
            for failure in (
                [recall_call, {**lookup_receipt, "result": rendered.replace(fact_key, wrong_key)},
                 read_call, read_result],
                [recall_call, read_call, lookup_receipt, read_result],
                [recall_call, lookup_receipt, {**read_call, "input": {**args, "slot": wrong_key}}, read_result],
                [recall_call, lookup_receipt, {**read_call, "input": {**args, "include_quotes": False}}, read_result],
                [recall_call, lookup_receipt, {**read_call, "input": {**args, "previous": False}}, read_result],
                [recall_call, lookup_receipt, read_call, {**read_result, "result": prior["text"] + prior["original"]}],
            ):
                self.assertFalse(applicability.observe_history(failure, fact_key, prior_source)["route_ok"])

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

    def test_native_tool_diagnostics_correlate_by_step_and_keep_successful_event_shape(self):
        call = {"type": "tool_call", "callId": "known-call", "tool": "mcp__evernook__recall", "input": {}}
        result = {"type": "tool_result", "callId": "known-call", "status": "completed", "result": "fixture"}
        events = [
            {"type": "status", "phase": "step_start", "step": 1},
            {**call, "callId": "untrusted-short-id", "tool": "recall", "input": "untrusted-input"},
            call,
            {**call, "callId": "untrusted-shared-id", "tool": "mcp__evernook__untrusted-name"},
            result,
            {**result, "callId": "untrusted-short-id", "status": "error", "result": "untrusted-result",
             "error": {"name": "untrusted-error", "code": "EVERNOOK_TRIAL_TOOLS"}},
            {"type": "status", "phase": "step_end", "step": 1},
            {"type": "status", "phase": "step_start", "step": 2},
            {**result, "callId": "untrusted-shared-id", "status": "error", "error": {"code": "UNKNOWN_TOOL"}},
            {**call, "callId": "untrusted-shared-id", "tool": "untrusted-name"},
            {**call, "callId": "untrusted-structured-id", "tool": ["untrusted-tool"]},
            {**result, "callId": "untrusted-structured-id", "status": {"untrusted-status": "untrusted-value"},
             "error": {"code": ["untrusted-code"], "message": "untrusted-message"}},
        ]
        stdout = b"\n".join(json.dumps(event).encode() for event in events)
        rows = list(native.dsh_events(stdout))
        self.assertEqual(rows, [
            {"type": "unexpected_tool", "step": 1, "call_index": 1, "tool_shape": "short_name",
             "tool": "recall", "status": "error", "error_code": "EVERNOOK_TRIAL_TOOLS"},
            call,
            {"type": "unexpected_tool", "step": 1, "call_index": 3, "tool_shape": "evernook_prefix",
             "status": "missing_result"},
            result,
            {"type": "step_end", "usage": {}},
            {"type": "unexpected_tool", "step": 2, "call_index": 4, "tool_shape": "other", "status": "error",
             "error_code": "UNKNOWN_TOOL", "result_order": "before_call"},
            {"type": "unexpected_tool", "step": 2, "call_index": 5, "tool_shape": "other",
             "status": "unknown_status", "error_code": "other"},
        ])
        self.assertNotIn("untrusted-", json.dumps(rows))

    def test_native_failed_calls_log_safe_details_and_fail_even_after_completed_final(self):
        final = {"type": "final", "sessionId": "fixture", "reason": {"kind": "completed"}, "text": "收到。"}
        observed = {"sessionId": "fixture", "guard": True, "guard_prompt": True,
                    "registered": [], "declared": [], "ready": True}
        call = {"type": "tool_call", "callId": "untrusted-id", "tool": "mcp__evernook__recall",
                "input": {"query": "untrusted-query"}}
        result = {"type": "tool_result", "callId": "untrusted-id", "status": "error",
                  "result": "untrusted-result", "error": {"code": "ABORTED", "message": "untrusted-error"}}
        for events, kind, status, error, failure in (
            ([{**call, "tool": "untrusted-tool"}, {**result, "status": "completed", "error": None}],
             "unexpected_tool", "completed", None, "Tool outside the allowlist attempted"),
            ([call, result], "tool_failure", "error", "ABORTED", "EverNook tool call did not complete"),
            ([call], "tool_failure", "missing_result", None, "EverNook tool call did not complete"),
            ([{**result, "status": "completed", "error": None}, call], "tool_failure", "completed", None,
             "EverNook tool call did not complete"),
        ):
            out = StringIO()
            stdout = b"\n".join(json.dumps(event).encode() for event in [*events, final])
            process = CompletedProcess([], 0, stdout, native.OBSERVATION + json.dumps(observed).encode())
            with self.subTest(kind=kind, status=status), patch.object(native, "run_process", return_value=process), \
                    self.assertRaisesRegex(RuntimeError, failure):
                native.turn(Path("bin.js"), Path("."), Path("patch.json"), {}, "fixture", "case", 1, "followup", out)
            diagnostic, = [row for row in map(json.loads, out.getvalue().splitlines()) if row["type"] == kind]
            self.assertEqual(diagnostic["status"], status)
            self.assertEqual(diagnostic.get("error_code"), error)
            self.assertEqual(diagnostic["call_index"], 1)
            self.assertNotIn("untrusted-", out.getvalue())

    def test_native_history_places_only_the_confirmed_host_execution_between_steps(self):
        session = "history-fixture"
        key = "fact:" + "a" * 32
        args = {"slot": key, "previous": True, "include_quotes": True}
        call_id = "evernook-history-01234567-0123-4567-89ab-0123456789ab"
        call = {"type": "tool_call", "callId": "lookup", "tool": native.RECALL, "input": {"query": "fixture"}}
        receipt = {"type": "tool_result", "callId": "lookup", "status": "completed", "result": key}
        final = {"type": "final", "sessionId": session, "reason": {"kind": "completed"}, "text": "以前在北厅。"}
        first = {"turn": 2, "step": 1}
        second = {"turn": 2, "step": 2}
        opened = {"type": "status", "phase": "step_start"}
        ended = {"type": "status", "phase": "step_end"}
        events = [{**opened, **first}, call, receipt, {**ended, **first}, {**opened, **second},
                  {**ended, **second}, final]
        dispatched = {"sessionId": session, "status": "dispatched", "after": first}
        completed = {**dispatched, "status": "completed", "callId": call_id, "lookupId": "lookup",
                     "input": args, "result": "历史原话"}
        observation = {"sessionId": session, "guard": True, "guard_prompt": True,
                       "registered": sorted(native.TOOLS), "declared": [], "ready": True}

        def process(stdout, markers, diagnostics=b""):
            return CompletedProcess([], 0, b"\n".join(json.dumps(row).encode() for row in stdout) + b"\n",
                                    b"\n".join([native.OBSERVATION + json.dumps(observation).encode(), *(
                                        native.HISTORY_OBSERVATION + json.dumps(marker).encode() for marker in markers
                                    )]) + b"\n" + diagnostics)

        def observed(out, *, offline=False):
            env = {"EVERNOOK_OBSERVER_ACCESS": "history", "EVERNOOK_OBSERVER_OFFLINE": str(int(offline))}
            return native.turn(Path("bin.js"), Path("."), Path("patch.json"), env,
                               "fixture", "case", 1, "followup", out, session=session)

        with patch.object(native, "run_process", return_value=process(events, [dispatched, completed])):
            actual_final, rows = observed(StringIO())
        host_rows = [{"type": "tool_call", "origin": "host", "tool": native.READ_FACT, "callId": call_id, "input": args},
                     {"type": "tool_result", "origin": "host", "callId": call_id, "status": "completed",
                      "result": completed["result"]}]
        edge = {"type": "step_end", "usage": {}}
        self.assertEqual((actual_final, rows), (final, [call, receipt, edge, *host_rows, edge, final]))

        digest = sha256(final["text"].encode("utf-8")).hexdigest()
        marker = native.RAW_ANSWER_SHA256 + digest.encode("ascii") + b"\n"
        for diagnostics, offline, expected in (
            (b"", False, None), (marker, False, digest), (marker, True, None),
            (native.RAW_ANSWER_SHA256 + b"untrusted-diagnostic\n", False, None), (marker * 2, False, None),
        ):
            out = StringIO()
            run_result = process(events, [dispatched, completed], b"EVERNOOK_NATIVE_DSML\n" + diagnostics)
            with patch.object(native, "run_process", return_value=run_result):
                self.assertEqual(observed(out, offline=offline), (actual_final, rows))
            entry = json.loads(out.getvalue().splitlines()[-1])
            self.assertEqual(entry.get("raw_answer_sha256"), expected)
            self.assertIs(entry["raw_dsml"], True)
            self.assertNotIn("untrusted-", out.getvalue())

        unknown = {"callId": "untrusted-id", "input": {"extra": "untrusted-arg"}, "result": "untrusted-result"}
        failures = (
            (events, [], "missing_dispatch"),
            (events, [dispatched], "missing_result"),
            (events, [dispatched, {**completed, **unknown, "status": "error"}], "error"),
            (events, [completed, dispatched], "invalid_order"),
            (events, [dispatched, {**completed, **unknown}], "invalid_marker"),
            (events, [dispatched, {**completed, "input": {**args, **unknown["input"]}}], "invalid_marker"),
            (events, [dispatched, {**completed, "sessionId": "untrusted-session"}], "invalid_marker"),
            (events, [dispatched, {**completed, "lookupId": "untrusted-lookup"}], "unmatched_lookup"),
            ([*events[:-2], final], [dispatched, completed], "invalid_step_boundary"),
            ([*events[:-2], {**host_rows[0], **unknown}, {**host_rows[1], **unknown}, *events[-2:]],
             [], "missing_dispatch"),
        )
        for stdout, markers, status in failures:
            out = StringIO()
            with self.subTest(status=status), patch.object(native, "run_process", return_value=process(stdout, markers)), \
                    self.assertRaises(RuntimeError):
                observed(out)
            diagnostic, = [row for row in map(json.loads, out.getvalue().splitlines()) if row.get("origin") == "host"]
            self.assertEqual((diagnostic["type"], diagnostic["status"]), ("tool_failure", status))
            self.assertNotIn("untrusted-", out.getvalue())

        partial = process(events[:4], [dispatched])
        timeout = TimeoutExpired(["node"], 120, output=partial.stdout, stderr=partial.stderr
                                 + native.HISTORY_OBSERVATION + b'{"result": "untrusted-partial"')
        out = StringIO()
        with patch.object(native, "run_process", side_effect=timeout), self.assertRaisesRegex(RuntimeError, "timed out"):
            observed(out)
        self.assertIn('"status": "missing_result"', out.getvalue())
        self.assertNotIn("untrusted-", out.getvalue())

    @skipUnless(which("node"), "the dsh trial observer requires Node.js")
    def test_native_history_observer_correlates_the_authoritative_execution_token(self):
        probe = r"""
            const { apply } = await import(process.argv[2]);
            const handlers = new Map();
            const recall = "mcp__evernook__recall";
            const fact = "mcp__evernook__read_fact";
            apply({
              on: (event, fn) => handlers.set(event, [...(handlers.get(event) ?? []), fn]),
              tools: {
                definitions: () => ["memory_map", "read_fact", "read_topic", "recall"].map(name => ({ name: `mcp__evernook__${name}` })),
                checkGuards: () => ({ code: "EVERNOOK_TRIAL_TOOLS" }),
              },
            });
            const emit = (event, ...args) => handlers.get(event).forEach(fn => fn(...args));
            const key = "fact:" + "a".repeat(32);
            const signal = new AbortController().signal;
            const callId = "evernook-history-01234567-0123-4567-89ab-0123456789ab";
            const receipt = { isError: false, content: [{ type: "text", text: "fixture history" }] };
            const begin = id => {
              const agent = { session: { id } };
              const position = { turn: 2, step: 1 };
              const step = (phase) => emit("session/event", agent.session, { type: `step/${phase}`, data: position });
              emit("agent/inbox/claimed", { agent, message: { source: { kind: "user" } } });
              step("start");
              emit("session/event", agent.session, { type: "tool/call", data: { ...position, name: recall, callId: "lookup" } });
              emit("tools/result", { agent, name: recall, callId: "lookup", signal, arguments: {} },
                { isError: false, value: { structuredContent: { fact_keys: [key] } } });
              const exec = { agent, callId, rootCallId: callId, name: fact, token: Symbol(), signal,
                arguments: { slot: key, previous: true, include_quotes: true } };
              return [step, exec];
            };
            const [step, exec] = begin("valid");
            step("end");
            emit("tools/execute", exec, () => {});
            emit("tools/result", exec, receipt);
            const [finish, other] = begin("wrong-token");
            finish("end");
            emit("tools/execute", other, () => {});
            emit("tools/result", { ...other, token: Symbol() },
              { ...receipt, content: [{ type: "text", text: "untrusted-result" }] });
            const [, early] = begin("early");
            emit("tools/execute", early, () => {});
            const [end, unexpected] = begin("unexpected");
            end("end");
            emit("tools/execute", { ...unexpected, name: "untrusted-tool" }, () => {});
            const [observe] = handlers.get("llm/stream");
            const options = { sessionId: "valid", tools: [], signal, messages: [
              { role: "system", content: [{ type: "text", text: "用户明确推迟或取消的事项略去。" }] },
              { role: "user", source: { kind: "evernook-history", form: "recall", callId }, content: receipt.content },
            ] };
            const stream = async (blocks, kind = "stop") => {
              const output = observe(options, async function* () {
                for (const [index, block] of blocks.entries()) yield { type: "block-end", index, block };
                yield { type: "finish", reason: { kind } };
              });
              for await (const chunk of output) if (chunk.type === "finish") break;
            };
            const answer = { type: "text", text: " untrusted-answer 北厅。\n" };
            await stream([{ type: "reasoning", text: "untrusted-reasoning" }, answer]);
            await stream([answer, answer]);
            await stream([answer, { type: "tool-call" }]);
            await stream([answer], "error");
        """
        env = {**os.environ, "EVERNOOK_OBSERVER_ACCESS": "history", "EVERNOOK_OBSERVER_OFFLINE": "0"}
        result = run(["node", "--input-type=module", "-", native.OBSERVER.as_uri()],
                     input=probe.encode(), capture_output=True, env=env, timeout=20)
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        self.assertNotIn(b"untrusted-", result.stderr)
        lines = result.stderr.splitlines()
        markers = [json.loads(line[len(native.HISTORY_OBSERVATION):]) for line in lines
                   if line.startswith(native.HISTORY_OBSERVATION)]
        self.assertEqual([(marker["sessionId"], marker["status"]) for marker in markers], [
            ("valid", "dispatched"), ("valid", "completed"), ("wrong-token", "dispatched"),
            ("wrong-token", "unmatched_result"), ("early", "invalid_dispatch"), ("unexpected", "invalid_dispatch"),
        ])
        self.assertEqual(markers[1]["result"], "fixture history")
        hashes = [line[len(native.RAW_ANSWER_SHA256):] for line in lines if line.startswith(native.RAW_ANSWER_SHA256)]
        self.assertEqual(hashes, [sha256(" untrusted-answer 北厅。\n".encode("utf-8")).hexdigest().encode("ascii")])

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
