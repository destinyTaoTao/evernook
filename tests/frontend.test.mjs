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

test("model UI supports protocol picker, timeout, local private fallback, per-task routes and remote consent", async () => {
  const calls = [];
  let config = {mode:"off", base_url:"", model:"", key_env:"", micro:false, dream:false, at:"21:00"};
  const {el, run} = await desktop(action => {
    calls.push(action);
    if (action.op === "configure") {
      const {op, consent, ...rest} = action;
      config = rest;
    }
    return {
      config,
      routes: config.mode === "off" ? {} : {
        micro: {
          normal: {route:"remote", protocol:"anthropic", model:"claude-sonnet"},
          private: {route:"local", protocol:"ollama", model:"qwen2.5:7b"}
        },
        embedding: {normal: {route:"local", protocol:"ollama", model:"bge-m3"}}
      },
      jobs:{queued:0}, recent:[], running:false
    };
  });
  await run("models.refresh()");
  const form = el("model-form");
  function edit(id, value) {
    const target = el(id);
    if (typeof value === "boolean") target.checked = value;
    else target.value = value;
    form.oninput({target});
  }
  edit("model-mode", "remote");
  edit("model-protocol", "anthropic");
  edit("model-timeout", "45");
  edit("model-url", "https://api.anthropic.com");
  edit("model-name", "claude-sonnet");
  edit("model-env", "ANTHROPIC_API_KEY");
  edit("model-micro", true);
  // Configure local Private fallback
  edit("model-local-enabled", true);
  edit("model-local-protocol", "ollama");
  edit("model-local-timeout", "180");
  edit("model-local-url", "http://127.0.0.1:11434");
  edit("model-local-name", "qwen2.5:7b");
  // Configure per-task embedding & rerank routes
  edit("route-embedding-mode", "local");
  edit("route-embedding-protocol", "ollama");
  edit("route-embedding-url", "http://127.0.0.1:11434");
  edit("route-embedding-name", "bge-m3");
  edit("route-rerank-mode", "local");
  edit("route-rerank-url", "http://127.0.0.1:8080/v1");
  edit("route-rerank-name", "bge-reranker");
  assert.equal(el("model-local-section").hidden, false);
  assert.equal(el("model-local-fields").hidden, false);
  assert.equal(el("model-authorization").hidden, false);
  assert.equal(el("model-save").disabled, true);
  // Invalid timeout rejects locally without calling backend
  edit("model-timeout", "999");
  edit("model-consent", true);
  await form.onsubmit(submit);
  assert.equal(calls.length, 1);
  edit("model-timeout", "45");
  edit("model-consent", true);
  await form.onsubmit(submit);
  assert.deepEqual(calls.at(-1), {
    op:"configure", mode:"remote", protocol:"anthropic", timeout:45,
    base_url:"https://api.anthropic.com", model:"claude-sonnet", key_env:"ANTHROPIC_API_KEY",
    micro:true, dream:false, at:"21:00", consent:true,
    local:{base_url:"http://127.0.0.1:11434", model:"qwen2.5:7b", key_env:"", protocol:"ollama", timeout:180},
    routes:{
      embedding:{mode:"local", base_url:"http://127.0.0.1:11434", model:"bge-m3", key_env:"", protocol:"ollama", consent:false},
      rerank:{mode:"local", base_url:"http://127.0.0.1:8080/v1", model:"bge-reranker", key_env:"", consent:false}
    }
  });
  assert.equal(el("model-routes-summary").hidden, false);
  assert.match(JSON.stringify(el("model-routes-summary")), /claude-sonnet/);
  assert.match(JSON.stringify(el("model-routes-summary")), /qwen2\.5:7b/);
  // Local primary + remote per-task override still requires explicit remote consent
  edit("model-mode", "local");
  edit("model-protocol", "ollama");
  edit("model-url", "http://127.0.0.1:11434");
  edit("model-name", "qwen2.5:7b");
  edit("model-env", "");
  edit("model-timeout", "");
  edit("model-dream", true);
  edit("route-dream-mode", "remote");
  edit("route-dream-protocol", "gemini");
  edit("route-dream-url", "https://generativelanguage.googleapis.com/v1beta");
  edit("route-dream-name", "gemini-2.5-flash");
  edit("route-dream-env", "GEMINI_API_KEY");
  assert.equal(el("model-local-section").hidden, true);
  assert.equal(el("model-authorization").hidden, false);
  assert.equal(el("model-save").disabled, true);
  edit("model-consent", true);
  await form.onsubmit(submit);
  assert.equal(calls.at(-1).local, undefined);
  assert.equal(calls.at(-1).consent, false);
  assert.equal(calls.at(-1).routes.dream.consent, true);
  assert.equal(calls.at(-1).routes.dream.protocol, "gemini");
});

async function modelEditor(config) {
  const calls = [];
  const {el, run} = await desktop(action => {
    if (action.op !== "model_status") calls.push(action);
    if (action.op === "configure") {
      const {op, consent, ...rest} = action;
      config = rest;
    }
    return {config, jobs:{}, recent:[], running:false};
  });
  await run("models.refresh()");
  const form = el("model-form");
  function edit(id, value) {
    const target = el(id);
    if (typeof value === "boolean") target.checked = value;
    else target.value = value;
    form.oninput({target});
  }
  return {el, calls, edit, save:() => form.onsubmit(submit)};
}

test("model editor round-trips advanced settings and per-task private routes without replaying secrets", async () => {
  const remote = {mode:"remote", base_url:"https://example.invalid/v1", model:"chat", key_env:"TEST_KEY"};
  const local = {base_url:"http://127.0.0.1:11434", model:"small", key_env:"", protocol:"ollama"};
  const config = {
    ...remote, protocol:"openai", micro:true, dream:true, at:"20:00", prompt_profile:"compact", reflect:true,
    timeout:42, query_timeout:0.5, json_mode:false, json_schema:true, thinking:false, max_tokens:600,
    temperature:0, retries:0,
    local:{...local, keep_alive:0, num_ctx:4096, prompt_profile:"standard", reflect:false},
    routes:{
      micro:{...remote, protocol:"gemini", prompt_profile:"standard", local:{...local, prompt_profile:"compact"}},
      dream:{...remote, protocol:"anthropic", prompt_profile:"compact", reflect:false,
        local:{...local, prompt_profile:"compact", reflect:true, keep_alive:"3m", timeout:20}},
      embedding:{...remote, model:"embed", query_timeout:1, local:{...local, model:"vectors", num_ctx:512}},
      rerank:{...remote, model:"rank", local:{base_url:"http://[::1]:8080", model:"rank-local", key_env:"", retries:2}}
    }
  };
  const status = structuredClone(config);
  status.api_key = status.routes.dream.local.token = "synthetic-placeholder";
  const {el, calls, edit, save} = await modelEditor(status);
  assert.equal(el("model-prompt-profile").value, "compact");
  assert.equal(el("model-reflect").checked, true);
  assert.equal(el("route-dream-local-reflect").checked, true);
  assert.equal(el("route-micro-local-prompt-profile").value, "compact");
  assert.equal(el("route-embedding-local-name").value, "vectors");
  assert.equal(el("route-rerank-local-enabled").checked, true);
  edit("model-at", "21:30");
  assert.equal(el("model-save").disabled, true);
  edit("model-consent", true);
  await save();
  const routes = Object.fromEntries(Object.entries(config.routes).map(([task, route]) =>
    [task, {...route, consent:true}]));
  assert.deepEqual(calls, [{...config, op:"configure", consent:true, at:"21:30", routes}]);
});

test("model editor drops incompatible protocol options and clears disabled routes and consent", async () => {
  const {el, calls, edit, save} = await modelEditor({
    mode:"local", base_url:"http://127.0.0.1:11434", model:"chat", key_env:"", protocol:"ollama",
    micro:true, dream:true, at:"20:00", keep_alive:"1h", num_ctx:4096, thinking:true, retries:0,
    routes:{dream:{mode:"remote", base_url:"https://example.invalid", model:"dream", key_env:""}}
  });
  edit("model-protocol", "anthropic");
  edit("model-prompt-profile", "compact");
  edit("model-consent", true);
  edit("route-dream-reflect", true);
  assert.equal(el("model-consent").checked, false);
  edit("route-dream-local-enabled", true);
  assert.equal(el("route-dream-local-fields").hidden, false);
  edit("route-dream-local-url", "https://example.invalid");
  edit("route-dream-local-name", "private");
  edit("route-dream-local-prompt-profile", "compact");
  edit("route-dream-local-reflect", true);
  edit("model-consent", true);
  await save();
  assert.equal(calls.length, 0);
  edit("route-dream-local-url", "http://127.0.0.1:8080");
  edit("model-consent", true);
  await save();
  assert.deepEqual(calls[0], {
    op:"configure", mode:"local", base_url:"http://127.0.0.1:11434", model:"chat", key_env:"",
    protocol:"anthropic", micro:true, dream:true, at:"20:00", retries:0, prompt_profile:"compact", consent:false,
    routes:{dream:{mode:"remote", base_url:"https://example.invalid", model:"dream", key_env:"", reflect:true,
      consent:true, local:{base_url:"http://127.0.0.1:8080", model:"private", key_env:"", prompt_profile:"compact", reflect:true}}}
  });
  edit("route-dream-local-enabled", false);
  edit("route-dream-reflect", false);
  edit("model-protocol", "openai");
  edit("model-consent", true);
  await save();
  assert.equal(calls[1].protocol, "openai");
  assert.equal(calls[1].routes.dream.local, undefined);
  assert.equal(calls[1].routes.dream.reflect, false);
  edit("model-dream", false);
  await save();
  assert.equal(calls[2].routes, undefined);
  edit("model-mode", "off");
  await save();
  assert.deepEqual(calls[3], {op:"configure", mode:"off", base_url:"", model:"", key_env:"",
    micro:false, dream:false, at:"20:00", consent:false});
});

test("private route probes stay local and route-only saves reject credentials even on the unused primary", async () => {
  const {el, calls, edit, save} = await modelEditor({
    mode:"local", base_url:"", model:"", key_env:"", micro:false, dream:false, at:"20:00",
    routes:{embedding:{mode:"remote", base_url:"https://example.invalid", model:"embed", key_env:"REMOTE_ENV",
      local:{base_url:"http://127.0.0.1:11434", model:"private", protocol:"ollama", key_env:"LOCAL_ENV",
        num_ctx:4096, keep_alive:"3m", query_timeout:2, timeout:35}}}
  });
  assert.equal(el("route-embedding-probe").disabled, true);
  await el("route-embedding-local-probe").onclick();
  assert.deepEqual(calls, [{op:"model_probe", remote:false, base_url:"http://127.0.0.1:11434",
    model:"private", protocol:"ollama", key_env:"LOCAL_ENV", timeout:35}]);
  edit("model-url", "https://example.invalid?key=placeholder");
  edit("model-consent", true);
  await save();
  assert.equal(calls.length, 1);
  edit("model-url", "");
  edit("route-embedding-local-timeout", "999");
  edit("route-embedding-mode", "local");
  edit("route-embedding-url", "http://[::1]:8080");
  edit("route-embedding-env", "");
  assert.equal(el("route-embedding-local-timeout").disabled, true);
  assert.equal(el("route-embedding-local-probe").disabled, true);
  await save();
  assert.deepEqual(calls[1].routes, {embedding:{mode:"local", base_url:"http://[::1]:8080",
    model:"embed", key_env:"", consent:false}});
});

test("model probe gates remote routes on consent and surfaces ok, missing model, and error states", async () => {
  const probes = [];
  let config = {mode:"off", base_url:"", model:"", key_env:"", micro:false, dream:false, at:"21:00"};
  let reply = {ok:true, reachable:true, protocol:"ollama", route:"local", model:"qwen2.5:7b",
    model_available:true, models:["qwen2.5:7b", "bge-m3"], latency_ms:14};
  const {el, run} = await desktop(action => {
    if (action.op === "model_probe") {
      probes.push(action);
      return reply;
    }
    if (action.op === "configure") {
      const {op, consent, ...rest} = action;
      config = rest;
    }
    return {config, jobs:{}, recent:[], running:false};
  });
  await run("models.refresh()");
  const form = el("model-form");
  function edit(id, value) {
    const target = el(id);
    if (typeof value === "boolean") target.checked = value;
    else target.value = value;
    form.oninput({target});
  }
  edit("model-mode", "local");
  edit("model-protocol", "ollama");
  edit("model-url", "http://127.0.0.1:11434");
  edit("model-name", "qwen2.5:7b");
  edit("model-timeout", "10");
  // Local probe works without consent and omits consent field
  assert.equal(el("model-probe").disabled, false);
  await el("model-probe").onclick();
  assert.deepEqual(probes.at(-1), {
    op:"model_probe", base_url:"http://127.0.0.1:11434", remote:false,
    model:"qwen2.5:7b", protocol:"ollama", timeout:10
  });
  assert.match(el("model-probe-status").textContent, /连接成功.*模型可用.*14 ms/);

  reply = {ok:true, reachable:true, protocol:"ollama", route:"local", model:"missing-model",
    model_available:false, models:["qwen2.5:7b"], latency_ms:9};
  edit("model-name", "missing-model");
  await el("model-probe").onclick();
  assert.match(el("model-probe-status").textContent, /未在模型列表中找到 missing-model/);

  reply = {ok:false, reachable:true, protocol:"ollama", route:"local", model:"missing-model",
    status:401, error:"provider_key_unavailable", latency_ms:7};
  await el("model-probe").onclick();
  assert.match(el("model-probe-status").textContent, /环境变量.*HTTP 401/);
  // Probe never forces desktop offline
  assert.equal(el("failure").hidden, true);

  // Non-loopback local URL is rejected before IPC
  edit("model-url", "http://example.invalid:11434");
  const before = probes.length;
  await el("model-probe").onclick();
  assert.equal(probes.length, before);
  assert.match(el("model-probe-status").textContent, /回环/);

  // Remote probe (#72) stays disabled until consent is ticked, then sends consent: true
  edit("model-mode", "remote");
  edit("model-protocol", "anthropic");
  edit("model-url", "https://api.anthropic.com");
  edit("model-name", "claude-sonnet");
  edit("model-env", "ANTHROPIC_API_KEY");
  edit("model-micro", true);
  assert.equal(el("model-probe").disabled, true);
  await el("model-probe").onclick();
  assert.equal(probes.length, before);
  edit("model-consent", true);
  assert.equal(el("model-probe").disabled, false);
  reply = {ok:true, reachable:true, protocol:"anthropic", route:"remote", model:"claude-sonnet",
    model_available:true, models:["claude-sonnet"], latency_ms:21};
  await el("model-probe").onclick();
  assert.deepEqual(probes.at(-1), {
    op:"model_probe", base_url:"https://api.anthropic.com", remote:true, consent:true,
    model:"claude-sonnet", key_env:"ANTHROPIC_API_KEY", protocol:"anthropic", timeout:10
  });
  // After saving, ticking consent enables remote probe without marking the form dirty
  await form.onsubmit(submit);
  assert.equal(run("models.dirty()"), false);
  assert.equal(el("model-authorization").hidden, false);
  assert.equal(el("model-probe").disabled, true);
  edit("model-consent", true);
  assert.equal(run("models.dirty()"), false);
  assert.equal(el("model-save").disabled, true);
  assert.equal(el("model-probe").disabled, false);
});

test("desktop agents tab supports all 14 adapters, syncs hosts catalog, and gates read-only capture", async () => {
  const calls = [];
  const {el, run} = await desktop(action => {
    calls.push(action);
    if (action.op === "hosts") {
      return {hosts:[
        {id:"codex", name:"Codex", file:"config.toml", capture:["hooks","submit"], hint:"codex hint"},
        {id:"cursor", name:"Cursor", file:"mcp.json", capture:[], hint:"cursor hint"},
        {id:"gemini-cli", name:"Gemini CLI", file:"settings.json", capture:[], hint:"gemini hint"}
      ]};
    }
    if (action.op === "profiles") return {profiles:[]};
    if (action.op === "connect") return {host:action.host, capture:action.capture, files:["mcp.json"]};
    return {};
  });
  // Provide real radio option objects for capture gating check
  const radios = ["off", "normal", "private"].map(value => ({value, disabled:false}));
  el("pair").elements.capture = Object.assign(radios, {value:"off"});
  assert.equal(el("host-list").children.length, 14);
  run('page("agents")');
  await settled();
  assert.ok(calls.some(c => c.op === "hosts"));
  run('selectHost("cursor")');
  assert.equal(el("agent-heading").textContent, "Cursor");
  assert.equal(el("agent-file").textContent, "mcp.json");
  assert.equal(el("pair").elements.capture.value, "off");
  assert.equal(radios[0].disabled, false);
  assert.equal(radios[1].disabled, true);
  assert.equal(radios[2].disabled, true);
  await el("pair").onsubmit(submit);
  assert.deepEqual(calls.find(c => c.op === "connect"), {op:"connect", host:"cursor", capture:"off"});
});

test("observer web HTML has unique ids and entity view renders list, timeline, edges and handles withdrawal", async () => {
  const html = readFileSync(new URL("../apps/cli/web/index.html", import.meta.url), "utf8");
  const ids = Array.from(html.matchAll(/\sid="([^"]+)"/g), match => match[1]);
  assert.deepEqual([...new Set(ids)], ids);

  const {run, el, server, tick} = viewer();
  const requests = [];
  const entityList = {
    checkpoint:"A", total:1, next_cursor:null,
    items:[{id:"ent:alpha", canonical:"项目代号 XZ-9", kind:"project", aliases:["XZ-9"], mentions:2, edges:1}]
  };
  const entityDetail = {
    checkpoint:"A",
    entity:{id:"ent:alpha", canonical:"项目代号 XZ-9", kind:"project", aliases:["XZ-9"]},
    memories:[{id:"mem-1", kind:"fact", topic:"项目", state:"current", current:true,
      text:"项目代号 XZ-9 计划周五发布", created_at:"2026-12-30T10:00:00Z", valid_at:"2026-12-30T10:00:00Z"}],
    edges:[{src:"ent:alpha", src_name:"项目代号 XZ-9", predicate:"负责", dst:"ent:beta", dst_name:"合成测试人",
      memory_id:"mem-1", valid_from:"2026-12-30T10:00:00Z", invalid_at:null, known_at:"2026-12-30T10:00:00Z", current:true}],
    timeline:[{memory_id:"mem-1", kind:"fact", topic:"项目", state:"current", current:true,
      predicate:"负责", other_name:"合成测试人", text:"项目代号 XZ-9 计划周五发布",
      valid_from:"2026-12-30T10:00:00Z", invalid_at:null, known_at:"2026-12-30T10:00:00Z"}]
  };
  server.query = body => {
    requests.push(body);
    if (body.resource === "entities") return result(entityList);
    if (body.resource === "entity_detail") return result(entityDetail);
    return result(graph("A", []));
  };
  run('explorer.open({resource:"entities", search:"XZ-9", kind:"project"})');
  await settled();
  assert.deepEqual(requests.at(-1), {resource:"entities", search:"XZ-9", kind:"project"});
  assert.equal(run("explorer.isEntityView()"), true);
  assert.match(JSON.stringify(el("catalog-results")), /项目代号 XZ-9/);
  assert.match(JSON.stringify(el("catalog-results")), /XZ-9/);

  run('explorer.open({resource:"entity_detail", id:"ent:alpha"})');
  await settled();
  assert.deepEqual(requests.at(-1), {resource:"entity_detail", id:"ent:alpha"});
  const rendered = JSON.stringify(el("catalog-results"));
  assert.match(rendered, /实体时间线（1）/);
  assert.match(rendered, /关联关系（1）/);
  assert.match(rendered, /相关记忆（1）/);
  assert.match(rendered, /合成测试人/);
  assert.match(rendered, /项目代号 XZ-9 计划周五发布/);

  // Late pre-withdrawal entity detail response is ignored once checkpoint advances
  let resolveOld;
  server.query = body => {
    requests.push(body);
    if (server.stamp === "A") return new Promise(resolve => { resolveOld = resolve; });
    return result({error:"item_unavailable"}, 400);
  };
  run('explorer.open({resource:"entity_detail", id:"ent:gone"})');
  server.stamp = "B";
  await tick();
  resolveOld(result({...entityDetail, entity:{...entityDetail.entity, canonical:"已撤回实体"}}));
  await settled();
  await tick();
  assert.doesNotMatch(JSON.stringify(el("catalog-results")), /已撤回实体/);
  assert.match(el("catalog-info").textContent, /不可见/);
});
