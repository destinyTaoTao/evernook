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
  let overviewOrigin, highlight, requestedAt;

  function position() {
    const el = document.activeElement;
    return {y:window.scrollY, id:el.id, destination:el.dataset.destination, day:el.dataset.day};
  }

  function restore(origin) {
    if (!origin) return;
    const target = lookup(origin.id) || (origin.day && Array.from(document.querySelectorAll("[data-day]"))
      .find(el => el.dataset.day === origin.day)) || (origin.destination &&
      Array.from(document.querySelectorAll("[data-destination]")).find(el =>
        !el.closest("[hidden]") && el.dataset.destination === origin.destination));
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
    lookup("catalog-next").hidden = lookup("catalog-prev").hidden = true;
    results.classList.remove("timeline");
    results.removeAttribute("aria-busy");
  }

  function controls() {
    const resource = lookup("resource").value;
    lookup("kind-label").hidden = lookup("state-label").hidden = resource !== "memories";
    lookup("extra-filters").hidden = resource === "runs";
    lookup("search-label").hidden = !["memories","evidence"].includes(resource);
    lookup("day-label").hidden = resource !== "evidence";
  }

  async function renderRoute(origin) {
    clear();
    const isList = ["memories","evidence","sessions","runs"].includes(route.resource);
    if (isList) {
      lookup("resource").value = route.resource;
      filter.value = route.kind || "";
      lookup("state").value = route.state || "current";
      for (const key of ["entry","session","branch","search","day"]) lookup(key).value = route[key] || "";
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
    const extra = lookup("extra-filters");
    const selectedFilters = ["entry","session","branch","day"].map(key => route[key]).filter(Boolean);
    if (route.since || route.until) selectedFilters.push((route.since ? format(route.since) : "最早") +
      " 至 " + (route.until ? format(route.until) : "最近"));
    extra.open = false;
    extra.querySelector("summary").textContent = ["来源与日期", ...selectedFilters].join(" · ");
    lookup("catalog-heading").textContent = route.resource === "memories" && route.state === "pending" ?
      "待确认记忆" : names[route.resource];
    lookup("catalog-back").textContent = stack.length ? "返回上一页" : (lastMainView === "graph" ? "返回图谱" : "返回概览");
    const selected = route;
    const ready = showRecords(true);
    lookup("catalog-heading").focus({preventScroll:true});
    lookup("records").scrollIntoView({block:"start"});
    await ready;
    if (origin && selected === route && !lookup("records").hidden) restore(origin);
  }

  function open(args, range) {
    if (!lookup("records").hidden) stack.push({route, highlight, origin:position()});
    else {stack = []; overviewOrigin = position();}
    route = args;
    highlight = range;
    renderRoute();
  }

  function link(label, args, range) {
    const button = node("button",label,"record-link");
    button.type = "button";
    button.dataset.destination = JSON.stringify(args);
    button.addEventListener("click", () => open(args, range));
    return button;
  }

  function memoryLink(id, label, range) { return link(label || id,{resource:"memory_detail",id},range); }
  function evidenceLink(id, label, range) { return link(label || id,{resource:"evidence_detail",id},range); }
  function field(el, label, value) {
    if (value != null && value !== "") el.append(node("div",label + "　" + value,"meta"));
  }

  function passage(row, range, preview = false) {
    const text = node("p");
    const left = row.text_start || 0;
    const chars = Array.from(row.text);
    // A list should show the match without requiring a full screen of
    // scrolling. The detail retains the complete original and exact range.
    const start = range ? range.start - left : 0, end = range ? range.end - left : 0;
    const from = preview ? Math.max(0, start - 36) : 0;
    const to = preview ? Math.min(chars.length, range ? end + 62 : 168) : chars.length;
    if (left || from) text.append("…");
    if (range) {
      // Offsets count Unicode code points. JS string indices count UTF-16 units.
      text.append(chars.slice(from,start).join(""), node("mark",chars.slice(start,end).join("")), chars.slice(end,to).join(""));
    } else text.append(chars.slice(from,to).join(""));
    if (to < chars.length || (row.clipped && (!left || left + to < row.text_length))) text.append("…");
    return text;
  }

  function inlineQuotes(memoryId) {
    const details = node("details", null, "inline-quotes");
    const summary = node("summary", "展开引文");
    const body = node("div", null, "inline-quotes-body");
    details.append(summary, body);
    let loaded = false;
    details.addEventListener("toggle", async () => {
      if (!details.open || loaded) return;
      loaded = true;
      body.replaceChildren(node("p", "正在读取引文…", "meta"));
      try {
        const res = await fetch("/query", {
          method: "POST",
          cache: "no-store",
          headers: { "Content-Type": "application/json", Authorization: "Bearer " + (access || "") },
          body: JSON.stringify({ resource: "memory_detail", id: memoryId }),
          signal: AbortSignal.timeout(8000)
        });
        if (!res.ok) throw new Error();
        const item = await res.json();
        if (!item.sources?.length) {
          body.replaceChildren(node("p", "该条目暂无直接引文。", "meta"));
          return;
        }
        const frag = document.createDocumentFragment();
        for (const s of item.sources) {
          const q = node("blockquote", s.quote + (s.clipped ? "…" : ""));
          field(q, entryName(s.entry), s.start + "–" + s.end);
          q.append(evidenceLink(s.id, "核对原话", { start: s.start, end: s.end }));
          frag.append(q);
        }
        body.replaceChildren(frag);
      } catch {
        loaded = false;
        body.replaceChildren(node("p", "未能加载引文，可点击展开重试。", "meta"));
      }
    });
    return details;
  }

  function skeletonRows() {
    const frag = document.createDocumentFragment();
    for (let i = 0; i < 3; i++) {
      const row = node("div", null, "skeleton-row");
      row.append(node("span", null, "sk-bar sk-short"), node("span", null, "sk-bar sk-long"));
      frag.append(row);
    }
    return frag;
  }

  function record(row) {
    const el = node("article",null,"memory");
    const range = row.match_start != null ? {start:row.match_start,end:row.match_end} : undefined;
    switch (route.resource) {
      case "sessions":
        el.append(link(row.session,{resource:"evidence",entry:row.entry,session:row.session,branch:row.branch,
          since:route.since,until:route.until}));
        field(el, entryName(row.entry), row.branch + "　" + row.count + " 条原话");
        field(el,"接收区间",format(row.first_at) + " 至 " + format(row.last_at));
        break;
      case "evidence":
        field(el, entryName(row.entry) + " · " + (roles[row.role] || row.role), format(row.recorded_at));
        el.append(passage(row,range,true), evidenceLink(row.id,"查看全文与关联",range),
          link("同一会话",{resource:"evidence",entry:row.entry,session:row.session,branch:row.branch}));
        field(el,"会话",row.session + " / " + row.branch);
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
        const version = route.resource === "fact_versions";
        if (version) el.classList.add("event");
        const heading = node("div",null,"record-title");
        const badge = node("span",states[row.state] || row.state,row.current ? "live-state" : "prior-state");
        badge.dataset.state = row.state;
        heading.append(node("strong",version ? actions[row.action] || row.action : kinds[row.kind]),
          badge,
          node("time",format(row.created_at)));
        el.append(heading,passage(row,range,true));
        if (version) field(el,"生效",format(row.valid_at));
        const actionRow = node("div", null, "record-actions");
        actionRow.append(memoryLink(row.id,"查看详情与来源",range));
        const graphLink = node("button", "在图谱中定位", "record-link");
        graphLink.type = "button";
        graphLink.addEventListener("click", () => memoryGraph.open("m:" + row.id));
        actionRow.append(graphLink);
        el.append(actionRow, inlineQuotes(row.id));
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
    const body = passage(row,highlight);
    body.className = "detail-text";
    el.append(node("div",isEvidence ? (roles[row.role] || row.role) + "原话" :
      (kinds[row.kind] || row.kind) + " · " + (states[row.state] || row.state),"detail-kind"),body);
    attribute("记录 ID",row.id);
    const graphLocate = node("button", "在图谱中定位", "record-link");
    graphLocate.type = "button";
    graphLocate.addEventListener("click", () => memoryGraph.open((isEvidence ? "e:" : "m:") + row.id));
    if (isEvidence) {
      attribute("入口",row.entry); attribute("会话",row.session); attribute("分支",row.branch);
      attribute("发生时间",format(row.occurred_at)); attribute("接收时间",format(row.recorded_at));
      el.append(link("反查关联记忆",{resource:"related",id:row.id}),
        link("同一会话",{resource:"evidence",entry:row.entry,session:row.session,branch:row.branch}),
        graphLocate);
    } else {
      attribute("生成时间",format(row.created_at)); attribute("生效时间",format(row.valid_at));
      if (row.decided_at) attribute("决定时间",format(row.decided_at));
      if (row.expires_at) attribute("到期时间",format(row.expires_at));
      attribute("条目标识",row.slot); attribute("操作",actions[row.action] || row.action);
      if (row.archived) attribute("归档","已归档");
      el.append(graphLocate);
      if (row.target) el.append(memoryLink(row.target,"查看此次操作指向的版本"));
      if (row.kind === "fact") el.append(link("查看这个事实的历次版本",{resource:"fact_versions",slot:row.slot}));
      if (row.fact_versions.length) el.append(link("查看依赖的事实版本",{resource:"fact_dependencies",id:row.id}));
      if (row.merge_of.length) {
        el.append(node("h3","合并前的记忆"));
        row.merge_of.forEach((id,i) => el.append(memoryLink(id,"来源 " + (i+1) + " · " + id.slice(0,8))));
      }
      el.append(node("h3","直接引文（" + row.sources.length + "）"));
      for (const s of row.sources) {
        const quote = node("blockquote",s.quote + (s.clipped ? "…" : ""));
        field(quote,entryName(s.entry),s.start + "–" + s.end);
        quote.append(evidenceLink(s.id,"核对原话",{start:s.start, end:s.end})); el.append(quote);
      }
      const basis = node("details"); basis.append(node("summary","参与生成的依据（" + row.basis.length + "）"));
      for (const s of row.basis) basis.append(evidenceLink(s.id,s.session + " / " + format(s.occurred_at)));
      el.append(basis);
    }
    return layout;
  }

  async function refresh(overviewCheckpoint = data?.checkpoint) {
    if (lookup("records").hidden || document.hidden || !data) return;
    // A changed ledger can invalidate visible text and even an in-flight response.
    if ((active && requestedAt !== overviewCheckpoint) ||
        (readCheckpoint && readCheckpoint !== overviewCheckpoint)) clear();
    if (active || (route.resource !== "runs" && overviewCheckpoint && readCheckpoint === overviewCheckpoint)) return;
    const request = new AbortController();
    active = request;
    requestedAt = overviewCheckpoint;
    let retryAfterChange = false;
    if (!previous) {
      info.textContent = "正在查询…";
      results.setAttribute("aria-busy", "true");
      results.replaceChildren(skeletonRows());
    }
    try {
      const response = await fetch("/query",{method:"POST",cache:"no-store",headers:{"Content-Type":"application/json",
        Authorization:"Bearer " + (access || "")},body:JSON.stringify(route),
        signal:AbortSignal.any([request.signal, AbortSignal.timeout(10000)])});
      if (!response.ok) {
        retryAfterChange = response.status === 400 || response.status === 403;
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
      lookup("catalog-prev").hidden = !route.cursor || !stack.length;
      const list = Array.isArray(page.items);
      let caption = list ? "共 " + page.total + " 条，当前页 " + page.items.length + " 条" : "";
      if (route.day) caption = route.day + "　" + caption;
      if (route.resource === "fact_versions") caption = "按记录时间从新到旧　" + caption;
      if (route.resource === "runs") caption += page.recorded_since ? "。记录始于 " + format(page.recorded_since) : "。启用逐次记录后显示新运行。";
      info.textContent = caption;
      if (route.resource === "memories" && route.state === "pending") {
        info.textContent += "。请在本机终端使用 evernook inbox 审核提案。";
      }
      const focused = results.contains(document.activeElement) ? position() : null;
      results.classList.toggle("timeline", route.resource === "fact_versions");
      if (list) {
        if (page.items.length) results.replaceChildren(...page.items.map(record));
        else {
          const empty = node("div",null,"empty");
          empty.append(node("p",route.search ? "在这个范围内没有找到匹配的正文。" : "该范围内暂无可见记录。"));
          if (route.search) {
            const toEvidence = route.resource === "memories";
            const {search,entry,session,branch} = route;
            empty.append(link(toEvidence ? "改查原话" : "改查全部记忆", {
              resource:toEvidence ? "evidence" : "memories",search,entry,session,branch,
              ...(!toEvidence && {state:"all"})
            }));
          }
          results.replaceChildren(empty);
        }
      } else {
        results.replaceChildren(detail(page));
        const mark = results.querySelector("mark");
        if (mark && !previous) {
          const rect = mark.getBoundingClientRect();
          if (rect.top > window.innerHeight - 70) mark.scrollIntoView({block:"center"});
        }
      }
      if (focused) restore(focused);
      previous = signature;
    } catch (error) {
      if (request !== active) return;
      clear();
      // A withdrawn item or invalid filter will not heal every three seconds.
      // Retry on navigation or a changed ledger. Network failures still retry.
      if (retryAfterChange) readCheckpoint = overviewCheckpoint;
      if (["invalid_time_range","invalid_identifier","invalid_timestamp"].includes(error.message))
        lookup("extra-filters").open = true;
      info.textContent = error.message === "item_unavailable" ? "这条记录已不可见。可返回继续浏览。" :
        error.message === "permission_denied" ? "此次观察链接未开启这项权限。" :
        error.message === "invalid_time_range" ? "起始时间不能晚于截止时间。" :
        error.message === "invalid_identifier" ? "请核对入口、会话和分支标识。" :
        error.message === "invalid_text" ? "请输入 1 到 120 个字符的关键词。" :
        "未能读取当前范围。请重新查询或检查观察进程。";
    } finally {
      if (active === request) {
        active = undefined;
        results.removeAttribute("aria-busy");
      }
    }
  }

  lookup("resource").addEventListener("change",controls);
  lookup("day").addEventListener("input",() => {
    if (lookup("day").value) lookup("since").value = lookup("until").value = "";
  });
  for (const id of ["since","until"]) lookup(id).addEventListener("input",() => {
    if (lookup(id).value) lookup("day").value = "";
  });
  lookup("catalog-reset").addEventListener("click",() => open({resource:lookup("resource").value}));
  lookup("catalog-form").addEventListener("submit",event => {
    event.preventDefault();
    const resource = lookup("resource").value, args = {resource};
    const search = lookup("search").value.trim();
    if (["memories","evidence"].includes(resource) && search) args.search = search;
    if (resource === "evidence" && lookup("day").value) args.day = lookup("day").value;
    if (resource === "memories") {
      args.state = lookup("state").value;
      if (filter.value) args.kind = filter.value;
    }
    if (resource !== "runs") for (const key of ["entry","session","branch"]) {
      if (lookup(key).value.trim()) args[key] = lookup(key).value.trim();
    }
    if (resource !== "runs" && !args.day) for (const key of ["since","until"]) {
      if (lookup(key).value) args[key] = new Date(lookup(key).value).toISOString();
    }
    open(args);
  });
  lookup("catalog-next").addEventListener("click",() => { if (next !== null) open({...route,cursor:next}); });
  function back() {
    if (stack.length) {
      const previousPage = stack.pop();
      route = previousPage.route;
      highlight = previousPage.highlight;
      renderRoute(previousPage.origin);
    } else {
      showRecords(false);
      restore(overviewOrigin);
    }
  }
  lookup("catalog-back").addEventListener("click",back);
  lookup("catalog-prev").addEventListener("click",back);
  return {open,link,refresh,clear};
})();
