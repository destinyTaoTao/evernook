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
