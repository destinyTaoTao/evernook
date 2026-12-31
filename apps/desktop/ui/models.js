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
  const localEnabled = $("model-local-enabled"), consent = $("model-consent"), at = $("model-at");
  const chatTask = task => task === "micro" || task === "dream";
  const prefixes = ["model", "model-local", ...tasks.flatMap(task => ["route-" + task, "route-" + task + "-local"])];
  let saved, draftSource, running = false, dirty = false, generation = 0;

  function node(tag, props, ...children) {
    const element = Object.assign(document.createElement(tag), props);
    element.append(...children);
    return element;
  }

  function addChatOptions(container, prefix, task) {
    const profile = node("select", {id:prefix + "-prompt-profile"},
      node("option", {value:"standard"}, "标准"), node("option", {value:"compact"}, "精简"));
    container.append(node("label", {className:"field"}, "提示词版本", profile));
    if (task !== "micro") {
      container.append(node("label", {className:"check-line", id:prefix + "-reflect-label"},
        node("input", {id:prefix + "-reflect", type:"checkbox"}), "开启梦境反思"));
    }
  }

  function addTaskFields(task) {
    const prefix = "route-" + task;
    const fields = $(prefix + "-fields");
    if (chatTask(task)) {
      const options = node("div", {className:"model-provider"});
      addChatOptions(options, prefix, task);
      fields.append(options);
    }
    // Reuse the task's protocol choices and controls for its loopback-only route.
    const local = fields.cloneNode(true);
    local.className = "sub-card";
    local.id = prefix + "-local-fields";
    for (const control of local.querySelectorAll("[id]")) {
      control.id = control.id.replace(prefix, prefix + "-local");
    }
    fields.append(node("div", {className:"sub-section", id:prefix + "-local-section", hidden:true},
      node("label", {className:"check-line"},
        node("input", {id:prefix + "-local-enabled", type:"checkbox"}),
        "为此任务单独配置本机回退（仅限本机回环地址）"), local));
  }

  addChatOptions($("model-chat-options"), "model");
  const sharedOptions = node("div", {className:"model-provider"});
  addChatOptions(sharedOptions, "model-local");
  $("model-local-fields").append(sharedOptions);
  for (const task of tasks) addTaskFields(task);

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
    for (const prefix of prefixes) feedback(prefix + "-probe-status", "");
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
      $("route-" + task + "-local-probe").disabled = unavailable || off ||
        m !== "remote" || !$("route-" + task + "-local-enabled").checked;
    }
    const canOrganize = saved && saved.mode !== "off" &&
      (saved.micro || saved.dream || Boolean(saved.routes?.micro || saved.routes?.dream));
    $("organize").disabled = unavailable || running || dirty || !canOrganize;
    $("organize").textContent = running ? "整理中…" : "立即整理";
  }

  function showEndpoint(prefix, active, remote) {
    $(prefix + "-fields").hidden = !active;
    // Hidden inputs still block form submission when the browser considers them invalid.
    for (const name of ["protocol", "timeout", "url", "name", "env"]) {
      $(prefix + "-" + name).disabled = !active;
    }
    $(prefix + "-url").placeholder = urlPlaceholder($(prefix + "-protocol").value, remote);
  }

  function fields() {
    const remote = mode.value === "remote", off = mode.value === "off";
    const anyRemote = hasRemote();
    $("model-fields").hidden = $("model-fields").disabled = off;
    $("model-scope").textContent = off ? "写手记、查原话和人工确认仍可使用。" :
      remote ? "仅发送普通内容。私密内容留在本机，可下方配置本机回退模型，已发出的请求无法撤回。" :
      "请使用可信的本机服务。整理可能读取普通和私密内容。";
    $("model-url").placeholder = urlPlaceholder($("model-protocol").value, remote);
    const primaryUsed = !off && ((micro.checked && !$("route-micro-mode").value) ||
      (dream.checked && !$("route-dream-mode").value));
    $("model-url").required = $("model-name").required = primaryUsed;
    $("model-local-section").hidden = off || !remote;
    showEndpoint("model-local", remote && localEnabled.checked, false);
    const dreamRoute = routeMode("dream");
    $("model-reflect-label").hidden = !dream.checked || Boolean(dreamRoute);
    $("model-local-reflect-label").hidden = !dream.checked || dreamRoute === "local" ||
      (dreamRoute === "remote" && $("route-dream-local-enabled").checked);
    for (const task of tasks) {
      const prefix = "route-" + task;
      const m = routeMode(task);
      const active = !off && (m === "local" || m === "remote");
      showEndpoint(prefix, active, m === "remote");
      const fallback = active && m === "remote";
      $(prefix + "-local-section").hidden = !fallback;
      showEndpoint(prefix + "-local", fallback && $(prefix + "-local-enabled").checked, false);
      if (chatTask(task)) {
        $(prefix + "-mode").disabled = off || !(task === "micro" ? micro.checked : dream.checked);
      }
    }
    $("model-authorization").hidden = !anyRemote;
    $("schedule").hidden = at.disabled = !dream.checked;
    $("model-hint").textContent = dirty ? "设置尚未保存" : anyRemote ? "已授权上述远端任务" : "";
    sync();
    markDraft("models", dirty);
  }

  function fillRoute(prefix, data, task) {
    $(prefix + "-protocol").value = data?.protocol || "openai";
    const t = data?.timeout ?? data?.timeout_secs;
    $(prefix + "-timeout").value = t != null ? String(t) : "";
    $(prefix + "-url").value = data?.base_url || "";
    $(prefix + "-name").value = data?.model || "";
    $(prefix + "-env").value = data?.key_env || "";
    if (!task || chatTask(task)) {
      $(prefix + "-prompt-profile").value = data?.prompt_profile || "standard";
      if (task !== "micro") $(prefix + "-reflect").checked = Boolean(data?.reflect);
    }
  }

  function fill(config) {
    draftSource = config;
    mode.value = config.mode;
    fillRoute("model", config);
    micro.checked = Boolean(config.micro);
    dream.checked = Boolean(config.dream);
    at.value = config.at;
    localEnabled.checked = Boolean(config.local);
    fillRoute("model-local", config.local);
    const routes = config.routes || {};
    for (const task of tasks) {
      const prefix = "route-" + task, route = routes[task];
      $(prefix + "-mode").value = route?.mode || (chatTask(task) ? "" : "off");
      fillRoute(prefix, route, task);
      $(prefix + "-local-enabled").checked = Boolean(route?.local);
      fillRoute(prefix + "-local", route?.local, task);
    }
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

  function readEndpoint(prefix, remote, purpose) {
    const base_url = $(prefix + "-url").value.trim();
    const model = $(prefix + "-name").value.trim();
    const key_env = $(prefix + "-env").value.trim();
    if ((purpose === "save" && !model) || (key_env && !/^[A-Z_][A-Z_0-9]{0,63}$/.test(key_env))) {
      throw "invalid_provider_config";
    }
    const endpoint = {base_url, model, key_env};
    const secs = parseTimeout($(prefix + "-timeout").value);
    if (secs !== undefined) endpoint.timeout = secs;
    if (purpose === "unused" && !base_url) return endpoint;
    let url;
    try { url = new URL(base_url); } catch { throw "invalid_provider_config"; }
    if (url.username || url.password || url.search || url.hash) throw "invalid_provider_config";
    if (purpose === "unused") return endpoint;
    if (remote) {
      if (url.protocol !== "https:") throw "remote_https_required";
    } else if (!["http:", "https:"].includes(url.protocol) ||
        (!/^127\.\d+\.\d+\.\d+$/.test(url.hostname) && url.hostname !== "[::1]")) {
      throw "local_loopback_required";
    }
    return endpoint;
  }

  function preserveOptions(out, source, proto) {
    // Keep only typed provider options from the displayed draft, never credentials or consent.
    for (const key of ["query_timeout", "max_tokens", "temperature", "retries"]) {
      if (Number.isFinite(source[key])) out[key] = source[key];
    }
    for (const key of ["json_mode", "json_schema", "thinking"]) {
      if (typeof source[key] !== "boolean") continue;
      if (key === "thinking" && proto === "anthropic" && source[key]) continue;
      out[key] = source[key];
    }
    if (proto === "ollama") {
      const keep = source.keep_alive;
      if (Number.isInteger(source.num_ctx)) out.num_ctx = source.num_ctx;
      if (Number.isInteger(keep) || (typeof keep === "string" &&
          /^-?[0-9]{1,6}(?:\.[0-9]{1,3})?(?:ms|s|m|h)?$/.test(keep))) out.keep_alive = keep;
    }
  }

  function readRoute(prefix, remote, source = {}, task, purpose = "save") {
    const out = readEndpoint(prefix, remote, purpose);
    const proto = $(prefix + "-protocol").value;
    // Only a legacy route without an explicit protocol keeps 0.6 request defaults.
    if (proto && (proto !== "openai" || source.protocol)) out.protocol = proto;
    preserveOptions(out, source, proto);
    if (!task || chatTask(task)) {
      const profile = $(prefix + "-prompt-profile").value;
      if (profile === "compact" || source.prompt_profile) out.prompt_profile = profile;
    }
    if (!task || task === "dream") {
      const reflect = $(prefix + "-reflect").checked;
      if (reflect || typeof source.reflect === "boolean") out.reflect = reflect;
    } else if (source.reflect === false) out.reflect = false;
    return out;
  }

  function settings() {
    const enabled = mode.value !== "off", remote = mode.value === "remote";
    const config = {op:"configure", mode:mode.value, base_url:"", model:"", key_env:"",
      micro:enabled && micro.checked, dream:enabled && dream.checked, at:at.value || "21:00",
      consent:remote && consent.checked};
    if (!enabled) return config;
    const routes = {};
    for (const task of tasks) {
      const m = routeMode(task);
      if (m !== "local" && m !== "remote") continue;
      const taskRemote = m === "remote";
      if (taskRemote && !consent.checked) throw "remote_consent_required";
      const prefix = "route-" + task, source = draftSource.routes?.[task];
      const entry = readRoute(prefix, taskRemote, source, task);
      if (taskRemote && $(prefix + "-local-enabled").checked) {
        entry.local = readRoute(prefix + "-local", false, source?.local, task);
      }
      routes[task] = {mode:m, ...entry, consent:taskRemote && consent.checked};
    }
    if (remote && !config.consent) throw "remote_consent_required";
    const primaryUsed = (config.micro && !routes.micro) || (config.dream && !routes.dream);
    if (!primaryUsed && !Object.keys(routes).length) throw "model_task_required";
    if (config.dream && !at.value) throw "invalid_dream_time";
    Object.assign(config, readRoute("model", remote, draftSource, undefined, primaryUsed ? "save" : "unused"));
    if (remote && localEnabled.checked) {
      config.local = readRoute("model-local", false, draftSource.local);
    }
    if (Object.keys(routes).length) config.routes = routes;
    return config;
  }

  function probeDraft(prefix, remote, statusId) {
    return run(async () => {
      if (remote && !consent.checked) throw "remote_consent_required";
      const {base_url, model, key_env, timeout} = readEndpoint(prefix, remote, "probe");
      const proto = $(prefix + "-protocol").value || "openai";
      const payload = {op:"model_probe", base_url, remote};
      if (remote) payload.consent = true;
      if (model) payload.model = model;
      if (key_env) payload.key_env = key_env;
      if (proto !== "openai") payload.protocol = proto;
      if (timeout !== undefined) payload.timeout = timeout;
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

  for (const prefix of prefixes) {
    const id = prefix + "-probe";
    $(id).onclick = () => {
      if ($(id).disabled) return;
      const remote = !prefix.endsWith("-local") && $(prefix + "-mode").value === "remote";
      return probeDraft(prefix, remote, prefix + "-probe-status");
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
