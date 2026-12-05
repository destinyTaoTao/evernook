export const name = "evernook-profile-observer";
export const inject = ["llm", "tools"];

const prefix = "mcp__evernook__";
const allowed = ["memory_map", "read_fact", "read_topic", "recall"].map(name => prefix + name);
const turnGuard = "EVERNOOK_TRIAL_TOOLS";
const evernookNames = tools => tools.map(tool => tool.name).filter(name => name.startsWith(prefix)).sort();

export function apply(ctx) {
  const expected = process.env.EVERNOOK_OBSERVER_RECALL === "1" ? allowed : [];
  const offline = process.env.EVERNOOK_OBSERVER_OFFLINE === "1";
  ctx.on("llm/stream", async function* (options, next) {
    if (!options.sessionId || options.purpose) {
      if (!offline) yield* next();
      return;
    }
    const registered = evernookNames(ctx.tools.definitions());
    const declared = evernookNames(options.tools ?? []);
    const guard = ctx.tools.checkGuards({
      name: "evernook_observer_denied", arguments: {}, signal: new AbortController().signal,
    })?.code === turnGuard;
    const permitted = expected.every(name => ctx.tools.checkGuards({
      name, arguments: {}, signal: new AbortController().signal,
    }) === undefined);
    const guardPrompt = options.messages.some(message => message.role === "system" && message.content.some(
      block => block.type === "text" && block.text.includes("用户明确推迟或取消的事项略去。"),
    ));
    const ready = guard && guardPrompt && permitted && registered.join() === expected.join()
      && declared.join() === expected.join();
    process.stderr.write("EVERNOOK_NATIVE_OBSERVATION " + JSON.stringify({
      sessionId: options.sessionId, guard, guard_prompt: guardPrompt, registered, declared, ready,
    }) + "\n");
    if (!ready) throw new Error("EVERNOOK_NATIVE_TOOLS_UNAVAILABLE");
    if (!offline) {
      yield* next();
      return;
    }
    yield { type: "block-start", index: 0, blockType: "text" };
    yield { type: "block-end", index: 0, block: { type: "text", text: "收到。" } };
    yield { type: "finish", reason: { kind: "stop" } };
  });
}
