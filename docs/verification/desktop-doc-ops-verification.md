# 桌面端文件移动、笔记合并与本地版本历史验证报告

> 日期：2026-12-07
> 对应改动：补齐侧栏文件右键菜单、标签页右键菜单与笔记页眉「更多」菜单中三项置灰功能——**将文件移动到…**、**将该笔记合并到…**、**打开版本历史**。

## 实现范围

1. **领域模型与存储端口（`weftleaf-core`）**
   - 新增 `MoveDocumentRequest/Response`、`MergeDocumentsRequest/Response`、`DocumentSnapshotSummary`、`DocumentHistoryResponse`、`DocumentSnapshotDetail`、`CreateDocumentSnapshotRequest`、`RestoreDocumentSnapshotRequest/Response` 及 `validate_relative_folder_path`。
   - 扩展 `VaultStoragePort`：`list_vault_directories`、`move_document`、`merge_documents`、`list_document_history`、`read_document_snapshot`、`create_document_snapshot`、`restore_document_snapshot`。
2. **持久状态与安全落盘（`weftleaf-storage`）**
   - `state.sqlite` 升级至 schema v7，新增 `document_snapshots` 表与按 `(vault_id, source_id, created_at_ms DESC)` 的索引（重建 `index.sqlite` 不影响版本快照）。
   - 快照实体存放于 `<vault>/.weftleaf/history/`（单源上限 50 份自动清理，自动保存前 15 秒防抖去重；首次修改、合并前、恢复前、手动快照无条件记录），读取与恢复均强制校验规范路径位于 `.weftleaf/history/` 边界内。
   - `move_document` 执行路径安全校验、防符号链接/越界、可选安全建目录、`expected_revision` 检查、原子防覆盖移动（`rename_file_no_overwrite`）及 DB 失败回滚，保留 `SourceId`。
   - `merge_documents` 按有序 `SourceId` 锁防死锁，无损保留目标文件 UTF-8 BOM 与 LF/CRLF 换行，合并前强制记录目标与源快照，经统一安全替换路径落盘目标后可选将源笔记移入系统回收站（记忆库则接入记忆回收站）。
3. **协议与守护进程（`weftleaf-protocol` / `weftleaf-daemon`）**
   - 新增 7 组 DesktopAdmin 专属 IPC 请求/响应（均硬拒外部 `AiClient`），在 `weftleafd` 中联动高优先级派生索引更新与云同步本地变更通知。
4. **原生 GPUI 桌面端（`weftleaf-desktop`）**
   - 新增 [doc_ops.rs](../../crates/weftleaf-desktop/src/doc_ops.rs) 与 3 个居中弹窗（[overlays.rs](../../crates/weftleaf-desktop/src/overlays.rs)）：
     - **将文件移动到…**：支持文件夹搜索、键盘 ↑↓/Enter 选择、输入新相对目录自动创建并移动、移动前自动刷盘未保存修改并同步多窗格/标签页/收藏夹/文件树。
     - **将该笔记合并到…**：检索同库其他 Markdown 笔记、可切换是否将原笔记移入回收站、合并后无缝重载目标编辑器缓冲并处理源标签页。
     - **打开版本历史**：双栏弹窗，左侧时间轴（相对时间、原因徽章、体积与修订号），右侧支持「内容预览 / 对比当前差异」（基于 `similar` 行级 diff）、手动创建快照、复制此版本与一键安全恢复（自动生成「恢复前备份」）。
   - 启用 [tabs_ui.rs](../../crates/weftleaf-desktop/src/tabs_ui.rs) 中侧栏文件右键菜单、标签页右键菜单与笔记页眉「更多」菜单中的对应入口。

## 自动化验证记录（`--locked`）

| 命令 | 结果 |
| --- | --- |
| `cargo test --locked -p weftleaf-core` | 59 passed, 0 failed |
| `cargo test --locked -p weftleaf-protocol` | 16 passed, 0 failed |
| `cargo test --locked -p weftleaf-storage` | 77 passed, 0 failed（含 v7 迁移/裁剪、移动、合并保留 BOM+CRLF、版本快照跨移动追踪与恢复前备份用例） |
| `cargo test --locked -p weftleaf-desktop` | 144 passed, 0 failed, 1 ignored（含文件夹过滤/新建校验、行级 diff、原因映射、右键/页眉菜单门控用例） |
| `cargo test --locked -p weftleaf-daemon --test s2_integration` | 12 passed, 0 failed（含跨进程命名管道移动、目录列表、合并、快照读取/创建/恢复端到端测试） |

## 待 Windows 真机前台复核项

- 三个新建弹窗在 100% / 150% / 200% DPI 与浅/深色主题下的视觉间距、滚动条与长路径截断表现（尚未人工前台目视验证）。
- 在移动文件夹 / 搜索合并目标笔记输入框中使用中文 IME 组合态输入时的 ↑↓ / Enter 键拦截手感（尚未真机 IME 验证）。
- 合并笔记默认勾选「移至回收站」时调用 Windows `SHFileOperationW` 移入系统回收站并从回收站还原的实机交互闭环。
