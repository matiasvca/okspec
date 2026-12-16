(() => {
  "use strict";

  const state = {
    status: null,
    artifacts: null,
    trace: null,
    metrics: null,
    activeTab: "artifacts",
    selectedDocKey: null,
    selectedTraceNodeId: null,
    metricsAllRuns: false,
    theme: "dark",
    mermaidRenderSeq: 0,
  };

  // =========================================================================
  // Terminal ASCII Brand & Mermaid Theming (Synced with CLI Banner Palette)
  // =========================================================================

  const BANNER_LINES = [
    " ██████╗ ██╗  ██╗███████╗██████╗ ███████╗ ██████╗",
    "██╔═══██╗██║ ██╔╝██╔════╝██╔══██╗██╔════╝██╔════╝",
    "██║   ██║█████╔╝ ███████╗██████╔╝█████╗  ██║     ",
    "██║   ██║██╔═██╗ ╚════██║██╔═══╝ ██╔══╝  ██║     ",
    "╚██████╔╝██║  ██╗███████║██║     ███████╗╚██████╗",
    " ╚═════╝ ╚═╝  ╚═╝╚══════╝╚═╝     ╚══════╝ ╚═════╝",
  ];
  const BANNER_OK_END = 17;
  const BANNER_WIDTH = BANNER_LINES[0].length;
  const BANNER_SHADOWS = new Set(["╔", "╗", "╚", "╝", "═", "║"]);

  function lerpRgb(a, b, t) {
    const r = Math.round(a[0] + (b[0] - a[0]) * t);
    const g = Math.round(a[1] + (b[1] - a[1]) * t);
    const bl = Math.round(a[2] + (b[2] - a[2]) * t);
    return `rgb(${r},${g},${bl})`;
  }

  function renderAsciiBrand() {
    const el = document.getElementById("ascii-brand");
    if (!el) return;
    const isDark = state.theme === "dark";
    const okStart = isDark ? [192, 132, 252] : [124, 58, 237];
    const okEnd = isDark ? [139, 92, 246] : [109, 40, 217];
    const okShadow = isDark ? "#6D28D9" : "#4C1D95";
    const specStart = isDark ? [248, 250, 252] : [20, 19, 26];
    const specEnd = isDark ? [203, 213, 225] : [63, 61, 82];
    const specShadow = isDark ? "#475569" : "#94A3B8";

    el.innerHTML = BANNER_LINES.map((line) => {
      let row = "";
      for (let c = 0; c < line.length; c++) {
        const ch = line[c];
        if (ch === " ") {
          row += " ";
          continue;
        }
        let col;
        if (c < BANNER_OK_END) {
          col = BANNER_SHADOWS.has(ch)
            ? okShadow
            : lerpRgb(okStart, okEnd, c / (BANNER_OK_END - 1));
        } else {
          col = BANNER_SHADOWS.has(ch)
            ? specShadow
            : lerpRgb(specStart, specEnd, (c - BANNER_OK_END) / (BANNER_WIDTH - BANNER_OK_END - 1));
        }
        row += `<span style="color:${col}">${ch}</span>`;
      }
      return row;
    }).join("\n");
  }

  function initMermaid() {
    if (typeof window.mermaid === "undefined") {
      return;
    }
    const isDark = state.theme === "dark";
    window.mermaid.initialize({
      startOnLoad: false,
      securityLevel: "strict",
      theme: "base",
      themeVariables: isDark
        ? {
            darkMode: true,
            background: "#09090d",
            mainBkg: "#171426",
            primaryColor: "#171426",
            primaryTextColor: "#f8fafc",
            primaryBorderColor: "#8b5cf6",
            nodeBorder: "#8b5cf6",
            secondaryColor: "#12121a",
            secondaryTextColor: "#cbd5e1",
            secondaryBorderColor: "#475569",
            tertiaryColor: "#0e0e15",
            tertiaryTextColor: "#cbd5e1",
            tertiaryBorderColor: "#3b384f",
            lineColor: "#c084fc",
            textColor: "#e2e8f0",
            edgeLabelBackground: "#12121a",
            clusterBkg: "#0e0e15",
            clusterBorder: "#3b384f",
            actorBkg: "#171426",
            actorBorder: "#8b5cf6",
            actorTextColor: "#f8fafc",
            actorLineColor: "#475569",
            signalColor: "#c084fc",
            signalTextColor: "#e2e8f0",
            labelBoxBkgColor: "#12121a",
            labelBoxBorderColor: "#3b384f",
            labelTextColor: "#f8fafc",
            loopTextColor: "#cbd5e1",
            noteBkgColor: "#1b162e",
            noteBorderColor: "#8b5cf6",
            noteTextColor: "#e2e8f0",
            activationBorderColor: "#c084fc",
            activationBkgColor: "#191724",
            attributeBackgroundColorOdd: "#12121a",
            attributeBackgroundColorEven: "#191724",
            fontFamily: "Cascadia Mono, JetBrains Mono, ui-monospace, Consolas, monospace",
            fontSize: "13px",
          }
        : {
            darkMode: false,
            background: "#f6f6f9",
            mainBkg: "#f3e8ff",
            primaryColor: "#f3e8ff",
            primaryTextColor: "#14131a",
            primaryBorderColor: "#7c3aed",
            nodeBorder: "#7c3aed",
            secondaryColor: "#ffffff",
            secondaryTextColor: "#3f3d52",
            secondaryBorderColor: "#b6b1cc",
            tertiaryColor: "#efeff5",
            lineColor: "#7c3aed",
            textColor: "#14131a",
            edgeLabelBackground: "#ffffff",
            clusterBkg: "#efeff5",
            clusterBorder: "#b6b1cc",
            actorBkg: "#f3e8ff",
            actorBorder: "#7c3aed",
            actorTextColor: "#14131a",
            noteBkgColor: "#f3e8ff",
            noteBorderColor: "#7c3aed",
            noteTextColor: "#14131a",
            attributeBackgroundColorOdd: "#ffffff",
            attributeBackgroundColorEven: "#f6f6f9",
            fontFamily: "Cascadia Mono, JetBrains Mono, ui-monospace, Consolas, monospace",
            fontSize: "13px",
          },
      flowchart: { useMaxWidth: true, htmlLabels: true },
      sequence: { useMaxWidth: true },
      er: { useMaxWidth: true },
    });
  }

  async function fetchJson(url) {
    const res = await fetch(url, { headers: { Accept: "application/json" } });
    const data = await res.json().catch(() => ({}));
    if (!res.ok) {
      throw new Error(data.error || `HTTP ${res.status} while querying ${url}`);
    }
    return data;
  }

  async function loadAllData() {
    const refreshBtn = document.getElementById("btn-refresh");
    if (refreshBtn) refreshBtn.disabled = true;

    try {
      const metricsUrl = state.metricsAllRuns ? "/api/metrics?all_runs=true" : "/api/metrics";
      const [status, artifacts, trace, metrics] = await Promise.all([
        fetchJson("/api/status"),
        fetchJson("/api/artifacts"),
        fetchJson("/api/trace"),
        fetchJson(metricsUrl),
      ]);

      state.status = status;
      state.artifacts = artifacts;
      state.trace = trace;
      state.metrics = metrics;

      renderHeaderAndPipeline();
      renderArtifactSidebar();
      ensureSelectedDoc();
      await renderSelectedDoc();
      renderTraceTab();
      renderMetricsTab();
    } catch (err) {
      showErrorBanner(`Failed to load data from okspec: ${err.message}`);
    } finally {
      if (refreshBtn) refreshBtn.disabled = false;
    }
  }

  async function reloadMetricsOnly() {
    try {
      const metricsUrl = state.metricsAllRuns ? "/api/metrics?all_runs=true" : "/api/metrics";
      state.metrics = await fetchJson(metricsUrl);
      renderMetricsTab();
    } catch (err) {
      showErrorBanner(`Failed to load metrics: ${err.message}`);
    }
  }

  // =========================================================================
  // Header, Alerts & Gate Pipeline
  // =========================================================================

  function showErrorBanner(message) {
    const banner = document.getElementById("alert-banner");
    banner.classList.remove("hidden");
    banner.innerHTML = `<span><strong>Notice:</strong> ${escapeHtml(message)}</span>`;
  }

  function renderHeaderAndPipeline() {
    const st = state.status;
    if (!st) return;

    document.getElementById("project-name").textContent = st.project;
    document.getElementById("project-mode").textContent = st.mode;
    document.getElementById("project-profile").textContent = `profile: ${st.profile}`;

    const stalePill = document.getElementById("stale-pill");
    if (st.has_stale) {
      stalePill.className = "chip chip-danger";
      stalePill.textContent = `${st.stale_phases.length} stale`;
    } else {
      stalePill.className = "chip chip-ok";
      stalePill.textContent = "0 stale";
    }

    const banner = document.getElementById("alert-banner");
    if (st.has_stale) {
      const phasesList = st.stale_phases.map((p) => `<code>${escapeHtml(p)}</code>`).join(", ");
      const firstStale = st.stale_phases[0] || "";
      banner.classList.remove("hidden");
      banner.innerHTML = `
        <span><strong>Stale Gates detected:</strong> ${phasesList} became outdated due to upstream SHA-256 changes.</span>
        <span>Reconcile with: <code>okspec next ${escapeHtml(firstStale)} --refresh</code></span>
      `;
    } else {
      banner.classList.add("hidden");
    }

    const pipelineEl = document.getElementById("gate-pipeline");
    pipelineEl.innerHTML = st.gates
      .map((g) => {
        const badgeClass = gateBadgeClass(g.status);
        const hashLabel = g.short_hash ? `#${g.short_hash}` : "unsealed";
        const dateLabel = g.approved_at || "—";
        return `
          <button class="gate-card ${g.stale ? "gate-stale" : ""}" data-gate-phase="${escapeHtml(g.phase)}" type="button">
            <div class="gate-card-top">
              <span class="gate-phase">${escapeHtml(g.phase)}</span>
              <span class="chip ${badgeClass}">${escapeHtml(g.status)}</span>
            </div>
            <div class="gate-meta-row">
              <span>${escapeHtml(hashLabel)}</span>
              <span>${escapeHtml(dateLabel)}</span>
            </div>
          </button>
        `;
      })
      .join("");

    pipelineEl.querySelectorAll(".gate-card").forEach((btn) => {
      btn.addEventListener("click", () => {
        const phase = btn.getAttribute("data-gate-phase");
        state.selectedDocKey = `gate:${phase}`;
        switchTab("artifacts");
        renderArtifactSidebar();
        renderSelectedDoc();
      });
    });

    const driftBox = document.getElementById("drift-summary");
    if (st.drift_reports && st.drift_reports.length > 0) {
      driftBox.classList.remove("hidden");
      const items = st.drift_reports
        .map(
          (d) =>
            `<li><code>${escapeHtml(d.ref_id)}</code> — ${escapeHtml(d.description)} <span style="color:var(--text-soft)">(${escapeHtml(d.created_at.slice(0, 10))})</span></li>`
        )
        .join("");
      driftBox.innerHTML = `<strong>MCP Spec Drift Reports (${st.drift_reports.length}):</strong><ul>${items}</ul>`;
    } else {
      driftBox.classList.add("hidden");
    }
  }

  function gateBadgeClass(status) {
    switch (status) {
      case "approved":
        return "chip-ok";
      case "stale":
        return "chip-danger";
      case "ready_for_gate":
        return "chip-accent";
      case "draft":
        return "chip-warn";
      default:
        return "chip-muted";
    }
  }

  // =========================================================================
  // Tab 1: Artefactos & Mermaid Renderer (100% offline)
  // =========================================================================

  function ensureSelectedDoc() {
    if (!state.artifacts) return;
    const exists = findSelectedDoc();
    if (exists) return;

    // Prefer G2 Architecture if available so Mermaid diagrams are immediately showcase-ready,
    // otherwise fall back to the first gate or ADR.
    const g2 = state.artifacts.gates.find((g) => g.phase === "g2_arch");
    if (g2) {
      state.selectedDocKey = `gate:${g2.phase}`;
    } else if (state.artifacts.gates.length > 0) {
      state.selectedDocKey = `gate:${state.artifacts.gates[0].phase}`;
    } else if (state.artifacts.adrs.length > 0) {
      state.selectedDocKey = `adr:${state.artifacts.adrs[0].id}`;
    } else {
      state.selectedDocKey = null;
    }
  }

  function findSelectedDoc() {
    if (!state.artifacts || !state.selectedDocKey) return null;
    if (state.selectedDocKey.startsWith("gate:")) {
      const phase = state.selectedDocKey.slice(5);
      const item = state.artifacts.gates.find((g) => g.phase === phase);
      return item ? { kind: "gate", item } : null;
    }
    if (state.selectedDocKey.startsWith("adr:")) {
      const id = state.selectedDocKey.slice(4);
      const item = state.artifacts.adrs.find((a) => a.id === id);
      return item ? { kind: "adr", item } : null;
    }
    return null;
  }

  function renderArtifactSidebar() {
    const art = state.artifacts;
    if (!art) return;

    const gateList = document.getElementById("gate-doc-list");
    if (art.gates.length === 0) {
      gateList.innerHTML = `<li class="empty-state">No artifacts generated yet.</li>`;
    } else {
      gateList.innerHTML = art.gates
        .map((g) => {
          const key = `gate:${g.phase}`;
          const active = state.selectedDocKey === key ? "active" : "";
          const mermaidCount = g.mermaid_blocks.length;
          const diagBadge =
            mermaidCount > 0
              ? `<span class="chip chip-indigo">${mermaidCount} mermaid</span>`
              : `<span class="chip ${gateBadgeClass(g.status)}">${escapeHtml(g.status)}</span>`;
          return `
            <li>
              <button class="doc-item-btn ${active}" data-doc-key="${escapeHtml(key)}" type="button">
                <div class="doc-item-top">
                  <span>${escapeHtml(g.phase)}</span>
                  ${diagBadge}
                </div>
                <div class="doc-item-sub">${escapeHtml(g.rel_path)}</div>
              </button>
            </li>
          `;
        })
        .join("");
    }

    const adrList = document.getElementById("adr-doc-list");
    if (art.adrs.length === 0) {
      adrList.innerHTML = `<li class="empty-state">No ADRs in docs/sdd/adrs/.</li>`;
    } else {
      adrList.innerHTML = art.adrs
        .map((a) => {
          const key = `adr:${a.id}`;
          const active = state.selectedDocKey === key ? "active" : "";
          return `
            <li>
              <button class="doc-item-btn ${active}" data-doc-key="${escapeHtml(key)}" type="button">
                <div class="doc-item-top">
                  <span>${escapeHtml(a.id)}</span>
                  <span class="chip chip-muted">${escapeHtml(a.sha256.slice(0, 8))}</span>
                </div>
                <div class="doc-item-sub">${escapeHtml(a.title)}</div>
              </button>
            </li>
          `;
        })
        .join("");
    }

    document.querySelectorAll(".doc-item-btn").forEach((btn) => {
      btn.addEventListener("click", () => {
        state.selectedDocKey = btn.getAttribute("data-doc-key");
        renderArtifactSidebar();
        renderSelectedDoc();
      });
    });
  }

  async function renderSelectedDoc() {
    const metaEl = document.getElementById("doc-meta");
    const bodyEl = document.getElementById("doc-body");
    const found = findSelectedDoc();

    if (!found) {
      metaEl.innerHTML = "";
      bodyEl.innerHTML = `<p class="empty-state">No SDD documents in <code>docs/sdd/</code> yet. Run <code>okspec next</code>.</p>`;
      return;
    }

    if (found.kind === "gate") {
      const g = found.item;
      metaEl.innerHTML = `
        <div class="doc-meta-row">
          <span class="chip ${gateBadgeClass(g.status)}">${escapeHtml(g.status)}</span>
          <span class="chip chip-muted">${escapeHtml(g.rel_path)}</span>
          <span class="chip chip-muted">SHA-256: ${escapeHtml(g.sha256.slice(0, 12))}</span>
          ${g.mermaid_blocks.length > 0 ? `<span class="chip chip-indigo">${g.mermaid_blocks.length} Mermaid diagram(s)</span>` : ""}
        </div>
      `;
      const { html, mermaidBlocks } = renderMarkdownWithMermaidPlaceholders(g.body);
      bodyEl.innerHTML = html;
      await hydrateMermaidBlocks(bodyEl, mermaidBlocks);
    } else {
      const a = found.item;
      const derivedChips = a.derived_from
        .map((id) => `<span class="chip chip-accent">${escapeHtml(id)}</span>`)
        .join("");
      const ruleHtml = a.inviolable_rule
        ? `<div class="inviolable-box"><strong>Inviolable Rule (${escapeHtml(a.id)}):</strong> ${escapeHtml(a.inviolable_rule)}</div>`
        : "";
      metaEl.innerHTML = `
        <div class="doc-meta-row">
          <span class="chip chip-indigo">${escapeHtml(a.id)}</span>
          <span class="chip chip-muted">${escapeHtml(a.rel_path)}</span>
          <span class="chip chip-muted">SHA-256: ${escapeHtml(a.sha256.slice(0, 12))}</span>
          ${derivedChips}
        </div>
        ${ruleHtml}
      `;
      const { html, mermaidBlocks } = renderMarkdownWithMermaidPlaceholders(a.body);
      bodyEl.innerHTML = html;
      await hydrateMermaidBlocks(bodyEl, mermaidBlocks);
    }
  }

  function renderMarkdownWithMermaidPlaceholders(md) {
    const mermaidBlocks = [];
    const lines = md.replace(/\r\n/g, "\n").split("\n");
    const out = [];

    let i = 0;
    while (i < lines.length) {
      const line = lines[i];
      const trimmed = line.trim();

      // Fenced code block (including ```mermaid)
      const fenceMatch = trimmed.match(/^(`{3,})(.*)$/);
      if (fenceMatch) {
        const ticks = fenceMatch[1].length;
        const lang = fenceMatch[2].trim().split(/\s+/)[0].toLowerCase();
        const blockLines = [];
        i++;
        while (i < lines.length) {
          const closeTrim = lines[i].trim();
          const closeMatch = closeTrim.match(/^(`{3,})\s*$/);
          if (closeMatch && closeMatch[1].length >= ticks) {
            i++;
            break;
          }
          blockLines.push(lines[i]);
          i++;
        }
        const code = blockLines.join("\n");
        if (lang === "mermaid") {
          const idx = mermaidBlocks.length;
          mermaidBlocks.push(code);
          out.push(`
            <div class="mermaid-card" data-mermaid-idx="${idx}">
              <div class="mermaid-card-header">
                <span>Mermaid Diagram #${idx + 1}</span>
                <button class="btn btn-xs btn-ghost mermaid-toggle-src" type="button">View source</button>
              </div>
              <div class="mermaid-render-area"><span style="color:var(--text-muted)">Rendering diagram...</span></div>
              <pre class="mermaid-source hidden"><code>${escapeHtml(code)}</code></pre>
            </div>
          `);
        } else {
          out.push(`<pre class="code-block"><code>${escapeHtml(code)}</code></pre>`);
        }
        continue;
      }

      // Horizontal rule
      if (/^(-{3,}|\*{3,}|_{3,})$/.test(trimmed)) {
        out.push("<hr />");
        i++;
        continue;
      }

      // Headings
      const hMatch = trimmed.match(/^(#{1,4})\s+(.*)$/);
      if (hMatch) {
        const level = hMatch[1].length;
        out.push(`<h${level}>${formatInline(hMatch[2])}</h${level}>`);
        i++;
        continue;
      }

      // Markdown table
      if (
        trimmed.startsWith("|") &&
        i + 1 < lines.length &&
        /^\|?[\s:|-]+\|[\s:|-]*$/.test(lines[i + 1].trim())
      ) {
        const headerCells = splitTableRow(trimmed);
        i += 2;
        const bodyRows = [];
        while (i < lines.length && lines[i].trim().startsWith("|")) {
          bodyRows.push(splitTableRow(lines[i].trim()));
          i++;
        }
        const thead = `<thead><tr>${headerCells.map((c) => `<th>${formatInline(c)}</th>`).join("")}</tr></thead>`;
        const tbody = `<tbody>${bodyRows
          .map((row) => `<tr>${row.map((c) => `<td>${formatInline(c)}</td>`).join("")}</tr>`)
          .join("")}</tbody>`;
        out.push(`<table>${thead}${tbody}</table>`);
        continue;
      }

      // Blockquote
      if (trimmed.startsWith(">")) {
        const bqLines = [];
        while (i < lines.length && lines[i].trim().startsWith(">")) {
          bqLines.push(lines[i].trim().replace(/^>\s?/, ""));
          i++;
        }
        out.push(`<blockquote>${bqLines.map(formatInline).join("<br />")}</blockquote>`);
        continue;
      }

      // Unordered list
      if (/^[-*]\s+/.test(trimmed)) {
        const items = [];
        while (i < lines.length && /^\s*[-*]\s+/.test(lines[i])) {
          items.push(`<li>${formatInline(lines[i].trim().replace(/^[-*]\s+/, ""))}</li>`);
          i++;
        }
        out.push(`<ul>${items.join("")}</ul>`);
        continue;
      }

      // Ordered list
      if (/^\d+\.\s+/.test(trimmed)) {
        const items = [];
        while (i < lines.length && /^\s*\d+\.\s+/.test(lines[i])) {
          items.push(`<li>${formatInline(lines[i].trim().replace(/^\d+\.\s+/, ""))}</li>`);
          i++;
        }
        out.push(`<ol>${items.join("")}</ol>`);
        continue;
      }

      // Blank line
      if (trimmed === "") {
        i++;
        continue;
      }

      // Paragraph
      const pLines = [];
      while (
        i < lines.length &&
        lines[i].trim() !== "" &&
        !/^(#{1,4}\s|`{3,}|>|[-*]\s|\d+\.\s|\||---+$)/.test(lines[i].trim())
      ) {
        pLines.push(lines[i].trim());
        i++;
      }
      out.push(`<p>${formatInline(pLines.join(" "))}</p>`);
    }

    return { html: out.join("\n"), mermaidBlocks };
  }

  function splitTableRow(line) {
    return line
      .replace(/^\|/, "")
      .replace(/\|$/, "")
      .split("|")
      .map((cell) => cell.trim());
  }

  function formatInline(text) {
    let escaped = escapeHtml(text);
    // Inline code first (protect content inside backticks)
    const codeTokens = [];
    escaped = escaped.replace(/`([^`]+)`/g, (_, inner) => {
      const idx = codeTokens.length;
      codeTokens.push(`<code>${inner}</code>`);
      return `\u0000CODE${idx}\u0000`;
    });
    escaped = escaped.replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>");
    escaped = escaped.replace(/\*([^*]+)\*/g, "<em>$1</em>");
    escaped = escaped.replace(/\u0000CODE(\d+)\u0000/g, (_, idx) => codeTokens[Number(idx)]);
    return escaped;
  }

  async function hydrateMermaidBlocks(container, blocks) {
    const cards = container.querySelectorAll(".mermaid-card");
    for (const card of cards) {
      const idx = Number(card.getAttribute("data-mermaid-idx"));
      const src = blocks[idx] || "";
      const area = card.querySelector(".mermaid-render-area");
      const srcPre = card.querySelector(".mermaid-source");
      const toggleBtn = card.querySelector(".mermaid-toggle-src");

      toggleBtn.addEventListener("click", () => {
        const hidden = srcPre.classList.toggle("hidden");
        toggleBtn.textContent = hidden ? "View source" : "Hide source";
      });

      if (typeof window.mermaid === "undefined") {
        area.innerHTML = `<div class="mermaid-error">mermaid.min.js unavailable; showing source code.</div>`;
        srcPre.classList.remove("hidden");
        continue;
      }

      try {
        state.mermaidRenderSeq += 1;
        const svgId = `okspec-mermaid-${state.mermaidRenderSeq}`;
        const { svg } = await window.mermaid.render(svgId, src);
        area.innerHTML = svg;
      } catch (err) {
        area.innerHTML = `<div class="mermaid-error">Mermaid render error: ${escapeHtml(err.message || String(err))}</div>`;
        srcPre.classList.remove("hidden");
      }
    }
  }

  // =========================================================================
  // Tab 2: Interactive Traceability Graph (`INT -> REQ -> ADR -> TASK`)
  // =========================================================================

  function renderTraceTab() {
    const trace = state.trace;
    if (!trace) return;

    const cov = trace.coverage;
    const reqPct = cov.total_reqs > 0 ? Math.round((cov.covered_reqs / cov.total_reqs) * 100) : 0;
    document.getElementById("trace-kpis").innerHTML = `
      <div class="kpi-mini"><div class="kpi-mini-label">Intents (G0)</div><div class="kpi-mini-value">${cov.total_intents}</div></div>
      <div class="kpi-mini"><div class="kpi-mini-label">Covered REQs</div><div class="kpi-mini-value">${cov.covered_reqs}/${cov.total_reqs} (${reqPct}%)</div></div>
      <div class="kpi-mini"><div class="kpi-mini-label">ADRs (G2)</div><div class="kpi-mini-value">${cov.total_adrs}</div></div>
      <div class="kpi-mini"><div class="kpi-mini-label">Tasks Done</div><div class="kpi-mini-value" style="color:var(--ok)">${cov.tasks_done}/${cov.total_tasks}</div></div>
      <div class="kpi-mini"><div class="kpi-mini-label">In Progress / Blocked</div><div class="kpi-mini-value" style="color:var(--warn)">${cov.tasks_in_progress} / ${cov.tasks_blocked}</div></div>
    `;

    const query = (document.getElementById("trace-search").value || "").trim().toLowerCase();
    const taskFilter = document.getElementById("trace-task-filter").value;
    const staleOnly = document.getElementById("trace-stale-only").checked;

    const filteredNodes = trace.nodes.filter((n) => {
      if (staleOnly && !n.stale) return false;
      if (n.kind === "task" && taskFilter !== "all" && n.task_status !== taskFilter) return false;
      if (query) {
        const hay = `${n.id} ${n.label} ${n.task_note || ""}`.toLowerCase();
        if (!hay.includes(query)) return false;
      }
      return true;
    });

    const visibleIds = new Set(filteredNodes.map((n) => n.id));
    const relatedSet = computeRelatedSubgraph(state.selectedTraceNodeId, trace.edges);

    const clearBtn = document.getElementById("trace-clear-selection");
    clearBtn.classList.toggle("hidden", !state.selectedTraceNodeId);

    const columns = [
      { kind: "intent", title: "G0 · Intents" },
      { kind: "req", title: "G1 · Requirements" },
      { kind: "adr", title: "G2 · ADRs" },
      { kind: "task", title: "G3 · Tasks (MCP)" },
    ];

    const colsEl = document.getElementById("trace-columns");
    colsEl.innerHTML = columns
      .map((col) => {
        const colNodes = filteredNodes.filter((n) => n.kind === col.kind);
        const cardsHtml =
          colNodes.length === 0
            ? `<div class="empty-state" style="font-size:12px">No nodes</div>`
            : colNodes
                .map((n) => {
                  const isSel = state.selectedTraceNodeId === n.id;
                  const isRel = relatedSet && relatedSet.has(n.id) && !isSel;
                  const isDim = relatedSet && !relatedSet.has(n.id);
                  const classes = [
                    "trace-node",
                    n.stale ? "node-stale" : "",
                    isSel ? "node-selected" : "",
                    isRel ? "node-related" : "",
                    isDim ? "node-dim" : "",
                  ]
                    .filter(Boolean)
                    .join(" ");

                  let badge = "";
                  if (n.stale) {
                    badge = `<span class="chip chip-danger">STALE</span>`;
                  } else if (n.kind === "task" && n.task_status) {
                    badge = `<span class="chip ${taskStatusChipClass(n.task_status)}">${escapeHtml(n.task_status)}</span>`;
                  } else {
                    badge = `<span class="chip ${gateBadgeClass(n.gate_status)}">${escapeHtml(n.gate_status)}</span>`;
                  }

                  return `
                    <div class="${classes}" data-node-id="${escapeHtml(n.id)}" tabindex="0" role="button">
                      <div class="trace-node-top">
                        <span class="trace-node-id">${escapeHtml(n.id)}</span>
                        ${badge}
                      </div>
                      <div class="trace-node-label">${escapeHtml(n.label)}</div>
                    </div>
                  `;
                })
                .join("");

        return `
          <div class="trace-col">
            <div class="trace-col-header">
              <span>${col.title}</span>
              <span class="chip chip-muted">${colNodes.length}</span>
            </div>
            <div class="trace-col-nodes">${cardsHtml}</div>
          </div>
        `;
      })
      .join("");

    colsEl.querySelectorAll(".trace-node").forEach((el) => {
      const onPick = () => {
        const id = el.getAttribute("data-node-id");
        state.selectedTraceNodeId = state.selectedTraceNodeId === id ? null : id;
        renderTraceTab();
      };
      el.addEventListener("click", onPick);
      el.addEventListener("keydown", (e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          onPick();
        }
      });
    });

    renderTraceInspector();
    requestAnimationFrame(() => drawTraceEdgesSvg(visibleIds, relatedSet));
  }

  function taskStatusChipClass(st) {
    switch (st) {
      case "done":
        return "chip-ok";
      case "in_progress":
        return "chip-accent";
      case "blocked":
        return "chip-danger";
      default:
        return "chip-muted";
    }
  }

  function computeRelatedSubgraph(rootId, edges) {
    if (!rootId) return null;
    const related = new Set([rootId]);

    // Walk upstream (ancestors)
    const upQueue = [rootId];
    while (upQueue.length > 0) {
      const cur = upQueue.shift();
      for (const e of edges) {
        if (e.target === cur && !related.has(e.source)) {
          related.add(e.source);
          upQueue.push(e.source);
        }
      }
    }

    // Walk downstream (descendants)
    const downQueue = [rootId];
    while (downQueue.length > 0) {
      const cur = downQueue.shift();
      for (const e of edges) {
        if (e.source === cur && !related.has(e.target)) {
          related.add(e.target);
          downQueue.push(e.target);
        }
      }
    }

    return related;
  }

  function drawTraceEdgesSvg(visibleIds, relatedSet) {
    const container = document.getElementById("trace-graph-container");
    const svg = document.getElementById("trace-svg");
    if (!container || !svg || !state.trace) return;

    const width = container.scrollWidth;
    const height = container.scrollHeight;
    svg.setAttribute("width", String(width));
    svg.setAttribute("height", String(height));
    svg.setAttribute("viewBox", `0 0 ${width} ${height}`);

    const containerRect = container.getBoundingClientRect();
    const scrollLeft = container.scrollLeft;
    const scrollTop = container.scrollTop;

    const positions = new Map();
    container.querySelectorAll(".trace-node").forEach((el) => {
      const id = el.getAttribute("data-node-id");
      const r = el.getBoundingClientRect();
      positions.set(id, {
        left: r.left - containerRect.left + scrollLeft,
        right: r.right - containerRect.left + scrollLeft,
        midY: r.top - containerRect.top + scrollTop + r.height / 2,
      });
    });

    const paths = [];
    for (const e of state.trace.edges) {
      // Skip same-column task depends_on curves in SVG to keep cross-column DAG crisp
      if (e.link_type === "depends_on") continue;
      if (!visibleIds.has(e.source) || !visibleIds.has(e.target)) continue;
      const a = positions.get(e.source);
      const b = positions.get(e.target);
      if (!a || !b) continue;

      const x1 = a.right;
      const y1 = a.midY;
      const x2 = b.left;
      const y2 = b.midY;
      const dx = Math.max(24, (x2 - x1) * 0.45);
      const d = `M ${x1} ${y1} C ${x1 + dx} ${y1}, ${x2 - dx} ${y2}, ${x2} ${y2}`;

      let cls = "trace-edge-path";
      if (relatedSet) {
        cls += relatedSet.has(e.source) && relatedSet.has(e.target) ? " edge-active" : " edge-dim";
      }
      paths.push(`<path class="${cls}" d="${d}" />`);
    }

    svg.innerHTML = paths.join("");
  }

  function renderTraceInspector() {
    const inspector = document.getElementById("trace-inspector");
    if (!state.trace || !state.selectedTraceNodeId) {
      inspector.innerHTML = `
        <div class="inspector-placeholder">
          Select any node (<code>INT</code>, <code>REQ</code>, <code>ADR</code>, or <code>TASK</code>) to highlight its full traceability chain and inspect status and dependencies.
        </div>
      `;
      return;
    }

    const node = state.trace.nodes.find((n) => n.id === state.selectedTraceNodeId);
    if (!node) return;

    const incoming = state.trace.edges.filter((e) => e.target === node.id);
    const outgoing = state.trace.edges.filter((e) => e.source === node.id);

    const renderChips = (list, key) =>
      list.length === 0
        ? `<span style="color:var(--text-soft);font-size:12px">None</span>`
        : `<div class="chip-list">${list
            .map(
              (e) =>
                `<button class="chip chip-muted chip-clickable" data-jump-node="${escapeHtml(e[key])}" type="button">${escapeHtml(e[key])} <span style="opacity:.7">(${escapeHtml(e.link_type)})</span></button>`
            )
            .join("")}</div>`;

    inspector.innerHTML = `
      <div class="trace-node-top">
        <span style="font-family:var(--font-mono);font-size:15px;font-weight:700">${escapeHtml(node.id)}</span>
        <span class="chip ${node.stale ? "chip-danger" : gateBadgeClass(node.gate_status)}">${escapeHtml(node.stale ? "STALE" : node.gate_status)}</span>
      </div>
      <p style="margin:8px 0 0;font-size:13px">${escapeHtml(node.label)}</p>
      <div class="inspector-section">
        <h4>Metadata</h4>
        <div class="chip-list">
          <span class="chip chip-muted">phase: ${escapeHtml(node.phase)}</span>
          <span class="chip chip-muted">kind: ${escapeHtml(node.kind)}</span>
          ${node.task_status ? `<span class="chip ${taskStatusChipClass(node.task_status)}">MCP: ${escapeHtml(node.task_status)}</span>` : ""}
        </div>
        ${node.task_note ? `<p style="margin:8px 0 0;font-size:12px;color:var(--text-muted)"><strong>MCP Note:</strong> ${escapeHtml(node.task_note)}</p>` : ""}
      </div>
      <div class="inspector-section">
        <h4>Upstream / Dependencies (${incoming.length})</h4>
        ${renderChips(incoming, "source")}
      </div>
      <div class="inspector-section">
        <h4>Downstream Impact (${outgoing.length})</h4>
        ${renderChips(outgoing, "target")}
      </div>
    `;

    inspector.querySelectorAll("[data-jump-node]").forEach((btn) => {
      btn.addEventListener("click", () => {
        state.selectedTraceNodeId = btn.getAttribute("data-jump-node");
        renderTraceTab();
      });
    });
  }

  // =========================================================================
  // Tab 3: Proxy Telemetry & Cost Savings Dashboard
  // =========================================================================

  function renderMetricsTab() {
    const data = state.metrics;
    if (!data) return;

    const s = data.summary;
    document.getElementById("metrics-scope-label").textContent = data.all_runs
      ? "all runs"
      : `run: ${data.run_id.slice(0, 8)}`;

    const fastPct = s.total_calls > 0 ? (s.local_fast_calls / s.total_calls) * 100 : 0;
    const strongPct = s.total_calls > 0 ? (s.local_strong_calls / s.total_calls) * 100 : 0;
    const byokPct = s.total_calls > 0 ? (s.cloud_byok_calls / s.total_calls) * 100 : 0;
    const budgetPct =
      s.monthly_budget_usd > 0
        ? Math.min(100, (s.monthly_spent_usd / s.monthly_budget_usd) * 100)
        : 0;

    document.getElementById("metrics-kpis").innerHTML = `
      <div class="metric-card">
        <div class="metric-card-label">Local vs. BYOK Calls</div>
        <div class="metric-card-value">${s.local_percentage.toFixed(1)}% local</div>
        <div class="metric-card-sub">${s.local_fast_calls} fast · ${s.local_strong_calls} strong · ${s.cloud_byok_calls} BYOK (${s.total_calls} total)</div>
        <div class="progress-track" title="Call distribution by tier">
          <div class="bar-fast" style="width:${fastPct.toFixed(1)}%"></div>
          <div class="bar-strong" style="width:${strongPct.toFixed(1)}%"></div>
          <div class="bar-byok" style="width:${byokPct.toFixed(1)}%"></div>
        </div>
      </div>

      <div class="metric-card">
        <div class="metric-card-label">Vector KB Hit Rate</div>
        <div class="metric-card-value">${s.kb_hit_rate_pct.toFixed(1)}%</div>
        <div class="metric-card-sub">${s.kb_hit_count}/${s.total_calls} calls with similarity >= ${s.kb_similarity_threshold.toFixed(2)}</div>
      </div>

      <div class="metric-card">
        <div class="metric-card-label">Actual BYOK Cost &amp; Monthly Budget</div>
        <div class="metric-card-value">$${s.actual_byok_cost_usd.toFixed(4)}</div>
        <div class="metric-card-sub">Current month: $${s.monthly_spent_usd.toFixed(4)} / $${s.monthly_budget_usd.toFixed(2)} USD</div>
        <div class="progress-track" title="Monthly budget usage">
          <div class="bar-budget" style="width:${budgetPct.toFixed(1)}%"></div>
        </div>
      </div>

      <div class="metric-card metric-savings">
        <div class="metric-card-label">Estimated Savings vs. 100% Cloud</div>
        <div class="metric-card-value">$${s.estimated_savings_usd.toFixed(4)} (${s.estimated_savings_pct.toFixed(1)}%)</div>
        <div class="metric-card-sub">100% cloud baseline: $${s.baseline_all_cloud_cost_usd.toFixed(4)} USD</div>
      </div>
    `;

    const maxLat = Math.max(
      1,
      s.local_fast_avg_latency_ms || 0,
      s.local_strong_avg_latency_ms || 0,
      s.cloud_byok_avg_latency_ms || 0
    );

    const latRow = (label, val, cls) => {
      const pct = val ? Math.max(4, (val / maxLat) * 100) : 0;
      const txt = val !== null && val !== undefined ? `${Math.round(val)} ms` : "—";
      return `
        <div class="latency-row">
          <span>${label}</span>
          <div class="latency-track"><div class="latency-fill ${cls}" style="width:${pct.toFixed(1)}%"></div></div>
          <span style="text-align:right">${txt}</span>
        </div>
      `;
    };

    document.getElementById("metrics-charts").innerHTML = `
      <div class="panel-card">
        <div class="panel-header"><h3>Average Latency by Tier</h3></div>
        ${latRow("local_fast", s.local_fast_avg_latency_ms, "bar-fast")}
        ${latRow("local_strong", s.local_strong_avg_latency_ms, "bar-strong")}
        ${latRow("cloud_byok", s.cloud_byok_avg_latency_ms, "bar-byok")}
      </div>
      <div class="panel-card">
        <div class="panel-header"><h3>Volume &amp; Resilience</h3></div>
        <p style="margin:6px 0"><strong>Input tokens:</strong> <code>${s.total_prompt_tokens.toLocaleString()}</code></p>
        <p style="margin:6px 0"><strong>Output tokens:</strong> <code>${s.total_completion_tokens.toLocaleString()}</code></p>
        <p style="margin:6px 0"><strong>Fallbacks triggered:</strong> <code>${s.fallback_count}</code></p>
        <p style="margin:6px 0;color:var(--text-muted);font-size:12px">Cloud baseline rate: $${s.baseline_input_cost_per_1m_usd.toFixed(2)}/1M in · $${s.baseline_output_cost_per_1m_usd.toFixed(2)}/1M out</p>
      </div>
    `;

    document.getElementById("metrics-table-count").textContent = String(data.decisions.length);
    const tbody = document.getElementById("metrics-tbody");
    if (data.decisions.length === 0) {
      tbody.innerHTML = `<tr><td colspan="9" class="empty-state">No decisions recorded in <code>routing_decisions</code> yet. Run <code>okspec next</code>.</td></tr>`;
    } else {
      tbody.innerHTML = data.decisions
        .map((d) => {
          const tierChip =
            d.tier === "local_fast"
              ? "chip-ok"
              : d.tier === "local_strong"
                ? "chip-accent"
                : "chip-indigo";
          return `
            <tr>
              <td><code>${escapeHtml(d.phase)}</code></td>
              <td><span class="chip ${tierChip}">${escapeHtml(d.tier)}</span></td>
              <td><code>${escapeHtml(d.provider)}</code> / ${escapeHtml(d.model)}</td>
              <td><code>${Number(d.kb_top_similarity).toFixed(2)}</code></td>
              <td><code>${d.prompt_tokens} / ${d.completion_tokens}</code></td>
              <td><code>${d.latency_ms} ms</code></td>
              <td><code>$${Number(d.estimated_cost_usd).toFixed(4)}</code></td>
              <td>${d.fallback_from ? `<span class="chip chip-warn">${escapeHtml(d.fallback_from)}</span>` : "—"}</td>
              <td>${escapeHtml(d.reason)}</td>
            </tr>
          `;
        })
        .join("");
    }
  }

  // =========================================================================
  // Tabs, Theme & Event Wiring
  // =========================================================================

  function switchTab(tabName) {
    state.activeTab = tabName;
    document.querySelectorAll(".tab-btn").forEach((btn) => {
      const isMatch = btn.getAttribute("data-tab") === tabName;
      btn.classList.toggle("active", isMatch);
      btn.setAttribute("aria-selected", String(isMatch));
    });
    document.querySelectorAll(".tab-panel").forEach((panel) => {
      panel.classList.toggle("active", panel.id === `tab-${tabName}`);
    });
    if (tabName === "trace") {
      renderTraceTab();
    }
  }

  function escapeHtml(raw) {
    return String(raw)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }

  function bindEvents() {
    document.querySelectorAll(".tab-btn").forEach((btn) => {
      btn.addEventListener("click", () => switchTab(btn.getAttribute("data-tab")));
    });

    document.getElementById("btn-refresh").addEventListener("click", () => loadAllData());

    async function toggleTheme() {
      state.theme = state.theme === "dark" ? "light" : "dark";
      document.documentElement.setAttribute("data-theme", state.theme);
      document.getElementById("btn-theme").textContent =
        state.theme === "dark" ? "[t] theme: dark" : "[t] theme: light";
      renderAsciiBrand();
      initMermaid();
      await renderSelectedDoc();
    }

    document.getElementById("btn-theme").addEventListener("click", toggleTheme);

    document.addEventListener("keydown", (e) => {
      const tag = e.target && e.target.tagName ? e.target.tagName.toLowerCase() : "";
      const isTyping = tag === "input" || tag === "textarea" || tag === "select";

      if (e.key === "Escape") {
        if (isTyping) {
          e.target.blur();
        } else if (state.selectedTraceNodeId) {
          state.selectedTraceNodeId = null;
          renderTraceTab();
        }
        return;
      }

      if (isTyping || e.ctrlKey || e.metaKey || e.altKey) return;

      if (e.key === "1") {
        switchTab("artifacts");
      } else if (e.key === "2") {
        switchTab("trace");
      } else if (e.key === "3") {
        switchTab("metrics");
      } else if (e.key === "r" || e.key === "R") {
        loadAllData();
      } else if (e.key === "t" || e.key === "T") {
        toggleTheme();
      } else if (e.key === "/") {
        e.preventDefault();
        switchTab("trace");
        const input = document.getElementById("trace-search");
        if (input) input.focus();
      }
    });

    document.getElementById("trace-search").addEventListener("input", () => renderTraceTab());
    document.getElementById("trace-task-filter").addEventListener("change", () => renderTraceTab());
    document.getElementById("trace-stale-only").addEventListener("change", () => renderTraceTab());
    document.getElementById("trace-clear-selection").addEventListener("click", () => {
      state.selectedTraceNodeId = null;
      renderTraceTab();
    });

    document.getElementById("metrics-all-runs").addEventListener("change", (e) => {
      state.metricsAllRuns = Boolean(e.target.checked);
      reloadMetricsOnly();
    });

    window.addEventListener("resize", () => {
      if (state.activeTab === "trace") {
        renderTraceTab();
      }
    });
  }

  function applyUrlParams() {
    const params = new URLSearchParams(window.location.search);
    const doc = params.get("doc");
    if (doc) state.selectedDocKey = doc;
    const node = params.get("node");
    if (node) state.selectedTraceNodeId = node;
    const tab = params.get("tab");
    if (tab === "artifacts" || tab === "trace" || tab === "metrics") {
      switchTab(tab);
    }
  }

  document.addEventListener("DOMContentLoaded", () => {
    renderAsciiBrand();
    initMermaid();
    bindEvents();
    applyUrlParams();
    loadAllData();
  });
})();
