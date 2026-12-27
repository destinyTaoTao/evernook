import assert from "node:assert/strict";
import { test } from "node:test";
import { apply } from "../examples/dsh_trial_guard.mjs";

const recall = "mcp__evernook__recall";
const question = "请查一下云林研讨会现在有效的通知编号，没有确认的就说未确认。";
const target = "云林研讨会 通知编号";
const lookup = (index, args) => {
  const id = "proposal-" + index;
  const raw = JSON.stringify(args);
  return [
    { type: "block-start", index, blockType: "tool-call" },
    { type: "tool-call-delta", index, id, name: recall, argumentsDelta: raw },
    { type: "block-end", index, block: { type: "tool-call", id, name: recall, arguments: raw } },
  ];
};
const done = { type: "finish", reason: { kind: "tool-calls" } };

function session(text) {
  const events = new Map();
  const on = (event, f) => events.set(event, f);
  let allowed, guard;
  const tools = {
    definitions: () => [{ name: recall }],
    restrict: ({ allow }) => { allowed = allow; return () => {}; },
    guard: f => { guard = f; },
  };
  const agent = { session: { id: "synthetic" }, ctx: { on, tools } };
  apply({ agents: new Map([[agent.session.id, agent]]), on, tools, inject() {} });
  const event = (type, fields = {}) => events.get("session/event")(agent.session,
    { type, data: { turn: 1, step: 1, ...fields } });
  events.get("agent/created")({ agent });
  event("turn/start");
  const message = { id: "ask", role: "user", source: { kind: "user" }, content: [{ type: "text", text }] };
  events.get("agent/inbox/claimed")({ agent, turn: 1, message });
  const stream = frames => Array.fromAsync(events.get("llm/stream")({
    sessionId: agent.session.id, messages: [message], tools: [{ name: recall }],
  }, async function* () { yield* frames; }));
  return {
    stream,
    execute(frames) {
      const calls = frames.filter(f => f.type === "block-end").map(f => f.block);
      event("assistant/message", { message: { content: calls } });
      for (const call of calls) {
        const exec = { agent, name: recall, token: Symbol(), arguments: JSON.parse(call.arguments), callId: call.id };
        assert.equal(guard(exec), undefined, "a redundant proposal raced the first empty receipt");
        events.get("tools/result")(exec, { isError: false, value: { structuredContent: {
          exhausted: true, empty_reason: "no_visible_results",
        } } });
      }
      event("step/end");
      assert.deepEqual(allowed, []);
    },
  };
}

test("a serial executor never races equivalent present-tense lookups against a closed tool", async () => {
  for (const query of ["云林研讨会 现在有效的 通知编号", "云林研讨会 通知编号 有效", "云林研讨会 当前 通知编号"]) {
    const { execute, stream } = session(question);
    const exact = lookup(1, { query: target, format: "markdown" });
    const actual = await stream([...exact, ...lookup(2, { query, deep: true }), done]);
    execute(actual);
    assert.deepEqual(actual, [...exact, done]);
  }
});

test("distinct scope, budget, subject and explicit history remain independent", async () => {
  const { stream } = session(question);
  for (const args of [
    { query: target + " 过期" }, { query: "云林研讨会 上次的 通知编号" },
    { query: "云林研讨会 确认的 通知编号" }, { query: "云林研讨会 使用的 通知编号" },
    { query: "云林研讨会 当前 通知" }, { query: "云林研讨会 通知编号 失效" },
    { query: "云林研讨会 当前 通知编号", topic: "工作" }, { query: target, budget: 1024 },
    { query: "云林研讨会" }, { query: "当前云林研讨会 通知编号" },
    { query: "云林研讨会 通知编号 现在的通知编号" },
  ]) {
    const frames = [...lookup(1, { query: target }), ...lookup(2, args), done];
    assert.deepEqual(await stream(frames), frames);
  }
});
