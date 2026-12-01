"use strict";

const explorer = (() => {
  const names = {sessions:"会话", evidence:"原话", memories:"记忆", fact_versions:"事实版本",
    related:"受这条原话影响的记忆", fact_dependencies:"依赖的事实版本",
    evidence_detail:"原话全文", memory_detail:"记忆详情", runs:"沉淀运行"};
  const states = {current:"当前生效", historical:"历史版本", pending:"待确认", rejected:"已拒绝"};
  const actions = {assert:"记录", correct:"更正", change:"发生变化", dispute:"存在争议", retract:"撤销", close:"结束"};
  const runStates = {running:"执行中", interrupted:"租约失效，尚无结果", completed:"已完成", partial:"本批完成",
    retry:"失败待重试", stale:"任务已被替代", model_unconfigured:"未配置模型", no_evidence:"缺少证据"};
  const results = lookup("catalog-results"), info = lookup("catalog-info");
  let route = {resource:"memories"}, stack = [], next = null, active, previous = "", readCheckpoint;
  let overviewOrigin;

  function position() {
    const el = document.activeElement;
    return {y:window.scrollY, el, destination:el.dataset.destination};
  }

  function restore(origin) {
    if (!origin) return;
    const target = origin.el.isConnected ? origin.el : origin.destination &&
      Array.from(document.querySelectorAll("[data-destination]")).find(el => el.dataset.destination === origin.destination);
    (target || lookup(lookup("records").hidden ? "overview-tab" : "catalog-heading")).focus({preventScroll:true});
    window.scrollTo(0, origin.y);
  }
  const format = value => value ? date(value) : "—";

  function clear() {
    active?.abort();
    active = undefined;
    previous = "";
    readCheckpoint = undefined;
    next = null;
    results.replaceChildren();
    info.textContent = "";
    lookup("catalog-next").hidden = true;
  }

  function controls() {
    const resource = lookup("resource").value;
    lookup("kind-label").hidden = lookup("state-label").hidden = resource !== "memories";
    lookup("extra-filters").hidden = resource === "runs";
  }

  async function renderRoute(origin) {
    clear();
    const isList = ["memories","evidence","sessions","runs"].includes(route.resource);
    if (isList) {
      lookup("resource").value = route.resource;
      filter.value = route.kind || "";
      lookup("state").value = route.state || "current";
      for (const key of ["entry","session","branch"]) lookup(key).value = route[key] || "";
      for (const key of ["since","until"]) {
        const input = lookup(key);
        if (route[key]) {
          const instant = new Date(route[key]);
          input.value = new Date(+instant - instant.getTimezoneOffset()*60000).toISOString().slice(0,19);
        } else input.value = "";
      }
    }
    controls();
    lookup("catalog-form").hidden = !isList || Boolean(route.run_id);
    lookup("extra-filters").open = ["entry","session","branch","since","until"].some(key => route[key]);
    lookup("catalog-heading").textContent = route.resource === "memories" && route.state === "pending" ?
      "待确认记忆" : names[route.resource];
    lookup("catalog-back").textContent = stack.length ? "返回上一页" : "返回概览";
    const selected = route;
    const ready = showRecords(true);
    lookup("catalog-heading").focus({preventScroll:true});
    lookup("records").scrollIntoView({block:"start"});
    await ready;
    if (origin && selected === route && !lookup("records").hidden) restore(origin);
  }

  function open(args) {
    if (!lookup("records").hidden) stack.push({route, origin:position()});
    else {stack = []; overviewOrigin = position();}
    route = args;
    renderRoute();
  }

  function link(label, args) {
    const button = node("button",label,"record-link");
    button.type = "button";
    button.dataset.destination = JSON.stringify(args);
    button.addEventListener("click", () => open(args));
    return button;
  }

  function memoryLink(id, label) { return link(label || id,{resource:"memory_detail",id}); }
  function evidenceLink(id, label) { return link(label || id,{resource:"evidence_detail",id}); }
  function field(el, label, value) {
    if (value != null && value !== "") el.append(node("div",label + "　" + value,"meta"));
  }

  function record(row) {
    const el = node("article",null,"memory");
    switch (route.resource) {
      case "sessions":
        el.append(link(row.session,{resource:"evidence",entry:row.entry,session:row.session,branch:row.branch,
          since:route.since,until:route.until}));
        field(el, row.entry, row.branch + "　" + row.count + " 条原话");
        field(el,"接收区间",format(row.first_at) + " 至 " + format(row.last_at));
        break;
      case "evidence":
        el.append(node("p",row.text + (row.clipped ? "…" : "")), evidenceLink(row.id,"查看全文与关联"));
        field(el, roles[row.role] || row.role, row.entry + " / " + row.session + " / " + row.branch);
        field(el,"接收",format(row.recorded_at));
        break;
      case "runs":
        el.append(node("strong",(row.kind === "dream" ? "每日冥想" : "会话沉淀") + "　" + (runStates[row.state] || row.state)));
        field(el,"开始",format(row.started_at));
        field(el,"结果时间",format(row.at));
        if (row.accepted != null) field(el,"存入草案",row.accepted + "　丢弃 " + row.rejected);
        if (row.rejection_reasons) field(el,"丢弃原因",Object.entries(row.rejection_reasons)
          .map(([reason,count]) => reason + " × " + count).join(" · "));
        field(el,"原因",row.error);
        for (const [key,label,toLink] of [["input_ids","输入原话",evidenceLink],["context_ids","上下文记忆",memoryLink],["output_ids","产出记忆",memoryLink]]) {
          const group = node("details"); group.append(node("summary",label + "（" + row[key].length + "）"));
          row[key].forEach((id,i) => group.append(toLink(id,label + " " + (i+1))));
          if (row[key].length) el.append(group);
        }
        break;
      default:
        field(el,kinds[row.kind],states[row.state] || row.state);
        el.append(node("p",row.text + (row.clipped ? "…" : "")),memoryLink(row.id,"查看详情与来源"));
        if (row.relation) field(el,"关联",row.relation === "citation" ? "直接引用" : "参与生成");
    }
    return el;
  }

  function detail(row) {
    const layout = node("article",null,"detail-layout");
    const el = node("div",null,"detail-reading");
    const aside = node("aside",null,"detail-info");
    const fields = node("dl");
    aside.append(node("h3","记录信息"), fields);
    layout.append(el,aside);
    function attribute(label, value) {
      if (value != null && value !== "") fields.append(node("dt",label), node("dd",value));
    }
    const isEvidence = route.resource === "evidence_detail";
    el.append(node("div",isEvidence ? (roles[row.role] || row.role) + "原话" :
      (kinds[row.kind] || row.kind) + " · " + (states[row.state] || row.state),"detail-kind"),
      node("p",row.text,"detail-text"));
    if (isEvidence) {
      attribute("入口",row.entry); attribute("会话",row.session); attribute("分支",row.branch);
      attribute("发生时间",format(row.occurred_at)); attribute("接收时间",format(row.recorded_at));
      el.append(link("反查关联记忆",{resource:"related",id:row.id}));
    } else {
      attribute("生成时间",format(row.created_at)); attribute("生效时间",format(row.valid_at));
      if (row.decided_at) attribute("决定时间",format(row.decided_at));
      if (row.expires_at) attribute("到期时间",format(row.expires_at));
      attribute("条目标识",row.slot); attribute("操作",actions[row.action] || row.action);
      if (row.target) el.append(memoryLink(row.target,"查看此次操作指向的版本"));
      if (row.kind === "fact") el.append(link("查看这个事实的历次版本",{resource:"fact_versions",slot:row.slot}));
      if (row.fact_versions.length) el.append(link("查看依赖的事实版本",{resource:"fact_dependencies",id:row.id}));
      el.append(node("h3","直接引文（" + row.sources.length + "）"));
      for (const s of row.sources) {
        const quote = node("blockquote",s.quote + (s.clipped ? "…" : ""));
        field(quote,s.entry,s.start + "–" + s.end);
        quote.append(evidenceLink(s.id,"核对原话")); el.append(quote);
      }
      const basis = node("details"); basis.append(node("summary","参与生成的依据（" + row.basis.length + "）"));
      for (const s of row.basis) basis.append(evidenceLink(s.id,s.session + " / " + format(s.occurred_at)));
      el.append(basis);
    }
    return layout;
  }

  async function refresh(overviewCheckpoint) {
    if (lookup("records").hidden || document.hidden) return;
    if (active || (route.resource !== "runs" && overviewCheckpoint && readCheckpoint === overviewCheckpoint)) return;
    const request = new AbortController();
    active = request;
    try {
      const response = await fetch("/query",{method:"POST",cache:"no-store",headers:{"Content-Type":"application/json",
        Authorization:"Bearer " + (access || "")},body:JSON.stringify(route),
        signal:AbortSignal.any([request.signal, AbortSignal.timeout(10000)])});
      if (!response.ok) {
        const failure = await response.json().catch(() => ({}));
        throw new Error(failure.error || "unavailable");
      }
      const page = await response.json();
      if (request !== active) return;
      const {checkpoint, ...content} = page;
      readCheckpoint = checkpoint;
      const signature = JSON.stringify(content);
      if (signature === previous) return;
      next = page.next_cursor ?? null;
      lookup("catalog-next").hidden = next === null;
      const list = Array.isArray(page.items);
      let caption = list ? "共 " + page.total + " 条，当前页 " + page.items.length + " 条" : "";
      if (route.day) caption = route.day + "　" + caption;
      if (route.resource === "runs") caption += page.recorded_since ? "。记录始于 " + format(page.recorded_since) : "。启用逐次记录后显示新运行。";
      info.textContent = caption;
      if (route.resource === "memories" && route.state === "pending") {
        info.textContent += "。请在本机终端使用 evernook inbox 审核提案。";
      }
      if (list) results.replaceChildren(...(page.items.length ? page.items.map(record) : [node("p","该范围内暂无可见记录。","empty")]));
      else results.replaceChildren(detail(page));
      previous = signature;
    } catch (error) {
      if (request !== active) return;
      clear();
      info.textContent = error.message === "item_unavailable" ? "这条记录已不可见。可返回继续浏览。" :
        error.message === "permission_denied" ? "此次观察链接未开启这项权限。" : "未能读取当前范围。请重新查询或检查观察进程。";
    } finally {
      if (active === request) active = undefined;
    }
  }

  lookup("resource").addEventListener("change",controls);
  lookup("catalog-form").addEventListener("submit",event => {
    event.preventDefault();
    const resource = lookup("resource").value, args = {resource};
    if (resource === "memories") {
      args.state = lookup("state").value;
      if (filter.value) args.kind = filter.value;
    }
    if (resource !== "runs") for (const key of ["entry","session","branch"]) {
      if (lookup(key).value.trim()) args[key] = lookup(key).value.trim();
    }
    if (resource !== "runs") for (const key of ["since","until"]) {
      if (lookup(key).value) args[key] = new Date(lookup(key).value).toISOString();
    }
    open(args);
  });
  lookup("catalog-next").addEventListener("click",() => { if (next !== null) open({...route,cursor:next}); });
  lookup("catalog-back").addEventListener("click",() => {
    if (stack.length) {
      const previousPage = stack.pop();
      route = previousPage.route;
      renderRoute(previousPage.origin);
    } else {
      showRecords(false);
      restore(overviewOrigin);
    }
  });
  return {open,link,refresh,clear};
})();
