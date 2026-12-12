import { createHash } from "node:crypto";

export const name = "evernook-profile-observer";
export const inject = ["llm", "tools"];

const prefix = "mcp__evernook__";
const allowed = ["memory_map", "read_fact", "read_topic", "recall"].map(name => prefix + name);
const recall = prefix + "recall";
const fact = prefix + "read_fact";
const turnGuard = "EVERNOOK_TRIAL_TOOLS";
const historyPrefix = "evernook-history-";
const historyId = /^evernook-history-[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/u;
const factKey = /^fact:[0-9a-f]{32}$/u;
const evernookNames = tools => tools.map(tool => tool.name).filter(name => name.startsWith(prefix)).sort();
const textContent = content => content?.filter(block => block.type === "text").map(block => block.text).join("");

// This side channel observes only the synthetic history follow-up. The native
// headless tool events represent model calls, so a host call never writes there.
function observeHistory(ctx, agents) {
  const marker = (state, status, fields) => {
    process.stderr.write("EVERNOOK_NATIVE_HISTORY " + JSON.stringify({
      sessionId: state.agent.session.id, status, after: state.lookupPosition, ...fields,
    }) + "\n");
  };
  ctx.on("session/event", (session, event) => {
    const state = agents.get(session.id);
    if (state?.agent.session !== session) return;
    const { turn, step } = event.data;
    if (event.type === "step/start") state.active = { turn, step, calls: new Set() };
    if (event.type === "tool/call" && event.data.name === recall &&
        state.active?.turn === turn && state.active.step === step) state.active.calls.add(event.data.callId);
    if (event.type === "step/end" && state.active?.turn === turn && state.active.step === step) {
      state.ended = state.active;
      state.active = undefined;
    }
  });
  ctx.on("tools/execute", (exec, next) => {
    const state = agents.get(exec.agent?.session.id);
    if (state && exec.callId.startsWith(historyPrefix)) {
      const args = exec.arguments;
      if (state.active || !state.key || state.ended !== state.activeLookup || state.host ||
          exec.name !== fact || !historyId.test(exec.callId) || exec.rootCallId !== exec.callId ||
          exec.parent !== undefined || exec.signal.aborted || args?.slot !== state.key ||
          args.previous !== true || args.include_quotes !== true || Object.keys(args).length !== 3) {
        marker(state, "invalid_dispatch");
      } else {
        state.host = { token: exec.token, id: exec.callId, input: args };
        marker(state, "dispatched");
      }
    }
    return next();
  });
  ctx.on("tools/result", (exec, result) => {
    const state = agents.get(exec.agent?.session.id);
    if (!state) return;
    if (exec.name === recall && state.active?.calls.has(exec.callId) && !state.key &&
        !exec.signal.aborted && result.isError === false) {
      const receipt = result.value?.structuredContent;
      const keys = receipt?.fact_keys;
      if (Array.isArray(keys) && keys.length === 1 && typeof keys[0] === "string" &&
          factKey.test(keys[0]) && !receipt.truncated && !receipt.empty_reason) {
        state.key = keys[0];
        state.activeLookup = state.active;
        state.lookupPosition = { turn: state.active.turn, step: state.active.step };
        state.lookupId = exec.callId;
      }
    }
    if (!exec.callId.startsWith(historyPrefix)) return;
    if (!state.host || state.host.token !== exec.token || state.host.id !== exec.callId || state.host.text ||
        state.active || state.ended !== state.activeLookup) {
      marker(state, result.isError === true ? "rejected" : "unmatched_result");
    } else if (result.isError !== false || exec.signal.aborted) {
      marker(state, "error");
    } else {
      const body = textContent(result.content);
      if (!body?.trim()) {
        marker(state, "empty_result");
        return;
      }
      state.host.text = body;
      marker(state, "completed", { callId: exec.callId, lookupId: state.lookupId, input: state.host.input, result: body });
    }
  });
}

export function apply(ctx) {
  const mode = process.env.EVERNOOK_OBSERVER_ACCESS;
  const offline = process.env.EVERNOOK_OBSERVER_OFFLINE === "1";
  const agents = new Map();
  ctx.on("agent/inbox/claimed", ({ agent, message }) => {
    if (message.source?.kind === "user") agents.set(agent.session.id, { agent, stopped: false });
  });
  ctx.on("agent/disposed", ({ agent }) => agents.delete(agent.session.id));
  if (mode === "history") observeHistory(ctx, agents);
  // Independent expectation for the single-target probes. No parsed model text.
  ctx.on("tools/result", ({ agent, name, arguments: args }, result) => {
    const state = agents.get(agent?.session.id);
    const receipt = result.value?.structuredContent;
    if (!state || result.isError || !receipt) return;
    if (mode !== "history" && (name === recall || name === prefix + "read_topic")) {
      if (receipt.fact_keys?.length) state.key = receipt.fact_keys[0];
    }
    if ((mode === "targeted" || mode === "history") && name === recall && args.topic == null &&
        receipt.exhausted === true && receipt.empty_reason === "no_visible_results") state.stopped = true;
  });
  ctx.on("llm/stream", async function* (options, next) {
    if (!options.sessionId || options.purpose) {
      if (!offline) yield* next();
      return;
    }
    const registered = evernookNames(ctx.tools.definitions());
    const declared = evernookNames(options.tools ?? []);
    const { agent, key, stopped, host } = agents.get(options.sessionId) ?? {};
    const expected = mode === "setup" ? [] : mode === "all" ? allowed : allowed.filter(name => {
      if (name === fact) return !!key && mode !== "history";
      if (name === recall) return !stopped && !(mode === "history" && key);
      return mode === "browse";
    });
    const check = (name, slot = key) => ctx.tools.checkGuards({
      name, agent, arguments: { query: "fixture", slot }, signal: new AbortController().signal,
    });
    const guard = check("evernook_observer_denied")?.code === turnGuard &&
      (mode !== "history" || check(fact, "fact:" + "0".repeat(32))?.code === turnGuard);
    const permitted = mode === "setup" || allowed.every(name =>
      expected.includes(name) ? check(name) === undefined : check(name)?.code === turnGuard);
    const guardPrompt = options.messages.some(message => message.role === "system" && message.content.some(
      block => block.type === "text" && block.text.includes("用户明确推迟或取消的事项略去。"),
    ));
    const historyReady = mode !== "history" || ((options.tools?.length ?? 0) === expected.length &&
      (!key || (host?.text !== undefined && options.messages.some(message =>
        message.role === "user" && message.source?.kind === "evernook-history" && message.source.form === "recall" &&
        message.source.callId === host.id && textContent(message.content) === host.text))));
    const ready = !!agent && guard && guardPrompt && permitted && historyReady && registered.join() === (mode === "setup" ? "" : allowed.join())
      && declared.join() === expected.join();
    process.stderr.write("EVERNOOK_NATIVE_OBSERVATION " + JSON.stringify({
      sessionId: options.sessionId, guard, guard_prompt: guardPrompt, registered, declared, ready,
    }) + "\n");
    if (!ready) throw new Error("EVERNOOK_NATIVE_TOOLS_UNAVAILABLE");
    if (!offline) {
      // The guard wraps this observer. Count raw protocol text without logging it.
      let singleAnswer = mode === "history" && host?.text !== undefined && !expected.length;
      let answerHash;
      for await (const chunk of next()) {
        if (chunk.type === "block-end" && chunk.block.type === "text") {
          if (chunk.block.text.replaceAll("｜", "|").includes("<||DSML|| calls>")) {
            process.stderr.write("EVERNOOK_NATIVE_DSML\n");
          }
          if (answerHash) singleAnswer = false;
          if (singleAnswer) answerHash = createHash("sha256").update(chunk.block.text, "utf8").digest("hex");
        } else if (chunk.type === "block-end" && chunk.block.type !== "reasoning") {
          singleAnswer = false;
        } else if (chunk.type === "finish" && chunk.reason.kind === "stop" &&
            !options.signal?.aborted && singleAnswer && answerHash) {
          process.stderr.write(`EVERNOOK_NATIVE_RAW_ANSWER_SHA256 ${answerHash}\n`);
        }
        yield chunk;
      }
      return;
    }
    yield { type: "block-start", index: 0, blockType: "text" };
    yield { type: "block-end", index: 0, block: { type: "text", text: "收到。" } };
    yield { type: "finish", reason: { kind: "stop" } };
  });
}
