# 左右分屏、上下分屏与在新窗口中打开验证报告

- 日期：2026-12-06
- 范围：`weftleaf-desktop`（新增 `split_panes.rs`、`split_panes_ui.rs`，更新 `views.rs`、`tabs_ui.rs`、`tabs.rs`、`preview.rs`、`editor_adapter.rs`、`view_models.rs`、`commands.rs`、`overlays.rs`、`canvas_view.rs`、`main.rs`）
- 依赖变更：零新增外部 crate，`Cargo.lock` 零变更

## 改动摘要

1. **递归二叉分屏布局树与状态机（`crates/weftleaf-desktop/src/split_panes.rs`）**
   - 实现纯状态机 `SplitLayout` / `SplitNode` / `PaneId` / `SplitId` / `SplitAxis`，支持任意层级的左右分屏（`Horizontal`）与上下分屏（`Vertical`）嵌套，上限 `MAX_SPLIT_PANES = 8` 窗格以保障布局与资源有界。
   - 提供 `is_touching_top` / `top_right_leaf` 几何拓扑查询，使贴顶分屏标签栏保留原生标题栏拖拽区（`WindowControlArea::Drag`），右上角分屏无缝衔接右侧检视栏开关与系统窗口控制按钮。
   - 提供 `PaneState` 独立保存每个分屏窗格的 `TabManager`、标签栏滚动句柄、视图模式、Mermaid 模式、导航历史、Markdown 预览缓存/滚动控制器与源码镜像滚动句柄；支持关闭某分屏最后一个标签页时自动折叠父级分屏并切回相邻窗格。

2. **多窗格拖拽分屏渲染与跨窗格实时联动（`crates/weftleaf-desktop/src/split_panes_ui.rs`、`preview.rs`、`views.rs`）**
   - 基于 `gpui_kit::component::resizable`（`h_resizable` / `v_resizable` / `resizable_panel` / `ResizableState`）递归渲染带悬停与拖拽胶囊手柄的可调节分屏布局（横向最小宽度 220 px，纵向最小高度 160 px）。
   - 每个窗格渲染独立文件夹样式 `TabBar`（含 `+` 新建、锁定/关闭、中键关闭及针对该窗格的右键菜单）、独立笔记页眉与独立滚动预览/源码区；同文档多窗格打开时，一侧编辑即时同步更新另一侧的实时 Markdown 预览、源码镜像与未保存指示点，点击任意非活动窗格（含点击链接/任务框/页眉按钮/源码区）即刻切换焦点。
   - `WeftleafApp::render` 升级为统一三栏布局（左侧栏顶栏+侧栏 / 中央分屏树 / 右侧栏顶栏+大纲栏 + 右上角固定窗口控制区），单屏态视觉与动画同既有实现完全一致。

3. **独立弹窗窗口与多窗口生命周期（`main.rs`、`views.rs`、`split_panes_ui.rs`）**
   - 新增 `StartupOptions.is_popout` 与 `open_empty_tab`，支持通过 `gpui_kit::open_window` 打开独立无侧栏/无状态栏的清爽窗口（可独立编辑、预览、分屏与新建标签页，不覆盖主窗口保存的尺寸/侧栏/最近笔记库配置）。
   - 打开新窗口前若当前目标笔记存在未保存改动，经 `PendingNavigation::OpenInNewWindow` 自动先安全落盘再加载，避免竞态丢内容。
   - 修复多窗口共享 `ServiceClientHandle` 的生命周期：移除 `WeftleafApp::drop` 中直接关闭 IPC worker 的逻辑，改为在 `main.rs` 的 `cx.on_window_closed` 确认所有窗口均关闭后再执行 `service_client.shutdown()`，保证关闭任意弹窗窗口不影响主窗口 IPC。
   - 新增全局 `WindowRegistry`，在任一窗口保存、重命名或删除文档后通知其余窗口及时触发外部状态同步。

4. **全链路菜单、命令面板与快捷键接入（`tabs_ui.rs`、`commands.rs`、`overlays.rs`）**
   - **笔记页眉「更多选项」（`⋮`）**：启用「左右分屏」「上下分屏」「在新窗口中打开」。
   - **标签页右键菜单**：启用「移动至新窗口」「左右分屏」「上下分屏」「在新窗口中打开」（已锁定标签页禁止「移动至新窗口」）。
   - **侧栏文件右键菜单**：启用「在新标签组中打开」「在新窗口中打开」。
   - **命令面板与自定义快捷键目录**：新增 `左右分屏`（`SplitRight`）、`上下分屏`（`SplitDown`）、`在新窗口中打开`（`OpenInNewWindow`）、`切换到下一个分屏窗格`（`FocusNextPane`）、`关闭当前分屏窗格`（`CloseSplitPane`），默认不分配按键，保持零默认快捷键冲突。

## 自动化验证

| 验证项 | 结果 |
| --- | --- |
| `rustfmt --edition 2024 --check`（本次 12 个新增/修改 Rust 文件） | 通过 |
| `cargo test -p weftleaf-desktop --locked` | 通过（**137 项通过**、0 失败、1 项联网单测默认忽略；含新增 6 项 `split_panes::tests::*` 与 `tabs_ui::tests::*` 更新断言及 `commands::tests::default_shortcuts_have_zero_conflicts`） |
| `cargo clippy -p weftleaf-desktop --tests --locked -- -D warnings` | 本次新增/修改的 12 个文件 **0 警告**（仅未改动的基线文件 `inline_edit.rs` 存在 4 处既有 `collapsible_if`） |
| `cargo build -p weftleaf-desktop --locked` | 通过（0 错误、0 警告） |

## 尚未真机验证项

- 本轮未在 Windows 真机桌面窗口执行人工交互与视觉验收，以下项需真机复核：
  1. 左右分屏、上下分屏及多层嵌套分屏下拖拽分割条的流畅度、最小尺寸约束与浅/深色主题视觉；
  2. 同一文档在双屏（源码+预览、预览+预览、源码+源码）中实时输入、滚动、点击链接/任务框及中文 IME 组合输入体验；
  3. 点击「在新窗口中打开」「移动至新窗口」弹出独立窗口的标题栏拖拽、窗口控制按钮、关闭单个弹窗不影响主窗口、以及主/副窗口同文档保存同步；
  4. 100% / 150% / 200% 多档 DPI 缩放下各分屏标签栏与右上角窗口按钮对齐表现。
