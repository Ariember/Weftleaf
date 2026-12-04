# 侧栏文件树排序下拉菜单与全部折叠/展开切换验证报告

- 日期：2026-12-04
- 范围：`weftleaf-core`（`vault.rs`）、`weftleaf-storage`（`storage.rs`）、`weftleaf-desktop`（`view_models.rs`、`views.rs`、`outline.rs`）

## 改动摘要

1. **目录条目创建时间元数据（`weftleaf-core` + `weftleaf-storage`）**
   - 在 `DirectoryEntry` 中新增 `#[serde(default, skip_serializing_if = "Option::is_none")] pub created_unix_ms: Option<i64>`，与旧版消息序列化保持向后兼容。
   - 在 `storage.rs::list_directory` 中复用已获取的 `entry.metadata()` 读取 `meta.created()` 并安全转换为 Unix 毫秒时间戳（平台不支持或早于 Unix 纪元时降级为 `None`）。
2. **排序下拉菜单与 6 档排序方式（`view_models.rs` + `views.rs`）**
   - 扩展 `FileSortOrder` 为 3 组共 6 档：`文件名 (A-Z)`、`文件名 (Z-A)`、`编辑时间 (从新到旧)`、`编辑时间 (从旧到新)`、`创建时间 (从新到旧)`、`创建时间 (从旧到新)`，保持文件夹置顶与自然序中文/数字回退比较。
   - 左侧栏排序按钮（`sb-sort`）接入 `gpui_kit::component::menu::DropdownMenu`，点击弹出分组分隔菜单并在右侧（`Side::Right`）勾选当前生效排序方式；未打开仓库时按钮保持禁用且不挂载弹出层。
3. **全部折叠 / 全部展开双向切换（`view_models.rs` + `views.rs` + `outline.rs`）**
   - 左侧文件树 `sb-collapse` 按钮在存在已展开文件夹时显示 `ChevronsDownUp`（「全部折叠」），全部折叠后自动切换为 `ChevronsUpDown`（「全部展开」）；仅在未打开仓库或根目录无子文件夹时禁用。
   - `FileTree` 新增 `has_directories`、`begin_expand_all`、`continue_expand_all_for`、`cancel_expand_all` 与 `settle_expand_all_if_idle`：展开时复用已缓存子目录，对未加载子目录进行有界懒加载递归展开（上限 256 个目录、32 层深度）；中途点击「全部折叠」或手动展开/折叠任意目录会立即取消剩余展开队列，防止过期异步结果反向展开。
   - 右侧大纲栏 `outline-collapse-all` 按钮同步在全部折叠时切换为 `ChevronsUpDown` 图标，与左侧文件树保持一致。

## 自动化验证

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过（0 diffs） |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过（0 warnings） |
| `cargo build --workspace --locked` | 通过 |
| `cargo test --workspace --locked` | 通过（181 项通过、0 失败、1 项联网单测及 1 项 doc-test 忽略；含新增 6 档排序与分组、`created_unix_ms` 读取、懒加载递归展开/上限收敛/中途折叠取消单测） |

## 尚未真机验证项

- **Windows 真机交互与视觉体验未执行人工复核**：本轮未在可见桌面会话中执行窗口截图与键鼠点击模拟，以下项目需在 Windows 真机人工验收：
  1. 亮/暗主题与多档 DPI（100% / 150% / 200%）下排序下拉菜单的锚点位置、分组分割线、右侧勾选图标对齐及按钮打开态高亮；
  2. 点击「全部折叠」后按钮图标与提示即时切换为「全部展开」（`ChevronsUpDown`），以及在多层嵌套目录库中点击「全部展开」与中途折叠的交互手感；
  3. 右侧大纲栏「全部折叠 / 全部展开」图标与左侧栏视觉一致性。
