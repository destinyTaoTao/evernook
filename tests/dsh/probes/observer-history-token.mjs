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
