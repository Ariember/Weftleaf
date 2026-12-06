# 笔记重命名、删除与预览/源码内联大标题验证报告

- 日期：2026-12-06
- 范围：`weftleaf-core`（`document.rs`、`markdown.rs`、`config.rs`、`ports.rs`、`lib.rs`）、`weftleaf-protocol`（`messages.rs`、`client.rs`、`lib.rs`）、`weftleaf-storage`（`win_replace.rs`、`state_db.rs`、`storage.rs`）、`weftleaf-daemon`（`main.rs`、`tests/s2_integration.rs`）、`weftleaf-markdown`（`render.rs`）、`weftleaf-desktop`（`inline_edit.rs`、`preview.rs`、`views.rs`、`overlays.rs`、`tabs.rs`、`tabs_ui.rs`、`view_models.rs`、`service_client.rs`）

## 改动摘要

1. **核心层与 IPC 协议（`weftleaf-core`、`weftleaf-protocol`）**
   - 新增 `RenameDocumentRequest`/`RenameDocumentResponse`、`DeleteDocumentRequest`/`DeleteDocumentResponse` 与跨平台安全文件名校验 `validate_user_file_stem`（拦截空名、路径分隔符、Windows 非法字符、尾随句点、`.`/`..` 及系统保留设备名）。
   - 在 `weftleaf-core::markdown` 新增 `replace_primary_heading`：跳过可选 UTF-8 BOM、YAML Frontmatter 与代码块，精确定位并替换正文首个一级标题（支持 ATX `# 标题` 与 Setext `===`），其余字节原样保留；若正文无一级标题则不主动改写正文。
   - `UserConfig` 新增 `remove_favorite`，删除笔记时联动移除收藏条目。
   - `weftleaf-protocol` 新增 `ServiceRequest::{RenameDocument, DeleteDocument}`、`ServiceResponse::{DocumentRenamed, DocumentDeleted}` 与握手能力 `CAPABILITY_DOCUMENT_MANAGE`（`"document_manage"`），并在 `IpcClient` / `ServiceClientHandle` 补齐客户端方法及 `DESKTOP_REQUIRED_CAPABILITIES` 校验。

2. **存储与后台服务安全执行（`weftleaf-storage`、`weftleaf-daemon`）**
   - `LocalVaultStorage::rename_document`：仅允许非记忆库普通文件（ADR-010 记忆库明确拒绝），通过 `resolve_within_vault` 与 `is_reparse_or_symlink` 阻断路径越界与符号链接，先校验 `expected_revision` 与同名碰撞（`ErrorCode::RevisionConflict` 绝不覆盖已有文件），再经 `rename_file_no_overwrite` 安全改名；当 Markdown 开启 `sync_primary_heading` 且正文含一级标题时，经 `write_and_sync` + `replace_existing_file_with_backup` 同步更新正文一级标题，失败自动回滚改名并保持 `SourceId` 与 `state.sqlite` 路径一致。
   - `LocalVaultStorage::delete_document`：在 Windows 上通过 Win32 `SHFileOperationW`（`FO_DELETE | FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI`，自动剥离 `\\?\` 前缀）移至系统回收站保留可恢复能力，同步标记 `state.sqlite` 删除并清理未决恢复草稿。
   - `weftleafd` 在重命名/删除提交后即时将旧路径与新路径推入高优先级索引队列，确保搜索、反链与标签自动收敛。

3. **预览区与源码模式内联大标题编辑（`weftleaf-markdown`、`weftleaf-desktop`）**
   - `MarkdownView` 新增 `on_title_activate` 与 `document_title_element` 槽位；`preview.rs` 的 `compute_display_title` 统一以当前文件名 stem 作为顶部大标题，单击即可就地展开无边框透明粗体大标题输入框（与渲染态同字号、同字重、同颜色），支持中文 IME 组合态保护、`Enter`/失焦提交重命名并同步正文第一标题、`Esc` 取消。
   - 源码模式（及分栏模式左侧源码栏）顶部同步展示同样式的文件名大标题（`render_source_document_title`），同样支持单击就地编辑，`Enter` 提交后自动将焦点切回正文编辑器。

4. **侧栏与标签页右键菜单「重命名 / 删除」及全局联动（`tabs_ui.rs`、`overlays.rs`、`tabs.rs`）**
   - 启用侧栏笔记右键菜单的「重命名 / 删除」以及顶部标签页右键菜单的「重命名 / 删除文件」（记忆库自动禁用）。
   - 新增居中模态框 `ActiveOverlay::RenameDocument`（预填并全选当前名称、实时校验、明确提示将同步修改文件名与正文首个一级标题）与 `ActiveOverlay::ConfirmDeleteDocument`（明确提示移至系统回收站）。
   - 重命名当前存在未保存修改的活跃笔记前先安全落盘再改名，成功后同步更新编辑器内容/版本、所有同源标签页、导航历史、收藏列表、侧栏文件树与筛选结果；删除成功后强制关闭指向已删文件的所有标签页（含锁定标签）、清理编辑器缓存与导航历史/收藏，并刷新目录与索引。

## 自动化验证

| 验证项 | 结果 |
| --- | --- |
| 全部 22 个改动文件 `rustfmt --edition 2024 --check` | 通过 |
| `cargo clippy -p weftleaf-core -p weftleaf-protocol -p weftleaf-storage -p weftleaf-daemon -p weftleaf-cli -p weftleaf-markdown --all-targets --locked -- -D warnings` | 通过（0 警告） |
| `cargo clippy -p weftleaf-desktop --all-targets --locked --no-deps` | 本轮新增/改动代码 **0 警告**（仅 `inline_edit.rs` 1374–1721 行存在 4 处未触碰的既有 `collapsible_if`） |
| `cargo test --workspace --locked` | 通过（**324 项通过**、0 失败、2 项默认忽略；含新增 `validate_user_file_stem`、`replace_primary_heading`、`rename_document` 碰撞防护/正文 H1 同步/无 H1 保护、`delete_document`、`TabManager::close_tabs_for_path`、`TabContextMenuState` 重命名/删除门控及跨进程 `daemon_rename_and_delete_document_sync_heading_and_converge_index` 集成测试） |
| `cargo tree -p weftleaf-cli --locked --depth 2` | 通过（保持零 GPUI / SQLite / daemon 依赖，`Cargo.lock` 零变更） |

## 尚未真机验证项

- 本轮未在 Windows 真机桌面窗口执行人工视觉与键鼠交互验收，以下项需真机复核：
  1. 侧栏笔记右键菜单与顶部标签页右键菜单触发「重命名 / 删除」弹窗的视觉排版、键鼠与 `Enter`/`Esc` 交互，以及 Windows 回收站真实移入与还原验证；
  2. 预览模式、源码模式与分栏模式下顶部大标题的字号/对齐/粗体样式、单击就地编辑时的光标定位、中文 IME 组合输入及修改后正文第一标题与文件名双端实时同步表现；
  3. 100% / 150% / 200% 多档 DPI 与浅/深双主题下的整体渲染细节。
