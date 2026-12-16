/* 风险雷达 · 规则引擎
 *
 * 纯函数实现：无 DOM、无 window、不读全局 state；唯一的对外部世界的依赖是「读时钟」，
 * 且集中在 nowMs() 一处，便于将来注入固定时间做回归验证。
 *
 * 规则口径来自 docs/RISK_RADAR_CONTRACT.md 第 3.4 节，逐条移植自 docs/ST风险雷达.html 的
 * boardOf() / scanAnn() / caseStatus() / scanWatch() / monthsOf() / evaluate() / evaluate30()
 * / chartRevenue() / chartProfit() / gaugeSVG()。
 *
 * 与参考实现的三点差异（契约要求，不改变判定口径）：
 * 1) 入参改成 Risk* 类型（RiskStockData / RiskFinRow …），不再依赖抓取期的东财原始字段名；
 * 2) SVG 颜色一律用 CSS 变量（var(--up) / var(--brass) …），文字样式交给 class="rk-gt"，
 *    深浅两套主题共用同一段字符串；
 * 3) 公告标题统一先剥掉「证券简称:」前缀再匹配规则，写进文案时做 HTML 转义（文案本身允许 <b>）。
 *
 * 数据顺序约定：入参 data.annual / data.periods / data.announcements 实际是「新 → 旧」，
 * 但本文件的函数都不依赖入参顺序，内部自行排序（riskSplitData 额外返回升序，供图表直接使用）。
 */

import type {
  RiskAnnRow,
  RiskAppointRow,
  RiskFinRow,
  RiskStockData,
  RiskUniverseItem,
} from "./types";

/* ==========================================================================
   1. 对外类型（契约 3.1）
   ========================================================================== */

export type RiskLevel = "sev" | "high" | "mid" | "low" | "na";

/** 逐条判定依据 */
export type RiskItemSev = "bad" | "mid" | "ok" | "na" | "info";

export interface RiskRule {
  key: string;
  title: string;
  detail: string;
  sev: RiskItemSev;
}

export interface RiskBoard {
  /** 「沪市主板」「创业板」「科创板」「北交所」… */
  name: string;
  /** 营收红线（元） */
  limit: number;
}

/** 中期风险（下一份年报）评估结果 */
export interface RiskEval {
  score: number; // 0–100
  level: RiskLevel;
  label: string; // 「极高风险」/「高风险」/「中风险」/「低风险」
  headline: string; // 一句话结论文案（可含 <b>）
  rules: RiskRule[];
  board: RiskBoard;
  /** 是否已在风险警示状态 */
  stNow: boolean;
  /** 是否 *ST */
  star: boolean;
  /** 财务快照，供指标卡使用 */
  fin: RiskFinView;
  /** 公告命中分组 */
  hits: RiskAnnHit[];
  /** 公告案件状态 */
  caseSt: RiskCaseStatus;
}

export interface RiskFinView {
  yearA: string; // 最近年报年份
  revA: number | null;
  npA: number | null;
  kfA: number | null;
  eqA: number | null;
  revP: number | null;
  npP: number | null;
  kfP: number | null;
  eqP: number | null;
  bps: number | null;
  debtRatio: number | null;
  periodName: string; // 最新报告期名，如「2026三季报」
  periodDate: string; // YYYY-MM-DD
  isAnnual: boolean; // 最新一期是否年报
  consecLoss: number; // 连续亏损年数
}

export interface RiskAnnHit {
  ruleId: string;
  label: string;
  /** bad / high / mid / info / good */
  sev: string;
  items: RiskAnnRow[]; // 最多 3 条
}

export type RiskCaseState = "none" | "pending" | "notice" | "closed";

export interface RiskCaseStatus {
  state: RiskCaseState;
  filed: RiskAnnRow | null;
  last: RiskAnnRow | null;
}

/** 未来 30 天窗口评估 */
export interface RiskEval30 {
  score: number;
  level: RiskLevel;
  label: string; // 「已是 *ST」/「已是 ST」/「高风险」/「中风险」/「低风险」
  big: string; // 「已经是」/「会 ST」/「很可能」/「有可能」/「不会」
  verdict: string; // 一段话（可含 <b>）
  headline: string;
  reasons: Array<{ sev: RiskItemSev; text: string }>;
  from: string; // YYYY-MM-DD
  to: string; // YYYY-MM-DD
  next: RiskNextReport | null;
  last30Count: number;
  last90Count: number;
  /** 看得到但不计入结论的公告（个人被立案 / 子公司受罚 / 已结案） */
  watch: RiskWatchItem[];
}

export interface RiskNextReport {
  name: string;
  date: string;
  days: number;
  estimated: boolean;
}

export interface RiskWatchItem {
  date: string;
  title: string;
  note: string; // 可含 <b>
}

/* ==========================================================================
   2. 内部类型与常量
   ========================================================================== */

/** 公告规则的原始严重度词表（照参考实现）：sev / high 对外都映射成 bad */
type RiskAnnRuleSev = "sev" | "high" | "mid" | "info" | "good";

/** 30 天窗口内部严重度（比 RiskItemSev 多一档 sev，排序时最靠前） */
type RiskRawSev = "sev" | "high" | "mid" | "info" | "ok";

interface RiskAnnRule {
  id: string;
  re: RegExp;
  sev: RiskAnnRuleSev;
  label: string;
  w: number;
  neg?: RegExp;
}

/** 一条公告只归入优先级最高的一个类别，items 最多 3 条 */
interface RiskAnnScan {
  rule: RiskAnnRule;
  items: RiskAnnRow[];
}

interface RiskCaseAnn extends RiskAnnRow {
  /** 公告日零点的时间戳，用于「哪个更新」比较 */
  ts: number;
  /** 是否评级机构 / 受托管理人转述的关注公告（优先级低于公司自己的公告） */
  indirect: boolean;
}

/** 下一份定期报告（内部形态；对外裁剪成 RiskNextReport） */
interface RiskNextInfo {
  name: string;
  /** 报告期类型："4" 年报 / "3" 三季报 / …；按法定截止日推断时为空串（与参考实现一致） */
  type: string;
  date: string;
  days: number;
  estimated: boolean;
}

const DAY = 86400000;

/** 营收红线（元）：沪深主板 3 亿、创业板/科创板 1 亿、北交所 5000 万 */
const LIMIT_MAIN = 3e8;
const LIMIT_GEM = 1e8;
const LIMIT_BSE = 5e7;

/** 公告关键词规则表（契约 3.4，权重不可改；neg 用于排除例行披露 / 已整改 / 已结案表述） */
const RISK_ANN_RULES: RiskAnnRule[] = [
  { id: "xst", re: /(?:被|实施|将被|将被实施)(?:实施)?退市风险警示|退市风险警示的公告/, sev: "sev", label: "已被实施退市风险警示", w: 100, neg: /可能|撤销/ },
  { id: "prest", re: /可能被实施(?:退市风险警示|其他风险警示)/, sev: "high", label: "提示可能被实施风险警示", w: 30, neg: /撤销/ },
  { id: "st", re: /其他风险警示/, sev: "high", label: "涉及其他风险警示", w: 78, neg: /撤销|进展/ },
  { id: "delist", re: /可能被终止上市|终止上市的风险|退市风险提示|将被终止上市/, sev: "high", label: "退市风险提示公告", w: 32, neg: /撤销/ },
  { id: "cancel", re: /撤销(?:退市风险警示|其他风险警示)/, sev: "good", label: "撤销风险警示事项", w: -22 },

  /* —— 信息披露违规 / 规范运作类：唯一能绕开财务指标、随时「突然戴帽」的路径 —— */
  { id: "fraud", re: /(?:虚假记载|重大遗漏|误导性陈述|财务造假|欺诈发行|重大违法强制退市|重大违法退市)/, sev: "sev", label: "虚假记载 / 重大违法退市", w: 95 },
  { id: "director", re: /(?:半数以上董事|过半数董事)[^。]{0,20}(?:无法保证|不能保证)|(?:无法保证|不能保证)[^。]{0,24}(?:真实、准确、完整|真实准确完整)/, sev: "high", label: "董事无法保证定期报告真实性", w: 70 },
  { id: "penalty", re: /(?:行政处罚决定书|行政处罚事先告知书|市场禁入决定|行政处罚)/, sev: "high", label: "证监会行政处罚", w: 65, neg: /(?:整改完成|整改完毕|已缴纳|已全额缴纳)|(?:^|关于|、|；|;)(?:公司)?(?:全资|控股|参股)?子公司/ },
  { id: "ic", re: /(?:内部控制|内控)[^。]{0,24}(?:否定意见|无法表示意见|重大缺陷)|(?:否定意见|无法表示意见)[^。]{0,12}(?:内部控制|内控)/, sev: "high", label: "内控审计非标 / 重大缺陷", w: 60, neg: /(?:自我评价|评价报告|管理制度|内控制度|专项说明|已消除|整改完成|整改完毕|整改计划)/ },
  { id: "defect", re: /(?:规范运作|信息披露)[^。]{0,16}(?:重大缺陷|存在重大异常)/, sev: "high", label: "信息披露 / 规范运作重大缺陷", w: 55 },
  { id: "probe", re: /(?:立案告知书|立案调查|被中国证监会立案|涉嫌信息披露违法违规|涉嫌违法违规)/, sev: "high", label: "被证监会立案调查", w: 32, neg: /关于(?:公司)?(?:控股股东|实际控制人|股东|董事|监事|高级管理人员)[^。]{0,12}(?:收到|被)/ },
  { id: "sanction", re: /(?:公开谴责|通报批评|纪律处分|监管函|警示函|监管关注函|关注函)/, sev: "mid", label: "交易所纪律处分 / 监管函", w: 14 },
  { id: "inquiry", re: /(?:问询函|年报问询|半年报问询)/, sev: "info", label: "交易所问询函", w: 4 },

  { id: "audit", re: /(?:无法表示意见|否定意见|保留意见|非标准审计意见|非标审计)/, sev: "high", label: "审计意见非标信号", w: 30, neg: /(?:无保留意见|消除)/ },
  { id: "occupy", re: /(?:违规占用|非经营性资金占用|资金占用|违规担保|违规对外担保)/, sev: "high", label: "资金占用 / 违规担保", w: 24, neg: /(?:汇总表|专项审计说明|专项说明|情况表|往来报告|往来情况|关联方往来|防范|管理制度|不存在|已归还|已清偿|整改完成|整改完毕)/ },
  { id: "late", re: /(?:无法按期披露|延期披露|未按期披露|未在规定期限内披露|无法在法定期限内披露)/, sev: "mid", label: "定期报告披露异常", w: 16 },
  { id: "abnormal", re: /(?:股票交易异常波动|严重异常波动)/, sev: "mid", label: "股价异常波动", w: 6 },
];

/** 信息披露违规类权重：这类事项不受年报窗口约束，是「突然戴帽」的唯一通道 */
const DISC_W: Record<string, number> = { fraud: 95, director: 70, penalty: 65, ic: 60, defect: 55, probe: 32 };

const DISC_TXT: Record<string, string> = {
  fraud: "公告已出现「虚假记载 / 重大违法退市」表述。一旦证监会认定造假金额与比例达标，将直接实施退市风险警示（*ST）乃至终止上市，这一步完全不受年报窗口约束",
  director: "出现「半数以上董事无法保证定期报告真实、准确、完整」，属规范类退市风险警示情形，公司须在法定期限内改正，否则将被实施 *ST",
  penalty: "已收到《行政处罚决定书》。若处罚认定年报存在虚假记载，交易所将按重大违法强制退市标准判断，结论通常数周内即出",
  ic: "内控审计报告被出具否定意见或无法表示意见，直接构成「其他风险警示」（ST）情形，一般在年报披露的同时实施",
  defect: "出现「信息披露 / 规范运作重大缺陷」表述，属规范类风险警示情形，可在任意时点被实施 ST",
  probe: "已被证监会立案调查。立案本身不直接导致戴帽，但若最终认定虚假记载且金额比例达标，将直接 *ST；从立案到处罚通常 6–18 个月，期间随时可能出新进展",
};

/* ==========================================================================
   3. 基础工具
   ========================================================================== */

/** 「现在」的唯一入口：本文件只在这里读时钟，将来做回归可整体替换成固定时间 */
function nowMs(): number {
  return Date.now();
}

/** 当天零点的时间戳（所有「未来 30 天」计算都以它为基准） */
function dayStart(ms: number): number {
  const d = new Date(ms);
  d.setHours(0, 0, 0, 0);
  return d.getTime();
}

/** YYYY-MM-DD → 毫秒时间戳（本地零点）；非法返回 NaN */
function parseDay(v: string): number {
  const d = new Date(String(v || "").slice(0, 10).replace(/-/g, "/"));
  return d.getTime();
}

/** 距离基准日（零点）相差的天数，正数在未来；非法返回 null */
function dayDiffOf(dateStr: string, base: number): number | null {
  const t = parseDay(dateStr);
  return Number.isNaN(t) ? null : Math.round((t - base) / DAY);
}

function ymd(d: Date): string {
  const m = String(d.getMonth() + 1).padStart(2, "0");
  const day = String(d.getDate()).padStart(2, "0");
  return `${d.getFullYear()}-${m}-${day}`;
}

/** 数值兜底：null / NaN / Infinity 一律视为「没数据」 */
function num(v: number | null | undefined): number | null {
  return v != null && Number.isFinite(v) ? v : null;
}

function fmtYi(v: number | null): string {
  return v == null ? "—" : (v / 1e8).toFixed(2);
}

function fmtNum(v: number | null, digits = 2): string {
  return v == null ? "—" : v.toFixed(digits);
}

/** 5000 万 → 「5000 万元」；3 亿 → 「3 亿元」 */
function limitText(v: number): string {
  return v >= 1e8 ? `${v / 1e8} 亿元` : `${v / 1e4} 万元`;
}

/** HTML 转义：文案里允许 <b>，但公告标题是外部数据，必须转义 */
function esc(v: string): string {
  return String(v == null ? "" : v).replace(/[&<>"]/g, (ch) =>
    ch === "&" ? "&amp;" : ch === "<" ? "&lt;" : ch === ">" ? "&gt;" : "&quot;",
  );
}

/** 剥掉公告标题的「证券简称:」前缀（简称里可能含 ST，会误命中规则） */
const ANN_PREFIX_RE = /^[^：:_]{1,20}[：:_]\s*/;

function stripPrefix(title: string): string {
  return String(title || "").replace(ANN_PREFIX_RE, "");
}

/** 年报 / 定期报告升序（旧 → 新），图表用 */
function sortFinAsc(rows: RiskFinRow[]): RiskFinRow[] {
  return rows.slice().sort((a, b) => a.reportDate.localeCompare(b.reportDate));
}

/** 年报 / 定期报告降序（新 → 旧），规则计算用 */
function sortFinDesc(rows: RiskFinRow[]): RiskFinRow[] {
  return rows.slice().sort((a, b) => b.reportDate.localeCompare(a.reportDate));
}

/** 按报告期去重（保留先出现的一条） */
function dedupeFin(rows: RiskFinRow[]): RiskFinRow[] {
  const seen = new Set<string>();
  const out: RiskFinRow[] = [];
  for (const r of rows) {
    const key = String(r.reportDate || "");
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(r);
  }
  return out;
}

/* ==========================================================================
   4. 板块 / 名单 / 联想
   ========================================================================== */

/** 板块与营收红线（按代码前缀判定；900 沪B、200 深B 按主板口径） */
export function riskBoardOf(code: string): RiskBoard {
  const raw = String(code || "").trim();
  const digits = /\d{6}/.exec(raw);
  const c = digits ? digits[0] : raw.padStart(6, "0");
  if (/^(600|601|603|605)/.test(c)) return { name: "沪市主板", limit: LIMIT_MAIN };
  if (/^(688|689)/.test(c)) return { name: "科创板", limit: LIMIT_GEM };
  if (/^(000|001|002|003)/.test(c)) return { name: "深市主板", limit: LIMIT_MAIN };
  if (/^(300|301)/.test(c)) return { name: "创业板", limit: LIMIT_GEM };
  if (/^(43|83|87|88|920)/.test(c)) return { name: "北交所", limit: LIMIT_BSE };
  if (/^900/.test(c)) return { name: "沪市B股", limit: LIMIT_MAIN };
  if (/^200/.test(c)) return { name: "深市B股", limit: LIMIT_MAIN };
  return { name: "A股", limit: LIMIT_MAIN };
}

/** 是否 ST / *ST（只看简称前缀，*ST 同时算 stNow） */
export function riskIsST(name: string): { stNow: boolean; star: boolean } {
  const s = String(name || "").trim();
  return { stNow: /^\*?ST/i.test(s), star: /^\*ST/i.test(s) };
}

/** 全市场名单里筛「风险警示股」：两个判据都要（科创板/北交所 ST 股不在风险警示板） */
export function riskWarningStocks(universe: RiskUniverseItem[]): RiskUniverseItem[] {
  return universe.filter(
    (it) => String(it.market || "").includes("风险警示板") || riskIsST(it.name).stNow,
  );
}

/** 最新报告期 → 年化系数：一季报 ×4，中报 ×2，三季报 ×4/3，年报 ×1。 */
export function riskAnnualFactor(reportDate: string): number {
  const m = Number(String(reportDate).slice(5, 7));
  if (m === 3) return 4;
  if (m === 6) return 2;
  if (m === 9) return 4 / 3;
  return 1;
}

/** 「关注名单」条目：未戴帽、但最新报告期财务指标已触及 / 接近财务类退市红线。 */
export interface RiskWatchStock {
  code: string;
  name: string;
  market: string;
  /** 命中理由短标签，可能多条：`年化触线` / `净资产为负` / `接近红线` */
  reasons: string[];
  /** 排序权重（越大越靠前）：3 = 年化触线 / 净资产为负，1 = 接近红线 */
  severity: number;
  /** 年化后的营业总收入（元）；null = 缺数据 */
  annualRevenue: number | null;
  netProfit: number | null;
  bps: number | null;
}

/** 「关注名单」：未戴帽、但最新报告期财务数据已触及 / 接近财务类退市红线的股票（已排好序）。 */
export function riskWatchStocks(universe: RiskUniverseItem[], reportDate: string): RiskWatchStock[] {
  const f = riskAnnualFactor(reportDate);
  const out: RiskWatchStock[] = [];
  for (const item of universe) {
    if (riskIsST(item.name).stNow || String(item.market || "").includes("风险警示板")) continue;
    const limit = riskBoardOf(item.code).limit;
    const annual = item.revenue === null ? null : item.revenue * f;
    const reasons: string[] = [];
    let severity = 0;
    if (item.bps !== null && item.bps < 0) {
      reasons.push("净资产为负");
      severity = Math.max(severity, 3);
    }
    if (item.netProfit !== null && item.netProfit < 0 && annual !== null) {
      if (annual < limit) {
        reasons.push("年化触线");
        severity = Math.max(severity, 3);
      } else if (annual < limit * 1.25) {
        reasons.push("接近红线");
        severity = Math.max(severity, 1);
      }
    }
    if (!reasons.length) continue;
    out.push({
      code: item.code,
      name: item.name,
      market: item.market,
      reasons,
      severity,
      annualRevenue: annual,
      netProfit: item.netProfit,
      bps: item.bps,
    });
  }
  out.sort((a, b) => {
    if (a.severity !== b.severity) return b.severity - a.severity;
    if (a.netProfit === null && b.netProfit !== null) return 1;
    if (a.netProfit !== null && b.netProfit === null) return -1;
    if (a.netProfit !== null && b.netProfit !== null && a.netProfit !== b.netProfit) {
      return a.netProfit - b.netProfit;
    }
    return a.code.localeCompare(b.code);
  });
  return out;
}

/** 名称 / 代码联想：代码优先（含前 6 位模糊），其次简称精确，再次简称包含；返回前 8 条 */
export function riskSuggest(universe: RiskUniverseItem[], keyword: string): RiskUniverseItem[] {
  const q = String(keyword || "").trim().toUpperCase().replace(/\s+/g, "");
  if (!q) return [];
  const seen = new Set<string>();
  const out: RiskUniverseItem[] = [];
  const take = (items: RiskUniverseItem[]): void => {
    for (const it of items) {
      if (out.length >= 8) return;
      const code = String(it.code || "");
      if (!code || seen.has(code)) continue;
      seen.add(code);
      out.push(it);
    }
  };

  const codeHit = /(\d{6})/.exec(q);
  if (codeHit) {
    const code = codeHit[1];
    take(universe.filter((it) => it.code === code));
    if (out.length < 8) take(universe.filter((it) => it.code.startsWith(code)));
    return out;
  }
  take(universe.filter((it) => String(it.name || "").toUpperCase() === q));
  take(
    universe
      .filter((it) => String(it.name || "").toUpperCase().includes(q))
      .sort((a, b) => a.name.length - b.name.length || a.code.localeCompare(b.code)),
  );
  return out;
}

/* ==========================================================================
   5. 解析：把抓取结果拆成前端可直接用的形态
   ========================================================================== */

/** 解析：年报 / 全周期按时间升序（旧→新，图表直接用）；公告新→旧且已剥前缀、去重 */
export function riskSplitData(data: RiskStockData): {
  annual: RiskFinRow[];
  periods: RiskFinRow[];
  announcements: RiskAnnRow[];
} {
  const seen = new Set<string>();
  const announcements: RiskAnnRow[] = [];
  for (const a of data.announcements || []) {
    const date = String(a.date || "").slice(0, 10);
    const title = stripPrefix(a.title).trim();
    if (!title) continue;
    const key = `${date}|${title}`;
    if (seen.has(key)) continue;
    seen.add(key);
    announcements.push({ date, title });
  }
  announcements.sort((a, b) => b.date.localeCompare(a.date));
  return {
    annual: sortFinAsc(dedupeFin(data.annual || [])),
    periods: sortFinAsc(dedupeFin(data.periods || [])),
    announcements,
  };
}

/* ==========================================================================
   6. 公告扫描 / 案件状态 / watch
   ========================================================================== */

/**
 * 公告雷达：每条公告只归入优先级最高的一个类别（break），避免同一标题重复计数。
 * 顺序敏感：RISK_ANN_RULES 从上到下即优先级。
 */
function scanAnn(anns: RiskAnnRow[]): RiskAnnScan[] {
  const hits: RiskAnnScan[] = [];
  const used = new Map<string, RiskAnnScan>();
  for (const a of anns) {
    const title = stripPrefix(a.title);
    for (const rule of RISK_ANN_RULES) {
      if (!rule.re.test(title)) continue;
      if (rule.neg && rule.neg.test(title)) continue; // 排除例行披露 / 已整改事项
      let hit = used.get(rule.id);
      if (!hit) {
        hit = { rule, items: [] };
        used.set(rule.id, hit);
        hits.push(hit);
      }
      if (hit.items.length < 3) hit.items.push({ date: a.date, title });
      break;
    }
  }
  return hits;
}

/** 公告命中分组（对外形态，sev 归一成 bad / high / mid / info / good） */
function annHits(anns: RiskAnnRow[]): RiskAnnHit[] {
  return scanAnn(anns).map((h) => ({
    ruleId: h.rule.id,
    label: h.rule.label,
    sev: h.rule.sev === "sev" ? "bad" : h.rule.sev,
    items: h.items.slice(),
  }));
}

/**
 * 立案 → 结案状态机：none / pending（只有立案）/ notice（已收事先告知书）/ closed（已收决定书或终止调查）。
 * 口径：区分「针对公司」与「针对个人/子公司」——后者不参与状态机，只进 watch。
 */
function caseStatus(anns: RiskAnnRow[]): RiskCaseStatus {
  let filed: RiskCaseAnn | null = null;
  let closed: RiskCaseAnn | null = null;
  let notice: RiskCaseAnn | null = null;

  for (const a of anns) {
    const title = stripPrefix(a.title);
    const ts = parseDay(a.date);
    if (Number.isNaN(ts)) continue;

    const againstOthers =
      /关于(?:公司)?(?:控股股东|实际控制人|股东|董事|监事|高级管理人员)[^。]{0,12}(?:收到|被)/.test(title);
    if (
      !againstOthers &&
      /(?:立案告知书|立案调查|被中国证监会立案|涉嫌信息披露违法违规|涉嫌违法违规)/.test(title)
    ) {
      /* 优先用公司自己的公告；评级机构 / 受托管理人的关注公告只作后备 */
      const indirect = /(?:资信评估|信用评级|评级机构|受托管理|关注公告)/.test(title);
      const next: RiskCaseAnn = { date: a.date, title, ts, indirect };
      if (!filed) filed = next;
      else if (filed.indirect && !indirect) filed = next;
      else if (filed.indirect === indirect && ts > filed.ts) filed = next;
    }
    if (/(?:行政处罚决定书|不予行政处罚|调查终结|终止调查|立案调查终止)/.test(title)) {
      if (!closed || ts > closed.ts) closed = { date: a.date, title, ts, indirect: false };
    }
    if (/行政处罚事先告知书/.test(title)) {
      if (!notice || ts > notice.ts) notice = { date: a.date, title, ts, indirect: false };
    }
  }

  const pick = (v: RiskCaseAnn): RiskAnnRow => ({ date: v.date, title: v.title });

  if (!filed) {
    /* 立案公告可能早于公告列表窗口，只剩事先告知书：仍属「未判决」 */
    if (notice && (!closed || notice.ts > closed.ts)) {
      return { state: "notice", filed: null, last: pick(notice) };
    }
    if (closed) return { state: "closed", filed: null, last: pick(closed) };
    return { state: "none", filed: null, last: null };
  }
  if (closed && closed.ts >= filed.ts) {
    return { state: "closed", filed: pick(filed), last: pick(closed) };
  }
  if (notice && notice.ts >= filed.ts) {
    return { state: "notice", filed: pick(filed), last: pick(notice) };
  }
  return { state: "pending", filed: pick(filed), last: null };
}

/**
 * 「看得到、但按规则不计入结论」的公告：实控人 / 董监高个人被立案、子公司受罚、已结案案件。
 * 这些不构成公司自身的退市风险警示情形，但只字不提会让用户觉得「有公告却 0 分」很奇怪。
 */
function scanWatch(anns: RiskAnnRow[], cs: RiskCaseStatus, now: number): RiskWatchItem[] {
  const out: RiskWatchItem[] = [];
  let indiv = false;
  let sub = false;
  for (const a of anns) {
    const title = stripPrefix(a.title);
    const who = /(?:控股股东|实际控制人|股东|董事|监事|高级管理人员|总经理|财务负责人)/.test(title);
    const caseWord = /(?:立案告知书|立案调查|被中国证监会立案)/.test(title);
    const subHit =
      /(?:子公司|控股子公司|全资子公司)/.test(title) &&
      /(?:行政处罚|立案|处罚决定)/.test(title);
    if (who && caseWord && !indiv) {
      indiv = true;
      out.push({
        date: a.date,
        title,
        note: "被立案的是<b>公司实控人 / 董监高等个人</b>，不是上市公司本身。个人被立案不属于公司的退市风险警示情形（《上市规则》规范类条款针对的是上市公司），所以不计入上面的结论；但它是治理层面的负面信号，也要盯它是否升级成「上市公司被立案」。",
      });
    } else if (subHit && !sub) {
      sub = true;
      out.push({
        date: a.date,
        title,
        note: "受罚主体是<b>子公司</b>，不是上市公司本身。子公司受罚一般不计入上市公司的 ST 判定；只有当处罚认定上市公司的定期报告存在虚假记载时才升级。",
      });
    }
  }
  if (cs.state === "closed") {
    const lastDate = (cs.last && cs.last.date) || (cs.filed && cs.filed.date) || "";
    const ts = parseDay(lastDate);
    const age = Number.isNaN(ts) ? null : Math.round((now - ts) / DAY);
    if (age == null || age <= 400) {
      out.push({
        date: lastDate,
        title: (cs.last && cs.last.title) || (cs.filed && cs.filed.title) || "立案调查已结案",
        note: "此前的立案调查<b>已有结论性文书（已判决）</b>，程序终结，因此不再按「未判决即视为会 ST」处理；是否据此戴帽由交易所另行决定。",
      });
    }
  }
  return out;
}

/** 报告期月份 → 年化系数（3/6/9 月报告期；12 月 = 年报 → 12） */
function monthsOf(dateStr: string): number {
  const m = Number(String(dateStr).slice(5, 7));
  return m === 3 ? 3 : m === 6 ? 6 : m === 9 ? 9 : 12;
}

/**
 * 取「下一份尚未披露的定期报告」：优先用预约披露日；
 * 预约日未公布时按最新报告期推断法定披露截止日（estimated = true）。
 */
function nextReportOf(
  appoint: RiskAppointRow[],
  today: number,
  periodDate: string,
): RiskNextInfo | null {
  const diff = (s: string): number | null => dayDiffOf(s, today);
  let next: RiskNextInfo | null = null;
  for (const r of appoint) {
    const ap = String(r.appointDate || "").slice(0, 10);
    if (!ap) continue;
    const days = diff(ap);
    if (days == null || days < -40) continue;
    const pub = String(r.publishDate || "").slice(0, 10);
    const pubDays = pub ? diff(pub) : null;
    if (pubDays != null && pubDays <= 0) continue; // 已披露
    if (!next || days < next.days) {
      next = {
        name: r.reportName || String(r.reportDate || "").slice(0, 10),
        type: String(r.reportType || ""),
        date: ap,
        days,
        estimated: false,
      };
    }
  }
  if (next) return next;

  /* 口径：推断出来的只是「法定披露截止日」，不当作年报节点（参考实现同样不设置类型） */
  const rd = String(periodDate || "").slice(0, 10);
  const todayYear = new Date(today).getFullYear();
  const y = Number(rd.slice(0, 4)) || todayYear;
  const md = rd.slice(5, 10);
  let name = "";
  let due = "";
  if (md === "03-31") {
    name = `${y} 半年报`;
    due = `${y}-08-31`;
  } else if (md === "06-30") {
    name = `${y} 三季报`;
    due = `${y}-10-31`;
  } else if (md === "09-30") {
    name = `${y} 年报`;
    due = `${y + 1}-04-30`;
  } else if (md === "12-31") {
    name = `${y + 1} 一季报`;
    due = `${y + 1}-04-30`;
  } else {
    name = `${y + 1} 年报`;
    due = `${y + 1}-04-30`;
  }
  const days = diff(due);
  if (days == null || days <= -60) return null;
  return { name, type: "", date: due, days, estimated: true };
}

/* ==========================================================================
   7. 中期风险评分（evaluate 的移植）
   ========================================================================== */

export function riskEvaluate(data: RiskStockData): RiskEval {
  const board = riskBoardOf(data.code);
  const limit = board.limit;
  const annual = sortFinDesc(dedupeFin(data.annual || []));
  const periods = sortFinDesc(dedupeFin(data.periods || []));
  const anns = data.announcements || [];

  const rules: RiskRule[] = [];
  let score = 0;
  const push = (sev: RiskItemSev, title: string, detail: string, weight: number, key: string): void => {
    rules.push({ key, title, detail, sev });
    score += weight;
  };

  const a0 = annual.length ? annual[0] : null; // 最近一份年报
  const p0 = periods.length ? periods[0] : null; // 最新一期定期报告
  const st = riskIsST(data.name);
  /* 口径：简称含 ST / *ST，或在风险警示板交易，二者之一即视为当前已戴帽 */
  const stNow = st.stNow || String(data.market || "").includes("风险警示板");
  const star = st.star;

  /* ---- 基础信息 ---- */
  const revA = a0 ? num(a0.revenue) : null;
  const npA = a0 ? num(a0.netProfit) : null;
  const kfA = a0 ? (num(a0.kcfProfit) ?? npA) : null;
  const eqA = a0 ? num(a0.equity) : null;
  const npMinA = npA != null && kfA != null ? Math.min(npA, kfA) : npA != null ? npA : kfA;
  const yearA = a0 ? String(a0.reportDate).slice(0, 4) : "";

  const revP = p0 ? num(p0.revenue) : null;
  const npP = p0 ? num(p0.netProfit) : null;
  const kfP = p0 ? (num(p0.kcfProfit) ?? npP) : null;
  const eqP = p0 ? num(p0.equity) : null;
  const npMinP = npP != null && kfP != null ? Math.min(npP, kfP) : npP != null ? npP : kfP;
  const pDate = p0 ? String(p0.reportDate).slice(0, 10) : "";
  const pName = p0 ? p0.reportName || pDate : "";
  const isAnnualP0 = !!p0 && String(p0.reportType || "").includes("年报");

  /* ---- 1. 当前状态 ---- */
  if (star) {
    push(
      "bad",
      "当前为 *ST（退市风险警示）",
      "公司股票已被实施退市风险警示，处于财务类或其他类退市风险监控中，需关注是否触及终止上市条件。",
      100,
      "now",
    );
  } else if (stNow) {
    push(
      "bad",
      "当前为 ST（其他风险警示）",
      "公司股票已被实施其他风险警示，通常与内控非标、资金占用、违规担保、持续经营能力等事项相关。",
      78,
      "now",
    );
  } else {
    push("ok", "当前未被实施风险警示", "证券简称不含 ST / *ST，且不在风险警示板交易。", 0, "now");
  }

  /* ---- 2. 组合财务指标（最近年报）---- */
  if (a0) {
    const comboHit = npMinA != null && npMinA < 0 && revA != null && revA < limit;
    if (comboHit) {
      push(
        "bad",
        `${yearA} 年报已触及「亏损 + 营收不足」红线`,
        `扣非前后净利润孰低 ${fmtYi(npMinA)} 亿元（为负），营业收入 ${fmtYi(revA)} 亿元，低于${board.name} ${limitText(limit)} 标准。`,
        55,
        "combo",
      );
    } else if (npMinA != null && npMinA < 0) {
      const gap = revA != null ? revA / limit : null;
      push(
        "mid",
        `${yearA} 年报净利润为负（营收尚在红线之上）`,
        `扣非前后孰低 ${fmtYi(npMinA)} 亿元，营业收入 ${fmtYi(revA)} 亿元，为红线的 ${gap != null ? gap.toFixed(2) : "—"} 倍。仅亏损不触发退市风险警示，但若次年营收跌破 ${limitText(limit)}，将直接触及。`,
        18,
        "loss",
      );
    } else {
      push(
        "ok",
        `${yearA} 年报未触及组合财务指标`,
        `净利润 ${fmtYi(npA)} 亿元，营业收入 ${fmtYi(revA)} 亿元，均高于${board.name}红线要求。`,
        0,
        "combo-ok",
      );
    }
  } else {
    push(
      "na",
      "缺少年报财务数据",
      "未取到该公司年度报告主要指标，可能为次新股、退市整理期或数据暂缺，建议查阅公司公告。",
      0,
      "noannual",
    );
  }

  /* ---- 3. 净资产 ---- */
  const eqUse = eqP != null ? eqP : eqA;
  const eqDate = eqP != null ? pName : a0 ? `${yearA} 年报` : "";
  const bps = p0 && num(p0.bps) != null ? num(p0.bps) : a0 ? num(a0.bps) : null;
  if (eqUse != null) {
    if (eqUse < 0) {
      push(
        "bad",
        "期末净资产为负",
        `${eqDate} 归母净资产 ${fmtYi(eqUse)} 亿元，已触及「期末净资产为负值」的退市风险警示情形。`,
        50,
        "negeq",
      );
    } else {
      const warn = (bps != null && bps < 1) || (eqA != null && eqP != null && eqP < eqA * 0.5);
      if (warn) {
        push(
          "mid",
          "净资产偏薄，安全垫不足",
          `${eqDate} 归母净资产 ${fmtYi(eqUse)} 亿元，每股净资产 ${fmtNum(bps)} 元。净资产接近零时，一笔减值即可转负并触发风险警示。`,
          15,
          "thinEq",
        );
      } else {
        push(
          "ok",
          "净资产为正且有一定厚度",
          `${eqDate} 归母净资产 ${fmtYi(eqUse)} 亿元，每股净资产 ${fmtNum(bps)} 元。`,
          0,
          "eq-ok",
        );
      }
    }
  }

  /* ---- 4. 下一份年报推演（核心的“近期风险”）---- */
  if (p0 && !isAnnualP0) {
    const mo = monthsOf(pDate);
    const revAnn = revP != null ? (revP / mo) * 12 : null;
    const npMinAnn = npMinP;
    if (revAnn != null && npMinAnn != null) {
      if (npMinAnn < 0 && revAnn < limit) {
        push(
          "bad",
          `${pDate.slice(0, 4)} 年报大概率触及组合指标`,
          `按${pName}年化：营业收入约 ${fmtYi(revAnn)} 亿元（红线 ${limitText(limit)}），净利润 ${fmtYi(npMinAnn)} 亿元。若四季度无重大改善，下一份年报将被实施退市风险警示。`,
          30,
          "forecastCombo",
        );
      } else if (npMinAnn < 0 && revAnn < limit * 1.25) {
        push(
          "mid",
          "下一份年报处于红线边缘",
          `年化营业收入约 ${fmtYi(revAnn)} 亿元，距 ${limitText(limit)} 红线仅 ${((revAnn / limit - 1) * 100).toFixed(0)}%；同时净利润为负。四季度营收一旦不达预期即可能触线。`,
          18,
          "forecastEdge",
        );
      } else if (npMinAnn > 0) {
        push(
          "ok",
          "按最新报告期推演，年报财务指标安全",
          `年化营业收入约 ${fmtYi(revAnn)} 亿元，净利润 ${fmtYi(npMinAnn)} 亿元，暂不构成组合类财务退市风险。`,
          0,
          "forecastOk",
        );
      }
    }
    /* 净资产转负推演 */
    if (eqP != null && eqP > 0 && eqA != null && eqA > 0 && eqP < eqA * 0.7) {
      push(
        "mid",
        "净资产较上年末明显缩水",
        `${pName} 归母净资产 ${fmtYi(eqP)} 亿元，较 ${yearA} 年末 ${fmtYi(eqA)} 亿元下降 ${((1 - eqP / eqA) * 100).toFixed(1)}%，需警惕年末转负。`,
        12,
        "eqShrink",
      );
    }
  }

  /* ---- 5. 持续亏损 ---- */
  const lossMin = (r: RiskFinRow): number | null => {
    const np = num(r.netProfit);
    const kf = num(r.kcfProfit) ?? np;
    return np != null && kf != null ? Math.min(np, kf) : np;
  };
  const lossYears = annual.filter((r) => {
    const mn = lossMin(r);
    return mn != null && mn < 0;
  }).length;
  let consec = 0;
  for (const r of annual) {
    const mn = lossMin(r);
    if (mn != null && mn < 0) consec += 1;
    else break;
  }
  if (consec >= 2) {
    push(
      "mid",
      `已连续 ${consec} 个年度亏损`,
      `近 ${annual.length} 个年报中有 ${lossYears} 年扣非前后净利润为负，持续经营能力是交易所与审计机构重点关注项。`,
      Math.min(14, 5 + consec * 3),
      "consec",
    );
  }

  /* ---- 6. 负债率 ---- */
  const debtRatio = p0 && num(p0.debtRatio) != null ? num(p0.debtRatio) : a0 ? num(a0.debtRatio) : null;
  if (debtRatio != null && debtRatio > 85) {
    push(
      "mid",
      "资产负债率偏高",
      `${pName || `${yearA} 年报`} 资产负债率 ${fmtNum(debtRatio)}%，偿债与再融资压力较大，大额减值风险相对更高。`,
      8,
      "debt",
    );
  }

  /* ---- 7. 业绩预告（口径：只认近 640 天内的，避免旧预告误报）---- */
  const nowTs = nowMs();
  const forecasts = data.forecast.slice().sort((a, b) => String(b.noticeDate).localeCompare(String(a.noticeDate)));
  const recentFc = forecasts.filter((f) => {
    const t = parseDay(f.noticeDate);
    return !Number.isNaN(t) && nowTs - t < 640 * DAY && t <= nowTs + 7 * DAY;
  });
  const latestFc = recentFc.find((f) => /预亏|续亏|首亏|预减|略减/.test(String(f.predictType || "")));
  if (latestFc) {
    const t = String(latestFc.predictType || "");
    const isLossWarn = /预亏|续亏|首亏/.test(t);
    const period = String(latestFc.reportDate || "").slice(0, 10);
    const content = String(latestFc.predictContent || "");
    push(
      isLossWarn ? "bad" : "mid",
      `业绩预告：${t}（${period}）`,
      `公告日 ${String(latestFc.noticeDate).slice(0, 10)}。` + (content ? `${content.slice(0, 140)}…` : ""),
      isLossWarn ? 12 : 6,
      "forecast",
    );
  }

  /* ---- 8. 公告雷达（每类只计一次；xst / st 已在当前状态里体现，不重复计分）---- */
  const caseSt = caseStatus(anns);
  const hits = annHits(anns);
  const counted = new Set<string>();
  for (const h of scanAnn(anns)) {
    const id = h.rule.id;
    if (id === "xst" || id === "st") continue;
    if (counted.has(id)) continue;
    counted.add(id);
    const first = h.items[0];
    push(
      h.rule.sev === "good" ? "ok" : h.rule.sev === "high" ? "bad" : "mid",
      h.rule.label,
      `${first.date}《${esc(first.title)}》` + (h.items.length > 1 ? ` 等 ${h.items.length} 条相关公告` : ""),
      h.rule.w,
      `ann-${id}`,
    );
  }

  /* ---- 9. 打分与结论 ---- */
  score = Math.max(0, Math.min(100, Math.round(score)));
  if (star) score = Math.max(score, 95);
  else if (stNow) score = Math.max(score, 80);

  /* 口径：财务类硬红线（亏损+营收不足 / 净资产为负）未成立时，规范类信号不应把结论抬成「财务类高风险」 */
  const comboReal = rules.some((r) => r.key === "combo");
  const negEq = (eqUse != null && eqUse < 0) || (eqA != null && eqA < 0);
  if (!star && !stNow && !comboReal && !negEq && score > 58) score = 58;

  let level: RiskLevel;
  let label: string;
  if (star) {
    level = "sev";
    label = "极高风险";
  } else if (stNow) {
    level = "high";
    label = "高风险";
  } else if (score >= 60) {
    level = "high";
    label = "高风险";
  } else if (score >= 28) {
    level = "mid";
    label = "中风险";
  } else {
    level = "low";
    label = "低风险";
  }

  const bad = rules.filter((r) => r.sev === "bad");
  const mid = rules.filter((r) => r.sev === "mid");

  let headline = "";
  if (star) {
    headline = `已处于 <b>*ST</b> 状态。${bad.length > 1 ? `同时命中 ${bad.length - 1} 项风险指标，` : ""}当前关注点是「能否撤销风险警示」以及是否触及终止上市条件。`;
  } else if (stNow) {
    headline = `已处于 <b>ST</b> 状态。${mid.length ? `另有 ${mid.length} 项风险信号，` : ""}请重点核查公告中的资金占用、内控审计意见与整改进展。`;
  } else if (level === "high") {
    headline = `目前未戴帽，但已有 <b>${bad.length + mid.length}</b> 项指标触及或逼近风险警示红线，下一份年报披露后被实施风险警示的可能性较高。`;
  } else if (level === "mid") {
    const normKeys = ["ann-penalty", "ann-fraud", "ann-ic", "ann-director", "ann-defect"];
    if (caseSt.state !== "closed") normKeys.push("ann-probe");
    const norm = rules.some((r) => normKeys.includes(r.key));
    headline = norm
      ? `目前未戴帽，财务类硬红线尚未触及；但存在 <b>${mid.length}</b> 项需跟踪信号，其中包含<b>信息披露违规 / 规范运作</b>事项——这类不受年报窗口限制，可能在任意时点单独触发风险警示。`
      : `目前未戴帽，存在 <b>${mid.length}</b> 项需要跟踪的财务/公告信号，短期内直接触发风险警示的概率不高，但需盯住营收与净资产两个变量。`;
  } else {
    headline = "目前未发现触及财务类退市风险警示的迹象，财务安全垫充足。规范类事项（内控、资金占用、立案等）仍以公告为准。";
  }

  const fin: RiskFinView = {
    yearA,
    revA,
    npA,
    kfA,
    eqA,
    revP,
    npP,
    kfP,
    eqP,
    bps,
    debtRatio,
    periodName: pName,
    periodDate: pDate,
    isAnnual: isAnnualP0,
    consecLoss: consec,
  };

  return {
    score,
    level,
    label,
    headline,
    rules,
    board,
    stNow,
    star,
    fin,
    hits,
    caseSt,
  };
}

/* ==========================================================================
   8. 未来 30 天窗口（evaluate30 的移植）
   ========================================================================== */

/** 30 天窗口内部严重度 → 对外 RiskItemSev */
function reasonSevOut(sev: RiskRawSev): RiskItemSev {
  if (sev === "sev" || sev === "high") return "bad";
  if (sev === "mid") return "mid";
  if (sev === "info") return "info";
  return "ok";
}

const REASON_ORDER: Record<RiskRawSev, number> = { sev: 0, high: 1, mid: 2, info: 3, ok: 4 };

export function riskEvaluate30(data: RiskStockData, ev: RiskEval): RiskEval30 {
  /* 口径：本函数只读一次时钟（nowMs 是全文件唯一时钟入口），「今天」= dayStart(nowTs) */
  const nowTs = nowMs();
  const today = dayStart(nowTs);
  const todayDate = new Date(today);
  const anns = data.announcements || [];
  const fin = ev.fin;
  const cs0 = ev.caseSt;
  const diff = (s: string): number | null => dayDiffOf(s, today);
  const within = (n: number): RiskAnnRow[] =>
    anns.filter((a) => {
      const d = diff(a.date);
      return d != null && d <= 0 && d >= -n;
    });

  const last30 = within(30);
  const last60 = within(60);
  const last90 = within(90);
  const last360 = within(360);

  const next = nextReportOf(data.appoint || [], today, fin.periodDate);

  const reasons: Array<{ sev: RiskRawSev; text: string }> = [];
  let score = 0;
  let willST = false;
  let willCase: RiskCaseState = "none";
  const add = (sev: RiskRawSev, text: string, w: number): void => {
    reasons.push({ sev, text });
    score += w;
  };

  if (ev.star || ev.stNow) {
    /* 已戴帽：不存在“30 天内被新戴帽”，要盯的是终止上市与摘帽 */
    add(
      "sev",
      ev.star
        ? "证券简称已含 *ST，当前处于退市风险警示状态"
        : "证券简称含 ST 或在风险警示板交易，当前处于其他风险警示状态",
      0,
    );
    const pre = scanAnn(last90).filter((h) => h.rule.id === "delist" || h.rule.id === "prest");
    if (pre.length) {
      const first = pre[0].items[0];
      add(
        "high",
        `${first.date} 公告「${esc(first.title.slice(0, 30))}」，30 天内存在被终止上市的实质风险，需紧盯交易所决定`,
        40,
      );
    } else {
      add("ok", "近 90 天未见“可能被终止上市”类公告，30 天内终止上市概率较低（但摘帽仍需满足条件）", 0);
    }
    const disc = scanAnn(last360)
      .filter((h) => h.rule.id in DISC_W)
      .sort((a, b) => DISC_W[b.rule.id] - DISC_W[a.rule.id]);
    if (disc.length) {
      const top = disc[0];
      const first = top.items[0];
      /* 口径：处罚决定书 = 已判决；立案但已结案 = 程序终结 */
      const decided = top.rule.id === "penalty" || (top.rule.id === "probe" && cs0.state === "closed");
      if (decided) {
        add(
          "info",
          `${first.date}「${esc(first.title.slice(0, 32))}」（${top.rule.label}）——该案已出结果，程序已终结`,
          6,
        );
      } else {
        add(
          "high",
          `${first.date} 公告「${esc(first.title.slice(0, 34))}」（${top.rule.label}）<b>尚未结案</b>。对已戴帽公司，未结案的信息披露违规是把「风险警示」推向「终止上市」的加速器，30 天内要盯处罚决定书与交易所审议公告`,
          40,
        );
      }
    }
  } else {
    /* A. 近 30 天已有“实施风险警示”公告（简称可能尚未变更） */
    const hit30 = scanAnn(last30).filter((h) => h.rule.id === "xst" || h.rule.id === "st");
    if (hit30.length) {
      const first = hit30[0].items[0];
      add(
        "sev",
        `近 30 天出现「${hit30[0].rule.label}」公告（${first.date}），说明实施程序已启动或刚完成，请核对证券简称变更公告`,
        95,
      );
    }
    /* B. 近 90 天“可能被实施 / 可能被终止上市”前兆公告 */
    if (!hit30.length) {
      const pre = scanAnn(last90).filter((h) => h.rule.id === "prest" || h.rule.id === "delist");
      if (pre.length) {
        const first = pre[0].items[0];
        add(
          "high",
          `${first.date} 发布「${esc(first.title.slice(0, 30))}」，此类提示公告通常意味着实施条件已基本成立，需盯住随后的审议、停牌与实施公告`,
          45,
        );
      }
    }
    /* C. 未来 30 天是否有定期报告 */
    if (next) {
      const inWin = next.days >= -3 && next.days <= 30;
      if (next.days < -3) {
        add(
          "high",
          `预约 ${next.date} 披露的「${next.name}」已过预约日仍未披露，可能触及“未按期披露定期报告”情形`,
          40,
        );
      } else if (inWin && next.type === "4") {
        /* 口径：REPORT_TYPE === "4" 才是年报，年报是财务类退市风险警示的集中决定节点 */
        const combo = ev.rules.some((r) => r.key === "combo" || r.key === "forecastCombo");
        add(
          combo ? "high" : "mid",
          `${next.name} 将于 ${next.date}（${next.days} 天后）披露，` +
            (combo
              ? "而最近年报已触及「亏损 + 营收不足」组合指标，年报一经披露即可能被实施退市风险警示"
              : "财务指标目前未触及红线，但年报是风险警示的集中决定节点"),
          combo ? 55 : 12,
        );
      } else if (inWin) {
        add(
          "info",
          `${next.name} 将于 ${next.date}（${next.days} 天后）披露。季报 / 半年报不触发财务类退市风险警示，但规范类事项可能随时实施`,
          6,
        );
      }
    } else {
      add("info", "未取到未来的定期报告预约披露日期，可到交易所「定期报告预约披露时间」栏目核对", 0);
    }
    /* D. 规范类事项：不受披露窗口限制，可随时实施 */
    const spec = scanAnn(last60).filter(
      (h) => h.rule.id === "occupy" || h.rule.id === "late" || h.rule.id === "audit",
    );
    if (spec.length) {
      add(
        "high",
        `近 60 天出现规范类风险公告：${spec.map((h) => h.rule.label).join("、")}。此类事项可在任意时点被实施其他风险警示，不受披露窗口限制`,
        30,
      );
    }

    /* D2. 信息披露违规 / 规范运作缺陷 —— 唯一能绕开财务指标、随时「突然戴帽」的路径 */
    const disc = scanAnn(last360)
      .filter((h) => h.rule.id in DISC_W)
      .sort((a, b) => DISC_W[b.rule.id] - DISC_W[a.rule.id]);
    if (disc.length) {
      const top = disc[0];
      const first = top.items[0];
      /* 立案与处罚属同一案件时不能重复计数 */
      const sameCase = (id: string): boolean =>
        cs0.state !== "none" && (id === "probe" || id === "penalty");

      if (cs0.state === "notice" || cs0.state === "pending") {
        /* 口径：未判决即视为会 ST —— 立案未结案 / 已收事先告知书但决定书未下 */
        willST = true;
        willCase = cs0.state;
        const filed = cs0.filed;
        const last = cs0.last;
        if (cs0.state === "notice" && last) {
          const hasFiled = !!filed && filed.date !== last.date;
          add(
            "high",
            (hasFiled && filed ? `${filed.date} 被证监会立案，` : "") +
              `${last.date} 已收到《行政处罚事先告知书》——<b>违法事实已认定，但处罚决定书尚未下达（未判决）</b>。按「未判决即视为会 ST」口径判定：<b>会 ST</b>`,
            88,
          );
        } else if (filed) {
          const age = Math.max(0, -(diff(filed.date) ?? 0));
          add(
            "high",
            `${filed.date} 公告「${esc(filed.title.slice(0, 34))}」——已被证监会立案，<b>截至查询日仍未结案</b>（无处罚决定书、无结案公告${age ? `，已悬置 ${age} 天` : ""}）。本工具对「未结案」一律按最坏情况处理：<b>会 ST</b>`,
            88,
          );
        } else {
          add(
            "high",
            "立案 / 事先告知书类公告已出现但未能定位具体文书日期，按「未判决即视为会 ST」口径判定：<b>会 ST</b>",
            88,
          );
        }
        add(
          "info",
          "口径说明：这是审慎判断——立案 / 告知书不等于必然戴帽，最终以证监会处罚认定与交易所决定为准；一旦结案并收到决定书，本条会自动降级",
          0,
        );
      } else if (top.rule.id === "probe") {
        const filedTxt = cs0.filed ? `${cs0.filed.date} 被立案，` : "";
        const lastDate = (cs0.last && cs0.last.date) || (cs0.filed && cs0.filed.date) || first.date;
        add(
          "info",
          `${filedTxt}${lastDate} 已收到结论性文书——<b>该案已结案（已判决）</b>。处罚结果已定，是否据此实施风险警示以交易所公告为准，通常数周内明确`,
          10,
        );
      } else if (top.rule.id === "penalty") {
        const age = -(diff(first.date) ?? 0);
        if (age > 90) {
          add(
            "info",
            `${first.date} 已收到《行政处罚决定书》，距今 ${age} 天公司仍未戴帽——说明该次处罚未触及实施风险警示的标准`,
            8,
          );
        } else {
          add(
            "high",
            `${first.date} 公告「${esc(first.title.slice(0, 34))}」——已收到《行政处罚决定书》（已判决），若认定年报存在虚假记载，交易所数周内会给出是否实施风险警示的结论。`,
            DISC_W.penalty,
          );
        }
      } else {
        const weight = DISC_W[top.rule.id];
        const age = -(diff(first.date) ?? 0);
        const ageTxt = age > 180 ? `（该事项距今已 ${age} 天仍未看到明确结论，说明调查或整改仍在进行中）` : "";
        add(
          weight >= 55 ? "high" : "mid",
          `${first.date} 公告「${esc(first.title.slice(0, 34))}」——${DISC_TXT[top.rule.id]}。${ageTxt}`,
          weight,
        );
      }

      const other = disc.slice(1).filter((h) => h.rule.id !== top.rule.id && !sameCase(h.rule.id));
      if (other.length) {
        add(
          "mid",
          `同期还涉及：${other.map((h) => h.rule.label).join("、")}。多个信息披露 / 规范运作问题叠加，会显著加快实施节奏`,
          8,
        );
      }
    }
    /* E. 财务面是否构成触发条件 */
    if (ev.rules.some((r) => r.key === "combo-ok")) {
      add(
        "ok",
        `最近年报营业收入 ${fmtYi(fin.revA)} 亿元、扣非净利润 ${fmtYi(fin.kfA)} 亿元，未触及「净利润为负 + 营收不足」红线`,
        0,
      );
    }
    if (fin.eqA != null && fin.eqA > 0) {
      add(
        "ok",
        `期末归母净资产 ${fmtYi(fin.eqP != null ? fin.eqP : fin.eqA)} 亿元，为正，不构成「净资产为负」情形`,
        0,
      );
    }

    /* F. 无事件时给出“为什么低”的依据 */
    if (!hit30.length && !disc.length) {
      add(
        "ok",
        last30.length
          ? `近 30 天 ${last30.length} 条公告中，未见风险警示相关内容`
          : "近 30 天没有新的公司公告，未见任何风险警示相关动作",
        0,
      );
    }
    const month = todayDate.getMonth() + 1;
    if (!(month >= 1 && month <= 4) && !(month >= 7 && month <= 8)) {
      add(
        "ok",
        "当前不在风险警示决定高峰：实施集中在年报（1–4 月）与半年报（8 月）披露后，除非发生规范类突发事件",
        0,
      );
    }
  }

  /* 不计入结论、但必须让用户看见的公告：个人被立案 / 子公司受罚 / 已结案 */
  const watch = scanWatch(within(400), cs0, nowTs);

  score = Math.max(0, Math.min(100, Math.round(score)));
  if (willST) score = Math.max(score, 88);

  let level: RiskLevel;
  let label: string;
  if (ev.star) {
    level = "sev";
    label = "已是 *ST";
    score = 100;
  } else if (ev.stNow) {
    level = "high";
    label = "已是 ST";
    score = Math.max(score, 85);
  } else if (score >= 55) {
    level = "high";
    label = "高风险";
  } else if (score >= 25) {
    level = "mid";
    label = "中风险";
  } else {
    level = "low";
    label = "低风险";
  }

  let big: string;
  let verdict: string;
  if (ev.star) {
    big = "已经是";
    verdict = "它现在<b>已经戴着 *ST 的帽子</b>，不存在“一个月内会不会被 ST”的问题；30 天内要盯的是<b>会不会被终止上市</b>、以及能否撤销风险警示。";
  } else if (ev.stNow) {
    big = "已经是";
    verdict = "它现在<b>已经是 ST</b>，不存在“一个月内会不会被 ST”的问题；30 天内要盯的是<b>会不会升级为 *ST</b>、以及能否摘帽。";
  } else if (willST) {
    big = "会 ST";
    verdict =
      willCase === "notice"
        ? "一个月内<b>会</b>被实施 ST / *ST —— 已收到《行政处罚事先告知书》，<b>处罚尚未决定</b>，按“未判决即视为会 ST”口径判定。"
        : "一个月内<b>会</b>被实施 ST / *ST —— 已被证监会立案且<b>尚未结案</b>，按最坏情况直接判定。";
  } else if (level === "high") {
    big = "很可能";
    verdict = "一个月内<b>很可能</b>被实施 ST / *ST。";
  } else if (level === "mid") {
    big = "有可能";
    verdict = "一个月内<b>存在</b>被实施 ST / *ST 的可能。";
  } else {
    big = "不会";
    verdict = "一个月内<b>不会</b>被实施 ST / *ST。";
  }

  let headline: string;
  if (ev.star) {
    headline = "已经戴着 <b>*ST</b> 的帽子，不存在“30 天内被新戴帽”的问题；30 天内真正要盯的是<b>是否被终止上市</b>与能否撤销风险警示。";
  } else if (ev.stNow) {
    headline = "当前已是 <b>ST</b>，30 天内不会有“再次被 ST”，要盯的是<b>是否升级为 *ST</b> 或能否摘帽。";
  } else if (willST) {
    headline =
      willCase === "notice"
        ? "已收到《行政处罚事先告知书》且<b>处罚尚未决定</b> —— 按「未判决即视为会 ST」判定为 <b>会 ST</b>；收到决定书后本条会自动降级。"
        : "已被证监会立案且<b>尚未结案</b> —— 按最坏情况判定为 <b>会 ST</b>；结案后若未认定虚假记载达标，本条自动转为「不会」。";
  } else if (level === "high") {
    headline = "未来 30 天被实施 <b>ST / *ST</b> 的<b>可能性偏高</b>：已出现实施前兆或临近触发节点。";
  } else if (level === "mid") {
    headline = "未来 30 天被实施 <b>ST / *ST</b> 的<b>可能性中等</b>：有需要在窗口内确认的未决事项。";
  } else {
    headline = "未来 30 天被实施 <b>ST / *ST</b> 的<b>可能性偏低</b>：没有临近的触发节点，也没有相关公告动作。";
  }

  reasons.sort((a, b) => REASON_ORDER[a.sev] - REASON_ORDER[b.sev]);

  return {
    score,
    level,
    label,
    big,
    verdict,
    headline,
    reasons: reasons.map((r) => ({ sev: reasonSevOut(r.sev), text: r.text })),
    from: ymd(todayDate),
    to: ymd(new Date(today + 30 * DAY)),
    next: next ? { name: next.name, date: next.date, days: next.days, estimated: next.estimated } : null,
    last30Count: last30.length,
    last90Count: last90.length,
    watch,
  };
}

/* ==========================================================================
   9. 语义色
   ========================================================================== */

/** 风险分对应的语义色 token 名（不返回色值） */
export function riskLevelTone(level: RiskLevel): "up" | "brass" | "down" | "muted" {
  if (level === "sev" || level === "high") return "up";
  if (level === "mid") return "brass";
  if (level === "low") return "down";
  return "muted";
}

/* ==========================================================================
   10. SVG 图表（纯字符串；颜色只用 CSS 变量，文字只用 class）
   ========================================================================== */

/** SVG 坐标数字：保留 1 位小数，非有限值兜底成 0 */
function svgNum(v: number): string {
  return Number.isFinite(v) ? String(Math.round(v * 10) / 10) : "0";
}

/** 语义 token → CSS 变量表达式（禁止 hex，深浅主题共用） */
function tokenVar(tone: "up" | "brass" | "down" | "muted"): string {
  return tone === "up" ? "var(--up)" : tone === "brass" ? "var(--brass)" : tone === "down" ? "var(--down)" : "var(--muted)";
}

/** 空数据时的占位图（保证容器高度不塌） */
function emptyChartSVG(label: string): string {
  return (
    `<svg viewBox="0 0 520 168" width="100%" role="img" aria-label="${label}">` +
    `<text class="rk-gt" x="260" y="88" text-anchor="middle">${label}</text>` +
    `</svg>`
  );
}

/**
 * 风险分环形仪表（viewBox 120×120）。
 * size 只作为「上限像素」写进 max-width，实际尺寸仍由容器控制（契约：width="100%"）。
 * 中间分数带 rk-gt-score 类，样式可单独放大（缺省回落到 rk-gt-num）。
 */
export function riskGaugeSVG(score: number, level: RiskLevel, size = 132): string {
  const pct = Math.max(0, Math.min(100, Number.isFinite(score) ? score : 0));
  const r = 46;
  const c = 2 * Math.PI * r;
  const off = c * (1 - pct / 100);
  const col = tokenVar(riskLevelTone(level));
  const px = Math.max(64, Math.round(Number.isFinite(size) ? size : 132));
  return (
    `<svg viewBox="0 0 120 120" width="100%" style="max-width:${px}px" role="img" aria-label="风险分 ${Math.round(pct)}">` +
    `<circle cx="60" cy="60" r="${r}" fill="none" stroke="var(--line)" stroke-width="10"/>` +
    `<circle cx="60" cy="60" r="${r}" fill="none" stroke="${col}" stroke-width="10" stroke-linecap="round"` +
    ` stroke-dasharray="${svgNum(c)}" stroke-dashoffset="${svgNum(off)}" transform="rotate(-90 60 60)"/>` +
    `<text class="rk-gt rk-gt-num rk-gt-score" x="60" y="58" text-anchor="middle">${Math.round(pct)}</text>` +
    `<text class="rk-gt" x="60" y="76" text-anchor="middle">风险分</text>` +
    `</svg>`
  );
}

/**
 * 营业收入 vs 营收红线（柱状图，viewBox 520×168）。
 * rows 是年报，内部按报告期升序重排（不依赖入参顺序）；limit 为营收红线（元）。
 * 语义：正常柱 var(--brass)、跌破红线 var(--up)、红线虚线 var(--up)、网格 var(--grid)。
 */
export function riskRevenueChartSVG(rows: RiskFinRow[], limit: number): string {
  if (!rows.length) return emptyChartSVG("暂无财务数据");
  const W = 520;
  const H = 168;
  const pl = 46;
  const pr = 12;
  const pt = 24;
  const pb = 28;
  const limitYi = (Number.isFinite(limit) ? limit : 0) / 1e8;
  const data = sortFinAsc(rows).map((r) => ({
    year: String(r.reportDate).slice(0, 4),
    v: (num(r.revenue) ?? 0) / 1e8,
  }));
  const maxBar = Math.max(...data.map((d) => d.v), 0.1);
  const maxV = Math.max(maxBar * 1.2, limitYi * 1.35);
  const iw = W - pl - pr;
  const ih = H - pt - pb;
  const step = iw / data.length;
  const bw = step * 0.52;
  const y = (v: number): number => pt + ih - (v / maxV) * ih;

  let s = `<svg viewBox="0 0 ${W} ${H}" width="100%" role="img" aria-label="营业收入与营收红线">`;
  for (const t of [0, 0.5, 1]) {
    const yy = pt + ih - t * ih;
    s += `<line x1="${pl}" y1="${svgNum(yy)}" x2="${W - pr}" y2="${svgNum(yy)}" stroke="var(--grid)" stroke-width="1"/>`;
    s += `<text class="rk-gt rk-gt-num" x="${pl - 6}" y="${svgNum(yy + 3.5)}" text-anchor="end">${(maxV * t).toFixed(0)}</text>`;
  }
  const ly = y(limitYi);
  s += `<line x1="${pl}" y1="${svgNum(ly)}" x2="${W - pr}" y2="${svgNum(ly)}" stroke="var(--up)" stroke-width="1.2" stroke-dasharray="5 4"/>`;
  data.forEach((d, i) => {
    const x = pl + step * i + (step - bw) / 2;
    const barY = y(d.v);
    const hh = Math.max(1.5, ih - (barY - pt));
    const danger = d.v < limitYi;
    s += `<rect x="${svgNum(x)}" y="${svgNum(barY)}" width="${svgNum(bw)}" height="${svgNum(hh)}" rx="2.5" fill="${danger ? "var(--up)" : "var(--brass)"}" opacity=".92"/>`;
    s += `<text class="rk-gt rk-gt-num" x="${svgNum(x + bw / 2)}" y="${svgNum(barY - 4)}" text-anchor="middle">${d.v >= 10 ? d.v.toFixed(0) : d.v.toFixed(1)}</text>`;
    s += `<text class="rk-gt" x="${svgNum(x + bw / 2)}" y="${H - 8}" text-anchor="middle">${d.year}</text>`;
  });
  return s + "</svg>";
}

/**
 * 净利润 / 扣非净利润折线（viewBox 520×168，含零轴）。
 * 语义：净利润 var(--brass-bright)、扣非 var(--violet)、零轴 var(--line-strong)。
 */
export function riskProfitChartSVG(rows: RiskFinRow[]): string {
  if (!rows.length) return emptyChartSVG("暂无财务数据");
  const W = 520;
  const H = 168;
  const pl = 46;
  const pr = 12;
  const pt = 24;
  const pb = 28;
  const data = sortFinAsc(rows).map((r) => {
    const np = num(r.netProfit) ?? 0;
    const kf = num(r.kcfProfit) ?? num(r.netProfit) ?? 0;
    return { year: String(r.reportDate).slice(0, 4), np: np / 1e8, kf: kf / 1e8 };
  });
  const vals = data.flatMap((d) => [d.np, d.kf]);
  const mx = Math.max(...vals, 0.1);
  const mn = Math.min(...vals, -0.1);
  const iw = W - pl - pr;
  const ih = H - pt - pb;
  const span = mx - mn || 1;
  const y = (v: number): number => pt + ih - ((v - mn) / span) * ih;
  const zero = y(0);
  const step = iw / data.length;
  const px = (i: number): number => pl + step * i + step / 2;
  const line = (key: "np" | "kf", color: string, width: number): string => {
    const pts = data.map((d, i) => `${svgNum(px(i))},${svgNum(y(d[key]))}`).join(" ");
    return `<polyline points="${pts}" fill="none" stroke="${color}" stroke-width="${width}" stroke-linejoin="round" stroke-linecap="round"/>`;
  };

  let s = `<svg viewBox="0 0 ${W} ${H}" width="100%" role="img" aria-label="净利润与扣非净利润">`;
  s += `<line x1="${pl}" y1="${svgNum(zero)}" x2="${W - pr}" y2="${svgNum(zero)}" stroke="var(--line-strong)" stroke-width="1"/>`;
  if (Math.abs(zero - pt) > 11 && Math.abs(zero - (pt + ih)) > 11) {
    s += `<text class="rk-gt rk-gt-num" x="${pl - 6}" y="${svgNum(zero + 3.5)}" text-anchor="end">0</text>`;
  }
  s += `<text class="rk-gt rk-gt-num" x="${pl - 6}" y="${pt + 4}" text-anchor="end">${mx.toFixed(1)}</text>`;
  s += `<text class="rk-gt rk-gt-num" x="${pl - 6}" y="${pt + ih}" text-anchor="end">${mn.toFixed(1)}</text>`;
  s += line("np", "var(--brass-bright)", 2);
  s += line("kf", "var(--violet)", 1.6);
  data.forEach((d, i) => {
    s += `<circle cx="${svgNum(px(i))}" cy="${svgNum(y(d.np))}" r="2.6" fill="var(--brass-bright)"/>`;
    s += `<text class="rk-gt" x="${svgNum(px(i))}" y="${H - 8}" text-anchor="middle">${d.year}</text>`;
  });
  return s + "</svg>";
}
