"use strict";

const $ = id => document.getElementById(id);
const bodies = document.querySelectorAll("main section");
const tabs = document.querySelectorAll("[data-tab]");
const encoder = new TextEncoder();
const hosts = {
  codex: ["Codex", "config.toml", "将 hooks.json 合入专用配置后，在 /hooks 核对并信任。", true],
  claude: ["Claude Code", ".mcp.json", "用 --settings 加载 settings.json 中的钩子。", true],
  opencode: ["OpenCode", "opencode.json", "完整问答需要由宿主调用 agent-submit 提交。", true],
  dsh: ["dsh", "dsh.json", "在下方单独选择一份完整日志，才会开始采集。", true],
  generic: ["通用 MCP", "mcp.json", "完整问答需要由宿主调用 agent-submit 提交。", true],
  cursor: ["Cursor", "mcp.json", "该宿主当前仅支持只读 MCP。", false],
  windsurf: ["Windsurf", "mcp_config.json", "该宿主当前仅支持只读 MCP。", false],
  vscode: ["VS Code / GitHub Copilot", "mcp.json", "该宿主当前仅支持只读 MCP。", false],
  cline: ["Cline", "cline_mcp_settings.json", "该宿主当前仅支持只读 MCP。", false],
  roo: ["Roo Code", "mcp.json", "该宿主当前仅支持只读 MCP。", false],
  "claude-desktop": ["Claude Desktop", "claude_desktop_config.json", "该宿主当前仅支持只读 MCP。", false],
  zed: ["Zed", "settings.json", "该宿主当前仅支持只读 MCP。", false],
  openclaw: ["OpenClaw", "openclaw.json", "该宿主当前仅支持只读 MCP。", false],
  "gemini-cli": ["Gemini CLI", "settings.json", "该宿主当前仅支持只读 MCP。", false]
};
let hostsSynced = false;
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
  request_too_large: "请求超过 32 KiB，请缩短内容后重试。",
  capture_running: "已有 dsh 日志正在采集。请先停止，再切换日志或核对配置。",
  capture_not_enabled: "请先为 dsh 生成采集配置。",
  invalid_dsh_path: "请选择本机的 .jsonl 或 .jsonl.zstd 日志文件，不能使用链接。",
  dsh_header_required: "缺少会话头，请选择从头保存的 dsh v4 完整日志。",
  unsupported_dsh_session: "仅支持 dsh v4 独立会话的完整日志，不支持派生或委派会话。",
  dsh_log_replaced: "日志已被替换、截断或移走。请核对文件后重新选择。",
  dsh_log_incomplete: "日志不完整。请等待写入完成后重试。",
  dsh_batch_too_large: "日志中的数据块过大，已停止处理。",
  dsh_turn_too_large: "单轮消息过多，已停止处理。",
  invalid_dsh_sequence: "日志序号不连续。请检查是否缺少开头或中间的记录。",
  invalid_dsh_log: "日志格式无效或损坏，请选择完整的 dsh v4 日志。",
  invalid_dsh_record: "日志记录格式无效，请核对 dsh 版本和日志完整性。",
  invalid_dsh_turn: "日志中的问答轮次不匹配，请选择完整日志。",
  invalid_dsh_message: "日志消息格式无效，请选择完整的 dsh v4 日志。",
  invalid_dsh_time: "日志缺少有效的消息时间，请核对所选文件。",
  picker_unavailable: "当前系统暂不支持原生日志选择。",
  unsafe_runtime_path: "文件路径不符合要求。请选择本机的普通文件。",
  local_fixed_ntfs_required: "请选择本机固定 NTFS 磁盘上的日志。",
  local_volume_required: "请选择本机磁盘上的日志。",
  capture_already_enabled: "此入口已开启采集。重新生成只读配置不会撤销既有权限。",
  capture_not_supported: "该宿主当前仅支持只读 MCP，不支持自动采集。",
  agent_profile_conflict: "此入口已有不同配置。为保护现有接入，未覆盖文件。",
  pairing_conflict: "已有的配对凭据不匹配，请核对助手使用的配置。",
  invalid_provider_config: "请核对服务地址、模型名称和环境变量名。不要输入密钥。",
  local_loopback_required: "本机模型请使用数字回环地址，例如 127.0.0.1。",
  remote_https_required: "远端服务须使用 HTTPS 地址。",
  remote_consent_required: "请核对服务地址、所选任务和远端授权。",
  invalid_dream_time: "请填写每日梦境的本机时间。",
  model_task_required: "请至少启用一项整理、嵌入或重排任务。",
  models_disabled: "请先启用模型并保存设置。",
  provider_rate_limited: "请求过于频繁，请稍后重试。",
  sensitive_draft: "内容可能含凭据，请移除敏感信息。",
  item_unavailable: "记录已不可用，请重新查询。",
  proposal_unavailable: "提案已不可用，请重新查询。",
  proposal_revision_conflict: "原版本已变化，请重新核对最新事实。",
  fact_already_exists: "此原话已有事实，请在“当前事实”中变更或更正。",
  fact_revision_conflict: "事实版本已变化，请重新核对最新事实。",
  invalid_quote: "请引用不超过 4096 字节的连续原文，不能仅含空白。",
  quote_not_found: "原话中未找到这段引文，请保留原文的标点和空格。",
  quote_ambiguous: "这段引文在原话中出现多次，请多选一些上下文。",
  quote_required: "原话较长，请先选取或粘贴一段能唯一定位的原文。",
  response_too_large: "记录过长，请在可信终端核对。",
  local_operation_failed: "请检查记忆目录、权限和磁盘空间后重试。"
};
const captureLabels = { off: "仅读取", normal: "普通问答", private: "私密问答" };

let online = false, busy = false, checking = false, pending = null, quitPending = false;
let resumePending = false;
let booting = true, composing = false, idleTimer = null;
let idleAfterWork = null, trayEvents = 0;
let selected = "codex", profiles = [], checked = false;
const sessionNotes = [];
const currentTheme = () => document.documentElement.dataset.theme === "light" ? "light" : "dark";
const mode = () => $("compose").elements.privacy.value;
const capture = () => $("pair").elements.capture.value;
const byteLength = () => encoder.encode($("text").value).length;
const message = err => errors[err] || "操作未完成，请检查本机服务后重试。";

function content(tag, text, className = "") {
  const el = document.createElement(tag);
  el.textContent = text;
  el.className = className;
  return el;
}

const localTime = at => at ? new Date(at).toLocaleString("zh-CN", {hour12:false}) : "";
const models = setupModels();
const review = setupReview();
const follower = setupCapture();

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

function markDraft(page, unsaved) {
  for (const tab of tabs) {
    if (tab.dataset.tab === page) tab.dataset.draft = String(unsaved);
  }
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
  const supportsCapture = Boolean(hosts[selected]?.[3]);
  for (const input of $("pair").elements.capture) {
    input.disabled = busy || !!fixed || !checked || (!supportsCapture && input.value !== "off");
  }
  $("generate").disabled = !online || busy || !checked || !!current?.error || (selected === "dsh" && follower.running());
  follower.sync();
  $("profile-folder").disabled = busy || !online;
  for (const button of $("host-list").children) button.disabled = busy;
  models.sync();
}

function offline(code) {
  online = false;
  checked = false;
  $("failure").hidden = false;
  $("reason").textContent = message(code);
  $("health").textContent = "服务未启动";
  $("port-badge").hidden = true;
  $("address").textContent = "当前无法连接本机服务。";
  models.offline();
  showActivity(null);
  follower.reset();
  review.pause();
  syncHostDots();
  sync();
}

async function invoke(action) {
  const result = await window.__TAURI__.core.invoke("manage", { action });
  // Background failures accompany valid configuration, progress or probe data.
  const progress = action.op.startsWith("capture_") && typeof result.running === "boolean";
  const probe = action.op === "model_probe" && typeof result.ok === "boolean";
  if (result.error && !result.config && !progress && !probe) throw result.error;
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
    afterWork();
  }
}

function afterWork() {
  if (busy || checking || booting) return;
  if (resumePending) {
    resumePending = false;
    if (online && !$("review").hidden && !document.hidden && poll !== null) {
      return run(review.resume, "review-status");
    }
  }
  if (quitPending) {
    quitPending = false;
    return requestQuit();
  }
  if (idleAfterWork !== null) {
    armIdle(idleAfterWork);
    idleAfterWork = null;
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
      $("address").textContent = "127.0.0.1:" + state.port;
    } catch (error) {
      offline(error);
      return;
    }
    // A newly created owner may attach to an already running follower.
    await follower.refresh();
    if (!$("agents").hidden) await inspect(false, false);
    if (!$("models").hidden) await models.refresh();
    if (!$("review").hidden) await review.resume();
  });
}

function edit() {
  const secret = mode() === "private";
  const size = byteLength();
  markDraft("write", size > 0 || Boolean(pending));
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
    snippet.textContent = "回执 " + item.id.slice(0, 8);
    const at = document.createElement("span");
    at.className = "recent-time";
    at.textContent = item.at;
    li.append(tag, snippet, at);
    frag.append(li);
  }
  list.replaceChildren(frag);
}

function recordSessionNote(saved, privacy) {
  // A replay can acknowledge a note that has since been hidden.
  const at = new Date().toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit", hour12: false });
  if (!sessionNotes.some(item => item.id === saved.id)) {
    sessionNotes.unshift({ id: saved.id, privacy, at });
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
      recordSessionNote(saved, privacy);
      $("text").value = "";
      edit();
      feedback("note-status", (saved.created ? "已保存。" : "已核对原回执，未重复写入。") +
        (privacy === "private" ? "私密手记不会出现在观察台。" : ""), "good");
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

function setupCapture() {
  const consent = $("capture-consent");
  const link = $("capture-link");
  let state = null, generation = 0, stopped = false;
  const running = () => Boolean(state?.running);
  const row = () => profiles.find(item => item.entry === "dsh");
  const enabled = profile => checked && rowHealthy(profile) && profile.host === "dsh" &&
    profile.writer === "ok" && ["normal", "private"].includes(profile.capture);

  function render() {
    const profile = row();
    const allowed = enabled(profile);
    const live = running(), error = state?.error;
    const count = state?.completed_text_turns || 0, added = state?.captured_messages || 0;
    const active = live || error;
    $("dsh-capture").hidden = selected !== "dsh";
    $("capture-state").textContent = error ? "采集中断" : live ? "采集中" : stopped || count || added ? "已停止" : "未采集";
    $("capture-state").className = "status-badge" + (error ? " warn" : live ? " ok" : "");
    $("capture-count").textContent = "本次完成 " + count + " 轮 · 新增 " + added + " 条";
    $("capture-scope").textContent = !online ? "请先恢复本机服务。" :
      !allowed ? "请在上方选择采集普通或私密问答，生成并核对配置。" :
      profile.capture === "private" ? "私密问答仅供本机授权查看，不向助手或观察台开放。" :
      "普通问答在观察台可见，已配对助手可召回。若已授权远端模型整理，普通问答也可能发送至该服务。";
    $("capture-authorization").hidden = !allowed || live;
    consent.disabled = !online || busy || !allowed || live;
    $("capture-start").hidden = !allowed || live;
    $("capture-start").disabled = consent.disabled || !consent.checked;
    $("capture-stop").hidden = !live;
    $("capture-stop").disabled = busy || !online || !live;
    $("capture-refresh").disabled = busy || !online;
    $("capture-error").textContent = error ? message(error) : "";
    link.hidden = !active;
    link.disabled = busy;
    link.textContent = error ? "dsh 采集中断" : "dsh 采集中";
    link.className = error ? "warn" : "";
  }

  async function update(op = "capture_status") {
    const ticket = ++generation;
    let reply;
    try {
      reply = await invoke({op});
    } catch (error) {
      if (generation === ticket) throw error;
      return;
    }
    // A background poll may finish after stop, a restart or a later selection.
    if (generation !== ticket) return;
    if (reply.cancelled) {
      feedback("capture-status", "已取消选择，未开始新采集。");
      return;
    }
    if (typeof reply.running !== "boolean") throw "invalid_request";
    if (op === "capture_stop") stopped = true;
    if (reply.running) stopped = false;
    state = reply;
    sync();
  }

  function perform(op) {
    consent.checked = false;
    feedback("capture-status", "");
    return run(() => update(op), "capture-status");
  }
  consent.onchange = render;
  $("capture-start").onclick = () => {
    if (selected === "dsh" && consent.checked && enabled(row()) && !running()) return perform("capture_start");
  };
  $("capture-stop").onclick = () => perform("capture_stop");
  $("capture-refresh").onclick = () => perform("capture_status");
  link.onclick = () => {
    if (busy) return;
    selected = "dsh";
    page("agents");
    $("capture-heading").focus();
  };
  return {
    running, sync:render, refresh:update,
    reset() {
      generation++;
      consent.checked = false;
      state = null;
      stopped = false;
      feedback("capture-status", "");
    }
  };
}

function permission() {
  if (!hosts[selected]?.[3]) {
    $("permission").textContent = "该宿主当前仅支持只读 MCP，助手只能读取允许召回的普通记忆，不会自动保存对话。";
  } else {
    $("permission").textContent = {
      off: "助手只能读取允许召回的普通记忆，不会自动保存对话。",
      normal: "加载采集配置后，完整问答可被其他已授权助手召回。请只在专用会话启用。",
      private: "加载采集配置后，问答仅供本机授权查看。助手的只读工具仍只能查询普通记忆。"
    }[capture()];
    if (selected === "dsh" && capture() !== "off") {
      $("permission").textContent = "生成配置仅授权采集" + captureLabels[capture()] + "，需要另行选择日志才会写入。";
    }
  }
  const existing = profiles.find(item => item.entry === selected);
  $("generate").textContent = existing && existing.capture === capture() ? "核对配置" : "生成配置";
}

function activityLine(title, count, stamp) {
  const last = stamp && new Date(stamp);
  const time = last && Number.isFinite(last.getTime()) ? last.toLocaleString("zh-CN", {
    month:"2-digit", day:"2-digit", hour:"2-digit", minute:"2-digit", second:"2-digit", hour12:false
  }) : "";
  return title + " " + count + " 次" + (time ? " · 最近 " + time : "");
}

function showActivity(row) {
  const data = row?.activity;
  const writable = row && row.capture !== "off";
  $("agent-activity").hidden = !data;
  $("activity-read").textContent = data ? activityLine("查询", data.reads, data.last_read) : "";
  $("activity-write").hidden = !writable;
  $("activity-write").textContent = data && writable ? activityLine("整轮写入", data.writes, data.last_write) : "";
  $("activity-hint").textContent = data ? "仅统计当前配对的成功请求。查空也计数，配对检查和重复投递不计。" +
    (row.entry === "dsh" && writable ? "日志采集进度另见下方。" : "") : "";
}

function selectHost(host) {
  $("capture-consent").checked = false;
  feedback("capture-status", "");
  selected = hosts[host] ? host : "codex";
  for (const button of $("host-list").children) button.setAttribute("aria-pressed", String(button.value === selected));
  const info = hosts[selected];
  const row = profiles.find(item => item.entry === selected);
  const badge = $("agent-badge");
  const metrics = $("agent-metrics");
  $("agent-heading").textContent = info[0];
  $("agent-file").textContent = info[1];
  $("pair").elements.capture.value = info[3] ? (row?.capture || "off") : "off";
  $("profile-folder").hidden = !row;
  showActivity(checked && row && rowHealthy(row) ? row : null);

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
    $("agent-summary").textContent = "请将 " + info[1] + " 合入宿主专用配置。" +
      (row.capture === "off" ? "" : info[2]);
  }
  syncHostDots();
  permission();
  sync();
}

function renderHostList() {
  const buttons = Object.entries(hosts).map(([host, description]) => {
    const button = document.createElement("button");
    button.type = "button";
    button.value = host;
    const dot = document.createElement("i");
    dot.className = "host-dot";
    dot.setAttribute("aria-hidden", "true");
    button.append(dot, document.createTextNode(description[0]));
    button.onclick = () => { feedback("agent-status", ""); selectHost(host); };
    return button;
  });
  $("host-list").replaceChildren(...buttons);
  syncHostDots();
}

async function syncHostCatalog() {
  if (hostsSynced) return;
  try {
    const reply = await invoke({ op: "hosts" });
    if (Array.isArray(reply?.hosts) && reply.hosts.length) {
      for (const item of reply.hosts) {
        if (!item?.id || !item?.name || !item?.file) continue;
        const writable = Array.isArray(item.capture) && item.capture.length > 0;
        const existingHint = hosts[item.id]?.[2];
        hosts[item.id] = [item.name, item.file, existingHint || item.hint || "", writable];
      }
      hostsSynced = true;
      renderHostList();
    }
  } catch { /* Keep the built-in 14-host catalog when the pipe omits hosts. */ }
}

async function inspect(flush, checkFollower = true) {
  checked = false;
  selectHost(selected);
  await syncHostCatalog();
  const result = await invoke({ op: flush ? "flush" : "profiles" });
  profiles = result.profiles;
  checked = true;
  selectHost(selected);
  if (checkFollower && (follower.running() || profiles.some(row => row.entry === "dsh"))) await follower.refresh();
  if (flush) {
    const total = key => profiles.reduce((sum, row) => sum + (row[key] || 0), 0);
    const failed = profiles.some(row => !rowHealthy(row));
    feedback("agent-status", "已检查 " + profiles.length + " 个入口，补投 " + total("delivered") +
      " 轮，来源已删除 " + total("source_deleted") + " 轮，冲突 " + total("source_conflict") + " 轮。" +
      (failed ? "部分入口异常，请逐项核对。" : ""), failed ? "bad" : "good");
  }
}

renderHostList();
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
  if (busy || $("discard").open) return;
  if (id !== "review") review.pause();
  if (id !== "models") models.pause();
  if (id !== "agents") $("capture-consent").checked = false;
  for (const tab of tabs) {
    if (tab.dataset.tab === id) tab.setAttribute("aria-current", "page");
    else tab.removeAttribute("aria-current");
  }
  for (const section of bodies) section.hidden = section.id !== id;
  feedback("message", "");
  $(id + "-heading").focus();
  if (id === "agents") {
    feedback("agent-status", "");
    if (online) run(() => inspect(false), "agent-status");
    else selectHost(selected);
  }
  if (id === "models" && online) run(models.refresh, "model-status");
  if (id === "review" && online) run(review.resume, "review-status");
}

const openViewer = () => run(() => invoke({ op: "viewer", theme: currentTheme() }));
for (const tab of tabs) tab.onclick = () => page(tab.dataset.tab);
$("activity-refresh").onclick = () => run(async () => {
  const mode = capture();
  const prior = profiles.find(row => row.entry === selected)?.capture;
  const consent = $("capture-consent").checked;
  feedback("agent-status", "");
  await inspect(false);
  const current = profiles.find(row => row.entry === selected);
  if (current && rowHealthy(current) && current.capture === prior) {
    $("pair").elements.capture.value = mode;
    permission();
    if (selected === "dsh" && !follower.running()) $("capture-consent").checked = consent;
    feedback("agent-status", "已刷新调用记录。", "good");
  }
}, "agent-status");
$("refresh").onclick = () => run(() => inspect(true), "agent-status");
$("viewer").onclick = openViewer;
$("recent-viewer").onclick = openViewer;
$("folder").onclick = () => run(() => invoke({ op: "open" }));
$("profile-folder").onclick = () => run(() => invoke({ op: "open", host: selected }));
$("retry").onclick = () => booting ? boot() : start();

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

function confirmDiscard(reason, label, action) {
  const dialog = $("discard");
  if (dialog.open) return;
  $("discard-reason").textContent = reason;
  $("leave").textContent = label;
  $("leave").onclick = () => {
    if (!dialog.open || busy) return;
    dialog.close();
    return action();
  };
  dialog.showModal();
  $("back").focus();
}

function requestQuit() {
  if ($("discard").open) return;
  if (booting || busy || checking) {
    quitPending = true;
    return;
  }
  const drafts = [];
  if ($("text").value || pending) drafts.push("手记");
  if (review.dirty()) drafts.push("修订");
  if (models.dirty()) drafts.push("模型设置");
  const quit = () => run(() => invoke({ op:"quit" }));
  if (!drafts.length) return quit();
  confirmDiscard("退出会停止本机服务，并放弃未保存的" + drafts.join("、") + "。", "放弃并退出", quit);
}
$("quit").onclick = requestQuit;
$("back").onclick = () => $("discard").close();

document.addEventListener("keydown", event => {
  if (event.isComposing || $("discard").open) return;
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
if (/^Win/i.test(platform)) document.documentElement.dataset.platform = "windows";

async function heartbeat() {
  if (poll === null || document.hidden) return;
  date();
  if (!online || checking || busy || $("discard").open) return;
  checking = true;
  try {
    const watching = follower.running() || (!$("agents").hidden && selected === "dsh");
    if (watching) {
      await follower.refresh();
      // Saving settings may have started since this background check began.
      if (busy || !online || document.hidden || poll === null || $("discard").open) return;
    }
    if (!$("models").hidden) await models.refresh();
    else if (!watching) await invoke({ op: "ping" });
  } catch (error) {
    if (["response_lost", "core_stopped"].includes(error)) offline(error);
    else feedback("message", message(error), "bad");
  }
  finally { checking = false; afterWork(); }
}

// A restored WebView can finish booting while its native parent is hidden.
// Consume this intent on the first visible pass only, even if focus moved.
let focusOnShow = false;
function focusEditor() {
  if (!focusOnShow || document.hidden || poll === null) return;
  focusOnShow = false;
  if (online && !busy && !quitPending && !$("write").hidden &&
      !$("discard").open && document.activeElement === document.body) {
    $("text").focus({preventScroll:true});
  }
}

function visibility() {
  focusEditor();
  if (document.hidden || poll === null) {
    models.pause();
    $("capture-consent").checked = false;
    follower.sync();
    review.pause();
  } else if (!$("review").hidden && online) {
    resumePending = true;
    afterWork();
  } else heartbeat();
}
document.addEventListener("visibilitychange", visibility);
// Hiding the native parent can leave WebView2's document marked visible.
// The native service continues following its log even with no WebView.
let poll = setInterval(heartbeat, 5000);
function tray(hidden) {
  trayEvents++;
  if (hidden && poll !== null) {
    clearInterval(poll);
    poll = null;
    visibility();
  } else if (!hidden && poll === null) {
    if (idleTimer !== null) clearTimeout(idleTimer);
    idleTimer = idleAfterWork = null;
    poll = setInterval(heartbeat, 5000);
    visibility();
  }
}

document.addEventListener("compositionstart", () => { composing = true; });
document.addEventListener("compositionend", () => { composing = false; });

function snapshot() {
  if (poll !== null || booting || !online || busy || checking || quitPending || resumePending ||
      composing || document.body.inert || $("discard").open || pending || $("text").value ||
      !review.idle() || models.dirty() || $("capture-consent").checked) return null;
  const profile = profiles.find(row => row.entry === selected);
  if (capture() !== (profile?.capture || "off")) return null;
  const page = Array.from(bodies).find(section => !section.hidden)?.id;
  if (!page) return null;
  return {page, theme:currentTheme(), selected, privacy:mode(), filter:$("review-state").value,
    notes:sessionNotes.map(({id, privacy, at}) => ({id, privacy, at}))};
}

function armIdle(ticket) {
  if (!Number.isInteger(ticket) || poll !== null) return;
  if (idleTimer !== null) clearTimeout(idleTimer);
  idleTimer = setTimeout(async () => {
    idleTimer = null;
    if (poll === null && (busy || checking || booting)) {
      idleAfterWork = ticket;
      return;
    }
    const view = snapshot();
    if (!view) return;
    // Freeze edits until the native side accepts this hide ticket or rejects
    // it because the user has already activated the same window again.
    document.body.inert = true;
    try {
      const result = await invoke({op:"release", ticket, view});
      if (result.released) return;
    } catch { /* The hidden WebView remains the owner on a failed handoff. */ }
    document.body.inert = false;
  }, 15000);
}

const registered = new Set();
async function boot() {
  document.body.inert = true;
  date();
  const event = window.__TAURI__?.event;
  let restored = false;
  try {
    for (const [name, handler] of [
      ["request-quit", requestQuit],
      ["tray-state", ({payload}) => tray(payload)],
      ["tray-idle", ({payload}) => armIdle(payload)]
    ]) {
      if (registered.has(name)) continue;
      await event.listen(name, handler);
      registered.add(name);
    }
    const before = trayEvents;
    const {view, hidden, ticket} = await invoke({op:"ready"});
    if (view) {
      applyTheme(view.theme);
      selected = view.selected;
      $("compose").elements.privacy.value = view.privacy;
      $("review-state").value = view.filter;
      sessionNotes.splice(0, sessionNotes.length, ...view.notes);
      renderRecentNotes();
    }
    if (hidden && trayEvents === before) {
      tray(true);
      armIdle(ticket);
    }
    edit();
    restored = true;
    await start();
    if (view && view.page !== "write") page(view.page);
  } catch (error) {
    offline(error);
    if (!restored) $("reason").textContent = "未能恢复窗口状态。请重新连接后再编辑。";
  } finally {
    booting = !restored;
    $("rail").inert = booting;
    for (const section of bodies) section.inert = booting;
    document.body.inert = false;
    afterWork();
    focusOnShow = restored && online && !busy && !quitPending && !$("write").hidden;
    focusEditor();
  }
}
boot();
