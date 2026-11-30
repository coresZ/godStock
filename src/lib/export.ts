/**
 * 导出模板工具。
 *
 * 与仓库根目录的 `导出模板.csv` 对齐：UTF-8 带 BOM、CRLF、表头「代码,名称,市场」，
 * 代码带交易所后缀（.SH / .SZ / .BJ / .HK），市场使用中文标签（上海 / 深圳 / 北交所 / 港股）。
 * 不引入任何第三方依赖。
 *
 * 交易所判定以**代码前缀**为准（A 股 / 场内基金的代码段是权威口径）；`market` 只在
 * 代码无法判定时兜底。原因：同花顺 `market_type` 的 `HS` 是「沪深」而不是「上海」，
 * 问财同步又把北交所记成 `"0"`，直接照 market 硬转会导出错误后缀。港股是唯一需要
 * 显式 market 参与判定的场景（5 位代码）。
 */

export interface ExportStock {
  code: string;
  name: string;
  market?: string;
}

type Exchange = "SH" | "SZ" | "BJ" | "HK";

const BOM = "\uFEFF";
const HEADER = "代码,名称,市场";

const SUFFIX: Record<Exchange, string> = { SH: "SH", SZ: "SZ", BJ: "BJ", HK: "HK" };
const MARKET_LABEL: Record<Exchange, string> = { SH: "上海", SZ: "深圳", BJ: "北交所", HK: "港股" };

interface ParsedCode {
  /** 去掉交易所后缀 / 前缀后的代码本体；空串表示这条记录没有可用代码。 */
  base: string;
  /** 能判定的交易所；空串表示代码与 market 都无法判定。 */
  exchange: Exchange | "";
}

function normalizeCode(code: string): string {
  return String(code ?? "").trim().toUpperCase().replace(/\s+/g, "");
}

/** 把各种 market 写法归一成交易所；`STAR` 是科创板（沪），按交易所口径归 SH。 */
function normalizeMarket(market?: string): Exchange | "" {
  switch (String(market ?? "").trim().toUpperCase()) {
    case "HS":
    case "SH":
    case "1":
    case "上海":
    case "沪":
    case "沪市":
    case "科创板":
    case "科创":
      return "SH";
    case "GEM":
    case "SZ":
    case "0":
    case "深圳":
    case "深":
    case "深市":
    case "创业板":
    case "创业":
      return "SZ";
    case "BSE":
    case "BJ":
    case "北交所":
      return "BJ";
    case "HK":
    case "港股":
      return "HK";
    default:
      return "";
  }
}

/** A 股 / 场内基金的交易所由代码前缀决定（北交所先判，避免 920 被 9 抢走）。 */
function exchangeByCodePrefix(base: string): Exchange | "" {
  if (/^(43|83|87|920)/.test(base)) return "BJ";
  if (/^(5|6|9)/.test(base)) return "SH";
  if (/^(15|16|18|0|3)/.test(base)) return "SZ";
  return "";
}

function parseCode(code: string, market?: string): ParsedCode {
  const raw = normalizeCode(code);
  if (!raw) return { base: "", exchange: "" };

  // 已经带后缀（600519.SH / 00700.HK）或前缀（SH600519）时，以后缀 / 前缀为准。
  const suffixed = raw.match(/^(.+)[._-](SH|SZ|BJ|HK)$/);
  if (suffixed) return { base: suffixed[1], exchange: suffixed[2] as Exchange };
  const prefixed = raw.match(/^(SH|SZ|BJ|HK)(\d{4,6})$/);
  if (prefixed) return { base: prefixed[2], exchange: prefixed[1] as Exchange };

  const explicit = normalizeMarket(market);

  // 港股：显式 HK / 港股，或 5 位数字代码（A 股与场内基金都是 6 位）。
  if (explicit === "HK" || /^\d{5}$/.test(raw)) {
    const base = /^\d+$/.test(raw) && raw.length < 5 ? raw.padStart(5, "0") : raw;
    return { base, exchange: "HK" };
  }

  const byPrefix = exchangeByCodePrefix(raw);
  if (byPrefix) return { base: raw, exchange: byPrefix };
  return { base: raw, exchange: explicit };
}

/** 补交易所后缀：`600519` → `600519.SH`；已带后缀时只做大小写归一。 */
export function exportCode(code: string, market?: string): string {
  const parsed = parseCode(code, market);
  if (!parsed.base) return "";
  return parsed.exchange ? `${parsed.base}.${SUFFIX[parsed.exchange]}` : parsed.base;
}

/** 导出模板里的中文市场列：上海 / 深圳 / 北交所 / 港股。 */
export function exportMarketLabel(code: string, market?: string): string {
  const { exchange } = parseCode(code, market);
  return exchange ? MARKET_LABEL[exchange] : "";
}

function csvCell(value: string): string {
  return /[",\r\n]/.test(value) ? `"${value.replace(/"/g, '""')}"` : value;
}

/**
 * 生成与 `导出模板.csv` 完全同构的 CSV 文本：
 * `\uFEFF` + `代码,名称,市场` + CRLF，最后一行同样以 CRLF 结尾。
 * 按导出代码稳定去重（保留第一次出现），空名称回落为代码。
 */
export function templateCsv(stocks: ExportStock[]): string {
  const lines = [HEADER];
  const seen = new Set<string>();
  for (const stock of stocks) {
    const parsed = parseCode(stock?.code ?? "", stock?.market);
    if (!parsed.base) continue;
    const code = parsed.exchange ? `${parsed.base}.${SUFFIX[parsed.exchange]}` : parsed.base;
    if (seen.has(code)) continue;
    seen.add(code);
    const name = String(stock.name ?? "").trim() || code;
    const label = parsed.exchange ? MARKET_LABEL[parsed.exchange] : "";
    lines.push(`${csvCell(code)},${csvCell(name)},${csvCell(label)}`);
  }
  return `${BOM}${lines.join("\r\n")}\r\n`;
}
