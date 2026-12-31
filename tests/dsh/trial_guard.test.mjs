// Migrated from tests/test_trial_launcher.py, class TrialLauncherTests.
import assert from "node:assert/strict";
import test from "node:test";
import { apply } from "../../examples/dsh_trial_guard.mjs";
import { runProbe } from "./run-probe.mjs";

const guard = new URL("../../examples/dsh_trial_guard.mjs", import.meta.url);

test("test_guard_limits_tools_and_repairs_only_an_exhausted_current_turn", () => {
  runProbe("guard-access", guard, 10_000);
});

test("test_host_reads_one_authorized_version_before_the_next_model_step", () => {
  runProbe("guard-history", guard, 10_000);
});

test("empty historical or slim recalls keep current lookups open and isolate queryId by as_of and detail", () => {
  const recall = "mcp__evernook__recall";
  const handlers = new Map();
  let guardFn;
  let allowed = [];
  let sessionEvent;
  const agent = {
    session: { id: "as-of-guard-session", deriveMessages: () => [] },
    ctx: {
      on: (event, fn) => {
        if (event === "session/event") sessionEvent = fn;
      },
      tools: {
        restrict: ({ allow }) => {
          allowed = allow;
          return () => {};
        },
      },
    },
  };
  apply({
    agents: new Map([[agent.session.id, agent]]),
    on: (event, fn) => handlers.set(event, fn),
    tools: {
      definitions: () => [{ name: recall }],
      guard: fn => { guardFn = fn; },
    },
    inject() {},
  });
  handlers.get("agent/created")({ agent });
  const startTurn = (turn, text) => {
    sessionEvent(agent.session, { type: "turn/start", data: { turn } });
    handlers.get("agent/inbox/claimed")({
      agent,
      turn,
      message: { id: `m-${turn}`, role: "user", source: { kind: "user" }, content: [{ type: "text", text }] },
    });
  };
  const check = (args, token) => guardFn({ name: recall, agent, arguments: args, token });
  const issueEmpty = (args, extraReceipt = {}) => {
    const token = Symbol();
    assert.equal(check(args, token), undefined, `expected allowed for ${JSON.stringify(args)}`);
    handlers.get("tools/result")(
      { name: recall, agent, arguments: args, token },
      {
        isError: false,
        value: {
          structuredContent: {
            exhausted: true,
            empty_reason: "no_visible_results",
            ...extraReceipt,
          },
        },
      },
    );
  };

  // 1. Single-turn empty historical recall must NOT set state.stopped or collide with current recall.
  startTurn(1, "入场时间改过吗？");
  issueEmpty({ query: "入场时间", as_of: "2025-01-01T00:00:00Z" }, { as_of: "2025-01-01T00:00:00+00:00" });
  assert.deepEqual(allowed, [recall]);
  assert.equal(check({ query: "入场时间", as_of: "2025-01-01T00:00:00Z" })?.code, "EVERNOOK_TRIAL_TOOLS");
  assert.equal(check({ query: "入场时间", as_of: "2025-06-01T00:00:00Z" }), undefined);
  assert.equal(check({ query: "入场时间" }), undefined);

  // 2. Empty slim recall (`detail: "index"` / `"summary"`) must NOT stop a full recall either.
  issueEmpty({ query: "入场时间", detail: "index" }, { detail: "index" });
  assert.deepEqual(allowed, [recall]);
  assert.equal(check({ query: "入场时间", detail: "index" })?.code, "EVERNOOK_TRIAL_TOOLS");
  assert.equal(check({ query: "入场时间", detail: "summary" }), undefined);
  assert.equal(check({ query: "入场时间" }), undefined);

  // 3. Full current empty recall STILL stops the single-item turn.
  issueEmpty({ query: "入场时间" });
  assert.deepEqual(allowed, []);
  assert.equal(check({ query: "入场时间" })?.code, "EVERNOOK_TRIAL_TOOLS");
  sessionEvent(agent.session, { type: "turn/end", data: { turn: 1 } });

  // 4. Multi-item turn: queryId distinguishes `as_of` and `detail` independently.
  startTurn(2, "查入场时间；再查费用");
  issueEmpty({ query: "入场时间", as_of: "2025-01-01T00:00:00Z" });
  assert.equal(check({ query: "入场时间", as_of: "2025-01-01T00:00:00Z" })?.code, "EVERNOOK_TRIAL_TOOLS");
  assert.equal(check({ query: "入场时间" }), undefined);
  assert.equal(check({ query: "入场时间", detail: "summary" }), undefined);
  sessionEvent(agent.session, { type: "turn/end", data: { turn: 2 } });
});
