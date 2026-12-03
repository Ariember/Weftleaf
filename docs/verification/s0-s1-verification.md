# Weftleaf S0 + S1 验证报告

## 本轮范围

仅实施并验证 [WEFTLEAF_SPEC.md](../WEFTLEAF_SPEC.md) 定义的 **S0（技术基线与最小运行架构）+ S1（初始工程与真实文件编辑闭环）**，停在 S1 边界。S2–S6（派生索引、全文检索、原生预览、规则、记忆、文档包、MCP）未提前实现，也未伪造占位返回。

## 已实现的真实行为

1. **三进程单实例架构**：
   - `weftleafd`（后台）：Win32 `CreateMutexW` 按当前用户 SID + 规范化 `profile_dir` 保证单实例；Named Pipe 启用当前用户 SDDL 保护与 `reject_remote_clients(true)`；无客户端且无待收尾写操作时默认 60 秒空闲退出。
   - `weftleaf-protocol`：4 字节小端长度前缀 UTF-8 JSON 帧（最大 16 MiB，先验长度再分配）、主版本握手、`ensure_daemon` 跨进程启动互斥锁（保持 Win32 Mutex 同线程加解锁）与 `CreateProcessW(bInheritHandles = FALSE)` 句柄隔离。
   - `weftleaf-cli`：`status [--json]` 与 `diagnostics [--json] [--no-start]`，零 GPUI/SQLite/daemon 依赖。
2. **安全存储与持久状态（`weftleaf-storage`）**：
   - `profile/state.sqlite`（`rusqlite 0.43.0` bundled SQLite，`foreign_keys = ON`、`WAL`、`synchronous = FULL`、`busy_timeout = 5000`），schema v1 包含 `vaults`、`source_identity`、`operation_journal`、`recovery_records`。
   - 启动时自动协调中断的 `in_progress` 操作日志并上报诊断警告，绝不盲目回滚覆盖更新的磁盘文件。
   - 完整 8 步安全保存路径：BLAKE3 `SourceRevision`、`operation_id` 幂等、按 `SourceId` 串行、同目录临时文件 `sync_all()`、提交前复核、Windows `ReplaceFileW(..., flags = 0)` 同卷替换备份、提交窗口竞争检测（返回 `CommittedWithConflict` 并保留外部版本备份至 `.weftleaf/recovery/`）。
   - UTF-8 严格校验（拒绝非法 UTF-8 有损覆写）、UTF-8 BOM / LF / CRLF 原样保留、无修改不重写字节、混合换行默认只读保护（仅允许显式转换保存）、超过 2 MiB / 20,000 字符长行降级提示（超过 10 MiB 拒绝）。
   - Windows 路径安全：拒绝 `..`、盘符、UNC、设备路径、ADS（`:`）、保留设备名、末尾空格/点以及越界 symlink / NTFS junction。
   - `profile/config.toml` 安全读写与未知配置键显式提示。
3. **GPUI 桌面工作台（`weftleaf-desktop`）**：
   - 使用锁定 `gpui-kit = "=0.12.0"` 默认 `gpui-pre 0.3.15` 后端，Windows Direct3D 11.1 真机渲染。
   - 集中式浅色/深色/跟随系统主题 token，3 区域布局（顶栏、可折叠侧栏文件树、源码编辑器与底部状态栏）。
   - 打开目录（`--vault` 或原生文件夹选择器）、浏览子目录、新建笔记（`Ctrl+N`）、源码编辑、显式保存（`Ctrl+S`）、页内查找（`Ctrl+F`）、撤销/重做、未保存切换拦截、冲突解决横幅（另存副本 / 显式重新载入）、混合换行显式解锁转换、外部修改/删除检测、基于 `EditorState::is_composing()` 门控的 1500ms 防抖恢复草稿、配置与窗口尺寸持久化。

## 关键文件与架构变化

- Workspace 与工具链：[Cargo.toml](../../Cargo.toml)、[Cargo.lock](../../Cargo.lock)、[rust-toolchain.toml](../../rust-toolchain.toml)（固定 `1.100.1`）
- 领域与存储接口：[crates/weftleaf-core/src/](../../crates/weftleaf-core/src/)
- 本地存储与文件安全：[crates/weftleaf-storage/src/](../../crates/weftleaf-storage/src/)
- 内部 IPC 协议与 Win32 封装：[crates/weftleaf-protocol/src/](../../crates/weftleaf-protocol/src/)
- 单实例后台与跨进程测试：[crates/weftleaf-daemon/src/main.rs](../../crates/weftleaf-daemon/src/main.rs)、[crates/weftleaf-daemon/tests/s0_s1_integration.rs](../../crates/weftleaf-daemon/tests/s0_s1_integration.rs)
- 轻量 CLI：[crates/weftleaf-cli/src/main.rs](../../crates/weftleaf-cli/src/main.rs)
- GPUI 桌面端：[crates/weftleaf-desktop/src/](../../crates/weftleaf-desktop/src/)
- 示例库与测量脚本：[fixtures/demo-vault/](../../fixtures/demo-vault/)、[scripts/measure-baseline.ps1](../../scripts/measure-baseline.ps1)

## 实际执行的命令及结果

| 命令 | 结果 | 摘要 |
| --- | --- | --- |
| `cargo fmt --all -- --check` | 通过 | 零格式差异 |
| `cargo check --workspace --locked` | 通过 | 6 个 crate 全部通过，零警告 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过 | 零 warning / 零 error |
| `cargo test --workspace --locked` | 通过 | **27/27 通过**：`weftleaf-core` 6 项、`weftleaf-protocol` 4 项、`weftleaf-storage` 11 项、`weftleaf-daemon` 跨进程集成测试 6 项 |
| `cargo build --workspace --release --locked` | 通过 | 全部 3 个 Release 二进制链接完成（4m 47s） |
| `cargo tree -p weftleaf-cli -e features --locked` | 通过 | 确认不含 `gpui` / `gpui-kit` / `rusqlite` / `weftleaf-daemon` / `weftleaf-storage` |
| `pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\measure-baseline.ps1 -OutJson docs\verification\s0-s1-baseline.json` | 通过 | 真实 Release 启动、双进程联调、资源采样与 `WM_CLOSE` 干净关闭全部通过 |

### 通过的 27 项自动化测试清单

- **weftleaf-core（6 项）**：BLAKE3 revision 格式校验；BOM+CRLF 字节级往返保留；无末尾换行 LF 保留；混合换行默认只读与拒绝静默改写；非法 UTF-8 拒绝有损解码；超长行降级检测。
- **weftleaf-protocol（4 项）**：IPC 长度前缀帧往返；超长帧在分配前拒绝；不同 profile 隔离端点；Windows 路径大小写变体归并至同一端点。
- **weftleaf-storage（11 项）**：危险 Windows 路径拒绝（`..`/盘符/UNC/ADS/保留设备名/末尾空格与点/内部目录）；中文与空格嵌套路径接受；同前缀兄弟目录防误判；TOML 未知键上报；无修改及局部编辑保留 BOM/CRLF/frontmatter/wikilink；外部修改冲突保留原文件与恢复副本；提交窗口注入外部写入返回 `CommittedWithConflict` 并保留外部备份；`create_document` 永不覆盖既有文件且按 `operation_id` 幂等；只读文件写入失败保留原文；恢复草稿持久化并在正常保存后仅清理草稿；崩溃中断 `operation_journal` 启动协调且不回滚覆盖更新磁盘文件。
- **weftleaf-daemon 跨进程 Windows 集成测试（6 项）**：3 路并发客户端共享同一 `weftleafd` 且重复启动直接退出；协议主版本不匹配返回 `ProtocolMismatch`；端到端中文创建/双客户端并发冲突/外部修改与删除检测；真实 Windows NTFS junction（`mklink /J`）越界目录屏蔽与 `PermissionDenied` 阻断；多客户端生命周期与最后客户端断开后空闲自动退出；未知 `config.toml` 键与 `state_db_schema_version = 1` 经 `diagnostics` 上报。

## Windows 真机验证状态

| 验证项 | 状态 | 说明 |
| --- | --- | --- |
| Windows 11 Direct3D 11.1 真实 GPUI 窗口启动、标题与 `WM_CLOSE` 退出 | **已验证** | 实测 GPU：`NVIDIA GeForce RTX 4080 Laptop GPU`（D3D 11.1），UI 字体：`Microsoft YaHei UI`，`gui_clean_exit = true` |
| Windows Named Pipe + SDDL + 单实例互斥量 + 句柄无继承拉起 | **已验证** | 跨进程实测 CLI/GUI 并发连接无 stdout 挂起，重复实例自动退出 |
| Windows `ReplaceFileW` 安全替换与 NTFS Junction 越界阻断 | **已验证** | 自动化测试直接调用真机 NTFS 与 Win32 API 通过 |
| 中文拼音输入法（候选窗跟随、选词、退格、Esc、组合期间切换焦点/保存） | **未验证** | 需人工在真机前台窗口交互操作验收（自动化脚本不可冒充） |
| 100% / 150% / 200% 多档显示缩放清晰度与弹窗对齐 | **未验证** | 当前机器为 2560×1440 / 120 DPI（125%），多档缩放需人工真机切换核对 |
| 外部编辑器并发保存/删除/占用时的完整人工视觉交互流程 | **未验证** | 后端与 IPC 语义已自动化验证，界面横幅交互需人工真机复核 |
| 屏幕阅读器（如 Narrator / NVDA）打开/编辑/保存基本路径 | **未验证** | 需人工在真机开启屏幕阅读器验证 |

## 性能数据及测量条件

> 以下为 **S0+S1 阶段 `fixtures/demo-vault`（4 篇样本笔记，无 S2 索引、无 MCP 桥）单次 Release 实测观察基线**，并非规格第 19.3 节 V1（2,000 篇）/ V2（10,000 篇）多样本 P95 基准。原始 JSON 见 [s0-s1-baseline.json](s0-s1-baseline.json)。

- **机器与系统**：Windows 11 专业版 `10.0.26200`、Intel Core i9-14900HX（24C/32T）、31.6 GiB RAM、NVIDIA GeForce RTX 4080 Laptop GPU（驱动 `32.0.16.2140`）、2560×1440 @ 120 DPI（125%）。
- **构建条件**：`cargo build --workspace --release --locked`（Rust `1.100.1-x86_64-pc-windows-msvc`），无调试器。
- **可执行文件体积（Release）**：`weftleaf.exe` `27.35 MiB`、`weftleafd.exe` `5.55 MiB`、`weftleaf-cli.exe` `2.06 MiB`。

| 观测指标 | 实测数值 | 口径说明 |
| --- | --- | --- |
| 首次启动至可见主窗口耗时 | `1,476 ms` | 单次冷/首次样本，含自动拉起全新 `weftleafd`、建库 `state.sqlite` 及打开 `fixtures/demo-vault` |
| `weftleaf.exe` 稳态内存 | Private `77.56 MiB` / Working Set `88.33 MiB` | 单窗口 + `demo-vault` 活动编辑页，稳态 4 秒后采集 |
| `weftleafd.exe` 稳态内存 | Private `1.95 MiB` / Working Set `14.18 MiB` | 含 `state.sqlite` (WAL) 与 2 个活跃连接 |
| 双进程合计 Private Bytes | `79.52 MiB` | `weftleaf.exe` + `weftleafd.exe`（不含未实现的 MCP 桥） |
| 桌面端 GPU 显存 | Dedicated `37.71 MiB` / Shared `2.22 MiB` | 通过 Windows `\GPU Process Memory(*)` 性能计数器采集，与 CPU 内存分列报告 |
| 5 秒空闲 CPU 时间 | 桌面端 `78.1 ms` / 后台 `0.0 ms` | 含 S1 每 3 秒 1 次的前台窗口外部修改轻量检查，后续 S2 接入 `notify` 后可进一步降低前台轮询开销 |
| 关闭 GUI 后仅后台稳态内存 | Private `1.95 MiB` / Working Set `14.18 MiB` | GUI `WM_CLOSE` 退出后后台保持存活并准备按 60 秒空闲策略退出 |

## 未验证项、失败项与原因

- **失败项**：无（全部 27 项自动化测试、格式检查、Clippy `-D warnings` 与 Release 构建均通过）。
- **未验证项**：
  1. Windows 人工交互验收（中文 IME 选词/候选窗、多档 DPI 缩放、屏幕阅读器、手工外部编辑交互）—— 当前处于无人工交互键鼠会话，按规范明确标注未验证。
  2. V1/V2/V3 大数据集（2,000 / 10,000 篇、2 MiB 文档）多样本 P50/P95 基准 —— 属于 S2/S5 阶段范围。
  3. Windows 10 兼容性 —— 本机为 Windows 11 26200，未在 Windows 10 实测。

## 已知限制

1. **工具链版本**：`gpui-kit = "=0.12.0"` 配套的 `gpui-pre-macros 0.3.15` 使用了 `str::trim_prefix`，要求 Rust `1.100.0+`（已固定 `1.100.1`），无法在 `1.95.0`–`1.99.0` 编译。
2. **外部变化检测方式**：S1 尚未接入 `notify` watcher（规划在 S2），目前采用窗口激活事件 + 活动窗口下每 3 秒轻量检查当前打开文件的 `check_document_state`；S2 接入增量 watcher 后可替换轮询。
3. **单窗口 / 单活动编辑页**：符合规格第 2.1 节首轮边界；多标签页/多窗口留待 S5。
4. **混合换行文件**：默认只读保护并支持显式一键转换为 LF 或 CRLF 后保存，尚不支持逐行保留原始混合换行并混写局部变更。
5. **非 Windows 平台**：`weftleaf-core` 与 `weftleaf-storage` 保持可移植，但 IPC 传输目前仅实现 Windows Named Pipe，非 Windows 返回 `UnsupportedPlatform`。
6. **受限 Job Object 环境**：当父进程处于禁止 `JOB_OBJECT_LIMIT_BREAKAWAY_OK` 的 Windows Job Object（如某些 CI / 沙箱终端）时，`CreateProcessW` 会自动回退为不带 breakaway 标志拉起 `weftleafd`（同时保持 `bInheritHandles = FALSE`），此时若父 Job Object 强制配置了 `KILL_ON_JOB_CLOSE`，父 Job 销毁可能一并结束子进程；正常 Windows 桌面会话不受该限制。

## 下一阶段入口（S2）

1. 先由人工在真机完成 S0/S1 交互清单（中文 IME 组合/候选窗、100%/150%/200% DPI、屏幕阅读器与外部编辑冲突体验），确认无输入法阻塞。
2. S2 从独立派生索引库 `profile/index.sqlite` 起步：验证 bundled SQLite **FTS5** 建表/查询/删除/重建、接入 `notify 9.0.0` + 启动扫描协调器、中文单字+双字与代码符号词法检索、快速打开（`Ctrl+P`）、全库搜索（`Ctrl+Shift+F`）、大纲、基础原生只读预览（`pulldown-cmark` 源位置映射）、`[[wikilink]]` 与反链，以及 `weftleaf-cli index rebuild`（验证重建索引绝不丢失 `state.sqlite` 与恢复记录）。
