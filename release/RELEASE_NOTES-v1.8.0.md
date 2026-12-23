# 天梯 v1.8.0

Windows x64 便携版。解压后双击 `TianTi.exe`，首次启动会在同目录创建 `data/`。原有 `data/` 可直接沿用，无需迁移。

本版新增**自动更新（免安装版）**：设置里点一下就能发现新版、下载、校验并重启生效。另修了设置里两个按钮的两行排版。

## 新增 · 自动更新（免安装版）

- **设置 → 关于** 新增「自动更新」区：`检查更新` → 发现新版本（版本号 / 大小 / 更新说明）→ `下载并更新` → `立即重启并更新`；可 `跳过此版本`。
- 启动 8 秒后**静默检查**（24 小时一次，只提示不自动下载）；`启动时自动检查更新` 可关。发现新版会 toast 提示「可在设置 → 关于 里更新」。
- 更新源：GitHub Releases 的 `update.json`（每版自动生成，`releases/latest/download/update.json`）——`schema/version/pubDate/notes/minSupportedVersion/assets.portable{filename,url,size,sha256}`。
- 流程：下载 `TianTi.exe` 到 `%TEMP%\TianTi\update\<version>\`（带 `update:progress` 事件显示进度）→ 校验 `size` + `sha256` → `update_apply` 起 PowerShell helper：等当前进程退出 → 旧 exe 改名 `.bak` → 新 exe 就位 → 重启；失败自动还原 `.bak`。**不碰 `data/`**。
- 安全：只走 https、下载 URL host 白名单（`github.com` / `*.githubusercontent.com`）、200MB 上限、拒绝降级（`remote > current` 才可用）、`minSupportedVersion` 过低时提示手动下载。
- 新增 Rust `src-tauri/src/update.rs` + `update_check` / `update_download` / `update_apply` 三个 command；进度事件 `update:progress`。
- 按用户决定：**不做安装版（NSIS）**，自动更新只服务免安装版。

## 修复 · 设置「本地数据」按钮排版

- 「打开数据目录」「清理行情缓存」两个按钮之前 icon + 文字挤成两行（`.icon` 是 block）；给 `.setting-row .btn-quiet` 补 `display:inline-flex; align-items:center; gap:5px; white-space:nowrap`，`.setting-row` 允许换行。现在 27px 单行、icon 13px 对齐。

## 验证

- `tsc --noEmit` 0 error；`vite build` 成功；`cargo check` 0 error 0 warning；`cargo test --lib` 通过。
- 设置面板 CDP 实测：按钮 display=flex、height=27、scrollHeight=25（单行）；1440 / 1080×720 深/浅主题截图正常。
- 自动更新链路：mock 下走通「检查更新 → 发现 v1.8.1 → 下载并更新 → 已下载 → 立即重启并更新」；`?update=1` 可模拟发现新版。
- release workflow 增加 `Generate update manifest (update.json)` 步骤，`update.json` 随 Release 发布。
