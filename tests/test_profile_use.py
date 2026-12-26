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
from scripts import smoke_memory_lifecycle as lifecycle
from scripts import smoke_profile_recall as native
from scripts import smoke_scene_recall as scene


class ProfileUseTest(TestCase):
    def test_scene_receipts_check_all_lookups_independently_of_answer(self):
        places = ["云台8Ab2楼", "山亭cd89门"]
        first = [{"type": "tool_call", "tool": native.RECALL, "callId": "a"},
                 {"type": "tool_result", "callId": "a", "status": "completed", "result": [places[0].lower()]}]
        second = [{**first[0], "callId": "b"}, {**first[1], "callId": "b", "result": places[1]}]
        self.assertEqual(scene.observed_places([], places, ()), (True, []))
        self.assertEqual(scene.observed_places(first, places, (0,)), (True, [[0]]))
        self.assertEqual(scene.observed_places(first + second, places, (1,)), (False, [[0], [1]]))
        self.assertEqual(scene.observed_places(first + second, places, (0, 1)), (True, [[0], [1]]))
        for invalid in ([], first[:1], first[1:], first + first, first + second[:1],
                        [first[0], {**first[1], "status": "failed"}],
                        [{**first[0], "tool": "unknown"}, first[1]]):
            self.assertFalse(scene.observed_places(invalid, places, (0,))[0])
        self.assertFalse(scene.observed_places([first[0], {**first[1], "result": ""}], places, ())[0])

    def test_lifecycle_observation_separates_target_hits_from_earlier_stale_receipts(self):
        cases = {case.name: case for case in lifecycle.CASES}
        self.assertEqual(set(lifecycle.CURRENT_TERMS), cases.keys() - lifecycle.CONTROLS.keys())
        for name, (subject, field) in lifecycle.CURRENT_TERMS.items():
            self.assertIn(subject, cases[name].question)
            self.assertIn(field, cases[name].question)
        case = cases["accepted"]
        for name in ("pending", "rejected", "expired_profile", "expired_proposal"):
            self.assertEqual((cases[name].prefix, cases[name].question), (case.prefix, case.question))
        events = [{"type": "tool_call", "tool": native.RECALL, "callId": "first"},
                  {"type": "tool_result", "callId": "first", "status": "completed", "result": case.forbidden[0]},
                  {"type": "tool_call", "tool": native.RECALL, "callId": "second"},
                  {"type": "tool_result", "callId": "second", "status": "completed", "result": case.target}]
        seen = lifecycle.observe(case, events)
        self.assertTrue(seen["target_present"])
        self.assertTrue(seen["forbidden_present"])
        self.assertEqual([row["target_present"] for row in seen["lookups"]], [False, True])
        self.assertTrue(seen["route_ok"])
        events[2]["tool"] = native.READ_FACT
        self.assertFalse(lifecycle.observe(case, events)["route_ok"])
        events[2]["tool"] = native.RECALL
        events[-1]["status"] = "failed"
        self.assertFalse(lifecycle.observe(case, events)["route_ok"])
        self.assertFalse(lifecycle.observe(case, events)["target_present"])
        self.assertFalse(lifecycle.observe(cases["pending"], [])["route_ok"])
        self.assertTrue(lifecycle.observe(cases["updated"], [])["route_ok"])

    def test_lifecycle_empty_requires_an_explicit_unscoped_receipt(self):
        case = next(c for c in lifecycle.CASES if c.name == "dispute")

        def pair(key, body, **args):
            return [{"type": "tool_call", "callId": key, "tool": native.RECALL, "input": {"query": "示例", **args}},
                    {"type": "tool_result", "callId": key, "status": "completed", "result": body}]

        empty = {"exhausted": True, "empty_reason": "no_visible_results"}
        topic = [{"topic": "其他", "count": 1, "updated_at": "2026-01-01"}]
        invalid = pair("1", '{"exhausted":false,"empty_reason":"invalid_topic"}', topic="无效")
        retry = pair("2", json.dumps(empty))
        for body in (json.dumps(empty), json.dumps(dict(empty, topic_index=topic)),
                     recall_markdown({"truncated": False}, 1024),
                     recall_markdown({"truncated": False, "topic_index": topic}, 1024)):
            with self.subTest(body=body):
                seen = lifecycle.observe(case, invalid + pair("2", body))
                self.assertTrue(seen["empty_confirmed"])
                self.assertEqual([row["recall_status"] for row in seen["lookups"]], ["invalid_topic", "empty"])
        self.assertTrue(lifecycle.observe(case, invalid)["route_ok"])
        self.assertFalse(lifecycle.observe(case, invalid)["empty_confirmed"])
        self.assertFalse(lifecycle.observe(case, pair("1", json.dumps(empty), topic="仅此主题"))["empty_confirmed"])
        for body in ('{}', 'not JSON', json.dumps(dict(empty, exhausted=1)), json.dumps(dict(empty, truncated=True)),
                     json.dumps(dict(empty, evidence=[{"text": "其他内容"}])),
                     json.dumps({"memories": [{"text": json.dumps(empty)}]}),
                     '{"exhausted":false,"empty_reason":"result_limited"}',
                     recall_markdown({"truncated": True}, 1024),
                     recall_markdown({"truncated": False, "evidence": [
                         {"id": "source", "role": "user", "text": "暂无可见结果（exhausted=true）。请报告未知，无需重复查询。"}
                     ]}, 1024)):
            with self.subTest(body=body):
                other = pair("1", body)
                self.assertFalse(lifecycle.observe(case, other)["empty_confirmed"])
                self.assertFalse(lifecycle.observe(case, other + retry)["empty_confirmed"])
        for events in ([], retry[:1], retry[::-1], retry * 2, retry + retry[1:], retry + [{"type": "unexpected_tool"}],
                       [dict(retry[0], input={}), retry[1]], [retry[0], dict(retry[1], error_code="other")],
                       retry + [{"type": "tool_failure"}], [dict(retry[0], tool=native.READ_FACT), retry[1]]):
            with self.subTest(events=events):
                self.assertFalse(lifecycle.observe(case, events)["empty_confirmed"])
        self.assertNotIn("empty_confirmed", lifecycle.observe(next(c for c in lifecycle.CASES if c.name == "updated"), []))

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
        self.assertEqual(observed["profile_summaries"], ["labels"])
        self.assertEqual(observed["profile_sources"], ["decoy"])
        venue = next(case for case in applicability.CASES if case.name == "venue")
        events.append({"type": "tool_result", "status": "completed",
                       "result": applicability.ORIGINALS["venue"] + applicability.ORIGINALS["other"]})
        self.assertEqual(applicability.observe(venue, events)["unrelated_originals"], ["other"])
        self.assertEqual(applicability.observe(direct, events)["unrelated_originals"], ["venue", "other"])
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

    def test_tool_free_probes_require_one_digest_and_authorized_replacements(self):
        session = "fixture-resumed"
        final = {"type": "final", "sessionId": session, "reason": {"kind": "completed"}, "text": "AB-909"}
        observed = {"sessionId": session, "guard": True, "guard_prompt": True, "registered": sorted(native.TOOLS),
                    "declared": [], "ready": True}
        digest = sha256(final["text"].encode()).hexdigest().encode()
        marker = native.RAW_ANSWER_SHA256 + digest + b"\n"

        def probe(extra, access="direct"):
            stderr = native.OBSERVATION + json.dumps(observed).encode() + b"\n" + extra
            process = CompletedProcess([], 0, json.dumps(final).encode() + b"\n", stderr)
            with patch.object(native, "run_process", return_value=process):
                return native.turn(Path("bin.js"), Path("."), Path("patch.json"), {"EVERNOOK_OBSERVER_ACCESS": access},
                                   "fixture", "case", 1, "followup", StringIO(), session=session)

        self.assertEqual(probe(marker)[0], final)
        changed = marker.replace(digest, b"0" * 64)
        with self.assertRaisesRegex(RuntimeError, "unmodified model answer"):
            probe(changed)
        self.assertEqual(probe(changed, "clarify")[0], final)
        for access in ("direct", "number", "clarify"):
            for bad in (b"", marker * 2, marker.replace(digest, b"X" * 64)):
                with self.assertRaisesRegex(RuntimeError, "single model answer"):
                    probe(bad, access)
        literal = b"EVERNOOK_NATIVE_DSML\n"
        pure = b"EVERNOOK_NATIVE_NUMBER_CALL\n"
        self.assertEqual(probe(marker, "number")[0], final)
        self.assertEqual(probe(literal + changed + pure, "number")[0], final)
        for bad in (changed, literal + changed, changed + pure, literal + marker + pure, literal + changed + pure * 2):
            with self.assertRaisesRegex(RuntimeError, "Number fallback"):
                probe(bad, "number")

    @skipUnless(which("node"), "the dsh trial observer requires Node.js")
    def test_number_probe_distinguishes_pure_call_from_quoted_or_mixed_model_output(self):
        probe = r"""
            const { apply } = await import(process.argv[2]);
            const handlers = new Map();
            apply({ on: (name, fn) => handlers.set(name, fn), tools: {
              definitions: () => ["memory_map", "read_fact", "read_topic", "recall"].map(name => ({ name: "mcp__evernook__" + name })),
              checkGuards: () => ({ code: "EVERNOOK_TRIAL_TOOLS" }),
            } });
            const user = text => ({ role: "user", source: { kind: "user" }, content: [{ type: "text", text }] });
            const agent = { session: { id: "fixture" } };
            handlers.get("agent/inbox/claimed")({ agent, message: user("second") });
            const system = { role: "system", content: [{ type: "text", text: "用户明确推迟或取消的事项略去。" }] };
            const options = { sessionId: agent.session.id, messages: [system, user("first"), user("second")], tools: [] };
            for (const text of JSON.parse(process.argv[3])) {
              const stream = handlers.get("llm/stream")(options, async function* () {
                yield { type: "block-end", index: 0, block: { type: "text", text } };
                yield { type: "finish", reason: { kind: "stop" } };
              });
              for await (const chunk of stream) {}
            }
        """
        call = ('\n<｜｜DSML｜｜ calls>\n<｜｜DSML｜｜ invoke name="recall">\n'
                '<｜｜DSML｜｜ parameter name="query" string="true">untrusted-arg</｜｜DSML｜｜ parameter>\n'
                '</｜｜DSML｜｜ invoke>\n</｜｜DSML｜｜ calls>')
        invocation = call.split(" calls>\n")[1].split("</｜｜DSML｜｜ calls>")[0]
        multiple = call.replace(invocation, invocation + invocation.replace("recall", native.RECALL))
        pure = [call, call.replace("recall", native.RECALL).replace("｜", "|"), multiple,
                call.replace("recall", "other"), call.replace("recall", "list_mcp_resources")]
        controls = ["例子" + call, call + "正文", call[:-1], call.replace("｜｜DSML｜｜ parameter", "DSML parameter"),
                    multiple.replace(native.RECALL, "other"), call.replace("recall", ""), call.replace("recall", "a b"),
                    call.replace("recall", "a<b")]
        texts = pure + controls
        env = dict(os.environ, EVERNOOK_OBSERVER_ACCESS="number", EVERNOOK_OBSERVER_OFFLINE="0",
                   EVERNOOK_PRIOR_SHA256=sha256(b"first").hexdigest(), EVERNOOK_QUESTION_SHA256=sha256(b"second").hexdigest())
        result = run(["node", "--input-type=module", "-", native.OBSERVER.as_uri(), json.dumps(texts)],
                     input=probe.encode(), capture_output=True, env=env, timeout=20)
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        self.assertNotIn(b"untrusted-arg", result.stderr)
        outputs = result.stderr.split(native.OBSERVATION)[1:]
        self.assertEqual([b"EVERNOOK_NATIVE_NUMBER_CALL" in output for output in outputs],
                         [True] * len(pure) + [False] * len(controls))

    @skipUnless(which("node"), "the dsh trial observer requires Node.js")
    def test_tool_free_observer_requires_both_real_inputs_and_enforced_denial(self):
        probe = r"""
            const { apply } = await import(process.argv[2]);
            const handlers = new Map();
            const tools = ["memory_map", "read_fact", "read_topic", "recall"].map(name => ({ name: "mcp__evernook__" + name }));
            const agent = { session: { id: "fixture" } };
            const user = text => ({ role: "user", source: { kind: "user" }, content: [{ type: "text", text }] });
            const system = { role: "system", content: [{ type: "text", text: "用户明确推迟或取消的事项略去。" }] };
            let registered = tools, deny = true;
            apply({ on: (name, fn) => handlers.set(name, fn), tools: {
              definitions: () => registered,
              checkGuards: ({ name }) => deny || !name.endsWith("__recall") ? { code: "EVERNOOK_TRIAL_TOOLS" } : undefined,
            } });
            const [a, b] = [user("first"), user("second")];
            handlers.get("agent/inbox/claimed")({ agent, message: b });
            async function check(turns, declared = []) {
              const options = { sessionId: agent.session.id, messages: [system, ...turns], tools: declared };
              try { await handlers.get("llm/stream")(options).next(); }
              catch (e) { if (e.message !== "EVERNOOK_NATIVE_TOOLS_UNAVAILABLE") throw e; }
            }
            await check([a, b]);
            await check([b]);
            await check([b, a]);
            await check([a, user("other")]);
            await check([{ ...a, source: { kind: "plugin" } }, b]);
            await check([a, b], tools);
            deny = false;
            await check([a, b]);
            deny = true;
            registered = [];
            await check([a, b]);
        """
        env = dict(os.environ, EVERNOOK_OBSERVER_ACCESS="direct", EVERNOOK_OBSERVER_OFFLINE="1",
                   EVERNOOK_PRIOR_SHA256=sha256(b"first").hexdigest(), EVERNOOK_QUESTION_SHA256=sha256(b"second").hexdigest())
        result = run(["node", "--input-type=module", "-", native.OBSERVER.as_uri()],
                     input=probe.encode(), capture_output=True, env=env, timeout=20)
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        self.assertEqual([e["ready"] for e in native.tool_observations(result.stderr)], [True] + [False] * 7)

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
        proposal = {"sessionId": session, **first, "stream_attempt": 1, "stage": "raw", "raw_tool_calls": 2,
                    "raw_recall_calls": 2, "raw_completed": True}
        attempt = {"sessionId": session, **first, "stream_attempt": 1, "stage": "attempted", "attempted_tool_calls": 1,
                   "attempted_recall_calls": 1, "first_call_matches": True}

        def proposal_lines(*observations):
            return b"".join(native.HISTORY_PROPOSALS + json.dumps(row).encode() + b"\n" for row in observations)

        def process(stdout, markers, diagnostics=None):
            if diagnostics is None:
                diagnostics = proposal_lines(proposal, attempt)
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
            if not offline:
                diagnostics += proposal_lines(proposal, attempt)
            run_result = process(events, [dispatched, completed], b"EVERNOOK_NATIVE_DSML\n" + diagnostics)
            with patch.object(native, "run_process", return_value=run_result):
                self.assertEqual(observed(out, offline=offline), (actual_final, rows))
            entry = json.loads(out.getvalue().splitlines()[-1])
            self.assertEqual(entry.get("raw_answer_sha256"), expected)
            self.assertIs(entry["raw_dsml"], True)
            self.assertNotIn("untrusted-", out.getvalue())

        out = StringIO()
        run_result = process(events, [dispatched, completed], proposal_lines(proposal, attempt))
        with patch.object(native, "run_process", return_value=run_result):
            self.assertEqual(observed(out), (actual_final, rows))
        telemetry, = json.loads(out.getvalue().splitlines()[-1])["history_proposals"]
        self.assertEqual(telemetry, {**first, "raw_tool_calls": 2, "raw_recall_calls": 2, "raw_completed": True,
                                     "attempted_tool_calls": 1, "attempted_recall_calls": 1,
                                     "first_call_matches": True, "unattempted_recall_calls": 1})

        for label, markers in (
            ("both observations missing", ()),
            ("both observations moved to the answer step", ({**proposal, **second}, {**attempt, **second})),
            ("more attempts than native calls", (proposal, {**attempt, "attempted_tool_calls": 2,
                                                            "attempted_recall_calls": 2})),
            ("wrong recall attempt count", (proposal, {**attempt, "attempted_recall_calls": 0})),
        ):
            out = StringIO()
            run_result = process(events, [dispatched, completed], proposal_lines(*markers))
            with self.subTest(label), patch.object(native, "run_process", return_value=run_result):
                with self.assertRaisesRegex(RuntimeError, "proposal observation"):
                    observed(out)
                logged = [json.loads(line) for line in out.getvalue().splitlines()]
                self.assertIs(logged[-1]["history_proposals_invalid"], True)
                self.assertTrue(any(row.get("type") == "tool_result" and row.get("callId") == call["callId"]
                                    for row in logged))

        for raw, executed, error in (
            ({**proposal, "raw_recall_calls": 1, "tool": "untrusted-tool"}, attempt, "outside the allowlist"),
            (proposal, {**attempt, "first_call_matches": False, "args": "untrusted-args"}, "first recall proposal"),
            (proposal, {**attempt, **second}, "proposal observation"),
            (proposal, {**attempt, "sessionId": "untrusted-session"}, "proposal observation"),
            ({**proposal, "raw_completed": False}, attempt, "proposal observation"),
        ):
            out = StringIO()
            run_result = process(events, [dispatched, completed], proposal_lines(raw, executed))
            with self.subTest(error=error), patch.object(native, "run_process", return_value=run_result), \
                    self.assertRaisesRegex(RuntimeError, error):
                observed(out)
            self.assertNotIn("untrusted-", out.getvalue())

        out = StringIO()
        run_result = process(events, [dispatched, completed], proposal_lines(
            {**proposal, "raw_completed": False, "raw_recall_calls": 1, "tool": "untrusted-tool"},
            {**proposal, "stream_attempt": 2}, {**attempt, "stream_attempt": 2},
        ))
        with patch.object(native, "run_process", return_value=run_result), \
                self.assertRaisesRegex(RuntimeError, "outside the allowlist"):
            observed(out)
        before_retry, after_retry = json.loads(out.getvalue().splitlines()[-1])["history_proposals"]
        self.assertEqual((before_retry["stream_attempt"], before_retry["raw_completed"],
                          before_retry["raw_recall_calls"]), (1, False, 1))
        self.assertNotIn("attempted_tool_calls", before_retry)
        self.assertEqual((after_retry["stream_attempt"], after_retry["first_call_matches"]), (2, True))
        self.assertNotIn("untrusted-", out.getvalue())

        out = StringIO()
        run_result = process(events, [dispatched, completed], proposal_lines(
            {**proposal, "raw_completed": False}, {**proposal, "stream_attempt": 2}, {**attempt, "stream_attempt": 2},
        ))
        with patch.object(native, "run_process", return_value=run_result):
            self.assertEqual(observed(out), (actual_final, rows))
        self.assertNotIn("history_proposals_invalid", json.loads(out.getvalue().splitlines()[-1]))

        denied = "untrusted-extra-call"
        rejected = [{**call, "callId": denied, "input": {"query": "untrusted-query"}},
                    {**receipt, "callId": denied, "status": "error", "result": "untrusted-error",
                     "error": {"code": "EVERNOOK_TRIAL_TOOLS"}}]
        attempts = proposal_lines(proposal, {**attempt, "attempted_tool_calls": 2, "attempted_recall_calls": 2})
        for diagnostics, expected in ((attempts, '"unattempted_recall_calls": 0'),
                                      (b"", '"history_proposals_invalid": true')):
            out = StringIO()
            run_result = process(events[:3] + rejected + events[3:], [dispatched, completed], diagnostics)
            with (self.subTest(diagnostics=bool(diagnostics)),
                  patch.object(native, "run_process", return_value=run_result)):
                with self.assertRaisesRegex(RuntimeError, "EverNook tool call did not complete"):
                    observed(out)
                self.assertIn('"error_code": "EVERNOOK_TRIAL_TOOLS"', out.getvalue())
                self.assertIn(expected, out.getvalue())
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
    def test_current_observer_does_not_stop_on_partial_or_parallel_matches(self):
        probe = r"""
            const { apply } = await import(process.argv[2]);
            const handlers = new Map();
            const recall = "mcp__evernook__recall";
            const tools = ["memory_map", "read_fact", "read_topic", "recall"].map(
              name => ({ name: "mcp__evernook__" + name }));
            let allowed;
            apply({ on: (event, fn) => handlers.set(event, fn), tools: {
              definitions: () => tools,
              checkGuards: ({ name }) => allowed && name === recall ? undefined : { code: "EVERNOOK_TRIAL_TOOLS" },
            } });
            const agent = { session: { id: "test" } };
            for (const [text, count, open] of [
              ["钟山会展的入口在南门", 1, false], ["另一场的入口在南门", 1, true],
              ["钟山会展的时间没定", 1, true], ["钟山会展的入口在南门", 2, true],
            ]) {
              handlers.get("agent/inbox/claimed")({ agent, message: { source: { kind: "user" } } });
              handlers.get("session/event")(agent.session, { type: "assistant/message", data: {
                message: { content: Array(count).fill({ type: "tool-call" }) } } });
              handlers.get("tools/result")({ agent, name: recall, arguments: {} }, { isError: false,
                value: { structuredContent: { current_item: { kind: "user", text } } } });
              allowed = open;
              const stream = handlers.get("llm/stream")({ sessionId: "test", tools: open ? [{ name: recall }] : [],
                messages: [{ role: "system", content: [{ type: "text", text: "用户明确推迟或取消的事项略去。" }] }] },
                async function* () {
                  yield { type: "block-end", block: { type: "text", text: "synthetic reply" } };
                  yield { type: "finish", reason: { kind: "stop" } };
                });
              for await (const chunk of stream) if (chunk.type === "finish") break;
            }
        """
        env = {**os.environ, "EVERNOOK_OBSERVER_ACCESS": "current", "EVERNOOK_OBSERVER_OFFLINE": "1",
               "EVERNOOK_CURRENT_TERMS": json.dumps(["钟山会展", "入口"])}
        result = run(["node", "--input-type=module", "-", native.OBSERVER.as_uri()],
                     input=probe.encode(), capture_output=True, env=env, timeout=20)
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        self.assertEqual([row["ready"] for row in native.tool_observations(result.stderr)], [True] * 4)
        self.assertNotIn(native.RAW_ANSWER_SHA256, result.stderr)
        env.update(EVERNOOK_OBSERVER_OFFLINE="0")
        result = run(["node", "--input-type=module", "-", native.OBSERVER.as_uri()],
                     input=probe.encode(), capture_output=True, env=env, timeout=20)
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        hashes = [line for line in result.stderr.splitlines() if line.startswith(native.RAW_ANSWER_SHA256)]
        self.assertEqual(hashes, [native.RAW_ANSWER_SHA256 + sha256(b"synthetic reply").hexdigest().encode("ascii")])
        self.assertNotIn(b"synthetic reply", result.stderr)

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

    @skipUnless(which("node"), "the dsh trial observer requires Node.js")
    def test_native_history_observer_counts_raw_and_attempted_calls_independently(self):
        probe = r"""
            const { apply } = await import(process.argv[2]);
            const handlers = new Map();
            const recall = "mcp__evernook__recall";
            const first = { type: "tool-call", id: "untrusted-first", name: recall, arguments: '{"query":"first"}' };
            const extra = { ...first, id: "untrusted-extra", arguments: '{"query":"untrusted-arg"}' };
            apply({
              on: (event, fn) => handlers.set(event, [...(handlers.get(event) ?? []), fn]),
              tools: {
                definitions: () => ["memory_map", "read_fact", "read_topic", "recall"].map(name => ({ name: `mcp__evernook__${name}` })),
                checkGuards: ({ name }) => (name === recall ? undefined : { code: "EVERNOOK_TRIAL_TOOLS" }),
              },
            });
            const emit = (event, ...args) => handlers.get(event).forEach(fn => fn(...args));
            const agent = { session: { id: "fixture" } };
            emit("agent/inbox/claimed", { agent, message: { source: { kind: "user" } } });
            const signal = new AbortController().signal;
            const [observe] = handlers.get("llm/stream");
            const options = { sessionId: agent.session.id, tools: [{ name: recall }], signal, messages: [
              { role: "system", content: [{ type: "text", text: "用户明确推迟或取消的事项略去。" }] },
            ] };
            const runModel = async (blocks, kind) => {
              const streamFrames = blocks.map((block, index) => ({ type: "block-end", index, block }));
              streamFrames.push({ type: "finish", reason: { kind } });
              const frames = [];
              for await (const frame of observe(options, async function* () { yield* streamFrames; })) {
                frames.push(frame);
                if (frame.type === "finish") break;
              }
              if (frames.some((frame, index) => frame !== streamFrames[index])) throw new Error("mutated stream");
            };
            const modelStep = async (step, blocks, attempted, kind = "tool-calls", retry) => {
              const position = { turn: 2, step };
              emit("session/event", agent.session, { type: "step/start", data: position });
              await runModel(blocks, retry ? "error" : kind);
              if (retry) await runModel(retry, kind);
              for (const block of attempted) {
                emit("session/event", agent.session, { type: "tool/call", data: { ...position,
                  name: block.name, callId: block.id, arguments: block.arguments } });
              }
              emit("session/event", agent.session, { type: "step/end", data: position });
            };
            await modelStep(1, [first, extra], [first]);
            await modelStep(2, [first, extra], [extra]);
            await modelStep(3, [first, extra], [{ ...first, arguments: extra.arguments }]);
            const unknown = { ...extra, name: "untrusted-tool" };
            await modelStep(4, [unknown, first], [unknown, first], "error");
            await modelStep(5, [unknown], [first], "tool-calls", [first, extra]);
        """
        env = dict(os.environ, EVERNOOK_OBSERVER_ACCESS="history", EVERNOOK_OBSERVER_OFFLINE="0")
        result = run(["node", "--input-type=module", "-", native.OBSERVER.as_uri()],
                     input=probe.encode(), capture_output=True, env=env, timeout=20)
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        self.assertNotIn(b"untrusted-", result.stderr)
        prefix = b"EVERNOOK_NATIVE_HISTORY_PROPOSALS "
        markers = [json.loads(line[len(prefix):]) for line in result.stderr.splitlines() if line.startswith(prefix)]
        raw = [row for row in markers if row["stage"] == "raw"]
        attempted = [row for row in markers if row["stage"] == "attempted"]
        self.assertEqual([(row["step"], row["stream_attempt"], row["raw_tool_calls"], row["raw_recall_calls"],
                           row["raw_completed"]) for row in raw],
                         [(1, 1, 2, 2, True), (2, 1, 2, 2, True), (3, 1, 2, 2, True),
                          (4, 1, 2, 1, False), (5, 1, 1, 0, False), (5, 2, 2, 2, True)])
        self.assertEqual([(row["step"], row["stream_attempt"], row["attempted_tool_calls"], row["attempted_recall_calls"],
                           row["first_call_matches"]) for row in attempted],
                         [(1, 1, 1, 1, True), (2, 1, 1, 1, False), (3, 1, 1, 1, False),
                          (4, 1, 2, 1, False), (5, 2, 1, 1, True)])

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
