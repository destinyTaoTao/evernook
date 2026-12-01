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
      for (const source of row.sources) {
        const quote = node("blockquote", source.quote + (source.clipped ? "…" : ""));
        quote.append(node("div", byline(source), "meta"));
        details.append(quote);
      }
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
  lookup("signal").textContent = message;
  lookup("signal").classList.remove("live");
  lookup("sync").textContent = "每 3 秒刷新";
  lookup("memories").replaceChildren();
  lookup("evidence").replaceChildren();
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
    if (JSON.stringify(previous?.memories) !== JSON.stringify(next.memories)) drawMemories();
    if (JSON.stringify(previous?.evidence) !== JSON.stringify(next.evidence)) drawEvidence(next.evidence);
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
