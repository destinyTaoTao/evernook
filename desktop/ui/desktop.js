"use strict";

const $ = id => document.getElementById(id);
const bodies = document.querySelectorAll("main section");
const tabs = document.querySelectorAll("[data-tab]");
const encoder = new TextEncoder();
const hosts = {
  codex: ["Codex", "config.toml", "将 hooks.json 合入专用配置后，在 /hooks 核对并信任。"],
  claude: ["Claude Code", ".mcp.json", "用 --settings 加载 settings.json 中的钩子。"],
  opencode: ["OpenCode", "opencode.json", "完整问答需要由宿主调用 agent-submit 提交。"],
  dsh: ["dsh", "dsh.json", "用 agent-sync 选择一份 dsh v4 日志。"],
  generic: ["通用 MCP", "mcp.json", "完整问答需要由宿主调用 agent-submit 提交。"]
};
const errors = {
  port_busy: "本机端口 18765 已占用。请先退出旧版忆栖或占用该端口的服务。",
  missing_core: "缺少忆栖内核，请重新安装完整应用。记忆目录不会被覆盖。",
  start_failed: "内核未能启动。请检查安装文件和记忆目录的访问权限。",
  permissions: "记忆目录权限不符合要求。请核对目录所有者和共享设置。",
  invalid_directory: "记忆目录无效。请选择程序目录之外的本机路径。",
  layout: "目录中没有可识别的账本。请核对数据目录，现有文件已保留。",
  volume: "记忆目录必须位于支持的本机磁盘，Windows 需使用固定 NTFS 磁盘。",
  core_stopped: "本机服务已停止。请重新启动服务。",
  response_lost: "未收到操作回执。请重新启动服务，核对结果后再试。",
  window_failed: "观察台未能打开，请关闭原窗口后重试。",
  folder_unavailable: "无法打开目录，请检查本机文件和访问权限。",
  source_conflict: "该编号已有不同内容。请先在观察台核对记录。",
  sensitive_note: "这段文字可能包含凭据，未保存。请移除敏感内容后再试。",
  invalid_text: "请填写正文，并保持在 4096 字节以内。",
  capture_already_enabled: "此入口已开启采集。重新生成只读配置不会撤销既有权限。",
  agent_profile_conflict: "此入口已有不同配置。为保护现有接入，未覆盖文件。",
  pairing_conflict: "已有的配对凭据不匹配，请核对助手使用的配置。",
  local_operation_failed: "请检查记忆目录、权限和磁盘空间后重试。"
};
const captureLabels = { off: "仅读取", normal: "普通问答", private: "私密问答" };

let online = false, busy = false, checking = false, pending = null, quitPending = false;
let selected = "codex", profiles = [], checked = false;
const sessionNotes = [];
const currentTheme = () => document.documentElement.dataset.theme === "light" ? "light" : "dark";
const mode = () => $("compose").elements.privacy.value;
const capture = () => $("pair").elements.capture.value;
const byteLength = () => encoder.encode($("text").value).length;
const message = err => errors[err] || "操作未完成，请检查本机服务后重试。";

function applyTheme(theme) {
  const next = theme === "light" ? "light" : "dark";
  document.documentElement.dataset.theme = next;
  $("theme-label").textContent = next === "dark" ? "浅色外观" : "深色外观";
  $("theme-toggle").setAttribute("aria-label", next === "dark" ? "切换浅色外观" : "切换深色外观");
  try { localStorage.setItem("evernook-theme", next); } catch {}
}

(() => {
  let saved = "dark";
  try { saved = localStorage.getItem("evernook-theme") || "dark"; } catch {}
  applyTheme(saved);
  $("theme-toggle").addEventListener("click", () => {
    applyTheme(document.documentElement.dataset.theme === "dark" ? "light" : "dark");
  });
})();

function feedback(id, text, kind = "") {
  $(id).textContent = text;
  $(id).className = "feedback" + (kind ? " " + kind : "");
}

function rowHealthy(row) {
  return Boolean(row && !row.error && row.recall === "ok" && ["ok", "off"].includes(row.writer));
}

function syncHostDots() {
  for (const button of $("host-list").children) {
    const dot = button.querySelector(".host-dot");
    if (!dot) continue;
    const row = profiles.find(item => item.entry === button.value);
    dot.className = "host-dot" + (!checked || !row ? "" : rowHealthy(row) ? " ok" : " err");
  }
}

function sync() {
  document.body.classList.toggle("online", online);
  for (const button of document.querySelectorAll("[data-service]")) button.disabled = !online || busy;
  $("retry").disabled = busy;
  $("save").disabled = !online || busy || !$("text").value.trim() || byteLength() > 4096;
  const current = profiles.find(item => item.entry === selected);
  const fixed = current && current.capture !== "off";
  for (const input of $("pair").elements.capture) input.disabled = busy || !!fixed || !checked;
  $("generate").disabled = !online || busy || !checked || !!current?.error;
  $("profile-folder").disabled = busy || !online;
  for (const button of $("host-list").children) button.disabled = busy;
}

function offline(code) {
  online = false;
  checked = false;
  $("failure").hidden = false;
  $("reason").textContent = message(code);
  $("health").textContent = "服务未启动";
  $("port-badge").hidden = true;
  $("address").textContent = "当前无法连接本机服务。";
  syncHostDots();
  sync();
}

async function invoke(action) {
  const result = await window.__TAURI__.core.invoke("manage", { action });
  if (result.error) throw result.error;
  return result;
}

async function run(job, target = "message") {
  if (busy) return;
  busy = true;
  feedback("message", "");
  sync();
  try {
    await job();
  } catch (error) {
    if (["response_lost", "core_stopped"].includes(error)) offline(error);
    feedback(target, message(error), "bad");
  } finally {
    busy = false;
    sync();
    if (quitPending) {
      quitPending = false;
      requestQuit();
    }
  }
}

function start() {
  return run(async () => {
    $("health").textContent = "正在启动";
    $("port-badge").hidden = true;
    try {
      const state = await invoke({ op: "start" });
      online = true;
      $("health").textContent = "本机运行中";
      $("port-badge").textContent = ":" + state.port;
      $("port-badge").hidden = false;
      $("failure").hidden = true;
      $("location").textContent = state.root;
      $("version").textContent = "EverNook " + state.version;
      $("address").textContent = "127.0.0.1:" + state.port + "  ·  本机模式，不调用模型";
    } catch (error) {
      offline(error);
      return;
    }
    if (!$("agents").hidden) await inspect(false);
  });
}

function edit() {
  const secret = mode() === "private";
  const size = byteLength();
  const ratio = Math.min(100, (size / 4096) * 100);
  const state = size > 4096 ? "bad" : size >= 3480 ? "warn" : "";
  $("compose").dataset.privacy = secret ? "private" : "normal";
  $("visibility").textContent = secret ? "仅限本机授权查看，观察台不可见" : "观察台可见，已配对助手可召回";
  $("text").placeholder = secret ? "写下仅供本机查看的内容…" : "写下想让助手记住的事…";
  $("bytes").textContent = size + " / 4096 B";
  $("bytes").className = state;
  const bar = $("byte-bar");
  bar.style.width = ratio + "%";
  bar.className = "meter-fill" + (state ? " " + state : "");
  feedback("note-status", secret ? "私密手记仍会写入本机账本。请勿输入密码或密钥。" : "手记以原文保存在这台电脑上。请勿输入密码或密钥。");
  sync();
}

function renderRecentNotes() {
  const box = $("recent-notes");
  const list = $("recent-list");
  if (!sessionNotes.length) {
    box.hidden = true;
    list.replaceChildren();
    return;
  }
  box.hidden = false;
  $("recent-viewer").hidden = !sessionNotes.some(item => item.privacy === "normal");
  const frag = document.createDocumentFragment();
  for (const item of sessionNotes) {
    const li = document.createElement("li");
    const tag = document.createElement("span");
    tag.className = "recent-tag" + (item.privacy === "private" ? " private" : "");
    tag.textContent = item.privacy === "private" ? "私密" : "普通";
    const snippet = document.createElement("span");
    snippet.className = "recent-snippet";
    snippet.textContent = item.label;
    const at = document.createElement("span");
    at.className = "recent-time";
    at.textContent = item.at;
    li.append(tag, snippet, at);
    frag.append(li);
  }
  list.replaceChildren(frag);
}

function recordSessionNote(saved, text, privacy) {
  const compact = " ".concat(text).trim().replace(/\s+/g, " ");
  const label = privacy === "private"
    ? "私密手记已入账 · 回执 " + String(saved.id || "").slice(0, 8)
    : (compact.length > 44 ? compact.slice(0, 44) + "…" : compact);
  const at = new Date().toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit", hour12: false });
  if (!sessionNotes.some(item => item.id && item.id === saved.id)) {
    sessionNotes.unshift({ id: saved.id, privacy, label, at });
    if (sessionNotes.length > 5) sessionNotes.pop();
    renderRecentNotes();
  }
}

$("compose").addEventListener("input", edit);
$("compose").addEventListener("submit", event => {
  event.preventDefault();
  if ($("save").disabled) return;
  const text = $("text").value, privacy = mode();
  if (!pending || pending.text !== text || pending.privacy !== privacy) {
    const id = Array.from(crypto.getRandomValues(new Uint8Array(16)), b => b.toString(16).padStart(2, "0")).join("");
    pending = { op: "note", text, privacy, id: "desktop." + id };
  }
  run(async () => {
    $("text").readOnly = true;
    for (const input of $("compose").elements.privacy) input.disabled = true;
    try {
      feedback("note-status", "正在保存…");
      const saved = await invoke(pending);
      pending = null;
      recordSessionNote(saved, text, privacy);
      $("text").value = "";
      edit();
      feedback("note-status", (saved.created ? "已保存" : "已核对，手记已存在") +
        (privacy === "private" ? "。私密手记不会出现在观察台。" : "。可在记忆观察台查看原话。"), "good");
      $("text").focus();
    } finally {
      $("text").readOnly = false;
      for (const input of $("compose").elements.privacy) input.disabled = false;
    }
  }, "note-status");
});
$("text").addEventListener("keydown", event => {
  if (event.key === "Enter" && (event.metaKey || event.ctrlKey) && !event.isComposing) {
    event.preventDefault();
    $("compose").requestSubmit();
  }
});

function permission() {
  $("permission").textContent = {
    off: "助手只能读取允许召回的普通记忆，不会自动保存对话。",
    normal: "加载采集配置后，完整问答可被其他已授权助手召回。请只在专用会话启用。",
    private: "加载采集配置后，问答仅供本机授权查看。助手的只读工具仍只能查询普通记忆。"
  }[capture()];
  const existing = profiles.find(item => item.entry === selected);
  $("generate").textContent = existing && existing.capture === capture() ? "核对配置" : "生成配置";
}

function selectHost(host) {
  selected = host;
  for (const button of $("host-list").children) button.setAttribute("aria-pressed", String(button.value === host));
  const row = profiles.find(item => item.entry === host);
  const badge = $("agent-badge");
  const metrics = $("agent-metrics");
  $("agent-heading").textContent = hosts[host][0];
  $("agent-file").textContent = hosts[host][1];
  $("pair").elements.capture.value = row?.capture || "off";
  $("profile-folder").hidden = !row;

  if (!checked) {
    badge.textContent = online ? "检查中" : "离线";
    badge.className = "status-badge";
    metrics.hidden = true;
    $("agent-summary").textContent = online ? "正在检查本机配对…" : "请先恢复本机服务。";
  } else if (!row) {
    badge.textContent = "未配置";
    badge.className = "status-badge";
    metrics.hidden = true;
    $("agent-summary").textContent = "还没有为此助手生成配置。点击下方按钮生成本地片段。";
  } else if (!rowHealthy(row)) {
    badge.textContent = "配置异常";
    badge.className = "status-badge warn";
    metrics.hidden = true;
    $("agent-summary").textContent = row.error === "port_mismatch" ? "配置端口与本次服务不同，已跳过。" : "配对检查失败，请核对本机配置。";
  } else {
    badge.textContent = "配对可用";
    badge.className = "status-badge ok";
    metrics.hidden = false;
    $("metric-recall").textContent = "正常";
    $("metric-capture").textContent = captureLabels[row.capture] || row.capture;
    $("metric-queue").textContent = row.capture === "off" ? "未开启" : "待答 " + row.pending + " · 待发 " + row.ready;
    $("agent-summary").textContent = "请将 " + hosts[host][1] + " 合入宿主专用配置。" +
      (row.capture === "off" ? "" : hosts[host][2]);
  }
  syncHostDots();
  permission();
  sync();
}

async function inspect(flush) {
  checked = false;
  selectHost(selected);
  const result = await invoke({ op: flush ? "flush" : "profiles" });
  profiles = result.profiles;
  checked = true;
  selectHost(selected);
  if (flush) {
    const total = key => profiles.reduce((sum, row) => sum + (row[key] || 0), 0);
    const failed = profiles.some(row => !rowHealthy(row));
    feedback("agent-status", "已检查 " + profiles.length + " 个入口，补投 " + total("delivered") +
      " 轮，来源已删除 " + total("source_deleted") + " 轮，冲突 " + total("source_conflict") + " 轮。" +
      (failed ? "部分入口异常，请逐项核对。" : ""), failed ? "bad" : "good");
  }
}

for (const [host, description] of Object.entries(hosts)) {
  const button = document.createElement("button");
  button.type = "button";
  button.value = host;
  const dot = document.createElement("i");
  dot.className = "host-dot";
  dot.setAttribute("aria-hidden", "true");
  button.append(dot, document.createTextNode(description[0]));
  button.onclick = () => { feedback("agent-status", ""); selectHost(host); };
  $("host-list").append(button);
}
$("pair").onchange = permission;
$("pair").onsubmit = event => {
  event.preventDefault();
  if ($("generate").disabled) return;
  run(async () => {
    const result = await invoke({ op: "connect", host: selected, capture: capture() });
    await inspect(false);
    feedback("agent-status", "配置已就绪。只合并 " + result.files.join("、") + "，请勿复制或分享 .token 文件。", "good");
  }, "agent-status");
};

function page(id) {
  if (busy) return;
  for (const tab of tabs) {
    if (tab.dataset.tab === id) tab.setAttribute("aria-current", "page");
    else tab.removeAttribute("aria-current");
  }
  for (const section of bodies) section.hidden = section.id !== id;
  $("discard").hidden = true;
  feedback("message", "");
  $(id + "-heading").focus();
  if (id === "agents") {
    feedback("agent-status", "");
    if (online) run(() => inspect(false), "agent-status");
    else selectHost(selected);
  }
}

const openViewer = () => run(() => invoke({ op: "viewer", theme: currentTheme() }));
for (const tab of tabs) tab.onclick = () => page(tab.dataset.tab);
$("refresh").onclick = () => run(() => inspect(true), "agent-status");
$("viewer").onclick = openViewer;
$("recent-viewer").onclick = openViewer;
$("folder").onclick = () => run(() => invoke({ op: "open" }));
$("profile-folder").onclick = () => run(() => invoke({ op: "open", host: selected }));
$("retry").onclick = start;
$("leave").onclick = () => run(() => invoke({ op: "quit" }));

$("copy-location").onclick = async () => {
  const path = $("location").textContent.trim();
  if (!path || !navigator.clipboard) return;
  try {
    await navigator.clipboard.writeText(path);
    feedback("message", "已复制记忆目录路径。", "good");
  } catch {
    feedback("message", "未能写入剪贴板，请直接选中路径复制。", "bad");
  }
};

function requestQuit() {
  if (busy) {
    quitPending = true;
    return;
  }
  if (!$("text").value.trim()) {
    $("leave").click();
    return;
  }
  page("device");
  $("discard").hidden = false;
  $("back").focus();
}
$("quit").onclick = requestQuit;
window.__TAURI__?.event?.listen("request-quit", requestQuit);
$("back").onclick = () => { page("write"); $("text").focus(); };

document.addEventListener("keydown", event => {
  if (event.isComposing) return;
  if (event.key === "Escape" && !$("discard").hidden) {
    $("discard").hidden = true;
    $("quit").focus();
    return;
  }
  if (event.altKey && !event.ctrlKey && !event.metaKey) {
    const order = { "1": "write", "2": "agents", "3": "device" };
    if (order[event.key]) {
      event.preventDefault();
      page(order[event.key]);
    }
  }
});

function date() {
  $("date").textContent = new Date().toLocaleDateString("zh-CN", { year: "numeric", month: "long", day: "numeric", weekday: "short" });
}
const platform = navigator.userAgentData?.platform || navigator.platform || "";
if (/Mac/i.test(platform)) $("shortcut").textContent = "⌘ + Enter";
date();
edit();
start();

async function heartbeat() {
  date();
  if (document.hidden || !online || checking || busy) return;
  checking = true;
  try { await invoke({ op: "ping" }); }
  catch (error) { offline(error); }
  finally { checking = false; }
}

document.addEventListener("visibilitychange", () => {
  if (!document.hidden) heartbeat();
});
setInterval(heartbeat, 5000);
