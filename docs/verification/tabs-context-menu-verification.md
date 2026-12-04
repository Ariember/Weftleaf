# 主工作区多标签页与侧栏 / 标签页右键菜单验证报告

- 日期：2026-12-04
- 范围：`weftleaf-desktop`（新增 `tabs.rs`、`tabs_ui.rs`、`assets/icons/pin.svg`、`assets/icons/pin-off.svg`，改动 `views.rs`、`view_models.rs`、`editor_adapter.rs`、`commands.rs`、`icons.rs`、`theme.rs`、`graph_view.rs`、`file_preview_view.rs`、`overlays.rs`、`settings_panel.rs`、`main.rs`）

## 改动摘要

1. **多标签页状态机与安全切换生命周期（`tabs.rs`、`tabs_ui.rs`、`editor_adapter.rs`、`view_models.rs`）**
   - 引入纯逻辑状态机 `TabManager` / `WorkspaceTab`（有上限 `MAX_OPEN_TABS = 64`），支持同时管理多个 Markdown 笔记、非 Markdown 文件预览、关系图谱及空白「新标签页」。
   - 每个标签页独立维护视图模式（源码 / 分栏 / 预览）、Mermaid 显示模式、独立前进/后退导航历史（`Alt+←` / `Alt+→`）与锁定状态（`pinned`）。
   - **默认单击行为**：单击左侧文件树或侧栏搜索结果时，在当前未锁定标签页内原地切换，**不新增标签页**；若当前标签页已锁定，则自动切换到该笔记已打开的标签页或新建未锁定标签页，保护已锁定内容不被误覆盖。
   - **缓存与数据安全**：`EditorAdapter` 新增 `has_cached_document` / `activate_cached_document` / `evict_document`，已缓存笔记间切换零磁盘重读且保留原生撤销/重做栈；后台标签页按需延迟加载，降低内存与 IPC 开销；切页/关页均复用 `flush_or_confirm_navigation` 实时自动保存与冲突确认横幅，并在保存、标题自动重命名与外部修改重载时跨同源标签页同步 `SourceRevision` 与路径，异步加载以 `latest_open_seq` 防过期结果回写。
2. **Obsidian 风格文件夹标签栏与页内导航头（`tabs_ui.rs`、`theme.rs`、`views.rs`、`file_preview_view.rs`）**
   - 顶栏右侧替换为基于 `gpui_kit::component::tab::TabBar::folder()` 的文件夹曲线标签栏，并在 `theme.rs` 对齐全部 4 套亮/暗配色（笺织 / 暖纸 / 松烟 / 石墨）的 `tab_bar` / `tab_active` / `popover` 令牌，使当前激活标签平滑融入下方内容区。
   - 标签页展示文件类型图标、省略截断标题、未保存状态点、关闭按钮 `×`（已锁定标签替换为 `Pin` 图标，点击可快速取消锁定）；支持鼠标中键关闭、横滚与右侧全部标签页下拉菜单（`menu(true)`），末尾紧接 `+` 新建空白标签页按钮，最右侧保留大纲/反链栏开关。
   - 前进/后退历史按钮、路径面包屑、保存异常徽标、Mermaid 切换与视图模式分段开关移至标签内容区顶部，每页独立操作；命令行 `--file` 支持重复传参以多标签启动。
3. **侧栏笔记/文件夹右键菜单与标签页右键菜单（`tabs_ui.rs`、`views.rs`）**
   - **侧栏文件右键菜单**（文件树与侧栏搜索筛选列表均支持，同时支持鼠标中键与 `Ctrl+点击` 在新标签页打开）：
     - 在新标签页中打开 / 在后台标签页中打开 / 在当前标签页中打开
     - 创建副本（仅 Markdown，经 `weftleafd` IPC `open_document` + `create_document(..., auto_rename_on_conflict: true)` 安全写入，不绕过 daemon）
     - 复制路径子菜单（复制库内相对路径 / 复制绝对路径 / 复制双链 `[[...]]`）
     - 使用默认应用打开（沿用 `FilePreviewCategory != Executable` 安全策略）/ 在系统资源管理器中显示
   - **侧栏文件夹右键菜单**：在此文件夹新建笔记、展开/折叠文件夹、复制路径子菜单、在系统资源管理器中显示。
   - **标签页右键菜单**：
     - 关闭（锁定态禁用并标注）、关闭其他标签页、关闭右侧标签页、关闭全部标签页（均保护已锁定标签）
     - 锁定 / 取消锁定、复制标签页
     - 阅读视图（预览）/ 分栏视图 / 源码模式（Markdown 笔记标签支持直接切换任意标签页视图）
     - 在文件列表中显示当前文件、复制路径子菜单、重新加载、使用默认应用打开、在系统资源管理器中显示
   - 所有菜单项均为真实可用功能，未包含无后端接口的伪实现或 mock 项。
4. **图标、快捷键与命令面板（`icons.rs`、`commands.rs`、`overlays.rs`、`settings_panel.rs`）**
   - 新增 2 枚 Line-Duotone SVG 图标 `pin.svg` / `pin-off.svg`（图标库共 61 枚）。
   - 新增快捷键：`Ctrl+T`（新建空白标签页）、`Ctrl+W`（关闭当前标签页）、`Ctrl+Tab` / `Ctrl+Shift+Tab`（循环切换标签页），同步接入命令面板与设置页快捷键清单。

## 自动化与实机渲染验证

| 验证项 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过（0 warnings） |
| `cargo build --workspace --locked` | 通过 |
| `cargo test --workspace --locked` | 通过（**148 项通过**、0 失败；含 `tabs` 7 项状态机/锁定保护/关闭/复制/轮换/重命名/上限单测、`tabs_ui` 3 项路径安全/副本路径/双链单测、`icons` 全量 61 枚 SVG 校验、`settings_panel` 18 项快捷键校验，以及全部 `weftleaf-core`/`storage`/`protocol`/`markdown`/`daemon` 集成测试；1 项联网单测与 1 项 doc-test 默认忽略） |
| `cargo tree -p weftleaf-cli --locked` | 通过（零 GPUI / SQLite / daemon 依赖） |
| Windows 11 浅/深色 Per-Monitor DPI 实机 `PrintWindow` 截图（`1543×1022`） | 通过（使用独立临时 `--profile-dir` 启动 `weftleaf.exe --vault fixtures/demo-vault --file ...` 四标签页 `--mode preview --theme light/dark`，核验文件夹曲线激活标签与内容区融合、未激活标签分隔线、长标题省略、非 Markdown 文件图标、`+` 新建按钮、溢出下拉与右侧栏开关、页内 `← →` 面包屑及视图分段切换在浅/深双主题下均排版清晰且进程干净退出） |

## 尚未真机验证项

- 本轮实机截图未模拟鼠标右键点击与键盘按键注入，以下交互项目需人工在 Windows 真机复核：
  1. 侧栏文件/文件夹右键菜单与标签页右键菜单的弹出定位、子菜单展开（「复制路径」）、窗口边缘自动防裁切及各项点击执行手感；
  2. 单击原地切页 vs 右键/中键/`Ctrl+点击` 新标签页打开、多标签溢出横向滚轮滚动与 `v` 溢出列表切换、锁定标签页的防覆盖与防关闭保护；
  3. 中文 Windows 输入法（IME）处于组合态时触发切页/关页与实时自动保存的协同表现；
  4. 100% / 150% / 200% 多档 DPI 缩放下标签栏高度、关闭按钮命中区与右键菜单字号清晰度。
