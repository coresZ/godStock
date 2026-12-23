use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use reqwest::Client;
use tauri::{Emitter, State};

use crate::db;
use crate::lhb;
use crate::models::*;
use crate::source;

pub struct AppState {
    pub db_path: PathBuf,
    pub data_dir: PathBuf,
    pub client: Client,
}

fn err(e: anyhow::Error) -> String {
    format!("{e:#}")
}

/// Called by the frontend as soon as the application shell is mounted. This
/// retires the native splash window and reveals the already-rendered main
/// window, so startup never shows a bare black webview.
#[tauri::command]
pub async fn app_ready(app: tauri::AppHandle) -> Result<(), String> {
    crate::reveal_main(&app);
    Ok(())
}

fn state_conn(state: &AppState) -> Result<rusqlite::Connection, String> {
    db::connect(&state.db_path).map_err(|e| err(e))
}

fn trim_to_last_day(candles: Vec<KlineCandle>) -> Vec<KlineCandle> {
    let Some(last) = candles.last() else {
        return candles;
    };
    let day = last.date.chars().take(10).collect::<String>();
    candles
        .into_iter()
        .filter(|candle| candle.date.starts_with(&day))
        .collect()
}

/// The old Tencent fallback turned quote ticks into `open=high=low=close`
/// candles. Those ticks still carry a cumulative volume, so the diffed per-bar
/// volume is *not* zero — the flat OHLC is the only reliable tell. Drop such a
/// cache so it cannot masquerade as a 1-minute chart forever; a real bar has a
/// high/low range larger than its close.
fn drop_synthetic_1m(candles: Vec<KlineCandle>) -> Vec<KlineCandle> {
    if !candles.is_empty()
        && candles
            .iter()
            .all(|c| c.open == c.high && c.high == c.low && c.low == c.close)
    {
        Vec::new()
    } else {
        candles
    }
}

fn index_name(code: &str) -> &'static str {
    match code {
        "1.000001" => "上证指数",
        "0.399001" => "深证成指",
        "0.399006" => "创业板指",
        _ => "指数",
    }
}

fn compute_calendar(
    today: String,
    is_trade_day: bool,
    dates: Vec<String>,
    source: &str,
    warning: Option<String>,
) -> CalendarInfo {
    let initial = dates
        .iter()
        .filter(|d| d.as_str() <= today.as_str())
        .max()
        .cloned()
        .or_else(|| dates.last().cloned())
        .unwrap_or_default();
    CalendarInfo {
        today,
        is_trade_day,
        initial_date: initial,
        dates,
        source: source.into(),
        warning,
    }
}

#[tauri::command]
pub async fn get_calendar(state: State<'_, AppState>, refresh: bool) -> Result<CalendarInfo, String> {
    let today = db::today_ymd();
    if !refresh {
        if let Ok(conn) = state_conn(&state) {
            if let Ok(Some(mut cached)) = db::load_calendar(&conn) {
                cached.source = "cache".into();
                return Ok(cached);
            }
        }
    }
    match source::fetch_calendar(&state.client, &today).await {
        Ok((is_trade, dates)) => {
            let mut conn = state_conn(&state)?;
            db::save_calendar(&mut conn, &today, &dates, is_trade).map_err(|e| err(e))?;
            drop(conn);
            Ok(compute_calendar(today, is_trade, dates, "network", None))
        }
        Err(e) => {
            let conn = state_conn(&state)?;
            let cached = db::load_calendar(&conn).map_err(|e| err(e))?;
            drop(conn);
            if let Some(mut c) = cached {
                c.warning = Some(format!("交易日历更新失败，使用本地日历 · {e}"));
                return Ok(c);
            }
            Err(format!("无法连接行情服务，请检查网络 · {e}"))
        }
    }
}

#[tauri::command]
pub async fn get_day(
    state: State<'_, AppState>,
    date: String,
    refresh: bool,
) -> Result<DayPayload, String> {
    let date = date.trim().to_string();
    if date.len() != 8 || !date.chars().all(|c| c.is_ascii_digit()) {
        return Err("日期格式应为 YYYYMMDD".into());
    }
    let conn = state_conn(&state)?;
    let cached = db::load_day(&conn, &date).map_err(|e| err(e))?;
    drop(conn);
    if !refresh {
        if let Some(day) = cached {
            return Ok(day);
        }
    }

    match source::fetch_day(&state.client, &date).await {
        Ok((mut day, warning)) => {
            let mut conn = match state_conn(&state) {
                Ok(c) => c,
                Err(e) => return Err(e),
            };
            if let Err(e) = db::save_day(&mut conn, &day) {
                eprintln!("save day failed: {e:#}");
            }
            drop(conn);
            day.source = "network".into();
            day.warning = warning;
            Ok(day)
        }
        Err(e) => {
            if let Some(mut day) = cached {
                day.warning = Some(format!("网络不可用，展示本地缓存 · {e}"));
                return Ok(day);
            }
            Err(format!("无法获取 {date} 的涨停数据 · {e}"))
        }
    }
}

#[tauri::command]
pub async fn get_kline(
    state: State<'_, AppState>,
    code: String,
    period: String,
    refresh: bool,
    allow_minute_fallback: bool,
) -> Result<KlinePayload, String> {
    let code = code.trim().to_string();
    if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
        return Err("股票代码应为 6 位数字".into());
    }
    let period = match period.as_str() {
        "1m" => "1m",
        "15m" => "15m",
        "30m" => "30m",
        "60m" => "60m",
        "week" => "week",
        "month" => "month",
        "year" => "year",
        _ => "day",
    }
    .to_string();
    let prev_close = if period == "1m" {
        source::fetch_prev_close_for_stock(&state.client, &code).await
    } else {
        None
    };

    let (cached, cached_name, _) = {
        let conn = state_conn(&state)?;
        let loaded = db::load_klines(&conn, &code, &period).map_err(|e| err(e))?;
        let name = if loaded.1.as_deref().unwrap_or("").is_empty() {
            db::stock_name(&conn, &code).unwrap_or_default()
        } else {
            loaded.1.clone().unwrap_or_default()
        };
        (loaded.0, name, loaded.2)
    };
    let cached = if period == "1m" {
        drop_synthetic_1m(trim_to_last_day(cached))
    } else {
        cached
    };

    // Cache-first for every period, 1m included: the cache is what makes an
    // offline / EastMoney-down session still readable, and `loadChart` kicks a
    // `refresh=true` pass right after a cache hit (main.ts refreshChart).
    if !refresh && !cached.is_empty() {
        return Ok(KlinePayload {
            code,
            name: cached_name,
            period,
            latest_date: cached.last().map(|c| c.date.clone()).unwrap_or_default(),
            candles: cached,
            prev_close,
            source: "cache".into(),
            warning: None,
        });
    }

    match source::fetch_kline(&state.client, &code, &period, allow_minute_fallback).await {
        Ok((name, candles, from_tencent_line)) => {
            let candles = if period == "1m" { trim_to_last_day(candles) } else { candles };
            let name = if name.trim().is_empty() { cached_name.clone() } else { name };
            // Save whenever the bars are real: the 分时 view also warms the 1m
            // cache this way. Only the Tencent tick line stays out of the DB.
            if !from_tencent_line {
                let mut conn = state_conn(&state)?;
                if let Err(e) = db::save_klines(&mut conn, &code, &period, &name, &candles) {
                    eprintln!("save kline failed: {e:#}");
                }
            }
            Ok(KlinePayload {
                code,
                name,
                period,
                latest_date: candles.last().map(|c| c.date.clone()).unwrap_or_default(),
                candles,
                prev_close,
                source: if from_tencent_line { "tencent".into() } else { "network".into() },
                warning: None,
            })
        }
        Err(e) => {
            if !cached.is_empty() {
                return Ok(KlinePayload {
                    code,
                    name: cached_name,
                    period,
                    latest_date: cached.last().map(|c| c.date.clone()).unwrap_or_default(),
                    candles: cached,
                    prev_close,
                    source: "cache".into(),
                    warning: Some(format!("行情更新失败，展示本地K线 · {e}")),
                });
            }
            Err(format!("无法获取 {code} 的K线 · {e}"))
        }
    }
}

fn read_indices(state: &AppState) -> Result<Vec<IndexQuote>, String> {
    let conn = state_conn(state)?;
    let mut out = Vec::new();
    for code in ["1.000001", "0.399001", "0.399006"] {
        let rows = db::load_index_series(&conn, code).map_err(|e| err(e))?;
        if rows.is_empty() {
            continue;
        }
        let last = rows.last().unwrap();
        let prev_close = if last.2 > -99.0 {
            last.1 / (1.0 + last.2 / 100.0)
        } else {
            last.1
        };
        out.push(IndexQuote {
            code: code.to_string(),
            name: index_name(code).to_string(),
            price: last.1,
            change: last.1 - prev_close,
            pct: last.2,
            spark: rows.iter().map(|r| r.1).collect(),
            source: "cache".into(),
            as_of: last.0.clone(),
            stale: true,
        });
    }
    Ok(out)
}

#[tauri::command]
pub async fn get_index_kline(
    state: State<'_, AppState>,
    secid: String,
    name: String,
    period: String,
    refresh: bool,
    allow_minute_fallback: bool,
) -> Result<KlinePayload, String> {
    let secid = secid.trim().to_string();
    if !matches!(secid.as_str(), "1.000001" | "0.399001" | "0.399006") {
        return Err("不支持的指数".into());
    }
    let period = match period.as_str() {
        "1m" => "1m",
        "15m" => "15m",
        "30m" => "30m",
        "60m" => "60m",
        "week" => "week",
        "month" => "month",
        "year" => "year",
        _ => "day",
    }
    .to_string();
    let display_name = if name.trim().is_empty() {
        index_name(&secid).to_string()
    } else {
        name.trim().to_string()
    };
    let prev_close = if period == "1m" {
        source::fetch_prev_close(&state.client, &secid).await
    } else {
        None
    };
    let (cached, _cached_name, _) = {
        let conn = state_conn(&state)?;
        let loaded = db::load_klines(&conn, &secid, &period).map_err(|e| err(e))?;
        (loaded.0, loaded.1, loaded.2)
    };
    let cached = if period == "1m" {
        drop_synthetic_1m(trim_to_last_day(cached))
    } else {
        cached
    };
    if !refresh && !cached.is_empty() {
        return Ok(KlinePayload {
            code: secid,
            name: display_name,
            period,
            latest_date: cached.last().map(|c| c.date.clone()).unwrap_or_default(),
            candles: cached,
            prev_close,
            source: "cache".into(),
            warning: None,
        });
    }
    match source::fetch_index_kline(&state.client, &secid, &period, allow_minute_fallback).await {
        Ok((_name, candles, from_tencent_line)) => {
            let candles = if period == "1m" { trim_to_last_day(candles) } else { candles };
            if !from_tencent_line {
                let mut conn = state_conn(&state)?;
                if let Err(e) = db::save_klines(&mut conn, &secid, &period, "", &candles) {
                    eprintln!("save index kline failed: {e:#}");
                }
            }
            Ok(KlinePayload {
                code: secid,
                name: display_name,
                period,
                latest_date: candles.last().map(|c| c.date.clone()).unwrap_or_default(),
                candles,
                prev_close,
                source: if from_tencent_line { "tencent".into() } else { "network".into() },
                warning: None,
            })
        }
        Err(e) => {
            if !cached.is_empty() {
                return Ok(KlinePayload {
                    code: secid,
                    name: display_name,
                    period,
                    latest_date: cached.last().map(|c| c.date.clone()).unwrap_or_default(),
                    candles: cached,
                    prev_close,
                    source: "cache".into(),
                    warning: Some(format!("指数行情更新失败，展示本地缓存 · {e}")),
                });
            }
            Err(format!("无法获取指数K线 · {e}"))
        }
    }
}

/// Last daily close strictly before `date`, read from the day-line cache only.
fn prior_day_close(conn: &rusqlite::Connection, code: &str, date: &str) -> Option<f64> {
    let (days, _, _) = db::load_klines(conn, code, "day").ok()?;
    days.iter()
        .filter(|c| c.date.as_str() < date && c.close > 0.0)
        .last()
        .map(|c| c.close)
}

/// `prevClose` for the intraday payload: the source's own previous close when it
/// has one (`Tencent.prec`), otherwise the last cached daily close before `date`.
fn intraday_prev_close(state: &AppState, code: &str, date: &str, prec: Option<f64>) -> Option<f64> {
    if let Some(value) = prec.filter(|value| *value > 0.0) {
        return Some(value);
    }
    state_conn(state)
        .ok()
        .and_then(|conn| prior_day_close(&conn, code, date))
}

/// 1-minute time-share of one past trading day (double-click a daily candle).
/// Reads and writes `intraday_bars` plus the existing day-line cache only — it
/// never calls `save_day` and never writes `klines`.
#[tauri::command]
pub async fn get_intraday(
    state: State<'_, AppState>,
    code: String,
    date: String,
) -> Result<IntradayPayload, String> {
    let code = code.trim().to_string();
    let is_stock = code.len() == 6 && code.chars().all(|c| c.is_ascii_digit());
    let is_secid = code.len() == 8
        && code.is_ascii()
        && code.as_bytes()[1] == b'.'
        && code[0..1].bytes().all(|b| b.is_ascii_digit())
        && code[2..].bytes().all(|b| b.is_ascii_digit());
    if !is_stock && !is_secid {
        return Err("股票代码应为 6 位数字或 secid".into());
    }
    let date = date.trim().to_string();
    let date_ok = date.len() == 10
        && date.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        });
    if !date_ok {
        return Err("日期格式应为 YYYY-MM-DD".into());
    }

    let (name, cached) = {
        let conn = state_conn(&state)?;
        let name = db::stock_name(&conn, &code).unwrap_or_default();
        let cached = db::load_intraday(&conn, &code, &date).unwrap_or_default();
        (name, cached)
    };
    if !cached.is_empty() {
        let prev_close = intraday_prev_close(&state, &code, &date, None);
        return Ok(IntradayPayload {
            code,
            name,
            date,
            candles: cached,
            prev_close,
            source: "cache".into(),
            warning: None,
        });
    }

    if let Ok(bars) = source::fetch_em_intraday_day(&state.client, &code, &date).await {
        if !bars.is_empty() {
            if let Ok(mut conn) = state_conn(&state) {
                if let Err(e) = db::save_intraday(&mut conn, &code, &date, &bars) {
                    eprintln!("save intraday failed: {e:#}");
                }
            }
            let prev_close = intraday_prev_close(&state, &code, &date, None);
            return Ok(IntradayPayload {
                code,
                name,
                date,
                candles: bars,
                prev_close,
                source: "eastmoney".into(),
                warning: None,
            });
        }
    }

    if let Ok(days) = source::fetch_tencent_intraday_days(&state.client, &code).await {
        // Cache every returned day: the user usually double-clicks a neighbour
        // next, and a warm cache spares another round trip.
        if let Ok(mut conn) = state_conn(&state) {
            for (day_date, _prec, bars) in &days {
                if let Err(e) = db::save_intraday(&mut conn, &code, day_date, bars) {
                    eprintln!("save intraday failed: {e:#}");
                }
            }
        }
        let mut hit: Option<(f64, Vec<KlineCandle>)> = None;
        for (day_date, prec, bars) in &days {
            if day_date == &date {
                hit = Some((*prec, bars.clone()));
                break;
            }
        }
        if let Some((prec, bars)) = hit {
            let prev_close = intraday_prev_close(&state, &code, &date, Some(prec));
            return Ok(IntradayPayload {
                code,
                name,
                date,
                candles: bars,
                prev_close,
                source: "tencent".into(),
                warning: None,
            });
        }
    }

    Err("该日分时不可用（东方财富分钟接口不可达时，腾讯仅提供近 5 个交易日）".into())
}

#[tauri::command]
pub async fn get_indices(state: State<'_, AppState>, refresh: bool) -> Result<Vec<IndexQuote>, String> {
    if !refresh {
        let cached = read_indices(&state)?;
        if !cached.is_empty() {
            return Ok(cached);
        }
    }
    match source::fetch_indices(&state.client).await {
        Ok(live) if !live.is_empty() => {
            if let Ok(conn) = state_conn(&state) {
                for quote in &live {
                    if let Err(e) = db::upsert_index_point(&conn, &quote.code, &quote.as_of, quote.price, quote.pct) {
                        eprintln!("save index point failed: {e:#}");
                    }
                }
            }
            Ok(live)
        }
        _ => {
            let cached = read_indices(&state)?;
            if cached.is_empty() {
                Err("指数实时行情暂时不可用，且本地没有缓存".into())
            } else {
                Ok(cached)
            }
        }
    }
}

#[tauri::command]
pub async fn get_stock_quote(
    state: State<'_, AppState>,
    code: String,
) -> Result<StockQuote, String> {
    let code = code.trim().to_string();
    if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
        return Err("股票代码应为 6 位数字".into());
    }
    source::fetch_stock_quote(&state.client, &code)
        .await
        .map_err(|e| format!("个股实时行情不可用 · {e:#}"))
}

#[tauri::command]
pub async fn get_stock_quotes(
    state: State<'_, AppState>,
    codes: Vec<String>,
) -> Result<Vec<StockQuote>, String> {
    let mut clean = Vec::new();
    for code in codes {
        let code = code.trim().to_string();
        if code.len() == 6 && code.chars().all(|c| c.is_ascii_digit()) && !clean.contains(&code) {
            clean.push(code);
        }
        if clean.len() >= 80 {
            break;
        }
    }
    if clean.is_empty() {
        return Ok(Vec::new());
    }
    source::fetch_stock_quotes(&state.client, &clean)
        .await
        .map_err(|e| format!("个股实时行情不可用 · {e:#}"))
}

#[tauri::command]
pub async fn get_index_quote(
    state: State<'_, AppState>,
    secid: String,
) -> Result<StockQuote, String> {
    let secid = secid.trim().to_string();
    if !matches!(secid.as_str(), "1.000001" | "0.399001" | "0.399006") {
        return Err("不支持的指数".into());
    }
    source::fetch_index_quote(&state.client, &secid)
        .await
        .map_err(|e| format!("指数实时行情不可用 · {e:#}"))
}

#[tauri::command]
pub async fn search_stocks(state: State<'_, AppState>, query: String) -> Result<Vec<SearchItem>, String> {
    let q = query.trim().to_string();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let local = {
        let conn = state_conn(&state)?;
        db::local_search(&conn, &q, 8).unwrap_or_default()
    };
    match source::search(&state.client, &q).await {
        Ok(remote) => {
            if !remote.is_empty() {
                if let Ok(conn) = state_conn(&state) {
                    for item in &remote {
                        let _ = db::upsert_stock(&conn, &item.code, &item.name, &item.market);
                    }
                }
            }
            let mut merged = Vec::new();
            for item in remote.into_iter().chain(local.into_iter()) {
                if !merged.iter().any(|x: &SearchItem| x.code == item.code) {
                    merged.push(item);
                }
            }
            merged.truncate(10);
            Ok(merged)
        }
        Err(_) => {
            if local.is_empty() {
                Err("搜索服务暂时不可用".into())
            } else {
                Ok(local)
            }
        }
    }
}

#[tauri::command]
pub async fn recent_stocks(state: State<'_, AppState>) -> Result<Vec<SearchItem>, String> {
    let conn = state_conn(&state)?;
    db::recent_stocks(&conn, 6).map_err(|e| err(e))
}

#[tauri::command]
pub async fn get_settings(state: State<'_, AppState>) -> Result<Settings, String> {
    let conn = state_conn(&state)?;
    let theme = db::get_setting(&conn, "theme")
        .map_err(|e| err(e))?
        .unwrap_or_else(|| "dark".into());
    let ui_scale = db::get_setting(&conn, "ui_scale")
        .ok()
        .flatten()
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(1.10)
        .clamp(0.9, 1.25);
    Ok(Settings {
        theme: if theme == "light" { "light".into() } else { "dark".into() },
        ui_scale,
    })
}

#[tauri::command]
pub async fn set_theme(state: State<'_, AppState>, theme: String) -> Result<(), String> {
    let theme = if theme == "light" { "light" } else { "dark" };
    let conn = state_conn(&state)?;
    db::set_setting(&conn, "theme", theme).map_err(|e| err(e))?;
    Ok(())
}

#[tauri::command]
pub async fn set_ui_scale(
    state: State<'_, AppState>,
    window: tauri::WebviewWindow,
    scale: f64,
) -> Result<f64, String> {
    let scale = scale.clamp(0.9, 1.25);
    window.set_zoom(scale).map_err(|e| e.to_string())?;
    let conn = state_conn(&state)?;
    db::set_setting(&conn, "ui_scale", &format!("{scale:.3}")).map_err(|e| err(e))?;
    Ok(scale)
}

#[tauri::command]
pub async fn get_data_info(state: State<'_, AppState>) -> Result<DataInfo, String> {
    let conn = state_conn(&state)?;
    db::data_info(&conn, &state.data_dir, &state.db_path).map_err(|e| err(e))
}

#[tauri::command]
pub async fn clear_cache(state: State<'_, AppState>) -> Result<(), String> {
    let mut conn = state_conn(&state)?;
    db::clear_cache(&mut conn).map_err(|e| err(e))?;
    // 策略结果缓存活在进程内存里，清缓存时一并丢弃，避免旧结果继续命中。
    crate::strategy::clear_screen_cache();
    Ok(())
}

#[tauri::command]
pub async fn get_watch_groups(state: State<'_, AppState>) -> Result<Vec<WatchGroup>, String> {
    let conn = state_conn(&state)?;
    db::list_watch_groups(&conn).map_err(|e| err(e))
}

#[tauri::command]
pub async fn create_watch_group(state: State<'_, AppState>, name: String) -> Result<i64, String> {
    let conn = state_conn(&state)?;
    db::create_watch_group(&conn, &name).map_err(|e| err(e))
}

#[tauri::command]
pub async fn rename_watch_group(state: State<'_, AppState>, id: i64, name: String) -> Result<(), String> {
    let conn = state_conn(&state)?;
    db::rename_watch_group(&conn, id, &name).map_err(|e| err(e))
}

#[tauri::command]
pub async fn delete_watch_group(state: State<'_, AppState>, id: i64) -> Result<(), String> {
    let conn = state_conn(&state)?;
    db::delete_watch_group(&conn, id).map_err(|e| err(e))
}

#[tauri::command]
pub async fn add_watch_stocks(
    state: State<'_, AppState>,
    group_id: i64,
    stocks: Vec<WatchStock>,
) -> Result<WatchAddResult, String> {
    let mut conn = state_conn(&state)?;
    db::add_watch_stocks(&mut conn, group_id, &stocks).map_err(|e| err(e))
}

#[tauri::command]
pub async fn remove_watch_stock(
    state: State<'_, AppState>,
    group_id: i64,
    code: String,
) -> Result<(), String> {
    let conn = state_conn(&state)?;
    db::remove_watch_stock(&conn, group_id, &code).map_err(|e| err(e))
}

fn split_periods(text: &str, defaults: Vec<i64>) -> Vec<i64> {
    let mut out: Vec<i64> = text
        .split(',')
        .filter_map(|s| s.trim().parse::<i64>().ok())
        .filter(|v| *v >= 2 && *v <= 250)
        .collect();
    out.truncate(6);
    if out.is_empty() {
        defaults
    } else {
        out
    }
}

fn setting_bool(conn: &rusqlite::Connection, key: &str, default: bool) -> bool {
    db::get_setting(conn, key)
        .ok()
        .flatten()
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(default)
}

fn setting_i64(conn: &rusqlite::Connection, key: &str, default: i64) -> i64 {
    db::get_setting(conn, key)
        .ok()
        .flatten()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(default)
}

fn legacy_lines(periods: &[i64], width: f64, dashed: bool) -> Vec<IndicatorLine> {
    let colors = ["brass", "up", "down", "violet"];
    periods
        .iter()
        .take(4)
        .enumerate()
        .map(|(i, period)| IndicatorLine {
            period: *period,
            color: colors[i % colors.len()].into(),
            width,
            dashed,
            visible: true,
        })
        .collect()
}

fn clean_lines(lines: Vec<IndicatorLine>, defaults: &[IndicatorLine]) -> Vec<IndicatorLine> {
    let mut out = Vec::new();
    for line in lines {
        if line.period < 2 || line.period > 250 {
            continue;
        }
        if out.iter().any(|x: &IndicatorLine| x.period == line.period) {
            continue;
        }
        let color = match line.color.as_str() {
            "brass" | "up" | "down" | "violet" | "sky" | "amber" => line.color,
            _ => "brass".into(),
        };
        out.push(IndicatorLine {
            period: line.period,
            color,
            width: line.width.clamp(0.6, 3.0),
            dashed: line.dashed,
            visible: line.visible,
        });
        if out.len() >= 4 {
            break;
        }
    }
    if out.is_empty() {
        defaults.to_vec()
    } else {
        out
    }
}

fn load_lines(
    conn: &rusqlite::Connection,
    key: &str,
    legacy_key: &str,
    defaults: &[IndicatorLine],
    width: f64,
    dashed: bool,
) -> Result<Vec<IndicatorLine>, String> {
    if let Ok(Some(raw)) = db::get_setting(conn, key) {
        if let Ok(lines) = serde_json::from_str::<Vec<IndicatorLine>>(&raw) {
            if !lines.is_empty() {
                return Ok(clean_lines(lines, defaults));
            }
        }
    }
    if let Ok(Some(raw)) = db::get_setting(conn, legacy_key) {
        let periods = split_periods(&raw, defaults.iter().map(|l| l.period).collect());
        return Ok(legacy_lines(&periods, width, dashed));
    }
    Ok(defaults.to_vec())
}

#[tauri::command]
pub async fn get_chart_prefs(state: State<'_, AppState>) -> Result<ChartPrefs, String> {
    let conn = state_conn(&state)?;
    let def = ChartPrefs::default();
    let ma_lines = load_lines(&conn, "chart.ma_lines", "chart.ma_periods", &def.ma_lines, 1.0, true)?;
    let ema_lines = load_lines(&conn, "chart.ema_lines", "chart.ema_periods", &def.ema_lines, 1.2, false)?;
    Ok(ChartPrefs {
        ma_enabled: setting_bool(&conn, "chart.ma_enabled", def.ma_enabled),
        ma_lines,
        ema_enabled: setting_bool(&conn, "chart.ema_enabled", def.ema_enabled),
        ema_lines,
        kdj_enabled: setting_bool(&conn, "chart.kdj_enabled", def.kdj_enabled),
        kdj_n: setting_i64(&conn, "chart.kdj_n", def.kdj_n).clamp(2, 90),
        kdj_k: setting_i64(&conn, "chart.kdj_k", def.kdj_k).clamp(1, 20),
        kdj_d: setting_i64(&conn, "chart.kdj_d", def.kdj_d).clamp(1, 20),
    })
}

#[tauri::command]
pub async fn save_chart_prefs(state: State<'_, AppState>, prefs: ChartPrefs) -> Result<(), String> {
    let conn = state_conn(&state)?;
    let def = ChartPrefs::default();
    let ma = clean_lines(prefs.ma_lines, &def.ma_lines);
    let ema = clean_lines(prefs.ema_lines, &def.ema_lines);
    if (prefs.ma_enabled && ma.is_empty()) || (prefs.ema_enabled && ema.is_empty()) {
        return Err("启用指标时至少保留一条线".into());
    }
    db::set_setting(&conn, "chart.ma_enabled", if prefs.ma_enabled { "1" } else { "0" }).map_err(|e| err(e))?;
    db::set_setting(&conn, "chart.ma_lines", &serde_json::to_string(&ma).map_err(|e| e.to_string())?).map_err(|e| err(e))?;
    db::set_setting(&conn, "chart.ma_periods", &ma.iter().map(|l| l.period.to_string()).collect::<Vec<_>>().join(",")).map_err(|e| err(e))?;
    db::set_setting(&conn, "chart.ema_enabled", if prefs.ema_enabled { "1" } else { "0" }).map_err(|e| err(e))?;
    db::set_setting(&conn, "chart.ema_lines", &serde_json::to_string(&ema).map_err(|e| e.to_string())?).map_err(|e| err(e))?;
    db::set_setting(&conn, "chart.ema_periods", &ema.iter().map(|l| l.period.to_string()).collect::<Vec<_>>().join(",")).map_err(|e| err(e))?;
    db::set_setting(&conn, "chart.kdj_enabled", if prefs.kdj_enabled { "1" } else { "0" }).map_err(|e| err(e))?;
    db::set_setting(&conn, "chart.kdj_n", &prefs.kdj_n.clamp(2, 90).to_string()).map_err(|e| err(e))?;
    db::set_setting(&conn, "chart.kdj_k", &prefs.kdj_k.clamp(1, 20).to_string()).map_err(|e| err(e))?;
    db::set_setting(&conn, "chart.kdj_d", &prefs.kdj_d.clamp(1, 20).to_string()).map_err(|e| err(e))?;
    Ok(())
}

#[tauri::command]
pub fn window_control(window: tauri::WebviewWindow, action: String) -> Result<(), String> {
    match action.as_str() {
        "drag" => window.start_dragging(),
        "minimize" => window.minimize(),
        "maximize" => {
            let maximized = window.is_maximized().unwrap_or(false);
            if maximized {
                window.unmaximize()
            } else {
                window.maximize()
            }
        }
        "close" => window.close(),
        _ => return Err("unknown window action".into()),
    }
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn export_text(
    state: State<'_, AppState>,
    filename: String,
    content: String,
) -> Result<Option<String>, String> {
    let mut safe = String::new();
    for ch in filename.chars() {
        if ch.is_alphanumeric() || matches!(ch, '.' | '-' | '_' | '(' | ')' | '（' | '）') {
            safe.push(ch);
        }
    }
    if safe == ".txt" || safe == ".csv" {
        safe = format!("export{safe}");
    }
    let lower = safe.to_ascii_lowercase();
    if !lower.ends_with(".txt") && !lower.ends_with(".csv") {
        safe.push_str(".txt");
    }
    if safe == ".txt" || safe == ".csv" {
        safe = "export.txt".into();
    }
    let ext = if safe.to_ascii_lowercase().ends_with(".csv") {
        "csv"
    } else {
        "txt"
    };
    let dir = state.data_dir.join("exports");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    // 让用户自己选保存位置：默认仍落在 data/exports，但可以切到任意目录。
    let picked = tauri::async_runtime::spawn_blocking(move || {
        let dialog = rfd::FileDialog::new()
            .set_directory(&dir)
            .set_file_name(&safe)
            .add_filter(if ext == "csv" { "CSV 文件" } else { "文本文件" }, &[ext]);
        dialog.save_file()
    })
    .await
    .map_err(|e| format!("保存对话框不可用 · {e}"))?;

    let Some(path) = picked else {
        return Ok(None);
    };
    std::fs::write(&path, content).map_err(|e| e.to_string())?;
    Ok(Some(path.display().to_string()))
}

#[tauri::command]
pub fn open_data_dir(state: State<'_, AppState>) -> Result<(), String> {
    let path = state.data_dir.clone();
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer")
            .arg(path)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = path;
    }
    Ok(())
}

/* ————————————————— strategy（首板→二板） ————————————————— */

/// Guards `sync_limit_history` against a second concurrent backfill — two
/// 250-request storms against the same mirror would just rate-limit each other.
static HISTORY_SYNCING: AtomicBool = AtomicBool::new(false);

/// Releases the concurrency flag on every exit path, `?` returns included.
struct SyncGuard;

impl Drop for SyncGuard {
    fn drop(&mut self) {
        HISTORY_SYNCING.store(false, Ordering::SeqCst);
    }
}

/// Payload of the `history:progress` event.
#[derive(serde::Serialize, Clone, Debug)]
struct HistoryProgress {
    done: i64,
    total: i64,
    current: String,
}

fn valid_date(raw: &str) -> Result<String, String> {
    let date = raw.trim().to_string();
    if date.len() != 8 || !date.chars().all(|c| c.is_ascii_digit()) {
        return Err("日期格式应为 YYYYMMDD".into());
    }
    Ok(date)
}

fn finite(v: f64, fallback: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        fallback
    }
}

/// Beijing wall clock `(hour, minute)` for a unix timestamp.
fn beijing_clock(ts: i64) -> (i64, i64) {
    let secs = (ts + 8 * 3600).rem_euclid(86_400);
    (secs / 3600, (secs % 3600) / 60)
}

/// 09:25–09:30 inclusive, Beijing time.
fn in_auction_window(ts: i64) -> bool {
    let (hour, minute) = beijing_clock(ts);
    let clock = hour * 60 + minute;
    clock >= 9 * 60 + 25 && clock <= 9 * 60 + 30
}

#[tauri::command]
pub async fn get_history_status(state: State<'_, AppState>) -> Result<HistoryStatus, String> {
    let conn = state_conn(&state)?;
    db::history_status(&conn, HISTORY_SYNCING.load(Ordering::SeqCst)).map_err(|e| err(e))
}

/// Backfill `days` trade days of `limit_up_pool` into `limit_up_history`.
///
/// Sequential on purpose: 250 days take 1–2 minutes, which is fine for a manual
/// sync, and it keeps the mirror happy (no extra concurrency dependency). The
/// day snapshot (`limit_up` / `day_snapshot`) is never touched.
#[tauri::command]
pub async fn sync_limit_history(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    days: i64,
    refresh: bool,
) -> Result<HistoryStatus, String> {
    if HISTORY_SYNCING.swap(true, Ordering::SeqCst) {
        let conn = state_conn(&state)?;
        return db::history_status(&conn, true).map_err(|e| err(e));
    }
    let guard = SyncGuard;

    let span = if days <= 0 { 250 } else { days.clamp(1, 500) as usize };
    let today = db::today_ymd();
    let targets: Vec<String> = {
        let conn = state_conn(&state)?;
        let all = db::trade_days_upto(&conn, &today, span).map_err(|e| err(e))?;
        if refresh {
            all
        } else {
            let done: std::collections::HashSet<String> = db::history_dates(&conn)
                .map_err(|e| err(e))?
                .into_iter()
                .collect();
            all.into_iter().filter(|d| !done.contains(d)).collect()
        }
    };
    if targets.is_empty() {
        drop(guard);
        let conn = state_conn(&state)?;
        return db::history_status(&conn, false).map_err(|e| err(e));
    }

    let total = targets.len() as i64;
    let mut failed = 0usize;
    let mut last_error = String::new();
    for (index, date) in targets.iter().enumerate() {
        match source::fetch_limit_history_day(&state.client, date).await {
            Ok(rows) if !rows.is_empty() => {
                // A fresh connection per day: `rusqlite::Connection` is not Sync
                // and must never be held across an await point.
                if let Ok(mut conn) = db::connect(&state.db_path) {
                    if let Err(e) = db::save_limit_history(&mut conn, date, &rows) {
                        eprintln!("save limit history failed: {e:#}");
                    }
                }
            }
            // No limit-up that day; leave the date uncovered so a later sync
            // retries it instead of freezing an empty day forever.
            Ok(_) => {}
            Err(e) => {
                failed += 1;
                last_error = format!("{e:#}");
                eprintln!("history {date} failed: {e:#}");
            }
        }
        let done = index as i64 + 1;
        if done % 5 == 0 || done == total {
            let _ = app.emit(
                "history:progress",
                HistoryProgress {
                    done,
                    total,
                    current: date.clone(),
                },
            );
        }
    }

    if let Ok(conn) = db::connect(&state.db_path) {
        let _ = db::set_setting(&conn, "limit_history_at", &db::now_ts().to_string());
    }
    drop(guard);
    if failed > 0 && failed as i64 == total {
        return Err(format!("历史回填全部失败 · {last_error}"));
    }
    let conn = state_conn(&state)?;
    db::history_status(&conn, false).map_err(|e| err(e))
}

#[tauri::command]
pub async fn get_strategy_profile(state: State<'_, AppState>) -> Result<StrategyProfile, String> {
    let conn = state_conn(&state)?;
    db::load_profile(&conn).map_err(|e| err(e))
}

#[tauri::command]
pub async fn save_strategy_profile(
    state: State<'_, AppState>,
    profile: StrategyProfile,
) -> Result<StrategyProfile, String> {
    let def = StrategyProfile::default();
    let mut p = profile;
    p.max_price = finite(p.max_price, def.max_price).clamp(0.5, 1000.0);
    p.max_float_cap = finite(p.max_float_cap, def.max_float_cap).clamp(1e8, 5e12);
    p.min_limit_count = p.min_limit_count.clamp(0, 100);
    p.limit_window_days = p.limit_window_days.clamp(20, 250);
    p.max_streak = p.max_streak.clamp(1, 20);
    p.max_gain_20d = finite(p.max_gain_20d, def.max_gain_20d).clamp(0.0, 1000.0);
    p.min_sector_limit_ups = p.min_sector_limit_ups.clamp(0, 500);
    p.min_sector_continuous = p.min_sector_continuous.clamp(0, 100);
    p.min_seal_ratio = finite(p.min_seal_ratio, def.min_seal_ratio).clamp(0.0, 5.0);
    p.max_open_num = p.max_open_num.clamp(0, 99);
    p.latest_first_seal_minute = p.latest_first_seal_minute.clamp(-5, 240);
    p.min_turnover = finite(p.min_turnover, def.min_turnover).clamp(0.0, 100.0);
    p.top_n = p.top_n.clamp(1, 20);
    p.updated_at = db::now_ts();
    let conn = state_conn(&state)?;
    db::save_profile(&conn, &p).map_err(|e| err(e))?;
    Ok(p)
}

/// Read-only screening of a stored day snapshot. Never writes `limit_up`.
#[tauri::command]
pub async fn run_first_to_second(
    state: State<'_, AppState>,
    date: String,
    refresh: Option<bool>,
) -> Result<ScreenResult, String> {
    let date = valid_date(&date)?;
    let (day, profile, history) = {
        let conn = state_conn(&state)?;
        let day = db::load_day(&conn, &date)
            .map_err(|e| err(e))?
            .ok_or_else(|| "请先加载该交易日".to_string())?;
        let profile = db::load_profile(&conn).map_err(|e| err(e))?;
        let history = db::history_status(&conn, HISTORY_SYNCING.load(Ordering::SeqCst)).map_err(|e| err(e))?;
        (day, profile, history)
    };
    Ok(crate::strategy::screen(
        &state.client,
        &state.db_path,
        &date,
        &day,
        &profile,
        history,
        refresh.unwrap_or(false),
    )
    .await)
}

/// Snapshot the 09:25–09:30 auction prices of the day's first-board stocks.
#[tauri::command]
pub async fn capture_auction(state: State<'_, AppState>, date: String) -> Result<AuctionResult, String> {
    let date = valid_date(&date)?;
    if date != db::today_ymd() {
        return Err("集合竞价只能在当天 09:25–09:30 采集".into());
    }
    let mut warnings: Vec<String> = Vec::new();
    let (board, board_date) = {
        let conn = state_conn(&state)?;
        let prev = db::prev_trade_day(&conn, &date).map_err(|e| err(e))?;
        let board_date = prev.clone().unwrap_or_else(|| date.clone());
        let board = db::limit_up_first_board(&conn, &board_date).map_err(|e| err(e))?;
        (board, board_date)
    };
    if board_date != date {
        warnings.push(format!("竞价清单取 {board_date} 的首板，快照记在 {date}"));
    }
    let now = db::now_ts();
    if board.is_empty() {
        return Ok(AuctionResult {
            date: date.clone(),
            captured: false,
            captured_at: 0,
            in_window: in_auction_window(now),
            rows: Vec::new(),
            warnings: vec![format!("没有 {board_date} 的首板快照，请先加载该交易日")],
        });
    }

    let mut names: HashMap<String, String> = HashMap::new();
    for (code, name) in &board {
        names.insert(code.clone(), name.clone());
    }
    let codes: Vec<String> = board.iter().map(|(code, _)| code.clone()).collect();
    let prev_amounts = {
        let conn = state_conn(&state)?;
        db::prev_day_amounts(&conn).unwrap_or_default()
    };

    let mut quotes = Vec::new();
    for chunk in codes.chunks(60) {
        match source::fetch_stock_quotes(&state.client, chunk).await {
            Ok(mut part) => quotes.append(&mut part),
            Err(e) => warnings.push(format!("批量报价失败 · {e:#}")),
        }
    }
    if quotes.is_empty() {
        let mut all = warnings;
        all.push("竞价报价不可用，未写入快照".into());
        return Ok(AuctionResult {
            date,
            captured: false,
            captured_at: 0,
            in_window: in_auction_window(now),
            rows: Vec::new(),
            warnings: all,
        });
    }

    let mut rows: Vec<AuctionRow> = Vec::with_capacity(quotes.len());
    for quote in quotes {
        let prev_close = quote.prev_close;
        let auction_pct = if prev_close > 0.0 {
            (quote.price / prev_close - 1.0) * 100.0
        } else {
            quote.pct
        };
        let amount_ratio = prev_amounts
            .get(&quote.code)
            .copied()
            .filter(|v| *v > 0.0)
            .map(|v| quote.amount / v);
        rows.push(AuctionRow {
            code: quote.code.clone(),
            name: names.get(&quote.code).cloned().unwrap_or(quote.name),
            price: quote.price,
            prev_close,
            open: quote.open,
            volume: quote.volume,
            amount: quote.amount,
            turnover: quote.turnover,
            auction_pct,
            amount_ratio,
            captured_at: now,
        });
    }
    rows.sort_by(|a, b| {
        b.auction_pct
            .partial_cmp(&a.auction_pct)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.code.cmp(&b.code))
    });
    {
        let mut conn = state_conn(&state)?;
        db::save_auction(&mut conn, &date, &rows).map_err(|e| err(e))?;
    }

    let in_window = in_auction_window(now);
    if !in_window {
        warnings.push("当前不在 09:25–09:30 集合竞价窗口，采样值仅供参考".into());
    }
    // Read back what was stored so `capture_auction` and `get_auction` agree.
    let stored = {
        let conn = state_conn(&state)?;
        db::load_auction(&conn, &date).map_err(|e| err(e))?
    };
    let rows = if stored.is_empty() { rows } else { stored };
    Ok(AuctionResult {
        date,
        captured: !rows.is_empty(),
        captured_at: now,
        in_window,
        rows,
        warnings,
    })
}

#[tauri::command]
pub async fn get_auction(state: State<'_, AppState>, date: String) -> Result<AuctionResult, String> {
    let date = valid_date(&date)?;
    let rows = {
        let conn = state_conn(&state)?;
        db::load_auction(&conn, &date).map_err(|e| err(e))?
    };
    let captured_at = rows.iter().map(|r| r.captured_at).max().unwrap_or(0);
    Ok(AuctionResult {
        date,
        captured: !rows.is_empty(),
        captured_at,
        in_window: captured_at > 0 && in_auction_window(captured_at),
        rows,
        warnings: Vec::new(),
    })
}

/* ——— 其他 · 游资动态（龙虎榜） ——— */

#[tauri::command]
pub async fn get_lhb_board(
    state: State<'_, AppState>,
    date: String,
    refresh: Option<bool>,
) -> Result<lhb::LhbBoard, String> {
    lhb::board(&state.client, &date, refresh.unwrap_or(false))
        .await
        .map_err(|e| err(e))
}

#[tauri::command]
pub async fn get_lhb_detail(
    state: State<'_, AppState>,
    code: String,
    date: String,
    refresh: Option<bool>,
) -> Result<lhb::LhbDetail, String> {
    lhb::detail(&state.client, &code, &date, refresh.unwrap_or(false))
        .await
        .map_err(|e| err(e))
}

#[tauri::command]
pub async fn get_lhb_agencies(
    state: State<'_, AppState>,
    date: String,
    refresh: Option<bool>,
) -> Result<lhb::LhbAgencies, String> {
    lhb::agencies(&state.client, &date, refresh.unwrap_or(false))
        .await
        .map_err(|e| err(e))
}

#[tauri::command]
pub async fn get_lhb_institutions(
    state: State<'_, AppState>,
    date: String,
    refresh: Option<bool>,
) -> Result<lhb::LhbInstitutions, String> {
    lhb::institutions(&state.client, &date, refresh.unwrap_or(false))
        .await
        .map_err(|e| err(e))
}

#[tauri::command]
pub async fn get_lhb_seat_log(
    state: State<'_, AppState>,
    seat_id: String,
    days: Option<i64>,
) -> Result<lhb::LhbSeatLog, String> {
    lhb::seat_log(&state.client, &seat_id, days.unwrap_or(30))
        .await
        .map_err(|e| err(e))
}

/* ——— 其他 · 同花顺自选（问财只读同步） ———
   登录态由应用内 WebView2 登录窗口建立、靠 WebView2 profile 持久化；
   这些 command 全部 async：Windows 上在同步 command 里读 cookie 会死锁。 */

/// 登录态（不返回 cookie 值；`user_id` 已脱敏）。读 cookie 失败按「未登录」返回，
/// 不向调用方抛错 —— 前端进入模块时会无条件读一次。
#[tauri::command]
pub async fn iwc_auth_status(app: tauri::AppHandle) -> IwcAuthStatus {
    crate::auth::auth_status(&app).await
}

#[tauri::command]
pub async fn iwc_open_login(app: tauri::AppHandle) -> Result<(), String> {
    crate::auth::open_login(&app).await.map_err(|e| err(e))
}

#[tauri::command]
pub async fn iwc_close_login(app: tauri::AppHandle) -> Result<(), String> {
    crate::auth::close_login(&app).await.map_err(|e| err(e))
}

/// 登录窗口是否还开着。前端轮询登录态时用它判断用户是否已手动关窗，
/// 免得一直停在「等待登录…」直到 5 分钟超时。
#[tauri::command]
pub async fn iwc_login_window_open(app: tauri::AppHandle) -> bool {
    crate::auth::login_window_open(&app).await
}

#[tauri::command]
pub async fn iwc_logout(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    crate::auth::logout(&app, &state.db_path).await.map_err(|e| err(e))
}

#[tauri::command]
pub async fn iwc_sync(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<IwcSnapshot, String> {
    crate::auth::sync(&app, &state.client, &state.db_path).await.map_err(|e| err(e))
}

/// 只读库里的镜像。没有同步记录时返回 `null`（前端类型即 `IwcSnapshot | null`）；
/// 有记录时 warning 也从库里还原。
#[tauri::command]
pub async fn iwc_get_snapshot(state: State<'_, AppState>) -> Result<Option<IwcSnapshot>, String> {
    let conn = state_conn(&state)?;
    db::load_iwc_snapshot(&conn).map_err(|e| err(e))
}

/* ——— 其他 · 风险雷达（ST 风险预警） ———
   抓取与解析全在 `risk.rs`；规则计算在前端 `src/lib/risk.ts`。 */

/// 全市场 A 股名单（联想 + 风险警示股名单）。落 SQLite，TTL 12 小时。
#[tauri::command]
pub async fn risk_universe(
    state: State<'_, AppState>,
    refresh: Option<bool>,
) -> Result<crate::risk::RiskUniverse, String> {
    crate::risk::universe(&state.client, &state.db_path, refresh.unwrap_or(false))
        .await
        .map_err(|e| err(e))
}

/// 单只票的原始素材。纯进程内缓存，TTL 30 分钟。
#[tauri::command]
pub async fn risk_stock(
    state: State<'_, AppState>,
    code: String,
    refresh: Option<bool>,
) -> Result<crate::risk::RiskStockData, String> {
    crate::risk::stock(&state.client, &code, refresh.unwrap_or(false))
        .await
        .map_err(|e| err(e))
}

/// 数据源自检：财报 / 披露日历 / 公告各测一次。
#[tauri::command]
pub async fn risk_probe(state: State<'_, AppState>) -> Result<Vec<crate::risk::RiskProbe>, String> {
    Ok(crate::risk::probe(&state.client).await)
}

/// 「会 ST」筛选的公告候选（全市场公告标题关键词扫描）。
#[tauri::command]
pub async fn risk_willst_candidates(
    state: State<'_, AppState>,
) -> Result<Vec<crate::risk::RiskWillStCandidate>, String> {
    crate::risk::willst_candidates(&state.client).await.map_err(|e| err(e))
}

/* ——— 其他 · 自动更新（免安装版，GitHub Releases update.json） ———
   检查 / 下载 / 校验 / 自替换全在 `update.rs`；前端只调这三个 command。 */

/// 拉取最新 `update.json` 并与当前版本比较。
#[tauri::command]
pub async fn update_check(
    state: State<'_, AppState>,
) -> Result<crate::update::UpdateCheck, String> {
    crate::update::check(&state.client).await.map_err(|e| err(e))
}

/// 下载并校验新版 `TianTi.exe`，返回暂存文件的绝对路径。进度走 `update:progress` 事件。
#[tauri::command]
pub async fn update_download(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<String, String> {
    crate::update::download(&state.client, &app)
        .await
        .map_err(|e| err(e))
}

/// 启动替换 helper 并退出当前进程；重启后即为新版本。
#[tauri::command]
pub fn update_apply(app: tauri::AppHandle) -> Result<(), String> {
    crate::update::apply(&app).map_err(|e| err(e))
}
