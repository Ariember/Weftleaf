# Weftleaf · 笺织

> Windows 优先的本地 Markdown 笔记与 AI 上下文工作台（当前已完成 **S0 + S1 + S2**，具备完整本地 Markdown 知识库、派生 FTS5/中文检索、只读原生预览、wikilink 歧义解析与反链能力）。

Weftleaf（笺织）以本地 `.md` 文件为唯一编辑事实，采用 **Rust + GPUI Kit（默认 `gpui-pre` 后端）** 绘制原生桌面界面，通过**单实例后台服务（`weftleafd`）+ Windows Named Pipe IPC** 协调所有文件读写、持久状态、派生索引与文件监视。

完整产品与架构规格见 [docs/WEFTLEAF_SPEC.md](docs/WEFTLEAF_SPEC.md)。

## 当前已实现能力（S0 + S1 + S2）

- **三进程架构**：
  - `weftleaf`（桌面端，GPUI Kit 默认后端，DirectX 11，零 WebView）
  - `weftleafd`（单实例后台服务，OS Mutex 单实例 + 当前用户 SDDL 保护 Named Pipe + 有界后台索引与 watcher 调度 + 默认 60 秒空闲自动退出）
  - `weftleaf-cli`（轻量命令行入口，不链接 GPUI / SQLite / `pulldown-cmark` / `notify` / daemon）
- **可靠 Markdown 编辑闭环（S1）**：
  - 打开本地目录、浏览文件树、创建与安全保存 Markdown（`Ctrl+N` / `Ctrl+S` / `Ctrl+F` / 撤销重做）
  - 原文保留：无修改不重写字节；保留 UTF-8 BOM、LF/CRLF、YAML frontmatter 及未知扩展语法
  - 混合换行默认只读保护，提供显式转 LF/CRLF 按钮，禁止静默转换
  - 统一安全写入路径：BLAKE3 `SourceRevision` 校验、`state.sqlite` `operation_journal`、同目录临时文件 flush/sync、Windows `ReplaceFileW` 安全替换与提交窗口竞争检测（`CommittedWithConflict`）
  - 外部修改/删除检测、IME 感知防抖恢复草稿（组合输入期间不落盘半成品）与 `config.toml` 配置持久化（未知键显式提示）
- **可用的本地笔记库（S2）**：
  - **独立派生索引（`profile/index.sqlite`）**：SQLite FTS5 + 1 写入 / 2 只读连接池，与持久状态库 `profile/state.sqlite` 严格分离，重建或删除派生索引绝不丢失持久状态与恢复记录
  - **增量扫描与 `notify 9.0.0` watcher**：去重防抖与目录级协调修复，删除/重命名后搜索结果与反链自动收敛；后台 2 并发有界调度不阻塞交互读写
  - **无词典中文与代码符号检索**：支持单字/双字中文短词、`snake_case`/`camelCase`/`PascalCase`、`C++` 等符号，查询安全转义，原文位置高亮映射，BLAKE3 绑定分页 cursor（防跨库越权与过期复用）
  - **原生只读 Markdown 预览与来源定位**：基于 `pulldown-cmark`（`into_offset_iter`）+ 扩展识别层在 GPUI 中原生绘制，默认不自动加载远程图片、不执行原始 HTML，本地图片经 daemon 授权加载并受 16 MiB 缓存上限控制；点击旧搜索/反链结果先核对磁盘 revision 并对过期来源给出重定位提示
  - **关联与导航**：`[[wikilink]]` / `[[note#heading|alias]]` / `![[attachment]]` / 普通相对内链解析（多同名候选显式弹窗选择，绝不随机猜测；缺失目标支持一键新建）、反向链接面板、实时标题大纲、标签侧栏、快速打开（`Ctrl+P`）、全库搜索（`Ctrl+Shift+F`）、命令面板（`Ctrl+Shift+P`）、侧栏切换（`Ctrl+B`）与历史导航（`Alt+Left` / `Alt+Right`）

> **尚未实现（后续阶段）**：S3 项目绑定与开发规则选择 / AI 项目记忆工作流 / 本地版本文档包、S4 官方 `rmcp` MCP stdio 桥、S5 多标签页与便携打包。这些入口在当前版本中未伪装或提供假数据。

## 环境要求（Windows x64 MSVC）

- Windows 11 x64（已验证环境；Windows 10 待另行验证）
- Rust 工具链：仓库已通过 [rust-toolchain.toml](rust-toolchain.toml) 固定为 `1.100.1-x86_64-pc-windows-msvc`
- Visual Studio 2022 C++ 桌面开发组件、Windows SDK 与 CMake

## 构建与运行

请先构建完整 workspace，确保相邻的 `weftleafd.exe` 与 `weftleaf-cli.exe` 一同生成：

```powershell
cargo build --workspace --locked

$WeftleafDevProfile = Join-Path $env:TEMP "weftleaf-dev-profile"
$WeftleafDemoVault  = Join-Path (Get-Location) "fixtures\demo-vault"

# 1. 查询后台状态与诊断信息
.\target\debug\weftleaf-cli.exe --profile-dir "$WeftleafDevProfile" status --json
.\target\debug\weftleaf-cli.exe --profile-dir "$WeftleafDevProfile" diagnostics --json

# 2. 仅重建指定笔记库的派生索引（支持 Vault UUID 或目录路径）并检索
.\target\debug\weftleaf-cli.exe --profile-dir "$WeftleafDevProfile" index rebuild --vault "$WeftleafDemoVault" --json
.\target\debug\weftleaf-cli.exe --profile-dir "$WeftleafDevProfile" search --vault "$WeftleafDemoVault" "索引" --json

# 3. 启动桌面端并打开公开示例库（支持 --file / --mode / --theme / --inspector）
.\target\debug\weftleaf.exe --profile-dir "$WeftleafDevProfile" --vault "$WeftleafDemoVault" --file "S2-本地知识库演示.md" --mode split
```

### UI 开发自动编译重载（`cargo watch`）

使用 `cargo-watch` 监听桌面端源码改动并自动重编译重启前端（`weftleafd` 独立常驻后台，重连耗时 < 0.5 秒；配合 `--file` / `--mode` / `--theme` / `--inspector` 可直接恢复到指定笔记和视图模式）：

```powershell
# 首次安装 cargo-watch，并预编译一次 debug 后台服务
cargo install cargo-watch --locked
cargo build -p weftleaf-daemon --locked

# 若修改或拉取了 core/storage/protocol/daemon 代码，请先结束旧的 weftleafd.exe 并重新构建 daemon：
# Stop-Process -Name weftleafd -ErrorAction SilentlyContinue; cargo build -p weftleaf-daemon --locked

# 监听桌面端源码，保存 .rs 后自动增量重编译并重启窗口（默认打开 S2 演示文档分栏模式）
cargo watch -w crates/weftleaf-desktop/src -x "run -p weftleaf-desktop --locked -- --profile-dir $env:TEMP\weftleaf-ui-dev --vault fixtures\demo-vault --file S2-本地知识库演示.md --mode split --inspector"
```

## 验证与基准脚本

每次推送分支或标签，GitHub Actions 都会在 Windows x64 上运行格式检查、Clippy 和工作区测试。推送任意标签后，检查通过才会构建 Release 并将 `Weftleaf-windows-x64.zip` 附到同名 GitHub Release。解压到同一目录后运行 `weftleaf.exe`。

```powershell
cargo fmt --all -- --check
cargo check --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --workspace --release --locked
```

可复现 Release 基准脚本：

```powershell
# S0+S1 轻量基线（fixtures/demo-vault）
.\scripts\measure-baseline.ps1

# S2 固定 seed V1 (2,000 篇) / V2 (10,000 篇) 索引、检索 P50/P95 与多进程资源实测
.\scripts\bench-s2.ps1 -OutJson docs\verification\s2-benchmark.json
```

## 工程文档索引

- 完整规格：[docs/WEFTLEAF_SPEC.md](docs/WEFTLEAF_SPEC.md)
- 落地架构：[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- 依赖基线：[docs/DEPENDENCY_BASELINE.md](docs/DEPENDENCY_BASELINE.md)
- 实施状态：[docs/IMPLEMENTATION_STATUS.md](docs/IMPLEMENTATION_STATUS.md)
- 验证报告：[docs/verification/s0-s1-verification.md](docs/verification/s0-s1-verification.md)、[docs/verification/s2-verification.md](docs/verification/s2-verification.md)
- 架构决策：[docs/adr/](docs/adr/)
