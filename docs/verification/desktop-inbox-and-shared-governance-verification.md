# 桌面端离线闪念收件箱与跨端共享附件治理分析接口验证报告

> 日期：2026-12-07  
> 工具链：`rustc 1.100.1-x86_64-pc-windows-msvc` / `Cargo 1.100.1`（全部验证使用 `--locked`）  
> 对应规范：[CLOUD_SYNC_SPEC.md](../CLOUD_SYNC_SPEC.md) 第 01.4、07.3 节与 [ADR-011](../adr/011-cloud-sync-and-android-native.md)

## 1. 交付范围与架构收口

| 模块 | 主要文件 | 已实现能力 | 状态 |
| --- | --- | --- | --- |
| 共享核心模型与配置（`weftleaf-core`） | `crates/weftleaf-core/src/{quick_note,sync,config,lib}.rs` | 新增跨端闪念收件箱契约（`CaptureQuickNoteRequest`/`Response`、`QuickNoteInlineImage`、`QuickNoteImportedAttachment`、`InboxNoteSummary`、`ListInboxNotesRequest`/`Response`、`DesktopUiIntent`、`normalize_inbox_folder`、`normalize_global_hotkey`）；`UserConfig` 新增 `inbox_folder`（默认 `Inbox`）、`global_quick_capture_enabled`、`global_quick_capture_hotkey`（默认 `alt-shift-n`）；扩展跨端共享附件治理模型 `AttachmentGovernanceFilter`、`AttachmentGovernanceSort`、`filter_attachment_governance_entries`、`sort_attachment_governance_entries`，为 `AttachmentGovernanceEntry`/`Report` 兼容新增 `source_id`、`materialized_locally`、`remote_only_attachment_count`/`bytes`、`total_analyzed_attachments`、`filter_applied` | 已验证 |
| 共享存储与分析内核（`weftleaf-storage`） | `crates/weftleaf-storage/src/{quick_note,storage,config_store,lib}.rs` | 下沉并统一 `execute_capture_quick_note`（支持流式 64 KiB 文件附件复制 + BLAKE3、桌面剪贴板无损原图落盘、失败回滚、`OperationId` 幂等重放、FTS5 不可用降级保底）与离线 `list_inbox_notes`；增强 `inspect_attachment_governance_with_query` 同时识别 `.md` 与 `.canvas` 白板（`file`/`text` 节点）引用，支持融合移动端 0 B 远端懒加载元数据 `RemoteAttachmentSnapshot` 进行跨端重复与引用分析 | 已验证 |
| 移动端 UniFFI 跨端接口（`weftleaf-mobile-core`） | `crates/weftleaf-mobile-core/src/{quick_note,sync,sync_types,types,engine,lib}.rs` | `quick_note` 收口为复用 `weftleaf_storage::execute_capture_quick_note`（净减 637 行重复代码）；新增 UniFFI 导出接口 `inspect_attachment_governance`（严格区分 `cacheDir/{blobs,thumbnails}` 与库中原件，并在 0 B 下载前提下融合远端懒加载附件做重复/引用分析）、`clear_evictable_sync_cache` 与 `list_inbox_notes` | 已验证 |
| IPC 协议、守护进程与热键（`weftleaf-protocol` / `weftleaf-daemon`） | `crates/weftleaf-protocol/src/{messages,client,lib}.rs`、`crates/weftleaf-daemon/src/{main,tray}.rs` | 新增 `CAPABILITY_INBOX` 能力协商与 `CaptureQuickNote`/`ListInboxNotes`/`TakePendingDesktopIntent`（DesktopAdmin 专属，拒绝 `AiClient`），`InspectAttachmentGovernance` 补齐 `filter`/`sort`/`limit` 参数；`weftleafd` 托盘菜单新增「快速记录闪念…」并支持 Win32 `RegisterHotKey` 系统级全局热键（可随设置热更新；`--no-tray` 测试模式不注册宿主机热键）；闪念保存后自动触发 `sync.notify_local_change` 与高优先级 FTS5 索引 | 已验证（全局热键交互待人工复核） |
| 命令行接口（`weftleaf-cli`） | `crates/weftleaf-cli/src/{inbox_cmd,sync_cmd,main}.rs` | 新增 `weftleaf-cli inbox capture` / `inbox list` 子命令，`sync storage` 新增 `--filter` / `--sort` / `--limit` 选项；保持零 GPUI、零 SQLite、零 `weftleaf-storage`/`weftleaf-sync` 依赖 | 已验证 |
| 桌面端离线闪念收件箱（`weftleaf-desktop`） | `crates/weftleaf-desktop/src/{inbox_ui,views,overlays,commands,settings_panel,sync_ui,service_client,view_models,main,split_panes_ui}.rs` | 新增独立 `inbox_ui.rs` 离线闪念浮窗（多行输入 + IME 组合态保护、`Ctrl+V` 剪贴板原图粘贴、原生文件选择器附带无损附件、标题/标签/来源链接展开区、离线/云同步状态胶囊、`Ctrl+Enter` 保存 / `Ctrl+Shift+Enter` 保存并打开、内置「最近闪念」列表）；接入左侧 Ribbon 入口、命令面板、可自定义快捷键 `Ctrl+Shift+N`、`--quick-capture` 启动参数、守护进程意图唤醒轮询，以及「设置 → 文件与链接」下的收件箱目录与 Windows 全局热键开关/预设；桌面附件治理 UI 切换为复用 `weftleaf_core` 共享过滤函数 | 已实现待人工前台交互复核 |

## 2. 自动化验证记录（`--locked`）

### 2.1 格式、静态检查与依赖隔离

- `cargo fmt --all -- --check`：通过（0 差异）。
- `cargo clippy -p weftleaf-core -p weftleaf-storage -p weftleaf-protocol -p weftleaf-cli -p weftleaf-daemon -p weftleaf-mobile-core --all-targets --locked -- -D warnings`：通过（0 警告）。
- `cargo clippy -p weftleaf-desktop --all-targets --locked -- -D warnings -A clippy::collapsible-if`：通过（0 警告）。
- `cargo tree -p weftleaf-cli --locked --depth 2`：确认 `weftleaf-cli` 继续保持零 GPUI、零 SQLite、零 `weftleaf-storage`/`weftleaf-sync`/`weftleaf-pdf`/`pulldown-cmark`/`notify`。

### 2.2 全仓单元与跨进程集成测试（330 通过，0 失败，1 忽略）

执行命令：
```powershell
cargo test -p weftleaf-core -p weftleaf-storage -p weftleaf-protocol -p weftleaf-cli -p weftleaf-daemon -p weftleaf-mobile-core -p weftleaf-desktop --locked
```

| 套件 | 结果 | 关键新增覆盖 |
| --- | --- | --- |
| `weftleaf-core` 单元测试 | 57 / 57 | `normalize_inbox_folder` 路径越界与中文目录、`normalize_global_hotkey` 合法/非法热键校验 |
| `weftleaf-storage` 单元测试 | 72 / 72 | `capture_quick_note_supports_inline_images_idempotent_replay_and_inbox_listing`、`attachment_governance_detects_canvas_refs_and_remote_only_duplicates` |
| `weftleaf-protocol` 单元测试 | 16 / 16 | `CAPABILITY_INBOX` 声明与 `CaptureQuickNote`/`ListInboxNotes`/`TakePendingDesktopIntent` 对 `AiClient` 的硬拒绝 |
| `weftleaf-daemon` 单元测试 | 7 / 7 | `parse_win32_hotkey_maps_modifiers_and_keys`、`format_tray_quick_capture_label` |
| `weftleaf-daemon` `stage2_sync_integration` | 4 / 4 | 新增 `desktop_offline_quick_capture_syncs_lossless_attachments_and_filtered_governance`：断网配对前离线闪念落盘（外部附件 + 剪贴板 PNG）→ 幂等重放 → 离线 `list_inbox_notes` → `.canvas` 引用与过滤版附件治理 → 配对后双守护进程逐字节同步验证 |
| `weftleaf-daemon` `s0_s1`/`s2`/`s3`/`s4_mcp` 回归 | 25 / 25 | 全通过（10 + 11 + 3 + 1） |
| `weftleaf-mobile-core` `mobile_core_v01` + `stage3_mobile_sync` | 9 / 9 | 新增 `cross_platform_attachment_governance_analyzes_lazy_remote_and_cache_safely`：真实 HTTP 服务端下验证移动端 0 B 懒加载远端附件重复/引用治理分析、`clear_evictable_sync_cache` 仅清 `cacheDir` 不删库中原件，以及共享 `list_inbox_notes` |
| `weftleaf-desktop` 单元测试 | 139 / 139（1 忽略） | 含新增 `parse_quick_note_tag_input_splits_mixed_delimiters`、`CAPABILITY_INBOX` 能力协商与 18 项默认快捷键零冲突校验 |
| `weftleaf-cli` 单元测试 | 1 / 1 | 通过 |

## 3. 明确未验证项

- **Windows 真机前台 GUI 与系统级全局热键交互**：`weftleaf.exe` 与 `weftleafd.exe` 已全量编译与单测通过，但 Windows 桌面真机下的托盘右键「快速记录闪念…」唤醒、`Alt+Shift+N` 跨应用全局热键唤起、闪念弹窗内中文 IME 组合态与 `Ctrl+V` 截图粘贴手感、多档 DPI 排版尚待人工前台复核。
- **Android 独立仓绑定重新生成与 UI 接入**：`weftleaf-mobile-core` 已导出 UniFFI 跨端附件治理与收件箱列表接口并通过宿主实测，`E:\code\WeftLeaf_android` 侧重新生成 Kotlin 绑定与 Android 附件治理页面集成将在后续 Android 仓任务中推进。
