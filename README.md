# Weftleaf · 笺织

> Windows 优先的本地 Markdown 笔记与 AI 上下文工作台（当前已完成 **S0 + S1** 初始工程骨架）。

Weftleaf（笺织）以本地 `.md` 文件为唯一编辑事实，采用 **Rust + GPUI Kit（默认 `gpui-pre` 后端）** 绘制原生桌面界面，通过**单实例后台服务（`weftleafd`）+ Windows Named Pipe IPC** 协调所有文件读写、持久状态和恢复能力。

完整产品与架构规格见 [docs/WEFTLEAF_SPEC.md](docs/WEFTLEAF_SPEC.md)。

## 当前已实现能力（S0 + S1）

- **三进程架构**：
  - `weftleaf`（桌面端，GPUI Kit 默认后端，DirectX 11）
  - `weftleafd`（单实例后台服务，OS Mutex 单实例 + 当前用户 SDDL 保护 Named Pipe + 默认 60 秒空闲自动退出）
  - `weftleaf-cli`（轻量命令行入口，不链接 GPUI / SQLite / daemon）
- **可靠 Markdown 编辑闭环**：
  - 打开本地目录、浏览文件树、打开与创建 Markdown 文件（`Ctrl+N` / `Ctrl+S` / `Ctrl+F` / 撤销重做）
  - 原文保留：无修改不重写字节；保留 UTF-8 BOM、LF/CRLF、frontmatter 及未知扩展语法
  - 混合换行（LF/CRLF 混合）默认只读保护，提供显式转 LF/CRLF 按钮，禁止静默转换
  - 统一安全写入路径：BLAKE3 `SourceRevision` 校验、`state.sqlite` `operation_journal`、同目录临时文件 flush/sync、Windows `ReplaceFileW` 安全替换与备份核对
  - 并发与外部变化处理：检测外部修改与删除，保留未保存缓冲区；提交窗口并发竞争返回 `CommittedWithConflict` 并保留外部冲突副本（`.weftleaf/recovery/`）
  - IME 感知防抖恢复草稿（组合输入期间不落盘半成品）与用户配置持久化（`config.toml`，未知键显式提示）

> **尚未实现（后续阶段）**：S2 派生索引（`index.sqlite` / FTS5 / 中文检索 / 原生预览 / wikilink 反链）、S3 项目规则/记忆工作流/本地版本文档包、S4 MCP stdio 桥。这些入口在当前版本中未伪装或提供假数据。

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

# 1. 查询或自动拉起单实例后台
.\target\debug\weftleaf-cli.exe --profile-dir "$WeftleafDevProfile" status --json
.\target\debug\weftleaf-cli.exe --profile-dir "$WeftleafDevProfile" diagnostics --json

# 2. 启动桌面端并打开公开示例库
.\target\debug\weftleaf.exe --profile-dir "$WeftleafDevProfile" --vault "$WeftleafDemoVault"
```

## 验证命令

```powershell
cargo fmt --all -- --check
cargo check --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --workspace --release --locked
```

可复现 Release 基线采集脚本：

```powershell
.\scripts\measure-baseline.ps1
```

## 工程文档索引

- 完整规格：[docs/WEFTLEAF_SPEC.md](docs/WEFTLEAF_SPEC.md)
- 落地架构：[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- 依赖基线：[docs/DEPENDENCY_BASELINE.md](docs/DEPENDENCY_BASELINE.md)
- 实施状态：[docs/IMPLEMENTATION_STATUS.md](docs/IMPLEMENTATION_STATUS.md)
- 验证报告：[docs/verification/s0-s1-verification.md](docs/verification/s0-s1-verification.md)
- 架构决策：[docs/adr/](docs/adr/)
