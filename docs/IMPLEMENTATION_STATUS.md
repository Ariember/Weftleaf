# Weftleaf 实施状态追踪

> 状态口径遵循 [WEFTLEAF_SPEC.md](WEFTLEAF_SPEC.md) 第 24.3 节：`未开始` / `进行中` / `已实现待验证` / `已验证` / `阻塞` / `暂缓`。  
> 最后更新：2026-12-06

## 阶段总览

| 阶段 | 状态 | 摘要与证据 |
| --- | --- | --- |
| **S0：技术基线与最小运行架构** | 已验证（人工交互项待复核） | Rust `1.100.1-x86_64-pc-windows-msvc` + `gpui-kit = "=0.12.0"` 默认 `gpui-pre` 后端、单实例 `weftleafd` + Windows Named Pipe（SDDL/OS Mutex/无句柄继承/空闲退出）、CLI 零 GPUI/SQLite 隔离；见 [DEPENDENCY_BASELINE.md](DEPENDENCY_BASELINE.md) |
| **S1：真实文件编辑与安全写入闭环** | 已验证（IME/实时保存手感待复核） | 原文无损保留（UTF-8 BOM / LF / CRLF / 混合换行只读保护）、BLAKE3 `SourceRevision`、`state.sqlite` `operation_journal`、`ReplaceFileW` 安全替换与冲突恢复、NTFS junction 路径越界防护、实时自动保存与会话内撤销栈 |
| **S2：本地知识库与原生桌面工作台** | 已实现待验证（核心检索/索引已验证） | 独立派生索引 `index.sqlite`（FTS5 无词典中文单/双字与代码检索、双库隔离）、`notify 9.0.0` watcher 增量收敛、`[[wikilink]]` 消歧与反链、过期定位校验；详见 [s2-verification.md](verification/s2-verification.md) 与 [s2-benchmark.json](verification/s2-benchmark.json) |
| **S3：双域记忆库、连接鉴权与桌面治理** | 已实现待验证（后端与跨进程已验证） | `VaultKind::Memory` 双域分离与统一记忆目录（`<Documents>/Weftleaf/Memory` 全局/项目分区）、`weftleafd` 连接级 `AuthContext` 鉴权与实时撤权、受控自主写入（幂等/频控/凭据拒写/快照回滚/三阶段恢复）、确定性 L0 规则与 L0/L1/L2 渐进披露 |
| **S4：官方 `rmcp` MCP 桥与 AI 接入闭环** | 已验证（其他外部客户端与桌面 UI 待复核） | `rmcp = "=3.12.1"` stdio 桥（`weftleaf-cli mcp serve`）四核心记忆工具与行为契约、桌面端「设置 → AI 与记忆」、真实 `codex-cli 0.173.0` 三段跨会话闭环与审计验证；详见 [s4-phase2-verification.md](verification/s4-phase2-verification.md) |

## 当前已落地能力明细

### 后端、存储与 CLI

| 模块 | 状态 | 说明 |
| --- | --- | --- |
| 三进程架构与 IPC 能力协商 | 已验证 | `weftleaf` / `weftleafd` / `weftleaf-cli` 边界隔离，`weftleaf-cli` 零 GPUI/SQLite/`pulldown-cmark`/`notify` 依赖；握手能力协商与旧后台兼容保护 |
| 持久状态与派生索引隔离 | 已验证 | `state.sqlite`（`WAL` + `synchronous = FULL`）与 `index.sqlite`（FTS5 1 写 2 读）物理隔离，删除重建索引不丢失配置、记忆治理与恢复记录 |
| 全文检索与性能基线 | 已验证 | V1（2,000 篇）/ V2（10,000 篇）固定 seed Release 基准达标（详见 [s2-verification.md](verification/s2-verification.md) 与 [s2-benchmark.json](verification/s2-benchmark.json)） |
| 双域记忆库与 MCP 桥 | 已验证 | 项目/全局分区隔离、4 档 AI 写入策略、高置信凭据拦截、`rmcp` SDK 跨进程集成与真实 Codex 跨会话闭环通过（详见 [s4-phase2-verification.md](verification/s4-phase2-verification.md)） |
| Windows CI 与 Inno Setup 安装包发布 | 已实现待验证 | GitHub Actions 自动执行格式/Clippy/测试与 `ISCC.exe` 校验，标签推送发布 `Weftleaf-windows-x64-setup.exe`；管理员提权安装与端到端实机升级待复核 |

### 桌面端工作台（`weftleaf-desktop` + `weftleaf-markdown`）

| 模块 | 状态 | 说明 |
| --- | --- | --- |
| 源码编辑、实时自动保存与多标签页 | 已实现待验证 | 实时防抖落盘、IME 组合态门控、32 篇会话撤销栈保留、最多 64 标签页与锁定保护、侧栏/标签页右键菜单 |
| 原生 Markdown / LaTeX / Mermaid / 宽块横滑 | 已实现待验证 | 独立组件库 `weftleaf-markdown`（零 WebView），支持 YAML 属性、Callout、纯 Rust TeX 数学排版、8 类 Mermaid 图表切换、20+ 语言代码高亮、预览就地源码编辑、图片粘贴与远程图片按需加载 |
| 多格式只读预览、关系图谱与无限白板 | 已实现待验证 | 图片/SVG/CSV/JSON/TOML/代码/ZIP 等只读预览、原生力导向关系图谱、JSON Canvas v1.0（`.canvas`）无限白板 |
| 三栏布局、文件树、大纲与自定义快捷键 | 已实现待验证 | 无边框集成顶栏、懒加载文件树（6 档排序/拖拽导入/收藏夹/本地仓库管理）、右侧大纲跳转、73 项可扩展命令与自定义快捷键录制 |
| 设置面板、系统托盘常驻与内置更新器 | 已实现待验证 | 7 分区设置中心（含外观字体/缩放/AI 与记忆/快捷键/关于更新）、关闭主窗口退至 `weftleafd` 托盘常驻、WinHTTP + SHA-256 + PE 校验自动更新 |

## 待人工真机复核项

> 以下项目自动化测试无法替代，需在 Windows 真机前台交互逐项确认：

1. **输入法与可访问性**：中文拼音 IME 候选窗跟随、选词/退格/Esc、组合态期间失焦与防抖保存，以及 Narrator / NVDA 屏幕阅读器基础可达性。
2. **多档 DPI 与视觉交互**：100% / 150% / 200% 多档系统缩放下的无边框顶栏/Snap Layout、多标签页、右键菜单、设置中心、大纲跳转、预览就地编辑、宽块横滑、关系图谱、无限白板与系统托盘菜单。
3. **外部交互与安装升级**：资源管理器 OLE 拖拽导入、剪贴板截图粘贴、外部编辑器并发冲突交互、Inno Setup 全机提权安装/静默升级/卸载闭环。
4. **多 AI 客户端实测**：除 `codex-cli 0.173.0` 外，Claude Code、Cursor 等其他外部 MCP 客户端尚未实机验证。

## 后续阶段

| 阶段 | 状态 | 说明 |
| --- | --- | --- |
| **S4.5**：本地版本文档包（`docpack` / `search_docs`） | 暂缓 | 拆至 S4 闭环后独立设计与实施 |
| **S5**：日常质量打磨、多宿主实测、完整性能基准（V1–V4）与便携发布验证 | 未开始 | S4 已完成，可按需启动 S4.5 或 S5 |
| **S6**：按需扩展（Live Preview / 语义检索 / 同步等） | 暂缓 | 需独立需求与 ADR 评估 |
