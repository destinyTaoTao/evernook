"use strict";

function setupModels() {
  const modes = {off:"模型已关闭", local:"本机模型", remote:"远端模型"};
  const tasks = ["micro", "dream", "embedding", "rerank"];
  const taskLabels = {micro:"会话沉淀", dream:"每日梦境", embedding:"向量嵌入", rerank:"召回重排"};
  const states = {completed:"完成", retry:"等待重试", partial:"分批处理", no_evidence:"无新原话",
    model_unconfigured:"未配置模型", stale:"任务已更新", interrupted:"已中断", running:"运行中"};
  const failures = {
    provider_key_unavailable:"找不到密钥，请核对环境变量并重启应用。",
    provider_unconfigured:"服务未配置。", provider_failed:"调用失败，请核对服务地址、密钥和模型名称。",
    provider_timeout:"服务响应超时。", provider_rate_limited:"请求过于频繁，请稍后重试。",
    invalid_model_response:"服务返回的内容无法解析。",
    model_output_truncated:"模型输出被截断。", model_response_too_large:"服务响应过长。",
    model_input_too_large:"输入超过模型上限。", unsafe_model_input:"输入未通过隐私检查。"
  };
  const failure = code => failures[code] || "整理未完成，请检查模型设置。";
  const mode = $("model-mode"), micro = $("model-micro"), dream = $("model-dream");
  const protocol = $("model-protocol"), timeout = $("model-timeout");
  const localEnabled = $("model-local-enabled"), consent = $("model-consent"), at = $("model-at");
  const probeStatusIds = ["model-probe-status", "model-local-probe-status",
    ...tasks.map(task => "route-" + task + "-probe-status")];
  const probeButtonIds = ["model-probe", "model-local-probe",
    ...tasks.map(task => "route-" + task + "-probe")];
  let saved, running = false, dirty = false, generation = 0;

  function urlPlaceholder(proto, remote) {
    if (proto === "ollama") return remote ? "https://…" : "http://127.0.0.1:11434";
    if (proto === "anthropic") return remote ? "https://api.anthropic.com" : "http://127.0.0.1:8080";
    if (proto === "gemini") return remote ? "https://generativelanguage.googleapis.com/v1beta" : "http://127.0.0.1:8080/v1beta";
    return remote ? "https://…/v1" : "http://127.0.0.1:11434/v1";
  }

  function routeMode(task) {
    const selected = $("route-" + task + "-mode").value;
    if (task === "micro") return micro.checked ? selected : "";
    if (task === "dream") return dream.checked ? selected : "";
    return selected === "local" || selected === "remote" ? selected : "off";
  }

  function hasRemote() {
    if (mode.value === "off") return false;
    if (mode.value === "remote") return true;
    return tasks.some(task => routeMode(task) === "remote");
  }

  function clearProbes() {
    for (const id of probeStatusIds) feedback(id, "");
  }

  function sync() {
    const unavailable = !online || busy || !saved;
    const needsConsent = hasRemote();
    $("model-settings").disabled = unavailable;
    $("model-save").disabled = unavailable || !dirty || (needsConsent && !consent.checked);
    $("model-restore").hidden = !dirty;
    $("model-restore").disabled = unavailable;
    const off = mode.value === "off";
    $("model-probe").disabled = unavailable || off || (mode.value === "remote" && !consent.checked);
    $("model-local-probe").disabled = unavailable || off || mode.value !== "remote" || !localEnabled.checked;
    for (const task of tasks) {
      const m = routeMode(task);
      $("route-" + task + "-probe").disabled = unavailable || off ||
        (m !== "local" && m !== "remote") || (m === "remote" && !consent.checked);
    }
    const canOrganize = saved && saved.mode !== "off" &&
      (saved.micro || saved.dream || Boolean(saved.routes?.micro || saved.routes?.dream));
    $("organize").disabled = unavailable || running || dirty || !canOrganize;
    $("organize").textContent = running ? "整理中…" : "立即整理";
  }

  function fields() {
    const remote = mode.value === "remote", off = mode.value === "off";
    const anyRemote = hasRemote();
    $("model-fields").hidden = $("model-fields").disabled = off;
    $("model-scope").textContent = off ? "写手记、查原话和人工确认仍可使用。" :
      remote ? "仅发送普通内容。私密内容留在本机，可下方配置本机回退模型，已发出的请求无法撤回。" :
      "请使用可信的本机服务。整理可能读取普通和私密内容。";
    $("model-url").placeholder = urlPlaceholder(protocol.value || "openai", remote);
    const primaryUsed = !off && ((micro.checked && !$("route-micro-mode").value) ||
      (dream.checked && !$("route-dream-mode").value));
    $("model-url").required = $("model-name").required = primaryUsed;
    $("model-local-section").hidden = off || !remote;
    $("model-local-fields").hidden = off || !remote || !localEnabled.checked;
    $("model-local-url").placeholder = urlPlaceholder($("model-local-protocol").value || "openai", false);
    for (const task of tasks) {
      const m = routeMode(task);
      const active = !off && (m === "local" || m === "remote");
      $("route-" + task + "-fields").hidden = !active;
      if (active) {
        $("route-" + task + "-url").placeholder = urlPlaceholder(
          $("route-" + task + "-protocol").value || "openai", m === "remote");
      }
      if (task === "micro" || task === "dream") {
        $("route-" + task + "-mode").disabled = off || !(task === "micro" ? micro.checked : dream.checked);
      }
    }
    $("model-authorization").hidden = !anyRemote;
    $("schedule").hidden = at.disabled = !dream.checked;
    $("model-hint").textContent = dirty ? "设置尚未保存" : anyRemote ? "已授权上述远端任务" : "";
    sync();
    markDraft("models", dirty);
  }

  function fillRoute(prefix, data, fallbackMode) {
    const modeEl = $(prefix + "-mode");
    if (modeEl) modeEl.value = data?.mode || fallbackMode;
    $(prefix + "-protocol").value = data?.protocol || "openai";
    const t = data?.timeout ?? data?.timeout_secs;
    $(prefix + "-timeout").value = t != null ? String(t) : "";
    $(prefix + "-url").value = data?.base_url || "";
    $(prefix + "-name").value = data?.model || "";
    $(prefix + "-env").value = data?.key_env || "";
  }

  function fill(config) {
    mode.value = config.mode;
    protocol.value = config.protocol || "openai";
    const t = config.timeout ?? config.timeout_secs;
    timeout.value = t != null ? String(t) : "";
    $("model-url").value = config.base_url;
    $("model-name").value = config.model;
    $("model-env").value = config.key_env;
    micro.checked = Boolean(config.micro);
    dream.checked = Boolean(config.dream);
    at.value = config.at;
    localEnabled.checked = Boolean(config.local);
    fillRoute("model-local", config.local, "local");
    const routes = config.routes || {};
    fillRoute("route-micro", routes.micro, "");
    fillRoute("route-dream", routes.dream, "");
    fillRoute("route-embedding", routes.embedding, "off");
    fillRoute("route-rerank", routes.rerank, "off");
    if (Object.keys(routes).length) $("model-routes-panel").open = true;
    consent.checked = dirty = false;
    clearProbes();
    fields();
  }

  function renderRoutesSummary(routes) {
    const box = $("model-routes-summary");
    const entries = routes ? Object.entries(routes) : [];
    if (!entries.length) {
      box.hidden = true;
      box.replaceChildren();
      return;
    }
    box.hidden = false;
    const pills = entries.map(([task, tiers]) => {
      const parts = [];
      for (const [tier, label] of [["normal", "普通"], ["private", "私密"]]) {
        const info = tiers?.[tier];
        if (info) parts.push(label + " " + (info.route === "remote" ? "远端" : "本机") + "/" + info.protocol + "/" + info.model);
      }
      const chip = content("span", (taskLabels[task] || task) + "：" + parts.join(" · "), "route-pill");
      return chip;
    });
    box.replaceChildren(...pills);
  }

  function pause() {
    consent.checked = false;
    sync();
  }

  function offline() {
    generation++;
    saved = undefined;
    running = false;
    pause();
    if (!dirty) fill({mode:"off", base_url:"", model:"", key_env:"", at:"21:00", micro:false, dream:false});
    renderRoutesSummary(null);
    $("model-summary").textContent = "服务未连接";
    $("model-jobs").textContent = "";
    $("model-recent").replaceChildren();
    feedback("model-error", "");
    feedback("model-status", "");
  }

  async function request(action) {
    const ticket = ++generation;
    const status = await invoke(action);
    if (ticket !== generation) return;
    const {config, jobs, recent, routes} = status;
    const reload = action.op === "configure" || (!dirty && JSON.stringify(saved) !== JSON.stringify(config));
    saved = config;
    running = status.running;
    if (reload) fill(config);
    const activeTasks = [
      config.micro && "会话沉淀",
      config.dream && ("每日梦境 " + config.at),
      config.routes?.embedding && "向量嵌入",
      config.routes?.rerank && "召回重排"
    ].filter(Boolean);
    $("model-summary").textContent = [modes[config.mode], ...activeTasks].join(" · ");
    $("model-jobs").textContent = "待处理 " + (jobs.queued || 0) + "　运行中 " + (jobs.leased || 0) +
      "　待重试 " + (jobs.retry || 0) + "　已完成 " + (jobs.finished || 0);
    renderRoutesSummary(routes);
    feedback("model-error", status.error ? failure(status.error) : "", "bad");
    const rows = recent.map(row => {
      const line = document.createElement("div");
      line.append(content("strong", row.kind === "dream" ? "每日梦境" : "会话沉淀"),
        content("time", localTime(row.at)), content("span", states[row.state] || "未知状态"),
        content("p", row.error ? failure(row.error) :
          "保存草案 " + row.accepted + " 条，丢弃 " + row.rejected + " 条。"));
      return line;
    });
    $("model-recent").replaceChildren(...(rows.length ? rows : [content("p", "暂无整理记录。", "lead")]));
    sync();
  }

  function parseTimeout(raw) {
    const text = String(raw ?? "").trim();
    if (!text) return undefined;
    const value = Number(text);
    if (!Number.isFinite(value) || value < 0.25 || value > 300) throw "invalid_provider_config";
    return value;
  }

  function checkEndpoint(base_url, model, key_env, remote, requireModel = true) {
    let url;
    try { url = new URL(base_url); } catch { throw "invalid_provider_config"; }
    if ((requireModel && !model) || url.username || url.password || url.search || url.hash ||
        (key_env && !/^[A-Z_][A-Z_0-9]{0,63}$/.test(key_env))) throw "invalid_provider_config";
    if (remote) {
      if (url.protocol !== "https:") throw "remote_https_required";
    } else if (!["http:", "https:"].includes(url.protocol) ||
        (!/^127\.\d+\.\d+\.\d+$/.test(url.hostname) && url.hostname !== "[::1]")) {
      throw "local_loopback_required";
    }
  }

  function readRoute(prefix, remote, savedProtocol) {
    const base_url = $(prefix + "-url").value.trim();
    const model = $(prefix + "-name").value.trim();
    const key_env = $(prefix + "-env").value.trim();
    const proto = $(prefix + "-protocol").value;
    const secs = parseTimeout($(prefix + "-timeout").value);
    checkEndpoint(base_url, model, key_env, remote, true);
    const out = {base_url, model, key_env};
    if (proto && (proto !== "openai" || savedProtocol === "openai")) out.protocol = proto;
    if (secs !== undefined) out.timeout = secs;
    return out;
  }

  function settings() {
    const enabled = mode.value !== "off", remote = mode.value === "remote";
    const config = {op:"configure", mode:mode.value, base_url:enabled ? $("model-url").value.trim() : "",
      model:enabled ? $("model-name").value.trim() : "", key_env:enabled ? $("model-env").value.trim() : "",
      micro:enabled && micro.checked, dream:enabled && dream.checked, at:at.value || "21:00",
      consent:remote && consent.checked};
    if (!enabled) return config;
    const proto = protocol.value;
    if (proto && (proto !== "openai" || saved?.protocol === "openai")) config.protocol = proto;
    const secs = parseTimeout(timeout.value);
    if (secs !== undefined) config.timeout = secs;
    const routes = {};
    for (const task of tasks) {
      const m = routeMode(task);
      if (m !== "local" && m !== "remote") continue;
      const taskRemote = m === "remote";
      if (taskRemote && !consent.checked) throw "remote_consent_required";
      const entry = readRoute("route-" + task, taskRemote, saved?.routes?.[task]?.protocol);
      routes[task] = {mode:m, ...entry, consent:taskRemote && consent.checked};
    }
    if (remote && !config.consent) throw "remote_consent_required";
    const primaryUsed = (config.micro && !routes.micro) || (config.dream && !routes.dream);
    if (!primaryUsed && !Object.keys(routes).length) throw "model_task_required";
    if (config.dream && !at.value) throw "invalid_dream_time";
    if (primaryUsed) checkEndpoint(config.base_url, config.model, config.key_env, remote, true);
    if (remote && localEnabled.checked) {
      config.local = readRoute("model-local", false, saved?.local?.protocol);
    }
    if (Object.keys(routes).length) config.routes = routes;
    return config;
  }

  function probeDraft(prefix, remote, statusId) {
    return run(async () => {
      if (remote && !consent.checked) throw "remote_consent_required";
      const base_url = $(prefix + "-url").value.trim();
      const model = $(prefix + "-name").value.trim();
      const key_env = $(prefix + "-env").value.trim();
      const proto = $(prefix + "-protocol").value || "openai";
      const secs = parseTimeout($(prefix + "-timeout").value);
      checkEndpoint(base_url, model, key_env, remote, false);
      const payload = {op:"model_probe", base_url, remote};
      if (remote) payload.consent = true;
      if (model) payload.model = model;
      if (key_env) payload.key_env = key_env;
      if (proto !== "openai") payload.protocol = proto;
      if (secs !== undefined) payload.timeout = secs;
      feedback(statusId, "正在测试连接…");
      const report = await invoke(payload);
      const count = Array.isArray(report.models) ? report.models.length : 0;
      const ms = report.latency_ms != null ? report.latency_ms + " ms" : "";
      if (report.ok) {
        if (report.model_available === false) {
          feedback(statusId, "服务可达，但未在模型列表中找到 " + report.model +
            "（" + ms + "，共发现 " + count + " 个模型）。", "bad");
        } else if (report.model_available === true) {
          feedback(statusId, "连接成功 · 模型可用（" + ms + "，共发现 " + count + " 个模型）。", "good");
        } else {
          feedback(statusId, "连接成功 · 发现 " + count + " 个模型（" + ms + "）。", "good");
        }
      } else {
        const http = report.status ? "（HTTP " + report.status + "）" : "";
        feedback(statusId, failure(report.error) + http + (ms ? " · " + ms : ""), "bad");
      }
    }, statusId);
  }

  $("model-probe").onclick = () => {
    if ($("model-probe").disabled) return;
    return probeDraft("model", mode.value === "remote", "model-probe-status");
  };
  $("model-local-probe").onclick = () => {
    if ($("model-local-probe").disabled) return;
    return probeDraft("model-local", false, "model-local-probe-status");
  };
  for (const task of tasks) {
    const id = "route-" + task + "-probe";
    $(id).onclick = () => {
      if ($(id).disabled) return;
      return probeDraft("route-" + task, routeMode(task) === "remote", "route-" + task + "-probe-status");
    };
  }

  $("model-form").oninput = event => {
    if (event.target !== consent) {
      consent.checked = false;
      dirty = true;
    }
    feedback("model-status", "");
    clearProbes();
    fields();
  };
  $("model-form").onsubmit = event => {
    event.preventDefault();
    if ($("model-save").disabled) return;
    return run(async () => {
      await request(settings());
      feedback("model-status", "整理设置已保存。", "good");
    }, "model-status");
  };
  const refresh = () => request({op:"model_status"});
  $("model-restore").onclick = () => {
    if (!dirty || !saved || busy) return;
    confirmDiscard("将恢复已保存的模型设置。", "放弃修改", () => {
      if (saved) fill(saved);
      feedback("model-status", "");
    });
  };
  $("model-refresh").onclick = () => run(refresh, "model-status");
  $("organize").onclick = () => {
    if ($("organize").disabled) return;
    return run(async () => {
      await request({op:"organize"});
      feedback("model-status", "已请求整理。运行结果见下方记录。");
    }, "model-status");
  };
  return {sync, offline, pause, refresh, dirty:() => dirty};
}
