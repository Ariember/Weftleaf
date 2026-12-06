# 笔记页眉「更多选项」按钮与下拉菜单验证报告

- 日期：2026-12-06
- 范围：`weftleaf-desktop`（`crates/weftleaf-desktop/src/tabs_ui.rs`）

## 改动摘要

1. **笔记页眉新增「更多选项」（`⋮`）下拉按钮（`render_note_tab_header`）**
   - 在源码 / 分栏 / 预览分段切换控件（`note-view-mode`）右侧新增 `compact_icon_button("note-header-more", WeftleafIcon::EllipsisVertical, "更多选项")`，尺寸与悬停态同左侧前进/后退及顶栏右侧栏开关保持一致。
   - 通过 `DropdownMenu::dropdown_menu_with_anchor(Anchor::TopRight, ...)` 弹出右对齐下拉菜单，按视口可用高度自动开启滚动防裁切（`scrollable(true)` + `max_h`），并在每次点击时读取当前 `session`、`vault` 与收藏状态动态构建。

2. **按目标分组接入已有能力，其余未实现功能显式置灰（`build_note_more_menu` / `NoteMoreMenuState`）**
   - **分组 1（分屏与窗口，置灰）**：`左右分屏`、`上下分屏`、`在新窗口中打开`
   - **分组 2（笔记操作）**：`重命名`（置灰）、`将文件移动到...`（置灰）、**`收藏` / `取消收藏`**（已接入 `toggle_favorite_note`，随当前收藏状态动态切换文案与 `Bookmark`/`BookmarkOff` 图标）、`将该笔记合并到...`（置灰）、`增加笔记属性`（置灰）、`导出为 PDF`（置灰）
   - **分组 3（查找与替换）**：**`查找...`**（已接入 `open_active_note_search(false)`，预览态自动切至源码并打开搜索栏）、**`替换...`**（已接入 `open_active_note_search(true)`，只读模式自动置灰）
   - **分组 4（路径复制）**：**`复制路径 >`**（复用 `build_copy_path_submenu`，支持复制库内相对路径、绝对路径与 Markdown 双链 `[[...]]`）
   - **分组 5（历史与当前笔记视图）**：`打开版本历史`（置灰）、**`打开当前笔记的... >`**（复用 `build_open_note_views_submenu`，支持打开右侧检视面板的反向链接 / 出链 / 大纲 / 笔记属性，其中「局部关系图谱」保持置灰）
   - **分组 6（外部应用与定位）**：**`使用默认应用打开`**（已接入 `open_vault_path_with_system`，保持可执行文件安全拦截）、**`在系统资源管理器中显示`**（已接入 `reveal_vault_path_in_os`）、**`在文件列表中显示当前文件`**（已接入 `reveal_path_in_sidebar`）
   - **分组 7（危险操作，置灰）**：`删除文件`（`.danger().disabled(true)`）
   - 抽取共享方法 `open_active_note_search` / `open_active_note_inspector` 并泛化 `build_open_note_views_submenu`，与标签页右键菜单共用同一执行路径；提取纯能力状态 `NoteMoreMenuState` 并补充单元测试。

## 自动化验证

| 验证项 | 结果 |
| --- | --- |
| `cargo test -p weftleaf-desktop --locked` | 通过（**123 项通过**、0 失败、1 项需联网单测默认忽略；含新增 `tabs_ui::tests::note_more_menu_state_gates_actions_and_favorite_toggle` 与原有 `tabs_ui` 4 项单测） |
| `cargo clippy -p weftleaf-desktop --no-deps --all-targets --locked -- -D warnings` | 本次改动文件 `tabs_ui.rs` **0 警告**（未改动的基线文件 `inline_edit.rs` 存在 4 处既有 `collapsible_if`） |
| `cargo build -p weftleaf-desktop --locked` | 通过（0 错误） |

## 尚未真机验证项

- 本轮未在 Windows 真机桌面窗口执行人工视觉与鼠标点击验收，以下项需真机复核：
  1. 笔记页眉右侧「更多选项」（`⋮`）按钮与源码/双栏/预览分段控件的对齐间距及浅/深色主题视觉；
  2. 点击弹出下拉菜单的右对齐定位、窗口较矮时的内部滚动条、子菜单（「复制路径」「打开当前笔记的...」）靠近窗口右边缘时的自动翻转展开；
  3. 各项已接入操作（收藏/取消收藏状态即时切换、查找/替换、路径复制提示、打开大纲/反链/出链/属性面板、系统打开与资源管理器/文件列表定位）及置灰项禁用态在 100% / 150% / 200% 多档 DPI 下的交互表现。
