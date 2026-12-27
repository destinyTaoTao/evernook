// Migrated from tests/test_profile_use.py, class ProfileUseTest.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import { runProbe } from "./run-probe.mjs";

const observer = new URL("../../scripts/dsh_profile_observer.mjs", import.meta.url);
const recall = "mcp__evernook__recall";
const observation = "EVERNOOK_NATIVE_OBSERVATION ";
const rawAnswer = "EVERNOOK_NATIVE_RAW_ANSWER_SHA256 ";
const sha256 = text => createHash("sha256").update(text, "utf8").digest("hex");
const turns = {
  EVERNOOK_PRIOR_SHA256: sha256("first"),
  EVERNOOK_QUESTION_SHA256: sha256("second"),
};

function observe(probe, access, offline, settings = {}, args = []) {
  return runProbe(probe, observer, 20_000, {
    EVERNOOK_OBSERVER_ACCESS: access,
    EVERNOOK_OBSERVER_OFFLINE: offline ? "1" : "0",
    ...settings,
  }, args);
}

function lines(stderr, prefix) {
  return stderr.split(/\r\n|\n|\r/).filter(line => line.startsWith(prefix));
}

function markers(stderr, prefix) {
  return lines(stderr, prefix).map(line => JSON.parse(line.slice(prefix.length)));
}

function readiness(stderr) {
  // The original tool_observations projection required all six fields.
  return markers(stderr, observation).map(row => {
    for (const key of ["sessionId", "guard", "guard_prompt", "registered", "declared", "ready"]) {
      assert(Object.hasOwn(row, key), key);
    }
    return row.ready;
  });
}

test("test_number_probe_distinguishes_pure_call_from_quoted_or_mixed_model_output", () => {
  const call = '\n<｜｜DSML｜｜ calls>\n<｜｜DSML｜｜ invoke name="recall">\n' +
    '<｜｜DSML｜｜ parameter name="query" string="true">untrusted-arg</｜｜DSML｜｜ parameter>\n' +
    '</｜｜DSML｜｜ invoke>\n</｜｜DSML｜｜ calls>';
  const invocation = call.split(" calls>\n")[1].split("</｜｜DSML｜｜ calls>")[0];
  const multiple = call.replaceAll(invocation, invocation + invocation.replaceAll("recall", recall));
  const pure = [
    call, call.replaceAll("recall", recall).replaceAll("｜", "|"), multiple,
    call.replaceAll("recall", "other"), call.replaceAll("recall", "list_mcp_resources"),
  ];
  const controls = [
    "例子" + call, call + "正文", call.slice(0, -1),
    call.replaceAll("｜｜DSML｜｜ parameter", "DSML parameter"),
    multiple.replaceAll(recall, "other"), call.replaceAll("recall", ""),
    call.replaceAll("recall", "a b"), call.replaceAll("recall", "a<b"),
  ];
  const stderr = observe("observer-number", "number", false, turns, [JSON.stringify([...pure, ...controls])]);
  assert(!stderr.includes("untrusted-arg"));
  const outputs = stderr.split(observation).slice(1);
  assert.deepEqual(outputs.map(output => output.includes("EVERNOOK_NATIVE_NUMBER_CALL")),
    [...pure.map(() => true), ...controls.map(() => false)]);
});

test("test_tool_free_observer_requires_both_real_inputs_and_enforced_denial", () => {
  const stderr = observe("observer-direct", "direct", true, turns);
  assert.deepEqual(readiness(stderr), [true, false, false, false, false, false, false, false]);
});

test("test_current_observer_does_not_stop_on_partial_or_parallel_matches", () => {
  const settings = { EVERNOOK_CURRENT_TERMS: JSON.stringify(["钟山会展", "入口"]) };
  const offline = observe("observer-current", "current", true, settings);
  assert.deepEqual(readiness(offline), [true, true, true, true]);
  assert(!offline.includes(rawAnswer));

  const streamed = observe("observer-current", "current", false, settings);
  assert.deepEqual(lines(streamed, rawAnswer), [rawAnswer + sha256("synthetic reply")]);
  assert(!streamed.includes("synthetic reply"));
});

test("test_native_history_observer_correlates_the_authoritative_execution_token", () => {
  const stderr = observe("observer-history-token", "history", false);
  assert(!stderr.includes("untrusted-"));
  const history = markers(stderr, "EVERNOOK_NATIVE_HISTORY ");
  assert.deepEqual(history.map(row => [row.sessionId, row.status]), [
    ["valid", "dispatched"], ["valid", "completed"], ["wrong-token", "dispatched"],
    ["wrong-token", "unmatched_result"], ["early", "invalid_dispatch"], ["unexpected", "invalid_dispatch"],
  ]);
  assert.equal(history[1].result, "fixture history");
  assert.deepEqual(lines(stderr, rawAnswer).map(line => line.slice(rawAnswer.length)),
    [sha256(" untrusted-answer 北厅。\n")]);
});

test("test_native_history_observer_counts_raw_and_attempted_calls_independently", () => {
  const stderr = observe("observer-history-proposals", "history", false);
  assert(!stderr.includes("untrusted-"));
  const proposals = markers(stderr, "EVERNOOK_NATIVE_HISTORY_PROPOSALS ");
  for (const row of proposals) assert(Object.hasOwn(row, "stage"));
  const raw = proposals.filter(row => row.stage === "raw");
  const attempted = proposals.filter(row => row.stage === "attempted");
  assert.deepEqual(raw.map(row => [
    row.step, row.stream_attempt, row.raw_tool_calls, row.raw_recall_calls, row.raw_completed,
  ]), [
    [1, 1, 2, 2, true], [2, 1, 2, 2, true], [3, 1, 2, 2, true],
    [4, 1, 2, 1, false], [5, 1, 1, 0, false], [5, 2, 2, 2, true],
  ]);
  assert.deepEqual(attempted.map(row => [
    row.step, row.stream_attempt, row.attempted_tool_calls, row.attempted_recall_calls, row.first_call_matches,
  ]), [
    [1, 1, 1, 1, true], [2, 1, 1, 1, false], [3, 1, 1, 1, false],
    [4, 1, 2, 1, false], [5, 2, 1, 1, true],
  ]);
});
