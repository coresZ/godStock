//! 风险雷达（「其他 · 风险雷达」ST 预警）数据层。
//!
//! 数据源全部是东方财富的公开接口：全市场名单（`RPT_LICO_FN_CPD`）、主要财务指标
//! （`RPT_F10_FINANCE_MAINFINADATA`）、业绩预告（`RPT_PUBLIC_OP_NEWPREDICT`）、
//! 定期报告预约披露（`RPT_PUBLIC_BS_APPOIN`）与公司公告（`np-anotice`）。
//! 这里只负责抓取 / 解析 / 缓存，规则计算全在前端 `src/lib/risk.ts`，
//! 前端不直接联网（项目红线），所有 HTTP 都留在本文件。
//!
//! 实测踩过的坑（改代码前先看，别踩回去）：
//!
//! 1. **禁止**走 `push2.eastmoney.com/api/qt/clist/get`：实测连续 11 次后触发路径级
//!    连接重置、50 分钟不恢复。全市场名单只能走 `RPT_LICO_FN_CPD`。
//! 2. datacenter 的分页参数**只认 `p`**，`pageNumber` 会被静默忽略并永远返回第 1 页。
//!    只能用响应里的 `result.pages` / `result.count` 判断是否取完，**不要**用请求的
//!    `ps` 反算（`ps` 会被硬顶到 500）。
//! 3. `RPT_LICO_FN_CPD` 上 `sortColumns` / `sortTypes` 被完全忽略，拿到的是过期报告期
//!    —— 报告期必须自己从今天往前试（见 `resolve_report_period`）。
//! 4. `RPT_PUBLIC_OP_NEWPREDICT` 同样忽略 `sortColumns`，且默认按公告日**升序**返回：
//!    直接 `ps=40` 拿到的是最早的 40 条（十几年前的），对判定毫无用处。这里用
//!    `NOTICE_DATE >=` 收窄窗口，再在本地倒序（见 `fetch_forecast`）。
//! 5. `sty` 里拼错一个字段名会让**整个请求**失败（`success:false, code:9501`），
//!    所以 sty 一律用下面的常量集中管理，不要就地拼字符串。
//! 6. `result` 可能整个是 `null`（`success:false, code:9201`）→ 用 `Option<DcResult>`；
//!    两个 host 的 `success` 类型不同：datacenter 是 **bool**，np-anotice 是 **number 1**，
//!    所以分开建模（`DcEnvelope` / `AnnEnvelope`）。
//! 7. 数值字段可能为 `null`（净资产为负时 `ROEJQ: null`）→ 一律 `Option<f64>`；
//!    代码 / 年份 / 类型是字符串，前导零不能丢 → 一律 `String`。
//! 8. 日期形如 `"2026-09-30 00:00:00"` → 只取前 10 位。

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use chrono::{Datelike, Duration as ChronoDuration, Local, NaiveDate};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::db;

/// 与 `source.rs` / `lhb.rs` 保持一致的 Chrome UA（那两个是私有常量，这里复制一份）。
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const DC_BASE: &str = "https://datacenter-web.eastmoney.com/api/data/get";
const ANN_BASE: &str = "https://np-anotice-stock.eastmoney.com/api/security/ann";
const EM_REFERER: &str = "https://data.eastmoney.com/";

/// `sty` 常量（拼错字段名 → `code 9501` 整个请求失败，所以集中管理）。
const STY_UNIVERSE: &str =
    "SECURITY_CODE,SECURITY_NAME_ABBR,TRADE_MARKET,TOTAL_OPERATE_INCOME,PARENT_NETPROFIT,BPS";
const STY_FIN: &str = "SECURITY_NAME_ABBR,REPORT_DATE,REPORT_TYPE,REPORT_DATE_NAME,TOTALOPERATEREVE,PARENTNETPROFIT,KCFJCXSYJLR,TOTAL_EQUITY_PK,BPS,ZCFZL,TOTALOPERATEREVETZ,PARENTNETPROFITTZ,KCFJCXSYJLRTZ,ROEJQ";
const STY_FORECAST: &str =
    "SECURITY_CODE,SECURITY_NAME_ABBR,NOTICE_DATE,REPORT_DATE,PREDICT_TYPE,PREDICT_CONTENT";
const STY_APPOINT: &str = "SECURITY_CODE,REPORT_TYPE,REPORT_YEAR,REPORT_DATE,REPORT_TYPE_NAME,FIRST_APPOINT_DATE,APPOINT_PUBLISH_DATE,ACTUAL_PUBLISH_DATE,IS_PUBLISH";

/// 名单分页：`ps` 硬顶 500，5831 条 → 12 页。`pages` 只信响应，不信请求参数。
const UNIVERSE_PAGE_SIZE: i64 = 500;
/// 页数上限（只做防御，正常 12 页）。
const UNIVERSE_PAGE_CAP: i64 = 24;
const ANNUAL_PS: i64 = 7;
const PERIOD_PS: i64 = 6;
const FORECAST_PS: i64 = 50;
const FORECAST_PAGE_CAP: i64 = 3;
const FORECAST_ROWS_MAX: usize = 40;
/// 业绩预告只关心近两年（前端规则用 640 天窗口）。
const FORECAST_WINDOW_DAYS: i64 = 720;
const APPOINT_PS: i64 = 12;
const ANN_PAGE_SIZE: i64 = 100;
/// 「会 ST」公告候选全市场扫描：最多 500 页 × 100 条（`total_hits` 封顶 50000）。
const WILLST_SCAN_MAX_PAGES: i64 = 500;
/// 公告扫描的并发页数：500 页串行 ~47s，8 路并发 ~12s。
/// 实测 16 路会被公告接口限流（500 页全部失败）→ 8 是安全上限，不要加。
const WILLST_SCAN_CONCURRENCY: i64 = 8;
/// 公告候选扫描结果缓存 6 小时（500 页并行约 8 秒，一次就够）。
const WILLST_SCAN_TTL: i64 = 6 * 3600;
/// 自检用探针代码（财报 / 预约披露 / 公告都齐全的票）。
const PROBE_CODE: &str = "600519";

/// datacenter 的「返回数据为空」业务码：不是错误，按空页处理。
const DC_CODE_EMPTY: i64 = 9201;

const UNIVERSE_TTL: i64 = 12 * 3600;
const STOCK_TTL: i64 = 30 * 60;
/// 报告期探测结果缓存：一个季度只会真正探测一两次。
const REPORT_PERIOD_TTL: i64 = 12 * 3600;

/// 单请求总超时（连接超时沿用 `source::client()` 的 6s）。
const REQ_TIMEOUT: Duration = Duration::from_secs(15);
/// 连接错误 / 5xx / 空响应的退避（最多重试 3 次）。业务码 9201/9501 **不重试**。
const RETRY_BACKOFF_MS: [u64; 3] = [500, 1500, 4000];

/* ————————————————— 前端契约（字段与 src/lib/types.ts 一一对应） ————————————————— */

/// 全市场股票池条目：既做搜索联想，也用来筛「风险警示股名单」与「关注名单」。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RiskUniverseItem {
    pub code: String,
    pub name: String,
    /// 东财板块名，如「沪市主板」「深交所风险警示板」；取不到为空串
    pub market: String,
    /// 最新报告期营业总收入（元）
    pub revenue: Option<f64>,
    /// 最新报告期归母净利润（元）
    pub net_profit: Option<f64>,
    /// 最新报告期每股净资产（元），为负 = 归母净资产为负
    pub bps: Option<f64>,
}

/// 全市场名单。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RiskUniverse {
    /// 已按代码去重升序
    pub items: Vec<RiskUniverseItem>,
    /// 名单所属报告期 YYYY-MM-DD
    pub report_date: String,
    /// "network" | "cache"
    pub source: String,
    /// unix 秒
    pub fetched_at: i64,
    pub warning: Option<String>,
}

/// 主要财务指标一期（年报或季报）。金额单位：元，比率为百分数。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RiskFinRow {
    /// 报告期 YYYY-MM-DD
    pub report_date: String,
    /// 「年报」/「三季报」…，缺失为空串
    pub report_type: String,
    /// 展示名，如「2024年报」
    pub report_name: String,
    pub revenue: Option<f64>,
    pub net_profit: Option<f64>,
    /// 扣非净利润
    pub kcf_profit: Option<f64>,
    /// 归母净资产
    pub equity: Option<f64>,
    /// 每股净资产（元）
    pub bps: Option<f64>,
    /// 资产负债率 %
    pub debt_ratio: Option<f64>,
    pub revenue_yoy: Option<f64>,
    pub net_profit_yoy: Option<f64>,
    pub kcf_yoy: Option<f64>,
    /// 加权 ROE %
    pub roe: Option<f64>,
}

/// 业绩预告。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RiskForecastRow {
    /// 公告日 YYYY-MM-DD
    pub notice_date: String,
    /// 预告期 YYYY-MM-DD
    pub report_date: String,
    /// 预增 / 预减 / 首亏 / 续亏 …
    pub predict_type: String,
    pub predict_content: String,
}

/// 定期报告预约披露。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RiskAppointRow {
    /// 报告期 YYYY-MM-DD
    pub report_date: String,
    /// 「4」年报 / 「3」三季报 …
    pub report_type: String,
    /// 如「2026年 三季报」
    pub report_name: String,
    /// 预约披露日 YYYY-MM-DD
    pub appoint_date: String,
    /// 实际披露日 YYYY-MM-DD，未披露为空串
    pub publish_date: String,
}

/// 一条公告。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RiskAnnRow {
    /// 公告日 YYYY-MM-DD
    pub date: String,
    /// 标题，**原样**带「简称:」前缀
    pub title: String,
}

/// 单只股票的风险雷达原料；规则计算在前端。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RiskStockData {
    pub code: String,
    pub name: String,
    /// 东财板块名（前端据此判断是否在风险警示板）
    pub market: String,
    /// 年报，新 → 旧，最多 7 期
    pub annual: Vec<RiskFinRow>,
    /// 全部定期报告，新 → 旧，最多 6 期
    pub periods: Vec<RiskFinRow>,
    pub forecast: Vec<RiskForecastRow>,
    pub appoint: Vec<RiskAppointRow>,
    /// 最近 100 条公告，新 → 旧
    pub announcements: Vec<RiskAnnRow>,
    /// "network" | "cache"
    pub source: String,
    /// unix 秒
    pub fetched_at: i64,
    pub warnings: Vec<String>,
}

/// 数据源自检单路结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RiskProbe {
    /// 「财报」「披露日历」「公告」
    pub name: String,
    pub ok: bool,
    pub ms: i64,
    pub note: String,
}

/// 「会 ST」筛选的公告候选：全市场公告标题里命中风险关键词的股票。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RiskWillStCandidate {
    pub code: String,
    pub name: String,
    /// 命中关键词的公告标题（截断 60 字内即可）
    pub title: String,
    /// 公告日 YYYY-MM-DD
    pub date: String,
}

/* ————————————————— 接口响应包（两个 host 的 success 类型不同，分开建模） ————————————————— */

/// datacenter 响应包：`success` 是 **bool**。
#[derive(Debug, Deserialize)]
struct DcEnvelope {
    #[serde(default)]
    success: bool,
    #[serde(default)]
    code: i64,
    #[serde(default)]
    message: String,
    /// 空数据时整个 `result` 是 `null`（`success:false, code:9201`）。
    #[serde(default)]
    result: Option<DcResult>,
}

#[derive(Debug, Deserialize)]
struct DcResult {
    #[serde(default)]
    data: Vec<Value>,
    #[serde(default)]
    pages: i64,
    #[serde(default)]
    count: i64,
}

/// np-anotice 响应包：`success` 是 **number 1**，不是 bool。
#[derive(Debug, Deserialize)]
struct AnnEnvelope {
    #[serde(default)]
    success: i64,
    #[serde(default)]
    data: Option<AnnData>,
}

#[derive(Debug, Deserialize)]
struct AnnData {
    #[serde(default)]
    list: Vec<Value>,
}

/// datacenter 的一页。
struct DcPage {
    data: Vec<Value>,
    pages: i64,
    count: i64,
}

/// 财务指标一期的解析结果，顺带取出证券简称（名单接口查不到时的兜底）。
struct FinPage {
    rows: Vec<RiskFinRow>,
    name: Option<String>,
}

/// 同步读名单缓存；连接只在本函数内活，返回后即释放 —— future 里不会残留 `Connection`。
/// TTL 之外或cache 为空都返回 `None`，交给外层重新联网。
fn load_cached_universe(
    db_path: &Path,
) -> Option<(db::RiskUniverseMeta, Vec<db::RiskUniverseRow>)> {
    let conn = db::connect(db_path).ok()?;
    let meta = db::load_risk_universe_meta(&conn).ok().flatten()?;
    if now_ts() - meta.fetched_at > UNIVERSE_TTL {
        return None;
    }
    let rows = db::load_risk_universe(&conn).ok()?;
    if rows.is_empty() {
        return None;
    }
    Some((meta, rows))
}

/// 同步写名单缓存；失败只打日志（不该因为落库失败让前端拿不到名单）。
fn save_universe_cache(
    db_path: &Path,
    meta: &db::RiskUniverseMeta,
    rows: &[db::RiskUniverseRow],
) {
    let Ok(conn) = db::connect(db_path) else {
        eprintln!("risk universe persist skipped: cannot open db");
        return;
    };
    if let Err(error) = db::save_risk_universe(&conn, meta, rows) {
        eprintln!("risk universe persist skipped: {error:#}");
    }
}

/* ————————————————— 对外入口（commands 调用） ————————————————— */

/// 全市场 A 股名单。落 SQLite（`risk_universe` + `risk_universe_meta`），TTL 12 小时；
/// `refresh = true` 绕过缓存。返回时把 `source` 标成 `"network"` / `"cache"`。
pub async fn universe(client: &Client, db_path: &Path, refresh: bool) -> Result<RiskUniverse> {
    if !refresh {
        // 先读元信息判 TTL：命中才去读 5800 行名单，避免每次进页面都扫全表。
        if let Some((meta, rows)) = load_cached_universe(db_path) {
            return Ok(RiskUniverse {
                items: rows
                    .into_iter()
                    .map(|row| RiskUniverseItem {
                        code: row.code,
                        name: row.name,
                        market: row.market,
                        revenue: row.revenue,
                        net_profit: row.net_profit,
                        bps: row.bps,
                    })
                    .collect(),
                report_date: meta.report_date,
                source: "cache".to_string(),
                fetched_at: meta.fetched_at,
                warning: meta.warning,
            });
        }
    }

    let report_date = resolve_report_period(client).await?;
    let first = fetch_universe_page(client, &report_date, 1, UNIVERSE_PAGE_SIZE).await?;
    // 页数只认响应给的 `pages`（`ps` 会被服务端硬顶，用它反算会算错）。
    let total_pages = first.pages.max(1);
    let last_page = total_pages.min(UNIVERSE_PAGE_CAP);
    let mut raw = first.data;
    let mut failed_pages = 0;
    // 12 页串行（实测 3–4s）；不想为并发引入新依赖（Cargo.toml 不能改）。
    for page in 2..=last_page {
        match fetch_universe_page(client, &report_date, page, UNIVERSE_PAGE_SIZE).await {
            Ok(next) => raw.extend(next.data),
            Err(error) => {
                failed_pages += 1;
                eprintln!("risk universe page {page} skipped: {error:#}");
            }
        }
    }

    let mut items = parse_universe(&raw);
    // 同一只票可能在名单里出现多次；去重后按代码升序。
    items.sort_by(|a, b| a.code.cmp(&b.code));
    items.dedup_by(|a, b| a.code == b.code);
    raw.clear();

    if items.is_empty() {
        return Err(anyhow!("全市场名单为空（报告期 {report_date}）"));
    }

    let mut warnings: Vec<String> = Vec::new();
    if failed_pages > 0 {
        warnings.push(format!(
            "{failed_pages} 页名单抓取失败，只取到 {} 只股票",
            items.len()
        ));
    }
    if total_pages > last_page {
        warnings.push(format!("名单共 {total_pages} 页，只取了前 {last_page} 页"));
    }

    let result = RiskUniverse {
        items,
        report_date: report_date.clone(),
        source: "network".to_string(),
        fetched_at: now_ts(),
        warning: if warnings.is_empty() {
            None
        } else {
            Some(warnings.join("；"))
        },
    };

    // 落库失败不该让前端拿不到名单：只打日志。缺页时**不落库** —— 半份名单带
    // 12 小时 TTL 会让用户一整天都看不到完整的风险警示股名单与关注名单。
    if failed_pages > 0 {
        eprintln!("risk universe persist skipped: {failed_pages} page(s) failed");
        return Ok(result);
    }
    let rows: Vec<db::RiskUniverseRow> = result
        .items
        .iter()
        .map(|item| db::RiskUniverseRow {
            code: item.code.clone(),
            name: item.name.clone(),
            market: item.market.clone(),
            revenue: item.revenue,
            net_profit: item.net_profit,
            bps: item.bps,
        })
        .collect();
    let meta = db::RiskUniverseMeta {
        report_date,
        fetched_at: result.fetched_at,
        warning: result.warning.clone(),
    };
    save_universe_cache(db_path, &meta, &rows);
    Ok(result)
}

/// 单只票的原始素材。纯进程内缓存（TTL 30 分钟），**不落 SQLite、不写 JSON**。
pub async fn stock(client: &Client, code: &str, refresh: bool) -> Result<RiskStockData> {
    let Some(code) = normalize_code(code) else {
        return Err(anyhow!("股票代码无效：{code}"));
    };
    if !refresh {
        if let Some(mut cached) = cache_read(&STOCK_CACHE, &code, STOCK_TTL) {
            cached.source = "cache".to_string();
            return Ok(cached);
        }
    }
    let data = fetch_stock(client, &code).await?;
    cache_write(&STOCK_CACHE, code, &data);
    Ok(data)
}

/// 数据源自检：三路各打一次（财报 / 披露日历 / 公告），返回耗时。不缓存、不落库。
pub async fn probe(client: &Client) -> Vec<RiskProbe> {
    let secu = secu_code(PROBE_CODE);

    let started = Instant::now();
    let fin = fetch_fin(client, &secu, true)
        .await
        .map(|page| format!("{} 期年报", page.rows.len()));
    let fin_row = probe_row("财报", started, fin);

    let started = Instant::now();
    let appoint = fetch_appoint(client, PROBE_CODE)
        .await
        .map(|rows| format!("{} 条预约记录", rows.len()));
    let appoint_row = probe_row("披露日历", started, appoint);

    let started = Instant::now();
    let ann = fetch_announcements(client, PROBE_CODE)
        .await
        .map(|rows| format!("{} 条公告", rows.len()));
    let ann_row = probe_row("公告", started, ann);

    vec![fin_row, appoint_row, ann_row]
}

/// 「会 ST」筛选的公告候选：扫全市场公告标题，返回命中风险关键词的股票。
///
/// 全市场公告接口（不带 `stock_list`）返回最新公告流，`sr=-1` 新 → 旧，每页 100 条；
/// 最多扫 `WILLST_SCAN_MAX_PAGES` 页（约 4.7 万条 / 40 天）。单页失败跳过继续，
/// 最终候选为空且全部页都失败才报错。成功结果进程内缓存 `WILLST_SCAN_TTL`（6 小时）。
pub async fn willst_candidates(client: &Client) -> Result<Vec<RiskWillStCandidate>> {
    if let Some(cached) = cache_read(&WILLST_CACHE, WILLST_CACHE_KEY, WILLST_SCAN_TTL) {
        return Ok(cached);
    }
    let mut rows: Vec<Value> = Vec::new();
    let mut ok_pages = 0usize;
    let mut failed_pages = 0usize;
    // 500 页串行约 47s → 按 8 页一批并发拉（tauri::async_runtime::spawn），按页序回填。
    let mut page = 1i64;
    while page <= WILLST_SCAN_MAX_PAGES {
        let last = (page + WILLST_SCAN_CONCURRENCY - 1).min(WILLST_SCAN_MAX_PAGES);
        let mut handles = Vec::new();
        for p in page..=last {
            let client = client.clone();
            handles.push(tauri::async_runtime::spawn(async move {
                (p, fetch_willst_page(&client, p).await)
            }));
        }
        let mut reached_end = false;
        for handle in handles {
            match handle.await {
                Ok((_, Ok(list))) => {
                    ok_pages += 1;
                    if list.is_empty() {
                        reached_end = true;
                    } else {
                        rows.extend(list);
                    }
                }
                Ok((p, Err(error))) => {
                    failed_pages += 1;
                    eprintln!("risk willst candidates page {p} skipped: {error:#}");
                }
                Err(error) => {
                    failed_pages += 1;
                    eprintln!("risk willst candidates page task join failed: {error}");
                }
            }
        }
        if reached_end {
            break;
        }
        page = last + 1;
    }
    if failed_pages > 0 {
        eprintln!("risk willst candidates: {failed_pages} page(s) failed");
    }
    let candidates = parse_willst_candidates(&rows);
    eprintln!(
        "risk willst candidates: {ok_pages} page(s) ok, {failed_pages} failed, {} candidates",
        candidates.len()
    );
    if candidates.is_empty() && ok_pages == 0 {
        return Err(anyhow!("全市场公告扫描失败：{failed_pages} 页全部失败"));
    }
    if !candidates.is_empty() {
        cache_write(&WILLST_CACHE, WILLST_CACHE_KEY.to_string(), &candidates);
    }
    Ok(candidates)
}

/// 全市场公告的一页（不带 `stock_list`）。`data.list` 与单票公告同构。
async fn fetch_willst_page(client: &Client, page: i64) -> Result<Vec<Value>> {
    let page_size = ANN_PAGE_SIZE.to_string();
    let page_index = page.to_string();
    let url = build_url(
        ANN_BASE,
        &[
            ("sr", "-1"),
            ("page_size", page_size.as_str()),
            ("page_index", page_index.as_str()),
            ("ann_type", "A"),
            ("client_source", "web"),
        ],
    )?;
    let body = get_json(client, &url).await?;
    let envelope: AnnEnvelope = serde_json::from_value(body).context("解析全市场公告响应包")?;
    if envelope.success != 1 {
        return Err(anyhow!("全市场公告接口返回 success={}", envelope.success));
    }
    Ok(envelope.data.map(|data| data.list).unwrap_or_default())
}

/* ————————————————— 单只票抓取 ————————————————— */

async fn fetch_stock(client: &Client, code: &str) -> Result<RiskStockData> {
    let secu = secu_code(code);
    let mut warnings: Vec<String> = Vec::new();

    // 年报 / 全部定期报告是同一个数据集，annual 多一个 REPORT_TYPE 过滤。
    let (annual, annual_name) = match fetch_fin(client, &secu, true).await {
        Ok(page) => (page.rows, page.name),
        Err(error) => {
            warnings.push(format!("年报财务指标获取失败：{error:#}"));
            (Vec::new(), None)
        }
    };
    let (periods, periods_name) = match fetch_fin(client, &secu, false).await {
        Ok(page) => (page.rows, page.name),
        Err(error) => {
            warnings.push(format!("定期报告财务指标获取失败：{error:#}"));
            (Vec::new(), None)
        }
    };

    // 名称 / 板块：只有名单数据集带 TRADE_MARKET（财务数据集没有这个字段，加进
    // sty 会直接 9501），所以按「代码 + 报告期」查一行；失败就用财报里的简称兜底。
    let (mut name, market) = match fetch_identity(client, code).await {
        Ok(identity) => identity,
        Err(error) => {
            warnings.push(format!("名称 / 板块获取失败：{error:#}"));
            (String::new(), String::new())
        }
    };
    if name.is_empty() {
        name = annual_name.or(periods_name).unwrap_or_default();
    }

    let forecast = match fetch_forecast(client, code).await {
        Ok(rows) => rows,
        Err(error) => {
            warnings.push(format!("业绩预告获取失败：{error:#}"));
            Vec::new()
        }
    };
    let appoint = match fetch_appoint(client, code).await {
        Ok(rows) => rows,
        Err(error) => {
            warnings.push(format!("预约披露获取失败：{error:#}"));
            Vec::new()
        }
    };
    let announcements = match fetch_announcements(client, code).await {
        Ok(rows) => rows,
        Err(error) => {
            warnings.push(format!("公告获取失败：{error:#}"));
            Vec::new()
        }
    };

    // 五路都空 = 这个代码基本不存在（退市 / 打错），当成错误返回，别给前端一个
    // 「什么都没查到 → 0 分低风险」的假结论。
    if annual.is_empty()
        && periods.is_empty()
        && forecast.is_empty()
        && appoint.is_empty()
        && announcements.is_empty()
        && name.is_empty()
    {
        return Err(anyhow!("未找到 {code} 的公开数据：代码可能不存在或已退市"));
    }

    Ok(RiskStockData {
        code: code.to_string(),
        name,
        market,
        annual,
        periods,
        forecast,
        appoint,
        announcements,
        source: "network".to_string(),
        fetched_at: now_ts(),
        warnings,
    })
}

/// 主要财务指标。`annual_only` 为真时追加 `REPORT_TYPE="年报"`（该数据集
/// `sortColumns=REPORT_DATE&sortTypes=-1` **有效**，返回严格新 → 旧）。
async fn fetch_fin(client: &Client, secu: &str, annual_only: bool) -> Result<FinPage> {
    let filter = if annual_only {
        format!("(SECUCODE=\"{secu}\")(REPORT_TYPE=\"年报\")")
    } else {
        format!("(SECUCODE=\"{secu}\")")
    };
    let page_size = if annual_only { ANNUAL_PS } else { PERIOD_PS }.to_string();
    let url = build_url(
        DC_BASE,
        &[
            ("type", "RPT_F10_FINANCE_MAINFINADATA"),
            ("sty", STY_FIN),
            ("filter", filter.as_str()),
            ("ps", page_size.as_str()),
            ("sortColumns", "REPORT_DATE"),
            ("sortTypes", "-1"),
            ("source", "WEB"),
            ("client", "WEB"),
        ],
    )?;
    let page = dc_fetch(client, &url).await?;
    let name = page
        .data
        .first()
        .map(|row| text(row, "SECURITY_NAME_ABBR"))
        .filter(|name| !name.is_empty());
    Ok(FinPage {
        rows: parse_fin_rows(&page.data),
        name,
    })
}

/// 名称 / 东财板块：名单数据集按「代码 + 报告期」查一行。
async fn fetch_identity(client: &Client, code: &str) -> Result<(String, String)> {
    let report_date = resolve_report_period(client).await?;
    let filter = format!("(SECURITY_CODE=\"{code}\")(REPORTDATE='{report_date}')");
    let url = build_url(
        DC_BASE,
        &[
            ("type", "RPT_LICO_FN_CPD"),
            ("sty", STY_UNIVERSE),
            ("filter", filter.as_str()),
            ("p", "1"),
            ("ps", "1"),
            ("source", "WEB"),
            ("client", "WEB"),
        ],
    )?;
    let page = dc_fetch(client, &url).await?;
    let Some(row) = page.data.first() else {
        return Err(anyhow!("名单接口没有该代码（报告期 {report_date}）"));
    };
    Ok((text(row, "SECURITY_NAME_ABBR"), text(row, "TRADE_MARKET")))
}

/// 业绩预告。该数据集忽略 `sortColumns` 且默认按公告日升序返回，所以先用
/// `NOTICE_DATE >=` 把窗口收窄（近 720 天），再在本地倒序 + 截断 —— 否则 `ps=40`
/// 拿到的是十几年前那 40 条。
async fn fetch_forecast(client: &Client, code: &str) -> Result<Vec<RiskForecastRow>> {
    let since = (Local::now().date_naive() - ChronoDuration::days(FORECAST_WINDOW_DAYS))
        .format("%Y-%m-%d")
        .to_string();
    let filter = format!("(SECURITY_CODE=\"{code}\")(NOTICE_DATE>='{since}')");
    let page_size = FORECAST_PS.to_string();
    let mut rows: Vec<RiskForecastRow> = Vec::new();
    let mut page_no = 1i64;
    let mut pages = 1i64;
    loop {
        let page_param = page_no.to_string();
        let url = build_url(
            DC_BASE,
            &[
                ("type", "RPT_PUBLIC_OP_NEWPREDICT"),
                ("sty", STY_FORECAST),
                ("filter", filter.as_str()),
                ("p", page_param.as_str()),
                ("ps", page_size.as_str()),
                ("source", "WEB"),
                ("client", "WEB"),
            ],
        )?;
        let page = dc_fetch(client, &url).await?;
        if page_no == 1 {
            pages = page.pages.clamp(1, FORECAST_PAGE_CAP);
        }
        rows.extend(parse_forecast_rows(&page.data));
        if page_no >= pages {
            break;
        }
        page_no += 1;
    }
    // 接口是升序，这里倒成新 → 旧，并只留最近 40 条。
    rows.sort_by(|a, b| b.notice_date.cmp(&a.notice_date));
    rows.truncate(FORECAST_ROWS_MAX);
    Ok(rows)
}

/// 定期报告预约披露（`REPORT_TYPE` 是数字字符串：1 一季报 / 2 半年报 / 3 三季报 / 4 年报）。
async fn fetch_appoint(client: &Client, code: &str) -> Result<Vec<RiskAppointRow>> {
    let filter = format!("(SECURITY_CODE=\"{code}\")");
    let page_size = APPOINT_PS.to_string();
    let url = build_url(
        DC_BASE,
        &[
            ("type", "RPT_PUBLIC_BS_APPOIN"),
            ("sty", STY_APPOINT),
            ("filter", filter.as_str()),
            ("ps", page_size.as_str()),
            ("sortColumns", "REPORT_DATE"),
            ("sortTypes", "-1"),
            ("source", "WEB"),
            ("client", "WEB"),
        ],
    )?;
    let page = dc_fetch(client, &url).await?;
    Ok(parse_appoint_rows(&page.data))
}

/// 公司公告（`page_size` 硬顶 100；越界回空 `list` 不报错）。
///
/// `title` 形如 `"*ST美丽:简式权益变动报告书(郑财)"` —— **原样返回**，不剥「简称:」
/// 前缀：契约 §3.4 的 `scanAnn` 在前端统一剥离（`replace(/^[^：:_]{1,20}[：:_]\s*/, "")`），
/// 两处都剥会出现「剥两次」的歧义，所以只在 Rust 侧保留原文。
async fn fetch_announcements(client: &Client, code: &str) -> Result<Vec<RiskAnnRow>> {
    let page_size = ANN_PAGE_SIZE.to_string();
    let url = build_url(
        ANN_BASE,
        &[
            ("sr", "-1"),
            ("page_size", page_size.as_str()),
            ("page_index", "1"),
            ("ann_type", "A"),
            ("client_source", "web"),
            ("stock_list", code),
        ],
    )?;
    let body = get_json(client, &url).await?;
    let envelope: AnnEnvelope = serde_json::from_value(body).context("解析公告接口响应包")?;
    if envelope.success != 1 {
        return Err(anyhow!("公告接口返回 success={}", envelope.success));
    }
    let list = envelope.data.map(|data| data.list).unwrap_or_default();
    Ok(parse_ann_rows(&list))
}

/// 全市场名单的一页。`page_size` 由调用方给：抓名单用 500（`ps` 硬顶），
/// 探测报告期只要 1 条（只看 `count`），别为了探测白下 500 行。
async fn fetch_universe_page(
    client: &Client,
    report_date: &str,
    page: i64,
    page_size: i64,
) -> Result<DcPage> {
    let filter = format!("(REPORTDATE='{report_date}')");
    let page_param = page.to_string();
    let page_size = page_size.to_string();
    let url = build_url(
        DC_BASE,
        &[
            ("type", "RPT_LICO_FN_CPD"),
            ("sty", STY_UNIVERSE),
            ("filter", filter.as_str()),
            ("p", page_param.as_str()),
            ("ps", page_size.as_str()),
            ("source", "WEB"),
            ("client", "WEB"),
        ],
    )?;
    dc_fetch(client, &url).await
}

/// 报告期：`RPT_LICO_FN_CPD` 上 `sortColumns` 被完全忽略，只能自己算 ——
/// 从今天往前列 8 个已过去的季末，依次试探，取第一个 `count > 0` 的。
/// 结果在进程内缓存 12 小时（一个季度只会真正探测一两次）。
async fn resolve_report_period(client: &Client) -> Result<String> {
    if let Some(period) = period_cache_read() {
        return Ok(period);
    }
    let today = Local::now().date_naive();
    let mut last_error: Option<anyhow::Error> = None;
    for candidate in report_period_candidates(today) {
        match fetch_universe_page(client, &candidate, 1, 1).await {
            Ok(page) => {
                if page.count > 0 || !page.data.is_empty() {
                    period_cache_write(candidate.clone());
                    return Ok(candidate);
                }
            }
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow!("无法确定最新报告期：候选报告期都没有数据")))
}

/// 候选报告期：今天往前 8 个季末（新 → 旧），只留已经过去的。
fn report_period_candidates(today: NaiveDate) -> Vec<String> {
    let mut days: Vec<NaiveDate> = Vec::with_capacity(8);
    for year in [today.year(), today.year() - 1] {
        for (month, day) in [(3u32, 31u32), (6, 30), (9, 30), (12, 31)] {
            if let Some(date) = NaiveDate::from_ymd_opt(year, month, day) {
                if date <= today {
                    days.push(date);
                }
            }
        }
    }
    days.sort_unstable_by(|a, b| b.cmp(a));
    days.into_iter()
        .map(|date| date.format("%Y-%m-%d").to_string())
        .collect()
}

/* ————————————————— 解析（纯函数） ————————————————— */

/// 名单行 → 条目：剔掉 `新三板` / `老三板`（不是 A 股），去重交给调用方。
fn parse_universe(rows: &[Value]) -> Vec<RiskUniverseItem> {
    rows.iter()
        .filter_map(|row| {
            let code = text(row, "SECURITY_CODE");
            if code.is_empty() {
                return None;
            }
            let market = text(row, "TRADE_MARKET");
            if market.contains("新三板") || market.contains("老三板") {
                return None;
            }
            Some(RiskUniverseItem {
                code,
                name: text(row, "SECURITY_NAME_ABBR"),
                market,
                revenue: number(row, "TOTAL_OPERATE_INCOME"),
                net_profit: number(row, "PARENT_NETPROFIT"),
                bps: number(row, "BPS"),
            })
        })
        .collect()
}

fn parse_fin_rows(rows: &[Value]) -> Vec<RiskFinRow> {
    rows.iter()
        .map(|row| RiskFinRow {
            report_date: date10(row, "REPORT_DATE"),
            report_type: text(row, "REPORT_TYPE"),
            report_name: text(row, "REPORT_DATE_NAME"),
            revenue: number(row, "TOTALOPERATEREVE"),
            net_profit: number(row, "PARENTNETPROFIT"),
            kcf_profit: number(row, "KCFJCXSYJLR"),
            equity: number(row, "TOTAL_EQUITY_PK"),
            bps: number(row, "BPS"),
            debt_ratio: number(row, "ZCFZL"),
            revenue_yoy: number(row, "TOTALOPERATEREVETZ"),
            net_profit_yoy: number(row, "PARENTNETPROFITTZ"),
            kcf_yoy: number(row, "KCFJCXSYJLRTZ"),
            roe: number(row, "ROEJQ"),
        })
        .filter(|row| !row.report_date.is_empty())
        .collect()
}

fn parse_forecast_rows(rows: &[Value]) -> Vec<RiskForecastRow> {
    rows.iter()
        .map(|row| RiskForecastRow {
            notice_date: date10(row, "NOTICE_DATE"),
            report_date: date10(row, "REPORT_DATE"),
            predict_type: text(row, "PREDICT_TYPE"),
            predict_content: text(row, "PREDICT_CONTENT"),
        })
        .filter(|row| !row.notice_date.is_empty())
        .collect()
}

fn parse_appoint_rows(rows: &[Value]) -> Vec<RiskAppointRow> {
    rows.iter()
        .map(|row| RiskAppointRow {
            report_date: date10(row, "REPORT_DATE"),
            report_type: text(row, "REPORT_TYPE"),
            report_name: text(row, "REPORT_TYPE_NAME"),
            appoint_date: date10(row, "FIRST_APPOINT_DATE"),
            // 未披露时 `ACTUAL_PUBLISH_DATE` 是 null → 空串（前端按空串判断「未披露」）。
            publish_date: date10(row, "ACTUAL_PUBLISH_DATE"),
        })
        .filter(|row| !row.report_date.is_empty())
        .collect()
}

fn parse_ann_rows(rows: &[Value]) -> Vec<RiskAnnRow> {
    rows.iter()
        .map(|row| RiskAnnRow {
            date: date10(row, "notice_date"),
            title: text(row, "title"),
        })
        .filter(|row| !row.date.is_empty() && !row.title.is_empty())
        .collect()
}

/// 「会 ST」公告候选关键词：任一 `contains` 即命中（纯字符串匹配，不用 regex）。
const WILLST_KEYWORDS: &[&str] = &[
    "立案告知书",
    "立案调查",
    "被中国证监会立案",
    "行政处罚事先告知书",
    "行政处罚决定书",
    "涉嫌信息披露违法违规",
    "涉嫌违法违规",
];

/// 公告标题是否命中「会 ST」候选关键词（纯函数）。
fn willst_title_hit(title: &str) -> bool {
    WILLST_KEYWORDS.iter().any(|keyword| title.contains(keyword))
}

/// 公告行 → 「会 ST」候选：取 `codes[0]` 的股票代码 / 简称，按 code 去重留第一条。
fn parse_willst_candidates(rows: &[Value]) -> Vec<RiskWillStCandidate> {
    let mut out: Vec<RiskWillStCandidate> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for row in rows {
        let title = text(row, "title");
        if !willst_title_hit(&title) {
            continue;
        }
        let Some(first) = row
            .get("codes")
            .and_then(Value::as_array)
            .and_then(|codes| codes.first())
        else {
            continue;
        };
        let Some(code) = willst_stock_code(&text(first, "stock_code")) else {
            continue;
        };
        if !seen.insert(code.clone()) {
            continue;
        }
        out.push(RiskWillStCandidate {
            code,
            name: text(first, "short_name"),
            title: truncate_willst_title(&title),
            date: date10(row, "notice_date"),
        });
    }
    out
}

/// 只认 6 位 A 股代码（0/3/6/8/9/4 开头）；可转债（113674 等 1 开头）要过滤掉。
fn willst_stock_code(raw: &str) -> Option<String> {
    let code = normalize_code(raw)?;
    match code.as_bytes().first() {
        Some(b'0') | Some(b'3') | Some(b'6') | Some(b'8') | Some(b'9') | Some(b'4') => Some(code),
        _ => None,
    }
}

/// 公告标题截到 60 字内（超长时留 59 字 + 省略号）。
fn truncate_willst_title(title: &str) -> String {
    if title.chars().count() <= 60 {
        return title.to_string();
    }
    let mut out: String = title.chars().take(59).collect();
    out.push('…');
    out
}

/// 字段文本：字符串直接用，数字 / 布尔转字符串，`null` / 缺失给空串。
fn text(row: &Value, key: &str) -> String {
    match row.get(key) {
        Some(Value::String(value)) => value.clone(),
        Some(Value::Number(value)) => value.to_string(),
        Some(Value::Bool(value)) => value.to_string(),
        _ => String::new(),
    }
}

/// 日期只取前 10 位（接口是 `"2026-09-30 00:00:00"`）。
fn date10(row: &Value, key: &str) -> String {
    text(row, key).chars().take(10).collect()
}

/// 数值字段：可能为 `null`（真实存在，如净资产为负时 `ROEJQ: null`）→ `Option<f64>`。
fn number(row: &Value, key: &str) -> Option<f64> {
    match row.get(key) {
        Some(Value::Number(value)) => value.as_f64(),
        Some(Value::String(value)) => value.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/* ————————————————— 代码 / 板块 ————————————————— */

/// 输入可能是 `600519` / `600519.SH` / `sh600519` —— 只取前 6 位数字。
fn normalize_code(raw: &str) -> Option<String> {
    let digits: String = raw.chars().filter(char::is_ascii_digit).collect();
    if digits.len() < 6 {
        return None;
    }
    let code: String = digits.chars().take(6).collect();
    if code.chars().all(|c| c == '0') {
        return None;
    }
    Some(code)
}

/// 东财 `SECUCODE`：代码 + 交易所后缀。
fn secu_code(code: &str) -> String {
    format!("{code}.{}", market_suffix(code))
}

/// 交易所后缀。北交所的 `920xxx` 也以 9 开头，必须先判。
fn market_suffix(code: &str) -> &'static str {
    if code.starts_with("920") || code.starts_with('4') || code.starts_with('8') {
        return "BJ";
    }
    match code.as_bytes().first() {
        Some(b'6') | Some(b'9') => "SH",
        Some(b'0') | Some(b'2') | Some(b'3') => "SZ",
        _ => "BJ",
    }
}

/* ————————————————— 进程内缓存（照 lhb.rs 的 OnceLock<Mutex<HashMap>> 范式） ————————————————— */

type Cache<T> = OnceLock<Mutex<HashMap<String, (i64, T)>>>;

static STOCK_CACHE: Cache<RiskStockData> = OnceLock::new();
static WILLST_CACHE: Cache<Vec<RiskWillStCandidate>> = OnceLock::new();
static PERIOD_CACHE: OnceLock<Mutex<Option<(i64, String)>>> = OnceLock::new();
/// 「会 ST」公告候选的进程内缓存 key（全市场只有这一份）。
const WILLST_CACHE_KEY: &str = "all";

fn cache_read<T: Clone>(cell: &'static Cache<T>, key: &str, ttl: i64) -> Option<T> {
    let mut map = cell
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .ok()?;
    let expired = match map.get(key) {
        Some((stored_at, _)) => now_ts() - *stored_at > ttl,
        None => return None,
    };
    if expired {
        map.remove(key);
        return None;
    }
    map.get(key).map(|(_, value)| value.clone())
}

fn cache_write<T: Clone>(cell: &'static Cache<T>, key: String, value: &T) {
    let Ok(mut map) = cell.get_or_init(|| Mutex::new(HashMap::new())).lock() else {
        return;
    };
    // 简单上限：超过 64 条丢掉一小时前的旧值，长时间运行不会无限增长。
    if map.len() > 64 {
        let cutoff = now_ts() - 3600;
        map.retain(|_, (stored_at, _)| *stored_at >= cutoff);
    }
    map.insert(key, (now_ts(), value.clone()));
}

fn period_cache_read() -> Option<String> {
    let guard = PERIOD_CACHE.get_or_init(|| Mutex::new(None)).lock().ok()?;
    let (stored_at, period) = guard.as_ref()?;
    if now_ts() - *stored_at > REPORT_PERIOD_TTL {
        return None;
    }
    Some(period.clone())
}

fn period_cache_write(period: String) {
    if let Ok(mut guard) = PERIOD_CACHE.get_or_init(|| Mutex::new(None)).lock() {
        *guard = Some((now_ts(), period));
    }
}

/* ————————————————— HTTP 抓取 ————————————————— */

fn now_ts() -> i64 {
    chrono::Utc::now().timestamp()
}

/// 拼 URL：`url` 的 form 编码会把 `filter=(...)` 里的引号 / 括号 / 等号编码成
/// `%27` / `%28` / `%3D`，东财能正确解码（实测）。
fn build_url(base: &str, params: &[(&str, &str)]) -> Result<String> {
    let mut url =
        reqwest::Url::parse(base).with_context(|| format!("解析接口地址失败 · {base}"))?;
    url.query_pairs_mut().extend_pairs(params.iter().copied());
    Ok(url.into())
}

fn short_url(url: &str) -> String {
    url.chars().take(120).collect()
}

/// 抓一个 JSON。连接错误 / 5xx / 空响应按 500ms → 1.5s → 4s 退避重试（最多 3 次）；
/// 业务错误（HTTP 200 里的 `code 9201/9501`）**不重试** —— 重试也不会变。
async fn get_json(client: &Client, url: &str) -> Result<Value> {
    let mut last = anyhow!("请求东方财富接口失败");
    for attempt in 0..=RETRY_BACKOFF_MS.len() {
        match try_get_json(client, url).await {
            Ok(value) => return Ok(value),
            Err((retryable, error)) => {
                if !retryable {
                    return Err(error);
                }
                last = error;
                if let Some(delay) = RETRY_BACKOFF_MS.get(attempt) {
                    // 用 spawn_blocking 而不是 tokio::sleep：tokio 不是本 crate 的直接
                    // 依赖（Cargo.toml 不能改），这样退避不会占住 async worker 线程。
                    let delay = *delay;
                    let _ = tauri::async_runtime::spawn_blocking(move || {
                        std::thread::sleep(Duration::from_millis(delay))
                    })
                    .await;
                }
            }
        }
    }
    Err(last)
}

/// 单次请求。第一项是「是否值得重试」。
async fn try_get_json(
    client: &Client,
    url: &str,
) -> std::result::Result<Value, (bool, anyhow::Error)> {
    let res = client
        .get(url)
        .header(reqwest::header::USER_AGENT, UA)
        .header(reqwest::header::REFERER, EM_REFERER)
        .header(reqwest::header::ACCEPT, "application/json, text/plain, */*")
        .timeout(REQ_TIMEOUT)
        .send()
        .await
        .map_err(|error| {
            let retryable = is_retryable(&error);
            let error =
                anyhow::Error::new(error).context(format!("请求东方财富接口 · {}", short_url(url)));
            (retryable, error)
        })?;
    let status = res.status();
    let bytes = res.bytes().await.map_err(|error| {
        (
            true,
            anyhow::Error::new(error).context(format!("读取东方财富响应 · {}", short_url(url))),
        )
    })?;
    if !status.is_success() {
        // 5xx 值得重试，4xx 重试也没用。
        let retryable = status.is_server_error();
        return Err((
            retryable,
            anyhow!("HTTP {} · {}", status.as_u16(), short_url(url)),
        ));
    }
    if bytes.is_empty() {
        return Err((true, anyhow!("东方财富接口返回空响应 · {}", short_url(url))));
    }
    // 顺手吃掉 UTF-8 BOM，避免 serde_json 在首字节上报「expected value」。
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    serde_json::from_slice(body).map_err(|error| {
        (
            false,
            anyhow::Error::new(error).context(format!("解析东方财富响应 · {}", short_url(url))),
        )
    })
}

/// 连接 / 超时 / body / 请求阶段失败可重试；解码错误（body 坏了）不值得。
fn is_retryable(error: &reqwest::Error) -> bool {
    error.is_connect() || error.is_timeout() || error.is_body() || error.is_request()
}

/// 打一次 datacenter 接口。`success:false` + `code 9201`（返回数据为空）按**空页**
/// 处理（真实存在：查退市票 / 次新股时会整块 `result:null`），其它失败码直接报错。
async fn dc_fetch(client: &Client, url: &str) -> Result<DcPage> {
    let body = get_json(client, url).await?;
    let envelope: DcEnvelope = serde_json::from_value(body).context("解析 datacenter 响应包")?;
    if !envelope.success {
        if envelope.code == DC_CODE_EMPTY {
            return Ok(DcPage {
                data: Vec::new(),
                pages: 0,
                count: 0,
            });
        }
        return Err(anyhow!(
            "东方财富接口报错 code {} · {}",
            envelope.code,
            envelope.message
        ));
    }
    let result = envelope.result.unwrap_or(DcResult {
        data: Vec::new(),
        pages: 0,
        count: 0,
    });
    Ok(DcPage {
        data: result.data,
        pages: result.pages,
        count: result.count,
    })
}

/* ————————————————— 自检 ————————————————— */

fn probe_row(name: &str, started: Instant, outcome: Result<String>) -> RiskProbe {
    let ms = started.elapsed().as_millis() as i64;
    match outcome {
        Ok(note) => RiskProbe {
            name: name.to_string(),
            ok: true,
            ms,
            note,
        },
        Err(error) => RiskProbe {
            name: name.to_string(),
            ok: false,
            ms,
            note: summarize_error(&error),
        },
    }
}

/// 错误文案截到 120 字（自检面板一行放不下长日志）。
fn summarize_error(error: &anyhow::Error) -> String {
    let text = format!("{error:#}");
    let mut out: String = text.chars().take(120).collect();
    if text.chars().count() > 120 {
        out.push('…');
    }
    out
}

/* ————————————————— 单测（纯解析 / 纯函数，不发网络） ————————————————— */

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_fin_rows_with_nulls() {
        let rows = vec![
            json!({
                "REPORT_DATE": "2024-12-31 00:00:00",
                "REPORT_TYPE": "年报",
                "REPORT_DATE_NAME": "2024年报",
                "TOTALOPERATEREVE": 1.2e9,
                "PARENTNETPROFIT": -3.0e7,
                "KCFJCXSYJLR": null,
                "TOTAL_EQUITY_PK": -1.0e6,
                "BPS": 0.5,
                "ZCFZL": 89.15,
                "TOTALOPERATEREVETZ": -12.5,
                "PARENTNETPROFITTZ": null,
                "KCFJCXSYJLRTZ": 3.0,
                "ROEJQ": null
            }),
            json!({ "REPORT_DATE": null }),
        ];
        let parsed = parse_fin_rows(&rows);
        // 没有报告期的行被丢掉。
        assert_eq!(parsed.len(), 1);
        let row = &parsed[0];
        assert_eq!(row.report_date, "2024-12-31");
        assert_eq!(row.report_type, "年报");
        assert_eq!(row.kcf_profit, None);
        assert_eq!(row.roe, None);
        assert_eq!(row.net_profit_yoy, None);
        assert_eq!(row.net_profit, Some(-3.0e7));
        assert_eq!(row.debt_ratio, Some(89.15));
    }

    #[test]
    fn universe_filters_otc_boards() {
        let rows = vec![
            json!({
                "SECURITY_CODE": "600519",
                "SECURITY_NAME_ABBR": "贵州茅台",
                "TRADE_MARKET": "上交所主板",
                "TOTAL_OPERATE_INCOME": 1.2e9,
                "PARENT_NETPROFIT": 6.0e8,
                "BPS": 200.5
            }),
            json!({"SECURITY_CODE": "830001", "SECURITY_NAME_ABBR": "某某", "TRADE_MARKET": "新三板"}),
            json!({"SECURITY_CODE": "400001", "SECURITY_NAME_ABBR": "某某", "TRADE_MARKET": "老三板"}),
            json!({"SECURITY_CODE": "000010", "SECURITY_NAME_ABBR": "*ST美丽", "TRADE_MARKET": "深交所风险警示板"}),
        ];
        let items = parse_universe(&rows);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].code, "600519");
        // 关注名单用的最新报告期财务字段照常解析；字段缺失 → None。
        assert_eq!(items[0].revenue, Some(1.2e9));
        assert_eq!(items[0].net_profit, Some(6.0e8));
        assert_eq!(items[0].bps, Some(200.5));
        assert_eq!(items[1].revenue, None);
        assert_eq!(items[1].net_profit, None);
        assert_eq!(items[1].bps, None);
        // 风险警示板原样返回：判定在前端做。
        assert_eq!(items[1].market, "深交所风险警示板");
    }

    #[test]
    fn appoint_and_ann_dates_are_truncated() {
        let appoint = parse_appoint_rows(&[json!({
            "REPORT_DATE": "2026-09-30 00:00:00",
            "REPORT_TYPE": "3",
            "REPORT_TYPE_NAME": "2026年 三季报",
            "FIRST_APPOINT_DATE": "2026-10-30 00:00:00",
            "ACTUAL_PUBLISH_DATE": null
        })]);
        assert_eq!(appoint.len(), 1);
        assert_eq!(appoint[0].report_date, "2026-09-30");
        assert_eq!(appoint[0].appoint_date, "2026-10-30");
        // 未披露 → 空串（前端按空串判断）。
        assert_eq!(appoint[0].publish_date, "");

        let anns = parse_ann_rows(&[json!({
            "notice_date": "2026-11-28 00:00:00",
            "title": "*ST美丽:简式权益变动报告书(郑财)"
        })]);
        assert_eq!(anns[0].date, "2026-11-28");
        // 标题原样返回，前缀由前端剥离。
        assert_eq!(anns[0].title, "*ST美丽:简式权益变动报告书(郑财)");
    }

    #[test]
    fn codes_and_market_suffixes() {
        assert_eq!(normalize_code("600519").as_deref(), Some("600519"));
        assert_eq!(normalize_code(" sh600519 ").as_deref(), Some("600519"));
        assert_eq!(normalize_code("000010").as_deref(), Some("000010"));
        assert_eq!(normalize_code("60051"), None);
        assert_eq!(normalize_code("000000"), None);

        assert_eq!(market_suffix("600519"), "SH");
        assert_eq!(market_suffix("900901"), "SH");
        assert_eq!(market_suffix("000001"), "SZ");
        assert_eq!(market_suffix("300750"), "SZ");
        assert_eq!(market_suffix("830799"), "BJ");
        assert_eq!(market_suffix("920001"), "BJ");
    }

    #[test]
    fn report_period_candidates_are_past_quarter_ends() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let candidates = report_period_candidates(today);
        assert_eq!(candidates[0], "2026-09-30");
        assert!(candidates.len() >= 4);
        assert!(candidates.iter().all(|c| c.as_str() <= "2026-12-01"));
        // 今天正好是季末时它自己也在候选里。
        let quarter_end = NaiveDate::from_ymd_opt(2026, 9, 30).unwrap();
        assert_eq!(report_period_candidates(quarter_end)[0], "2026-09-30");
    }

    #[test]
    fn willst_keywords_and_candidates() {
        // 关键词匹配：含「立案告知书」的标题命中，普通季报不命中。
        assert!(willst_title_hit("某某:关于收到中国证监会立案告知书的公告"));
        assert!(!willst_title_hit("某某:2026年第一季度报告"));
        let long_title = format!("{}立案告知书", "测".repeat(70));
        assert!(willst_title_hit(&long_title));
        assert!(truncate_willst_title(&long_title).chars().count() <= 60);

        let rows = vec![
            json!({"title":"某某:关于收到中国证监会立案告知书的公告","notice_date":"2026-12-01 00:00:00","codes":[{"stock_code":"300001","short_name":"某某"}]}),
            // 可转债代码 113674 不是股票，必须过滤。
            json!({"title":"某某转债:关于收到中国证监会立案告知书的公告","notice_date":"2026-12-01 00:00:00","codes":[{"stock_code":"113674","short_name":"某某转债"}]}),
            json!({"title":"某某:2026年第一季度报告","notice_date":"2026-11-01 00:00:00","codes":[{"stock_code":"300002","short_name":"某某"}]}),
            // 同一只票重复命中：按 code 去重，保留最先遇到的第一条。
            json!({"title":"某某:关于收到中国证监会立案告知书的公告（二）","notice_date":"2026-11-20 00:00:00","codes":[{"stock_code":"300001","short_name":"某某"}]}),
        ];
        let candidates = parse_willst_candidates(&rows);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].code, "300001");
        assert_eq!(candidates[0].name, "某某");
        assert_eq!(candidates[0].date, "2026-12-01");
        assert!(candidates[0].title.contains("立案告知书"));
    }

    /// 真实联网冒烟（默认跳过：`cargo test --lib risk:: -- --ignored --nocapture`）。
    /// 覆盖「12 页名单 → 落库 → 缓存命中」「单票五路抓取 → 进程内缓存命中」「三路自检」。
    #[test]
    #[ignore = "打真实东方财富接口，跑测试需要显式 --ignored"]
    fn smoke_network_and_cache() {
        let client = crate::source::client().expect("http client");
        let path =
            std::env::temp_dir().join(format!("tianti-risk-smoke-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        crate::db::init(&path).expect("init db");

        let net =
            tauri::async_runtime::block_on(universe(&client, &path, false)).expect("名单抓取");
        println!(
            "名单：{} 只 · 报告期 {} · source={} · warning={:?}",
            net.items.len(),
            net.report_date,
            net.source,
            net.warning
        );
        assert!(net.items.len() > 4000, "名单太少：{}", net.items.len());
        assert_eq!(net.source, "network");
        assert!(net.items.iter().all(|i| !i.market.contains("新三板")));

        let cached =
            tauri::async_runtime::block_on(universe(&client, &path, false)).expect("缓存读取");
        assert_eq!(cached.source, "cache");
        assert_eq!(cached.items.len(), net.items.len());
        assert_eq!(cached.report_date, net.report_date);

        let data =
            tauri::async_runtime::block_on(stock(&client, "000010", false)).expect("单票抓取");
        println!(
            "单票：{} {} · market={} · 年报{} 期报{} 预告{} 预约{} 公告{} · warnings={:?}",
            data.code,
            data.name,
            data.market,
            data.annual.len(),
            data.periods.len(),
            data.forecast.len(),
            data.appoint.len(),
            data.announcements.len(),
            data.warnings
        );
        assert!(!data.annual.is_empty(), "年报为空");
        assert!(data.periods.len() <= PERIOD_PS as usize);
        assert!(data.annual.len() <= ANNUAL_PS as usize);
        assert_eq!(data.source, "network");
        // 业绩预告必须是近两年的（接口默认升序，忘了过滤会拿到 2003 年的数据）。
        let since = (Local::now().date_naive() - ChronoDuration::days(FORECAST_WINDOW_DAYS))
            .format("%Y-%m-%d")
            .to_string();
        assert!(
            data.forecast.iter().all(|row| row.notice_date >= since),
            "预告窗口没生效：{:?}",
            data.forecast.first().map(|r| r.notice_date.clone())
        );

        let cached_stock =
            tauri::async_runtime::block_on(stock(&client, "000010", false)).expect("单票缓存");
        assert_eq!(cached_stock.source, "cache");

        let probes = tauri::async_runtime::block_on(probe(&client));
        for row in &probes {
            println!(
                "自检 {}：ok={} {}ms · {}",
                row.name, row.ok, row.ms, row.note
            );
        }
        assert_eq!(probes.len(), 3);
        assert!(probes.iter().all(|row| row.ok), "自检存在失败项");

        let _ = std::fs::remove_file(&path);
    }

    /// 真实联网：全市场公告候选（8 路并发）扫描耗时与命中数。
    /// `cargo test --lib risk:: -- --ignored --nocapture`
    #[test]
    #[ignore = "打真实东方财富接口，跑测试需要显式 --ignored"]
    fn smoke_willst_candidates() {
        let client = crate::source::client().expect("http client");
        let started = Instant::now();
        let candidates =
            tauri::async_runtime::block_on(willst_candidates(&client)).expect("会 ST 公告候选");
        println!(
            "willst candidates: {} 只，耗时 {:.1}s",
            candidates.len(),
            started.elapsed().as_secs_f64()
        );
        assert!(!candidates.is_empty(), "候选为空");
        assert!(candidates.iter().all(|c| c.code.len() == 6 && !c.title.is_empty()));
    }
}
