# Weftleaf 软件更新功能验证报告

## 本轮范围

参照参考设计为 Weftleaf 桌面端实现完整的本地软件更新功能，支持手动检查更新、定时/启动延迟后台检查、4 档自动更新策略、下载来源选择与回退、更新内容（Release Notes）原生 Markdown 查看、流式下载进度与取消、SHA-256 完整性校验以及 Windows 安全二进制替换。

严格遵守项目架构边界：
- 零新增第三方 crate：`weftleaf-desktop` 仅引用工作区已锁定的 `serde` / `serde_json`，网络传输沿用 Windows 系统 WinHTTP（支持系统代理与 Schannel TLS、禁用 Cookie、禁止 HTTPS→HTTP 降级重定向），SHA-256 校验采用零依赖 FIPS 180-4 纯 Rust 流式实现；
- `weftleaf-core` 保持纯领域层（零 GPUI / SQLite / WinHTTP 依赖），`weftleaf-cli` 保持零 GPUI / SQLite 依赖，`weftleaf-markdown` 保持零 Weftleaf 领域依赖；
- `UserConfig` 新增 `update_auto_mode`、`update_download_source`、`update_last_checked_unix_secs` 三个字段并登记至 `KNOWN_CONFIG_KEYS`，全部经 `weftleafd` IPC 校验与持久化，向后兼容旧版 `config.toml`；
- 所有网络请求、文件下载与解压暂存均在后台线程执行，不阻塞 UI 线程；暂存包隔离在 `<profile_dir>/updates/`，更新安装脚本仅替换同目录可执行文件，绝不触碰用户笔记库、`config.toml`、`state.sqlite` 或 `index.sqlite`。

## 已实现的真实行为

1. **核心配置与版本比较（`crates/weftleaf-core/src/update.rs` & `config.rs`）**：
   - `AutoUpdateMode` 4 档策略（持久化至 `config.toml`）：
     - `auto_install_on_exit`：**自动下载，退出时安装**（默认）
     - `auto_install_on_restart`：**自动下载，重启时安装**
     - `ask_before_download`：**下载前询问**
     - `manual_only`：**关闭：仅在我要求时检查**
   - `UpdateDownloadSource` 3 档下载来源（持久化至 `config.toml`）：
     - `auto`：**自动**（官方 GitHub Releases 元数据附带 SHA-256 摘要时优先尝试加速线路并在失败时自动退回 GitHub 官方源；无官方摘要时直连 GitHub 官方源以保障二进制完整性）
     - `github`：**GitHub 官方源**（始终直连 GitHub 官方地址）
     - `mirror`：**加速镜像（失败退回 GitHub）**（依次尝试镜像加速并支持通过 `WEFTLEAF_UPDATE_MIRROR_URL` 指定自定义镜像前缀，失败或校验不通过自动退回 GitHub 官方源）
   - `AppVersion` SemVer 2.0.0 版本解析与严格比较（支持 `v` 前缀、预发布标签与构建元数据）、相对检查时间格式化（如 `上次检查：44 分钟前` / `刚刚` / `尚未检查`）与下载体积格式化。
2. **后台更新引擎与 Windows 安全替换（`crates/weftleaf-desktop/src/updater.rs`）**：
   - 启动延迟 5 秒后按 `AutoUpdateMode` 执行后台检查，每 6 小时周期复查；选择 `关闭：仅在我要求时检查` 时绝不触发自动网络检查。
   - 查询 `https://api.github.com/repos/Ariember/Weftleaf/releases/latest`（支持通过 `WEFTLEAF_UPDATE_API_URL` 覆盖用于测试或内网部署），正确匹配 `.github/workflows/ci.yml` 产出的 `Weftleaf-windows-x64.zip` 资产及 `digest`（`sha256:...`），并妥善区分 404（尚未发布正式版）、403（速率限制）与网络错误。
   - 流式下载到 `<profile_dir>/updates/staging/*.zip.part`（256 MiB 体积上限），同步计算 SHA-256、校验 ZIP 魔数（`PK\x03\x04`）、支持随时取消并清理 `.part`，校验通过后原子移动至 `<profile_dir>/updates/staged/`；启动时自动核对已暂存包并在新版本已安装后自动清理。
   - Windows 安装交接：在关闭窗口前先校验当前安装目录可写（不可写如只读目录时诚实报错并保留安装包位置入口，不强行退出），先完成当前脏笔记实时落盘再以无窗口分离进程启动 `<profile_dir>/updates/apply-update.ps1`，等待主进程与同目录 `weftleafd.exe` 退出后备份 `.update-old` 并替换 `weftleaf.exe` / `weftleafd.exe` / `weftleaf-cli.exe`，任何步骤失败自动回滚备份，按模式决定是否重启新版本。
3. **设置面板 UI 与全局入口（`settings_panel.rs` / `views.rs` / `overlays.rs`）**：
   - 在 **设置 → 关于** 的「应用」卡片下方新增「**更新**」卡片，包含：
     - 状态行：动态展示 `已是最新版本` / `发现新版本 vX.Y.Z` / `正在下载（XX%）`（含进度条与线路/字节读数）/ `新版本已就绪` / 错误原因、相对上次检查时间，以及「**更新内容**」「**检查更新** / **下载更新** / **取消下载** / **立即重启安装**」按钮；
     - 「**自动更新**」下拉选择器（`gpui-component` 原生 `Select`，4 个选项完整匹配参考图）；
     - 「**下载来源**」下拉选择器（3 个选项，自动防裁切浮层）。
   - 点击「**更新内容**」进入设置内「关于 / 更新内容」子视图，通过 `weftleaf-markdown` 原生渲染 GitHub Release Markdown 说明并提供「在 GitHub 查看发行页」与快捷操作按钮。
   - 命令面板（`Ctrl+Shift+P`）新增「**检查软件更新**」；有可用/就绪更新时在左下角设置齿轮与「关于」导航项显示小圆点，并在底部状态栏展示紧凑可点击更新徽标。

## 关键文件变化

- `crates/weftleaf-core/src/update.rs`、`config.rs`、`lib.rs`：新增更新策略枚举、下载来源枚举、SemVer 解析/比较、相对时间格式化与 `UserConfig` 持久化字段及单测。
- `crates/weftleaf-storage/src/config_store.rs`：登记 3 个更新配置键至 `KNOWN_CONFIG_KEYS` 并扩展全字段零未知键往返测试。
- `crates/weftleaf-desktop/Cargo.toml`、`Cargo.lock`：`weftleaf-desktop` 引用工作区已有 `serde` / `serde_json`（零新增第三方 crate）。
- `crates/weftleaf-desktop/src/updater.rs`：新增 WinHTTP 更新检查/流式下载/SHA-256/暂存校验/Windows 替换脚本与 `WeftleafApp` 调度方法及单测。
- `crates/weftleaf-desktop/src/settings_panel.rs`、`views.rs`、`overlays.rs`、`view_models.rs`、`service_client.rs`、`main.rs`：接入设置「更新」卡片、`Select` 下拉选择、更新内容 Markdown 子视图、退出自动安装钩子、命令面板与状态栏提醒。

## 实际执行的命令及结果

| 命令 | 结果 | 摘要 |
| --- | --- | --- |
| `cargo fmt --all -- --check` | 通过 | 全仓格式零差异 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过 | 全工作区含测试目标零 warning / 零 error |
| `cargo build --workspace --locked` | 通过 | 全工作区 7 个 crate 与全部二进制 `--locked` 构建通过 |
| `cargo test --workspace --locked` | 通过 | **172/172 执行用例通过**（另有 1 项需联网远程图片测试与 1 项 markdown 文档测试 ignored）：`weftleaf-core` 29（新增 3 项更新单测与配置收敛扩展）、`weftleaf-daemon` `s0_s1_integration` 7 + `s2_integration` 8、`weftleaf-desktop` 67（新增 5 项 SHA-256/Release JSON/下载线路回退/暂存清理/下拉选项单测）、`weftleaf-markdown` 32、`weftleaf-protocol` 6、`weftleaf-storage` 23 |
| `cargo tree -p weftleaf-cli --locked --depth 1` | 通过 | 仅依赖 `clap` / `serde_json` / `tokio` / `weftleaf-core` / `weftleaf-protocol`，零 GPUI/SQLite 依赖 |
| `cargo tree -p weftleaf-core --locked --depth 1` | 通过 | 仅依赖 `blake3` / `serde` / `thiserror` / `uuid`，零 GPUI/SQLite/WinHTTP 依赖 |
| `cargo tree -p weftleaf-markdown --locked --depth 1` | 通过 | 仅依赖 `gpui-kit` 与 `pulldown-cmark` |

## Windows 真机验证状态

| 验证项 | 状态 | 说明 |
| --- | --- | --- |
| 独立临时 profile 下 `target\debug\weftleaf.exe --profile-dir <tmp> --settings` 启动冒烟 | **已验证** | DirectWrite 与 Direct3D 11.1（NVIDIA GeForce RTX 4080 Laptop GPU）初始化成功，正常拉起 `weftleafd` 且运行 3 秒无 panic、无错误配置告警 |
| 「设置 → 关于 → 更新」卡片与下拉菜单（4 档自动更新 / 3 档下载来源）视觉布局及点击交互 | **未验证** | 当前执行环境为非交互桌面站（`unable to get cursor position: 0x80070005`），无法完成真实键鼠点击与截图验收，待真机交互复核 |
| 真实联网拉取 GitHub Releases、镜像回退下载、退出/重启自动替换可执行文件端到端流程 | **未验证** | 逻辑与脚本已实现且 JSON 解析/SHA-256/路由策略/暂存生命周期通过单测，真实 GitHub 发布标签下载与进程退出替换待首个正式 Release 或本地测试服务真机验证 |
| 100% / 150% / 200% 多档 DPI 缩放与中文 IME 组合输入交互 | **未验证** | 本轮未在交互桌面执行多档 DPI 缩放与 IME 人工验收 |

## 已知限制

- 自动替换可执行文件依赖对当前安装目录的写权限；若程序被手动部署在只读目录（例如未提权的 `Program Files`），更新器会提前校验失败并给出明确提示及「打开安装包位置」入口，不会静默失败或损坏原程序。
- 尚未对发布包执行 Authenticode 数字签名校验（当前校验基于官方 GitHub Releases API 返回的 SHA-256 摘要与 PE 可执行头检查）；后续引入代码签名证书后可在安装前追加签名校验。

## 安装包模式迁移更新（2026-12-05）

配合 `.github/workflows/ci.yml` 切换为仅发布 Inno Setup 6 安装包 `Weftleaf-windows-x64-setup.exe`（移除 `.zip`），本轮同步改造 `crates/weftleaf-desktop/src/updater.rs` 与 `settings_panel.rs`：

- **资产选择与文件校验**：`DEFAULT_WINDOWS_ASSET_NAME` 更新为 `Weftleaf-windows-x64-setup.exe`（回退按 `windows` + `x64` `.exe` 匹配）；下载暂存为 `<profile_dir>/updates/staging/Weftleaf-<ver>-setup.exe.part`，校验 Windows PE 头部（`MZ` + `e_lfanew` + `PE\0\0`）与官方 SHA-256 摘要后原子晋升至 `<profile_dir>/updates/staged/`；`StagedUpdate.installer_path` 保留 `#[serde(alias = "zip_path")]`，启动时若检测到旧版 `.zip` 暂存记录则自动清理。
- **静默升级与权限处理**：退出/重启安装时分离启动 `apply-update.ps1`，等待主进程退出并结束同目录 `weftleafd.exe` 后调用 Inno Setup 静默升级参数 `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /CLOSEAPPLICATIONS /DIR="..." /LOG="..."`；若检测到当前安装目录不可写（例如 `Program Files`），自动追加 `/ALLUSERS` 由 Inno Setup 触发标准 UAC 提权，不再硬报错阻断更新。安装失败时保留安装包与 `inno-install.log` 供排障，成功后按模式自动清理并重启新版 `weftleaf.exe`。
- **验证状态**：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo test -p weftleaf-desktop --locked`（83/83 通过，新增 `pe_magic_validation_accepts_pe_and_rejects_zip_or_html` 与旧版 `.zip` 暂存清理断言）与 `apply-update.ps1` AST 语法解析全部通过；真实 Inno Setup `.exe` 安装包下载与静默覆盖升级闭环待首个安装包 Release 发布后在 Windows 真机验证。
