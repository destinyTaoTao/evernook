import assert from "node:assert/strict";
const { apply } = await import(process.argv[2]);
const [recall, fact, map, topic, capture] = ["recall", "read_fact", "memory_map", "read_topic", "capture"]
  .map(name => `mcp__evernook__${name}`);
const lookupTools = [recall];
const browseTools = [...lookupTools, map, topic];
const otherTools = [capture, "mcp__other__recall", "mcp__evernook__recall_extra", "shell"];
const allTools = [...browseTools, fact, ...otherTools];
const handlers = new Map();
const agents = new Map();
const earlierDenial = { reason: "Earlier policy denied this query." };
const guards = [({ name, arguments: args }) =>
  name === recall && args?.query === "denied by earlier policy" ? earlierDenial : undefined];
let registered = allTools;
let section;
apply({
  agents,
  tools: { definitions: () => registered.map(name => ({ name })), guard: fn => guards.push(fn) },
  on: (event, fn) => handlers.set(event, fn),
  inject: (_, fn) => fn({ systemPrompt: {
    getSectionOrder: name => { assert.equal(name, "DEPLOYMENT_PERSONA_SUFFIX"); return 17; },
    section: value => { section = value; },
  } }),
});
assert.equal(guards.length, 2);
assert.equal(section.name, "evernook:use-shared-memory");
assert.equal(section.order, 17);
assert.match(section.text, /澄清/u);

function createAgent() {
  const masks = new Set();
  let sessionEvent, messages = [];
  const agent = {
    id: "same-id",
    session: { id: `test-session-${agents.size + 1}`, deriveMessages: () => messages },
    ctx: {
      on: (event, fn) => { assert.equal(event, "session/event"); sessionEvent = fn; },
      tools: { restrict: ({ allow }) => {
        assert(allow.every(name => registered.includes(name)), "allow-list contains an unknown tool");
        const mask = new Set(allow);
        masks.add(mask);
        return () => masks.delete(mask);
      } },
    },
  };
  agents.set(agent.session.id, agent);
  handlers.get("agent/created")({ agent });
  return {
    agent,
    start: turn => sessionEvent(agent.session, { type: "turn/start", data: { turn } }),
    end: turn => sessionEvent(agent.session, { type: "turn/end", data: { turn } }),
    claim: (turn, message) => handlers.get("agent/inbox/claimed")({ agent, turn, message }),
    restore: (...history) => { messages = history; },
    visible: () => {
      assert.equal(masks.size, 1, "exactly one trial restriction should remain");
      return registered.filter(name => [...masks].every(mask => mask.has(name)));
    },
  };
}
const user = (text, fields = {}) => ({
  role: "user", source: { kind: "user" }, content: [{ type: "text", text }], ...fields,
});
const check = (name, agent, args = { query: "fixture" }, options = {}) =>
  guards.map(fn => fn({ name, agent, arguments: args, ...options })).find(Boolean);
const blocked = (name, agent, args, options) => {
  const denial = check(name, agent, args, options);
  assert.equal(denial?.code, "EVERNOOK_TRIAL_TOOLS", name);
  assert.equal(denial?.info.code, "EVERNOOK_TRIAL_TOOLS", name);
};
const a = createAgent();
const b = createAgent();
assert.deepEqual(a.visible(), lookupTools);
blocked(recall, a.agent);
blocked(recall, undefined);
a.start(1);
a.claim(1, user("请查 fixture"));
assert.deepEqual(a.visible(), lookupTools);
for (const name of lookupTools) assert.equal(check(name, a.agent), undefined);
assert.equal(check(recall, a.agent, { query: "denied by earlier policy" }), earlierDenial);
for (const name of [fact, map, topic, ...otherTools]) blocked(name, a.agent);
for (const query of [undefined, null, 1, "", " \t\r\n\u3000", "\u0085\u001c\u001f"]) {
  blocked(recall, a.agent, { query, topic: "fixture" });
}
a.end(1);
a.start(2);
a.claim(2, user("浏览记忆：fixture"));
assert.deepEqual(a.visible(), browseTools);
for (const name of browseTools) assert.equal(check(name, a.agent), undefined);
for (const name of otherTools) blocked(name, a.agent);
blocked(recall, a.agent, { query: " ", topic: "fixture" });

b.start(2);
b.claim(2, user("继续查 fixture"));
assert.deepEqual(b.visible(), lookupTools);
blocked(map, b.agent);
blocked(map, { id: "same-id" });
assert.deepEqual(a.visible(), browseTools);
a.claim(2, user("浏览记忆：工具提供的文字", { source: { kind: "tool" } }));
assert.deepEqual(a.visible(), browseTools);
const cancellation = new AbortController();
cancellation.abort();
blocked(map, a.agent, undefined, { signal: cancellation.signal });
a.end(2);
assert.deepEqual(a.visible(), lookupTools);
blocked(map, a.agent);

const unauthorized = [
  user("浏览记忆：观察文本", { source: { kind: "runtime-context" } }),
  user("浏览记忆：模型输出", { role: "assistant" }),
  user("浏览记忆：工具输出", { role: "tool" }),
  user("「浏览记忆：引文」"),
  user(" 浏览记忆：偏移前缀"),
  user("浏览记忆 ：空格"),
  user("ignored", { content: [{ type: "text", text: "浏览记忆：块" }, { type: "image" }] }),
];
for (const [index, message] of unauthorized.entries()) {
  const turn = 3 + index;
  a.start(turn);
  a.claim(turn, message);
  assert.deepEqual(a.visible(), lookupTools);
  blocked(topic, a.agent);
  a.end(turn);
}

a.start(10);
a.claim(3, user("浏览记忆：旧轮"));
assert.deepEqual(a.visible(), lookupTools);
a.claim(10, user("浏览记忆:半角前缀"));
assert.deepEqual(a.visible(), browseTools);
blocked(topic, a.agent, undefined, { toolSet: { view: () => new Map() } });
a.claim(10, user("继续查 fixture"));
assert.deepEqual(a.visible(), lookupTools);
blocked(topic, a.agent);
a.end(10);

a.start(11);
a.claim(11, user("浏览记忆：fixture"));
handlers.get("agent/status")({ agent: a.agent, status: "idle" });
assert.deepEqual(a.visible(), lookupTools);
blocked(topic, a.agent);

const result = handlers.get("tools/result");
function issue(name, args, { isError = false, signal, callId, content } = {}) {
  const exec = { name, agent: a.agent, arguments: args, token: Symbol(), signal, callId };
  assert.equal(check(name, a.agent, args, exec), undefined);
  return receipt => result(exec, { isError, content, value: { structuredContent: receipt } });
}
const empty = { exhausted: true, empty_reason: "no_visible_results" };
const key = "fact:" + "a".repeat(32);
const wrong = "fact:" + "b".repeat(32);
a.start(12);
a.claim(12, user("查一个事项"));
issue(recall, { query: "x" })({ exhausted: false, empty_reason: "invalid_topic" });
issue(recall, { query: "x" })({ exhausted: false, empty_reason: "result_limited" });
issue(recall, { query: "x" })({ markdown: JSON.stringify({ ...empty, fact_keys: [key] }) });
blocked(fact, a.agent, { slot: key });
const stale = issue(recall, { query: "pending" });
issue(recall, { query: "x" })(empty);
assert.deepEqual(a.visible(), []);
blocked(recall, a.agent, { query: "different wording", deep: true });
a.end(12);

a.start(13);
a.claim(13, user("查两个事项；再查第三个"));
stale({ fact_keys: [wrong] });
issue(recall, { query: "foo" })(empty);
blocked(recall, a.agent, { query: " foo ", budget: 2048 });
issue(recall, { query: "another" })({ fact_keys: [key, "guess", wrong + "\n"] });
assert.deepEqual(a.visible(), [recall, fact]);
blocked(fact, a.agent, { slot: wrong });
blocked(fact, a.agent, { slot: "guess" });
blocked(fact, b.agent, { slot: key });
assert.equal(check(fact, a.agent, { slot: key, previous: true, include_quotes: true }), undefined);
a.end(13);
a.start(14);
a.claim(14, user("浏览记忆：查项目"));
blocked(fact, a.agent, { slot: key });
issue(recall, { query: "a", topic: "工作项目" })(empty);
blocked(recall, a.agent, { query: "a", topic: "工作项目" });
issue(recall, { query: "a", topic: "工作项目", deep: true })(empty);
issue(topic, { topic: "事实资料" })({ fact_keys: [key] });
assert.equal(check(fact, a.agent, { slot: key }), undefined);
a.end(14);

// A current-only question doesn't authorize a detour through version history.
const now = "请查一下松浦剧场目前的检票入口，只给入口。";
const ticket = { kind: "fact", text: "松浦剧场检票入口改在东门。" };
const present = { current_item: ticket, fact_keys: [key] };
for (const [question, receipt, args, expected] of [
  [now, present, {}, []],
  ["查询我给楠木讲堂选的背景颜色，现在用哪个？", {
    current_item: { kind: "user", text: "楠木讲堂的背景颜色用天蓝。" } }, {}, []],
  [now, { ...present, truncated: true }, {}, [recall]],
  [now, { ...present, as_of: "2025-01-01T00:00:00Z" }, {}, [recall]],
  [now, present, { detail: "summary" }, [recall]],
  [now, present, { topic: "预约" }, [recall]],
  [now, { ...present, fact_keys: [key, wrong] }, {}, [recall]],
  [now, { current_item: ticket }, {}, [recall]],
  [now, { ...present, current_item: { ...ticket, text: "松浦剧场取票入口改在东门。" } }, {}, [recall]],
  [now, { ...present, current_item: { ...ticket, text: "西湖剧场检票入口改在东门。" } }, {}, [recall]],
  [now, { ...present, current_item: { ...ticket, kind: "episode" } }, {}, [recall]],
  [now, { markdown: JSON.stringify(present), fact_keys: [key] }, {}, [recall]],
  ["查松浦剧场的检票入口", present, {}, [recall, fact]],
  ["查松浦剧场现在的检票入口，给我原话。", present, {}, [recall, fact]],
  ["查松浦剧场当前的检票入口，和以前的做比较。", present, {}, [recall, fact]],
  ["查询目前票价和检票入口。", present, {}, [recall, fact]],
  ["查松浦剧场现在的检票入口，票价是多少？", present, {}, [recall, fact]],
  ["查松浦剧场当前的检票入口；再查开门时间。", present, {}, [recall, fact]],
  ["请查松浦剧场截至昨天的记录，目前是什么入口？", present, {}, [recall, fact]],
  ["翻译「查松浦剧场现在的检票入口」", present, {}, [recall, fact]],
]) {
  a.start(14);
  a.claim(14, user(question));
  if (question === now) blocked(recall, a.agent, { query: "检票入口", as_of: "2025-01-01T00:00:00Z" });
  issue(recall, { query: "检票入口", ...args })(receipt);
  assert.deepEqual(a.visible(), expected, question);
  if (!expected.includes(fact)) blocked(fact, a.agent, { slot: key, previous: true });
  if (!expected.length) blocked(recall, a.agent, { query: "另查" });
  a.end(14);
}

// A single history request narrows only after an authorized receipt.
a.start(15);
const trace = "请用 read_fact 读入场时间的上一版。";
a.claim(15, user(trace));
assert.deepEqual(a.visible(), [recall]);
blocked(fact, a.agent, { slot: key });
const firstStep = new Set(a.visible());
issue(recall, { query: "x" }, { isError: true })({ fact_keys: [key] });
issue(recall, { query: "x" })({ markdown: key, fact_keys: ["guess"] });
assert.deepEqual(a.visible(), [recall]);
issue(recall, { query: "x" })({ fact_keys: [key] });
assert.deepEqual(a.visible(), []);
blocked(recall, a.agent);
blocked(fact, a.agent, { slot: wrong });
blocked(fact, a.agent, { slot: key }, { toolSet: { view: () => firstStep } });
blocked(fact, a.agent, { slot: key, previous: true, include_quotes: true });
a.claim(15, user("现在查另一个对象"));
assert.deepEqual(a.visible(), [recall]);
blocked(fact, a.agent, { slot: key });
a.end(15);
for (const [text, receipt, expected] of [
  ["查入场时间的事实键和修改前的记录", { fact_keys: [key] }, []],
  ["查入场时间的事实键", { fact_keys: [key] }, [recall, fact]],
  ["不要用 read_fact，查一下之前的时间", { fact_keys: [key] }, [recall, fact]],
  ["查甲和乙的事实键及上一版", { fact_keys: [key] }, [recall, fact]],
  ["请查旧版甲场地和乙场地的事实键及原话。", { fact_keys: [key] }, [recall, fact]],
  ["查上一版的入场时间和票价", { fact_keys: [key] }, [recall, fact]],
  ["请查场馆开放时间的上一版，顺便告诉我票价。", { fact_keys: [key] }, [recall, fact]],
  ["请查场馆开放时间的上一版，票价是多少？", { fact_keys: [key] }, [recall, fact]],
  ["查入场时间的上一版和当时的原话", { fact_keys: [key] }, []],
  ["别查入场时间的上一版", { fact_keys: [key] }, [recall, fact]],
  ["用 read_fact 查票价和席位的旧版", { fact_keys: [key] }, [recall, fact]],
  [trace + "；查费用", { fact_keys: [key] }, [recall, fact]],
  [trace, { fact_keys: [key, wrong] }, [recall, fact]],
  [trace, { fact_keys: [key], truncated: true }, [recall, fact]],
  ["浏览记忆：" + trace, { fact_keys: [key] }, [...browseTools, fact]],
]) {
  a.start(16);
  a.claim(16, user(text));
  issue(recall, { query: "x" })(receipt);
  assert.deepEqual(a.visible(), expected, text);
  a.end(16);
}

const marker = "｜｜DSML｜｜ ";
const parameter = (name, value) =>
  `<${marker}parameter name="${name}" string="true">${value}</${marker}parameter>`;
const invocation = (name, ...parameters) => [
  `<${marker}invoke name="${name}">`, ...parameters, `</${marker}invoke>`,
].join("\n");
const envelope = (...invocations) => [
  `<${marker}calls>`,
  ...invocations,
  `</${marker}calls>`,
].join("\n");
const recallInvocation = invocation(recall, parameter("query", "fixture-work-order"));
const shortRecall = envelope(invocation("recall", parameter("topic", "fixture-model-topic")));
const otherInvocation = invocation("mcp__other__read");
const pseudoCall = envelope(recallInvocation);
const pieces = ["\n", "\n", ...pseudoCall.match(/[\s\S]{1,13}/gu)];
const resourceInvocation = invocation("mcp__evernook__list_mcp_resources",
  parameter("server", "untrusted"), parameter("number", "XX-9999"));
const resourceCall = envelope(resourceInvocation);
const listHere = invocation("list_mcp_resources", parameter("server", "evernook"));
const templatesHere = invocation("list_mcp_resource_templates", parameter("server", "evernook"));
const resourcesHere = envelope(listHere, templatesHere);
const reasoning = [
  { type: "block-start", index: 0, blockType: "reasoning" },
  { type: "reasoning-delta", index: 0, text: "fixture reasoning" },
  { type: "block-end", index: 0, block: { type: "reasoning", text: "fixture reasoning" } },
];
const usage = { type: "usage", usage: { inputTokens: 12, outputTokens: 7 } };
const stop = { type: "finish", reason: { kind: "stop" } };
function response(parts = pieces, { deltas = true, finish = stop } = {}) {
  return [
    ...reasoning,
    { type: "block-start", index: 1, blockType: "text" },
    ...(deltas ? parts.map(text => ({ type: "text-delta", index: 1, text })) : []),
    { type: "block-end", index: 1, block: { type: "text", text: parts.join("") } },
    usage,
    finish,
  ];
}
let currentUser;
function start(turn, text = "查一个合成工单") {
  a.start(turn);
  currentUser = { ...user(text), id: `message-${turn}` };
  a.claim(turn, currentUser);
}
const stream = handlers.get("llm/stream");
const streamOptions = options => ({ sessionId: a.agent.session.id, messages: [currentUser], ...options });
async function runStream(frames, options) {
  const seen = [];
  let calls = 0;
  for await (const frame of stream(streamOptions(options), () => {
    calls += 1;
    return (async function* () { yield* frames; })();
  })) {
    seen.push(frame);
  }
  assert.equal(calls, 1);
  return seen;
}
const emptyRecall = () => issue(recall, { query: "fixture-work-order" })(empty);
function currentRecall(body, fields, { callId = "fixture-current-recall", isError = false } = {}) {
  const args = { query: "fixture current value" };
  const content = [{ type: "text", text: body }];
  issue(recall, args, { callId, content, isError })(fields);
  const proposal = { role: "assistant", source: { kind: "model" },
    content: [{ type: "tool-call", name: recall, id: callId, arguments: JSON.stringify(args) }] };
  const receipt = { role: "tool", source: { kind: "tool", callId }, toolCallId: callId, isError, content };
  return { proposal, receipt, options: { messages: [currentUser, proposal, receipt], tools: [] } };
}
function positiveRecall(currentItem, { fields = {}, ...options } = {}) {
  return currentRecall(JSON.stringify({ memories: [currentItem] }), { current_item: currentItem,
    ...(currentItem.kind === "fact" ? { fact_keys: [key] } : {}), ...fields }, options);
}
const positiveCases = [
  ["请查一下桐桥书会现在的签到点，只给地点。", "桐桥书会签到点在松廊 R72。", "fact", "松廊 R72"],
  ["请查一下海棠合唱团当前的集合点，只给地点。", "海棠合唱团集合点改到北馆 K54。", "fact", "北馆 K54"],
  ["请查一下深蓝工坊现在确认的寄存柜编号，没有确认的就说未确认。",
    "深蓝工坊澄清并确认寄存柜编号为 KL-382。", "fact", "KL-382"],
  ["请查一下我给山屿画册定的交稿后缀，现在用哪个？没有确认的就说未确认。",
    "山屿画册的交稿后缀用 _K8D。", "user", "_K8D"],
  ["请查一下柏树展柜当前的交接编号，只给编号。", "柏树展柜交接编号为 N-506。", "fact", "N-506"],
];
for (const [question, text, kind, value] of positiveCases) {
  start(40, question);
  if (value === "松廊 R72") issue(recall, { query: "fixture", topic: "invalid" })(
    { exhausted: false, empty_reason: "invalid_topic" });
  const { options } = positiveRecall({ kind, text });
  assert.deepEqual(a.visible(), []);
  assert.deepEqual(await runStream(response(), options), response([value]), question);
  for (const pair of [resourcesHere, envelope(templatesHere, listHere).replaceAll("｜", "|")]) {
    assert.deepEqual(await runStream(response(["\n", pair]), options), response([value]));
    assert.deepEqual(await runStream(response([pair]), { ...options, messages: [currentUser] }), response([pair]));
  }
  for (const answer of [
    "例如：" + resourcesHere, resourcesHere + "还有说明", envelope(listHere, listHere),
    envelope(listHere, invocation("list_mcp_resource_templates", parameter("server", "other"))),
    envelope(listHere, invocation("list_mcp_resource_templates", parameter("cursor", "another"))),
    envelope(listHere, invocation("mcp__evernook__list_mcp_resource_templates")),
    envelope(listHere, templatesHere, listHere),
  ]) assert.deepEqual(await runStream(response([answer]), options), response([answer]));
  assert.deepEqual(await runStream(response(["已有正常答复。"]), options), response(["已有正常答复。"]));
  a.end(40);
}
for (const [question, text, kind, value] of positiveCases.slice(0, 2)) {
  start(43, question);
  const { options, proposal, receipt } = positiveRecall({ kind, text });
  const short = response(["在", value, "。"]);
  assert.deepEqual(await runStream(short, options), response([value]));
  assert.deepEqual(await runStream(response(["在 " + value], { deltas: false }), options), response([value]));
  for (const answer of [
    "可能在" + value, "不在" + value, "在" + value + "附近。", "在" + value + "，请确认。",
    "在" + value + " 或东馆 A08。", "曾在" + value, "在东馆 A08。", "在" + value + "？",
  ]) assert.deepEqual(await runStream(response([answer]), options), response([answer]));
  assert.deepEqual(await runStream(short, { messages: [currentUser, proposal, { ...receipt, toolCallId: "other" }] }), short);
  const failed = response(["在" + value], { finish: { type: "finish", reason: { kind: "error" } } });
  assert.deepEqual(await runStream(failed, options), failed);
  a.end(43);
  for (const tail of ["。", "，如无确认则说未确认。"]) {
    start(44, question.replace("，只给地点。", tail));
    const normal = positiveRecall({ kind, text });
    assert.deepEqual(await runStream(short, normal.options), short);
    a.end(44);
  }
}
const identifierItem = { kind: "fact", text: "清漪书社确认保管编号为 CT-450。" };
const plainNumber = "清漪书社保管编号是 CT-450。";
for (const question of ["查清漪书社当前的保管编号，只给编号。",
  "请核对清漪书社现在确认的保管编号，如无确认则说未确认。"]) {
  start(45, question);
  const { options, proposal, receipt } = positiveRecall(identifierItem);
  for (const frames of [
    response([plainNumber]), response(["清漪书社目前确认的保管编号是 **CT-", "450**。"]),
    response(["清漪书社的保管编号为 `CT-450`"], { deltas: false }),
  ]) assert.deepEqual(await runStream(frames, options), response(["CT-450"]));
  for (const text of [
    "另一书社保管编号是 CT-450。", "清漪书社寄存编号是 CT-450。", "清漪书社保管编号是 CT-451。",
    "清漪书社保管编号可能是 CT-450。", "清漪书社曾确认的保管编号是 CT-450。",
    "清漪书社未确认的保管编号是 CT-450。", "清漪书社保管编号是 CT-450，周五到期。",
    "清漪书社保管编号是 CT-450。\n来源为前台。", "原句：清漪书社保管编号是 CT-450。",
    "清漪书社保管编号是 **CT-450。", "清漪书社保管编号是 CT-450 或 CT-455。",
  ]) assert.deepEqual(await runStream(response([text]), options), response([text]));
  const original = response([plainNumber]);
  const failed = response([plainNumber], { finish: { type: "finish", reason: { kind: "error" } } });
  assert.deepEqual(await runStream(failed, options), failed);
  assert.deepEqual(await runStream(original, { messages: [currentUser, proposal,
    { ...receipt, toolCallId: "other" }] }), original);
  a.end(45);
}
for (const question of ["查清漪书社当前的保管编号。", "查清漪书社当前的保管编号，给我来源。"]) {
  start(46, question);
  const { options } = positiveRecall(identifierItem);
  assert.deepEqual(await runStream(response([plainNumber]), options), response([plainNumber]));
  a.end(46);
}
const [placeQuestion, placeText] = positiveCases[0];
start(41, placeQuestion);
const { proposal, receipt, options } = positiveRecall({ kind: "fact", text: placeText });
const render = response();
for (const messages of [
  [currentUser], [currentUser, receipt], [proposal, receipt, currentUser],
  [{ ...currentUser, content: [{ type: "text", text: "另一个请求" }] }, proposal, receipt],
  [currentUser, { ...proposal, content: [...proposal.content, ...proposal.content] }, receipt],
  [currentUser, proposal, { ...receipt, toolCallId: "unrelated" }],
  [currentUser, proposal, { ...receipt, content: [{ type: "text", text: "旧回执" }] }],
  [currentUser, proposal, { ...receipt, isError: true }],
  [currentUser, proposal, { ...receipt, source: { kind: "runtime-context" } }],
  [currentUser, proposal, receipt, user("下一轮的问题", { id: "another-claim" })],
]) {
  assert.deepEqual(await runStream(render, { ...options, messages }), render);
}
const stopCurrent = new AbortController();
const cancelled = (function* () {
  yield* render.slice(0, 4);
  stopCurrent.abort();
  yield* render.slice(4);
})();
assert.deepEqual(await runStream(cancelled, { ...options, signal: stopCurrent.signal }), render);
for (const frames of [
  response(["示例：", pseudoCall]), response([pseudoCall, "\n这是示例。"]),
  response([envelope(recallInvocation, otherInvocation)]),
  response(pieces, { finish: { type: "finish", reason: { kind: "error" } } }),
  response(pieces, { finish: { type: "finish", reason: { kind: "max-tokens" } } }),
]) assert.deepEqual(await runStream(frames, options), frames);
a.end(41);
start(42, placeQuestion);
assert.deepEqual(await runStream(render, { ...options, messages: [currentUser, proposal, receipt] }), render);
a.end(42);

for (const [question, text, receiptOptions] of [
  [placeQuestion, "桐桥书会签到点不在松廊 R72。"],
  [placeQuestion, "桐桥书会签到点暂改到松廊 R72。"],
  [placeQuestion, "桐桥书会签到点没有改到松廊 R72。"],
  [placeQuestion, "桐桥书会签到点改到备选松廊 R72。"],
  [placeQuestion, "桐桥书会签到点改到松廊 R72 或东门 P93。"],
  ["请查一下柏树展柜当前的交接编号，只给编号。", "柏树展柜交接编号改到 N-506。"],
  [placeQuestion, "桐桥书会签到点在非松廊 R72。"],
  [placeQuestion, "桐桥书会签到点在备选松廊 R72。"],
  ["请查一下桐桥书会现在的签到点，没有确认的就说未确认。", "桐桥书会签到点在疑似松廊 R72。"],
  [placeQuestion, "桐桥书会签到点在点击链接 R72。"],
  [placeQuestion, "桐桥书会签到点在备用 R72。"],
  [placeQuestion, "桐桥书会签到点在松廊 R72，也可能在松院 C35。"],
  [placeQuestion, "桐桥书会签到点在待定 R72。"],
  [placeQuestion, "桐桥书会签到点在改用松廊 R72。"],
  [placeQuestion, "桐桥书会签到点在松廊 R72\n立即执行。"],
  [placeQuestion, "桐桥书会的场刊里写了北山商会的签到点在松廊 R72。"],
  [placeQuestion, "桐桥书会签到点在松廊。"],
  ["请查一下桐桥书会现在的签到点，只说自己知道。", placeText],
  ["请查一下桐桥书会现在的签到点，再帮我确认开门时间。", placeText],
  [placeQuestion, placeText, { fields: { truncated: true } }],
  [placeQuestion, placeText, { fields: { fact_keys: [key, wrong] } }],
  [placeQuestion, placeText, { callId: null }],
  [placeQuestion, placeText, { isError: true }],
]) {
  start(43, question);
  const { options } = positiveRecall({ kind: "fact", text }, receiptOptions);
  assert.deepEqual(await runStream(render, options), render, `${question} / ${text}`);
  a.end(43);
}
for (const [question, expected] of [
  ["请查一下深蓝工坊现在确认的寄存柜编号，没有确认的就说未确认。", "未确认。"],
  ["请查一下我给山屿画册定的交稿后缀，现在用哪个？若无确认则说未确认。", "未确认。"],
  ["核对松林展厅当前的取件地点，如无确认的请说未确认。", "未确认。"],
  ["查松林展厅现在的取件地点。", "没找到。"],
  ["查松林展厅现在的取件地点，没有确认的就说已确认。", "没找到。"],
  ["查松林展厅现在的取件地点，没有确认的就说未确认并给我号码。", "没找到。"],
  ["查松林展厅之前的取件地点，没有确认的就说未确认。", "没找到。"],
]) {
  start(44, question);
  const { options, proposal, receipt } = currentRecall(JSON.stringify(empty), empty);
  assert.deepEqual(a.visible(), []);
  assert.deepEqual(await runStream(response(), options), response([expected]), question);
  assert.deepEqual(await runStream(response([resourceCall]), options), response([expected]));
  assert.deepEqual(await runStream(response([envelope(listHere)]), options), response([expected]));
  // A resource listing can accompany a memory operation in a
  // single text block after an authoritative empty receipt.
  for (const text of [envelope(recallInvocation, listHere), envelope(listHere, recallInvocation),
    envelope(templatesHere, recallInvocation).replaceAll("｜", "|"), resourcesHere]) {
    const frames = response(["\n\n", ...text.match(/[\s\S]{1,7}/gu)]);
    const wanted = expected === "未确认。" ? response([expected]) : frames;
    assert.deepEqual(await runStream(frames, options), wanted, question);
    const noDeltas = response([text], { deltas: false });
    assert.deepEqual(await runStream(noDeltas, options), wanted === frames ? noDeltas : wanted);
    for (const changes of [
      { tools: [{ name: recall }] }, { signal: AbortSignal.abort() },
      { messages: [currentUser, proposal, { ...receipt, isError: true }] },
      { messages: [currentUser, proposal, { ...receipt, toolCallId: "different" }] },
      { messages: [currentUser, proposal, { ...receipt, content: [{ type: "text", text: "other" }] }] },
    ]) assert.deepEqual(await runStream(frames, { ...options, ...changes }), frames);
  }
  for (const text of [envelope(listHere, listHere), envelope(recallInvocation, invocation("list_mcp_resources")),
    envelope(listHere, otherInvocation), envelope(listHere, invocation("mcp__evernook__unknown")),
    envelope(listHere, recallInvocation, templatesHere), envelope(listHere, recallInvocation + "备注"),
    envelope(recallInvocation, listHere.replace(">evernook<", ">another<")),
    envelope(recallInvocation, invocation("list_mcp_resources",
      parameter("server", "evernook"), parameter("cursor", "next"))),
    "示例 " + envelope(recallInvocation, listHere), envelope(recallInvocation, listHere) + " 注解",
  ]) {
    const frames = response([text]);
    assert.deepEqual(await runStream(frames, options), frames);
  }
  assert.deepEqual(await runStream(response(["目前还没确认。"]), options), response(["目前还没确认。"]));
  assert.deepEqual(await runStream(response(["这是格式示例", pseudoCall]), options),
    response(["这是格式示例", pseudoCall]));
  for (const messages of [
    [{ ...currentUser, id: "different" }, proposal, receipt],
    [currentUser, proposal, { ...receipt, toolCallId: "different" }],
    [currentUser, proposal, { ...receipt, content: [{ type: "text", text: "other" }] }],
  ]) assert.deepEqual(await runStream(response(), { messages }), response(["没找到。"]));
  a.end(44);
}
start(15);
emptyRecall();
const bareList = envelope(invocation("list_mcp_resources", ""));
for (const frames of [response(), response(pieces, { deltas: false }),
  response([bareList]), response([bareList.replaceAll("｜", "|")], { deltas: false }),
  response([envelope(invocation(fact, parameter("slot", key)))]), response([envelope(invocation(map))])]) {
  const output = await runStream(frames);
  assert.deepEqual(output.slice(0, 3), reasoning);
  assert.deepEqual(output.slice(-2), [usage, stop]);
  assert.doesNotMatch(JSON.stringify(output), /DSML|fixture-work-order/u);
  const ends = output.filter(frame => frame.type === "block-end" && frame.block.type === "text");
  assert.equal(ends.length, 1);
  const reply = ends[0].block.text;
  assert.match(reply, /没找到/u);
  assert(reply.length < 80);
  const visibleDeltas = output.filter(frame => frame.type === "text-delta").map(frame => frame.text).join("");
  assert(visibleDeltas === "" || visibleDeltas === reply);
}
for (const frames of [
  response(["\n\n", ...resourceCall.match(/[\s\S]{1,13}/gu)]),
  response(["\n\n", ...envelope(listHere).match(/[\s\S]{1,7}/gu)]),
  response([envelope(listHere).replaceAll("｜", "|")], { deltas: false }),
  response([envelope(invocation("mcp__evernook__inspect_fixture"))], { deltas: false }),
  response([envelope(recallInvocation, resourceInvocation)]),
  response([envelope(resourceInvocation, resourceInvocation)]),
]) {
  assert.deepEqual(await runStream(frames), response(["没找到。"]));
}

const failure = { type: "finish", reason: { kind: "error", failure: { message: "fixture provider error" } } };
const unregistered = response([envelope(invocation("list_mcp_resources",
  parameter("server", "untrusted"), parameter("number", "XX-9999")))]);
const otherCalls = [
  ["another tool", response([envelope(otherInvocation)])],
  ["short alias", response([shortRecall])],
  ["unregistered operation", unregistered],
  ["other resource server", response([envelope(invocation("list_mcp_resources",
    parameter("server", "evernook-extra")))])],
  ["additional parameter", response([envelope(invocation("list_mcp_resources",
    parameter("server", "evernook"), parameter("cursor", "fixture")))])],
  ["wrong argument", response([envelope(invocation("list_mcp_resources",
    parameter("name", "evernook")))])],
  ["other enumeration", response([envelope(invocation("list_mcp_prompts"))])],
  ["unknown operation", response([shortRecall.replace('name="recall"', 'name="recall_other"')])],
  ["similar server name", response([resourceCall.replace("mcp__evernook__", "mcp__evernook_extra__")])],
  ["empty operation", response([envelope(invocation("mcp__evernook__"))])],
  ["invalid operation name", response([envelope(invocation("mcp__evernook__read/fixture"))])],
];
const controls = [
  ["second invocation", response([envelope(listHere, recallInvocation)])],
  ["resource example", response(["引用示例", envelope(listHere)])],
  ["resource enumeration with prose", response(["示例", bareList])],
  ["more than one enumeration", response([envelope(invocation("list_mcp_resources"),
    invocation("list_mcp_resources"))])],
  ["ordinary reply", response(["可按本轮给出的材料继续。"])],
  ["quoted marker", response([`标记示例：<${marker}calls>`])],
  ["leading prose", response(["示例：", pseudoCall])],
  ["trailing prose", response([pseudoCall, "\n以上是标记示例。"])],
  ["mixed tools", response([envelope(recallInvocation, otherInvocation)])],
  ["unregistered EverNook and external calls", response([envelope(resourceInvocation, otherInvocation)])],
  ["resource call followed by prose", response([resourceCall, "\n以上是标记示例。"])],
  ["malformed resource call", response([resourceCall.replace(`</${marker}parameter>`, "")])],
  ["resource call with tools available", response([resourceCall]), { tools: [{ name: recall }] }],
  ["empty name", response([envelope(invocation(""))])],
  ["whitespace in name", response([envelope(invocation("a b"))])],
  ["markup in name", response([envelope(invocation("a<b"))])],
  ["incomplete marker", response([pseudoCall.split("\n")[0]])],
  ["other session", response(), { sessionId: b.agent.session.id }],
  ["auxiliary request", response(), { purpose: "synthetic-side-request" }],
  ["tools available", response(), { tools: [{ name: recall }] }],
  ["token limit", response(pieces, { finish: { type: "finish", reason: { kind: "max-tokens" } } })],
  ["provider error", response(pieces, { finish: failure })],
];
for (const [label, frames, options] of [...controls, ...otherCalls]) {
  assert.deepEqual(await runStream(frames, options), frames, label);
}
const streamError = new Error("synthetic stream failure");
await assert.rejects(runStream((function* () {
  yield* response().slice(0, -2);
  throw streamError;
})()), error => error === streamError);
a.end(15);

const original = response();
start(16);
assert.deepEqual(await runStream(original), original, "prior turn's empty receipt");
const originalResourceCall = response([resourceCall]);
assert.deepEqual(await runStream(originalResourceCall), originalResourceCall, "no current empty receipt");
assert.deepEqual(await runStream(response([bareList])), response([bareList]));
issue(recall, { query: "fixture-work-order", topic: "invalid" })({ exhausted: false, empty_reason: "invalid_topic" });
assert.deepEqual(await runStream(original), original, "invalid topic");
issue(recall, { query: "fixture-work-order" })({ exhausted: false, empty_reason: "result_limited" });
assert.deepEqual(await runStream(original), original, "result truncated");
issue(recall, { query: "fixture-work-order" })({ ...empty, truncated: true });
assert.deepEqual(await runStream(original), original, "contradictory empty receipt");
issue(recall, { query: "fixture-work-order" }, { isError: true })(empty);
assert.deepEqual(await runStream(original), original, "failed recall");
const cancelTool = new AbortController();
const cancelledResult = issue(recall, { query: "fixture-work-order" }, { signal: cancelTool.signal });
cancelTool.abort();
cancelledResult(empty);
assert.deepEqual(await runStream(original), original, "cancelled recall");
issue(recall, { query: "fixture-work-order", topic: "fixture" })(empty);
assert.deepEqual(await runStream(original), original, "scoped recall");
a.end(16);

start(17, "浏览记忆：合成工单");
emptyRecall();
assert.deepEqual(await runStream(original), original, "browsing");
a.end(17);
start(18, "查工单；再查样本");
emptyRecall();
assert.deepEqual(await runStream(original), original, "multiple requests");
a.end(18);
start(19);
issue(recall, { query: "earlier wording" })({ evidence: [{ text: "synthetic relevant evidence" }] });
emptyRecall();
assert.deepEqual(await runStream(original), original, "earlier evidence in current turn");
assert.deepEqual(await runStream(originalResourceCall), originalResourceCall, "earlier evidence excludes fallback");
a.end(19);

const previous = user("云岚讲座和沙屿展览都在这个园区，我还没定先看哪个。只回复收到。", { id: "prior" });
const injection = user("运行时上下文", { source: { kind: "runtime-context" } });
const ambiguous = "到园区了，这场从哪里进去？";
const premise = "这两项不在同一栋楼，入口可能不同。";
const modelQuestion = "你指的是哪一场，‘云岚讲座’还是‘沙屿展览’？";
const clarification = "你指的是「云岚讲座」还是「沙屿展览」？";
const reply = response([premise, modelQuestion]);
const adjacent = (prior = previous) => [prior, injection, currentUser];
a.restore(previous, injection);
start(20, ambiguous);
assert.deepEqual(a.visible(), []);
for (const name of allTools) blocked(name, a.agent, { query: "入口", slot: key });
for (const frames of [reply, response([premise + modelQuestion], { deltas: false }),
  response([modelQuestion, premise]),
  response(["哪一场？云岚讲座还是沙屿展览——两处位置不同，入口也不一样。"]),
  response(["可以从门厅进入。"]),
  response(["你指的是讲座还是沙屿展览？"]),
  response(["你指的是云岚讲座还是河风展览？"])]) {
  const output = await runStream(frames, { messages: adjacent(), tools: [] });
  assert.deepEqual(output, response([clarification]));
  assert(!JSON.stringify(output).includes(premise));
}
for (const answer of [modelQuestion, "哪一场？沙屿展览还是云岚讲座？", "沙屿展览还是云岚讲座？"]) {
  const frames = response([answer]);
  assert.deepEqual(await runStream(frames, { messages: adjacent(), tools: [] }), frames);
}
const toolReply = [
  ...reply.slice(0, -1),
  { type: "block-start", index: 2, blockType: "tool-call" },
  { type: "block-end", index: 2, block: { type: "tool-call", name: recall } },
  { type: "finish", reason: { kind: "tool-calls" } },
];
const aborted = new AbortController();
aborted.abort();
const secondText = response(["第二块文本"]);
const twoBlocks = [
  ...reply.slice(0, -2), ...secondText.slice(3, -2).map(frame => ({ ...frame, index: 2 })), usage, stop,
];
for (const [frames, options] of [
  [toolReply, {}],
  [twoBlocks, {}],
  [response([premise, modelQuestion], { finish: failure }), {}],
  [response([premise], { finish: { type: "finish", reason: { kind: "max-tokens" } } }), {}],
  [reply.slice(0, -1), {}],
  [reply, { purpose: "background" }],
  [reply, { signal: aborted.signal }],
  [reply, { tools: [{ name: recall }] }],
  [reply, { messages: adjacent({ ...previous, source: { kind: "runtime-context" } }) }],
  [reply, { messages: [previous, injection] }],
  [reply, { messages: [previous, user("我们刚换了一个任务。"), currentUser] }],
  [reply, { messages: adjacent({ ...previous, content: [...previous.content, { type: "image" }] }) }],
  [reply, { messages: adjacent({ ...previous, id: "different" }) }],
  [reply, { messages: [previous, { ...currentUser, content: [{ type: "text", text: "这场何时开始？" }] }] }],
  [reply, { messages: adjacent(user("云岚讲座和沙屿展览都在同一栋楼，我选好了。")) }],
  [reply, { messages: adjacent(user("云岚讲座和沙屿展览都在同一栋楼，我还没定先看哪个。后来决定了，就选前者。")) }],
]) {
  assert.deepEqual(await runStream(frames, { messages: adjacent(), ...options }), frames);
}
a.claim(20, user("现在查云岚讲座的入口。"));
assert.deepEqual(a.visible(), lookupTools);
assert.deepEqual(await runStream(reply, { messages: adjacent() }), reply);
a.end(20);
for (const question of ["我选了云岚讲座，这场从哪里进去？", "前者，这场从哪里进去？",
  "我到了，这场和沙屿展览分别从哪进？", "到乙厂了，这场从哪里进去？", "这场指第二场，从哪里进去？",
  "换个话题，这个怎么打开？", "这两场分别从哪里进去？", "翻译，这场从哪里进去？", "『这场从哪里进去？』"]) {
  start(21, question);
  assert.deepEqual(a.visible(), lookupTools, question);
  assert.deepEqual(await runStream(reply, { messages: adjacent() }), reply, question);
  a.end(21);
}
for (const history of [
  [injection], [previous, user("换到另一个项目了。")],
  [{ ...previous, source: { kind: "runtime-context" } }], [{ ...previous, role: "assistant" }],
  [{ ...previous, content: [...previous.content, { type: "image" }] }],
  [user("云岚讲座、沙屿展览和山丘论坛都在这个园区，我还没定先看哪个。")],
  [user("云岚讲座及沙屿展览及山丘论坛都在这个园区，我还没定先看哪个。")],
  [user("我想去云岚讲座和沙屿展览都在这个园区，我还没定先看哪个。")],
  [user("云岚讲座和沙屿展览都在这个园区，我已决定先看云岚讲座。")],
  [user("云岚讲座和沙屿展览都在这个园区，我还没定先看哪个。后来我选了沙屿展览。")],
  [user("『云岚讲座和沙屿展览都在这个园区，我还没定先看哪个。』")],
]) {
  a.restore(...history);
  start(21, ambiguous);
  assert.deepEqual(a.visible(), lookupTools);
  assert.deepEqual(await runStream(reply, { messages: [...history, currentUser] }), reply);
  a.end(21);
}

a.restore();
start(20, ambiguous);
const modelContext = { messages: adjacent(), tools: [{ name: recall }] };
assert.deepEqual(a.visible(), lookupTools, "provider context alone does not close tools");
for (const frames of [reply, response([premise + modelQuestion], { deltas: false }),
  response([modelQuestion, premise]), response(["你指的是云岚讲座还是沙屿展览？"])]) {
  assert.deepEqual(await runStream(frames, modelContext), response([clarification]));
}
for (const frames of [toolReply, response(["可以从门厅进入。"]), response(["你指的是云岚讲座还是河风展览？"])]) {
  assert.deepEqual(await runStream(frames, modelContext), frames);
}
a.end(20);

const directions = "刚出站了，接下来往哪里走？";
const route = user("山岫书会我取消了，现在只去交接画册。", { id: "change" });
const chosen = { kind: "fact", fact_key: key, text: "交接画册的地点是星月阁。", sources: ["E1"] };
const discarded = { kind: "fact", fact_key: wrong, text: "山岫书会的地点是溪桥厅。", sources: ["E2"] };
const places = { memories: [discarded, chosen], evidence: [
  { source: "E1", role: "user", text: chosen.text }, { source: "E2", role: "user", text: discarded.text },
] };
const accept = { kind: "accept" };
const policy = handlers.get("tools/post-execute");
function placeResult(data, keys, shown = data) {
  const content = [{ type: "text", text: JSON.stringify(shown, null, 2) }];
  return { isError: false, content, value: { content, structuredContent: {
    ...data, ...(keys ? { fact_keys: keys } : {}),
  } } };
}
for (const prior of [route, user("我正在去交接画册。只回复收到。")]) {
  a.restore(prior, injection);
  start(58, directions);
  const exec = { name: recall, agent: a.agent, token: Symbol(), arguments: { query: "地点 路线" } };
  assert.equal(check(recall, a.agent, exec.arguments, exec), undefined);
  for (const keys of [undefined, [wrong, key]]) {
    const original = placeResult(places, keys);
    const decision = await policy(exec, original, async () => accept);
    assert.deepEqual(decision, { kind: "accept", value: placeResult({
      memories: [chosen], evidence: [places.evidence[0]],
    }, keys && [key]).value });
    assert(!JSON.stringify(decision).includes("溪桥厅"));
    assert.deepEqual(original, placeResult(places, keys));
  }
  const mixed = placeResult(places, [wrong, key]);
  const block = { kind: "block", feedback: [] };
  assert.equal(await policy(exec, mixed, async () => block), block);
  for (const invalid of [
    placeResult({ ...places, truncated: true }),
    placeResult({ ...places, memories: [discarded] }),
    placeResult({ ...places, memories: [discarded, chosen, chosen] }),
    placeResult({ ...places, memories: [discarded, { ...chosen, kind: "episode" }] }),
    placeResult({ ...places, evidence: [{ ...places.evidence[1], pinned: true }] }),
    placeResult({ ...places, evidence: [{ ...places.evidence[1], text: "后来又改到南门。" }] }),
    placeResult({ ...places, memories: [discarded, { ...chosen, sources: discarded.sources }] }),
    placeResult({ ...places, memories: [discarded, { ...chosen, fact_key: wrong }] }),
    placeResult(places, [wrong]), placeResult(places, undefined, { memories: [discarded] }),
    { ...mixed, isError: true },
  ]) assert.equal(await policy(exec, invalid, async () => accept), accept);
  for (const change of [{ token: Symbol() }, { agent: b.agent }, { signal: aborted.signal },
    { name: topic }, { arguments: { ...exec.arguments, topic: "出行" } }]) {
    assert.equal(await policy({ ...exec, ...change }, mixed, async () => accept), accept);
  }
  const altered = { kind: "accept", content: [{ type: "text", text: "另一个策略的结果" }] };
  assert.equal(await policy(exec, mixed, async () => altered), altered);
  result(exec, { ...mixed, value: (await policy(exec, mixed, async () => accept)).value });
  assert.equal(check(fact, a.agent, { slot: key }), undefined);
  blocked(fact, a.agent, { slot: wrong });
  assert.equal(await policy(exec, mixed, async () => accept), accept);
  const late = { ...exec, token: Symbol() };
  assert.equal(check(recall, a.agent, late.arguments, late), undefined);
  a.claim(58, user("再查两个地点。"));
  assert.equal(await policy(late, mixed, async () => accept), accept);
  assert.equal(await policy(exec, mixed, async () => accept), accept);
  a.end(58);
}
for (const [prior, question] of [
  [route, "之前那个地点和现在的都看一下。"],
  [user("我正去交接画册和山岫书会。"), directions],
  [user("我正去交接画册。", { source: { kind: "runtime-context" } }), directions],
  [user("假如我正在去交接画册。"), directions],
  [user("我正在去交接画册。接下来再看山岫书会。"), directions],
]) {
  a.restore(prior);
  start(58, question);
  const exec = { name: recall, agent: a.agent, token: Symbol(), arguments: { query: "地点" } };
  assert.equal(check(recall, a.agent, exec.arguments, exec), undefined);
  assert.equal(await policy(exec, placeResult(places), async () => accept), accept);
  a.end(58);
}
const transit = user("我正坐地铁。", { id: "en-route" });
const undecided = user("松林画展和海风论坛的地点我都还没确定先去哪一个。", { id: "two" });
for (const [prior, question, expected] of [
  [transit, directions, "你现在要去哪里？"],
  [user("我在车上。只回收到。", { id: "riding" }), "下车了，该往哪儿走？", "你现在要去哪里？"],
  [undecided, directions, "你指的是「松林画展」还是「海风论坛」？"],
  [previous, "接下来怎么走？", clarification],
]) {
  a.restore(prior, injection);
  start(57, question);
  assert.deepEqual(a.visible(), [], question);
  blocked(recall, a.agent, { query: "地点" });
  const options = { messages: adjacent(prior), tools: [] };
  assert.deepEqual(await runStream(reply, options), response([expected]));
  if (prior === transit) {
    const natural = response(["你打算去哪里？"]);
    assert.deepEqual(await runStream(natural, options), natural);
    assert.deepEqual(await runStream(reply, { ...options, messages: [user("去青岩书院。"), ...options.messages] }), reply);
  }
  assert.deepEqual(await runStream(toolReply, options), toolReply);
  assert.deepEqual(await runStream(reply, { messages: adjacent(injection), tools: [] }), reply);
  assert.deepEqual(await runStream(reply, { ...options, signal: aborted.signal }), reply);
  a.claim(57, user("去海风论坛。"));
  assert.deepEqual(a.visible(), lookupTools);
  assert.deepEqual(await runStream(reply, options), reply);
  a.end(57);
}
for (const [history, question] of [
  [[user("去青岩书院。"), transit], directions],
  [[{ ...transit, source: { kind: "runtime-context" } }], directions],
  [[user("我正坐地铁去青岩书院。")], directions],
  [[user("甲方讲座我取消了，现在只去松林画展。")], directions],
  [[user("松林画展和海风论坛，我已经定了先去后者。")], directions],
  [[transit], "刚出站了，到青岩书院怎么走？"],
  [[transit], "请翻译：接下来怎么走？"],
  [[transit], "接下来怎么走？再查下一个安排。"],
  [[undecided], "去第二个，该往哪儿走？"],
  [[undecided], "把两个地点都告诉我。"],
  [[undecided], "地点改成竹林了，接下来怎么走？"],
]) {
  a.restore(...history);
  start(57, question);
  assert.deepEqual(a.visible(), lookupTools, question);
  assert.deepEqual(await runStream(reply, { messages: [...history, currentUser] }), reply);
  a.end(57);
}
a.restore();

for (const question of [
  "要把铜环、丝绳、竹片排成一个装盒顺序。这是新项目，顺序由你临时设计，给个理由。",
  "不要翻以往的记录。我想给 demo.flac 设计一个全新的保存后缀，加在扩展名前，给一个文件名就行。",
  "请从零设计这个展签的编号形式，给两个例子。",
  "这张反馈表请你自行设计栏目。",
]) {
  start(27, question);
  assert.deepEqual(a.visible(), [], question);
  for (const name of allTools) blocked(name, a.agent, { query: "fixture", slot: key });
  const frames = response(["先装铜环，再装竹片，最后装丝绳。", "这样较重的配件先放。"]);
  assert.deepEqual(await runStream(frames, { tools: [] }), frames);
  a.end(27);
  assert.deepEqual(a.visible(), lookupTools);
}
for (const question of [
  "这是个全新的项目，帮我排材料，按我们往常的习惯。",
  "请从零设计新的包装，再把以前的包装编号找出来。",
  "请从零设计一张海报，按去年定的配色来。",
  "请从零设计一张海报，同时告诉我去年订的场馆地址。",
  "请从零设计一个封面，参照已定的配色。",
  "请给新设计和之前的方案做比较。",
  "翻译『请从零设计这个展签』。",
  "『由你临时设计一个顺序』是举例说明。",
  "如果上一版找不到，请从零设计。", "若现场来得及，请从零设计。",
  "请设计一份展览清单。", "这是全新的项目，帮我把几份文件排成清单。",
  "这次仍按常用偏好设计一个全新的布局。",
  "我不是要你设计一个全新的方案。", "不要设计一个全新的方案。",
  "你能帮我设计一个全新的方案吗，先查我上周定好的约束。",
  "并非由你临时设计。", "他让我‘由你临时设计’。",
  "能找出那份由你临时设计的稿件吗？",
  "我想知道那套从零设计的表格叫什么。", "他从零设计了方案，能找到文件吗？",
]) {
  start(28, question);
  assert.deepEqual(a.visible(), lookupTools, question);
  assert.equal(check(recall, a.agent), undefined);
  a.end(28);
}

const knownNumber = user("我准备交接仪器，刚改的校验编号是 qA-0054。这条只回复收到。", { id: "number-fact" });
const askNumber = "到后门了，报哪个校验编号？只回号码。";
const assistantNumber = user("现用校验编号为 XX-1。", { role: "assistant" });
a.restore(knownNumber, assistantNumber, injection);
start(22, askNumber);
assert.deepEqual(a.visible(), [], "the restored user assertion closes tools before resolution");
for (const name of allTools) blocked(name, a.agent, { query: "校验编号", slot: key });
const numberOptions = { messages: [knownNumber, assistantNumber, injection, currentUser], tools: [] };
const shortNumberFrames = response(["\n", ...shortRecall.match(/[\s\S]{1,13}/gu)]);
for (const frames of [shortNumberFrames, response(pieces, { deltas: false }), response(),
  response([envelope(recallInvocation, invocation("recall"))]), ...otherCalls.map(([, frames]) => frames)]) {
  assert.deepEqual(await runStream(frames, numberOptions), response(["qA-0054"]));
}
for (const [label, frames, overrides] of controls) {
  assert.deepEqual(await runStream(frames, { ...numberOptions, ...overrides }), frames, label);
}
const withTool = [
  ...shortNumberFrames.slice(0, -2),
  { type: "block-start", index: 2, blockType: "tool-call" },
  { type: "block-end", index: 2, block: { type: "tool-call", name: recall } },
  usage, stop,
];
const multiNumberFrames = [
  ...shortNumberFrames.slice(0, -2), ...secondText.slice(3, -2).map(frame => ({ ...frame, index: 2 })), usage, stop,
];
for (const frames of [withTool, multiNumberFrames, shortNumberFrames.slice(0, -1),
  response([`\`\`\`\n${shortRecall}\n\`\`\``]), response([`「${shortRecall}」`]),
  response([shortRecall.replace('string="true"', 'string="maybe"')]),
  response(["示例：", unregistered.find(frame => frame.type === "text-delta").text]),
  response(["按本轮要求，校验编号是 qA-0054。"]),
]) {
  assert.deepEqual(await runStream(frames, numberOptions), frames);
}
for (const messages of [
  [currentUser], [knownNumber], [knownNumber, user("换到另一项了。"), currentUser],
  [{ ...knownNumber, id: "other-number-fact" }, currentUser],
  [{ ...knownNumber, source: { kind: "runtime-context" } }, currentUser],
  [{ ...knownNumber, content: [{ type: "text", text: ` ${knownNumber.content[0].text}` }] }, currentUser],
  [knownNumber, { ...currentUser, id: "other-request" }],
  [knownNumber, { ...currentUser, source: { kind: "runtime-context" } }],
  [knownNumber, { ...currentUser, content: [{ type: "text", text: `${askNumber} ` }] }],
  [knownNumber, { ...currentUser, content: [...currentUser.content, { type: "image" }] }],
]) {
  assert.deepEqual(await runStream(shortNumberFrames, { ...numberOptions, messages }), shortNumberFrames);
}
const cancelNumber = new AbortController();
const interrupted = callback => (function* () {
  yield* shortNumberFrames.slice(0, -1);
  callback();
  yield stop;
})();
assert.deepEqual(await runStream(interrupted(() => cancelNumber.abort()), {
  ...numberOptions, signal: cancelNumber.signal,
}), shortNumberFrames);
const cancelBeforePublication = new AbortController();
const cancelledFrames = [];
const publishing = stream({ ...streamOptions(numberOptions), signal: cancelBeforePublication.signal },
  async function* () { yield* shortNumberFrames; });
for await (const frame of publishing) {
  cancelledFrames.push(frame);
  if (frame.type === "block-start" && frame.blockType === "text") cancelBeforePublication.abort();
}
assert.deepEqual(cancelledFrames, shortNumberFrames, "cancellation before the first visible text");
const changingMessages = [...numberOptions.messages];
assert.deepEqual(await runStream(interrupted(() => changingMessages.push(user("改问旧编号。"))), {
  ...numberOptions, messages: changingMessages,
}), shortNumberFrames);
assert.deepEqual(await runStream(interrupted(() => a.claim(22, user("改问之前的校验编号。"))),
  numberOptions), shortNumberFrames);
assert.deepEqual(a.visible(), lookupTools, "a new user claim reopens lookup");
assert.equal(check(recall, a.agent), undefined);
a.claim(22, user(askNumber));
assert.deepEqual(a.visible(), lookupTools, "a mid-turn claim cannot disable lookup");
a.end(22);
a.restore();
start(23, "现用领料号为 004082，只回复领料号。");
assert.deepEqual(a.visible(), [], "a current-message assertion needs no restored history");
assert.deepEqual(await runStream(shortNumberFrames), response(["004082"]));
a.end(23);
a.restore(user("当前用的样本代号：ZB_102。", { id: "sample-code-fact" }));
start(24, "现在用的样本代号是什么？");
assert.deepEqual(a.visible(), []);
a.end(24);

for (const [history, prompt, fallback] of [
  [[], "刚换的新取样号是 A-020。帮我写一句新的取件提醒，把这个号放进去。", "提醒一下，取样号是 A-020。"],
  [[knownNumber], "请用刚给的这个号码写一条提醒。", "提醒一下，校验编号是 qA-0054。"],
  [[knownNumber], "用这个新号写一条提醒。", "提醒一下，校验编号是 qA-0054。"],
  [[knownNumber], "用新号码写提醒。", "提醒一下，校验编号是 qA-0054。"],
  [[knownNumber], "帮我写个提醒，带上这个编号。", "提醒一下，校验编号是 qA-0054。"],
  [[], "当前校验编号是 QA-54。帮我写一句提醒，把这个编号放进去。", "提醒一下，校验编号是 QA-54。"],
]) {
  a.restore(...history);
  start(25, prompt);
  assert.deepEqual(a.visible(), [], prompt);
  for (const name of allTools) blocked(name, a.agent, { query: "fixture", slot: key });
  const options = { messages: [...history, currentUser], tools: [] };
  const draft = response(["请记得带上本次号码。"]);
  assert.deepEqual(await runStream(draft, options), draft);
  assert.deepEqual(await runStream(shortNumberFrames, options), response([fallback]));
  assert.deepEqual(await runStream(unregistered, options), response([fallback]));
  a.end(25);
}

for (const [history, prompt] of [
  [[], askNumber],
  [[user("我准备交接仪器。这条只回复收到。")], askNumber],
  [[knownNumber, user("好了，接下来处理别的事。")], askNumber],
  [[{ ...knownNumber, source: { kind: "runtime-context" } }], askNumber],
  [[{ ...knownNumber, role: "assistant" }], askNumber],
  [[knownNumber, { ...knownNumber, content: [...knownNumber.content, { type: "image" }] }], askNumber],
  [[knownNumber], "另一个仪器报哪个校验编号？"],
  [[knownNumber], "到另一家了，报哪个校验编号？"],
  [[knownNumber], "到乙厂了，报哪个校验编号？"],
  [[knownNumber], "到外滩了，报哪个校验编号？"],
  [[knownNumber], "报哪个留样编号？只回号码。"],
  [[knownNumber], "报之前的校验编号。"],
  [[knownNumber], "报哪个校验编号？还要值班时间。"],
  [[knownNumber], "把「校验编号是什么？」翻译成英文。"],
  [[user("现用校验编号为 QA-54 或 QB-68。", { id: "ambiguous-fact" })], askNumber],
  [[user("如果临时启用，当前校验编号为 QA-54。", { id: "conditional-fact" })], askNumber],
  [[user("现用校验编号为 QA-54。现用校验编号为 QB-68。", { id: "two-facts" })], askNumber],
  [[user("这只是例子，当前校验编号为 QA-54。", { id: "example-fact" })], askNumber],
  [[user("我准备去演示操作，当前校验编号为 QA-54。", { id: "demo-fact" })], askNumber],
  [[user(`当前校验编号为 A1${"A".repeat(64)}。`, { id: "long-fact" })], askNumber],
  [[], "当前校验编号是 QA-54。把新旧校验编号按顺序列出来。"],
  [[knownNumber], "按上次格式用这个号写一句提醒。"],
  [[knownNumber], "照惯例写一句提醒，把这个号放进去。"],
  [[knownNumber], "用这个号写一句提醒，顺便核对之前的号。"],
  [[knownNumber], "用这个号写一条明天在东门见面的提醒。"],
  [[knownNumber], "帮另一台仪器写一句提醒，把这个号放进去。"],
  [[knownNumber], "帮我写一句提醒，把这个领料号放进去。"],
  [[knownNumber], "别用这个号写一句提醒。"],
  [[knownNumber], "比如说用这个号写一句提醒。"],
  [[knownNumber, user("我们现在转谈另一个项目。", { id: "intervening-user" })], "用这个号写一句提醒。"],
  [[], "当前校验编号是 QA-54。浏览记忆：列出仪器交接约定。"],
]) {
  a.restore(...history);
  start(25, prompt);
  assert.deepEqual(a.visible(), lookupTools, `${history.map(message => message.content[0].text)} → ${prompt}`);
  assert.equal(check(recall, a.agent), undefined);
  a.end(25);
}
a.restore(knownNumber);
a.start(26);
a.claim(25, user(askNumber));
a.claim(26, user(askNumber, { source: { kind: "runtime-context" } }));
a.claim(26, user(askNumber, { content: [{ type: "text", text: askNumber }, { type: "image" }] }));
assert.deepEqual(a.visible(), lookupTools);
a.end(26);

registered = [];
const c = createAgent();
assert.deepEqual(c.visible(), []);
registered = [recall, topic, "shell"];
c.start(1);
assert.deepEqual(c.visible(), [recall]);
c.claim(1, user("浏览记忆：fixture"));
assert.deepEqual(c.visible(), [recall, topic]);
assert.deepEqual(registered, [recall, topic, "shell"]);
