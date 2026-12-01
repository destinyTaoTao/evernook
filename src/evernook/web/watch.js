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
  if (records) explorer.refresh();
  else explorer.clear();
}

lookup("overview-tab").addEventListener("click", () => showRecords(false));
lookup("records-tab").addEventListener("click", () => showRecords(true));

function drawActivity(days) {
  const week = node("div", null, "week");
  const peak = Math.max(1, ...days.map(row => row.count));
  for (const row of days) {
    const day = node("button", null, "day");
    day.type = "button";
    day.addEventListener("click", () => explorer.open({resource:"evidence",day:row.day}));
    const plot = node("div", null, "plot");
    const bar = node("div", null, "bar");
    bar.style.height = (100 * row.count / peak) + "%";
    plot.append(bar);
    day.title = row.day + "，" + row.count + " 条原话";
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
    node("div", "采纳于 " + date(row.decided), "meta"));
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
    fragment.append(details);
  }
  if (!rows.length) fragment.append(node("p", "尚无可展示的已采纳沉淀。", "empty"));
  target.replaceChildren(fragment);
  if (focused) Array.from(target.children).find(el => el.dataset.id === focused)?.querySelector("summary")?.focus({preventScroll:true});
}

function drawJobs(diagnostics) {
  const target = lookup("jobs");
  lookup("scope").textContent = diagnostics ? "Normal 内容 · 全库任务诊断" : "本机只读 · Normal";
  lookup("resource").querySelector('[value="runs"]').hidden = !diagnostics;
  if (!diagnostics) {
    target.replaceChildren(node("p", "在可信终端运行 evernook watch <账本目录> --jobs，可查看全库任务计数和最近处理结果。", "section-note"));
    return;
  }
  const states = {completed:"完成", retry:"失败待重试", partial:"本批已处理", model_unconfigured:"未配置模型", no_evidence:"无可用证据"};
  const counts = node("div", null, "job-counts");
  for (const [key, label] of Object.entries({queued:"待处理", leased:"处理中", retry:"等待重试", finished:"已完成"})) {
    counts.append(node("span", label + " " + (diagnostics.jobs[key] || 0)));
  }
  target.replaceChildren(node("p", "全库统计含私密分区 · 每个任务仅保留最近一次结果", "section-note"), counts);
  for (const run of diagnostics.recent) {
    const row = node("div", null, "job-row");
    row.append(node("strong", (run.kind === "dream" ? "每日冥想" : "会话沉淀") + " · " + (states[run.state] || run.state)),
      node("div", date(run.at) + " · 存入草案 " + run.accepted + " · 丢弃 " + run.rejected +
        (run.error ? " · " + run.error : ""), "meta"));
    if (run.partitions && Object.keys(run.partitions).length) {
      const labels = {completed:"完成", waiting_model:"等待可用模型", retry:"等待重试", no_visible_sources:"已无可见原文"};
      row.append(node("div", Object.entries(run.partitions).map(([tier, state]) =>
        (tier === "private" ? "Private" : "Normal") + " · " + (labels[state] || state)).join(" / "), "meta"));
    }
    target.append(row);
  }
  if (!diagnostics.recent.length) target.append(node("p", "尚无任务执行结果。", "empty"));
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
  for (const id of ["activity", "distribution", "distribution-total", "reviews", "jobs", "trace-body", "trace-index"]) lookup(id).replaceChildren();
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
    if (JSON.stringify(previous?.distribution) !== JSON.stringify(next.distribution)) drawDistribution(next.distribution);
    if (JSON.stringify(previous?.activity) !== JSON.stringify(next.activity)) drawActivity(next.activity);
    if (JSON.stringify(previous?.reviews) !== JSON.stringify(next.reviews)) drawReviews(next.reviews);
    if (!previous || JSON.stringify(previous.diagnostics) !== JSON.stringify(next.diagnostics)) drawJobs(next.diagnostics);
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
