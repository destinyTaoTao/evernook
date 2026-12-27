"use strict";

function setupModels() {
  const modes = {off:"模型已关闭", local:"本机模型", remote:"远端模型"};
  const states = {completed:"完成", retry:"等待重试", partial:"分批处理", no_evidence:"无新原话",
    model_unconfigured:"未配置模型", stale:"任务已更新", interrupted:"已中断", running:"运行中"};
  const failures = {
    provider_key_unavailable:"找不到密钥，请核对环境变量并重启应用。",
    provider_unconfigured:"服务未配置。", provider_failed:"调用失败，请核对服务地址、密钥和模型名称。",
    provider_timeout:"服务响应超时。", invalid_model_response:"服务返回的内容无法解析。",
    model_output_truncated:"模型输出被截断。", model_response_too_large:"服务响应过长。",
    model_input_too_large:"输入超过模型上限。", unsafe_model_input:"输入未通过隐私检查。"
  };
  const failure = code => failures[code] || "整理未完成，请检查模型设置。";
  const mode = $("model-mode"), micro = $("model-micro"), dream = $("model-dream");
  const consent = $("model-consent"), at = $("model-at");
  let saved, running = false, dirty = false, generation = 0;

  function sync() {
    const unavailable = !online || busy || !saved;
    $("model-settings").disabled = unavailable;
    $("model-save").disabled = unavailable || !dirty || (mode.value === "remote" && !consent.checked);
    $("model-restore").hidden = !dirty;
    $("model-restore").disabled = unavailable;
    $("organize").disabled = unavailable || running || dirty || saved.mode === "off";
    $("organize").textContent = running ? "整理中…" : "立即整理";
  }

  function fields() {
    const remote = mode.value === "remote", off = mode.value === "off";
    $("model-fields").hidden = $("model-fields").disabled = off;
    $("model-scope").textContent = off ? "写手记、查原话和人工确认仍可使用。" :
      remote ? "仅发送普通内容。私密内容留在本机，已发出的请求无法撤回。" :
      "请使用可信的本机服务。整理可能读取普通和私密内容。";
    $("model-url").placeholder = remote ? "https://…/v1" : "http://127.0.0.1:11434/v1";
    $("model-authorization").hidden = !remote || !dirty;
    $("schedule").hidden = at.disabled = !dream.checked;
    $("model-hint").textContent = dirty ? "设置尚未保存" : remote ? "已授权上述远端任务" : "";
    sync();
    markDraft("models", dirty);
  }

  function fill(config) {
    mode.value = config.mode;
    $("model-url").value = config.base_url;
    $("model-name").value = config.model;
    $("model-env").value = config.key_env;
    micro.checked = config.micro;
    dream.checked = config.dream;
    at.value = config.at;
    consent.checked = dirty = false;
    fields();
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
    const {config, jobs, recent} = status;
    const reload = action.op === "configure" || (!dirty && JSON.stringify(saved) !== JSON.stringify(config));
    saved = config;
    running = status.running;
    if (reload) fill(config);
    const tasks = [config.micro && "会话沉淀", config.dream && ("每日梦境 " + config.at)].filter(Boolean);
    $("model-summary").textContent = [modes[config.mode], ...tasks].join(" · ");
    $("model-jobs").textContent = "待处理 " + (jobs.queued || 0) + "　运行中 " + (jobs.leased || 0) +
      "　待重试 " + (jobs.retry || 0) + "　已完成 " + (jobs.finished || 0);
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

  function settings() {
    const enabled = mode.value !== "off", remote = mode.value === "remote";
    const config = {op:"configure", mode:mode.value, base_url:enabled ? $("model-url").value.trim() : "",
      model:enabled ? $("model-name").value.trim() : "", key_env:enabled ? $("model-env").value.trim() : "",
      micro:enabled && micro.checked, dream:enabled && dream.checked, at:at.value || "21:00",
      consent:remote && consent.checked};
    if (!enabled) return config;
    if (remote && !config.consent) throw "remote_consent_required";
    if (!config.micro && !config.dream) throw "model_task_required";
    if (config.dream && !at.value) throw "invalid_dream_time";
    let url;
    try { url = new URL(config.base_url); } catch { throw "invalid_provider_config"; }
    if (!config.model || url.username || url.password || url.search || url.hash ||
        (config.key_env && !/^[A-Z_][A-Z_0-9]{0,63}$/.test(config.key_env))) throw "invalid_provider_config";
    if (remote && url.protocol !== "https:") throw "remote_https_required";
    if (!remote && !/^127\.\d+\.\d+\.\d+$/.test(url.hostname) && url.hostname !== "[::1]") throw "local_loopback_required";
    return config;
  }

  $("model-form").oninput = event => {
    if (event.target !== consent) consent.checked = false;
    dirty = true;
    feedback("model-status", "");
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
