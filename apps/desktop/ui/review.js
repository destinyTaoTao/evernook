"use strict";

function setupReview() {
  const kinds = {evidence:"用户原话", active:"事项", care:"关怀", user:"用户画像", soul:"核心人设",
    fact:"事实", episode:"共同经历", experience:"经验", insight:"洞察"};
  const actions = {assert:"新增", change:"变化", correct:"更正", retract:"撤销", dispute:"争议", close:"结束"};
  const roles = {user:"用户", assistant:"助手", tool:"工具"};
  const guides = {
    pending:"逐条核对引文，决定是否采纳。也可以从“用户原话”提出新事实。",
    current:"选择一条事实，记录新的变化或更正原有错误。",
    evidence:"选择原话可提出事实，或核对后撤回原话和同轮答复。"
  };
  const state = $("review-state"), search = $("review-search");
  const quote = $("revise-quote"), fact = $("revise-text");
  let item, cursor, next, generation = 0;
  let factEdited = false, selectedQuote = "", initial = "", pauseId = 0;

  function dirty() {
    return Boolean(item && (fact.value !== initial || literalQuote() ||
      (item.state === "current" && $("revise-action").value !== "change")));
  }
  const mark = () => markDraft("review", dirty());

  // Leave edits in memory. Never show a cached passage until the core
  // confirms that this exact source (including its partner) is still visible.
  function pause() {
    pauseId++;
    $("review").dataset.paused = "true";
    $("review-resume").hidden = false;
  }

  async function resume() {
    const at = pauseId;
    try {
      if (item) {
        const latest = await invoke({op:"inspect", id:item.id});
        // The paired reply can be withdrawn independently. Only keep the
        // user's draft if every field of the underlying evidence still matches.
        if (item.state === "evidence" && item.partner && latest.partner === null) {
          item = {...item, partner:null};
          $("withdraw-confirm").hidden = true;
          $("withdraw-partner").checked = false;
          $("partner-reading").replaceChildren();
          $("revise").hidden = false;
          feedback("review-status", "同轮答复已不可见，原话仍可修订。");
        }
        if (JSON.stringify(latest) !== JSON.stringify(item)) throw "item_unavailable";
      } else {
        await list(cursor);
      }
    } catch (error) {
      if (!["item_unavailable", "proposal_unavailable"].includes(error)) throw error;
      clear();
      feedback("review-status", message(error), "bad");
    }
    if (at === pauseId) {
      $("review").dataset.paused = "false";
      $("review-resume").hidden = true;
    }
  }

  function closeDetail() {
    item = null;
    $("review-detail").hidden = true;
    $("review-reading").replaceChildren();
    initial = selectedQuote = quote.value = fact.value = "";
    factEdited = false;
    mark();
    $("quote-status").textContent = "";
    $("revise-submit").textContent = "提交待确认";
    $("partner-reading").replaceChildren();
    $("withdraw-confirm").hidden = true;
    $("withdraw-partner").checked = false;
    $("review-browser").hidden = false;
  }

  function clear() {
    generation++;
    closeDetail();
    $("review-list").replaceChildren();
    $("review-count").textContent = "";
    $("review-first").hidden = $("review-next").hidden = true;
    feedback("review-status", "");
    cursor = next = null;
    search.value = "";
  }

  function summary(row) {
    const kind = kinds[row.kind] || "记忆";
    const action = row.state === "pending" ? actions[row.action] : "";
    return [kind, action, row.entry, localTime(row.occurred_at || row.created_at)].filter(Boolean).join(" · ");
  }

  function perform(job) {
    if (!online || busy) return;
    feedback("review-status", "");
    return run(async () => {
      try { await job(); }
      catch (error) {
        if (["item_unavailable", "proposal_unavailable"].includes(error)) clear();
        throw error;
      }
    }, "review-status");
  }

  async function list(position = null, notice = "") {
    const ticket = ++generation;
    closeDetail();
    $("review-list").replaceChildren();
    $("review-first").hidden = $("review-next").hidden = true;
    $("review-guide").textContent = guides[state.value];
    $("review-count").textContent = "";
    const query = search.value.trim();
    if (Array.from(query).length > 120) {
      feedback("review-status", "请输入不超过 120 个字符的关键词。", "bad");
      return;
    }
    feedback("review-status", notice, "good");
    const page = await invoke({op:"review", state:state.value, search:query, cursor:position});
    if (ticket !== generation) return;
    cursor = position;
    next = page.next_cursor;
    $("review-first").hidden = !cursor;
    $("review-next").hidden = !next;
    $("review-count").textContent = page.total ? "共 " + page.total + " 条" :
      query ? "没有匹配的记录。请尝试其他关键词。" : "这里还没有记录。";
    const buttons = page.items.map(row => {
      const button = document.createElement("button");
      button.type = "button";
      button.setAttribute("data-service", "");
      button.append(content("span", summary(row)), content("strong", row.text + (row.clipped ? "…" : "")));
      button.onclick = () => perform(() => open(row.id));
      return button;
    });
    $("review-list").replaceChildren(...buttons);
    if (position || notice) $("review-count").focus();
  }

  function passage(row, label) {
    const block = document.createElement("div");
    block.className = "passage";
    block.append(content("h3", label));
    const text = content("p", row.text);
    if (Number.isInteger(row.start) && Number.isInteger(row.end)) {
      const chars = Array.from(row.text);
      text.replaceChildren(chars.slice(0, row.start).join(""),
        content("mark", chars.slice(row.start, row.end).join("")), chars.slice(row.end).join(""));
    }
    block.append(text);
    return block;
  }

  const sourceLabel = row => [roles[row.role], row.entry, localTime(row.occurred_at)].filter(Boolean).join(" · ");

  async function open(id) {
    const ticket = ++generation;
    const row = await invoke({op:"inspect", id});
    if (ticket !== generation) return;
    closeDetail();
    item = row;
    $("review-list").replaceChildren();
    $("review-browser").hidden = true;
    $("review-detail").hidden = false;
    const body = $("review-reading");
    body.append(passage(row, summary(row)));
    if (row.valid_at) body.append(content("p", "生效时间 " + localTime(row.valid_at) +
      (row.expires_at ? "　到期时间 " + localTime(row.expires_at) : ""), "lead"));
    if (row.target) body.append(passage(row.target, "原版本"));
    for (const source of row.sources || []) body.append(passage(source, "引文与上下文　" + sourceLabel(source)));
    const evidence = row.state === "evidence";
    $("review-decision").hidden = row.state !== "pending";
    $("revise").hidden = !evidence && !(row.kind === "fact" && row.state === "current");
    $("quote-fields").hidden = !evidence;
    $("revision-type").hidden = evidence;
    $("withdraw-preview").hidden = !evidence;
    $("revise-action").value = "change";
    if (!$("revise").hidden) {
      fact.value = encoder.encode(row.text).length <= 4096 ? row.text : "";
      initial = fact.value;
      guide();
      if (evidence) previewQuote();
    }
    body.focus();
    for (const block of body.querySelectorAll(".passage p")) {
      if (block.scrollHeight <= block.clientHeight) continue;
      block.tabIndex = 0;
      const quote = block.querySelector("mark");
      if (quote) {
        block.scrollTop = quote.getBoundingClientRect().top - block.getBoundingClientRect().top - block.clientHeight / 3;
      }
    }
  }

  function guide() {
    $("revision-guide").textContent = (item.state === "evidence" ?
      "提取原话中的一条事实，不修改原话。" : $("revise-action").value === "correct" ?
      "更正会沿用原版本的生效时间。" : "新事实从本次变更起生效，原版本保留在历史中。") +
      "确认后生效，最多 4096 字节。";
  }

  function matchQuote(original, candidate) {
    // Textareas normalize CRLF to LF. The core computes the final Unicode range.
    if (candidate.includes("\n") && !candidate.includes("\r")) {
      original = original.replace(/\r\n/g, "\n");
    }
    const start = original.indexOf(candidate);
    if (start < 0) return "quote_not_found";
    return original.indexOf(candidate, start + 1) < 0 ? "" : "quote_ambiguous";
  }

  // Keep the exact selected newline characters until the textarea is edited.
  const literalQuote = () => selectedQuote || quote.value;

  function previewQuote() {
    const status = $("quote-status");
    const literal = literalQuote(), text = literal || fact.value.trim();
    let error = "", warn = false;
    let hint = "留空时，会按事实内容在原话中查找唯一匹配的原句。";
    if (literal && (!literal.trim() || encoder.encode(literal).length > 4096 || /[\uD800-\uDFFF]/u.test(literal))) {
      error = "invalid_quote";
    } else if (text) {
      const mismatch = matchQuote(item.text, text);
      if (!mismatch) hint = literal ? "将引用这段原文，事实内容可另行改写。" : "已按事实内容定位到唯一原句。";
      else if (literal) error = mismatch;
      else if (encoder.encode(item.text).length > 4096) error = "quote_required";
      else {
        warn = true;
        hint = "未匹配到唯一原句，将引用整条原话。日后更正可能影响同条中其他内容的召回。";
      }
    }
    status.className = "lead" + (error ? " bad" : warn ? " warn" : "");
    status.textContent = error ? message(error) : hint;
    $("revise-submit").textContent = warn ? "引用整条并提交待确认" : "提交待确认";
    return !error;
  }

  fact.oninput = () => {
    factEdited = true;
    mark();
    if (item?.state === "evidence") previewQuote();
  };
  function updateFact() {
    if (!factEdited) {
      const value = literalQuote() || item.text;
      fact.value = encoder.encode(value).length <= 4096 ? value : "";
    }
    previewQuote();
    mark();
  }
  quote.oninput = () => {
    selectedQuote = "";
    updateFact();
  };
  // Keep the original selection when focus would otherwise move to the button.
  $("use-selection").onmousedown = event => event.preventDefault();
  $("use-selection").onclick = () => {
    if (item?.state !== "evidence") return;
    const selection = window.getSelection();
    const range = selection?.rangeCount === 1 && selection.getRangeAt(0);
    const source = $("review-reading").querySelector(".passage p");
    if (!range || range.collapsed || !source.contains(range.commonAncestorContainer)) {
      $("quote-status").textContent = "请先在上方原话中选取一段文字，或直接粘贴引文。";
      return;
    }
    selectedQuote = range.toString();
    quote.value = selectedQuote;
    updateFact();
    quote.focus();
  };

  $("review-filter").onsubmit = event => {
    event.preventDefault();
    return perform(() => list());
  };
  state.onchange = $("review-first").onclick = () => perform(() => list());
  search.oninput = () => {
    cursor = next = null;
    $("review-first").hidden = $("review-next").hidden = true;
  };
  $("review-next").onclick = () => perform(() => list(next));
  $("review-resume").onclick = () => perform(resume);
  $("review-back").onclick = () => {
    const back = () => perform(() => list(cursor));
    if (!dirty()) return back();
    confirmDiscard("返回列表会放弃这条未提交的修订。", "放弃修订", back);
  };
  $("revise-action").onchange = () => { guide(); mark(); };

  $("revise").onsubmit = event => {
    event.preventDefault();
    if (!item || $("revise").hidden) return;
    const text = fact.value.trim();
    const action = item.state === "evidence" ? "assert" : $("revise-action").value;
    const literal = action === "assert" ? literalQuote() : "";
    if (action === "assert" && !previewQuote()) {
      quote.focus();
      return;
    }
    return perform(async () => {
      if (!text || encoder.encode(text).length > 4096) throw "invalid_text";
      const ticket = generation;
      const proposal = await invoke({op:"revise", id:item.id, text, action, ...(literal && {quote:literal})});
      if (ticket !== generation) return;
      if (proposal.state !== "pending") {
        await list(null, proposal.state === "current" ? "该事实已生效。" :
          proposal.state === "historical" ? "该事实已归入历史版本。" : "该提案已被拒绝。");
        return;
      }
      await open(proposal.id);
    });
  };

  function decide(accept) {
    if (item?.state !== "pending") return;
    return perform(async () => {
      const ticket = generation;
      await invoke({op:"decide", id:item.id, accept});
      if (ticket === generation) await list(null, accept ? "已采纳提案。" : "已拒绝提案。");
    });
  }
  $("review-accept").onclick = () => decide(true);
  $("review-reject").onclick = () => decide(false);

  $("withdraw-preview").onclick = () => {
    if (item?.state !== "evidence") return;
    $("withdraw-draft").hidden = !dirty();
    $("revise").hidden = true;
    $("withdraw-confirm").hidden = false;
    $("withdraw-turn").hidden = !item.partner;
    if (item.partner) $("partner-reading").replaceChildren(passage(item.partner, sourceLabel(item.partner)));
    $("withdraw-partner").checked = false;
    $("withdraw-partner").onchange();
    $("withdraw-heading").focus();
  };
  $("withdraw-partner").onchange = () => {
    $("withdraw-submit").textContent = $("withdraw-partner").checked ? "确认撤回整轮" : "确认撤回这一条";
  };
  $("withdraw-cancel").onclick = () => {
    $("withdraw-confirm").hidden = true;
    $("partner-reading").replaceChildren();
    $("revise").hidden = false;
    $("withdraw-preview").focus();
  };
  $("withdraw-submit").onclick = () => {
    if (item?.state !== "evidence" || $("withdraw-confirm").hidden) return;
    const partner = item.partner && $("withdraw-partner").checked ? item.partner.id : null;
    return perform(async () => {
      const ticket = generation;
      const result = await invoke({op:"withdraw", id:item.id, partner});
      if (ticket === generation) await list(null, result.hidden === 2 ? "已撤回整轮问答。" : "已撤回这一条原话。");
    });
  };
  return {list, pause, resume, dirty, idle:() => !item && !cursor && !search.value};
}
