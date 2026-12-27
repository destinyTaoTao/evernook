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
