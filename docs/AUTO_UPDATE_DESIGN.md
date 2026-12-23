# 天梯 · 自动更新设计（Auto Update Design）

> 状态：**已实现（v1.8.0）** —— 按用户最终决定：**不做安装版（NSIS）**，只做免安装版自动更新；§4.2「安装版」仅作设计留档。
> 目标版本：v1.8.0 起
> 覆盖范围：**免安装版（便携单 exe）**
> 实现口径差异：`assets.portable` 直接指向 `TianTi.exe` 单文件（不下载 zip、不做解压；`TianTi-vX.Y.Z-win-x64.zip` 仍是分发用的整包）

---

## 1. 目标与非目标

**目标**
- 用户在应用内知道「有没有新版本」：设置 → 关于里有「检查更新」；启动后可后台静默检查。
- 一键下载、校验、安装，重启后生效；**两条分发线都要**：
  - 免安装版：替换 `TianTi.exe`（数据目录 `data/` 不动）；
  - 安装版：跑新版安装包原地升级（卸载/升级条目、快捷方式、安装目录都归它管）。
- 更新失败可恢复，不能把人卡死或把数据弄丢。

**非目标**
- 不做灰度发布、A/B、强制更新；不搞后台静默强更。
- 不新增服务器。更新源继续用仓库的 GitHub Releases（公开、已有 release workflow）。
- 不改「数据目录固定 exe 同级 data/」这条红线（安装版因此采用 per-user 安装目录，见 §4.2）。

---

## 2. 现状与约束（设计输入）

| 现状 | 证据 |
|---|---|
| Tauri 2 + 原生 TS，无框架 | `AGENTS.md`、`package.json` |
| 发布产物：`TianTi.exe`、`TianTi-vX.Y.Z-win-x64.zip`、`SHA256SUMS.txt`、`*.sha256` | `.github/workflows/release.yml:99-128` |
| **还没有安装版产物**：`bundle.active=false`、`targets:["nsis"]` 只是占位；无 tauri CLI 依赖 | `src-tauri/tauri.conf.json:34-43`、`package.json` |
| 更新相关基础设施：**无**（全仓库没有任何 updater 代码/依赖） | grep 无命中 |
| 设数据目录 = `exe 同级 data/`；SQLite（WAL）`data/tianti.db` | `src-tauri/src/lib.rs:23-33` |
| 前端不联网，所有 HTTP 在 Rust；不新增 JSON 数据文件 | `AGENTS.md` §4 |
| 版本号四处：`package.json` / `tauri.conf.json` / `Cargo.toml` + 界面文案 | `AGENTS.md` §5 |
| 启动流程：`app_ready` 后关闭启动板（watchdog 15s） | `src-tauri/src/lib.rs:62-129` |
| Rust 最低声明 1.77；`tauri-plugin-updater` 官方文档写「需要 Rust ≥1.94」 | `src-tauri/Cargo.toml:7`、Tauri v2 updater 文档 |

约束推导：
- 更新检查/下载/校验/替换，全部要新增在 Rust（`src-tauri/src/update.rs`）；前端只调 `api.ts` 的 command。
- 不落 JSON 数据文件：更新清单是**网络瞬时响应**（不落盘），设置项（`update_last_check_at` / `update_skipped_version`）写 SQLite `settings`（已有 `get_setting/set_setting`）。
- 继续沿用 `SHA256SUMS.txt` + 新增 `update.json` 资产（见 §3）。

---

## 3. 更新源与清单

### 3.1 更新源：GitHub Releases（唯一）

- 仓库 `coresZ/godStock` 公开，tag `v*` 触发 `.github/workflows/release.yml`。
- 固定入口（不消耗 GitHub API 配额，永远重定向到 latest published release 的某个资产）：
  ```
  https://github.com/coresZ/godStock/releases/latest/download/update.json
  ```
- 兜底（只有主入口 404/网络异常时才用）：`https://api.github.com/repos/coresZ/godStock/releases/latest`
  （未登录 60 次/小时，且被墙/限流时不可靠；**主入口优先**，不要把它当唯一）。
- 历史版本/排障：直接打开 `https://github.com/coresZ/godStock/releases/tag/vX.Y.Z`。

### 3.2 `update.json`（新增，每个 release 自动生成）

```json
{
  "schema": 1,
  "version": "1.8.0",
  "pubDate": "2026-12-24T12:00:00Z",
  "notes": "RELEASE_NOTES-v1.8.0.md 的纯文本",
  "minSupportedVersion": "1.7.0",
  "assets": {
    "portable": {
      "filename": "TianTi.exe",
      "url": "https://github.com/coresZ/godStock/releases/download/v1.8.0/TianTi.exe",
      "size": 11808256,
      "sha256": "C18A…"
    },
    "installer": {
      "filename": "TianTi-Setup-v1.8.0-win-x64.exe",
      "url": "https://github.com/coresZ/godStock/releases/download/v1.8.0/TianTi-Setup-v1.8.0-win-x64.exe",
      "size": 15200000,
      "sha256": "59E9…"
    }
  }
}
```

- `size` 字节、`sha256` 大写十六进制（和现有 `SHA256SUMS.txt` 同格式，便于互查）。
- `minSupportedVersion`：低于它的旧版（比如从很早的版本）不做自动装，提示去 GitHub 手动下。
- 生成：release workflow 在 `Package release and checksums` 之后，用脚本（Node/PowerShell）拼出来写入 `release-package/update.json`，并加入 `softprops/action-gh-release` 的 `files:`。
  数据来源：tag 的 version、`release/RELEASE_NOTES-v$version.md`、刚算出的两个 hash。
- 可选签名（**建议做，阶段二**）：`signature` 字段 = Ed25519(私钥在 GH Secrets) over `version|sha256(portable)|sha256(installer)`；Rust 内嵌公钥验签。签名不做成强依赖，第一版先 HTTPS+sha256。
- 清单只信任 `github.com` / `githubusercontent.com` 域名的 URL（证验 host，防 list 被改）。

### 3.3 版本比较

- 当前版本：`env!("CARGO_PKG_VERSION")`（构建时定死；界面文案的 vX.Y.Z 同由它生成更稳——现状是手改 2 处，设计建议统一读）。
- 比较器：只接受 `^\d+\.\d+\.\d+$`；逐段数值比较，**不引入 semver crate**（20 行纯函数 + 单测）。
- 仅当 `remote > current` 才算有更新；`==` 是最新；`<` 忽略并提示（防降级）。
- 不允许预发布（`-beta` 一律不算），不设「轻量通道」。

---

## 4. 两条分发线的更新流程

先定义**安装形态识别** `detect_install_flavor()`（Rust）：

1. `exe 同目录存在 uninstall.exe`（NSIS 安装包写入的卸载器）→ `Installed`；
2. 否则 → `Portable`。

（可选加一个 NSIS 写入同级的 `install-flavor.txt` 更直白；推荐 **先判 uninstall.exe**，不新增文件。）

### 4.1 免安装版（Portable，单 exe）—— **v1.8.0 已实现**

适用：`TianTi.exe` + `data/` 直接放任意文件夹的使用者。

1. `update_check()` 拿到 manifest → 取 `assets.portable`（`TianTi.exe` 单文件）。
2. 下载 `TianTi.exe` 到 `%TEMP%\TianTi\update\<version>\TianTi.exe`（文件名做 basename 清洗，不允许 `..`），`update:progress` 事件带 downloaded/total/percent。
3. 校验：先 `size` 一致，再 `sha256` 一致；不通过 → 删文件，报错，不进入下一步。
4. **自替换（正在运行的 exe 被锁，不能自身进程内覆盖）**：
   - `update_apply` 写一个临时 `apply-update.ps1`：`Wait-Process -Id <当前 pid> -Timeout 60` → sleep → `TianTi.exe` 改名 `.bak` → `Copy-Item` 新 exe 就位 → `Start-Process` 重启；失败把 `.bak` 放回。
   - 以 `powershell.exe -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File <script>` + `CREATE_NO_WINDOW|DETACHED_PROCESS` 启动 helper；随后 `app.exit(0)`。
   - 任何情况下**不碰 `data/`**。
5. 因为 `data/` 与 exe 同级，同盘 rename 是原子的；下次成功启动可清 `.bak`。
6. 若目录不可写 → 提示「无法自动更新：目录不可写。请到 GitHub Releases 手动下载」。

### 4.2 安装版（NSIS）

**先得有安装版**（目前没有）：
- 在 `tauri.conf.json` 的 `bundle` 开 `active: true`，`targets: ["nsis"]`；
  `bundle.windows.nsis`：`installMode: "currentUser"`（**必须**，不弹 UAC；安装到 `%LOCALAPPDATA%\Programs\TianTi`，这样 `data/` 同级可写，维持红线）、`languages: ["SimpChinese"]`。
- CI 加 `windows-installer` job（或并入现有 job）：装 `@tauri-apps/cli` devDependency 或 `cargo install tauri-cli --locked`，`pnpm tauri build --bundles nsis` 产出 `TianTi_<ver>_x64-setup.exe` → 重命名为 `TianTi-Setup-v<ver>-win-x64.exe`。
- `SHA256SUMS.txt` 加上 installer 两行；`update.json` 的 `assets.installer` 指向它。

**更新流程**（走安装包而不是自己换文件：卸载注册表项、快捷方式、开始菜单、安装目录都是安装包的职责）：

1. 下载 `TianTi-Setup-vX.Y.Z-win-x64.exe` → 同样 size+sha256 校验。
2. 提示「将关闭天梯并运行安装程序，完成后自动打开新版本」→ 用户点确认 → 当前进程启动安装器并退出自己：
   - 用 `CreateProcess` 起 `TianTi-Setup-...exe /S`（NSIS 的静默开关）——**具体参数待用 Tauri NSIS 构建实测**（Tauri 的 NSIS 模板用 `/S`，支持 `/D=<path>` 改目录；默认装回原目录）。
   - 记 `%TEMP%\TianTi\update\applied-<ver>.json`? 不——**不落 JSON**；可记 SQLite settings `update_pending_apply`（记住要检查新版本号）。
   - 必须等当前进程完全退出（NSIS 会检测文件锁；不退出会卡在「正在关闭程序」）。
3. 安装器退出后：需要知道是否成功 → 下次启动时读 `env!("CARGO_PKG_VERSION")` 是否等于目标版本即可：等于=成功，否则按失败处理（给手动重试入口）。
4. （可选）安装器 `/S` 后 Tauri NSIS 会按默认勾选「运行 TianTi」；为避免双开，可在安装时用环境变量 `TIANTI_NO_AUTORUN=1` 抑制（Tauri NSIS 没有此变量则改成：我们传 `/S` 后自己用 exe 路径起）。

**为什么不直接用 `tauri-plugin-updater`：**
- 官方插件强绑定其 `latest.json` 格式（单个 `platforms.windows-x86_64` URL）且 Windows 只处理 NSIS 安装器；**对免安装 zip 无路径**，要两条线就得绕；
- 插件文档要求 Rust ≥1.94，本仓库 `rust-version = 1.77`；
- 我们还要「双资产/自替换 helper/中文文案/不动 data」，自研一个小 `update.rs`（约 500 行）更可控、可测。
- 结论：**自研**。若以后只用安装版，可再评估迁回插件。

---

## 5. 交互与状态机

### 5.1 状态

```
idle → checking → upToDate
                ↘ available → downloading → verifying → readyToInstall → applying → relaunch
                ↘ error（可重试）
```

`UpdateState`（前端 `state.update`）：`phase`、`currentVersion`、`latestVersion`、`notes`、`size`、`downloaded`、`error`、`skippedVersion`。

### 5.2 入口与文案

**设置 → 关于**（`main.ts:3647-3654` 的 about 区）新增：

```
版本  v1.7.2   [检查更新]
已是最新版本。
或：发现新版本 v1.8.0 · 12.4 MB  [查看更新说明] [下载并更新] [跳过此版本]
下载中 37% …  [取消]
已下载完成，重启后生效  [立即重启]
```

- 「查看更新说明」= 内嵌展开 `notes`（不跳浏览器亦可）。
- 失败行：`更新失败：xxx [重试] [去 GitHub 看]`。
- 更新完成后可加 toast：「已更新到 v1.8.0」。

**启动时静默检查**：
- `app_ready` 成功、首屏渲染完成 → 延迟 8 秒 → 如果 `now - update_last_check_at > 24h` → `update_check`。
- 有新版 → 顶栏/侧栏设置按钮上一个小红点 + toast `发现新版本 v1.8.0，可在设置里更新`；**不自动下载**。
- 记录 `update_last_check_at`（SQLite `settings`），避免每次启动都打网络。
- 设置里的开关：`启动时自动检查更新`（默认开）。`自动下载` 不做（隐私/流量）。
- `update_skipped_version`：跳过此版本；下次检查到同版不提示，直到版本更高。

### 5.3 新 command / 模块

`src-tauri/src/update.rs`（新建）:
```rust
pub struct UpdateManifest { ... }        // 反序列化 update.json
pub struct UpdateCheck { current, latest, available, notes, size, ... }
pub async fn check(client) -> Result<UpdateCheck>;
pub async fn download(client, asset, dest, on_progress) -> Result<()>; // tauri event 或轮询 progress
pub fn apply_portable(staging, ..) -> Result<()>;
pub fn start_installer(staging_exe) -> Result<()>;
```
`commands.rs` 新增（照现有 naming）：`update_check`、`update_download`、`update_apply`、`update_cancel`。
`api.ts` 对应 4 个方法；`state.ts` 加 `update` field；settings UI 在 `main.ts` 的 `openSettings()` 里加一块。
- 进度：`tauri::Emitter::emit("update-progress", {...})`；前端 `listen`（项目已有 `listenHistoryProgress` 现成范式 `main.ts:1297`）。
- All HTTP in Rust（red line）。不动 `src/lib/api.ts` 之外的前端网路。

### 5.4 配置存储（SQLite settings）
- `update_last_check_at`（unix 秒）
- `update_skipped_version`（如 `1.8.0`）
- `update_auto_check`（`1` 默认）
（沿用 `db::get_setting/set_setting`。不新增 JSON 文件。）

---

## 6. 安全与健壮性

| 风险 | 处置 |
|---|---|
| 下载文件被篡改 | `size` + `sha256`（来自 `update.json`，同一 release 的 GitHub HTTPS）；建议后续加 Ed25519 签名 |
| 清单被篡改 | 只信 `github.com`/`githubusercontent.com` host；全 HTTPS；可选 Ed25519 公钥内置 |
| 路径穿越 | filename 取 `Path::file_name()`，拒绝 `..` `/` `\`；只写 `%TEMP%\TianTi\update\<ver>\` |
| 降级 | 只允许 `remote > current`；`minSupportedVersion` 不满足时不自动安装 |
| 更新中途崩溃 | portable：`.bak` 回滚；启动时 `--post-update` 自检（版本不对则回滚）；未完成的 staging 会清 |
| 磁盘满/断网 | 先清 staging；可重试；下载临时用 `.part` 文件，成功再改名 |
| 文件被占用 | 必须退出当前进程后再替换（helper 等 PID）；NSIS 路径让安装器处理 |
| 误把 data 删了 | 永不触碰 `data/`；更新目录不递归删 exe 所在目录 |
| 杀软误报 | helpers 用同 exe `--apply-update` 而非 `.cmd` 脚本；只做 MoveFileEx 改名+复制 |
| 无安装权限 | 免安装目录不可写 → 给手动下载链接；安装版 per-user（currentUser）不弹 UAC |

**失败回滚**：portable 在 `rename(old→bak)` 后任何一步失败立即 `rename(bak→old)` 并重新起旧版；`.bak` 成功启动后下一次清掉。
**日志**：`%TEMP%` 或 `data/update.log`（纯文本）。

---

## 7. 发布流程（CI）改动清单

1. `src-tauri/tauri.conf.json`: 增 `bundle.windows.nsis` 配置；`bundle.active: true` 仅用于 installer job（或由 `--bundles nsis` 覆盖）。
2. `.github/workflows/release.yml`：
   - 新增 job `windows-installer`（与 portable 并行）：`pnpm install` → `pnpm build` → 安装 tauri-cli → `pnpm tauri build --bundles nsis` → 重命名为 `TianTi-Setup-v$version-win-x64.exe`。
   - `Package release and checksums` 把 installer 的 hash 加进 `SHA256SUMS.txt`。
   - 新增 step `Generate update.json`：读 version/notes/两个 hash → `release-package/update.json`。
   - `softprops/action-gh-release` 的 `files:` 加 `release-package/update.json`、`release-package/TianTi-Setup-*.exe`.
3. `scripts/build-exe.ps1`：本地构建只产便携版（不变）；新增 `scripts/build-installer.ps1`（可选）。
4. 文档：README「安装」分「免安装版 / 安装版」两节；release notes 模板说明。
5. 可选：`update.json` 的签名由 CI secrets 生成（不写私钥到仓库）。

---

## 8. 分阶段实施（建议）

| 阶段 | 内容 | 估时 |
|---|---|---|
| P0 | 写 `update.rs` 的 manifest 解析 + 版本比较 + `update_check` command + 设置「检查更新」只读 UI（不下载） | 0.5 天 |
| P1 | 免安装版：下载/校验/解压/`--apply-update` helper/回滚 | 1 天 |
| P2 | 安装版：CI 打包 NSIS + `update.json` + 下载安装器 → 静默安装 → 重启 | 1 天 |
| P3 | 启动静默检查、跳过版本、设置项 | 0.5 天 |
| P4 | 可选：Ed25519 签名、增量下载 | 1 天 |

验收：新 tag 发版 → 旧版应用内点检查 → 提示可更新 → 两种安装形态各自完成升级、`data/` 无损、版本号变新；断网/坏 hash/无权限各有可读错误且不损坏旧版。

---

## 9. 待拍板

1. **安装版装哪**：建议 `installMode: currentUser`（`%LOCALAPPDATA%\Programs\TianTi`，无 UAC、data 同级可写）。若要做 per-machine → data 就不能放 exe 同级，需另立规则。
2. **默认自动检查**：默认开、24h 一次；**自动下载默认关**（只有手动点才下）是否可接受。
3. 是否投入做 Ed25519 签名（或不签名，仅 sha256）。
4. 安装版要不要同时保留「绿色免安装」主推（现有 release 的 `TianTi.exe` 直接运行算便携版）。
5. 是否允许「跳过此版本」永久记录（建议记录到 `update_skipped_version` 直到下一版本）。
