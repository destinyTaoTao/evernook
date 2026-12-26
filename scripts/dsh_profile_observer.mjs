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
const factKey = /^fact:(?:[0-9a-f]{32}|memory:[0-9a-f]{40})$/u;
const evernookNames = tools => tools.map(tool => tool.name).filter(name => name.startsWith(prefix)).sort();
const textContent = content => content?.filter(block => block.type === "text").map(block => block.text).join("");

// Independent, whole-body check on the provider side of the guard. Never
// include the model's call arguments in the observation.
const parameter = /<DSML parameter name="[^"<>]+"(?: string="(?:true|false)")?>[^<]*<\/DSML parameter>/u.source;
const invocation = name => `<DSML invoke name="${name}">(?:\\s*${parameter})*\\s*</DSML invoke>`;
const single = invocation(/[^\s"<>\p{Cc}]+/u.source);
const memory = invocation("(?:recall|mcp__evernook__(?:recall|read_fact|read_topic|memory_map))");
const callBody = new RegExp(`^<DSML calls>\\s*(?:${single}|${memory}(?:\\s*${memory})+)\\s*</DSML calls>$`
  .replaceAll("DSML", /\|\|DSML\|\|/u.source), "u");

function proposalMarker(sessionId, { turn, step }, streamAttempt, stage, fields) {
  process.stderr.write("EVERNOOK_NATIVE_HISTORY_PROPOSALS " + JSON.stringify({
    sessionId, turn, step, stream_attempt: streamAttempt, stage, ...fields,
  }) + "\n");
}

async function* observeHistoryProposals(options, step, stream) {
  const streamAttempt = (step.proposals?.streamAttempt ?? 0) + 1;
  const proposals = { streamAttempt, attempted: 0, recalls: 0 };
  step.proposals = proposals;
  let tools = 0;
  let recalls = 0;
  let finishes = 0;
  let completed = false;
  try {
    for await (const chunk of stream) {
      if (chunk.type === "block-end" && chunk.block.type === "tool-call") {
        const { name, id, arguments: args } = chunk.block;
        tools++;
        if (name === recall) {
          recalls++;
          if (tools === 1 && typeof id === "string" && id && typeof args === "string") {
            proposals.first = { id, args };
          }
        }
      } else if (chunk.type === "finish") {
        finishes++;
        completed = finishes === 1 && ["stop", "tool-calls"].includes(chunk.reason.kind);
      }
      yield chunk;
    }
  } catch (error) {
    completed = false;
    throw error;
  } finally {
    proposalMarker(options.sessionId, step, streamAttempt, "raw", {
      raw_tool_calls: tools, raw_recall_calls: recalls, raw_completed: completed && !options.signal?.aborted,
    });
  }
}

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
    const active = state.active;
    if (!active || active.turn !== turn || active.step !== step) return;
    const { proposals } = active;
    if (event.type === "tool/call") {
      const { name, callId, arguments: args } = event.data;
      if (name === recall) active.calls.add(callId);
      if (proposals) {
        proposals.attempted++;
        if (name === recall) proposals.recalls++;
        if (proposals.attempted === 1) {
          proposals.match = name === recall && !!proposals.first &&
            proposals.first.id === callId && proposals.first.args === args;
        }
      }
    }
    if (event.type === "step/end") {
      if (proposals) proposalMarker(session.id, active, proposals.streamAttempt, "attempted", {
        attempted_tool_calls: proposals.attempted, attempted_recall_calls: proposals.recalls,
        first_call_matches: proposals.match,
      });
      state.ended = active;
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
  const terms = mode === "current" ? JSON.parse(process.env.EVERNOOK_CURRENT_TERMS) : [];
  const closed = mode === "direct" || mode === "clarify" || mode === "number";
  const offline = process.env.EVERNOOK_OBSERVER_OFFLINE === "1";
  const agents = new Map();
  ctx.on("agent/inbox/claimed", ({ agent, message }) => {
    if (message.source?.kind === "user") agents.set(agent.session.id, { agent, stopped: false });
  });
  ctx.on("agent/disposed", ({ agent }) => agents.delete(agent.session.id));
  if (mode === "history") observeHistory(ctx, agents);
  if (mode === "current") ctx.on("session/event", (session, { type, data }) => {
    const state = agents.get(session.id);
    if (state?.agent.session !== session || type !== "assistant/message" || data.interrupted) return;
    state.single = data.message.content.filter(block => block.type === "tool-call").length === 1;
  });
  // Independent expectation for the single-target probes. No parsed model text.
  ctx.on("tools/result", ({ agent, name, arguments: args, signal }, result) => {
    const state = agents.get(agent?.session.id);
    const receipt = result.value?.structuredContent;
    if (!state || signal?.aborted || result.isError !== false || !receipt) return;
    if (mode !== "history" && (name === recall || name === prefix + "read_topic")) {
      if (receipt.fact_keys?.length) state.key = receipt.fact_keys[0];
    }
    if (mode === "current" && state.single && name === recall && args.topic == null &&
        !receipt.truncated && !receipt.empty_reason && !receipt.exhausted) {
      const item = receipt.current_item;
      const keys = receipt.fact_keys ?? [];
      const valid = item?.kind === "fact" ? keys.length === 1 && factKey.test(keys[0]) :
        item?.kind === "user" && !keys.length;
      if (valid && typeof item.text === "string" && terms.length === 2) {
        const subject = item.text.indexOf(terms[0]);
        if (subject >= 0 && item.text.includes(terms[1], subject + terms[0].length)) state.stopped = true;
      }
    }
    if (["targeted", "history", "current"].includes(mode) && name === recall && args.topic == null &&
        receipt.exhausted === true && receipt.empty_reason === "no_visible_results") state.stopped = true;
  });
  ctx.on("llm/stream", async function* (options, next) {
    if (!options.sessionId || options.purpose) {
      if (!offline) yield* next();
      return;
    }
    const registered = evernookNames(ctx.tools.definitions());
    const declared = evernookNames(options.tools ?? []);
    const { agent, key, stopped, host, active } = agents.get(options.sessionId) ?? {};
    const expected = mode === "setup" || closed ? [] : mode === "all" ? allowed : allowed.filter(name => {
      if (name === fact) return !!key && mode !== "history" && mode !== "current";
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
    // Verify both user turns in the actual model request. A missing MCP
    // registration or a lost conversation must never count as a deliberate skip.
    const turns = closed && options.messages.filter(message =>
      message.role === "user" && message.source?.kind === "user");
    const closedReady = !closed || ((options.tools?.length ?? 0) === 0 && turns.length === 2 &&
      turns.every((turn, i) => turn.content.length === 1 && turn.content[0].type === "text" &&
        createHash("sha256").update(turn.content[0].text, "utf8").digest("hex") ===
          (i ? process.env.EVERNOOK_QUESTION_SHA256 : process.env.EVERNOOK_PRIOR_SHA256)));
    const ready = !!agent && guard && guardPrompt && permitted && historyReady && closedReady &&
      registered.join() === (mode === "setup" ? "" : allowed.join())
      && declared.join() === expected.join();
    process.stderr.write("EVERNOOK_NATIVE_OBSERVATION " + JSON.stringify({
      sessionId: options.sessionId, guard, guard_prompt: guardPrompt, registered, declared, ready,
    }) + "\n");
    if (!ready) throw new Error("EVERNOOK_NATIVE_TOOLS_UNAVAILABLE");
    if (!offline) {
      // Compare a closed step with its delivery without logging the raw model text.
      let singleAnswer = closed || (mode === "history" && host?.text !== undefined && !expected.length)
        || (mode === "current" && stopped && !options.tools?.length);
      let answerHash;
      let numberCall = false;
      const stream = next();
      const observed = mode === "history" && active && declared.length === 1 && declared[0] === recall
        ? observeHistoryProposals(options, active, stream) : stream;
      for await (const chunk of observed) {
        if (chunk.type === "block-end" && chunk.block.type === "text") {
          const normalized = chunk.block.text.replaceAll("｜", "|");
          if (normalized.includes("<||DSML|| calls>")) {
            process.stderr.write("EVERNOOK_NATIVE_DSML\n");
            numberCall = mode === "number" && callBody.test(normalized.trim());
          }
          if (answerHash) singleAnswer = false;
          if (singleAnswer) answerHash = createHash("sha256").update(chunk.block.text, "utf8").digest("hex");
        } else if (chunk.type === "block-end" && chunk.block.type !== "reasoning") {
          singleAnswer = false;
        } else if (chunk.type === "finish" && chunk.reason.kind === "stop" &&
            !options.signal?.aborted && singleAnswer && answerHash) {
          process.stderr.write(`EVERNOOK_NATIVE_RAW_ANSWER_SHA256 ${answerHash}\n`);
          if (numberCall) process.stderr.write("EVERNOOK_NATIVE_NUMBER_CALL\n");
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
