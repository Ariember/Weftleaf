# 桌面端三模式视图（阅读视图只读可复制 / 实时阅览 / 居中源码模式）验证报告

> 日期：2026-12-08
> 对应改动：将主界面页眉按钮调整为渲染态「阅读视图 ↔ 编辑模式（实时阅览）」切换，在底部状态栏新增三模式弹出菜单（阅读视图 / 源码模式 / 实时阅览），实现阅读模式下的渲染态文本选择与复制，并将源码模式正文与标题改为始终居中排版。

## 改动摘要

1. **三模式视图模型与配置/命令/CLI 支持（[view_models.rs](../../crates/weftleaf-desktop/src/view_models.rs)、[config.rs](../../crates/weftleaf-core/src/config.rs)、[commands.rs](../../crates/weftleaf-desktop/src/commands.rs)、[overlays.rs](../../crates/weftleaf-desktop/src/overlays.rs)、[main.rs](../../crates/weftleaf-desktop/src/main.rs)）**
   - `ViewMode` 扩展为 `Reading`（阅读视图）/ `Preview`（实时阅览）/ `Source`（源码模式），兼容配置值 `"reading"` / `"preview"` / `"source"` 及 `--mode reading` 命令行参数。
   - 新增 `ViewMode::toggle_editable()`、`header_toggle_icon()`、`header_toggle_tooltip()`、`status_bar_tooltip()`，并新增 `ModeReading` 动作与命令面板项「视图：阅读视图」。
2. **主界面顶栏阅读/编辑切换与底部状态栏三模式菜单（[tabs_ui.rs](../../crates/weftleaf-desktop/src/tabs_ui.rs)、[split_panes_ui.rs](../../crates/weftleaf-desktop/src/split_panes_ui.rs)、[views.rs](../../crates/weftleaf-desktop/src/views.rs)）**
   - 活跃与非活跃分屏窗格的笔记页眉右侧单按钮改为控制渲染态是否可编辑：阅读视图显示铅笔图标（点击切至实时阅览），实时阅览/源码模式显示书本图标（点击切至阅读视图）。
   - 底部状态栏右侧（紧邻反向链接与行列/字数信息）新增模式图标按钮 `status-view-mode`，点击向上弹出三项菜单（`阅读视图` / `源码模式` / `实时阅览`，右侧对勾标识当前模式）；标签页右键菜单同步提供全部三项模式切换。
3. **阅读视图渲染态原生文本选择与复制（[selection.rs](../../crates/weftleaf-markdown/src/selection.rs)、[inline_flow.rs](../../crates/weftleaf-markdown/src/inline_flow.rs)、[code_block.rs](../../crates/weftleaf-markdown/src/code_block.rs)、[table.rs](../../crates/weftleaf-markdown/src/table.rs)、[render.rs](../../crates/weftleaf-markdown/src/render.rs)、[preview.rs](../../crates/weftleaf-desktop/src/preview.rs)、[inline_edit.rs](../../crates/weftleaf-desktop/src/inline_edit.rs)）**
   - 在 `weftleaf-markdown` 中新增 `MarkdownSelectionController`，支持在保持完全渲染状态下对标题、段落、标题级、引用、Callout、列表、表格、脚注、代码块及块级公式进行鼠标拖拽选择、双击选词、三击选段、`Ctrl+C` 复制、`Ctrl+A` 全选、`Esc` 清除选区及右键菜单「复制 / 全选 / 复制全文」。
   - 阅读模式下禁用正文块就地编辑、标题内联重命名、添加属性与任务复选框修改，同时保留链接/双链/标签点击跳转与代码块一键复制（拖拽超过 3px 阈值时不误触发链接点击，普通单击微颤不误选字符）。
   - 实时阅览模式（`ViewMode::Preview`）行为与此前完全一致。
4. **源码模式始终居中排版（[split_panes_ui.rs](../../crates/weftleaf-desktop/src/split_panes_ui.rs)、[views.rs](../../crates/weftleaf-desktop/src/views.rs)）**
   - 活跃窗格源码编辑区与非活跃分屏源码镜像区统一包裹在 `max_w(preview_max_width * ui_zoom)` + `mx_auto()` / `items_center()` 居中列内，水平边距与预览/阅读视图一致，点击左右空白边距自动聚焦源码编辑器。

## 自动化验证记录（`--locked`）

| 命令 | 结果 |
| --- | --- |
| `cargo test -p weftleaf-core -p weftleaf-markdown -p weftleaf-desktop --locked` | `weftleaf-core` 61 passed, 0 failed；`weftleaf-markdown` 55 passed, 0 failed（含 3 项新增 `selection` 选区/CJK/点击防抖测试）；`weftleaf-desktop` 152 passed, 0 failed, 1 ignored |
| `cargo clippy -p weftleaf-markdown -p weftleaf-desktop --all-targets --locked --no-deps -- -D warnings` | 通过（0 warnings） |

## 待 Windows 真机前台复核项

- 在 Windows 真机（100% / 150% DPI）下打开笔记确认：
  - 顶栏右侧按钮仅在阅读视图（书本/铅笔切换）与实时阅览之间切换，始终保持渲染状态；阅读模式下无法修改正文/标题/复选框/属性，可拖拽划选文本并用 `Ctrl+C` 或右键菜单复制；
  - 底部状态栏模式按钮向上弹出三项菜单（阅读视图 / 源码模式 / 实时阅览），勾选状态与当前模式实时同步，可正常切入与退出源码模式；
  - 源码模式下大标题与编辑器正文在窗口最大化、窗口化、左右侧栏折叠/展开及多分屏下均始终水平居中。
