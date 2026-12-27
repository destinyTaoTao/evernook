// Run the shipped scripts without a browser, network, real clipboard or ledger.
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {setImmediate as settled} from "node:timers/promises";
import vm from "node:vm";

function element() {
  const listeners = {};
  return {
    value:"", options:[], children:[], dataset:{}, style:{}, classList:{add(){}, remove(){}, toggle(){}},
    addEventListener(event, fn) { listeners[event] = fn; },
    fire(event) { return listeners[event]({preventDefault(){}}); },
    add(){}, setAttribute(){}, removeAttribute(){}, focus(){}, scrollIntoView(){}, contains(){ return false; },
    get childNodes() { return this.children; },
    cloneNode(){ return element(); }, insertBefore(){}, click(){}, remove(){},
    append(...items) { this.children.push(...items); },
    replaceChildren(...items) { this.children = items; },
    querySelectorAll() { return []; },
    querySelector(selector) { return selector === "mark" ? null : element(); }
  };
}

function page() {
  const elements = {};
  const el = id => elements[id] ??= element();
  const document = {
    documentElement:element(), body:element(), activeElement:element(), getElementById:el,
    createElement:element, createElementNS:element, createTextNode:String, createDocumentFragment:element,
    querySelectorAll:()=>[], querySelector:element, addEventListener(){}
  };
  const ctx = vm.createContext({
    document, window:element(), navigator:{}, Option:class {}, TextEncoder, AbortController, AbortSignal,
    location:{hash:"#test"}, sessionStorage:{setItem(){}}, history:{replaceState(){}},
    setTimeout(){}, setInterval(){}, clearTimeout(){}, requestAnimationFrame(){}
  });
  const run = code => vm.runInContext(code, ctx);
  const load = path => run(readFileSync(new URL("../" + path, import.meta.url), "utf8"));
  return {el, ctx, run, load};
}

const result = (page, status = 200) => ({ok:status === 200, status, json:async()=>page});
const memory = {id:"m:test", type:"memory", kind:"episode", label:"withdrawn", text:"withdrawn"};
const graph = (checkpoint, nodes) => ({checkpoint, nodes, edges:[]});

function viewer() {
  const {el, ctx, run, load} = page();
  el("graph-view").hidden = el("records").hidden = true;
  const server = {stamp:"A", posts:0, exports:0, query:()=>result(graph("A", [memory]))};
  ctx.getComputedStyle = () => ({getPropertyValue:()=>""});
  ctx.XMLSerializer = class { serializeToString() { return "<svg/>"; } };
  ctx.Blob = Blob;
  ctx.URL = {createObjectURL() { server.exports++; return "blob:test"; }};
  ctx.fetch = async (url, options) => {
    if (url === "/overview") {
      const stamp = server.stamp;
      if (options.headers["If-None-Match"] === stamp) return result(null, 304);
      return {...result({checkpoint:stamp, pending_total:0}), headers:{get:()=>stamp}};
    }
    assert.equal(url, "/query");
    server.posts++;
    return server.query(JSON.parse(options.body));
  };
  for (const script of ["watch", "explorer", "graph"]) load("apps/cli/web/" + script + ".js");
  run('data = {checkpoint:"A"}; overviewEtag = "A"');
  return {el, run, server, tick:()=>run("refresh()")};
}

for (const view of ["graph", "memories", "evidence_detail"]) {
  test(view + " ignores the late pre-withdrawal response even if subsequent polls are 304", async () => {
    const {run, el, server, tick} = viewer();
    let resolveOld;
    server.query = () => new Promise(resolve => { resolveOld = resolve; });
    if (view === "graph") run('showView("graph")');
    else if (view === "memories") run('explorer.open({resource:"memories"})');
    else run('explorer.open({resource:"evidence_detail", id:"test"})');
    server.stamp = "B";
    server.query = () => view === "graph" ? result(graph("B", [])) :
      view === "memories" ? result({checkpoint:"B", items:[], total:0}) : result({error:"item_unavailable"}, 400);
    await tick();
    const old = view === "graph" ? graph("A", [memory]) : view === "memories" ?
      {checkpoint:"A", items:[memory], total:1} : {checkpoint:"A", text:"withdrawn", id:"test", role:"user"};
    resolveOld(result(old));
    await settled();
    await tick();
    await tick();
    assert.equal(server.posts, 2);
    assert.doesNotMatch(JSON.stringify(el(view === "graph" ? "graph-svg" : "catalog-results")), /withdrawn/);
    if (view === "evidence_detail") assert.match(el("catalog-info").textContent, /不可见/);
  });
}

test("failed graph refresh removes old content and retries on 304", async () => {
  const {run, el, server, tick} = viewer();
  await run('showView("graph")');
  assert.match(JSON.stringify(el("graph-svg")), /withdrawn/);
  server.stamp = "B";
  server.query = () => result(null, 503);
  await tick();
  assert.doesNotMatch(JSON.stringify(el("graph-svg")), /withdrawn/);
  assert.equal(el("graph-export").disabled, true);
  server.query = () => result(graph("B", [{...memory, label:"updated"}]));
  await tick();
  assert.match(JSON.stringify(el("graph-svg")), /updated/);
  assert.equal(el("graph-export").disabled, false);
  await tick();
  assert.equal(server.posts, 3);
});

test("transient detail failure retries on 304, then stops once current", async () => {
  const {run, el, server, tick} = viewer();
  server.query = () => result(null, 503);
  run('explorer.open({resource:"evidence_detail", id:"test"})');
  await settled();
  assert.match(el("catalog-info").textContent, /未能读取/);
  server.query = () => result({checkpoint:"A", id:"test", text:"recovered", role:"user"});
  await tick();
  assert.match(JSON.stringify(el("catalog-results")), /recovered/);
  await tick();
  assert.equal(server.posts, 2);
});

test("export checks visibility again before creating a file", async () => {
  const {run, el, server} = viewer();
  await run('showView("graph")');
  server.stamp = "B";
  server.query = () => result(graph("B", []));
  await el("graph-export").fire("click");
  assert.equal(server.exports, 0);
  assert.equal(el("graph-export").disabled, true);
  assert.doesNotMatch(JSON.stringify(el("graph-svg")), /withdrawn/);
});

test("an unchanged graph is exportable without fetching it again", async () => {
  const {run, el, server} = viewer();
  await run('showView("graph")');
  await el("graph-export").fire("click");
  assert.equal(server.posts, 1);
  assert.equal(server.exports, 1);
});

test("an evidence anchor with no memory edges remains visible", async () => {
  const {run, el, server} = viewer();
  server.query = args => result(args.focus_id ? {...graph("A", [
    {type:"evidence", id:"e:only", raw_id:"only", label:"standalone", text:"standalone"}
  ]), focus:"e:only"} : graph("A", []));
  await run('memoryGraph.open("e:only")');
  assert.equal(server.posts, 1);
  assert.equal(el("graph-view").hidden, false);
  assert.match(JSON.stringify(el("graph-svg")), /standalone/);
  assert.equal(el("graph-inspector").hidden, false);
});

test("desktop icons do not shadow action buttons", () => {
  const html = readFileSync(new URL("../apps/desktop/ui/index.html", import.meta.url), "utf8");
  const ids = Array.from(html.matchAll(/\sid="([^"]+)"/g), match => match[1]);
  assert.deepEqual([...new Set(ids)], ids);
  for (const [, name] of html.matchAll(/<use href="#([^"]+)"/g)) assert.ok(ids.includes(name));
});

async function desktop(invoke, captureStatus = () => ({running:false})) {
  const {ctx, el, run, load} = page();
  el("compose").elements = {privacy:Object.assign([], {value:"normal"})};
  el("pair").elements = {capture:Object.assign([], {value:"off"})};
  const sections = ["write", "review", "models", "agents", "device"].map(id => Object.assign(el(id), {id, hidden:id !== "write"}));
  ctx.document.querySelectorAll = selector => selector === "main section" ? sections : [];
  el("discard").showModal = function () { this.open = true; };
  el("discard").close = function () { this.open = false; this.onclose?.(); };
  el("review-state").value = "pending";
  let nonce = 0;
  ctx.URL = URL;
  ctx.crypto = {getRandomValues:array=>array.fill(++nonce)};
  ctx.window.__TAURI__ = {event:{listen(){}}, core:{async invoke(command, {action}) {
    assert.equal(command, "manage");
    if (action.op === "ready") return {};
    if (action.op === "start") return {root:"test", port:1, version:"test"};
    if (action.op === "capture_status") return captureStatus();
    return invoke(JSON.parse(JSON.stringify(action)));
  }}};
  for (const script of ["models", "review", "desktop"]) load("apps/desktop/ui/" + script + ".js");
  await settled();
  return {el, run, ctx};
}

test("a delayed capture heartbeat cannot supersede the receipt for saving model settings", async () => {
  const calls = [];
  let follow, finish, config = {mode:"off", model:"", base_url:"", key_env:"", at:"21:00"};
  const {el, run} = await desktop(async ({op, consent, ...args}) => {
    calls.push(op);
    if (op === "configure") {
      await new Promise(resolve => { finish = resolve; });
      config = args;
    }
    return {config, jobs:{}, recent:[], running:false};
  }, () => follow || {running:true});
  run('page("models")');
  await settled();
  el("model-mode").value = "remote";
  el("model-name").value = "test";
  el("model-micro").checked = true;
  el("model-url").value = "https://example.invalid/v1";
  el("model-form").oninput({target:el("model-name")});
  el("model-consent").checked = true;
  el("model-form").oninput({target:el("model-consent")});
  let release;
  follow = new Promise(resolve => { release = resolve; });
  const pending = run("heartbeat()");
  const saving = el("model-form").onsubmit(submit);
  release({running:true});
  await pending;
  finish();
  await saving;
  assert.deepEqual(calls, ["model_status", "configure"]);
  assert.equal(el("model-consent").checked, false);
  assert.equal(el("model-restore").hidden, true);
  assert.match(el("model-status").textContent, /已保存/);
});

test("the owner preserves private drafts and dirty settings but drops remote consent across pauses", async () => {
  const calls = [];
  const {el, run} = await desktop(action => {
    calls.push(action.op);
    if (action.op === "quit") return {};
    return {config:{mode:"off", model:"", base_url:"", key_env:"", at:"21:00"}, jobs:{}, recent:[]};
  });
  el("compose").elements.privacy.value = "private";
  el("text").value = "不应写盘";
  run('page("models")');
  await settled();
  el("model-mode").value = "remote";
  el("model-name").value = "example-unsaved";
  el("model-form").oninput({target:el("model-name")});
  el("model-consent").checked = true;
  el("model-form").oninput({target:el("model-consent")});
  run('page("write"); page("models")');
  await settled();
  assert.equal(el("model-name").value, "example-unsaved");
  assert.equal(el("model-consent").checked, false);
  assert.equal(el("model-save").disabled, true);
  run('offline("core_stopped")');
  await el("retry").onclick();
  assert.equal(el("model-name").value, "example-unsaved");
  run("requestQuit()");
  assert.equal(el("discard").open, true);
  assert.match(el("discard-reason").textContent, /手记.*模型/);
  el("back").onclick();
  assert.equal(el("models").hidden, false);
  assert.equal(el("text").value, "不应写盘");
  assert.equal(el("compose").elements.privacy.value, "private");
  el("model-restore").onclick();
  await el("leave").onclick();
  assert.equal(el("model-name").value, "");
  assert.equal(el("model-mode").value, "off");
  run("requestQuit()");
  await el("leave").onclick();
  assert.deepEqual(calls.filter(op => op !== "model_status"), ["quit"]);
});

test("desktop replay keeps the source key but no snippet or visibility promise", async () => {
  const ids = [];
  const {el, run} = await desktop(action => {
    ids.push(action.id);
    if (ids.length === 1) throw "response_lost";
    return {id:"0123456789", created:false};
  });
  el("text").value = "withdrawn";
  el("compose").fire("input");
  el("compose").fire("submit");
  await settled();
  assert.equal(el("text").value, "withdrawn");
  await el("retry").onclick();
  el("compose").fire("submit");
  await settled();
  assert.equal(ids.length, 2);
  assert.equal(ids[0], ids[1]);
  assert.equal(el("text").value, "");
  assert.doesNotMatch(run("JSON.stringify(sessionNotes)"), /withdrawn/);
  assert.match(JSON.stringify(el("recent-list")), /01234567/);
  assert.doesNotMatch(el("note-status").textContent, /可在记忆观察台查看/);
});

const submit = {preventDefault(){}};

test("remote consent follows the exact draft, not an old endpoint or an automatic refresh", async () => {
  const commands = [];
  let config = {mode:"off", base_url:"", model:"", key_env:"", micro:false, dream:false, at:"21:00"};
  const {el, run} = await desktop(({op, consent, ...params}) => {
    commands.push({op, consent, ...params});
    if (op === "configure") config = params;
    return {config, jobs:{queued:1}, recent:[], running:false, error:"provider_key_unavailable"};
  });
  await run("models.refresh()");
  assert.match(el("model-error").textContent, /环境变量/);
  const form = el("model-form");
  function edit(id, value) {
    const target = el("model-" + id);
    if (typeof value === "boolean") target.checked = value;
    else target.value = value;
    form.oninput({target});
  }
  edit("mode", "remote");
  edit("url", "https://example.invalid/v1");
  edit("micro", true);
  edit("name", "draft");
  edit("env", "INVALID-NAME");
  edit("consent", true);
  await form.onsubmit(submit);
  assert.equal(commands.length, 1);
  edit("env", "EXAMPLE_ENV");
  edit("consent", true);
  edit("url", "https://second.invalid/v1");
  await run("models.refresh()");
  assert.equal(el("model-consent").checked, false);
  assert.equal(el("model-save").disabled, true);
  await form.onsubmit(submit);
  assert.equal(commands.length, 2);
  edit("consent", true);
  await form.onsubmit(submit);
  assert.deepEqual(commands.at(-1), {op:"configure", mode:"remote", model:"draft", base_url:"https://second.invalid/v1",
    key_env:"EXAMPLE_ENV", micro:true, dream:false, at:"21:00", consent:true});
  assert.equal(el("model-consent").checked, false);
  await el("organize").onclick();
  assert.equal(commands.at(-1).op, "organize");
  edit("mode", "off");
  await form.onsubmit(submit);
  assert.deepEqual(commands.at(-1), {op:"configure", mode:"off", model:"", base_url:"", key_env:"",
    micro:false, dream:false, at:"21:00", consent:false});
  assert.equal(el("organize").disabled, true);
});

async function reviewFixture(state, text = "<b>sample</b>") {
  const calls = [];
  const row = {id:"a", state, kind:state === "evidence" ? "evidence" : "fact",
    text, partner:{id:"b", role:"assistant", text:"reply"}};
  const {el, run, ctx} = await desktop(action => {
    calls.push(action);
    if (action.op === "review") return {items:[row], total:1, next_cursor:null};
    if (action.op === "inspect") return action.id === "a" ? row : {
      id:"c", state:"pending", kind:"fact", text:"new", target:row,
      sources:[{id:"source", text:"🧭new", start:1, end:4}]
    };
    if (action.op === "revise") return {id:"c", state:"pending", created:true};
    return {hidden:action.partner ? 2 : 1};
  });
  el("review-state").value = state;
  await run("review.list()");
  await el("review-list").children[0].onclick();
  assert.equal(el("review-reading").children[0].children[1].textContent, row.text);
  return {el, calls, run, ctx};
}

test("a review draft survives page changes and reconnect, back and quit ask before discarding", async () => {
  const {el, run, calls} = await reviewFixture("evidence", "原句甲。原句乙。");
  el("review-search").value = "原句";
  el("revise-quote").value = "原句乙。";
  el("revise-quote").oninput();
  el("revise-text").value = "更正后的内容";
  el("revise-text").oninput();
  run('page("device"); page("review")');
  await settled();
  assert.equal(el("review-search").value, "原句");
  assert.equal(el("revise-text").value, "更正后的内容");
  assert.equal(calls.at(-1).op, "inspect");
  run('offline("core_stopped")');
  await el("retry").onclick();
  assert.equal(el("revise-quote").value, "原句乙。");
  run("requestQuit()");
  assert.equal(el("discard").open, true);
  assert.match(el("discard-reason").textContent, /修订/);
  el("back").onclick();
  assert.equal(el("review").hidden, false);
  await el("review-back").onclick();
  assert.equal(el("discard").open, true);
  el("back").onclick();
  assert.equal(el("revise-text").value, "更正后的内容");
  await el("review-back").onclick();
  await el("leave").onclick();
  assert.equal(el("review-detail").hidden, true);
  assert.equal(el("revise-text").value, "");
  assert.ok(calls.every(action => ["review", "inspect"].includes(action.op)));
});

test("returning to a withdrawn source does not resurface its content or quote", async () => {
  let gone = false;
  const {el, run} = await desktop(action => {
    if (action.op === "review") return {items:[{id:"a",text:"原始内容"}], total:1};
    if (gone) throw "item_unavailable";
    return {id:"a", kind:"evidence", state:"evidence", text:"原始内容"};
  });
  run('page("review")');
  await settled();
  await el("review-list").children[0].onclick();
  el("revise-quote").value = "原始";
  el("revise-quote").oninput();
  run('page("write")');
  gone = true;
  run('page("review")');
  await settled();
  assert.equal(el("review-detail").hidden, true);
  assert.equal(el("revise-quote").value, "");
  assert.equal(el("review-reading").children.length, 0);
  assert.match(el("review-status").textContent, /不可用/);
});

test("a changed search cannot inherit the previous page's cursor on restore", async () => {
  const calls = [];
  const {el, run} = await desktop(action => {
    calls.push(action);
    return {items:[], total:3, next_cursor:"previous-page"};
  });
  run('page("review")');
  await settled();
  await el("review-next").onclick();
  assert.equal(calls.at(-1).cursor, "previous-page");
  el("review-search").value = "新查询";
  el("review-search").oninput();
  run('page("write"); page("review")');
  await settled();
  assert.equal(calls.at(-1).search, "新查询");
  assert.equal(calls.at(-1).cursor, null);
});

test("a withdrawn reply clears the paired preview but not a draft supported by the visible user text", async () => {
  let partner = {id:"reply", role:"assistant", text:"先前的答复"};
  const row = {id:"letter", kind:"evidence", state:"evidence", text:"原话仍然可用"};
  const {el, run} = await desktop(action => action.op === "review"
    ? {items:[row], total:1} : {...row, partner});
  run('page("review")');
  await settled();
  await el("review-list").children[0].onclick();
  el("revise-quote").value = "原话";
  el("revise-quote").oninput();
  el("revise-text").value = "我的草稿";
  el("revise-text").oninput();
  el("withdraw-preview").onclick();
  el("withdraw-partner").checked = true;
  assert.match(JSON.stringify(el("partner-reading")), /先前的答复/);
  run('page("write")');
  partner = null;
  run('page("review")');
  await settled();
  assert.equal(el("revise-text").value, "我的草稿");
  assert.equal(el("revise-quote").value, "原话");
  assert.equal(el("withdraw-confirm").hidden, true);
  assert.equal(el("withdraw-partner").checked, false);
  assert.equal(el("partner-reading").children.length, 0);
  el("withdraw-preview").onclick();
  assert.equal(el("withdraw-turn").hidden, true);
  assert.match(el("withdraw-submit").textContent, /这一条/);
});

for (const action of ["assert", "change", "correct"]) {
  test("draft action " + action + " requires a separate explicit decision", async () => {
    const {el, calls} = await reviewFixture(action === "assert" ? "evidence" : "current");
    el("revise-text").value = "new";
    if (action !== "assert") el("revise-action").value = action;
    await el("revise").onsubmit(submit);
    assert.deepEqual(calls.slice(2), [{op:"revise", id:"a", text:"new", action}, {op:"inspect", id:"c"}]);
    assert.equal(el("review-decision").hidden, false);
    const highlighted = el("review-reading").children.at(-1).children[1].children[1];
    assert.equal(highlighted.textContent, "new");
    const accept = action !== "change";
    await el(accept ? "review-accept" : "review-reject").onclick();
    assert.deepEqual(calls.at(-2), {op:"decide", id:"c", accept});
  });
}

test("single withdrawal is the default and a turn requires preview and explicit selection", async () => {
  for (const both of [false, true]) {
    const {el, calls} = await reviewFixture("evidence");
    el("withdraw-preview").onclick();
    assert.match(JSON.stringify(el("partner-reading")), /reply/);
    assert.equal(el("withdraw-partner").checked, false);
    el("withdraw-cancel").onclick();
    await el("withdraw-submit").onclick();
    assert.equal(calls.length, 2);
    el("withdraw-preview").onclick();
    if (both) el("withdraw-partner").checked = true;
    await el("withdraw-submit").onclick();
    assert.deepEqual(calls.at(-2), {op:"withdraw", id:"a", partner:both ? "b" : null});
    assert.equal(el("review-detail").hidden, true);
    assert.equal(el("partner-reading").children.length, 0);
  }
});

test("a unique literal fact needs no extra quote, a paraphrase warns about full-source scope", async () => {
  const {el, calls} = await reviewFixture("evidence", "首句。🧭编号是 P123。");
  const fact = el("revise-text");
  fact.value = "查验码 P123";
  fact.oninput();
  assert.match(el("quote-status").textContent, /整条原话/);
  fact.value = "🧭编号是 P123。";
  fact.oninput();
  assert.doesNotMatch(el("quote-status").textContent, /整条原话/);
  await el("revise").onsubmit(submit);
  assert.deepEqual(calls[2], {op:"revise", id:"a", action:"assert", text:"🧭编号是 P123。"});
});

test("a pasted quote preserves surrounding spaces and leaves the edited fact intact", async () => {
  const {el, calls} = await reviewFixture("evidence", "📚无关。 签到在南门。 另一句。");
  el("revise-text").value = "入口在南门";
  el("revise-text").oninput();
  const quote = el("revise-quote");
  quote.value = " 签到在南门。 ";
  quote.oninput();
  await el("revise").onsubmit(submit);
  assert.deepEqual(calls[2], {op:"revise", id:"a", action:"assert", text:"入口在南门", quote:" 签到在南门。 "});
  assert.equal(quote.value, "");
  assert.equal(el("quote-fields").hidden, true);
});

test("long originals require a unique quote for a paraphrase and reject overlapping matches", async () => {
  const {el, calls} = await reviewFixture("evidence", "🧭".repeat(1025) + "abcabcabc\r\n登记处");
  const quote = el("revise-quote");
  el("revise-text").value = "报到位置";
  el("revise-text").oninput();
  for (const [value, hint] of [["", /选取/], ["abcabc", /多次/], ["abcX", /未找到/],
      ["🧭".repeat(1025), /4096/], ["   ", /空白/]]) {
    quote.value = value;
    quote.oninput();
    await el("revise").onsubmit(submit);
    assert.match(el("quote-status").textContent, hint);
    assert.equal(calls.length, 2);
  }
  quote.value = "abc\n登记处";
  quote.oninput();
  await el("revise").onsubmit(submit);
  assert.equal(calls[2].quote, "abc\n登记处");
});

test("a selected range preserves original CRLF and rejects an ambiguous pasted LF", async () => {
  const selected = "📚纸张\r\n红色";
  const {el, calls, ctx} = await reviewFixture("evidence", "🧭" + selected + "。📚纸张\n红色。");
  const quote = el("revise-quote");
  let normalized = "";
  Object.defineProperty(quote, "value", {get:()=>normalized, set:value=>{ normalized = value.replace(/\r\n/g, "\n"); }});
  quote.value = selected;
  quote.oninput();
  assert.match(el("quote-status").textContent, /多次/);
  const node = {};
  el("review-reading").querySelector = () => ({contains:target=>target === node});
  ctx.window.getSelection = () => ({rangeCount:1, getRangeAt:()=>({commonAncestorContainer:node, toString:()=>selected})});
  el("use-selection").onclick();
  assert.equal(quote.value, "📚纸张\n红色");
  await el("revise").onsubmit(submit);
  assert.equal(calls[2].quote, selected);
});
