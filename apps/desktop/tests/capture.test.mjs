// Exercise the shipped owner scripts without opening a window or a real log.
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {setImmediate as settled} from "node:timers/promises";
import vm from "node:vm";

const read = file => readFileSync(new URL("../ui/" + file, import.meta.url), "utf8");
const html = read("index.html");
const idle = {running:false, error:null, completed_text_turns:0, captured_messages:0};

function element() {
  return {
    children:[], classList:{toggle(){}}, style:{}, dataset:{}, value:"", checked:false,
    append(...args) { this.children.push(...args); },
    querySelector() { return this.children[0]; },
    replaceChildren(){}, setAttribute(){}, removeAttribute(){}, addEventListener(){},
    focus(){}, scrollIntoView(){}, click() { if (!this.disabled) return this.onclick(); }
  };
}

async function owner(mode = "off") {
  const nodes = new Map(Array.from(html.matchAll(/\sid="([^"]+)"/g), ([, id]) => [id, {...element(), id}]));
  const el = id => {
    assert.ok(nodes.has(id), "missing html element " + id);
    return nodes.get(id);
  };
  const sections = ["write", "agents", "models", "review", "device"].map(el);
  sections.forEach(page => { page.hidden = page.id !== "write"; });
  el("compose").elements = {privacy:Object.assign([], {value:"normal"})};
  el("pair").elements = {capture:Object.assign([], {value:"off"})};
  const document = {
    body:element(), documentElement:element(), getElementById:el,
    createElement:element, createTextNode:String, createDocumentFragment:element,
    querySelectorAll:selector => selector === "main section" ? sections : [],
    addEventListener(){}
  };
  const calls = [];
  const mock = {mode, result:idle, choose:{...idle, running:true}};
  const core = {async invoke(cmd, {action}) {
    assert.equal(cmd, "manage");
    calls.push(JSON.parse(JSON.stringify(action)));
    switch (action.op) {
      case "start": return {root:"synthetic", port:1, version:"test"};
      case "profiles": return {profiles:[{entry:"dsh", host:"dsh", recall:"ok",
        writer:mock.mode === "off" ? "off" : "ok", capture:mock.mode, pending:0, ready:0}]};
      case "connect": mock.mode = action.capture; return {files:["dsh.json"]};
      case "capture_start":
        if (typeof mock.choose.running === "boolean") mock.result = mock.choose;
        return mock.choose;
      case "capture_stop": return mock.result = {...mock.result, running:false};
      case "capture_status": return mock.pending || mock.result;
      case "ping": return {ok:true};
      default: throw new Error("unexpected command " + action.op);
    }
  }};
  const listeners = new Map();
  const event = {listen(name, handle) { listeners.set(name, handle); }};
  const timers = new Set();
  const ctx = vm.createContext({
    document, window:{__TAURI__:{core, event}}, navigator:{}, TextEncoder, URL,
    setInterval() { const timer = {}; timers.add(timer); return timer; },
    clearInterval(timer) { timers.delete(timer); }
  });
  const run = source => vm.runInContext(source, ctx);
  for (const name of ["models.js", "review.js", "desktop.js"]) run(read(name));
  await settled();
  run('page("agents")');
  await settled();
  const select = name => el("host-list").children.find(button => button.value === name).click();
  select("dsh");
  const consent = () => {
    el("capture-consent").checked = true;
    el("capture-consent").onchange();
  };
  return {calls, mock, el, run, select, consent, listeners, timers};
}

test("a fresh owner and a reconnected owner only inspect an existing follower", async () => {
  const {calls, mock, el, run} = await owner("normal");
  assert.deepEqual(calls.slice(0,2), [{op:"start"}, {op:"capture_status"}]);
  run('page("write"); offline("core_stopped")');
  mock.result = {...idle, running:true, completed_text_turns:2, captured_messages:4};
  const previous = calls.length;
  await el("retry").click();
  assert.deepEqual(calls.slice(previous), [{op:"start"}, {op:"capture_status"}]);
  assert.equal(el("capture-link").hidden, false);
  assert.match(el("capture-count").textContent, /2.*4/);
  assert.equal(el("capture-consent").checked, false);
});

test("the tray pauses UI polling even when the document stays visible and refreshes on return", async () => {
  const {calls, mock, el, run, consent, listeners, timers} = await owner("normal");
  consent();
  await el("capture-start").click();
  run('page("write")');
  el("text").value = "synthetic draft";
  const tray = listeners.get("tray-state");
  assert.equal(typeof tray, "function");
  const before = calls.length;
  assert.equal(timers.size, 1);
  tray({payload:true});
  tray({payload:true});
  assert.equal(timers.size, 0);
  mock.result = {...mock.result, completed_text_turns:2, captured_messages:4};
  await run("heartbeat()");
  assert.equal(calls.length, before);
  tray({payload:false});
  tray({payload:false});
  assert.equal(timers.size, 1);
  await settled();
  assert.deepEqual(calls.slice(before), [{op:"capture_status"}]);
  assert.match(el("capture-count").textContent, /2.*4/);
  assert.equal(el("text").value, "synthetic draft");
});

test("dsh pairing is read-only by default and authorizing a writer never starts capture", async () => {
  assert.doesNotMatch(html, /type="file"|id="capture-path"/);
  const {calls, mock, el, select, consent} = await owner();
  assert.equal(el("dsh-capture").hidden, false);
  assert.equal(el("capture-consent").disabled, true);
  assert.equal(el("capture-start").disabled, true);
  el("pair").elements.capture.value = "normal";
  el("pair").onchange();
  assert.equal(el("capture-start").disabled, true);
  el("pair").onsubmit({preventDefault(){}});
  await settled();
  assert.equal(mock.mode, "normal");
  assert.equal(el("capture-consent").disabled, false);
  assert.match(el("capture-scope").textContent, /普通.*召回/);
  assert.equal(el("capture-start").disabled, true);
  consent();
  assert.equal(el("capture-start").disabled, false);
  select("codex");
  assert.equal(el("dsh-capture").hidden, true);
  select("dsh");
  assert.equal(el("capture-consent").checked, false);
  assert.equal(el("capture-start").disabled, true);
  assert.ok(calls.every(call => !["capture_start","configure","organize"].includes(call.op)));
});

test("only the native picker chooses a log and each try needs fresh consent", async () => {
  const {calls, mock, el, consent} = await owner("private");
  assert.match(el("capture-scope").textContent, /私密.*本机/);
  mock.choose = {cancelled:true};
  consent();
  await el("capture-start").click();
  assert.deepEqual(calls.at(-1), {op:"capture_start"});
  assert.match(el("capture-status").textContent, /取消/);
  assert.equal(el("capture-consent").checked, false);
  assert.equal(el("capture-start").disabled, true);
  assert.equal(el("capture-stop").hidden, true);
  mock.choose = {error:"invalid_dsh_path"};
  consent();
  await el("capture-start").click();
  assert.match(el("capture-status").textContent, /本机.*jsonl/);
  assert.equal(el("capture-consent").checked, false);
});

test("capture remains visible across pages and a late heartbeat cannot revive a stopped job", async () => {
  const {calls, mock, el, run, consent} = await owner("normal");
  consent();
  await el("capture-start").click();
  assert.equal(el("capture-stop").hidden, false);
  assert.equal(el("generate").disabled, true);
  assert.equal(el("capture-link").hidden, false);
  run('page("write")');
  mock.result = {...mock.result, completed_text_turns:3, captured_messages:4};
  await run("heartbeat()");
  assert.match(el("capture-count").textContent, /3.*4/);
  el("capture-link").click();
  await settled();
  assert.equal(el("agents").hidden, false);
  let release;
  mock.pending = new Promise(resolve => {release = resolve;});
  const previous = mock.result;
  const pending = run("heartbeat()");
  await el("capture-stop").click();
  release(previous);
  await pending;
  assert.deepEqual(calls.at(-1), {op:"capture_stop"});
  assert.equal(el("capture-stop").hidden, true);
  assert.equal(el("capture-link").hidden, true);
  assert.equal(el("generate").disabled, false);
  assert.match(el("capture-count").textContent, /3.*4/);
  assert.match(el("capture-state").textContent, /已停止/);
});

test("background failures retain counters, appear across pages and do not disclose native details", async () => {
  const {mock, el, run, consent} = await owner("normal");
  consent();
  await el("capture-start").click();
  run('page("device")');
  mock.result = {...idle, completed_text_turns:1, captured_messages:2, error:"dsh_log_replaced"};
  await run("heartbeat()");
  assert.equal(el("capture-link").hidden, false);
  assert.match(el("capture-link").textContent, /中断/);
  assert.match(el("capture-error").textContent, /替换|截断/);
  assert.match(el("capture-count").textContent, /1.*2/);
  assert.equal(el("capture-consent").checked, false);
  mock.result = {...mock.result, error:"unknown native contents"};
  await el("capture-refresh").click();
  assert.doesNotMatch(el("capture-error").textContent, /unknown native contents/);
});

test("an empty follow can be explicitly stopped, and losing the service clears consent", async () => {
  const {el, run, mock, consent} = await owner("normal");
  consent();
  await el("capture-start").click();
  await el("capture-stop").click();
  assert.match(el("capture-state").textContent, /已停止/);
  await run("heartbeat()");
  assert.match(el("capture-state").textContent, /已停止/);
  consent();
  mock.pending = Promise.reject("core_stopped");
  await run("heartbeat()");
  assert.equal(el("capture-consent").checked, false);
  assert.equal(el("capture-start").disabled, true);
  assert.equal(el("capture-link").hidden, true);
  assert.equal(el("failure").hidden, false);
});
