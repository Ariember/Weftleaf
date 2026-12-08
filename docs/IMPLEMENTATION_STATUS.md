# Weftleaf 实施状态追踪

> 状态口径遵循 [WEFTLEAF_SPEC.md](WEFTLEAF_SPEC.md) 第 24.3 节：`未开始` / `进行中` / `已实现待验证` / `已验证` / `阻塞` / `暂缓`。  
> 最后更新：2026-12-08

2026-12-08 桌面性能复测：5,000 篇笔记的搜索退格回查由 180 ms 降至 83 ms，首次索引就绪由 3.29 s 降至 2.48 s。首窗、正文可见时间、进程资源与小库开销见[桌面启动与搜索复测](verification/desktop-startup-search-performance.md)。

2026-12-08 云同步补充：桌面端通过独立 IPC 通知刷新打开的笔记，Android 前台通过 SSE 接收更新。双端复测见 [桌面端延迟记录](verification/stage2-desktop-sync-verification.md) 和 [移动端联调记录](verification/stage3-mobile-sync-verification.md)。

## 阶段总览

| 阶段 | 状态 | 摘要与证据 |
| --- | --- | --- |
| **S0：技术基线与最小运行架构** | 已验证（人工交互项待复核） | Rust `1.100.1-x86_64-pc-windows-msvc` + `gpui-kit = "=0.12.0"` 默认 `gpui-pre` 后端、单实例 `weftleafd` + Windows Named Pipe（SDDL/OS Mutex/无句柄继承/空闲退出）、CLI 零 GPUI/SQLite 隔离；见 [DEPENDENCY_BASELINE.md](DEPENDENCY_BASELINE.md) |
| **S1：真实文件编辑与安全写入闭环** | 已验证（IME/实时保存手感待复核） | 原文无损保留（UTF-8 BOM / LF / CRLF / 混合换行只读保护）、BLAKE3 `SourceRevision`、`state.sqlite` `operation_journal`、`ReplaceFileW` 安全替换与冲突恢复、NTFS junction 路径越界防护、实时自动保存、重命名/回收站安全删除与会话内撤销栈 |
| **S2：本地知识库与原生桌面工作台** | 已实现待验证（核心检索/索引已验证） | 独立派生索引 `index.sqlite`（FTS5 无词典中文单/双字与代码检索、双库隔离）、`notify 9.0.0` watcher 增量收敛、`[[wikilink]]` 消歧与反链、过期定位校验，以及原生 Markdown/LaTeX/Mermaid/PDF 导出/关系图谱/无限白板/多分屏与新窗口工作台；详见 [s2-verification.md](verification/s2-verification.md) 与 [s2-benchmark.json](verification/s2-benchmark.json) |
| **S3：双域记忆库 v2、连接鉴权与桌面治理** | 已实现待验证（后端与跨进程已验证） | `VaultKind::Memory` 双域分离与统一记忆目录（`<Documents>/Weftleaf/Memory` 全局/项目分区）、`state.sqlite` v4 迁移、客户端级接入与会话级项目自动解析（MCP `roots` / 授权目录 `cwd` / Git worktree）、连接级鉴权与 `policy_epoch` 在线停权、显式保护开关/双向移动保 ID/实体回收站（`.weftleaf/trash/`）与最近变更一键撤销、桌面端记忆条目重命名与移入记忆回收站 |
| **S4：官方 `rmcp` MCP 桥与 AI 接入闭环** | 已验证（其他外部客户端与桌面 UI 待复核） | `rmcp = "=3.12.1"` stdio 桥（`weftleaf-cli mcp serve --client <slug>`）收口为 5 个核心记忆工具（`list_memories` / `read_memory` / `remember` / `update_memory` / `forget_memory`）与读写双侧凭据拦截、极简「设置 → AI 与记忆」（2026-12-08 统一为标准 MCP `stdio` 接入，移除 harness 预设区分并在桌面端直接展示结构化 `transport`/`server_name`/`command`/`args` 与语法高亮 `mcpServers` JSON 配置）、真实 `codex-cli 0.173.0` 跨会话闭环与审计验证；详见 [s4-phase2-verification.md](verification/s4-phase2-verification.md) 与 [desktop-standard-mcp-config-verification.md](verification/desktop-standard-mcp-config-verification.md) |

## 当前已落地能力明细

### 后端、存储、PDF 引擎与 CLI

| 模块 | 状态 | 说明 |
| --- | --- | --- |
| 三进程架构与 IPC 能力协商 | 已验证 | `weftleaf` / `weftleafd` / `weftleaf-cli` 边界隔离，`weftleaf-cli` 零 GPUI/SQLite/`pulldown-cmark`/`notify`/`weftleaf-pdf` 依赖；握手能力协商、安全重命名/移动/合并/删除与本地版本历史（`RenameDocument`/`MoveDocument`/`MergeDocuments`/`DeleteDocument`/`ListDocumentHistory`/`ReadDocumentSnapshot`/`CreateDocumentSnapshot`/`RestoreDocumentSnapshot`）及旧后台兼容保护 |
| 持久状态与派生索引隔离 | 已验证 | `state.sqlite`（`WAL` + `synchronous = FULL`，schema v7，含 4 张云同步持久表与 `document_snapshots` 本地版本历史元数据表）与 `index.sqlite`（FTS5 `ascii` 分词器 + Rust 拉丁变音符折叠，schema v3，1 写 2 读）物理隔离，删除重建索引不丢失配置、同步游标/Outbox、记忆治理、本地版本快照与恢复记录 |
| Stage 0 云同步存储前置改造 | 已实现待验证（Windows 后端与便携逻辑已验证，Android/Linux 真机待复核） | 完成 4 处存储前置改造：① `source_identity` 活跃路径部分唯一索引（v4→v5 迁移）、同名重建分新 `SourceId` 保留墓碑、`rename_source_path` 活跃占用拦截与 `weftleaf-core::path_fold` 跨平台折叠键碰撞检测；② 独立于 FTS 的全量扫描器 `vault_scanner`（覆盖 `.md`/`.canvas`/附件 + `.weftleaf/vault.json` 挂载标记门控）及 `watcher` 含点号目录（如 `assets.v2/`）修复；③ 下行安全落盘入口 `LocalVaultStorage::apply_remote_bytes`（跳过首标题改名、保留原扩展名冲突副本）与有界 TTL 回声抑制表 `RemoteEchoSuppressor`；④ 跨平台 `safe_replace` 模块（Windows `ReplaceFileW` + POSIX 备份/父目录 `fsync`/无覆盖重命名）；详见 [stage0-storage-verification.md](verification/stage0-storage-verification.md) |
| Stage 1 云同步引擎（`weftleaf-sync`）与单容器服务端（`weftleaf-server`） | 已实现待验证（黑盒 Conformance、CLI 演练与 Linux x86_64 Docker 容器实测已验证；GitHub Actions 多架构 `amd64`/`arm64` 远程推送与大规模压测待复核） | 新增 `state.sqlite` v5→v6 同步四表（`sync_bindings`/`sync_objects`/`sync_outbox`/`sync_transfers`）；实现共享同步内核 `crates/weftleaf-sync`（Sync Protocol v1 10 端点 HTTP/SSE 客户端、BOM/换行无损三方合并、改名+改文自动组合、Bootstrap「清单+补拉」、Outbox 暂存、分片断点续传、懒加载 `0 B` 附件与 `Range` 续下）与自托管服务端 `crates/weftleaf-server`（Axum + SQLite `BEGIN IMMEDIATE` D1 语义兼容提交 + Vault 级 ACL + 隔离 CAS `BlobStore` + 两阶段安全 GC + 在线一致 `backup`/`restore` 强制轮换 `vault_epoch` + 配对二维码 CLI）；提供 `packaging/server/` Docker 一键部署包（实测 Linux x86_64 镜像 35.0 MiB、非 root 稳态内存 1.78 MiB / 同步后 3.23 MiB），已升级 `packaging/server/Dockerfile` 支持 `BUILDPLATFORM` 原生交叉编译并新增 `.github/workflows/server-docker.yml` 多架构（`linux/amd64` + `linux/arm64`）容器冒烟验证与 GHCR 自动发布链路；8/8 真实 HTTP 黑盒 Conformance 与故障注入用例全通过；详见 [stage1-sync-server-verification.md](verification/stage1-sync-server-verification.md) 与 [mobile-core-m4-and-server-docker-ci-verification.md](verification/mobile-core-m4-and-server-docker-ci-verification.md) |
| Stage 2 桌面端云同步接入（`weftleafd` / `weftleaf-desktop` / `weftleaf-cli`） | 已实现待验证（双 `weftleafd` 实进程联调、CLI 隔离与远程 Linux Docker 跨网同步已验证；Windows GUI 前台人工交互待复核） | `weftleaf-protocol` 新增 `CAPABILITY_SYNC` 与 9 项 DesktopAdmin 专属同步/恢复预览/空间治理 IPC（硬拒 `AiClient`），设备令牌独立存 `<profile>/sync/tokens/`；`weftleafd` 接入 `sync_worker`（SSE 实时唤醒、默认 120 ms 固定窗口合并上行、SSE 重连追平、桌面窗口 IPC 变更通知、下行回声过滤、拉取后自动 FTS5 扫描、非托盘空闲退出兼容）；`weftleaf-cli` 新增零 SQLite/GPUI 的 `sync` 子命令族；`weftleaf-desktop` 设置中心新增「云同步」专区（配对与隐私说明、状态与暂停/解绑、冲突恢复中心与原扩展名副本预览、严格分离「本机可清缓存」与「库中原件」的附件治理）及状态栏同步胶囊；历史跨网双桌面端实测 768 ms；本次 Windows 回环 20 次保存到对端落盘中位数 184 ms、P95 187 ms；经 SSH 隧道连接远端服务，到对端通知并读出新版本中位数 567 ms、P95 729 ms；2026-12-07 优化云同步面板样式（三步配对引导、指标卡、可复制键值、状态胶囊），真机视觉待复核；配对表单改为「配对 JSON / 配对码」分段切换，JSON 模式使用多行等宽文本框并在粘贴时自动格式化，真机交互待复核；详见 [stage2-desktop-sync-verification.md](verification/stage2-desktop-sync-verification.md) |
| Stage 3 移动端同步内核与 Android M1 联调（`weftleaf-mobile-core` + `WeftLeaf_android`） | 已实现待验证（宿主真实 HTTP 同步闭环、三架构 `.so`/Kotlin 绑定重建、Android 单测与模拟器真实 `weftleaf-server` M1 黄金场景 5/5 已验证；物理 `arm64-v8a` 真机 Doze/IME 待复核） | `weftleaf-mobile-core` 接入 `weftleaf-sync`（`local-storage`）与受限 Tokio 运行时，`engine_info().sync_available` 置为 `true`；修复 `weftleaf-sync` 缓存下载误标 `Materialized` 隐患；设备令牌严格仅驻留内存（由 Android Keystore AES-256-GCM 注入）、默认强制 HTTPS；本地写入/闪念即时 O(1) 入队 `sync_outbox` 并计算真实四态 `SyncBadgeDto`；导出 17 个配对/同步/冲突解决/0 B 懒加载附件与 Range 续下 UniFFI 接口；主仓 4/4 Stage 3 集成测试、8/8 服务端 Conformance 与 `WeftLeaf_android` M1 全通过；详见 [stage3-mobile-sync-verification.md](verification/stage3-mobile-sync-verification.md) |
| 移动端内核 M2–M4 收口（`weftleaf-sync` / `weftleaf-mobile-core` + `WeftLeaf_android`） | 已实现待验证（主仓 Rust 单测/Clippy 与 Android M2–M4 JVM 52/52 + 模拟器真实 JNI 验收全通过；物理中低端 Android 真机 10 万字 IME、硬渲染冷启动 p95、真实多图分享与 10 GiB 超大库压测待复核） | **M2**：修复 `RestoreRecoveryCopy` 覆盖既有文件传当前磁盘 `expected_local_rev`，配合 Android 离线 Share Intent 收件箱、冲突恢复中心与零 WebView 原生 Markdown 预览；**M3**：`weftleaf-sync` 持久化 `Running` 与 `.part` 中断续传字节，`weftleaf-mobile-core` 新增已缓存零流量离线固定、实时取消监听与安全 `unpin_attachment`（拒绝未同步/脏原件、退回 `MetadataOnly` 零远端误删）；**M4**：新增 `vault_archive.rs` 标准流式 UTF-8/ZIP64 导入导出与目录导入（零新增外部 crate 复用 `flate2`，含 Zip Slip/Bomb 防护与 BOM/CRLF 原字节保真）、`memory_view.rs` `VaultKind::Memory` 只读记忆卡视图（写操作强拒 `PermissionDenied`）及主仓 `[profile.release-mobile]`（`opt-level="s"` + thin LTO + `strip="symbols"`，`arm64-v8a` `.so` 12.43→7.02 MiB -43.5%，单 ABI Release APK 8.94 MiB，Android 16 模拟器 10,000 篇大库冷开 p95 10 ms、中文 FTS5 p95 6 ms、同步积压 0 掉帧）；详见 [mobile-core-m4-and-server-docker-ci-verification.md](verification/mobile-core-m4-and-server-docker-ci-verification.md) |
| 桌面端离线闪念收件箱与跨端共享附件治理分析接口 | 已实现待验证（共享存储、双 `weftleafd` 实进程离线闪念+同步、移动端 0 B 懒加载跨端治理与 CLI 隔离已验证；Windows 前台全局热键/IME 手感待复核） | 下沉统一 `weftleaf-core`/`weftleaf-storage` 离线闪念引擎（流式附件 + 无损剪贴板原图 + `OperationId` 幂等重放 + 离线收件箱列表）与跨端附件治理分析器（同时识别 `.md`/`.canvas` 引用、支持 `filter`/`sort`/`limit` 及移动端 0 B 远端懒加载元数据融合）；`weftleaf-mobile-core` 新增 `inspect_attachment_governance` / `clear_evictable_sync_cache` / `list_inbox_notes` UniFFI 接口并已在 Android M3 绑定重建验证；`weftleafd` 新增 `CAPABILITY_INBOX`、托盘菜单与 Windows `RegisterHotKey` 全局热键（默认 `Alt+Shift+N`，支持设置热更新）；`weftleaf-cli` 新增 `inbox capture`/`list` 与过滤版 `sync storage`；`weftleaf-desktop` 新增 `inbox_ui.rs` 离线闪念收件箱弹窗（`Ctrl+Shift+N` / Ribbon / 命令面板 / `--quick-capture`）；详见 [desktop-inbox-and-shared-governance-verification.md](verification/desktop-inbox-and-shared-governance-verification.md) |
| 全文检索与性能基线 | 已验证 | 经有界并行前处理流水线与重建期缓存/合并调优后，V1（2,000 篇）冷建索引降至 **`3.41 s`**、V2（10,000 篇）降至 **`20.32 s`**，V2 热检索 P50/P95 **`22.87 / 47.05 ms`**，全维度反超本机 Obsidian `1.15.1`（详见 [obsidian-comparison.md](verification/obsidian-comparison.md) 与 [s2-benchmark.json](verification/s2-benchmark.json)） |
| 双域记忆库 v2 与 MCP 桥 | 已验证 | 项目/全局分区隔离（每层 300 条 / 单条 8 KiB）、读写双侧高置信凭据拦截、实体回收站与一键撤销、桌面端记忆条目重命名/删入记忆回收站与审计同步、桌面端与 CLI 统一为标准 MCP (`stdio`) 结构化配置展示（无 harness 预设区分，前端真机视觉待复核）、`rmcp` SDK 跨进程集成与真实 Codex 跨会话闭环通过（详见 [s4-phase2-verification.md](verification/s4-phase2-verification.md) 与 [desktop-standard-mcp-config-verification.md](verification/desktop-standard-mcp-config-verification.md)） |
| 纯 Rust PDF 1.7 导出引擎 | 已验证 | 独立 crate `weftleaf-pdf`（零 WebView、零新增外部 crate），支持 HarfRust/Skrifa/fontdb 多字体整形回退、TrueType/TTC/CFF/CFF2/可变字重子集嵌入、`/ToUnicode` 与 `ActualText` 复制保真、矢量图标直绘、书签与链接注释 |
| Windows CI、Inno Setup 安装包、`weftleaf-server` 多架构 Docker CI 与 Android Release CI | 已实现待验证 | 主仓 `.github/workflows/ci.yml` 自动执行格式/Clippy/测试与 `ISCC.exe` 校验并在标签推送时发布 `Weftleaf-windows-x64-setup.exe`；主仓 `.github/workflows/server-docker.yml` 执行 Linux 服务端测试、`linux/amd64` + `linux/arm64` 交叉容器构建冒烟并在标签推送时发布多架构镜像至 GHCR；`WeftLeaf_android/.github/workflows/ci.yml` 自动拉取主仓以 `release-mobile` 交叉编译三架构 `.so` 与 UniFFI 绑定、执行单测/Lint 门禁并在 `v*` 标签推送时完成签名验签并发布单 ABI `arm64-v8a` APK / 通用 3-ABI APK / AAB 与 `SHA256SUMS.txt`；管理员提权安装、实机升级与首次远端 CI/GHCR/Android Release 推流待复核 |

### 桌面端工作台（`weftleaf-desktop` + `weftleaf-markdown`）

| 模块 | 状态 | 说明 |
| --- | --- | --- |
| 源码编辑、实时自动保存、多标签页与多分屏/新窗口 | 已实现待验证 | 实时防抖落盘、IME 组合态门控、32 篇会话撤销栈保留、最多 64 标签页与锁定保护、左右/上下任意嵌套分屏（每窗口上限 8 窗格、拖拽调比例、同文档跨窗格实时同步）、独立无侧栏弹窗新窗口（`open_window` 与跨窗口同步）、笔记顶栏单按钮切换渲染态「阅读视图（只读可复制）↔ 实时阅览（可编辑）」与底部状态栏三模式切换菜单（阅读视图 / 源码模式 / 实时阅览，源码模式正文与标题始终按阅读栏宽居中对齐，旧 `split` 配置平滑回退 `source`，旧 `--mode split` 命令行参数以隐藏兼容别名警告并回退 `preview`）、笔记与记忆条目重命名/移动文件夹/合并笔记/回收站删除/本地版本历史（预览、行级差异对比、手动快照与安全恢复）、无损 YAML 笔记属性添加/更新弹窗（支持文本/列表/布尔/数字、快捷预设、既有列表去重追加/覆盖与原生 `Ctrl+Z` 撤销）、顶部无源码笔记标题与正文严格解耦（自动保存/重命名互不改写、预览/源码始终显示顶部标题、标题输入框高度对齐且切入正文自动提交、单栏预览按回车即时切分渲染）、页眉 `⋮` 更多菜单、标签栏下拉列表菜单（含右侧栏旁匹配尺寸 `v` 按钮、批量收藏、全部关闭与标签切换）与侧栏/标签页右键菜单；详见 [desktop-doc-ops-verification.md](verification/desktop-doc-ops-verification.md)、[desktop-add-property-verification.md](verification/desktop-add-property-verification.md)、[desktop-title-body-separation-verification.md](verification/desktop-title-body-separation-verification.md)、[desktop-single-view-toggle-verification.md](verification/desktop-single-view-toggle-verification.md)、[desktop-tab-list-menu-verification.md](verification/desktop-tab-list-menu-verification.md) 与 [desktop-reading-mode-and-centered-source-verification.md](verification/desktop-reading-mode-and-centered-source-verification.md) |
| 原生 Markdown / LaTeX / Mermaid / CJK 强调与 PDF 导出 | 已实现待验证 | 独立组件库 `weftleaf-markdown`（零 WebView），支持 YAML 属性、Callout、CJK 标点相邻强调解析（`**`/`*`/`***`/`~~` 语法感知预处理与精确偏移映射）、纯 Rust TeX 数学排版、8 类 Mermaid 图表切换、20+ 语言代码高亮、触控板优化的宽块横滑、预览就地源码编辑（标题共用 `MarkdownTheme::heading_metrics`，代码块/引用/Callout 编辑态沿用渲染卡片的底色、边框与内边距，切换不跳版；详见 [preview-inline-edit-seamless-verification.md](verification/preview-inline-edit-seamless-verification.md)，真机视觉待复核）、图片粘贴/远程按需加载/双击图片灯箱预览，以及共享 `TextShaper` 排版引擎的原生 PDF 导出弹窗（纸张/方向/边距/4 套主题色板/书签/页码、后台异步渲染与 `.pdf` 覆盖冲突确认） |
| 多格式只读预览、关系图谱与无限白板 | 已实现待验证 | 图片/SVG/CSV/JSON/TOML/代码/ZIP 等只读预览、原生力导向关系图谱（缩放自动隐蔽与标签防重叠）、JSON Canvas v1.0（`.canvas`）无限白板（悬空连线与双击直接聚焦编辑） |
| 三栏布局、文件树、大纲与自定义快捷键 | 已实现待验证 | 无边框集成顶栏、窗口化/分屏响应式防遮挡页眉与悬浮栏/状态栏（目录前缀优先截断、窄宽自动折行与最小窗口尺寸约束；详见 [desktop-windowed-layout-verification.md](verification/desktop-windowed-layout-verification.md)）、懒加载文件树（6 档排序/拖拽导入/收藏夹/本地仓库管理）、右侧大纲跳转、可扩展命令目录与自定义快捷键录制（含分屏与新窗口动作） |
| 设置面板、系统托盘常驻与内置更新器 | 已实现待验证 | 8 分区设置中心（含精简「关于」页与单行后台服务状态、外观字体/缩放/离线闪念收件箱与全局热键/云同步与冲突治理/AI 与记忆 v2/快捷键）、离线闪念收件箱弹窗（`Ctrl+Shift+N` / `Alt+Shift+N` 全局热键 / 托盘入口 / 原图粘贴与最近闪念列表）、关闭主窗口退至 `weftleafd` 托盘常驻、WinHTTP + SHA-256 + PE 校验自动更新 |

## 待人工真机复核项

> 以下项目自动化测试无法替代，需在 Windows 真机前台交互逐项确认：

1. **输入法与可访问性**：中文拼音 IME 候选窗跟随、选词/退格/Esc、组合态期间失焦与防抖保存、预览/源码内联大标题与白板内联编辑 IME，以及 Narrator / NVDA 屏幕阅读器基础可达性。
2. **多档 DPI 与视觉交互**：100% / 150% / 200% 多档系统缩放下的无边框顶栏/Snap Layout、多标签页、多分屏拖拽与跨窗口弹窗、右键/页眉 `⋮` 菜单、设置中心、大纲跳转、预览就地编辑、CJK 强调渲染、双击图片灯箱、触控板宽块横滑、关系图谱、无限白板与系统托盘菜单。
3. **外部交互、PDF 导出与安装升级**：资源管理器 OLE 拖拽导入、剪贴板截图粘贴、重命名与系统/记忆回收站流转、原生 PDF 保存对话框与覆盖冲突确认弹窗、外部编辑器并发冲突交互、Inno Setup 全机提权安装/静默升级/卸载闭环。
4. **多 AI 客户端实测**：除 `codex-cli 0.173.0` 外，Claude Code、Cursor 等其他外部 MCP 客户端与 AI 记忆 v2 新 5 工具实机验证尚未完成。

## 后续阶段

| 阶段 | 状态 | 说明 |
| --- | --- | --- |
| **S4.5**：本地版本文档包（`docpack` / `search_docs`） | 暂缓 | 拆至 S4 闭环后独立设计与实施 |
| **S5**：日常质量打磨、多宿主实测、完整性能基准（V1–V4）与便携发布验证 | 未开始 | S4 已完成，可按需启动 S4.5 或 S5 |
| **S6**：按需扩展（Live Preview / 语义检索 / 同步等） | 暂缓 | 需独立需求与 ADR 评估 |
