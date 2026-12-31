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
    replaceChildren(...args) { this.children = [...args]; }, setAttribute(){}, removeAttribute(){}, addEventListener(){},
    focus(){}, scrollIntoView(){}, click() { if (!this.disabled) return this.onclick(); }
  };
}

async function owner(mode = "off", view = null, onReady = null) {
  const nodes = new Map(Array.from(html.matchAll(/\sid="([^"]+)"/g), ([, id]) => [id, {...element(), id}]));
  const el = id => {
    assert.ok(nodes.has(id), "missing html element " + id);
    return nodes.get(id);
  };
  // Model controls are created at startup. Keep strict ID checks for their cloned fields too.
  function createElement(originalId = "") {
    return Object.defineProperty(element(), "id", {
      get:() => originalId,
      set(id) {
        assert.ok(!nodes.has(id), "duplicate html element " + id);
        originalId = id;
        nodes.set(id, this);
      }
    });
  }
  for (const [id, fields] of nodes) {
    if (!/^route-\w+-fields$/.test(id)) continue;
    fields.cloneNode = () => {
      const prefix = id.slice(0, -"fields".length);
      const ids = [...nodes.keys()].filter(key => key.startsWith(prefix) && key !== id && key !== prefix + "mode");
      const local = createElement(id);
      local.querySelectorAll = selector => {
        assert.equal(selector, "[id]");
        return ids.map(createElement);
      };
      return local;
    };
  }
  const sections = ["write", "agents", "models", "review", "device"].map(el);
  sections.forEach(page => { page.hidden = page.id !== "write"; });
  el("compose").elements = {privacy:Object.assign([], {value:"normal"})};
  el("pair").elements = {capture:Object.assign([], {value:"off"})};
  el("review-state").value = "pending";
  const document = {
    body:element(), documentElement:element(), getElementById:el,
    createElement:() => createElement(), createTextNode:String, createDocumentFragment:element,
    querySelectorAll:selector => selector === "main section" ? sections : [],
    addEventListener(){}
  };
  document.activeElement = document.body;
  el("text").focus = () => {
    assert.equal(document.body.inert, false);
    assert.equal(el("write").inert, false);
    assert.equal(el("health").textContent, "本机运行中");
    document.activeElement = el("text");
  };
  const calls = [];
  const mock = {mode, result:idle, choose:{...idle, running:true}};
  const core = {async invoke(cmd, {action}) {
    assert.equal(cmd, "manage");
    if (action.op === "ready") return onReady ? onReady(listeners, document, mock) : {view};
    calls.push(JSON.parse(JSON.stringify(action)));
    switch (action.op) {
      case "release": return {released:false};
      case "start": return {root:"synthetic", port:1, version:"test"};
      case "hosts": return {hosts:[]};
      case "profiles": return {profiles:[{entry:"dsh", host:"dsh", recall:"ok",
        writer:mock.mode === "off" ? "off" : "ok", capture:mock.mode, pending:0, ready:0, activity:mock.activity}]};
      case "connect": mock.mode = action.capture; return {files:["dsh.json"]};
      case "capture_start":
        if (typeof mock.choose.running === "boolean") mock.result = mock.choose;
        return mock.choose;
      case "capture_stop": return mock.result = {...mock.result, running:false};
      case "capture_status":
        mock.onStatus?.();
        return mock.pending || mock.result;
      case "quit": return {};
      case "ping": return {ok:true};
      default: throw new Error("unexpected command " + action.op);
    }
  }};
  const listeners = new Map();
  const event = {listen(name, handle) { listeners.set(name, handle); }};
  const timers = new Set();
  const timeouts = new Map();
  const ctx = vm.createContext({
    document, window:{__TAURI__:{core, event}}, navigator:{}, TextEncoder, URL,
    setInterval() { const timer = {}; timers.add(timer); return timer; },
    clearInterval(timer) { timers.delete(timer); },
    setTimeout(callback, delay) { timeouts.set(callback, delay); return callback; },
    clearTimeout(callback) { timeouts.delete(callback); }
  });
  const run = source => vm.runInContext(source, ctx);
  for (const name of ["models.js", "review.js", "desktop.js"]) run(read(name));
  await settled();
  const select = name => el("host-list").children.find(button => button.value === name).click();
  if (!onReady) {
    run('page("agents")');
    await settled();
    select("dsh");
  }
  const consent = () => {
    el("capture-consent").checked = true;
    el("capture-consent").onchange();
  };
  return {calls, mock, el, run, select, consent, listeners, timers, timeouts};
}

test("paired activity is per host, refreshes without flushing and clears offline", async () => {
  const {mock, calls, el, select, run, consent} = await owner("normal");
  assert.equal(el("agent-activity").hidden, true);
  mock.activity = {reads:3, writes:1, last_read:"2026-12-24T00:00:00Z", last_write:null};
  consent();
  await el("activity-refresh").click();
  assert.equal(el("agent-activity").hidden, false);
  assert.match(el("activity-read").textContent, /查询 3 次 · 最近 /);
  assert.equal(el("activity-write").textContent, "整轮写入 1 次");
  assert.match(el("activity-hint").textContent, /日志采集/);
  assert.equal(el("capture-consent").checked, true);
  assert.equal(calls.some(row => row.op === "flush"), false);
  select("codex");
  assert.equal(el("agent-activity").hidden, true);
  assert.equal(el("activity-read").textContent, "");
  select("dsh");
  mock.mode = "private";
  consent();
  await el("activity-refresh").click();
  assert.equal(el("capture-consent").checked, false);
  assert.equal(el("pair").elements.capture.value, "private");
  run('offline("core_stopped")');
  assert.equal(el("agent-activity").hidden, true);
  assert.equal(el("activity-write").textContent, "");
});

test("read-only activity shows zero separately from an unpaired or old core", async () => {
  const {mock, el, run} = await owner();
  mock.activity = {reads:0, writes:0, last_read:null, last_write:null};
  await run("inspect(false)");
  assert.equal(el("activity-read").textContent, "查询 0 次");
  assert.equal(el("activity-write").hidden, true);
  el("pair").elements.capture.value = "private";
  await el("activity-refresh").click();
  assert.equal(el("pair").elements.capture.value, "private");
  mock.activity = undefined;
  await el("activity-refresh").click();
  assert.equal(el("agent-activity").hidden, true);
  assert.equal(el("activity-read").textContent, "");
});

test("a restored note takes keyboard input as soon as its privacy and service are ready", async () => {
  const view = {page:"write", selected:"dsh", theme:"light", filter:"current", privacy:"private", notes:[]};
  const app = await owner("off", null, () => ({view}));
  assert.equal(app.run("mode()"), "private");
  assert.equal(app.run('document.activeElement === $("text")'), true);
  assert.equal(app.el("text").value, "");
});

test("restoring never steals focus from other pages, existing controls or a hidden window", async () => {
  const view = {page:"write", selected:"dsh", theme:"dark", filter:"pending", privacy:"normal", notes:[]};
  for (const scenario of ["other", "hidden", "focused", "dialog"]) {
    const app = await owner("off", null, (_, document) => {
      if (scenario === "other") return {view:{...view, page:"device"}};
      if (scenario === "hidden") return {view, hidden:true, ticket:1};
      if (scenario === "focused") document.activeElement = document.getElementById("theme-toggle");
      if (scenario === "dialog") document.getElementById("discard").open = true;
      return {view};
    });
    assert.equal(app.run('document.activeElement === $("text")'), false, scenario);
    if (scenario === "focused") assert.equal(app.run('document.activeElement === $("theme-toggle")'), true);
  }
});

test("a note restored while hidden focuses once on first show", async () => {
  const {listeners, run} = await owner("off", null, () => ({hidden:true, ticket:2}));
  const tray = hidden => listeners.get("tray-state")({payload:hidden});
  assert.equal(run('document.activeElement === $("text")'), false);
  tray(false);
  assert.equal(run('document.activeElement === $("text")'), true);
  await settled();
  run("document.activeElement = document.body");
  tray(true);
  tray(false);
  assert.equal(run('document.activeElement === $("text")'), false);
});

test("an exit requested during startup takes precedence over note focus", async () => {
  const {calls, run} = await owner("off", null, (listeners, _, mock) => {
    mock.onStatus = () => listeners.get("request-quit")();
    return {};
  });
  assert.equal(calls.at(-1).op, "quit");
  assert.equal(run('document.activeElement === $("text")'), false);
});

test("a lost readiness response leaves the editor inert and retries the private view before editing", async () => {
  let attempts = 0;
  const {el, run, calls} = await owner("off", null, () => {
    if (!attempts++) throw "response_lost";
    return {view:{page:"write", selected:"dsh", theme:"light", filter:"pending", privacy:"private", notes:[]}};
  });
  assert.ok(el("write").inert && el("rail").inert);
  assert.equal(el("failure").hidden, false);
  assert.equal(run('document.activeElement === $("text")'), false);
  assert.equal(calls.length, 0);
  await el("retry").click();
  assert.equal(attempts, 2);
  assert.deepEqual(calls, [{op:"start"}, {op:"capture_status"}]);
  assert.equal(el("write").inert, false);
  assert.equal(run("mode()"), "private");
});

test("a later activation wins over the earlier hidden state in the ready response", async () => {
  const {timers, timeouts} = await owner("off", null, listeners => {
    listeners.get("tray-state")({payload:false});
    return {hidden:true, ticket:42};
  });
  assert.equal(timers.size, 1);
  assert.equal(timeouts.size, 0);
});

test("a temporary busy state delays idle release without starting a polling loop", async () => {
  const {run, listeners, timeouts, calls} = await owner();
  listeners.get("tray-state")({payload:true});
  listeners.get("tray-idle")({payload:5});
  const first = timeouts.keys().next().value;
  timeouts.delete(first);
  run("checking = true");
  await first();
  assert.equal(timeouts.size, 0);
  assert.equal(calls.some(call => call.op === "release"), false);
  run("checking = false; afterWork()");
  assert.equal(timeouts.size, 1);
  await timeouts.keys().next().value();
  assert.equal(calls.at(-1).op, "release");
  assert.equal(calls.at(-1).ticket, 5);
});

test("only a still hidden, idle owner offers a small view snapshot after the grace period", async () => {
  const {calls, el, run, listeners, timeouts} = await owner();
  const hide = ticket => {
    listeners.get("tray-state")({payload:true});
    listeners.get("tray-idle")({payload:ticket});
  };
  const wake = () => listeners.get("tray-state")({payload:false});
  run('page("write")');
  el("compose").elements.privacy.value = "private";
  run('recordSessionNote({id:"receipt-id"}, "private")');
  hide(2);
  assert.equal(timeouts.size, 1);
  const late = timeouts.keys().next().value;
  wake();
  assert.equal(timeouts.size, 0);
  await late();
  await settled();
  assert.equal(calls.some(r => r.op === "release"), false);
  hide(3);
  const [[fire, delay]] = timeouts;
  assert.equal(delay, 15000);
  await fire();
  const actual = calls.at(-1);
  assert.equal(actual.op, "release");
  assert.equal(actual.ticket, 3);
  assert.deepEqual(actual.view, {page:"write", theme:"dark", selected:"dsh",
    privacy:"private", filter:"pending", notes:[{id:"receipt-id", privacy:"private", at:actual.view.notes[0].at}]});
  assert.equal(run("document.body.inert"), false);
  const restored = await owner("off", actual.view);
  assert.equal(restored.el("compose").elements.privacy.value, "private");
  assert.equal(restored.run("sessionNotes[0].id"), "receipt-id");
});

test("edits, composition, pending work, unconfirmed choices and searches all retain the window", async () => {
  const {run, el, listeners} = await owner();
  assert.equal(run("snapshot()"), null);
  listeners.get("tray-state")({payload:true});
  assert.ok(run("snapshot()"));
  for (const name of ["composing", "busy", "checking", "quitPending", "resumePending"]) {
    run(name + " = true");
    assert.equal(run("snapshot()"), null, name);
    run(name + " = false");
  }
  run('pending = {text:"test"}');
  assert.equal(run("snapshot()"), null);
  run("pending = null");
  for (const id of ["text", "review-search"]) {
    el(id).value = " ";
    assert.equal(run("snapshot()"), null);
    el(id).value = "";
  }
  el("discard").open = true;
  assert.equal(run("snapshot()"), null);
  el("discard").open = false;
  el("pair").elements.capture.value = "private";
  assert.equal(run("snapshot()"), null);
  el("pair").elements.capture.value = "off";
  assert.ok(run("snapshot()"));
  el("model-form").oninput({target:el("model-name")});
  assert.equal(run("snapshot()"), null);
});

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
