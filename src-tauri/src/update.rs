//! 免安装版（便携版）自动更新数据层。
//!
//! 流程：`check` 拉 GitHub Releases 的 `update.json` 并缓存检查结果 →
//! `download` 把新的 `TianTi.exe` 流式下载到 `%TEMP%\TianTi\update\<version>\`，
//! 做 size + SHA-256 校验 → `apply` 写 PowerShell helper，等当前进程退出后
//! 把当前 exe 改名为 `.bak`、覆盖 exe 并重新启动。安装版（NSIS）不在本模块范围内。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::Emitter;

pub const UPDATE_MANIFEST_URL: &str =
    "https://github.com/coresZ/godStock/releases/latest/download/update.json";
pub const UPDATE_EVENT: &str = "update:progress";
pub const UPDATE_MAX_BYTES: u64 = 200 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheck {
    pub current_version: String,
    pub latest_version: String,
    pub available: bool,
    pub unsupported: bool,
    pub notes: String,
    pub published_at: String,
    pub filename: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgress {
    pub downloaded: u64,
    pub total: u64,
    pub percent: u32,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateManifest {
    #[serde(default)]
    schema: u32,
    #[serde(default)]
    version: String,
    #[serde(default)]
    pub_date: String,
    #[serde(default)]
    notes: String,
    #[serde(default)]
    min_supported_version: String,
    #[serde(default)]
    assets: UpdateAssets,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateAssets {
    #[serde(default)]
    portable: UpdateAsset,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateAsset {
    #[serde(default)]
    filename: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    sha256: String,
}

/// 最近一次 `check` 的结果，`download` 不接收参数、靠它拿 url/size/sha256。
static LAST_CHECK: OnceLock<Mutex<Option<UpdateCheck>>> = OnceLock::new();
/// 最近一次 `download` 成功后的暂存 exe 绝对路径，供 `apply` 使用。
static DOWNLOADED_PATH: OnceLock<Mutex<Option<String>>> = OnceLock::new();

fn last_check_cell() -> &'static Mutex<Option<UpdateCheck>> {
    LAST_CHECK.get_or_init(|| Mutex::new(None))
}

fn downloaded_path_cell() -> &'static Mutex<Option<String>> {
    DOWNLOADED_PATH.get_or_init(|| Mutex::new(None))
}

fn normalize_version(version: &str) -> &str {
    let v = version.trim();
    v.strip_prefix('v')
        .or_else(|| v.strip_prefix('V'))
        .unwrap_or(v)
}

fn parse_version(version: &str) -> Option<(u64, u64, u64)> {
    let v = normalize_version(version);
    let mut parts = v.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    // 每段必须全是 ASCII 数字（`+1`、空格等 parse 能接受的写法不算）。
    if v.split('.')
        .any(|part| part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    Some((major, minor, patch))
}

fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

fn validate_download_url(raw: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(raw).context("更新下载地址无法解析")?;
    if url.scheme() != "https" {
        return Err(anyhow!("更新下载地址必须使用 https：{raw}"));
    }
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    if host != "github.com" && !host.ends_with(".githubusercontent.com") {
        return Err(anyhow!("更新下载地址的主机不在白名单内：{host}"));
    }
    Ok(url)
}

pub async fn check(client: &Client) -> Result<UpdateCheck> {
    let resp = client
        .get(UPDATE_MANIFEST_URL)
        .send()
        .await
        .context("请求更新清单失败")?;
    let status = resp.status();
    if !status.is_success() {
        return Err(anyhow!("更新清单请求失败：HTTP {}", status.as_u16()));
    }
    let body = resp.text().await.context("读取更新清单失败")?;
    let manifest: UpdateManifest = serde_json::from_str(&body).context("解析更新清单失败")?;
    if manifest.schema != 1 {
        return Err(anyhow!("不支持的更新清单 schema：{}", manifest.schema));
    }
    if manifest.version.trim().is_empty() {
        return Err(anyhow!("更新清单缺少 version"));
    }

    let current = env!("CARGO_PKG_VERSION");
    let latest = normalize_version(&manifest.version).to_string();
    if parse_version(&latest).is_none() {
        return Err(anyhow!("更新清单 version 格式无效：{}", manifest.version));
    }
    let asset = &manifest.assets.portable;
    let check = UpdateCheck {
        current_version: current.to_string(),
        latest_version: latest.clone(),
        available: is_newer(&latest, current),
        unsupported: !manifest.min_supported_version.trim().is_empty()
            && is_newer(&manifest.min_supported_version, current),
        notes: manifest.notes.clone(),
        published_at: manifest.pub_date.clone(),
        filename: asset.filename.clone(),
        url: asset.url.clone(),
        size: asset.size,
        sha256: asset.sha256.clone(),
    };

    *last_check_cell()
        .lock()
        .map_err(|_| anyhow!("更新检查状态锁已损坏"))? = Some(check.clone());
    Ok(check)
}

fn progress_percent(downloaded: u64, total: u64) -> u32 {
    if total == 0 {
        return 0;
    }
    (downloaded.saturating_mul(100) / total).min(100) as u32
}

fn emit_progress(app: &tauri::AppHandle, downloaded: u64, total: u64) {
    let _ = app.emit(
        UPDATE_EVENT,
        UpdateProgress {
            downloaded,
            total,
            percent: progress_percent(downloaded, total),
        },
    );
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub async fn download(client: &Client, app: &tauri::AppHandle) -> Result<String> {
    let check = last_check_cell()
        .lock()
        .map_err(|_| anyhow!("更新检查状态锁已损坏"))?
        .clone()
        .ok_or_else(|| anyhow!("请先检查更新"))?;
    if !check.available {
        return Err(anyhow!("当前已是最新版本，无需下载"));
    }
    if check.unsupported {
        return Err(anyhow!(
            "当前版本过低，无法自动更新，请到 GitHub Releases 手动下载"
        ));
    }

    let url = validate_download_url(&check.url)?;
    let latest = normalize_version(&check.latest_version).to_string();
    if parse_version(&latest).is_none() {
        return Err(anyhow!("更新版本号格式无效：{}", check.latest_version));
    }
    if check.size > UPDATE_MAX_BYTES {
        return Err(anyhow!(
            "更新包大小（{} 字节）超过上限 {} 字节",
            check.size,
            UPDATE_MAX_BYTES
        ));
    }

    let dir = std::env::temp_dir()
        .join("TianTi")
        .join("update")
        .join(&latest);
    fs::create_dir_all(&dir).with_context(|| format!("创建更新目录失败：{}", dir.display()))?;
    let final_path = dir.join("TianTi.exe");
    let part_path = dir.join("TianTi.exe.part");
    let _ = fs::remove_file(&part_path);

    let mut resp = client
        .get(url)
        .timeout(Duration::from_secs(300))
        .send()
        .await
        .context("下载更新包失败")?;
    let status = resp.status();
    if !status.is_success() {
        return Err(anyhow!("下载更新包失败：HTTP {}", status.as_u16()));
    }
    let total = if check.size > 0 {
        check.size
    } else {
        resp.content_length().unwrap_or(0)
    };
    if total > UPDATE_MAX_BYTES {
        return Err(anyhow!("更新包大小超过上限 {} 字节", UPDATE_MAX_BYTES));
    }
    emit_progress(app, 0, total);

    let outcome: Result<()> = async {
        let mut file = fs::File::create(&part_path)
            .with_context(|| format!("创建更新临时文件失败：{}", part_path.display()))?;
        let mut downloaded: u64 = 0;
        let mut last_emit = Instant::now();
        while let Some(chunk) = resp.chunk().await.context("读取更新下载流失败")? {
            downloaded = downloaded.saturating_add(chunk.len() as u64);
            if downloaded > UPDATE_MAX_BYTES {
                return Err(anyhow!("更新包超过大小上限 {} 字节", UPDATE_MAX_BYTES));
            }
            file.write_all(&chunk)
                .with_context(|| format!("写入更新临时文件失败：{}", part_path.display()))?;
            if last_emit.elapsed() >= Duration::from_millis(200) || downloaded == total {
                emit_progress(app, downloaded, total);
                last_emit = Instant::now();
            }
        }
        file.flush().context("刷新更新临时文件失败")?;
        drop(file);
        emit_progress(app, downloaded, total.max(downloaded));

        let actual = fs::metadata(&part_path)
            .with_context(|| format!("读取更新临时文件信息失败：{}", part_path.display()))?
            .len();
        if check.size > 0 && actual != check.size {
            return Err(anyhow!(
                "更新包大小校验失败：期望 {} 字节，实际 {} 字节",
                check.size,
                actual
            ));
        }

        let expected_sha = check.sha256.trim();
        if expected_sha.is_empty() {
            return Err(anyhow!("更新清单缺少 sha256 校验值"));
        }
        let bytes = fs::read(&part_path)
            .with_context(|| format!("读取更新临时文件失败：{}", part_path.display()))?;
        let actual_sha = hex_encode(&Sha256::digest(&bytes));
        if !actual_sha.eq_ignore_ascii_case(expected_sha) {
            return Err(anyhow!(
                "更新包 SHA-256 校验失败：期望 {}，实际 {}",
                expected_sha,
                actual_sha
            ));
        }
        Ok(())
    }
    .await;

    if let Err(e) = outcome {
        let _ = fs::remove_file(&part_path);
        return Err(e);
    }

    if final_path.exists() {
        let _ = fs::remove_file(&final_path);
    }
    if let Err(e) = fs::rename(&part_path, &final_path) {
        let _ = fs::remove_file(&part_path);
        return Err(anyhow!("保存更新文件失败：{}（{e}）", final_path.display()));
    }

    let path = final_path.to_string_lossy().into_owned();
    *downloaded_path_cell()
        .lock()
        .map_err(|_| anyhow!("更新下载状态锁已损坏"))? = Some(path.clone());
    Ok(path)
}

/// PowerShell 单引号字面量：内部的 `'` 要写成 `''`。
fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn build_apply_script(exe: &Path, staging: &Path) -> String {
    let exe_name = exe
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "TianTi.exe".to_string());
    let mut lines: Vec<String> = vec![
        "$ErrorActionPreference = 'Stop'".to_string(),
        format!(
            "Wait-Process -Id {} -Timeout 60 -ErrorAction SilentlyContinue",
            std::process::id()
        ),
        "Start-Sleep -Milliseconds 300".to_string(),
        format!("$exe = {}", ps_quote(&exe.to_string_lossy())),
        "$bak = $exe + '.bak'".to_string(),
        format!("$staging = {}", ps_quote(&staging.to_string_lossy())),
        "$moved = $false".to_string(),
        "try {".to_string(),
        "    if (Test-Path -LiteralPath $bak) { Remove-Item -LiteralPath $bak -Force -ErrorAction SilentlyContinue }".to_string(),
        format!(
            "    Rename-Item -LiteralPath $exe -NewName {}",
            ps_quote(&format!("{exe_name}.bak"))
        ),
        "    $moved = $true".to_string(),
        "    Copy-Item -LiteralPath $staging -Destination $exe -Force".to_string(),
        "    Start-Process -FilePath $exe".to_string(),
        "} catch {".to_string(),
        "    if ($moved -and (Test-Path -LiteralPath $bak)) {".to_string(),
        "        try { Move-Item -LiteralPath $bak -Destination $exe -Force } catch {}".to_string(),
        "        try { Start-Process -FilePath $exe } catch {}".to_string(),
        "    }".to_string(),
        "    exit 1".to_string(),
        "}".to_string(),
    ];
    lines.push(String::new());
    lines.join("\r\n")
}

pub fn apply(app: &tauri::AppHandle) -> Result<()> {
    let staging = downloaded_path_cell()
        .lock()
        .map_err(|_| anyhow!("更新下载状态锁已损坏"))?
        .clone()
        .ok_or_else(|| anyhow!("还没有已下载的更新文件，请先下载更新"))?;
    let staging_path = PathBuf::from(&staging);
    if !staging_path.is_file() {
        return Err(anyhow!("已下载的更新文件不存在：{staging}"));
    }

    let exe_path = std::env::current_exe().context("获取当前程序路径失败")?;
    let staging_dir = staging_path
        .parent()
        .ok_or_else(|| anyhow!("更新文件路径缺少所在目录：{staging}"))?;
    let script_path = staging_dir.join("apply-update.ps1");
    let script = build_apply_script(&exe_path, &staging_path);
    // Windows PowerShell 5.1 没有 BOM 会按 ANSI 读脚本，中文路径会乱码，所以带 UTF-8 BOM。
    let mut content = Vec::with_capacity(script.len() + 3);
    content.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    content.extend_from_slice(script.as_bytes());
    fs::write(&script_path, &content)
        .with_context(|| format!("写入更新脚本失败：{}", script_path.display()))?;

    let mut command = std::process::Command::new("powershell.exe");
    command.args([
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-WindowStyle",
        "Hidden",
        "-File",
    ]);
    command.arg(&script_path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW | DETACHED_PROCESS
        command.creation_flags(0x08000000 | 0x00000008);
    }
    command.spawn().context("启动更新脚本失败")?;

    app.exit(0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_version_takes_three_numeric_segments() {
        assert_eq!(parse_version("1.8.0"), Some((1, 8, 0)));
        assert_eq!(parse_version("v1.7.2"), Some((1, 7, 2)));
        assert_eq!(parse_version("1.7"), None);
        assert_eq!(parse_version("1.7.2.1"), None);
        assert_eq!(parse_version("1.7.x"), None);
        assert_eq!(parse_version(""), None);
    }

    #[test]
    fn is_newer_compares_segments_numerically() {
        assert!(is_newer("1.8.0", "1.7.2"));
        assert!(is_newer("1.7.10", "1.7.9"));
        assert!(!is_newer("1.7.2", "1.7.2"));
        assert!(!is_newer("1.7.1", "1.7.2"));
        assert!(!is_newer("bad", "1.7.2"));
    }

    #[test]
    fn parses_update_manifest_json() {
        let raw = r#"{
            "schema": 1,
            "version": "1.8.0",
            "pubDate": "2026-12-24T12:00:00Z",
            "notes": "更新说明",
            "minSupportedVersion": "1.7.0",
            "assets": {
                "portable": {
                    "filename": "TianTi.exe",
                    "url": "https://github.com/coresZ/godStock/releases/download/v1.8.0/TianTi.exe",
                    "size": 11800000,
                    "sha256": "ABC123"
                }
            }
        }"#;
        let manifest: UpdateManifest = serde_json::from_str(raw).unwrap();
        assert_eq!(manifest.schema, 1);
        assert_eq!(manifest.version, "1.8.0");
        assert_eq!(manifest.pub_date, "2026-12-24T12:00:00Z");
        assert_eq!(manifest.notes, "更新说明");
        assert_eq!(manifest.min_supported_version, "1.7.0");
        assert_eq!(manifest.assets.portable.filename, "TianTi.exe");
        assert_eq!(manifest.assets.portable.size, 11800000);
        assert_eq!(manifest.assets.portable.sha256, "ABC123");
    }

    #[test]
    fn update_manifest_fields_default_when_missing() {
        let manifest: UpdateManifest = serde_json::from_str(r#"{"schema":1}"#).unwrap();
        assert_eq!(manifest.version, "");
        assert_eq!(manifest.min_supported_version, "");
        assert_eq!(manifest.assets.portable.size, 0);
        assert_eq!(manifest.assets.portable.url, "");
    }

    #[test]
    fn download_url_only_allows_github_hosts_over_https() {
        assert!(validate_download_url(
            "https://github.com/coresZ/godStock/releases/download/v1.8.0/TianTi.exe"
        )
        .is_ok());
        assert!(validate_download_url("https://objects.githubusercontent.com/abc").is_ok());
        assert!(validate_download_url("https://evil.com/TianTi.exe").is_err());
        assert!(validate_download_url("http://github.com/TianTi.exe").is_err());
        assert!(validate_download_url("https://github.com.evil.com/TianTi.exe").is_err());
        assert!(validate_download_url("https://githubusercontent.com/TianTi.exe").is_err());
        assert!(validate_download_url("not a url").is_err());
    }

    #[test]
    fn ps_quote_doubles_single_quotes() {
        assert_eq!(ps_quote(r"C:\a'b\TianTi.exe"), r"'C:\a''b\TianTi.exe'");
    }

    #[test]
    fn progress_percent_handles_zero_and_clamps() {
        assert_eq!(progress_percent(0, 0), 0);
        assert_eq!(progress_percent(0, 100), 0);
        assert_eq!(progress_percent(50, 100), 50);
        assert_eq!(progress_percent(100, 100), 100);
        assert_eq!(progress_percent(150, 100), 100);
    }

    #[test]
    fn apply_script_waits_renames_copies_and_restarts() {
        let exe = Path::new(r"C:\Program Files\天梯's\TianTi.exe");
        let staging = Path::new(r"C:\Temp\TianTi\update\1.9.0\TianTi.exe");
        let script = build_apply_script(exe, staging);
        assert!(script.contains("Wait-Process -Id "));
        assert!(script.contains("-Timeout 60 -ErrorAction SilentlyContinue"));
        assert!(script.contains("Start-Sleep -Milliseconds 300"));
        assert!(script.contains(r"$exe = 'C:\Program Files\天梯''s\TianTi.exe'"));
        assert!(script.contains("$bak = $exe + '.bak'"));
        assert!(script.contains(r"Rename-Item -LiteralPath $exe -NewName 'TianTi.exe.bak'"));
        assert!(script.contains("Copy-Item -LiteralPath $staging -Destination $exe -Force"));
        assert!(script.contains("Start-Process -FilePath $exe"));
        assert!(script.contains("Move-Item -LiteralPath $bak -Destination $exe -Force"));
        assert!(script.contains(r"$staging = 'C:\Temp\TianTi\update\1.9.0\TianTi.exe'"));
    }

    /// 真实联网：拉 GitHub Releases 的 update.json 并解析（`cargo test --lib update:: -- --ignored --nocapture`）。
    #[test]
    #[ignore = "打真实 GitHub 接口，需要 v1.8.0+ 的 Release 已发布"]
    fn smoke_update_manifest_live() {
        let client = crate::source::client().expect("http client");
        let res = tauri::async_runtime::block_on(check(&client)).expect("拉取 update.json");
        println!(
            "update check: current={} latest={} available={} unsupported={} file={} size={} notes={} chars",
            res.current_version,
            res.latest_version,
            res.available,
            res.unsupported,
            res.filename,
            res.size,
            res.notes.chars().count()
        );
        assert_eq!(res.current_version, env!("CARGO_PKG_VERSION"));
        assert!(parse_version(&res.latest_version).is_some());
        assert!(res.url.starts_with("https://github.com/"));
        assert!(!res.sha256.is_empty());
    }
}
