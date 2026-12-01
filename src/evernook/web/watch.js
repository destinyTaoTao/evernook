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
let data;
let traceId;
let timer;
let generation = 0;

function node(tag, text, className) {
  const el = document.createElement(tag);
  if (text != null) el.textContent = text;
  if (className) el.className = className;
  return el;
}

function date(value) {
  return new Date(value).toLocaleString("zh-CN", {hour12:false});
}

function byline(row) {
  return [date(row.occurred), roles[row.role] || row.role, row.entry].join(" · ");
}

function showRecords(records) {
  lookup("records").hidden = !records;
  lookup("overview").hidden = records;
  lookup("records-tab").setAttribute("aria-pressed", String(records));
  lookup("overview-tab").setAttribute("aria-pressed", String(!records));
  if (records) return explorer.refresh();
  explorer.clear();
}

lookup("overview-tab").addEventListener("click", () => showRecords(false));
lookup("records-tab").addEventListener("click", () => {
  if (lookup("records").hidden) explorer.open({resource:"memories"});
});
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
    bar.style.height = (100 * row.count / peak) + "%";
    plot.append(bar);
    day.title = row.day + "，" + row.count + " 条原话";
    day.setAttribute("aria-label", day.title);
    day.dataset.day = row.day;
    day.append(node("strong", String(row.count)), plot, node("span", row.day.slice(5).replace("-", "/")));
    week.append(day);
  }
  lookup("activity").replaceChildren(week);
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
  if (!counts.size) fragment.append(node("p", "暂无生效记忆。", "empty"));
  lookup("distribution").replaceChildren(fragment);
}

function appendQuotes(container, sources) {
  for (const source of sources) {
    const quote = node("blockquote", source.quote + (source.clipped ? "…" : ""));
    quote.append(node("div", byline(source), "meta"));
    if (source.id) quote.append(explorer.link("查看原话", {resource:"evidence_detail", id:source.id}));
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
    target.replaceChildren(node("p", "有来自可见原话的模型沉淀被采纳后，可以在这里逐条核对。", "trace-empty"));
    return;
  }
  const flow = node("div", null, "flow");
  const input = node("div", null, "trace-input");
  input.append(node("h3", "引用原话（" + row.sources.length + "）"));
  appendQuotes(input, row.sources);
  const link = node("div", null, "trace-link");
  const joint = node("i", null, "joint");
  joint.setAttribute("aria-hidden", "true");
  link.append(joint, node("span", row.confirmed ? "人工确认" : "自动采纳"));
  const output = node("div", null, "trace-output");
  output.append(node("h3", "沉淀结果 / " + (kinds[row.kind] || row.kind)), node("p", row.text),
    node("div", "采纳于 " + date(row.decided), "meta"), explorer.link("查看记忆详情", {resource:"memory_detail",id:row.id}));
  flow.append(input, link, output);
  target.replaceChildren(flow);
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
  drawTrace(rows);
  const target = lookup("reviews");
  const opened = new Set(Array.from(target.querySelectorAll("details[open]"), el => el.dataset.id));
  const focused = document.activeElement.closest("#reviews details")?.dataset.id;
  const fragment = document.createDocumentFragment();
  for (const row of rows) {
    const details = node("details", null, "review");
    details.dataset.id = row.id;
    details.open = opened.has(row.id);
    const summary = node("summary");
    summary.append(node("span", kinds[row.kind], "type"), document.createTextNode(row.text));
    details.append(summary, node("span", "生成于 " + date(row.created) + " · " + (row.confirmed ? "经确认采纳" : "自动采纳") +
      "于 " + date(row.decided), "meta"));
    appendQuotes(details, row.sources);
    details.append(explorer.link("查看记忆详情", {resource:"memory_detail",id:row.id}));
    fragment.append(details);
  }
  if (!rows.length) fragment.append(node("p", "尚无可展示的已采纳沉淀。", "empty"));
  target.replaceChildren(fragment);
  if (focused) Array.from(target.children).find(el => el.dataset.id === focused)?.querySelector("summary")?.focus({preventScroll:true});
}

function drawJobs(diagnostics, at) {
  const target = lookup("jobs");
  lookup("scope").textContent = diagnostics ? "Normal 内容 · 全库任务诊断" : "本机只读 · Normal";
  lookup("resource").querySelector('[value="runs"]').hidden = !diagnostics;
  lookup("runs-open").disabled = !diagnostics;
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
  else target.append(node("p", "尚无任务执行结果。", "empty"));
  target.append(explorer.link("查看逐次运行记录", {resource:"runs"}));
}

function clearData(message) {
  data = undefined;
  traceId = undefined;
  lookup("trace-prev").disabled = lookup("trace-next").disabled = true;
  lookup("signal").textContent = message;
  lookup("signal").classList.remove("live");
  lookup("sync").textContent = "每 3 秒刷新";
  explorer.clear();
  for (const id of ["today-open","pending-open","runs-open"]) lookup(id).disabled = true;
  for (const id of ["today-count","pending-count","queue-state"]) lookup(id).textContent = "—";
  lookup("resource").querySelector('[value="runs"]').hidden = true;
  lookup("scope").textContent = "本机只读";
  lookup("queue-hint").textContent = "查看任务状态";
  for (const id of ["overview-date","week-total","activity", "distribution", "distribution-total", "reviews", "jobs", "trace-body", "trace-index"]) lookup(id).replaceChildren();
}

async function refresh() {
  const request = ++generation;
  clearTimeout(timer);
  if (document.hidden) { clearData("已暂停"); return; }
  try {
    const response = await fetch("/overview", {headers:{Authorization:"Bearer " + (access || "")},
      cache:"no-store", signal:AbortSignal.timeout(5000)});
    if (request !== generation) return;
    if (response.status === 403) {
      clearData("请打开终端中的完整链接");
      return;
    }
    if (!response.ok) throw new Error();
    const next = await response.json();
    if (request !== generation) return;
    const previous = data;
    data = next;
    lookup("pending-count").textContent = String(next.pending_total);
    lookup("pending-open").disabled = false;
    if (JSON.stringify(previous?.distribution) !== JSON.stringify(next.distribution)) drawDistribution(next.distribution);
    if (JSON.stringify(previous?.activity) !== JSON.stringify(next.activity)) drawActivity(next.activity);
    if (JSON.stringify(previous?.reviews) !== JSON.stringify(next.reviews)) drawReviews(next.reviews);
    if (!previous || previous.dream_at !== next.dream_at || JSON.stringify(previous.diagnostics) !== JSON.stringify(next.diagnostics))
      drawJobs(next.diagnostics, next.dream_at);
    if (!lookup("records").hidden) await explorer.refresh(next.checkpoint);
    if (request !== generation) return;
    lookup("signal").textContent = "实时更新";
    lookup("signal").classList.add("live");
    lookup("sync").textContent = "同步于 " + new Date().toLocaleTimeString("zh-CN", {hour12:false});
  } catch {
    if (request === generation) clearData("暂时无法读取，正在重试");
  }
  if (request === generation) timer = setTimeout(refresh, 3000);
}

document.addEventListener("visibilitychange", refresh);
window.addEventListener("pagehide", () => { generation++; clearTimeout(timer); clearData("已暂停"); });
window.addEventListener("pageshow", refresh);
