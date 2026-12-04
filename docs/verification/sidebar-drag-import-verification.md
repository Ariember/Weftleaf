# 左侧文件列表拖拽导入与视觉反馈验证报告

- 日期：2026-12-05
- 范围：`weftleaf-core`（`vault.rs`、`ports.rs`、`lib.rs`）、`weftleaf-storage`（`storage.rs`）、`weftleaf-protocol`（`messages.rs`、`client.rs`、`lib.rs`）、`weftleaf-daemon`（`main.rs`、`tests/s2_integration.rs`）、`weftleaf-desktop`（`sidebar_import.rs`、`views.rs`、`service_client.rs`、`main.rs`）

## 改动摘要

1. **统一经 daemon 的安全导入链路（`weftleaf-core` + `weftleaf-storage` + `weftleaf-protocol` + `weftleaf-daemon`）**
   - 新增 `ImportFilesRequest` / `ImportFilesResponse` / `ImportedFileEntry` / `SkippedImportEntry` 及有界上限常量（单次最多 64 个顶层项、256 个文件、16 层目录深度、单文件 100 MiB、总计 256 MiB）。
   - 在 `weftleaf-protocol` 新增 `ServiceRequest::ImportFiles` / `ServiceResponse::FilesImported` 与握手能力 `CAPABILITY_IMPORT`（`"import"`），桌面端 `ServiceClientHandle` 分配 60 秒独立超时且全程不阻塞 UI 线程。
   - `LocalVaultStorage::import_files` 统一复用 `validate_relative_path` / `resolve_within_vault` / `is_reparse_or_symlink`：
     - 支持单个/多个外部文件与文件夹递归复制导入至仓库根目录或指定子文件夹；
     - 采用 `OpenOptions::create_new(true)` / `create_dir` 原子创建，同名冲突自动重命名为 `name-1.ext` / `folder-1`，绝不覆盖已有文件，写入失败自动清理半成品；
     - 安全跳过符号链接与 Windows NTFS 联接点、内部保留目录（`.weftleaf` / `.git`）、已在目标目录中的源文件，以及将目录导入到其自身或子目录导致的递归循环；
     - `weftleaf-daemon` 在导入成功后将新增 Markdown 笔记立即加入高优先级索引队列（超过 32 篇触发增量扫描），使搜索、快速打开与标签即时可见。
2. **左侧文件列表拖拽导入与悬停视觉反馈（`sidebar_import.rs` + `views.rs`）**
   - 在左侧文件列表容器（`sidebar-file-drop-zone`）与每个文件夹节点（含其已展开子树容器）接入 GPUI `ExternalPaths` 的 `on_drag_move`、`on_file_drop_exit` 与 `on_drop` 事件；渲染态同时以 `cx.has_active_drag()` 门控，防止光标离开窗口或取消拖拽后高亮残留。
   - **视觉效果**：
     - 拖入文件悬停在文件列表区（目标为根目录）时，非阻塞覆盖层显示 `border_2().border_dashed()` 强调色虚线框、柔和强调色底纹及悬浮导入提示卡（显示待导入项目数与目标目录；空仓库时居中展示，已有文件时贴底悬浮不遮挡上方目录树）；
     - 拖入文件悬停在具体文件夹行或其已展开子目录区域时，外框切换为轻柔虚线框，目标文件夹行高亮强调色底纹、描边、文字及右侧「导入」徽章，已展开文件夹的左侧缩进引导线同步点亮为强调色，底部悬浮卡实时切换为对应子目录路径；
     - 未打开笔记库时悬停显示柔和提示卡「请先打开笔记目录后再拖入」，不伪造导入成功。
   - 导入完成后自动展开目标文件夹并刷新文件树、重跑侧栏筛选与刷新标签，并在状态提示中明确汇报导入数量、自动重命名及跳过原因；若当前工作区未打开任何文件且仅导入单个文件，自动打开该文件。

## 自动化验证

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过（0 diffs） |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过（0 warnings） |
| `cargo build --workspace --locked` | 通过 |
| `cargo test --workspace --locked` | 通过（187 项通过、0 失败、1 项联网单测及 1 项 doc-test 忽略；含新增 2 项存储安全/Unicode/冲突/Windows NTFS 联接点防护单测、1 项跨进程 daemon `ImportFiles`+索引检索集成测试及 3 项桌面端路径提取/文案汇总单测） |
| `cargo tree -p weftleaf-cli --locked --depth 2` | 通过（确认 `weftleaf-cli` 仍零 GPUI / SQLite / daemon / `weftleaf-markdown` 依赖） |

## 尚未真机验证项

- **Windows 真机 OLE 拖拽交互与多主题/多 DPI 视觉体验未执行人工复核**：本轮自动化测试无法模拟从 Windows 资源管理器真实发起的 OLE `IDropTarget` 拖入动作，以下项目需在 Windows 真机人工验收：
  1. 从资源管理器拖入单个/多个文件及嵌套文件夹至左侧文件列表空白区（根目录）与具体折叠/展开文件夹上方的实时虚线边框、文件夹高亮、「导入」徽章与底部悬浮提示卡视觉效果（含浅/深色及 4 套主题预设）；
  2. 拖拽光标移出侧栏进入编辑区、移出窗口边界或按 `Esc` 取消拖拽后，高亮视觉效果立即消失且无残留；
  3. 100% / 150% / 200% 多档 DPI 缩放与滚动长文件树列表后的命中精度与视觉对齐。
