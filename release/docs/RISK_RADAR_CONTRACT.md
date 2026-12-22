# 风险雷达（ST 风险预警）· 实现契约

> 本文是**唯一契约来源**。所有子代理必须先读本文，不得自行改动接口字段、command 名、导出函数签名。
> 参考实现：`docs/ST风险雷达.html`（本地单页工具，规则与视觉可直接借鉴，但**不得照搬其硬编码色值**）。
> 目标：在「其他」页新增第三个模块「风险雷达」，与「游资动态」「同花顺自选」并列，复用同一套纸面语言。

---

## 0. 一句话目标

输入任意 A 股代码 / 名称，给出「未来 30 天会不会被 ST」的结论 + 中期（下一份年报）风险评分 + 逐条可核的判定依据 + 财务走势 + 公告风险信号；左侧常驻「风险警示股名单」。

---

## 1. 已完成的契约层（**已写入仓库，不要改动**）

| 文件 | 内容 |
|---|---|
| `src/lib/types.ts` | `OtherModule` 已含 `"risk"`；末尾新增 `/* other · 风险雷达 */` 分节：`RiskSource` / `RiskUniverseItem` / `RiskUniverse` / `RiskFinRow` / `RiskForecastRow` / `RiskAppointRow` / `RiskAnnRow` / `RiskStockData` / `RiskProbe` |
| `src/lib/api.ts` | `api.riskUniverse(refresh?)` / `api.riskStock(code, refresh?)` / `api.riskProbe()` |
| `src/lib/state.ts` | `AppState` 新增 `risk*` 字段组（见下），`state` 字面量已初始化 |
| `src/lib/ui.ts` | `icon()` 新增 `shield` / `radar` / `alert` 三个图标 |

### 1.1 state 字段（已存在，直接用）

```ts
riskUniverse: RiskUniverseItem[];   // 全市场名单
riskUniverseAt: number;             // unix 秒，0 = 未拉取
riskUniverseLoading: boolean;
riskUniverseError: string | null;
riskData: RiskStockData | null;     // 当前结果，null = 没查过
riskQuery: string;                  // 搜索框内容（重渲染后回填）
riskCode: string;                   // 当前结果代码
riskLoading: boolean;
riskError: string | null;
riskPane: "list" | "help";          // 左列：名单 / 规则说明
riskFilter: string;                 // 名单过滤词
riskProbe: RiskProbe[] | null;      // 数据源自检
riskProbing: boolean;
```

### 1.2 command 契约（前端 → Rust）

| command | 入参 | 返回 | 说明 |
|---|---|---|---|
| `risk_universe` | `refresh: boolean` | `RiskUniverse` | 全市场 A 股名单（代码/名称/板块），用于联想与风险警示股名单。落 SQLite，TTL 12 小时 |
| `risk_stock` | `code: string`, `refresh: boolean` | `RiskStockData` | 单只票的原始素材（财务/预告/预约披露/公告）。纯进程内缓存，TTL 30 分钟 |
| `risk_probe` | — | `RiskProbe[]` | 数据源自检：3 路各返回 name/ok/ms/note |

Rust 侧函数签名（`src-tauri/src/risk.rs`）：

```rust
pub async fn universe(client: &Client, db_path: &Path, refresh: bool) -> anyhow::Result<RiskUniverse>;
pub async fn stock(client: &Client, code: &str, refresh: bool) -> anyhow::Result<RiskStockData>;
pub async fn probe(client: &Client) -> Vec<RiskProbe>;
```

> ⚠️ **实现时修正（签名）**：`universe` 收的是 `&Path` 而不是 `&Connection`。原因是 `rusqlite::Connection` 是 `Send` 但**不是 `Sync`**，`&Connection` 不是 `Send`，跨 `await` 持有会让 Tauri command 的 future 失去 `Send`（Tauri 硬要求）。这里照项目既有的 `strategy::screen(&client, &db_path, ..)` 范式：函数内部按需在**同步块**里开关连接，连接永不跨 `await` 存活，因此**不需要任何 `unsafe`**。

commands.rs 薄封装（照 `get_lhb_board` 写法）：

```rust
#[tauri::command]
pub async fn risk_universe(state: State<'_, AppState>, refresh: Option<bool>) -> Result<risk::RiskUniverse, String>
#[tauri::command]
pub async fn risk_stock(state: State<'_, AppState>, code: String, refresh: Option<bool>) -> Result<risk::RiskStockData, String>
#[tauri::command]
pub async fn risk_probe(state: State<'_, AppState>) -> Result<Vec<risk::RiskProbe>, String>
```

---

## 2. 数据源（**已实测，照此实现**）

全部走东方财富 `datacenter-web` + `np-anotice`。**禁止使用 `push2.eastmoney.com/api/qt/clist/get`**（实测连续 11 次后触发路径级连接重置，50 分钟未恢复）。

### 2.1 全市场名单 `RPT_LICO_FN_CPD`

```
https://datacenter-web.eastmoney.com/api/data/get
  ?type=RPT_LICO_FN_CPD
  &sty=SECURITY_CODE,SECURITY_NAME_ABBR,TRADE_MARKET
  &filter=(REPORTDATE='<YYYY-MM-DD>')
  &p=<页号>&ps=500
  &source=WEB&client=WEB
```

- `ps` 硬顶 **500**；分页参数**只认 `p`**（`pageNumber` 会被静默忽略并永远返回第 1 页 —— 最阴的坑）。
- `result.pages` 给出总页数（5831 条 → 12 页）。**用返回的 `pages`/`count` 判断，不要用请求的 `ps` 判断。**
- **报告期必须自己算**：`sortColumns/sortTypes` 在该数据集上被完全忽略。按今天的日期依次试探：
  `{y}-09-30` → `{y}-06-30` → `{y}-03-31` → `{y-1}-12-31`，取第一个 `count > 0` 的。
- `TRADE_MARKET` 实际取值：`上交所主板` / `深交所主板` / `深交所创业板` / `上交所科创板` / `北京证券交易所` / `深交所风险警示板` / `上交所风险警示板` / `新三板` / `老三板`。
  - **过滤掉 `新三板`、`老三板`**（不是 A 股）。
- 风险警示判定（前端做，Rust 只回原始 `market` 字段）：
  `market.includes("风险警示板") || /^\*?ST/.test(name)` —— 两个判据都要，科创板/北交所 ST 股不在风险警示板。

### 2.2 财务主要指标 `RPT_F10_FINANCE_MAINFINADATA`

```
?type=RPT_F10_FINANCE_MAINFINADATA
&sty=REPORT_DATE,REPORT_TYPE,REPORT_DATE_NAME,TOTALOPERATEREVE,PARENTNETPROFIT,KCFJCXSYJLR,TOTAL_EQUITY_PK,BPS,ZCFZL,TOTALOPERATEREVETZ,PARENTNETPROFITTZ,KCFJCXSYJLRTZ,ROEJQ,TOTAL_ASSETS_PK
&filter=(SECUCODE="600519.SH")            // 年报：追加 (REPORT_TYPE="年报")
&ps=7&sortColumns=REPORT_DATE&sortTypes=-1&source=WEB&client=WEB
```

- `REPORT_TYPE` 取值：`年报 | 中报 | 一季报 | 三季报`（中文）。
- `REPORT_DATE` 形如 `"2026-09-30 00:00:00"`，前端只取前 10 位 → `YYYY-MM-DD`。
- 所有金额字段单位为**元**；`ZCFZL` 是百分数（`89.15` 表示 89.15%）。
- **数值可能为 `null`**（如净资产为负时 `ROEJQ: null`）→ Rust 一律 `Option<f64>`。
- 该数据集 `sortColumns=REPORT_DATE&sortTypes=-1` **有效**，返回严格新→旧。
- 空结果时 `result` 整个是 `null`（`success:false`, `code:9201`）。
- ⚠️ **实现时实测修正**：`TRADE_MARKET` **不属于**该数据集（会报 `code 9501 · 返回字段不存在`，整个请求失败）。单只票的 `name` / `market` 只能另查一次 `RPT_LICO_FN_CPD`（按 `code + 报告期`，`ps=1`）——这次查询的结果要在进程内缓存 12 小时，否则冷启动每只票会多 1–2 个请求。查不到时用财报里的 `SECURITY_NAME_ABBR` 兜底名称、`market` 留空串。

### 2.3 业绩预告 `RPT_PUBLIC_OP_NEWPREDICT`

```
?type=RPT_PUBLIC_OP_NEWPREDICT
&sty=SECURITY_CODE,SECURITY_NAME_ABBR,NOTICE_DATE,REPORT_DATE,PREDICT_TYPE,PREDICT_CONTENT
&filter=(SECURITY_CODE="000010")(NOTICE_DATE>='<today-720d>')&ps=40&source=WEB&client=WEB
```

- 全部字段是 **string**，0 null。`PREDICT_TYPE` 取值：`预增 | 预减 | 首亏 | 续亏 | 增亏 | 减亏 | 扭亏 | 略增 | 不确定`。
- ⚠️ **实现时实测修正**：该接口同样忽略 `sortColumns`，且默认按 `NOTICE_DATE` **升序**返回——照原 URL 直接 `ps=40` 拿到的是十几年前的预告，对判定毫无用处。必须用 `NOTICE_DATE >=` 收窄时间窗，再在本地倒序后截断。

### 2.4 预约披露 `RPT_PUBLIC_BS_APPOIN`

```
?type=RPT_PUBLIC_BS_APPOIN
&sty=SECURITY_CODE,REPORT_TYPE,REPORT_YEAR,REPORT_DATE,REPORT_TYPE_NAME,FIRST_APPOINT_DATE,APPOINT_PUBLISH_DATE,ACTUAL_PUBLISH_DATE,IS_PUBLISH
&filter=(SECURITY_CODE="000010")&ps=12&sortColumns=REPORT_DATE&sortTypes=-1&source=WEB&client=WEB
```

- `REPORT_TYPE` 是**数字字符串**：`1`=一季报 `2`=半年报 `3`=三季报 `4`=年报。
- `REPORT_TYPE_NAME` 形如 `"2026年 三季报"`（年份后有半角空格）。
- `IS_PUBLISH` 是 string `"0"/"1"`。

### 2.5 公告 `np-anotice`

```
https://np-anotice-stock.eastmoney.com/api/security/ann
  ?sr=-1&page_size=100&page_index=1&ann_type=A&client_source=web&stock_list=<code>
```

- `page_size` 硬顶 **100**。越界回 `list: []`（不报错）。
- **`success` 是 number `1`，不是 bool！**（datacenter 那边是 bool，两个 host 要分开建模）
- `list[].notice_date` = `"2026-11-28 00:00:00"`（时分秒恒 0）→ 取前 10 位。
- `list[].title` 形如 `"*ST美丽:简式权益变动报告书(郑财)"` —— **带「简称:」前缀**，规则匹配前要先剥掉：`replace(/^[^：:_]{1,20}[：:_]\s*/, "")`。

### 2.6 解析硬约束（Rust 侧）

1. `result` 可能整个是 `null` → `Option<DcResult>`，不要 `result: DcResult`。
2. 两个 host 的 `success` 类型不同（datacenter `bool` / np-anotice `number`）。
3. 代码/年份/类型一律 `String`（前导零会丢）。
4. 数值一律 `Option<f64>`（null 真实存在）。
5. `sty` 拼错字段名 → **整个请求失败**（`code:9501`），sty 用 `const` 常量集中管理。
6. 超时：connect 8s / total 15s。对**连接错误 / 5xx / 空响应**重试最多 3 次，退避 500ms→1.5s→4s；**不要**对 `code 9201/9501` 重试。
7. 报告期 12 页串行抓（实测 3–4s，无风控）；建议 4 页一批并发以提速到 ~1.5s。
8. 请求头必须带 `User-Agent`（Chrome UA）+ `Referer: https://data.eastmoney.com/`。

---

## 3. 规则引擎契约（`src/lib/risk.ts`，**新建**）

> 纯函数，无 DOM、无状态。参考 `docs/ST风险雷达.html` 的 `evaluate()` / `evaluate30()` / `scanAnn()` / `caseStatus()`，但**必须改用 `Risk*` 类型入参**，不得依赖全局变量。

### 3.1 必须导出的类型

```ts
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
  score: number;              // 0–100
  level: RiskLevel;
  label: string;              // 「极高风险」/「高风险」/「中风险」/「低风险」
  headline: string;           // 一句话结论文案（可含 <b>）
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
  yearA: string;              // 最近年报年份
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
  periodName: string;         // 最新报告期名，如「2026三季报」
  periodDate: string;         // YYYY-MM-DD
  isAnnual: boolean;          // 最新一期是否年报
  consecLoss: number;         // 连续亏损年数
}

export interface RiskAnnHit {
  ruleId: string;
  label: string;
  /** bad / high / mid / info / good */
  sev: string;
  items: RiskAnnRow[];        // 最多 3 条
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
  label: string;              // 「已是 *ST」/「已是 ST」/「高风险」/「中风险」/「低风险」
  big: string;                // 「已经是」/「会 ST」/「很可能」/「有可能」/「不会」
  verdict: string;            // 一段话（可含 <b>）
  headline: string;
  reasons: Array<{ sev: RiskItemSev; text: string }>;
  from: string;               // YYYY-MM-DD
  to: string;                 // YYYY-MM-DD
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
  note: string;               // 可含 <b>
}
```

### 3.2 必须导出的函数

```ts
/** 板块与营收红线（按代码前缀判定） */
export function riskBoardOf(code: string): RiskBoard;

/** 全市场名单里筛「风险警示股」 */
export function riskWarningStocks(universe: RiskUniverseItem[]): RiskUniverseItem[];

/** 是否 ST / *ST */
export function riskIsST(name: string): { stNow: boolean; star: boolean };

/** 名称 / 代码联想：传入已过滤的候选，返回前 8 条 */
export function riskSuggest(universe: RiskUniverseItem[], keyword: string): RiskUniverseItem[];

/** 中期风险 */
export function riskEvaluate(data: RiskStockData): RiskEval;

/** 未来 30 天窗口 */
export function riskEvaluate30(data: RiskStockData, ev: RiskEval): RiskEval30;

/** 解析：把 RiskStockData 拆成年报 / 全周期 / 预告 / 公告，已是前端可直接用的形态 */
export function riskSplitData(data: RiskStockData): {
  annual: RiskFinRow[];
  periods: RiskFinRow[];
  announcements: RiskAnnRow[];
};

/** 风险分对应的语义色 token 名（不返回色值，返回 "up" | "brass" | "down" | "muted"） */
export function riskLevelTone(level: RiskLevel): "up" | "brass" | "down" | "muted";
```

### 3.3 必须导出的 SVG 图表（纯字符串，**不用 Canvas**）

```ts
/** 风险分环形仪表，size 像素 */
export function riskGaugeSVG(score: number, level: RiskLevel, size?: number): string;

/** 营业收入 vs 红线的柱状图；rows 为年报，时间升序；limit 为营收红线（元） */
export function riskRevenueChartSVG(rows: RiskFinRow[], limit: number): string;

/** 净利润 / 扣非净利润折线（含零轴）；rows 为年报，时间升序 */
export function riskProfitChartSVG(rows: RiskFinRow[]): string;
```

**SVG 硬约束**：
- 一律用 `viewBox` + `width="100%"`，`preserveAspectRatio` 默认，容器控制尺寸（`.rk-chart svg { width:100%; height:auto }`）。
- **颜色一律用 CSS 变量**，写成 `stroke="var(--up)"` / `fill="var(--brass)"` 这种形式，**禁止硬编码 hex**（深/浅两套主题必须同时成立）。
- 文字用 `class` 而不是 inline `font-size`/`fill`，例如 `<text class="rk-gt">`，样式在 styles.css 里定义。唯一例外是坐标轴数值，允许 `class="rk-gt rk-gt-num"`。
- 字号最小 **10px**（项目硬约束，其他页最小 10.5px）。
- 图表高度：条形 168px、折线 168px（viewBox 内部），1080×720 下两图并排或上下堆叠都要能看。

### 3.4 规则口径（照参考实现，但要点必须落地）

**中期评分（`riskEvaluate`）**：
1. 当前状态：`*ST` → 100 分锁定极高风险；`ST` → 至少 80 分锁定高风险；正常 → 0 分起算。
2. 最近年报组合指标：扣非前后净利润孰低 < 0 **且** 营收 < 板块红线（主板 3 亿 / 创业板·科创板 1 亿 / 北交所 5000 万）→ +55 分。
3. 期末净资产为负 → +50 分；BPS < 1 或净资产较上年缩水过半 → +15 分。
4. 最新季报年化推演下一份年报：亏损 + 年化营收 < 红线 → +30；接近红线（<1.25 倍）→ +18。
5. 连续亏损年数 ≥ 2 → `min(14, 5 + 年数*3)`。
6. 资产负债率 > 85% → +8。
7. 业绩预告（近 640 天）为预亏/续亏/首亏 → +12；预减/略减 → +6。
8. 公告关键词规则命中：每类只计一次。
9. **封顶规则**：未戴帽且财务硬红线未成立时，分数上限 **58**（避免规范类信号把结论抬成财务类高风险）。
10. 分级：`*ST` → `sev/极高风险`；`ST` → `high/高风险`；score ≥ 60 → `high`；≥ 28 → `mid`；否则 `low`。

**公告关键词规则表**（`ANN_RULES`，照参考实现 486–507 行，权重不可随意改）：

| id | 权重 | 标签 |
|---|---|---|
| `xst` | 100 | 已被实施退市风险警示 |
| `prest` | 30 | 提示可能被实施风险警示 |
| `st` | 78 | 涉及其他风险警示 |
| `delist` | 32 | 退市风险提示公告 |
| `cancel` | -22 | 撤销风险警示事项 |
| `fraud` | 95 | 虚假记载 / 重大违法退市 |
| `director` | 70 | 董事无法保证定期报告真实性 |
| `penalty` | 65 | 证监会行政处罚 |
| `ic` | 60 | 内控审计非标 / 重大缺陷 |
| `defect` | 55 | 信息披露 / 规范运作重大缺陷 |
| `probe` | 32 | 被证监会立案调查 |
| `sanction` | 14 | 交易所纪律处分 / 监管函 |
| `inquiry` | 4 | 交易所问询函 |
| `audit` | 30 | 审计意见非标信号 |
| `occupy` | 24 | 资金占用 / 违规担保 |
| `late` | 16 | 定期报告披露异常 |
| `abnormal` | 6 | 股价异常波动 |

每条规则带 `neg` 排除正则（排除例行披露 / 已整改），照参考实现逐条搬。
**同一标题只归入优先级最高的一个类别**（`break`），避免重复计数。

**30 天窗口（`riskEvaluate30`）**：
- 已戴帽：看近 90 天是否有「可能被终止上市」；近 360 天信息披露违规是否**未结案**（未结案 → 加速器，+40）。
- 未戴帽：① 近 30 天是否有「实施风险警示」公告 → +95；② 近 90 天「可能被实施 / 可能被终止上市」→ +45；③ 未来 30 天是否有**年报**披露（`REPORT_TYPE === "4"`）→ 已触及组合指标 +55，否则 +12；④ 近 60 天规范类（occupy/late/audit）→ +30；⑤ 近 360 天信息披露违规：**立案未结案 / 已收事先告知书 → 直接判「会 ST」，score 抬到 ≥88**。
- 分级：`*ST` 100；`ST` ≥85；≥55 高风险；≥25 中风险；否则低风险。
- `big` 文案：`已经是` / `会 ST` / `很可能` / `有可能` / `不会`。

**案件状态（`caseStatus`）**：`none` / `pending`（只有立案）/ `notice`（已收事先告知书）/ `closed`（已收决定书或终止调查）。区分「针对公司」与「针对个人/子公司」——后者不进结论，只进 `watch`。

---

## 4. 视图契约（`src/views/risk.ts`，**新建**）

### 4.1 必须导出

```ts
/** 整个模块的 stage（对应 other.ts 的 renderOtherStage 分支） */
export function renderRiskStage(): string;
/** 局部刷新（保留滚动位置），main.ts 与 other.ts 都调它 */
export function updateRiskStage(): void;
```

### 4.2 `other.ts` 的接入点（`src/views/other.ts`）

1. `MODULES` 数组（**154–157 行**）末尾追加：
   ```ts
   { key: "risk", label: "风险雷达", hint: "输入代码 / 名称，看它离 ST 有多远" },
   ```
2. `renderOtherStage()`（**181–188 行**）改为三分支：
   ```ts
   const isIwc = state.otherModule === "iwc";
   const isRisk = state.otherModule === "risk";
   return `<div class="oh-scroll" data-stage-module="${state.otherModule}">
     ${renderModuleSwitch()}
     ${isRisk ? renderRiskStage() : isIwc ? renderIwcStage() : renderLhbStage()}
   </div>
   <div class="oh-foot"><span>${icon("info", 12)}</span><span>${isRisk ? RISK_FOOT : isIwc ? IWC_FOOT : FOOT}</span></div>`;
   ```
3. 新增常量 `RISK_FOOT`：
   ```
   数据来源：东方财富公开数据接口（财务指标、业绩预告、定期报告预约披露、公司公告）。口径：财务类退市风险警示依据「净利润（扣非前后孰低）为负且营业收入低于门槛」——沪深主板 3 亿元、创业板/科创板 1 亿元、北交所 5000 万元——以及「期末净资产为负」「审计意见为无法表示意见或否定意见」；规范类事项仅通过公告关键词提示，无法替代人工核查。风险警示的最终认定权在交易所。仅作复盘用途，不构成投资建议。
   ```
4. `updateOtherStage()`（198–214 行）**不用改**（已靠 `data-stage-module` 通用）。

⚠️ 不要在 `other.ts` 里写任何风险雷达的渲染逻辑，全部委托给 `views/risk.ts`。

### 4.3 布局（**1080×720 必须好看**）

```
.oh-scroll
├── 模块切换器（existing）
├── .rk-bar          标题「风险雷达」+ 铜金 kicker「ST 预警」+ 右侧指标（名单只数 / 数据时间）+ 自检按钮
├── .rk-search       搜索行：.rk-field（输入框 + 联想浮层 #rk-sugg）+ 查询按钮 + 示例 chips
└── .oh-workbench.rk-workbench
    ├── 左列 .oh-col.oh-list-col.rk-list-col
    │   ├── .oh-col-head：切换「名单 / 规则」+ 过滤词输入
    │   └── .oh-list-body：风险警示股名单（.rk-item 卡片）或规则说明（.rk-help）
    └── 右列 .oh-col
        └── .oh-panel-body.rk-result-body：结果（滚动）
```

**结果区结构**（顺序固定）：

1. **结论卡** `.rk-verdict`（按 `level` 上色：`sev/high` 朱砂、`mid` 铜金、`low` 青瓷）：
   - 左：`.rk-vd-copy` — 小标题「结论 · 未来 30 天（from 至 to）」+ 大字 `big`（`.rk-vd-big`）+ `verdict` + 底部小字（参考分 / 近 30 天公告数 / 抓取时间）
   - 右：`riskGaugeSVG(ev30.score, ev30.level)` 仪表
2. **身份行** `.rk-id`：名称（serif 大字）+ 代码 + 板块 + 状态徽标（`*ST`/`ST`/正常）+ 营收红线徽标
3. **判断依据** `.rk-reasons`：每条 `.rk-reason.is-<sev>`（左侧圆点 + 文本）
4. **下一份定期报告** `.rk-winpill`
5. **watch 提醒** `.rk-watch`（仅未戴帽且有条目时显示）
6. **中期风险卡** `.rk-card`：标题「中期风险（下一份年报）」+ 右侧「综合评分 xx/100」+ `headline` + 4 个指标 `.rk-metrics`（营收/净利/净资产/负债率）+ 判定明细 `.rk-rules`（每条：圆点 + 标题 + 说明 + 右标签「触发/需关注/通过/待核查」）
7. **财务走势卡** `.rk-card`：两图并排 `.rk-charts`（营收 vs 红线 / 净利润·扣非）
8. **公告风险信号卡** `.rk-card`：`.rk-hits`（每条 `.rk-hit`：标签 + 3 条公告标题）+ 近期公告 `.rk-anns`（10 条，前 30 天带「30天内」小标）

**空态**（未查询时右列）：`.rk-hero` 居中 —— 铜金大标题「输入股票代码，看它离 ST 有多远」+ 一段说明 + 3 个推荐示例 chip。

**加载态**：`.rk-skel` 骨架（复用 `.sk` 的 shimmer 观感，自己写在 `.rk-` 下）。

**错误态**：`.rk-error`（朱砂细边 + 可重试按钮）。

### 4.4 交互（data-* 标记，事件由 `main.ts` 委托）

| 标记 | 动作 |
|---|---|
| `[data-risk-query]` | 点查询按钮 → 用 `#rk-q` 当前值查询 |
| `#rk-q` `input` | 更新 `state.riskQuery` + 联想浮层（由 main.ts 绑定） |
| `[data-risk-code="600519"]` | 直接查该代码（名单行 / 示例 chip） |
| `[data-risk-pane="list"\|"help"]` | 切左列 |
| `[data-risk-probe]` | 数据源自检 |
| `[data-risk-refresh]` | 强制刷新当前代码（`refresh = true`） |
| `#rk-filter` `input` | 名单过滤（写 `state.riskFilter`） |
| `[data-risk-retry]` | 错误态重试 |

**键盘**：`#rk-q` 内 `Enter` 查询、`Esc` 关联想、`↑/↓` 选联想项。联想浮层用 `.rk-sugg`（**不要**改造 `src/lib/dropdown.ts`）。

---

## 5. 样式契约（`src/styles.css`，串行区，**由主代理最后合并**）

- 全部新类以 **`.rk-`** 前缀，追加在 `src/styles.css` **5055 行之后**新开分节，不得改动既有规则。
- **只用语义 token**：`--bg / --bg-deep / --surface / --surface-2 / --surface-3 / --surface-hover / --text / --text-strong / --muted / --faint / --line / --line-strong / --brass / --brass-bright / --brass-text / --brass-soft / --brass-line / --up / --up-soft / --down / --down-soft / --violet / --radius / --radius-sm / --ease`。**禁止任何 hex**。
- 小字铜金强调必须用 `--brass-text`（浅色主题对比度已校准）。
- 字号：正文 ≥ 12px，最小 10.5px；其他页是全产品字号最大的一屏，不要用小字堆信息。
- 响应式必须在 `@media (max-width: 1200px)` 与 `@media (max-height: 800px)` 下已经好看（1080×720 是最小窗口，这两个 query 运行时恒命中）。
- 动效：只允许边框/颜色/1px 位移；必须写 `@media (prefers-reduced-motion: reduce)` 兜底。
- 不许 `transform: scale()`。

---

## 6. 写域划分与禁止事项

| 写域 | 子代理 | 可写文件 | 禁止 |
|---|---|---|---|
| A · Rust | `rust-risk` | `src-tauri/src/risk.rs`（新建）、`src-tauri/src/commands.rs`（仅追加）、`src-tauri/src/lib.rs`（仅 2 处）、`src-tauri/src/db.rs`（仅建表 + 3 函数） | 改 `Cargo.toml`、改既有表、碰前端任何文件 |
| B · 规则引擎 | `logic-risk` | `src/lib/risk.ts`（新建） | 碰任何其它文件（尤其 `types.ts` / `api.ts` / `state.ts` 已定稿） |
| C · 视图 | `view-risk` | `src/views/risk.ts`（新建）、`src/views/other.ts`（仅 3 处接入点） | 碰 `main.ts` / `styles.css` / `lib/*` |
| 串行区 | 主代理 | `src/main.ts`、`src/styles.css`、`src/lib/mock.ts`、`src/lib/mockApi.ts`、`docs/DESIGN.md` | — |

**交付条件**：A 必须 `cargo check --manifest-path src-tauri/Cargo.toml` 通过；B、C 必须 `pnpm build`（= `tsc --noEmit` + `vite build`）通过。

---

## 7. 增补 · 关注名单（未戴帽的「需要关注」）

用户反馈「怎么全部都是已经 st 的在列表，需要关注的、不是 st 的没在呢？」之后新增。

- **数据**：`RiskUniverseItem` 增加 `revenue / netProfit / bps: number | null`，来自同一份 `RPT_LICO_FN_CPD`（`STY_UNIVERSE` 追加 `TOTAL_OPERATE_INCOME,PARENT_NETPROFIT,BPS`，**不增加请求**）。SQLite `risk_universe` 表加 `revenue REAL / net_profit REAL / bps REAL` 三列（`migrate()` 里 `has_column` 幂等补列，旧缓存清空重拉）。
- **规则**（`src/lib/risk.ts`）：`riskAnnualFactor(reportDate)` → 3 月 ×4、6 月 ×2、9 月 ×4/3、12 月 ×1；`riskWatchStocks(universe, reportDate): RiskWatchStock[]` 从全市场剔除已戴帽（`riskIsST` / 风险警示板）后筛：
  - 归母净利润 < 0 且 年化营收 < 板块红线 → `年化触线`（severity 3）
  - 每股净资产 < 0 → `净资产为负`（severity 3）
  - 亏损且年化营收 < 红线 1.25 倍 → `接近红线`（severity 1）
  - 输出按 severity 降序 → netProfit 升序 → code 升序
- **状态**：`state.riskUniverseReportDate: string`（`universe.reportDate`），`riskPane: "list" | "watch" | "help"`。
- **视图**：左列 PANES 改「风险警示 / 关注 / 规则」三档；`renderWatchList()` / `renderWatchItem()`；行尾 `.rk-wtags` / `.rk-wtag.is-sev|is-mid` 写命中理由；顶栏 metric 加「关注名单」；hero 与帮助文案同步。

---

## 8. 增补 · 会 ST 页签 + 刷新不抖动 + 搜索定位

- **会 ST 口径（第二次修订）**：≠ 关注名单的 severity 子集。必须按 30 天结论：`riskEvaluate30(data, ev).big === "会 ST"`（「未判决即视为会 ST」：立案未结案 / 已收事先告知书）。
- **候选池**：`risk_willst_candidates`（Rust，扫全市场公告 `np-anotice-stock` 无 stock_list，`page_size=100/page_index=1..500`，标题含「立案告知书 / 立案调查 / 被中国证监会立案 / 行政处罚事先告知书 / 行政处罚决定书 / 涉嫌信息披露违法违规 / 涉嫌违法违规」的 6 位 A 股代码，去重，6h 进程内缓存）∪ 关注名单 → 去重。
- **筛选**（`main.ts` `ensureRiskWillStScan`）：对候选 4 并发 `api.riskStock(code)` → `riskEvaluate` + `riskEvaluate30` → 只有 `big === "会 ST"` 的进 `state.riskWillSt: RiskWillStHit[]`。进度 `state.riskWillStProgress {done,total,phase:"scan"|"eval"}`；`state.riskWillStLoading` / `riskWillStError` / `riskWillSt === null` 表示还没筛过。切到 willst 页签自动开筛；`[data-risk-willst-scan]` 重筛。
- **`riskPane` 加 `"willst"`**：左列 PANES 四档「风险警示 / 关注 / 会 ST / 规则」；`renderWillStList()` 读 `state.riskWillSt`（null→进度/开始按钮；数组→命中列表）。`renderWillStHit` 行用 `.rk-wtag is-sev` 写「会 ST」。
- **刷新抖动**：`renderResult()` 里 `state.riskLoading` 时往 `parts` 里 push `.rk-busy` 的旧做法删除（它占文档流 → 上下跳）。改为 `renderPanelColumn()` 在 `state.riskData !== null && state.riskLoading` 时输出 `.rk-panel-col` 内的绝对定位 `.rk-refreshing` 悬浮角标（`position:absolute; pointer-events:none`），不占位。
- **搜索定位**：`runRiskQuery` 成功后（`main.ts` 的 `revealRiskListedStock`）若代码在左列任一名单（会 ST 名单看 `state.riskWillSt`）：切对应页签（`list` / `willst` / `watch`）、清除过滤词、把该 `.rk-item` 滚到 `.oh-list-body` 视野中间并加 `.is-located` 短暂高亮（1.6s 动画）。
- **并发提速（多线程）**：`willst_candidates` 的 500 页公告扫描由串行改为 8 路并发（`tauri::async_runtime::spawn` 分批 8 页、按页序回填）→ 实测 47s → **12.1s**；**16 路会被接口限流（500 页全失败）→ 8 是安全上限**。前端 `ensureRiskWillStScan` 的逐只核实 worker 4 → **8 并发**。
