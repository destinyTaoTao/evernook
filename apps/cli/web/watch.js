"use strict";

const kinds = {active:"活跃事项", care:"关怀", user:"用户画像", soul:"核心人设",
  fact:"事实", episode:"共同经历", experience:"经验", insight:"洞察"};
const roles = {user:"用户", assistant:"助理", tool:"工具"};
const lookup = id => document.getElementById(id);
const filter = lookup("filter");
for (const [value, label] of Object.entries(kinds)) filter.add(new Option(label, value));
const access = location.hash.slice(1) || sessionStorage.getItem("watch-access");
if (location.hash) {
  sessionStorage.setItem("watch-access", access);
  history.replaceState(null, "", "/");
}

function applyTheme(theme) {
  const next = theme === "light" ? "light" : "dark";
  document.documentElement.dataset.theme = next;
  const toggle = lookup("theme-toggle");
  if (toggle) {
    toggle.setAttribute("aria-label", next === "dark" ? "切换浅色主题" : "切换深色主题");
    toggle.setAttribute("aria-pressed", String(next === "light"));
  }
  try { localStorage.setItem("evernook-theme", next); } catch {}
}

(() => {
  let saved = "dark";
  try { saved = localStorage.getItem("evernook-theme") || "dark"; } catch {}
  applyTheme(saved);
  lookup("theme-toggle")?.addEventListener("click", () => {
    applyTheme(document.documentElement.dataset.theme === "dark" ? "light" : "dark");
  });
})();
let data;
let traceId;
let timer;
let generation = 0;
let activeView = "overview";
let lastMainView = "overview";
let overviewEtag = null;

function node(tag, text, className) {
  const el = document.createElement(tag);
  if (text != null) el.textContent = text;
  if (className) el.className = className;
  return el;
}

function date(value) {
  return new Date(value).toLocaleString("zh-CN", {hour12:false});
}

function entryName(value) {
  return value === "@notes" ? "本机手记" : value;
}

function byline(row) {
  return [date(row.occurred), roles[row.role] || row.role, entryName(row.entry)].join(" · ");
}

function showView(name) {
  activeView = name;
  if (name === "overview" || name === "graph") lastMainView = name;
  const entitiesActive = name === "records" && typeof explorer !== "undefined" && explorer.isEntityView();
  lookup("overview").hidden = name !== "overview";
  lookup("graph-view").hidden = name !== "graph";
  lookup("records").hidden = name !== "records";
  lookup("quick-search").hidden = name !== "overview";
  lookup("overview-tab").setAttribute("aria-pressed", String(name === "overview"));
  lookup("graph-tab").setAttribute("aria-pressed", String(name === "graph"));
  lookup("entities-tab")?.setAttribute("aria-pressed", String(entitiesActive));
  lookup("records-tab").setAttribute("aria-pressed", String(name === "records" && !entitiesActive));
  if (name === "records") return explorer.refresh();
  explorer.clear();
  if (name === "graph") return memoryGraph.refresh(data?.checkpoint);
}

function showRecords(records) {
  return showView(records ? "records" : lastMainView);
}

lookup("overview-tab").addEventListener("click", () => showView("overview"));
lookup("graph-tab").addEventListener("click", () => showView("graph"));
lookup("entities-tab")?.addEventListener("click", () => {
  if (lookup("records").hidden || !explorer.isEntityView()) explorer.open({resource:"entities"});
});
lookup("records-tab").addEventListener("click", () => {
  if (lookup("records").hidden || explorer.isEntityView()) {
    explorer.open({resource:data?.distribution?.total ? "memories" : "evidence"});
  }
});
lookup("quick-search").addEventListener("submit", event => {
  event.preventDefault();
  const resource = lookup("quick-resource").value;
  const search = lookup("quick-text").value.trim();
  explorer.open({resource, ...(search && {search}), ...(resource === "memories" && {state:"all"})});
});
document.addEventListener("keydown", event => {
  if (event.isComposing || event.altKey || event.metaKey || event.ctrlKey) return;
  if (event.key === "Escape") {
    if (document.activeElement?.matches("#quick-text, #graph-filter")) {
      document.activeElement.blur();
      return;
    }
    if (activeView === "graph" && !lookup("graph-inspector").hidden) {
      lookup("graph-inspector-close").click();
      return;
    }
    if (!lookup("records").hidden && !event.target.closest("input,select,textarea,[contenteditable]")) {
      lookup("catalog-back").click();
    }
    return;
  }
  if (event.key !== "/" || event.target.closest("input,select,textarea,[contenteditable]")) return;
  const input = lookup(activeView === "graph" ? "graph-filter" : lookup("records").hidden ? "quick-text" : "search");
  if (!input || input.closest("[hidden]")) return;
  event.preventDefault();
  input.focus();
  input.select();
});
lookup("all-sessions").addEventListener("click", () => explorer.open({resource:"sessions"}));
lookup("today-open").addEventListener("click", () => explorer.open({resource:"evidence",day:data.activity.at(-1).day}));
lookup("pending-open").addEventListener("click", () => explorer.open({resource:"memories",state:"pending"}));
lookup("runs-open").addEventListener("click", () => {
  const history = lookup("jobs").querySelector("details");
  if (history) history.open = true;
  lookup("jobs-heading").focus({preventScroll:true});
  lookup("jobs-heading").scrollIntoView({block:"center"});
});

function drawActivity(days) {
  const week = node("div", null, "week");
  const peak = Math.max(1, ...days.map(row => row.count));
  const today = days.at(-1);
  lookup("today-open").disabled = false;
  lookup("today-count").textContent = String(today.count);
  lookup("overview-date").textContent = new Date(today.day + "T12:00:00").toLocaleDateString("zh-CN",
    {year:"numeric", month:"long", day:"numeric", weekday:"long"});
  lookup("week-total").textContent = "共 " + days.reduce((sum, row) => sum + row.count, 0) + " 条";
  for (const row of days) {
    const day = node("button", null, "day");
    day.type = "button";
    day.addEventListener("click", () => explorer.open({resource:"evidence",day:row.day}));
    const plot = node("div", null, "plot");
    const bar = node("div", null, "bar");
    bar.style.height = row.count ? Math.max(4, 100 * row.count / peak) + "%" : "0%";
    plot.append(bar);
    day.title = row.day + "，" + row.count + " 条原话";
    day.setAttribute("aria-label", day.title);
    day.dataset.day = row.day;
    day.append(node("strong", String(row.count)), plot, node("span", row === today ? "今天" : row.day.slice(5).replace("-", "/")));
    week.append(day);
  }
  lookup("activity").replaceChildren(week);
}

function drawEntries(rows, total, local, desktop) {
  const target = lookup("entries");
  lookup("entry-total").textContent = total > rows.length ? "最近 " + rows.length + " / " + total : String(total);
  if (!rows.length) {
    if (local) {
      const start = node("div", null, "first-note");
      const line = node("p");
      if (desktop) line.textContent = "回到忆栖主窗口，写一条普通手记并保存。私密手记仅留在本机，观察台不可见。";
      else line.append("回到忆栖启动窗口，输入 ", node("kbd", "1"), " 并回车，再写下一句话。");
      start.append(node("h3","记下第一条手记"), line,
        node("p","保存后会在这里看到入口。按 / 搜索关键词或编号。", "section-note"));
      target.replaceChildren(start);
      return;
    }
    target.replaceChildren(node("h3","第一条原话会出现在这里"),
      node("p","在已开启采集的入口完成一轮 Normal 对话，即可按入口或关键词查找。只读 MCP 不会写入对话。","section-note"));
    return;
  }
  const table = node("table",null,"sources");
  const header = table.createTHead().insertRow();
  for (const label of ["入口","会话","原话","最后接收"]) header.append(node("th",label));
  const body = table.createTBody();
  for (const item of rows) {
    const row = body.insertRow();
    const label = entryName(item.entry);
    const button = explorer.link(label, {resource:"evidence", entry:item.entry});
    button.setAttribute("aria-label", "查看 " + label + " 的原话");
    row.insertCell().append(button);
    row.insertCell().textContent = item.sessions;
    row.insertCell().textContent = item.count;
    const time = node("time", new Date(item.last_at).toLocaleString("zh-CN", {
      month:"2-digit", day:"2-digit", hour:"2-digit", minute:"2-digit", hour12:false
    }));
    time.dateTime = item.last_at;
    time.title = date(item.last_at);
    row.insertCell().append(time);
  }
  target.replaceChildren(table);
}

function drawDistribution(distribution) {
  const counts = new Map(Object.entries(distribution.counts).filter(([, count]) => count > 0));
  const fragment = document.createDocumentFragment();
  for (const [kind, count] of [...counts].sort((a, b) => b[1] - a[1])) {
    const button = node("button", null, "dist-row");
    const bar = node("progress");
    bar.max = distribution.total;
    bar.value = count;
    bar.setAttribute("aria-hidden", "true");
    button.append(node("span", kinds[kind]), bar, node("b", String(count)));
    button.addEventListener("click", () => {
      explorer.open({resource:"memories", kind});
    });
    fragment.append(button);
  }
  lookup("distribution-total").textContent = "共 " + distribution.total + " 条";
  if (!counts.size) fragment.append(node("p", "还没有生效记忆。", "empty"),
    node("p","无需等待沉淀，采集后即可搜索原话。","section-note"), explorer.link("浏览原话", {resource:"evidence"}));
  lookup("distribution").replaceChildren(fragment);
}

function appendQuotes(container, sources) {
  for (const source of sources) {
    const quote = node("blockquote", source.quote + (source.clipped ? "…" : ""));
    quote.append(node("div", byline(source), "meta"));
    if (source.id) quote.append(explorer.link("查看原话", {resource:"evidence_detail", id:source.id},
      {start:source.start, end:source.end}));
    container.append(quote);
  }
}

function drawTrace(rows) {
  const target = lookup("trace-body");
  const index = Math.max(0, rows.findIndex(row => row.id === traceId));
  const row = rows[index];
  traceId = row?.id;
  lookup("trace-index").textContent = row ? (index + 1) + " / " + rows.length : "0 / 0";
  lookup("trace-prev").disabled = index === 0;
  lookup("trace-next").disabled = index + 1 >= rows.length;
  if (!row) {
    target.replaceChildren(node("p", "保存手记或采纳模型整理的记忆后，可以在这里逐条核对。", "trace-empty"));
    return;
  }
  const flow = node("div", null, "flow");
  const output = node("div", null, "trace-output");
  const state = row.state === "current" ? "当前生效" : "历史版本";
  const details = explorer.link("查看记忆详情", {resource:"memory_detail",id:row.id});
  const graphBtn = node("button", "在图谱中展开", "record-link");
  graphBtn.type = "button";
  graphBtn.addEventListener("click", () => memoryGraph.open("m:" + row.id));
  if (row.manual) {
    const source = row.sources[0];
    const links = node("div", null, "note-links");
    links.append(explorer.link("查看原话", {resource:"evidence_detail",id:source.id},
      {start:source.start,end:source.end}), details, graphBtn);
    output.classList.add("manual");
    output.append(node("h3","本机手记 · " + state), node("p",row.text),
      node("div","逐字保存于 " + date(source.occurred), "meta"), links);
  } else {
    const input = node("div", null, "trace-input");
    input.append(node("h3", "引用原话（" + row.sources.length + "）"));
    appendQuotes(input, row.sources);
    const link = node("div", null, "trace-link");
    const joint = node("i", null, "joint");
    joint.setAttribute("aria-hidden", "true");
    link.append(joint, node("span", row.confirmed ? "人工确认" : "自动采纳"));
    const links = node("div", null, "note-links");
    links.append(details, graphBtn);
    output.append(node("h3", (kinds[row.kind] || row.kind) + " · " + state), node("p", row.text),
      node("div", "采纳于 " + date(row.decided), "meta"), links);
    flow.append(input, link);
  }
  flow.append(output);
  target.replaceChildren(flow);
  for (const button of lookup("reviews").children) {
    button.setAttribute("aria-pressed", String(button.dataset.id === traceId));
  }
}

function stepTrace(delta) {
  if (!data) return;
  const rows = data.reviews;
  const next = rows[rows.findIndex(row => row.id === traceId) + delta];
  if (next) {
    traceId = next.id;
    drawTrace(rows);
    const button = lookup(delta > 0 ? "trace-next" : "trace-prev");
    if (button.disabled) lookup(delta > 0 ? "trace-prev" : "trace-next").focus({preventScroll:true});
  }
}

lookup("trace-prev").addEventListener("click", () => stepTrace(-1));
lookup("trace-next").addEventListener("click", () => stepTrace(1));

function drawReviews(rows) {
  const target = lookup("reviews");
  const focused = document.activeElement.closest("#reviews button")?.dataset.id;
  const fragment = document.createDocumentFragment();
  for (const row of rows) {
    const button = node("button", null, "review");
    button.type = "button";
    button.dataset.id = row.id;
    button.setAttribute("aria-controls", "trace-body");
    button.append(node("span", row.manual ? "手记" : kinds[row.kind], "type"), node("span", row.text, "review-body"));
    if (row.state !== "current") button.append(node("span","历史","archived"));
    button.addEventListener("click", () => {
      traceId = row.id;
      drawTrace(rows);
      if (window.matchMedia("(max-width: 960px)").matches) lookup("trace-heading").scrollIntoView({block:"start"});
    });
    fragment.append(button);
  }
  target.replaceChildren(fragment);
  document.querySelector(".archive").hidden = rows.length === 0;
  drawTrace(rows);
  if (focused) Array.from(target.children).find(el => el.dataset.id === focused)?.focus({preventScroll:true});
}

function localGuide() {
  const list = node("dl", null, "local-guide");
  for (const [shortcut,title,description] of [
    ["1","记一条","保存原话和逐字引用的手记，立即可查。"],
    ["2","接入宿主","为 Codex、Claude Code 等生成专用配置，默认只读。"],
    ["3","检查与补投","核对授权，重试离线期间的完整问答。"],
    ["5","本机查找","含私密原话。输入 6 可按原话 ID 隐藏记录。"]
  ]) {
    const action = node("dt");
    action.append(node("kbd",shortcut),title);
    list.append(action,node("dd",description));
  }
  return list;
}

function drawJobs(diagnostics, at, local, desktop) {
  const target = lookup("jobs");
  lookup("runs-label").textContent = local ? "运行模式" : "沉淀运行";
  lookup("jobs-heading").textContent = local ? "启动窗口操作" : "沉淀任务";
  lookup("scope").textContent = diagnostics ? "Normal 只读 · 全库任务统计" : "Normal 只读";
  lookup("resource").querySelector('[value="runs"]').hidden = !diagnostics;
  lookup("runs-open").disabled = !diagnostics && !local;
  if (local) {
    const archive = document.querySelector(".archive");
    if (archive.nextElementSibling !== document.querySelector(".capture"))
      lookup("overview").insertBefore(archive, document.querySelector(".capture"));
    lookup("trace-heading").textContent = "记忆溯源";
    lookup("queue-state").textContent = "本机";
    lookup("queue-hint").textContent = "使用说明";
    if (desktop) {
      lookup("jobs-heading").textContent = "桌面操作";
      target.replaceChildren(node("p", "在忆栖主窗口保存手记、接入助手或补投离线问答。这里只显示普通记忆。"),
        node("p", "关闭窗口后服务仍在运行。通过托盘菜单退出忆栖，服务才会停止。", "section-note"));
    } else {
      target.replaceChildren(node("p", "在忆栖终端输入编号。本次服务不调用模型。", "section-note"), localGuide());
    }
    return;
  }
  if (!diagnostics) {
    lookup("queue-state").textContent = "未开启";
    lookup("queue-hint").textContent = "需开启任务诊断";
    target.replaceChildren(node("p", "本次观察未开启任务诊断。", "empty"),
      node("p", "在本机终端重新打开观察台，可查看全库任务统计和梦境时间。", "section-note"),
      node("code", "evernook watch <账本目录> --jobs", "command"));
    return;
  }
  const states = {completed:"完成", retry:"失败待重试", partial:"本批已处理", model_unconfigured:"未配置模型", no_evidence:"无可用证据"};
  const counts = node("div", null, "job-counts");
  const jobs = diagnostics.jobs;
  lookup("queue-state").textContent = jobs.retry ? jobs.retry + " 待重试" : jobs.leased ? jobs.leased + " 处理中" :
    jobs.queued ? jobs.queued + " 待处理" : "空闲";
  lookup("queue-hint").textContent = "查看任务状态";
  for (const [key, label] of Object.entries({queued:"待处理", leased:"处理中", retry:"等待重试", finished:"已完成"})) {
    const item = node("div");
    item.append(node("strong", String(jobs[key] || 0)), node("span", label));
    counts.append(item);
  }
  const schedule = node("p", null, "schedule");
  schedule.append(node("span", "每日梦境"), node("strong", at == null ? "自动调度已关闭" : "本机时间 " + at));
  target.replaceChildren(node("p", "全库任务 · 含私密分区", "section-note"), counts, schedule);
  const history = node("details", null, "job-history");
  history.open = Boolean(drawJobs.expanded);
  history.addEventListener("toggle", () => { if (history.isConnected) drawJobs.expanded = history.open; });
  history.append(node("summary", "最近任务结果（" + diagnostics.recent.length + "）"));
  for (const run of diagnostics.recent) {
    const row = node("div", null, "job-row");
    row.append(node("strong", (run.kind === "dream" ? "每日冥想" : "会话沉淀") + " · " + (states[run.state] || run.state)),
      node("div", date(run.at) + " · 存入草案 " + run.accepted + " · 丢弃 " + run.rejected +
        (run.error ? " · " + run.error : ""), "meta"));
    if (run.rejection_reasons) {
      row.append(node("div", Object.entries(run.rejection_reasons).map(([reason, count]) =>
        reason + " × " + count).join(" · "), "meta"));
    }
    if (run.partitions && Object.keys(run.partitions).length) {
      const labels = {completed:"完成", waiting_model:"等待可用模型", retry:"等待重试", no_visible_sources:"已无可见原文"};
      row.append(node("div", Object.entries(run.partitions).map(([tier, state]) =>
        (tier === "private" ? "Private" : "Normal") + " · " + (labels[state] || state)).join(" / "), "meta"));
    }
    history.append(row);
  }
  if (diagnostics.recent.length) target.append(history);
  else target.append(node("p", jobs.queued ? "队列中有待处理内容。后台模型未运行时，原话仍可查询。" : "尚无任务执行结果。", "empty"));
  target.append(explorer.link("查看逐次运行记录", {resource:"runs"}));
}

function clearData(message, { banner = "", retryable = false } = {}) {
  data = undefined;
  traceId = undefined;
  overviewEtag = null;
  lookup("trace-prev").disabled = lookup("trace-next").disabled = true;
  lookup("signal").textContent = message;
  lookup("signal").classList.remove("live");
  lookup("sync").textContent = "每 3 秒刷新";
  const bar = lookup("offline-bar");
  if (bar) {
    bar.hidden = !banner;
    lookup("offline-reason").textContent = banner;
    lookup("offline-retry").hidden = !retryable;
  }
  explorer.clear();
  if (typeof memoryGraph !== "undefined") memoryGraph.clear();
  for (const id of ["today-open","pending-open","runs-open"]) lookup(id).disabled = true;
  lookup("pending-open").classList.remove("has-pending");
  for (const id of ["today-count","pending-count","queue-state"]) lookup(id).textContent = "—";
  lookup("resource").querySelector('[value="runs"]').hidden = true;
  lookup("scope").textContent = "本机只读";
  lookup("runs-label").textContent = "沉淀运行";
  lookup("jobs-heading").textContent = "沉淀任务";
  lookup("queue-hint").textContent = "查看任务状态";
  document.querySelector(".archive").hidden = true;
  for (const id of ["overview-date","week-total","activity","entry-total","entries","distribution",
    "distribution-total","reviews","jobs","trace-body","trace-index"]) lookup(id).replaceChildren();
}

lookup("offline-retry")?.addEventListener("click", refresh);

function applyOverview(next) {
  const previous = data;
  data = next;
  lookup("pending-count").textContent = String(next.pending_total);
  lookup("pending-open").disabled = false;
  lookup("pending-open").classList.toggle("has-pending", next.pending_total > 0);
  if (JSON.stringify(previous?.distribution) !== JSON.stringify(next.distribution)) drawDistribution(next.distribution);
  if (JSON.stringify(previous?.activity) !== JSON.stringify(next.activity)) drawActivity(next.activity);
  if (previous?.entry_total !== next.entry_total || JSON.stringify(previous?.entries) !== JSON.stringify(next.entries))
    drawEntries(next.entries, next.entry_total, next.local_mode, next.desktop);
  if (JSON.stringify(previous?.reviews) !== JSON.stringify(next.reviews)) drawReviews(next.reviews);
  if (!previous || previous.dream_at !== next.dream_at || JSON.stringify(previous.diagnostics) !== JSON.stringify(next.diagnostics))
    drawJobs(next.diagnostics, next.dream_at, next.local_mode, next.desktop);
}

async function refresh() {
  const request = ++generation;
  clearTimeout(timer);
  if (document.hidden) { clearData("已暂停"); return; }
  try {
    const headers = { Authorization: "Bearer " + (access || "") };
    if (overviewEtag && data) headers["If-None-Match"] = overviewEtag;
    const response = await fetch("/overview", {
      headers, cache: "no-store", signal: AbortSignal.timeout(5000)
    });
    if (request !== generation) return;
    if (response.status === 403) {
      clearData("链接未授权或已过期", {
        banner: "观察链接未授权或已失效，请从桌面端或本机终端重新打开完整链接。",
        retryable: false
      });
      return;
    }
    if (response.status !== 304 || !data) {
      if (!response.ok) throw new Error();
      const next = await response.json();
      if (request !== generation) return;
      overviewEtag = response.headers.get("ETag");
      applyOverview(next);
    }
    // A 304 validates only the overview. Queries can be behind or awaiting a retry.
    await memoryGraph.refresh(data.checkpoint);
    if (request !== generation) return;
    if (!lookup("records").hidden) await explorer.refresh(data.checkpoint);
    if (request !== generation) return;
    if (lookup("offline-bar")) lookup("offline-bar").hidden = true;
    lookup("signal").textContent = "观察台已连接";
    lookup("signal").classList.add("live");
    lookup("sync").textContent = "同步于 " + new Date().toLocaleTimeString("zh-CN", {hour12:false});
  } catch {
    if (request === generation) clearData("暂时无法读取，正在重试", {
      banner: "无法连接到本机观察服务，请确认 EverNook 桌面端或终端服务仍在运行。",
      retryable: true
    });
  }
  if (request === generation) timer = setTimeout(refresh, 3000);
  return request === generation && Boolean(data);
}

document.addEventListener("visibilitychange", refresh);
window.addEventListener("pagehide", () => { generation++; clearTimeout(timer); clearData("已暂停"); });
window.addEventListener("pageshow", refresh);
