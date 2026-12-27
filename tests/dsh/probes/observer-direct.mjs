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
