# 侧栏顶部收藏按钮与笔记列表右键菜单改版验证报告

- 日期：2026-12-06
- 范围：`weftleaf-core`（`config.rs`、`lib.rs`）、`weftleaf-storage`（`config_store.rs`）、`weftleaf-desktop`（`icons.rs`、`view_models.rs`、`views.rs`、`tabs_ui.rs`、`settings_panel.rs` 及 9 枚新 SVG 图标）

## 改动摘要

1. **顶部侧栏按钮由「标签」改为「收藏」并新增收藏列表视图（`view_models.rs`、`views.rs`、`settings_panel.rs`）**
   - `SidebarTab` 由 `Files | Tags` 调整为 `Files | Favorites`（右侧检视面板 `InspectorTab::Tags` 独立保留，不影响全库标签浏览）。
   - 侧栏顶部按钮由 `sb-tab-tags`（`Tags`）替换为 `sb-tab-favorites`（`WeftleafIcon::Bookmark`，提示「收藏」/「收藏（N）」）。
   - 切换至收藏列表后展示当前笔记库已收藏笔记（带书签图标、标题与相对目录提示），支持侧栏筛选框实时本地过滤、单击在当前标签页打开、`Ctrl+点击` / 中键在新标签页打开以及右键菜单操作；点击收藏仅加入收藏列表，**绝不从笔记列表移除或修改本地文件**。
   - 标题同步自动重命名笔记时联动更新收藏列表中的对应路径。

2. **按库持久化的收藏列表（`weftleaf-core::config`、`weftleaf-storage::config_store`）**
   - `UserConfig` 新增 `vault_favorites: BTreeMap<String, Vec<String>>`（`#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]`），经 `weftleafd` IPC 原子写入 `config.toml`，与派生索引 `index.sqlite` 严格隔离，重建索引与重置外观偏好（`reset_preferences`）均保留用户收藏。
   - 提供 `favorites_for_vault`、`is_favorite`、`toggle_favorite`、`rename_favorite` 与 `normalize_favorite_relative_path`，拒绝越界 `..`/绝对路径/盘符路径并施加有界上限（每库 512 项、最多 64 库）；同步将 `vault_favorites` 注册至 `config_store::KNOWN_CONFIG_KEYS`。

3. **笔记列表右键菜单重构（`tabs_ui.rs`、`icons.rs`、`assets/icons/`）**
   - 按目标布局与分组顺序重构 `build_sidebar_file_menu`，未实现能力显式置灰（`.disabled(true)`），无任何 mock 或假成功逻辑：
     - 分组 1：**在新标签页中打开**（可用）、**在新标签组中打开**（置灰）、**在新窗口中打开**（置灰）
     - 分组 2：**创建副本**（Markdown 可用，非 Markdown 置灰）、**将文件移动到...**（置灰）、**收藏 / 取消收藏**（可用，动态切换标签与图标）、**将该笔记合并到...**（置灰）
     - 分组 3：**复制路径 >**（可用子菜单：库内相对路径 / 绝对路径 / Markdown 双链，图标切换为 `Clipboard`）
     - 分组 4：**打开版本历史**（置灰）
     - 分组 5：**使用默认应用打开**（可用，可执行文件置灰）、**在系统资源管理器中显示**（可用）
     - 分组 6：**重命名**（置灰）、**删除**（`.danger().disabled(true)` 置灰）
   - 新增 9 枚「笺织 Line-Duotone」24×24 SVG 图标：`bookmark.svg`、`bookmark-off.svg`、`split-view.svg`、`app-window.svg`、`folder-move.svg`、`git-merge.svg`、`clipboard.svg`、`history.svg`、`arrow-up-right.svg`。

## 自动化验证

| 验证项 | 结果 |
| --- | --- |
| 修改文件 `rustfmt --edition 2024 --check` | 通过 |
| `cargo test -p weftleaf-core -p weftleaf-storage -p weftleaf-desktop --locked` | 通过（**212 项通过**、0 失败、1 项联网单测默认忽略；其中 `weftleaf-core` 44/44 含 `vault_favorites_toggle_rename_sanitize_and_survive_reset`，`weftleaf-storage` 56/56 含 `vault_favorites` 零未知键 TOML 往返测试，`weftleaf-desktop` 112/112 含全量自定义 SVG 校验与 `filter_favorite_paths_preserves_order_and_matches_unicode_case_insensitively`） |
| `cargo clippy --no-deps -p weftleaf-core -p weftleaf-storage -p weftleaf-desktop --all-targets --locked -- -D warnings` | 本次改动全部 8 个源文件 **0 警告**（未改动的基线文件 `inline_edit.rs` 存在 4 处既有 `collapsible_if`、`weftleaf-markdown/src/render.rs` 存在 1 处既有 `too_many_arguments`） |
| `cargo build -p weftleaf-desktop -p weftleaf-daemon --locked` | 通过 |
| `cargo tree -p weftleaf-cli --locked --depth 2` | 通过（保持零 GPUI / SQLite / daemon 依赖） |

## 尚未真机验证项

- 本轮未在 Windows 真机桌面窗口执行人工视觉与键鼠交互验收，以下项需真机复核：
  1. 侧栏顶部收藏按钮图标/选中态/提示文案，以及在文件列表与收藏列表间切换、筛选、点击打开与保持文件列表不变的实际交互；
  2. 笔记列表与收藏列表右键菜单的 6 分组排版、9 枚新 SVG 图标清晰度、置灰项禁用视觉与点击「收藏 / 取消收藏」后的实时更新及重启持久化；
  3. 100% / 150% / 200% 多档 DPI 与浅/深双主题下的视觉表现及中文 IME 筛选输入体验。
