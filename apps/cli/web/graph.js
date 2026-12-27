"use strict";

const memoryGraph = (() => {
  const SVG_NS = "http://www.w3.org/2000/svg";
  const relationLabels = {
    cite: "直接引文",
    basis: "参与背景",
    revise: "演变修订",
    depend: "事实依赖",
    merge: "梦境融合",
    topic: "所属主题"
  };
  const actionLabels = {
    assert: "记录",
    correct: "更正",
    change: "变更",
    dispute: "争议",
    retract: "撤销",
    close: "结束"
  };
  const actionDetailLabels = {
    assert: "记录",
    correct: "更正",
    change: "发生变化",
    dispute: "存在争议",
    retract: "撤销",
    close: "结束"
  };
  const stateLabels = {
    current: "当前生效",
    historical: "历史版本",
    pending: "待确认",
    rejected: "已拒绝"
  };
  const chainLaneNames = ["主题枢纽", "原始原话", "基础沉淀", "演变与依赖", "高阶融合", "延伸关联"];

  let raw = null;
  let readCheckpoint;
  let activeRequest, requestedAt;
  let layoutMode = "chain"; // "chain" | "constellation"
  let showEvidence = true;
  let showTopics = false;
  let showBasis = true;
  let filterText = "";
  let filterTimer = null;
  let selectedId = null;
  let hoveredId = null;
  let pendingFocusId = null;
  let egoFocusId = null; // raw_id when querying focused ego-graph from backend

  let visNodes = [];
  let visEdges = [];
  let nodeMap = new Map();
  let positions = new Map();
  let nodeElements = new Map();
  let edgeElements = [];

  let view = { x: 40, y: 40, k: 1 };
  let dragState = null;

  function svgEl(tag, attrs = {}) {
    const el = document.createElementNS(SVG_NS, tag);
    for (const [key, val] of Object.entries(attrs)) {
      if (val != null) el.setAttribute(key, String(val));
    }
    return el;
  }

  function clipVisual(text, maxUnits) {
    let units = 0;
    let out = "";
    for (const ch of text) {
      const w = ch.charCodeAt(0) > 255 ? 2 : 1;
      if (units + w > maxUnits) return out + "…";
      out += ch;
      units += w;
    }
    return out;
  }

  function nodeDims(n) {
    if (n.type === "topic") return layoutMode === "chain" ? { w: 176, h: 44 } : { w: 148, h: 40 };
    return layoutMode === "chain" ? { w: 244, h: 62 } : { w: 204, h: 54 };
  }

  function edgeLabel(e) {
    if (e.relation === "revise" && e.action && actionLabels[e.action]) {
      return actionLabels[e.action];
    }
    return relationLabels[e.relation] || e.relation;
  }

  function nodeBadgeText(n) {
    if (n.type === "topic") return "主题 · " + n.count + " 条";
    if (n.type === "evidence") return "原话 · " + entryName(n.entry);
    return (kinds[n.kind] || n.kind) + " · " + (stateLabels[n.state] || n.state);
  }

  function nodeTypeClass(n) {
    if (n.type === "topic") return "g-kind-topic";
    if (n.type === "evidence") return "g-kind-evidence";
    if (n.kind === "fact") return "g-kind-fact";
    if (n.kind === "active" || n.kind === "care") return "g-kind-action";
    if (n.kind === "insight" || n.kind === "experience") return "g-kind-insight";
    if (n.kind === "user" || n.kind === "soul") return "g-kind-profile";
    return "g-kind-episode";
  }

  function edgePath(sx, sy, tx, ty, relation) {
    const dx = tx - sx;
    const dy = ty - sy;
    if (layoutMode === "chain") {
      if (dx >= 24) {
        const c = Math.max(48, dx * 0.48);
        return `M ${sx} ${sy} C ${sx + c} ${sy}, ${tx - c} ${ty}, ${tx} ${ty}`;
      }
      // Same-column or backward edge: arc cleanly around
      const arc = Math.max(54, Math.abs(dy) * 0.32 + 40);
      return `M ${sx} ${sy} C ${sx + arc} ${sy}, ${tx + arc} ${ty}, ${tx} ${ty}`;
    }
    const dist = Math.hypot(dx, dy) || 1;
    const bend = relation === "basis" ? 0.16 : 0.1;
    const mx = (sx + tx) / 2 - dy * bend;
    const my = (sy + ty) / 2 + dx * bend;
    return `M ${sx} ${sy} Q ${mx} ${my}, ${tx} ${ty}`;
  }

  function edgeEndpoints(e) {
    const srcPos = positions.get(e.source);
    const dstPos = positions.get(e.target);
    const srcNode = nodeMap.get(e.source);
    const dstNode = nodeMap.get(e.target);
    if (!srcPos || !dstPos || !srcNode || !dstNode) return null;
    const sd = nodeDims(srcNode);
    const dd = nodeDims(dstNode);
    if (layoutMode === "chain") {
      if (dstPos.x >= srcPos.x + sd.w * 0.4) {
        return { sx: srcPos.x + sd.w / 2, sy: srcPos.y, tx: dstPos.x - dd.w / 2 - 4, ty: dstPos.y };
      }
      return { sx: srcPos.x + sd.w / 2, sy: srcPos.y, tx: dstPos.x + dd.w / 2 + 4, ty: dstPos.y };
    }
    const dx = dstPos.x - srcPos.x;
    const dy = dstPos.y - srcPos.y;
    const dist = Math.hypot(dx, dy) || 1;
    const ux = dx / dist;
    const uy = dy / dist;
    const sInset = Math.min(sd.w / 2 / (Math.abs(ux) || 0.001), sd.h / 2 / (Math.abs(uy) || 0.001));
    const dInset = Math.min(dd.w / 2 / (Math.abs(ux) || 0.001), dd.h / 2 / (Math.abs(uy) || 0.001));
    return {
      sx: srcPos.x + ux * Math.min(sInset, dist * 0.45),
      sy: srcPos.y + uy * Math.min(sInset, dist * 0.45),
      tx: dstPos.x - ux * Math.min(dInset + 5, dist * 0.45),
      ty: dstPos.y - uy * Math.min(dInset + 5, dist * 0.45)
    };
  }

  function computeVisibleGraph() {
    if (!raw) {
      visNodes = [];
      visEdges = [];
      nodeMap = new Map();
      return;
    }
    const allowedNodes = new Set();
    const keptNodes = [];
    for (const n of raw.nodes) {
      if (n.type === "evidence" && !showEvidence) continue;
      if (n.type === "topic" && !showTopics) continue;
      allowedNodes.add(n.id);
      keptNodes.push(n);
    }
    const keptEdges = [];
    const connected = new Set();
    for (const e of raw.edges) {
      if (e.relation === "basis" && !showBasis) continue;
      if (!allowedNodes.has(e.source) || !allowedNodes.has(e.target)) continue;
      keptEdges.push(e);
      connected.add(e.source);
      connected.add(e.target);
    }
    // A focused original may not have been used by any memory yet.
    visNodes = keptNodes.filter(n => n.type !== "evidence" || n.id === raw.focus || connected.has(n.id));
    const finalIds = new Set(visNodes.map(n => n.id));
    visEdges = keptEdges.filter(e => finalIds.has(e.source) && finalIds.has(e.target));
    nodeMap = new Map(visNodes.map(n => [n.id, n]));
    if (selectedId && !nodeMap.has(selectedId)) selectedId = null;
    if (hoveredId && !nodeMap.has(hoveredId)) hoveredId = null;
  }

  function layoutChain() {
    const layers = new Map();
    const baseEvidenceLayer = showTopics ? 1 : 0;
    const baseMemoryLayer = showTopics ? (showEvidence ? 2 : 1) : (showEvidence ? 1 : 0);

    for (const n of visNodes) {
      if (n.type === "topic") layers.set(n.id, 0);
      else if (n.type === "evidence") layers.set(n.id, baseEvidenceLayer);
      else layers.set(n.id, baseMemoryLayer);
    }

    const provenanceEdges = visEdges.filter(e => e.relation === "revise" || e.relation === "depend" || e.relation === "merge");
    for (let pass = 0; pass < 6; pass++) {
      let changed = false;
      for (const e of provenanceEdges) {
        const sl = layers.get(e.source);
        const tl = layers.get(e.target);
        if (sl != null && tl != null && tl <= sl && sl + 1 <= baseMemoryLayer + 4) {
          layers.set(e.target, sl + 1);
          changed = true;
        }
      }
      if (!changed) break;
    }

    const columns = new Map();
    for (const n of visNodes) {
      const col = layers.get(n.id) ?? 0;
      if (!columns.has(col)) columns.set(col, []);
      columns.get(col).push(n);
    }
    const sortedCols = [...columns.keys()].sort((a, b) => a - b);

    // Build undirected adjacency for barycenter ordering
    const incoming = new Map();
    const outgoing = new Map();
    for (const e of visEdges) {
      if (!incoming.has(e.target)) incoming.set(e.target, []);
      incoming.get(e.target).push(e.source);
      if (!outgoing.has(e.source)) outgoing.set(e.source, []);
      outgoing.get(e.source).push(e.target);
    }

    // Initial order: most recent / highest degree first
    for (const col of sortedCols) {
      columns.get(col).sort((a, b) => {
        const ta = a.decided_at || a.created_at || a.occurred_at || "";
        const tb = b.decided_at || b.created_at || b.occurred_at || "";
        if (ta !== tb) return tb.localeCompare(ta);
        return (b.count || 0) - (a.count || 0);
      });
    }

    const yIndex = new Map();
    const recordRanks = () => {
      for (const col of sortedCols) {
        const list = columns.get(col);
        list.forEach((n, idx) => yIndex.set(n.id, idx));
      }
    };
    recordRanks();

    const barySort = (col, neighborMap) => {
      const list = columns.get(col);
      list.sort((a, b) => {
        const na = (neighborMap.get(a.id) || []).map(id => yIndex.get(id)).filter(v => v != null);
        const nb = (neighborMap.get(b.id) || []).map(id => yIndex.get(id)).filter(v => v != null);
        const va = na.length ? na.reduce((s, v) => s + v, 0) / na.length : yIndex.get(a.id);
        const vb = nb.length ? nb.reduce((s, v) => s + v, 0) / nb.length : yIndex.get(b.id);
        return va - vb;
      });
      recordRanks();
    };

    for (let iter = 0; iter < 3; iter++) {
      for (let i = 1; i < sortedCols.length; i++) barySort(sortedCols[i], incoming);
      for (let i = sortedCols.length - 2; i >= 0; i--) barySort(sortedCols[i], outgoing);
    }

    positions = new Map();
    const colStep = 318;
    const rowStep = 76;
    const laneHeaders = [];
    const maxRows = Math.max(1, ...sortedCols.map(c => columns.get(c).length));
    const totalHeight = maxRows * rowStep;

    sortedCols.forEach((col, ci) => {
      const list = columns.get(col);
      const x = ci * colStep + 148;
      const colHeight = list.length * rowStep;
      const offsetY = (totalHeight - colHeight) / 2;
      list.forEach((n, idx) => {
        positions.set(n.id, { x, y: 68 + offsetY + idx * rowStep });
      });
      let title;
      if (showTopics && col === 0) title = "主题枢纽";
      else if (showEvidence && col === baseEvidenceLayer) title = "原始原话";
      else {
        const depth = col - baseMemoryLayer;
        title = depth === 0 ? "基础沉淀" : depth === 1 ? "演变与依赖" : depth === 2 ? "高阶融合" : chainLaneNames[Math.min(depth + 2, chainLaneNames.length - 1)];
      }
      laneHeaders.push({ x, label: title + " (" + list.length + ")" });
    });
    return laneHeaders;
  }

  function layoutConstellation() {
    positions = new Map();
    const count = visNodes.length;
    if (!count) return [];
    const sim = visNodes.map((n, i) => {
      const angle = i * 2.399963229728653; // golden angle
      const radius = n.type === "topic" ? 160 + (i % 5) * 42 : 110 + Math.sqrt(i + 1) * 115;
      const d = nodeDims(n);
      return {
        id: n.id, node: n, w: d.w, h: d.h,
        x: Math.cos(angle) * radius * 1.35,
        y: Math.sin(angle) * radius * 0.9,
        vx: 0, vy: 0
      };
    });
    const byId = new Map(sim.map(s => [s.id, s]));
    const links = visEdges.map(e => ({ s: byId.get(e.source), t: byId.get(e.target), rel: e.relation })).filter(l => l.s && l.t);

    for (let step = 0; step < 150; step++) {
      const alpha = 1 - step / 160;
      for (let i = 0; i < sim.length; i++) {
        const a = sim[i];
        for (let j = i + 1; j < sim.length; j++) {
          const b = sim[j];
          let dx = b.x - a.x;
          let dy = b.y - a.y;
          if (Math.abs(dx) < 0.1 && Math.abs(dy) < 0.1) { dx = 1; dy = 0.5; }
          const dist = Math.hypot(dx, dy);
          const force = 9500 / (dist * dist + 240);
          const fx = (dx / dist) * force;
          const fy = (dy / dist) * force;
          a.vx -= fx; a.vy -= fy;
          b.vx += fx; b.vy += fy;
        }
      }
      for (const link of links) {
        const dx = link.t.x - link.s.x;
        const dy = link.t.y - link.s.y;
        const dist = Math.hypot(dx, dy) || 1;
        const targetLen = link.rel === "topic" ? 250 : link.rel === "basis" ? 285 : 265;
        const k = link.rel === "topic" ? 0.04 : link.rel === "basis" ? 0.022 : 0.055;
        const force = (dist - targetLen) * k;
        const fx = (dx / dist) * force;
        const fy = (dy / dist) * force;
        link.s.vx += fx; link.s.vy += fy;
        link.t.vx -= fx; link.t.vy -= fy;
      }
      for (const p of sim) {
        p.vx -= p.x * 0.004;
        p.vy -= p.y * 0.009;
        p.vx *= 0.76;
        p.vy *= 0.76;
        p.x += p.vx * alpha;
        p.y += p.vy * alpha;
      }
    }

    // Exact AABB rectangular collision separation — guarantees zero overlapping cards
    const padX = 24;
    const padY = 18;
    for (let pass = 0; pass < 45; pass++) {
      let moved = false;
      for (let i = 0; i < sim.length; i++) {
        const a = sim[i];
        for (let j = i + 1; j < sim.length; j++) {
          const b = sim[j];
          const needX = (a.w + b.w) / 2 + padX;
          const needY = (a.h + b.h) / 2 + padY;
          const dx = b.x - a.x;
          const dy = b.y - a.y;
          const overlapX = needX - Math.abs(dx);
          const overlapY = needY - Math.abs(dy);
          if (overlapX > 0 && overlapY > 0) {
            moved = true;
            if (overlapX < overlapY * 1.45) {
              const push = (overlapX / 2 + 0.5) * (dx >= 0 ? 1 : -1);
              a.x -= push;
              b.x += push;
            } else {
              const push = (overlapY / 2 + 0.5) * (dy >= 0 ? 1 : -1);
              a.y -= push;
              b.y += push;
            }
          }
        }
      }
      if (!moved) break;
    }

    for (const p of sim) positions.set(p.id, { x: p.x, y: p.y });
    return [];
  }

  function computeChain(anchorId) {
    const chainNodes = new Set([anchorId]);
    const chainEdges = new Set();
    const outMap = new Map();
    const inMap = new Map();
    visEdges.forEach((e, idx) => {
      if (!outMap.has(e.source)) outMap.set(e.source, []);
      outMap.get(e.source).push({ next: e.target, idx });
      if (!inMap.has(e.target)) inMap.set(e.target, []);
      inMap.get(e.target).push({ next: e.source, idx });
    });
    // BFS upstream (sources, prior versions, merge parents, topics)
    const upQueue = [anchorId];
    const upSeen = new Set([anchorId]);
    while (upQueue.length) {
      const curr = upQueue.shift();
      for (const step of inMap.get(curr) || []) {
        chainEdges.add(step.idx);
        chainNodes.add(step.next);
        if (!upSeen.has(step.next)) {
          upSeen.add(step.next);
          upQueue.push(step.next);
        }
      }
    }
    // BFS downstream (derived memories, revisions, dependencies, merges)
    const downQueue = [anchorId];
    const downSeen = new Set([anchorId]);
    while (downQueue.length) {
      const curr = downQueue.shift();
      for (const step of outMap.get(curr) || []) {
        chainEdges.add(step.idx);
        chainNodes.add(step.next);
        if (!downSeen.has(step.next)) {
          downSeen.add(step.next);
          downQueue.push(step.next);
        }
      }
    }
    return { chainNodes, chainEdges };
  }

  function applyHighlight() {
    const svg = lookup("graph-svg");
    if (!svg) return;
    const anchor = selectedId || hoveredId;
    const query = filterText.trim().toLowerCase();
    const searchMatches = query ? new Set(visNodes.filter(n =>
      (n.text || "").toLowerCase().includes(query) ||
      (n.label || "").toLowerCase().includes(query) ||
      (n.topic || "").toLowerCase().includes(query) ||
      (n.entry || "").toLowerCase().includes(query) ||
      (n.slot || "").toLowerCase().includes(query)
    ).map(n => n.id)) : null;

    let chainNodes = null;
    let chainEdges = null;
    if (anchor && nodeMap.has(anchor)) {
      const traced = computeChain(anchor);
      chainNodes = traced.chainNodes;
      chainEdges = traced.chainEdges;
    }

    const focusActive = Boolean(chainNodes || searchMatches);
    svg.classList.toggle("has-focus", focusActive);
    svg.classList.toggle("is-ego", Boolean(egoFocusId));

    for (const [id, el] of nodeElements) {
      const onChain = chainNodes ? chainNodes.has(id) : false;
      const matched = searchMatches ? searchMatches.has(id) : false;
      el.classList.toggle("is-selected", id === selectedId);
      el.classList.toggle("is-chain", onChain || matched);
      el.classList.toggle("is-match", matched);
    }

    edgeElements.forEach((item, idx) => {
      const onChain = chainEdges ? chainEdges.has(idx) : (
        searchMatches ? searchMatches.has(item.edge.source) && searchMatches.has(item.edge.target) : false
      );
      item.group.classList.toggle("is-chain", onChain);
    });
  }

  function updateTransform() {
    const world = lookup("graph-world");
    if (world) world.setAttribute("transform", `translate(${view.x.toFixed(1)}, ${view.y.toFixed(1)}) scale(${view.k.toFixed(3)})`);
    const pct = lookup("graph-zoom-pct");
    if (pct) pct.textContent = Math.round(view.k * 100) + "%";
  }

  function fitSubset(targetNodes, maxScale = 1.06, pad = 44) {
    const svg = lookup("graph-svg");
    if (!svg || !targetNodes.length) return;
    const rect = svg.getBoundingClientRect();
    const width = rect.width || 900;
    const height = rect.height || 580;
    let minX = Infinity, maxX = -Infinity, minY = Infinity, maxY = -Infinity;
    for (const n of targetNodes) {
      const p = positions.get(n.id);
      if (!p) continue;
      const d = nodeDims(n);
      minX = Math.min(minX, p.x - d.w / 2);
      maxX = Math.max(maxX, p.x + d.w / 2);
      minY = Math.min(minY, p.y - d.h / 2 - (layoutMode === "chain" && targetNodes.length === visNodes.length ? 34 : 0));
      maxY = Math.max(maxY, p.y + d.h / 2);
    }
    if (!Number.isFinite(minX)) return;
    const spanX = Math.max(160, maxX - minX);
    const spanY = Math.max(120, maxY - minY);
    const bottomReserve = 42;
    const k = Math.max(0.38, Math.min(maxScale, Math.min((width - pad * 2) / spanX, (height - pad - bottomReserve - 26) / spanY)));
    view = {
      k,
      x: (width - spanX * k) / 2 - minX * k,
      y: (height - bottomReserve - spanY * k) / 2 - minY * k
    };
    updateTransform();
  }

  function fitCanvas() {
    fitSubset(visNodes, 1.05, 40);
  }

  function frameChain(anchorId) {
    if (!anchorId || !nodeMap.has(anchorId)) {
      fitCanvas();
      return;
    }
    const { chainNodes } = computeChain(anchorId);
    const subset = [...chainNodes].map(id => nodeMap.get(id)).filter(Boolean);
    fitSubset(subset, 1.02, 50);
  }

  function selectNode(id, { frame = true } = {}) {
    selectedId = id && nodeMap.has(id) ? id : null;
    applyHighlight();
    renderInspector();
    if (frame) {
      requestAnimationFrame(() => {
        if (selectedId) frameChain(selectedId);
        else fitCanvas();
      });
    }
  }

  function updateEdgeGeometry(item) {
    const pts = edgeEndpoints(item.edge);
    if (!pts) return;
    const d = edgePath(pts.sx, pts.sy, pts.tx, pts.ty, item.edge.relation);
    item.path.setAttribute("d", d);
    if (item.labelGroup) {
      const mx = (pts.sx + pts.tx) / 2;
      const my = (pts.sy + pts.ty) / 2;
      item.labelGroup.setAttribute("transform", `translate(${mx.toFixed(1)}, ${my.toFixed(1)})`);
    }
  }

  function renderInspector() {
    const drawer = lookup("graph-inspector");
    if (!drawer) return;
    const n = selectedId ? nodeMap.get(selectedId) : null;
    if (!n) {
      drawer.hidden = true;
      return;
    }
    drawer.hidden = false;
    const body = lookup("graph-inspector-body");
    const frag = document.createDocumentFragment();

    const badges = node("div", null, "gi-badges");
    const kindBadge = node("span", n.type === "topic" ? "主题枢纽" : n.type === "evidence" ? "原始原话" : (kinds[n.kind] || n.kind),
      "gi-kind " + nodeTypeClass(n));
    badges.append(kindBadge);
    if (n.type === "memory") {
      const st = node("span", stateLabels[n.state] || n.state, n.current ? "live-state" : "prior-state");
      st.dataset.state = n.state;
      badges.append(st);
    }
    frag.append(badges);

    const text = node("p", n.type === "topic" ? `「${n.label}」主题当前包含 ${n.count} 条可见记忆。` : (n.text + (n.clipped ? "…" : "")), "gi-text");
    frag.append(text);

    const meta = node("dl", null, "gi-meta");
    const addMeta = (k, v) => { if (v) meta.append(node("dt", k), node("dd", v)); };
    if (n.type === "evidence") {
      addMeta("采集入口", entryName(n.entry));
      addMeta("说话角色", roles[n.role] || n.role);
      addMeta("所属会话", n.session + " / " + n.branch);
      addMeta("发生时间", date(n.occurred_at));
    } else if (n.type === "memory") {
      addMeta("所属主题", n.topic);
      addMeta("条目标识", n.slot);
      addMeta("操作", actionDetailLabels[n.action] || n.action);
      addMeta("生成时间", date(n.created_at));
      if (n.decided_at) addMeta("采纳时间", date(n.decided_at));
    }
    if (meta.childNodes.length) frag.append(meta);

    // Upstream & Downstream relations
    const upstream = visEdges.filter(e => e.target === n.id);
    const downstream = visEdges.filter(e => e.source === n.id);

    const renderChainList = (title, edgesList, pickKey) => {
      if (!edgesList.length) return;
      const box = node("div", null, "gi-group");
      box.append(node("h4", title + "（" + edgesList.length + "）"));
      for (const e of edgesList) {
        const other = nodeMap.get(e[pickKey]);
        if (!other) continue;
        const btn = node("button", null, "gi-rel-item");
        btn.type = "button";
        btn.append(
          node("span", edgeLabel(e), "gi-rel-tag g-edge-tag-" + e.relation),
          node("span", other.label, "gi-rel-label")
        );
        btn.addEventListener("click", () => selectNode(other.id));
        box.append(btn);
      }
      frag.append(box);
    };

    renderChainList("上游依据", upstream, "source");
    renderChainList("下游衍生", downstream, "target");

    const actions = node("div", null, "gi-actions");
    if (n.type === "memory") {
      const openBtn = node("button", "查看记忆详情", "gi-primary");
      openBtn.type = "button";
      openBtn.addEventListener("click", () => explorer.open({ resource: "memory_detail", id: n.raw_id }));
      actions.append(openBtn);
      const isFocusedHere = egoFocusId === n.raw_id;
      const focusBtn = node("button", isFocusedHere ? "返回全局" : "聚焦子图", "gi-secondary");
      focusBtn.type = "button";
      focusBtn.addEventListener("click", () => isFocusedHere ? clearEgoFocus() : focusEgo(n.id));
      actions.append(focusBtn);
      if (n.kind === "fact") {
        const verBtn = node("button", "历次版本", "gi-secondary");
        verBtn.type = "button";
        verBtn.addEventListener("click", () => explorer.open({ resource: "fact_versions", slot: n.slot }));
        actions.append(verBtn);
      }
    } else if (n.type === "evidence") {
      const openBtn = node("button", "查看原话全文", "gi-primary");
      openBtn.type = "button";
      openBtn.addEventListener("click", () => explorer.open({ resource: "evidence_detail", id: n.raw_id }));
      actions.append(openBtn);
      const isFocusedHere = egoFocusId === n.raw_id;
      const focusBtn = node("button", isFocusedHere ? "返回全局" : "聚焦子图", "gi-secondary");
      focusBtn.type = "button";
      focusBtn.addEventListener("click", () => isFocusedHere ? clearEgoFocus() : focusEgo(n.id));
      actions.append(focusBtn);
    } else if (n.type === "topic") {
      const openBtn = node("button", "按此主题筛选图谱", "gi-primary");
      openBtn.type = "button";
      openBtn.addEventListener("click", () => {
        egoFocusId = null;
        lookup("graph-topic").value = n.raw_id;
        load(true);
      });
      actions.append(openBtn);
    }
    frag.append(actions);
    body.replaceChildren(frag);
  }

  function renderSvg(refit = true) {
    const svg = lookup("graph-svg");
    const empty = lookup("graph-empty");
    if (!svg || !raw) return;
    computeVisibleGraph();
    lookup("graph-export").disabled = !visNodes.length;

    const stats = lookup("graph-stats");
    if (stats && raw) {
      const mCount = visNodes.filter(n => n.type === "memory").length;
      const eCount = visNodes.filter(n => n.type === "evidence").length;
      stats.textContent = `${mCount} 记忆 · ${eCount} 原话 · ${visEdges.length} 关联` +
        (raw.truncated ? "（仅展示部分关联）" : "");
    }

    if (!visNodes.length) {
      svg.replaceChildren();
      nodeElements = new Map();
      edgeElements = [];
      empty.hidden = false;
      renderInspector();
      return;
    }
    empty.hidden = true;

    const laneHeaders = layoutMode === "chain" ? layoutChain() : layoutConstellation();
    svg.replaceChildren();
    nodeElements = new Map();
    edgeElements = [];

    // Marker definitions for semantic directional arrows
    const defs = svgEl("defs");
    for (const [id, cls] of [
      ["arrow-cite", "g-arrow-cite"],
      ["arrow-basis", "g-arrow-basis"],
      ["arrow-revise", "g-arrow-revise"],
      ["arrow-depend", "g-arrow-depend"],
      ["arrow-merge", "g-arrow-merge"],
      ["arrow-topic", "g-arrow-topic"]
    ]) {
      const marker = svgEl("marker", {
        id, viewBox: "0 0 10 10", refX: "8.5", refY: "5",
        markerWidth: "6.5", markerHeight: "6.5", orient: "auto-start-reverse"
      });
      marker.append(svgEl("path", { d: "M 1 1.5 L 9 5 L 1 8.5 z", class: cls }));
      defs.append(marker);
    }
    svg.append(defs);

    const world = svgEl("g", { id: "graph-world" });

    // Subtle column lane headers in Chain-of-Thought mode
    if (laneHeaders.length) {
      const lanesGroup = svgEl("g", { class: "g-lanes" });
      for (const lane of laneHeaders) {
        const text = svgEl("text", { x: lane.x, y: 20, class: "g-lane-title", "text-anchor": "middle" });
        text.textContent = lane.label;
        lanesGroup.append(text);
      }
      world.append(lanesGroup);
    }

    const edgesLayer = svgEl("g", { class: "g-edges" });
    for (const e of visEdges) {
      const group = svgEl("g", { class: `g-edge g-edge-${e.relation}` });
      const path = svgEl("path", {
        class: "g-edge-path",
        "marker-end": `url(#arrow-${e.relation})`
      });
      group.append(path);

      // Edge label pill (visible when edge is highlighted on active chain)
      const labelText = edgeLabel(e);
      const labelGroup = svgEl("g", { class: "g-edge-label" });
      const pillW = Math.max(52, labelText.length * 13 + 18);
      labelGroup.append(
        svgEl("rect", { x: -pillW / 2, y: -11, width: pillW, height: 22, rx: 11 }),
        (() => {
          const t = svgEl("text", { x: 0, y: 4, "text-anchor": "middle" });
          t.textContent = labelText;
          return t;
        })()
      );
      group.append(labelGroup);
      edgesLayer.append(group);
      const item = { edge: e, group, path, labelGroup };
      updateEdgeGeometry(item);
      edgeElements.push(item);
    }
    world.append(edgesLayer);

    const nodesLayer = svgEl("g", { class: "g-nodes" });
    for (const n of visNodes) {
      const pos = positions.get(n.id);
      if (!pos) continue;
      const d = nodeDims(n);
      const cls = [
        "g-node",
        nodeTypeClass(n),
        n.type === "memory" && !n.current ? "g-state-" + n.state : ""
      ].filter(Boolean).join(" ");
      const g = svgEl("g", {
        class: cls,
        transform: `translate(${pos.x.toFixed(1)}, ${pos.y.toFixed(1)})`,
        tabindex: "0",
        role: "button",
        "aria-label": nodeBadgeText(n) + "：" + n.label
      });

      const rx = n.type === "topic" ? 22 : 11;
      g.append(svgEl("rect", { class: "g-card", x: -d.w / 2, y: -d.h / 2, width: d.w, height: d.h, rx }));

      if (n.type === "topic") {
        g.append(svgEl("circle", { class: "g-accent-dot", cx: -d.w / 2 + 18, cy: 0, r: 4 }));
        const title = svgEl("text", { class: "g-topic-label", x: -d.w / 2 + 30, y: 4.5 });
        title.textContent = clipVisual(n.label, 14) + " · " + n.count;
        g.append(title);
      } else {
        g.append(svgEl("rect", {
          class: "g-accent-bar",
          x: -d.w / 2 + 7, y: -d.h / 2 + 10, width: 3, height: d.h - 20, rx: 1.5
        }));
        const meta = svgEl("text", { class: "g-node-meta", x: -d.w / 2 + 18, y: -d.h / 2 + 20 });
        meta.textContent = clipVisual(nodeBadgeText(n), layoutMode === "chain" ? 26 : 21);
        const label = svgEl("text", { class: "g-node-label", x: -d.w / 2 + 18, y: -d.h / 2 + (d.h > 58 ? 42 : 38) });
        label.textContent = clipVisual(n.label, layoutMode === "chain" ? 26 : 20);
        g.append(meta, label);
        if (n.type === "memory") {
          g.append(svgEl("circle", {
            class: "g-status-dot " + (n.current ? "live" : n.state),
            cx: d.w / 2 - 13, cy: -d.h / 2 + 15, r: 3.5
          }));
        }
      }

      g.addEventListener("pointerenter", () => {
        if (dragState) return;
        hoveredId = n.id;
        applyHighlight();
      });
      g.addEventListener("pointerleave", () => {
        if (hoveredId === n.id) {
          hoveredId = null;
          applyHighlight();
        }
      });
      g.addEventListener("pointerdown", event => {
        if (event.button !== 0) return;
        event.stopPropagation();
        dragState = {
          kind: "node",
          id: n.id,
          startX: event.clientX,
          startY: event.clientY,
          origX: pos.x,
          origY: pos.y,
          moved: false
        };
        svg.setPointerCapture(event.pointerId);
      });
      g.addEventListener("keydown", event => {
        if (event.key === "Enter" || event.key === " ") {
          event.preventDefault();
          selectNode(selectedId === n.id ? null : n.id);
        }
      });
      g.addEventListener("dblclick", event => {
        event.stopPropagation();
        if (n.type === "memory" || n.type === "evidence") focusEgo(n.id);
      });

      nodesLayer.append(g);
      nodeElements.set(n.id, g);
    }
    world.append(nodesLayer);
    svg.append(world);

    if (pendingFocusId && nodeMap.has(pendingFocusId)) {
      const target = pendingFocusId;
      pendingFocusId = null;
      selectNode(target);
      return;
    }
    applyHighlight();
    renderInspector();
    if (refit) {
      requestAnimationFrame(() => {
        if (selectedId && nodeMap.has(selectedId)) frameChain(selectedId);
        else fitCanvas();
      });
    } else {
      updateTransform();
    }
  }

  function syncTopicOptions() {
    const select = lookup("graph-topic");
    if (!select || !raw) return;
    const current = select.value;
    const topicsPresent = raw.nodes.filter(n => n.type === "topic").map(n => n.raw_id);
    const keep = new Set(topicsPresent);
    if (current) keep.add(current);
    const existing = new Set(Array.from(select.options).map(o => o.value));
    for (const topic of keep) {
      if (!existing.has(topic)) select.add(new Option(topic, topic));
    }
  }

  function syncFocusUI() {
    const pill = lookup("graph-focus-pill");
    if (pill) pill.hidden = !egoFocusId;
    const stateSel = lookup("graph-state");
    const topicSel = lookup("graph-topic");
    if (stateSel) stateSel.disabled = Boolean(egoFocusId);
    if (topicSel) topicSel.disabled = Boolean(egoFocusId);
  }

  function focusEgo(nodeId) {
    if (!nodeId || !(nodeId.startsWith("m:") || nodeId.startsWith("e:"))) return;
    egoFocusId = nodeId.slice(2);
    pendingFocusId = nodeId;
    if (nodeId.startsWith("e:") && !showEvidence) {
      showEvidence = true;
      lookup("graph-toggle-evidence").setAttribute("aria-pressed", "true");
    }
    syncFocusUI();
    if (lookup("graph-view").hidden) {
      // Open the requested subgraph directly, without a speculative global query.
      discardGraph();
      return showView("graph");
    }
    return load(true);
  }

  function clearEgoFocus() {
    egoFocusId = null;
    pendingFocusId = null;
    selectedId = null;
    syncFocusUI();
    load(true);
  }

  async function exportSvg() {
    if (!raw || !visNodes.length || activeRequest || document.hidden || lookup("graph-view").hidden) return;
    // Verify the latest ledger checkpoint before making an independent copy.
    const page = raw;
    const button = lookup("graph-export");
    button.disabled = true;
    const current = await refresh();
    button.disabled = !raw || !visNodes.length || Boolean(activeRequest);
    if (!current || button.disabled || document.hidden || lookup("graph-view").hidden) return;
    if (raw !== page || page.checkpoint !== data.checkpoint) {
      lookup("graph-stats").textContent = "图谱已更新，请核对后重新导出。";
      return;
    }
    const svg = lookup("graph-svg");
    const world = lookup("graph-world");
    if (!svg || !world || !visNodes.length) return;
    let minX = Infinity, maxX = -Infinity, minY = Infinity, maxY = -Infinity;
    for (const n of visNodes) {
      const p = positions.get(n.id);
      if (!p) continue;
      const d = nodeDims(n);
      minX = Math.min(minX, p.x - d.w / 2);
      maxX = Math.max(maxX, p.x + d.w / 2);
      minY = Math.min(minY, p.y - d.h / 2 - (layoutMode === "chain" ? 36 : 0));
      maxY = Math.max(maxY, p.y + d.h / 2);
    }
    if (!Number.isFinite(minX)) return;
    const pad = 40;
    const w = Math.ceil(maxX - minX + pad * 2);
    const h = Math.ceil(maxY - minY + pad * 2);
    const cs = getComputedStyle(document.documentElement);
    const v = name => cs.getPropertyValue(name).trim();
    const clone = svg.cloneNode(true);
    clone.setAttribute("xmlns", SVG_NS);
    clone.setAttribute("width", String(w));
    clone.setAttribute("height", String(h));
    clone.setAttribute("viewBox", `${Math.floor(minX - pad)} ${Math.floor(minY - pad)} ${w} ${h}`);
    const cloneWorld = clone.querySelector("#graph-world");
    if (cloneWorld) cloneWorld.removeAttribute("transform");
    const bg = svgEl("rect", {
      x: Math.floor(minX - pad), y: Math.floor(minY - pad), width: w, height: h, fill: v("--bg-inset")
    });
    clone.insertBefore(bg, clone.firstChild);
    const styleEl = svgEl("style");
    styleEl.textContent = [
      `text { font-family: ${v("--font-sans")}; }`,
      `.g-lane-title { fill: ${v("--ink-secondary")}; font-size: 13px; font-weight: 600; font-family: ${v("--font-mono")}; }`,
      `.g-card { fill: ${v("--bg-surface")}; stroke: ${v("--border-strong")}; stroke-width: 1; }`,
      `.g-node.is-selected .g-card { stroke: ${v("--accent")}; stroke-width: 2; fill: ${v("--bg-elevated")}; }`,
      `.g-state-historical .g-card { stroke-dasharray: 4 3; }`,
      `.g-kind-topic .g-card { fill: ${v("--bg-elevated")}; }`,
      `.g-kind-topic .g-accent-dot { fill: ${v("--ink-secondary")}; }`,
      `.g-kind-evidence .g-accent-bar { fill: ${v("--graph-slate")}; }`,
      `.g-kind-fact .g-accent-bar { fill: ${v("--accent")}; }`,
      `.g-kind-episode .g-accent-bar { fill: ${v("--graph-cyan")}; }`,
      `.g-kind-profile .g-accent-bar { fill: ${v("--graph-indigo")}; }`,
      `.g-kind-action .g-accent-bar { fill: ${v("--amber")}; }`,
      `.g-kind-insight .g-accent-bar { fill: ${v("--graph-teal")}; }`,
      `.g-node-meta { fill: ${v("--ink-muted")}; font-size: 11px; font-weight: 550; }`,
      `.g-node-label, .g-topic-label { fill: ${v("--ink")}; font-size: 12.5px; font-weight: 560; }`,
      `.g-status-dot.live { fill: ${v("--accent")}; }`,
      `.g-status-dot.pending { fill: ${v("--amber")}; }`,
      `.g-status-dot.historical { fill: ${v("--ink-muted")}; }`,
      `.g-status-dot.rejected { fill: ${v("--danger")}; }`,
      `.g-edge-path { fill: none; stroke-width: 1.5; stroke-linecap: round; opacity: 0.62; }`,
      `.g-edge-cite .g-edge-path { stroke: ${v("--accent")}; }`,
      `.g-edge-basis .g-edge-path { stroke: ${v("--graph-slate")}; stroke-dasharray: 4 4; opacity: 0.4; }`,
      `.g-edge-revise .g-edge-path { stroke: ${v("--graph-cyan")}; stroke-width: 1.9; opacity: 0.85; }`,
      `.g-edge-depend .g-edge-path { stroke: ${v("--amber")}; stroke-width: 1.8; opacity: 0.8; }`,
      `.g-edge-merge .g-edge-path { stroke: ${v("--graph-teal")}; stroke-width: 1.9; opacity: 0.85; }`,
      `.g-edge-topic .g-edge-path { stroke: ${v("--ink-muted")}; stroke-dasharray: 2 4; opacity: 0.35; }`,
      `.g-arrow-cite { fill: ${v("--accent")}; } .g-arrow-basis { fill: ${v("--graph-slate")}; }`,
      `.g-arrow-revise { fill: ${v("--graph-cyan")}; } .g-arrow-depend { fill: ${v("--amber")}; }`,
      `.g-arrow-merge { fill: ${v("--graph-teal")}; } .g-arrow-topic { fill: ${v("--ink-muted")}; }`,
      `.g-edge-label { opacity: 0; } .g-edge.is-chain .g-edge-label { opacity: 1; }`,
      `.g-edge.is-chain .g-edge-path { opacity: 1; stroke-width: 2.4; }`,
      `.g-edge-label rect { fill: ${v("--bg-surface")}; stroke: ${v("--border-strong")}; stroke-width: 1; }`,
      `.g-edge-label text { fill: ${v("--ink")}; font-size: 11.5px; font-weight: 600; }`,
      `.has-focus .g-node:not(.is-chain):not(.is-selected) { opacity: 0.17; }`,
      `.has-focus .g-edge:not(.is-chain) .g-edge-path { opacity: 0.08; }`
    ].join("\n");
    clone.insertBefore(styleEl, clone.firstChild);
    const xml = '<?xml version="1.0" encoding="UTF-8"?>\n' + new XMLSerializer().serializeToString(clone);
    const blob = new Blob([xml], { type: "image/svg+xml;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const stamp = new Date().toISOString().slice(0, 10);
    const link = document.createElement("a");
    link.href = url;
    link.download = `evernook-memory-graph-${stamp}.svg`;
    document.body.append(link);
    link.click();
    link.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  function discardGraph() {
    activeRequest?.abort();
    activeRequest = undefined;
    raw = null;
    readCheckpoint = undefined;
    hoveredId = null;
    dragState = null;
    clearTimeout(filterTimer);
    computeVisibleGraph();
    positions.clear();
    nodeElements.clear();
    edgeElements = [];
    lookup("graph-export").disabled = true;
    lookup("graph-svg").replaceChildren();
    lookup("graph-inspector").hidden = true;
    lookup("graph-inspector-body").replaceChildren();
    lookup("graph-empty").hidden = true;
    lookup("graph-stats").textContent = "";
  }

  async function load(force = false, overviewCheckpoint = data?.checkpoint) {
    if (!force && activeRequest && requestedAt === overviewCheckpoint) return;
    if (!force && overviewCheckpoint && readCheckpoint === overviewCheckpoint) return;
    const firstLoad = raw === null;
    if (activeRequest || raw) discardGraph();
    if (lookup("graph-view").hidden || document.hidden || !data) return;
    const controller = new AbortController();
    activeRequest = controller;
    requestedAt = overviewCheckpoint;
    lookup("graph-stats").textContent = "正在读取图谱…";
    syncFocusUI();

    const args = { resource: "graph", limit: 80 };
    if (egoFocusId) {
      args.focus_id = egoFocusId;
    } else {
      const stateVal = lookup("graph-state").value;
      if (stateVal) args.state = stateVal;
      const topicVal = lookup("graph-topic").value;
      if (topicVal) args.topic = topicVal;
    }

    try {
      const response = await fetch("/query", {
        method: "POST",
        cache: "no-store",
        headers: { "Content-Type": "application/json", Authorization: "Bearer " + (access || "") },
        body: JSON.stringify(args),
        signal: AbortSignal.any([controller.signal, AbortSignal.timeout(10000)])
      });
      if (controller !== activeRequest) return;
      if (egoFocusId && response.status === 400) {
        readCheckpoint = overviewCheckpoint;
        lookup("graph-stats").textContent = "无法读取此节点，请返回全局。";
        return;
      }
      if (!response.ok) throw new Error("unavailable");
      const payload = await response.json();
      if (controller !== activeRequest) return;
      readCheckpoint = payload.checkpoint;
      raw = payload;
      syncTopicOptions();
      renderSvg(firstLoad || force || Boolean(pendingFocusId));
    } catch {
      if (controller === activeRequest) {
        discardGraph();
        lookup("graph-stats").textContent = "图谱暂时无法读取，稍后自动重试。";
      }
    } finally {
      if (activeRequest === controller) activeRequest = undefined;
    }
  }

  function openNode(nodeId) {
    if (!raw || readCheckpoint !== data?.checkpoint || !nodeMap.has(nodeId)) return focusEgo(nodeId);
    showView("graph");
    selectNode(nodeId);
  }

  function clear() {
    discardGraph();
    selectedId = null;
    pendingFocusId = null;
    egoFocusId = null;
    syncFocusUI();
  }

  // Wire up interactive canvas controls & toolbar
  function init() {
    const svg = lookup("graph-svg");
    if (!svg) return;

    svg.addEventListener("pointerdown", event => {
      if (event.button !== 0) return;
      dragState = {
        kind: "pan",
        startX: event.clientX,
        startY: event.clientY,
        origX: view.x,
        origY: view.y,
        moved: false
      };
      svg.classList.add("is-panning");
      svg.setPointerCapture(event.pointerId);
    });

    svg.addEventListener("pointermove", event => {
      if (!dragState) return;
      const dx = event.clientX - dragState.startX;
      const dy = event.clientY - dragState.startY;
      if (Math.hypot(dx, dy) > 4) dragState.moved = true;
      if (dragState.kind === "pan") {
        view.x = dragState.origX + dx;
        view.y = dragState.origY + dy;
        updateTransform();
      } else if (dragState.kind === "node") {
        const pos = positions.get(dragState.id);
        if (!pos) return;
        pos.x = dragState.origX + dx / view.k;
        pos.y = dragState.origY + dy / view.k;
        const el = nodeElements.get(dragState.id);
        if (el) el.setAttribute("transform", `translate(${pos.x.toFixed(1)}, ${pos.y.toFixed(1)})`);
        for (const item of edgeElements) {
          if (item.edge.source === dragState.id || item.edge.target === dragState.id) {
            updateEdgeGeometry(item);
          }
        }
      }
    });

    svg.addEventListener("pointerup", event => {
      if (!dragState) return;
      const finished = dragState;
      dragState = null;
      svg.classList.remove("is-panning");
      try { svg.releasePointerCapture(event.pointerId); } catch {}
      if (!finished.moved) {
        if (finished.kind === "node") {
          selectNode(selectedId === finished.id ? null : finished.id);
        } else if (finished.kind === "pan" && selectedId) {
          selectNode(null);
        }
      }
    });

    svg.addEventListener("wheel", event => {
      event.preventDefault();
      const rect = svg.getBoundingClientRect();
      const mx = event.clientX - rect.left;
      const my = event.clientY - rect.top;
      const factor = event.deltaY < 0 ? 1.12 : 0.89;
      const nextK = Math.max(0.25, Math.min(2.2, view.k * factor));
      const scale = nextK / view.k;
      view = {
        k: nextK,
        x: mx - (mx - view.x) * scale,
        y: my - (my - view.y) * scale
      };
      updateTransform();
    }, { passive: false });

    svg.addEventListener("dblclick", event => {
      if (!event.target.closest(".g-node")) fitCanvas();
    });

    for (const btn of document.querySelectorAll("[data-graph-layout]")) {
      btn.addEventListener("click", () => {
        const next = btn.dataset.graphLayout;
        if (next === layoutMode) return;
        layoutMode = next;
        for (const b of document.querySelectorAll("[data-graph-layout]")) {
          b.setAttribute("aria-pressed", String(b.dataset.graphLayout === layoutMode));
        }
        renderSvg(true);
      });
    }

    lookup("graph-state").addEventListener("change", () => load(true));
    lookup("graph-topic").addEventListener("change", () => load(true));

    const wireToggle = (id, getter, setter) => {
      const btn = lookup(id);
      btn.addEventListener("click", () => {
        setter(!getter());
        btn.setAttribute("aria-pressed", String(getter()));
        renderSvg(true);
      });
    };
    wireToggle("graph-toggle-evidence", () => showEvidence, v => { showEvidence = v; });
    wireToggle("graph-toggle-topics", () => showTopics, v => { showTopics = v; });
    wireToggle("graph-toggle-basis", () => showBasis, v => { showBasis = v; });

    lookup("graph-filter").addEventListener("input", event => {
      filterText = event.target.value;
      applyHighlight();
      clearTimeout(filterTimer);
      const q = filterText.trim().toLowerCase();
      if (q) {
        filterTimer = setTimeout(() => {
          const matches = visNodes.filter(n =>
            (n.text || "").toLowerCase().includes(q) ||
            (n.label || "").toLowerCase().includes(q) ||
            (n.topic || "").toLowerCase().includes(q) ||
            (n.entry || "").toLowerCase().includes(q) ||
            (n.slot || "").toLowerCase().includes(q)
          );
          if (matches.length) fitSubset(matches, 1.0, 64);
        }, 180);
      } else {
        fitCanvas();
      }
    });

    const zoomBy = factor => {
      const rect = svg.getBoundingClientRect();
      const cx = (rect.width || 800) / 2;
      const cy = (rect.height || 520) / 2;
      const nextK = Math.max(0.25, Math.min(2.2, view.k * factor));
      const scale = nextK / view.k;
      view = { k: nextK, x: cx - (cx - view.x) * scale, y: cy - (cy - view.y) * scale };
      updateTransform();
    };
    lookup("graph-zoom-in").addEventListener("click", () => zoomBy(1.2));
    lookup("graph-zoom-out").addEventListener("click", () => zoomBy(0.83));
    lookup("graph-fit").addEventListener("click", fitCanvas);
    lookup("graph-export").addEventListener("click", exportSvg);
    lookup("graph-focus-pill").addEventListener("click", clearEgoFocus);
    lookup("graph-inspector-close").addEventListener("click", () => selectNode(null));
  }

  init();
  return { refresh: cp => load(false, cp), open: openNode, clear, fit: fitCanvas };
})();
