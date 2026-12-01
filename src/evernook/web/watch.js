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
}

lookup("overview-tab").addEventListener("click", () => showRecords(false));
lookup("records-tab").addEventListener("click", () => showRecords(true));

function drawActivity(days) {
  const week = node("div", null, "week");
  const peak = Math.max(1, ...days.map(row => row.count));
  for (const row of days) {
    const day = node("div", null, "day");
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

function drawDistribution(records) {
  const counts = new Map();
  for (const row of records) counts.set(row.kind, (counts.get(row.kind) || 0) + 1);
  const fragment = document.createDocumentFragment();
  for (const [kind, count] of [...counts].sort((a, b) => b[1] - a[1])) {
    const button = node("button", null, "dist-row");
    const bar = node("progress");
    bar.max = records.length;
    bar.value = count;
    bar.setAttribute("aria-hidden", "true");
    button.append(node("span", kinds[kind]), bar, node("b", String(count)));
    button.addEventListener("click", () => {
      filter.value = kind;
      drawMemories();
      showRecords(true);
      filter.focus();
    });
    fragment.append(button);
  }
  lookup("distribution-total").textContent = "本页 " + records.length + " 条";
  if (!counts.size) fragment.append(node("p", "暂无生效记忆。", "empty"));
  lookup("distribution").replaceChildren(fragment);
}

function appendQuotes(container, sources) {
  for (const source of sources) {
    const quote = node("blockquote", source.quote + (source.clipped ? "…" : ""));
    quote.append(node("div", byline(source), "meta"));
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
    target.append(row);
  }
  if (!diagnostics.recent.length) target.append(node("p", "尚无任务执行结果。", "empty"));
}

function drawMemories() {
  const target = lookup("memories");
  const opened = new Set(Array.from(target.querySelectorAll("details[open]"), el => el.dataset.id));
  const focused = document.activeElement.closest("details")?.dataset.id;
  const fragment = document.createDocumentFragment();
  const records = data.memories.filter(row => !filter.value || row.kind === filter.value);
  for (const row of records) {
    const article = node("article", null, "memory");
    const meta = node("div", null, "meta");
    meta.append(node("span", kinds[row.kind], "type"), node("time", date(row.decided)));
    article.append(meta, node("p", row.text));
    if (row.sources.length) {
      const details = node("details");
      details.dataset.id = row.id;
      details.open = opened.has(row.id);
      details.append(node("summary", "查看引文（" + row.sources.length + "）"));
      appendQuotes(details, row.sources);
      article.append(details);
    }
    fragment.append(article);
  }
  if (!records.length) fragment.append(node("p", "暂无生效的" + (kinds[filter.value] || "记忆") + "。", "empty"));
  target.replaceChildren(fragment);
  if (focused) Array.from(target.querySelectorAll("details")).find(el => el.dataset.id === focused)
    ?.querySelector("summary").focus({preventScroll:true});
}

function drawEvidence(rows) {
  const list = node("div", null, "timeline");
  for (const row of rows) {
    const entry = node("article", null, "event");
    entry.append(node("div", byline(row), "meta"), node("p", row.text + (row.clipped ? "…" : "")));
    list.append(entry);
  }
  lookup("evidence").replaceChildren(rows.length ? list : node("p", "暂无可显示的 Normal 原话。", "empty"));
}

function clearData(message) {
  data = undefined;
  traceId = undefined;
  lookup("trace-prev").disabled = lookup("trace-next").disabled = true;
  lookup("signal").textContent = message;
  lookup("signal").classList.remove("live");
  lookup("sync").textContent = "每 3 秒刷新";
  lookup("memories").replaceChildren();
  lookup("evidence").replaceChildren();
  for (const id of ["activity", "distribution", "distribution-total", "reviews", "jobs", "trace-body", "trace-index"]) lookup(id).replaceChildren();
}

async function refresh() {
  const request = ++generation;
  clearTimeout(timer);
  if (document.hidden) { clearData("已暂停"); return; }
  try {
    const response = await fetch("/snapshot", {headers:{Authorization:"Bearer " + (access || "")},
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
    if (JSON.stringify(previous?.memories) !== JSON.stringify(next.memories)) {
      drawMemories();
      drawDistribution(next.memories);
    }
    if (JSON.stringify(previous?.evidence) !== JSON.stringify(next.evidence)) drawEvidence(next.evidence);
    if (JSON.stringify(previous?.activity) !== JSON.stringify(next.activity)) drawActivity(next.activity);
    if (JSON.stringify(previous?.reviews) !== JSON.stringify(next.reviews)) drawReviews(next.reviews);
    if (!previous || JSON.stringify(previous.diagnostics) !== JSON.stringify(next.diagnostics)) drawJobs(next.diagnostics);
    lookup("signal").textContent = "实时更新";
    lookup("signal").classList.add("live");
    lookup("sync").textContent = "同步于 " + new Date().toLocaleTimeString("zh-CN", {hour12:false});
  } catch {
    if (request === generation) clearData("暂时无法读取，正在重试");
  }
  if (request === generation) timer = setTimeout(refresh, 3000);
}

filter.addEventListener("change", () => { if (data) drawMemories(); });
document.addEventListener("visibilitychange", refresh);
window.addEventListener("pagehide", () => { generation++; clearTimeout(timer); clearData("已暂停"); });
window.addEventListener("pageshow", refresh);
