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
