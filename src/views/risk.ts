/* 其他 · 风险雷达：输入代码/名称 → ST 风险结论。只做渲染与 data-* 标记，数据加载与事件分发在 main.ts。 */

import { state } from "../lib/state";
import type { RiskAnnRow, RiskFinRow, RiskStockData, RiskUniverseItem, RiskWillStHit } from "../lib/types";
import {
  riskEvaluate,
  riskEvaluate30,
  riskGaugeSVG,
  riskProfitChartSVG,
  riskRevenueChartSVG,
  riskSplitData,
  riskWarningStocks,
  riskWatchStocks,
} from "../lib/risk";
import type { RiskAnnHit, RiskEval, RiskEval30, RiskItemSev, RiskLevel, RiskWatchStock } from "../lib/risk";
import { esc, fmtMoney, fmtPct, icon, relTime } from "../lib/ui";

/* ————————————————— 常量 ————————————————— */

/** 空态与搜索行的推荐示例：覆盖「已戴帽 / 蓝筹 / 成长」三种典型。 */
const EXAMPLES: Array<{ code: string; name: string }> = [
  { code: "000010", name: "*ST美丽" },
  { code: "600519", name: "贵州茅台" },
  { code: "300750", name: "宁德时代" },
];

/** 左列四档视图：风险警示股名单 / 关注名单 / 会 ST 名单 / 判定口径说明。 */
const PANES: Array<{ key: "list" | "watch" | "willst" | "help"; label: string; hint: string }> = [
  { key: "list", label: "风险警示", hint: "全市场风险警示股名单（已戴帽），点一行直接查询" },
  { key: "watch", label: "关注", hint: "未戴帽，但财务指标已触及 / 接近财务类退市红线" },
  { key: "willst", label: "会 ST", hint: "按 30 天结论筛选：只有结论为「会 ST」的股票" },
  { key: "help", label: "规则", hint: "ST 判定口径、营收红线与评分说明" },
];

/* ————————————————— 格式化 ————————————————— */

/** YYYY-MM-DD → YYYY.MM.DD（项目日期口径）。 */
function ymdDot(ymd: string): string {
  const s = String(ymd ?? "").slice(0, 10);
  if (s.length < 10) return s || "—";
  return `${s.slice(0, 4)}.${s.slice(5, 7)}.${s.slice(8, 10)}`;
}

/** 公告标题：压掉空白后按字数截断，最后才 esc（先 esc 会切断实体）。 */
function clipTitle(title: string, limit: number): string {
  const raw = String(title ?? "").replace(/\s+/g, " ").trim();
  return esc(raw.length > limit ? `${raw.slice(0, limit)}…` : raw);
}

/** 距今多少天（公告日零点起算）；无法解析返回 null。 */
function daysAgo(ymd: string): number | null {
  const t = new Date(`${String(ymd ?? "").slice(0, 10)}T00:00:00`).getTime();
  if (!Number.isFinite(t)) return null;
  return Math.round((Date.now() - t) / 86400000);
}

/** 金额（元）→ 亿 / 万；null 显示破折号。 */
function money(v: number | null): string {
  return v === null || !Number.isFinite(v) ? "—" : fmtMoney(v);
}

/** 百分数（不带正号）。 */
function pct(v: number | null): string {
  return v === null || !Number.isFinite(v) ? "—" : fmtPct(v, 2, false);
}

/** 营收红线：3 亿 / 1 亿 / 5000 万。 */
function limitText(v: number): string {
  return money(v);
}

/* ————————————————— 语气 → class ————————————————— */

/** 判定依据语气：bad 走朱砂（sev），mid 走铜金，ok 走青瓷，na 中性，info 用铜金淡强调。 */
function sevClass(sev: RiskItemSev): string {
  if (sev === "bad") return "is-sev";
  if (sev === "mid") return "is-mid";
  if (sev === "ok") return "is-ok";
  if (sev === "info") return "is-brass";
  return "is-na";
}

/** 结论等级 class：sev / high / mid / low / na 直接对应同名语气 class。 */
function levelClass(level: RiskLevel): string {
  return `is-${level}`;
}

/** 公告命中语气（RiskAnnHit.sev 是宽 string：bad / high / mid / info / good）。 */
function hitClass(sev: string): string {
  if (sev === "bad" || sev === "high") return "is-sev";
  if (sev === "mid") return "is-mid";
  if (sev === "good") return "is-ok";
  return "is-na";
}

/** 判定明细右侧的结论词。 */
function ruleTag(sev: RiskItemSev): string {
  if (sev === "bad") return "触发";
  if (sev === "mid") return "需关注";
  if (sev === "ok") return "通过";
  return "待核查";
}

/* ————————————————— stage ————————————————— */

export function renderRiskStage(): string {
  return `${renderBar()}
  ${renderProbe()}
  ${renderSearch()}
  ${renderWorkbench()}`;
}

/**
 * 局部刷新：只重建风险雷达自己的三块（标题栏 / 搜索行 / 工作台），模块切换器原样保留。
 * 保留左列 .oh-list-body 与右列 .rk-result-body 的滚动位置，并还回搜索框的焦点与光标；
 * 不在风险雷达模块时直接跳过。
 */
export function updateRiskStage(): void {
  const root = document.getElementById("other-stage");
  const scroll = root?.querySelector<HTMLElement>(".oh-scroll");
  if (!scroll || scroll.dataset.stageModule !== "risk") return;
  const listTop = scroll.querySelector<HTMLElement>(".oh-list-body")?.scrollTop ?? 0;
  const panelTop = scroll.querySelector<HTMLElement>(".rk-result-body")?.scrollTop ?? 0;
  const active = document.activeElement;
  const input = active instanceof HTMLInputElement ? active : null;
  const focusedId = input?.id ?? "";
  const caret = input?.selectionStart ?? null;
  const template = document.createElement("template");
  template.innerHTML = renderRiskStage();
  const keeper = scroll.querySelector<HTMLElement>(".oh-module-switch");
  for (const child of Array.from(scroll.children)) {
    if (child !== keeper) child.remove();
  }
  scroll.append(...Array.from(template.content.children));
  const list = scroll.querySelector<HTMLElement>(".oh-list-body");
  if (list) list.scrollTop = listTop;
  const panel = scroll.querySelector<HTMLElement>(".rk-result-body");
  if (panel) panel.scrollTop = panelTop;
  if (!focusedId) return;
  const again = scroll.querySelector<HTMLInputElement>(`#${focusedId}`);
  if (!again) return;
  again.focus();
  if (caret !== null && again.type === "text") again.setSelectionRange(caret, caret);
}

/* ————————————————— 标题栏 ————————————————— */

function renderBar(): string {
  const universe = state.riskUniverse;
  const warnRows = riskWarningStocks(universe);
  const watchCount = riskWatchStocks(universe, state.riskUniverseReportDate).length;
  const at = state.riskUniverseAt;
  const loaded = universe.length > 0;
  const busy = state.riskUniverseLoading;
  const listValue = loaded ? String(warnRows.length) : busy ? "读取中" : "—";
  const sync = loaded ? `全市场 ${universe.length} 只` : busy ? "名单读取中…" : "名单未拉取";

  const metric = (label: string, value: string, unit: string, title: string, pending: boolean): string =>
    `<div class="oh-metric" title="${esc(title)}">
      <span>${label}</span>
      <span class="oh-metric-value"><b${pending ? ` class="is-pending"` : ""}>${value}</b>${unit ? `<em>${unit}</em>` : ""}</span>
    </div>`;

  return `<div class="oh-bar rk-bar">
    <div class="oh-bar-copy">
      <h2>风险雷达</h2>
      <p><span class="oh-kicker rk-kicker">ST 预警</span>输入代码 / 名称，看它离 ST 有多远</p>
    </div>
    <div class="oh-metrics">
      ${metric("风险警示股", listValue, loaded ? "只" : "", loaded ? `名单里共 ${warnRows.length} 只风险警示股，全市场 ${universe.length} 只` : "全市场名单尚未就绪", !loaded)}
      ${metric("关注名单", loaded ? String(watchCount) : busy ? "读取中" : "—", loaded ? "只" : "", "未戴帽、但财务指标已触及 / 接近红线的关注名单", !loaded)}
      ${metric("名单更新", at ? relTime(at) : busy ? "读取中" : "—", "", "风险警示股名单的拉取时间，本地 TTL 12 小时", !at)}
    </div>
    <div class="oh-bar-actions">
      <span class="oh-sync">${esc(sync)}</span>
      <button class="chip oh-refresh rk-probe-btn ${state.riskProbing ? "is-busy" : ""}" data-risk-probe title="检测三路公开数据源是否可用（财务指标 / 披露日历 / 公告）">
        ${icon("activity", 12)}<span>${state.riskProbing ? "自检中" : "自检"}</span>
      </button>
    </div>
  </div>`;
}

/** 数据源自检结果：三路各一条，失败项补一行原因。 */
function renderProbe(): string {
  const probe = state.riskProbe;
  if (!probe || !probe.length) {
    if (!state.riskProbing) return "";
    return `<div class="rk-probe">
      <span class="rk-probe-label">数据源自检</span>
      <span class="rk-probe-item is-na"><span class="rk-probe-name">检测中…</span></span>
    </div>`;
  }
  const items = probe.map(
    (item) =>
      `<span class="rk-probe-item ${item.ok ? "is-ok" : "is-sev"}" title="${esc(item.note)}"><i class="rk-probe-dot"></i><span class="rk-probe-name">${esc(item.name)}</span><span class="rk-probe-ms rk-num">${Math.round(item.ms)}ms</span></span>`,
  );
  const failed = probe.filter((item) => !item.ok && item.note);
  return `<div class="rk-probe">
    <span class="rk-probe-label">数据源自检</span>
    ${items.join("")}
    ${failed.map((item) => `<span class="rk-probe-note">${esc(item.name)}：${esc(item.note)}</span>`).join("")}
  </div>`;
}

/* ————————————————— 搜索行 ————————————————— */

function renderSearch(): string {
  const busy = state.riskLoading;
  const examples = EXAMPLES.map(
    (item) =>
      `<button class="chip rk-example" data-risk-code="${esc(item.code)}" title="直接查询 ${esc(item.name)}"><span class="rk-ex-code rk-num">${esc(item.code)}</span><span class="rk-ex-name">${esc(item.name)}</span></button>`,
  ).join("");
  return `<div class="rk-search">
    <div class="rk-field">
      ${icon("search", 14, "rk-field-icon")}
      <input id="rk-q" class="rk-input" type="text" inputmode="search" autocomplete="off" spellcheck="false" aria-label="股票代码或名称" placeholder="输入代码或名称，如 600519 / 贵州茅台" value="${esc(state.riskQuery)}" />
      <div class="rk-sugg" id="rk-sugg" role="listbox" aria-label="股票联想"></div>
    </div>
    <button class="chip rk-go ${busy ? "is-busy" : ""}" data-risk-query title="查询这只票的 ST 风险">${icon("radar", 13)}<span>${busy ? "查询中" : "查询"}</span></button>
    <div class="rk-examples">
      <span class="rk-examples-label">示例</span>
      ${examples}
    </div>
  </div>`;
}

/* ————————————————— 工作台 ————————————————— */

function renderWorkbench(): string {
  return `<div class="oh-workbench rk-workbench">${renderListColumn()}${renderPanelColumn()}</div>`;
}

function renderListColumn(): string {
  const help = state.riskPane === "help";
  const body =
    state.riskPane === "help"
      ? renderHelp()
      : state.riskPane === "watch"
        ? renderWatchList()
        : state.riskPane === "willst"
          ? renderWillStList()
          : renderWarnList();
  return `<div class="oh-col oh-list-col rk-list-col">
    ${renderListHead(help)}
    <div class="oh-list-body">${body}</div>
  </div>`;
}

function renderListHead(help: boolean): string {
  const tabs = PANES.map(
    (pane) =>
      `<button role="tab" aria-selected="${pane.key === state.riskPane}" class="${pane.key === state.riskPane ? "active" : ""}" data-risk-pane="${pane.key}" title="${pane.hint}">${pane.label}</button>`,
  ).join("");
  return `<div class="oh-col-head rk-list-head">
    <div class="seg rk-panes" role="tablist" aria-label="风险雷达左列">${tabs}</div>
    ${
      help
        ? `<span class="oh-col-note">判定口径</span>`
        : `<input id="rk-filter" class="rk-filter" type="text" autocomplete="off" spellcheck="false" aria-label="过滤风险警示股" placeholder="过滤名称 / 代码" value="${esc(state.riskFilter)}" />`
    }
  </div>`;
}

function renderWarnList(): string {
  const universe = state.riskUniverse;
  if (!universe.length) {
    if (state.riskUniverseLoading) return renderListSkeleton();
    if (state.riskUniverseError) {
      return `<div class="oh-empty is-error">
        <b>名单未加载</b>
        <span>${esc(state.riskUniverseError)}</span>
        <button class="chip" data-risk-retry-uni>${icon("refresh", 12)}<span>重试</span></button>
      </div>`;
    }
    return `<div class="oh-empty">
      <b>名单尚未拉取</b>
      <span>风险警示股名单需要先拉取一次全市场股票池（本地缓存 12 小时）。也可以直接在上方搜索代码查单只票。</span>
      <button class="chip" data-risk-retry-uni>${icon("refresh", 12)}<span>拉取名单</span></button>
    </div>`;
  }
  const rows = riskWarningStocks(universe);
  const keyword = state.riskFilter.trim();
  const kw = keyword.toUpperCase();
  const matched = kw ? rows.filter((row) => row.code.includes(keyword) || row.name.toUpperCase().includes(kw)) : rows;
  if (!matched.length) {
    return `<div class="oh-empty">
      <b>没有匹配的风险警示股</b>
      <span>过滤词「${esc(keyword)}」没有命中名单里的 ${rows.length} 只风险警示股，换个名称片段或代码再试。</span>
    </div>`;
  }
  const cap = 500;
  const visible = matched.slice(0, cap);
  const note =
    matched.length > cap
      ? `<div class="rk-list-note">仅显示前 ${cap} 只（共 ${matched.length} 只），可用上方过滤词缩小范围。</div>`
      : "";
  return `${visible.map(renderWarnItem).join("")}${note}`;
}

function renderWarnItem(row: RiskUniverseItem): string {
  const active = row.code === state.riskCode ? " is-active" : "";
  return `<button class="oh-row rk-item${active}" data-risk-code="${esc(row.code)}" title="查询 ${esc(row.name)} 的 ST 风险">
    <span class="oh-row-main">
      <span class="oh-row-name">${esc(row.name)}</span>
      <span class="oh-row-sub"><span class="oh-code">${esc(row.code)}</span>${row.market ? ` · ${esc(row.market)}` : ""}</span>
    </span>
    <span class="oh-row-num">${icon("chevronRight", 13)}</span>
  </button>`;
}

function renderWatchList(): string {
  const universe = state.riskUniverse;
  if (!universe.length) {
    if (state.riskUniverseLoading) return renderListSkeleton();
    if (state.riskUniverseError) {
      return `<div class="oh-empty is-error">
        <b>关注名单未加载</b>
        <span>${esc(state.riskUniverseError)}</span>
        <button class="chip" data-risk-retry-uni>${icon("refresh", 12)}<span>重试</span></button>
      </div>`;
    }
    return `<div class="oh-empty">
      <b>关注名单尚未拉取</b>
      <span>关注名单需要先拉取一次全市场股票池（本地缓存 12 小时）。也可以直接在上方搜索代码查单只票。</span>
      <button class="chip" data-risk-retry-uni>${icon("refresh", 12)}<span>拉取名单</span></button>
    </div>`;
  }
  const rows = riskWatchStocks(state.riskUniverse, state.riskUniverseReportDate);
  const keyword = state.riskFilter.trim();
  const kw = keyword.toUpperCase();
  const matched = kw ? rows.filter((row) => row.code.includes(keyword) || row.name.toUpperCase().includes(kw)) : rows;
  if (!matched.length) {
    return `<div class="oh-empty">
      <b>没有匹配的关注股</b>
      <span>过滤词「${esc(keyword)}」没有命中关注名单里的 ${rows.length} 只股票，换个名称片段或代码再试。</span>
    </div>`;
  }
  const period = state.riskUniverseReportDate
    ? `按 ${esc(state.riskUniverseReportDate)} 报告期年化推算`
    : "按最新报告期年化推算";
  const note = `<div class="rk-list-note">未戴帽 · ${period} —— 净利润为负且年化营收低于红线 / 每股净资产为负 / 亏损且年化营收低于红线 1.25 倍。仅为财务数据的机械推算，不是交易所名单。</div>`;
  return `${note}${matched.map(renderWatchItem).join("")}`;
}

function renderWillStList(): string {
  const universe = state.riskUniverse;
  if (!universe.length) {
    if (state.riskUniverseLoading) return renderListSkeleton();
    if (state.riskUniverseError) {
      return `<div class="oh-empty is-error">
        <b>会 ST 名单未加载</b>
        <span>${esc(state.riskUniverseError)}</span>
        <button class="chip" data-risk-retry-uni>${icon("refresh", 12)}<span>重试</span></button>
      </div>`;
    }
    return `<div class="oh-empty">
      <b>会 ST 名单尚未拉取</b>
      <span>会 ST 名单需要先拉取一次全市场股票池（本地缓存 12 小时）。也可以直接在上方搜索代码查单只票。</span>
      <button class="chip" data-risk-retry-uni>${icon("refresh", 12)}<span>拉取名单</span></button>
    </div>`;
  }
  if (state.riskWillSt === null) {
    if (state.riskWillStLoading) {
      const progress = state.riskWillStProgress;
      const progressText =
        progress === null
          ? "正在准备…"
          : progress.phase === "scan"
            ? "正在扫描全市场公告候选…"
            : `正在逐只核实 30 天结论 ${progress.done} / ${progress.total}…`;
      return `<div class="oh-empty">
        <b>正在按 30 天结论筛选「会 ST」…</b>
        <span>${progressText}</span>
      </div>`;
    }
    if (state.riskWillStError) {
      return `<div class="oh-empty is-error">
        <b>会 ST 筛选失败</b>
        <span>${esc(state.riskWillStError)}</span>
        <button class="chip" data-risk-willst-scan>${icon("refresh", 12)}<span>重试</span></button>
      </div>`;
    }
    return `<div class="oh-empty">
      <b>会 ST 名单还没筛选</b>
      <span>把关注名单 + 近期公告命中（立案 / 处罚）的候选逐只跑 30 天结论，只留结论为「会 ST」的股票。</span>
      <button class="chip" data-risk-willst-scan>${icon("radar", 12)}<span>开始筛选</span></button>
    </div>`;
  }
  const all = state.riskWillSt;
  const keyword = state.riskFilter.trim();
  const kw = keyword.toUpperCase();
  const rows = kw ? all.filter((row) => row.code.includes(keyword) || row.name.toUpperCase().includes(kw)) : all;
  if (!rows.length) {
    if (!kw) {
      return `<div class="oh-empty"><b>没有结论为「会 ST」的股票</b><span>已按 30 天结论（含公告关键词、案件状态）逐只筛过候选，目前没有命中。</span></div>`;
    }
    return `<div class="oh-empty">
      <b>没有匹配的会 ST 股</b>
      <span>过滤词「${esc(keyword)}」没有命中会 ST 名单里的 ${all.length} 只股票，换个名称片段或代码再试。</span>
    </div>`;
  }
  const note = `<div class="rk-list-note">按 30 天结论筛选：只保留结论是「会 ST」的股票（「未判决即视为会 ST」：立案未结案 / 已收事先告知书）。不是关注名单的照搬。共 ${rows.length} 只。</div>`;
  const rescan = `<div class="rk-list-note"><button class="chip" data-risk-willst-scan title="重新筛选会 ST 名单">${icon("refresh", 12)}<span>重新筛选</span></button></div>`;
  return `${note}${rescan}${rows.map(renderWillStHit).join("")}`;
}

function renderWillStHit(row: RiskWillStHit): string {
  const active = row.code === state.riskCode ? " is-active" : "";
  return `<button class="oh-row rk-item${active}" data-risk-code="${esc(row.code)}" title="查询 ${esc(row.name)} 的 ST 风险">
    <span class="oh-row-main">
      <span class="oh-row-name">${esc(row.name)}</span>
      <span class="oh-row-sub"><span class="oh-code">${esc(row.code)}</span>${row.market ? ` · ${esc(row.market)}` : ""}</span>
    </span>
    <span class="rk-wtags"><i class="rk-wtag is-sev">会 ST</i><span class="rk-wscore">${row.score}分</span></span>
    <span class="oh-row-num">${icon("chevronRight", 13)}</span>
  </button>`;
}

function renderWatchItem(row: RiskWatchStock): string {
  const active = row.code === state.riskCode ? " is-active" : "";
  const tags = row.reasons
    .map((reason) => `<i class="rk-wtag ${reason === "接近红线" ? "is-mid" : "is-sev"}">${esc(reason)}</i>`)
    .join("");
  return `<button class="oh-row rk-item${active}" data-risk-code="${esc(row.code)}" title="查询 ${esc(row.name)} 的 ST 风险">
    <span class="oh-row-main">
      <span class="oh-row-name">${esc(row.name)}</span>
      <span class="oh-row-sub"><span class="oh-code">${esc(row.code)}</span>${row.market ? ` · ${esc(row.market)}` : ""}</span>
    </span>
    <span class="rk-wtags">${tags}</span>
    <span class="oh-row-num">${icon("chevronRight", 13)}</span>
  </button>`;
}

function renderListSkeleton(): string {
  const row = `<div class="oh-sk-row"><span class="sk sk-metric"></span><span class="sk sk-index"></span></div>`;
  return row.repeat(9);
}

/* ————————————————— 左列 · 规则说明 ————————————————— */

function renderHelp(): string {
  return `<div class="rk-help">
    <p class="rk-help-lead">风险雷达只做一件事：把「未来 30 天会不会被 ST」拆成可以核对的条件，逐条给出证据。分数是本工具自建的评分，不是交易所评级，也不构成投资建议。</p>
    <section class="rk-help-sec">
      <h4>财务类退市风险警示（*ST）</h4>
      <ul class="rk-help-list">
        <li>最近一个会计年度：净利润（扣非前后孰低）为负 <em>且</em> 营业收入低于板块门槛</li>
        <li>最近一个会计年度：期末净资产为负值</li>
        <li>财务会计报告被出具无法表示意见或否定意见的审计报告</li>
      </ul>
    </section>
    <section class="rk-help-sec">
      <h4>营业收入红线</h4>
      <ul class="rk-help-kv">
        <li><span>沪深主板</span><span class="rk-num">3 亿元</span></li>
        <li><span>创业板 / 科创板</span><span class="rk-num">1 亿元</span></li>
        <li><span>北交所</span><span class="rk-num">5000 万元</span></li>
      </ul>
    </section>
    <section class="rk-help-sec">
      <h4>其他风险警示（ST）</h4>
      <ul class="rk-help-list">
        <li>内部控制被出具否定意见或存在重大缺陷</li>
        <li>资金占用、违规担保未在期限内解决</li>
        <li>信息披露或规范运作存在重大缺陷，被交易所认定</li>
        <li>生产经营活动受严重影响、主要银行账号被冻结等情形</li>
      </ul>
    </section>
    <section class="rk-help-sec">
      <h4>关注名单怎么来</h4>
      <p>先从全市场剔除已戴帽的（风险警示板 / 简称 ST），再按最新报告期的财务数据机械筛选：① 归母净利润为负且年化营收低于板块红线（「年化触线」）；② 每股净资产为负（「净资产为负」）；③ 亏损且年化营收低于红线 1.25 倍（「接近红线」）。年化系数：一季报 ×4、中报 ×2、三季报 ×4/3、年报 ×1。名单只是公开财务数据的推算，不是交易所名单。「会 ST」页签不是关注名单的子集：它把关注名单 + 近期公告命中立案 / 处罚关键词的候选逐只跑 30 天结论，只留下结论为「会 ST」的股票（「未判决即视为会 ST」：立案未结案 / 已收事先告知书）。</p>
    </section>
    <section class="rk-help-sec">
      <h4>未来 30 天窗口</h4>
      <ul class="rk-help-list">
        <li>近 30 天是否已有「实施风险警示」类公告（命中直接判会 ST）</li>
        <li>未来 30 天是否有年报披露：已触及组合指标的票要立即复核</li>
        <li>近 90 天是否出现「可能被实施 / 可能被终止上市」提示</li>
        <li>信息披露违规：立案未结案、已收事先告知书 → 视为加速器</li>
      </ul>
    </section>
    <section class="rk-help-sec">
      <h4>公告关键词</h4>
      <p>扫描最近 100 条公告标题，命中退市风险警示、立案调查、行政处罚、内控非标、资金占用等关键词时给出提示。同一标题只归入权重最高的一类；针对个人或子公司、以及已结案的事项不计入结论，只放到「另有 N 条公告要提醒你」。</p>
    </section>
    <p class="rk-help-note">数据来自东方财富公开接口，财务口径以定期报告为准；公告标题此处按宽度截断，判断前请到交易所网站核对原文。风险警示的最终认定权在交易所。</p>
  </div>`;
}

/* ————————————————— 右列 · 状态分发 ————————————————— */

function renderPanelColumn(): string {
  const refreshing = state.riskData !== null && state.riskLoading;
  const refreshingName = state.riskData ? state.riskData.name || state.riskData.code : "";
  return `<div class="oh-col rk-panel-col"><div class="oh-panel-body rk-result-body">${renderResult()}</div>${
    refreshing
      ? `<div class="rk-refreshing" role="status">${icon("activity", 12)}<span>正在刷新 ${esc(refreshingName)}…</span></div>`
      : ""
  }</div>`;
}

function renderResult(): string {
  const data = state.riskData;
  if (!data) {
    if (state.riskLoading) return renderSkeleton();
    if (state.riskError) return renderErrorBlock();
    return renderHero();
  }
  const ev = riskEvaluate(data);
  const ev30 = riskEvaluate30(data, ev);
  const split = riskSplitData(data);
  const parts: string[] = [];
  if (state.riskError) parts.push(renderErrorBlock());
  parts.push(renderVerdict(data, ev30));
  parts.push(renderIdentity(data, ev));
  parts.push(renderReasons(ev30));
  parts.push(renderWinpill(ev30));
  parts.push(renderWatch(data, ev, ev30));
  parts.push(renderMidCard(ev));
  parts.push(renderChartCard(ev, split.annual));
  parts.push(renderAnnCard(data, ev, split.announcements));
  return parts.join("");
}

/** 空态：还没查过任何股票。 */
function renderHero(): string {
  const examples = EXAMPLES.map(
    (item) =>
      `<button class="chip rk-example" data-risk-code="${esc(item.code)}" title="查询 ${esc(item.name)}"><span class="rk-ex-code rk-num">${esc(item.code)}</span><span class="rk-ex-name">${esc(item.name)}</span></button>`,
  ).join("");
  return `<div class="rk-hero">
    ${icon("radar", 34, "rk-hero-mark")}
    <h3 class="rk-hero-title">输入股票代码，看它离 ST 有多远</h3>
    <p class="rk-hero-desc">查一只票「未来 30 天会不会被 ST」的结论、下一份年报的中期风险评分，以及逐条可核的判定依据、财务走势与公告风险信号。左边常驻风险警示 / 关注 / 会 ST 三份名单，可以当参照物。</p>
    <div class="rk-hero-chips">${examples}</div>
    <p class="rk-hero-note">结论来自公开财务数据与公告关键词的推断，不是交易所的认定结果。</p>
  </div>`;
}

/** 加载态：结果区骨架（观感对齐 .sk 的 shimmer）。 */
function renderSkeleton(): string {
  const card = `<div class="rk-skel-card">
    <span class="sk rk-sk rk-sk-lg"></span>
    <span class="sk rk-sk"></span>
    <span class="sk rk-sk"></span>
    <span class="sk rk-sk rk-sk-sm"></span>
  </div>`;
  return `<div class="rk-skel">${card.repeat(3)}</div>`;
}

/** 错误态：朱砂细边 + 消息 + 重试。 */
function renderErrorBlock(): string {
  return `<div class="rk-error">
    <span class="rk-error-icon">${icon("alert", 16)}</span>
    <div class="rk-error-copy">
      <span class="rk-error-title">查询失败</span>
      <span>${esc(state.riskError ?? "数据源没有返回这只票的素材，可稍后重试。")}</span>
    </div>
    <button class="chip rk-error-retry" data-risk-retry title="重新查询">${icon("refresh", 12)}<span>重试</span></button>
  </div>`;
}

/* ————————————————— 右列 · 结果 ————————————————— */

function renderVerdict(data: RiskStockData, ev30: RiskEval30): string {
  const meta = [
    `参考分 <span class="rk-num">${ev30.score}</span>/100`,
    `近 30 天公告 <span class="rk-num">${ev30.last30Count}</span> 条`,
    `近 90 天 <span class="rk-num">${ev30.last90Count}</span> 条`,
    `抓取于 ${relTime(data.fetchedAt)}`,
  ];
  return `<div class="rk-verdict ${levelClass(ev30.level)}">
    <div class="rk-vd-copy">
      <span class="rk-vd-kicker">结论 · 未来 30 天（<span class="rk-num">${ymdDot(ev30.from)}</span> 至 <span class="rk-num">${ymdDot(ev30.to)}</span>）</span>
      <span class="rk-vd-big">${esc(ev30.big)}</span>
      <div class="rk-vd-text">${ev30.verdict}</div>
      <div class="rk-vd-foot">
        ${meta.map((item) => `<span>${item}</span>`).join("")}
        ${data.source === "cache" ? `<i class="rk-vd-tag">缓存</i>` : ""}
        <button class="chip rk-vd-refresh" data-risk-refresh title="忽略 30 分钟缓存，强制重新抓取 ${esc(data.name || data.code)} 的素材">${icon("refresh", 12)}<span>强制刷新</span></button>
      </div>
    </div>
    <div class="rk-vd-gauge">${riskGaugeSVG(ev30.score, ev30.level)}</div>
  </div>`;
}

function renderIdentity(data: RiskStockData, ev: RiskEval): string {
  const riskBoard = data.market.includes("风险警示板");
  const badge = ev.star
    ? `<span class="rk-id-badge is-sev">*ST · 退市风险警示</span>`
    : ev.stNow
      ? `<span class="rk-id-badge is-sev">ST · 其他风险警示</span>`
      : `<span class="rk-id-badge is-ok">正常交易</span>`;
  const period = ev.fin.periodName || ymdDot(ev.fin.periodDate);
  return `<div class="rk-id">
    <h3 class="rk-id-name">${esc(data.name || data.code)}</h3>
    <span class="rk-id-code rk-num">${esc(data.code)}</span>
    <span class="rk-id-board">${esc(ev.board.name)}${riskBoard ? " · 风险警示板" : ""}</span>
    ${badge}
    <span class="rk-id-limit">营收红线 <span class="rk-num">${limitText(ev.board.limit)}</span></span>
    <span class="rk-id-period">数据截至 <span class="rk-num">${esc(period)}</span></span>
  </div>`;
}

function renderReasons(ev30: RiskEval30): string {
  if (!ev30.reasons.length) return "";
  // text 来自 lib/risk.ts 的文案（允许 <b>，外部标题已在规则层转义），不要二次 esc。
  const items = ev30.reasons
    .map(
      (item) => `<div class="rk-reason ${sevClass(item.sev)}">
      <i class="rk-reason-dot"></i>
      <span class="rk-reason-text">${item.text}</span>
    </div>`,
    )
    .join("");
  return `<div class="rk-reasons">
    <span class="rk-sechead">判断依据</span>
    ${items}
  </div>`;
}

function renderWinpill(ev30: RiskEval30): string {
  const next = ev30.next;
  if (!next) {
    return `<div class="rk-winpill is-na">
      <span class="rk-winpill-k">下一份定期报告</span>
      <span class="rk-winpill-v">未取到预约披露日期</span>
    </div>`;
  }
  const when = next.days >= 0 ? `${next.days} 天后` : `已过 ${Math.abs(next.days)} 天`;
  return `<div class="rk-winpill">
    <span class="rk-winpill-k">下一份定期报告</span>
    <span class="rk-winpill-v">${esc(next.name)} · ${next.estimated ? "预约日未公布，法定截止" : "预约"} <span class="rk-num">${ymdDot(next.date)}</span>（${when}）</span>
  </div>`;
}

/** 未戴帽时才提示「另有 N 条」：这些公告看得到但不进结论。 */
function renderWatch(data: RiskStockData, ev: RiskEval, ev30: RiskEval30): string {
  if (ev.stNow || !ev30.watch.length) return "";
  const items = ev30.watch
    .map(
      (item) => `<button class="rk-watch-item" data-risk-code="${esc(data.code)}" title="重新查询 ${esc(data.name || data.code)}">
      <span class="rk-watch-date rk-num">${ymdDot(item.date)}</span>
      <span class="rk-watch-copy">
        <span class="rk-watch-text">${clipTitle(item.title, 46)}</span>
        <span class="rk-watch-note">${item.note}</span>
      </span>
    </button>`,
    )
    .join("");
  return `<div class="rk-watch">
    <div class="rk-watch-head">${icon("alert", 12)}<span>另有 ${ev30.watch.length} 条公告要提醒你（不构成公司 ST，不计入上面的结论）</span></div>
    ${items}
  </div>`;
}

/* ————————————————— 右列 · 中期风险卡 ————————————————— */

function renderMidCard(ev: RiskEval): string {
  const fin = ev.fin;
  const equity = fin.eqP ?? fin.eqA;
  const overDebt = fin.debtRatio !== null && fin.debtRatio > 85;
  const metric = (title: string, value: string, note: string, tone: string): string =>
    `<div class="rk-metric">
      <span class="rk-metric-k">${title}</span>
      <span class="rk-metric-v ${tone}"><span class="rk-num">${value}</span></span>
      <span class="rk-metric-n">${note}</span>
    </div>`;
  const metrics = [
    metric(
      `营业收入（${esc(fin.yearA)} 年报）`,
      money(fin.revA),
      `红线 ${limitText(ev.board.limit)}`,
      fin.revA !== null && fin.revA < ev.board.limit ? "is-sev" : "is-ok",
    ),
    metric(
      "归母净利润（年报）",
      money(fin.npA),
      `扣非 ${money(fin.kfA)}`,
      fin.npA !== null && fin.npA < 0 ? "is-sev" : "is-ok",
    ),
    metric(
      "归母净资产",
      money(equity),
      fin.eqP !== null ? esc(fin.periodName) : `${esc(fin.yearA)} 年报`,
      equity !== null && equity < 0 ? "is-sev" : "is-ok",
    ),
    metric("资产负债率", pct(fin.debtRatio), overDebt ? "偏高" : "正常区间", overDebt ? "is-sev" : "is-ok"),
  ].join("");
  const rules = ev.rules
    .map(
      (rule) => `<div class="rk-rule ${sevClass(rule.sev)}">
      <i class="rk-rule-dot"></i>
      <div class="rk-rule-copy">
        <span class="rk-rule-t">${rule.title}</span>
        <span class="rk-rule-d">${rule.detail}</span>
      </div>
      <span class="rk-rule-tag">${ruleTag(rule.sev)}</span>
    </div>`,
    )
    .join("");
  return `<div class="rk-card">
    <div class="rk-card-head">
      <span class="rk-card-title">中期风险（下一份年报）</span>
      <span class="rk-card-tail">综合评分 <span class="rk-num ${levelClass(ev.level)}">${ev.score}</span>/100 · ${esc(ev.label)}</span>
    </div>
    <div class="rk-headline">${ev.headline}</div>
    <div class="rk-metrics">${metrics}</div>
    <span class="rk-sechead">判定明细（逐条可核）</span>
    <div class="rk-rules">${rules}</div>
  </div>`;
}

/* ————————————————— 右列 · 财务走势卡 ————————————————— */

function renderChartCard(ev: RiskEval, annual: RiskFinRow[]): string {
  // 图表要求时间升序；不依赖 lib 的排序约定，自己归一化后取最近 6 期。
  const rows = [...annual].sort((a, b) => a.reportDate.localeCompare(b.reportDate)).slice(-6);
  const body = rows.length
    ? `<div class="rk-charts">
      <div class="rk-chart">
        <div class="rk-chart-head">
          <span class="rk-chart-title">营业收入 vs 红线</span>
          <span class="rk-chart-note">柱体低于虚线即跌破营收门槛</span>
        </div>
        <div class="rk-chart-svg">${riskRevenueChartSVG(rows, ev.board.limit)}</div>
        <div class="rk-legend">
          <span class="rk-legend-item is-rev"><i></i>营业收入</span>
          <span class="rk-legend-item is-limit"><i></i>营收红线 ${limitText(ev.board.limit)}</span>
        </div>
      </div>
      <div class="rk-chart">
        <div class="rk-chart-head">
          <span class="rk-chart-title">净利润 / 扣非净利润</span>
          <span class="rk-chart-note">零轴以下为亏损</span>
        </div>
        <div class="rk-chart-svg">${riskProfitChartSVG(rows)}</div>
        <div class="rk-legend">
          <span class="rk-legend-item is-np"><i></i>归母净利润</span>
          <span class="rk-legend-item is-kcf"><i></i>扣非净利润</span>
        </div>
      </div>
    </div>`
    : `<div class="rk-empty">暂无足够年报数据，无法绘制走势。</div>`;
  return `<div class="rk-card">
    <div class="rk-card-head">
      <span class="rk-card-title">财务走势</span>
      <span class="rk-card-tail">最近 ${rows.length} 个年报</span>
    </div>
    ${body}
  </div>`;
}

/* ————————————————— 右列 · 公告风险信号卡 ————————————————— */

function renderAnnCard(data: RiskStockData, ev: RiskEval, announcements: RiskAnnRow[]): string {
  const hits = ev.hits.length
    ? ev.hits.map((hit) => renderHit(ev, hit)).join("")
    : `<div class="rk-empty">最近 100 条公告中未命中风险警示类关键词。公告窗口通常覆盖近 3–12 个月，仍建议到交易所网站核对历史公告。</div>`;
  const recent = announcements.slice(0, 10);
  const rows = recent.length
    ? recent
        .map((item) => {
          const ago = daysAgo(item.date);
          const fresh = ago !== null && ago >= 0 && ago <= 30;
          return `<div class="rk-ann">
        <span class="rk-ann-date rk-num">${ymdDot(item.date)}</span>
        <span class="rk-ann-title">${clipTitle(item.title, 42)}</span>
        ${fresh ? `<i class="rk-ann-fresh">30天内</i>` : ""}
      </div>`;
        })
        .join("")
    : `<div class="rk-empty">未取到公告列表（可能为接口限流），可稍后重试。</div>`;
  return `<div class="rk-card">
    <div class="rk-card-head">
      <span class="rk-card-title">公告风险信号</span>
      <span class="rk-card-tail">扫描最近 ${data.announcements.length} 条公告</span>
    </div>
    <div class="rk-hits">${hits}</div>
    <span class="rk-sechead">近期公告（按时间倒序）</span>
    <div class="rk-anns">${rows}</div>
  </div>`;
}

function renderHit(ev: RiskEval, hit: RiskAnnHit): string {
  const items = hit.items
    .map(
      (item) => `<span class="rk-hit-item">
        <span class="rk-hit-date rk-num">${ymdDot(item.date)}</span>
        <span class="rk-hit-text">${clipTitle(item.title, 34)}</span>
      </span>`,
    )
    .join("");
  return `<div class="rk-hit ${hitClass(hit.sev)}">
    <span class="rk-hit-label">${esc(hit.label)}${caseTag(ev, hit)}</span>
    <div class="rk-hit-items">${items}</div>
  </div>`;
}

/** 立案调查 / 行政处罚在标题旁补一个小状态标（已结案不进结论）。 */
function caseTag(ev: RiskEval, hit: RiskAnnHit): string {
  if (hit.ruleId === "probe") {
    const st = ev.caseSt.state;
    if (st === "closed") return `<i class="rk-ctag is-ok">已结案</i>`;
    if (st === "notice") return `<i class="rk-ctag is-mid">已告知 · 未决定</i>`;
    return `<i class="rk-ctag is-sev">未结案</i>`;
  }
  if (hit.ruleId === "penalty") return `<i class="rk-ctag is-ok">已判决</i>`;
  return "";
}
