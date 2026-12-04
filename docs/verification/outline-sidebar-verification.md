# 右侧大纲预览栏与点击跳转验证报告

- 日期：2026-12-04
- 范围：`weftleaf-markdown`（新增 `scroll.rs`、`render.rs`、`lib.rs`）、`weftleaf-desktop`（新增 `outline.rs`、`editor_adapter.rs`、`preview.rs`、`overlays.rs`、`views.rs`、`view_models.rs`、`settings_panel.rs`、`main.rs`）

## 改动摘要

1. **Markdown 预览精确滚动与当前标题追踪（`weftleaf-markdown::scroll::MarkdownScrollController`）**
   - 在 `weftleaf-markdown` 中新增可复用 `MarkdownScrollController`，通过 `ScrollHandle` 与零尺寸 `canvas` prepaint 钩子记录文档中每个标题（含 Callout/引用块/列表内嵌套标题）及顶层块的未滚动纵坐标（`bounds.origin.y - window.element_offset().y`）。
   - 支持 `scroll_to_heading(index, defer_until_layout)` 与 `scroll_to_line(line_1based, defer_until_layout)`：目标标题默认落在视口顶部下移 `18px` 呼吸间距处并自动收敛至 `[−max_offset, 0]`；若文档刚切换或刚关闭行内编辑框导致高度变化，则在首帧布局完成后的尾随 `canvas` prepaint 中精确定位并刷新。
   - 支持 `active_heading_index()` 实时跟随阅读滚动位置高亮当前章节，同时在点击靠近文末的标题时固定高亮直至用户手动滚动离开。
2. **右侧边栏改版为大纲预览（`weftleaf-desktop/src/outline.rs`）**
   - 将右侧边栏由原「大纲 / 反链」双页签改为专注文档结构的「大纲预览」面板，移除冗余行号尾标，保持与左侧栏一致的 264 px 宽度与静谧视觉层次；文档反向链接计数同步移至底部状态栏（`N 条反向链接`）。
   - 顶部紧凑居中图标工具栏提供三项操作：
     - **筛选标题**：展开/收起行内搜索框，支持多词大小写无关筛选，自动保留匹配项祖先路径上下文，按 `Enter` 直接跳转至首个直接匹配标题，按 `Esc` 收起并归还焦点。
     - **定位当前标题**：展开当前激活标题的折叠祖先并滚动大纲列表与正文聚焦当前章节。
     - **全部折叠 / 全部展开**：一键折叠或展开全部含子标题的节点。
   - 标题树支持任意层级嵌套（兼容跳级标题如 `H1 -> H3 -> H2` 及非 `H1` 起始文档）、独立展开/折叠三角箭头、对齐箭头中线的 `1px` 纵向缩进引导线、激活项圆角浅色高亮条及折叠父节点对子级激活态的继承高亮。
3. **预览 / 分栏 / 源码三模式无打断点击跳转（`views.rs`）**
   - **预览模式**：点击大纲标题直接将预览区滚动至目标标题，不再强制切换为分栏模式。
   - **分栏模式**：点击大纲标题同步跳转左侧源码编辑器光标行与右侧预览区位置。
   - **源码模式**：点击大纲标题跳转源码编辑器光标至目标行，并根据当前光标行实时高亮对应大纲项。
   - 切换笔记、新建笔记、另存冲突副本及切换笔记库时自动重置预览滚动位置、大纲折叠状态与筛选输入。

## 自动化验证

| 命令 | 结果 |
| --- | --- |
| `cargo test -p weftleaf-markdown --locked` | 通过（32 项通过、0 失败、1 项 doc-test 忽略；含新增 3 项 `scroll` 偏移收敛与激活标题追踪单测） |
| `cargo test -p weftleaf-desktop --locked` | 通过（47 项通过、0 失败、1 项联网单测忽略；含新增 5 项 `outline` 建树、跳级、筛选保留祖先、折叠索引与行号定位单测） |
| `cargo clippy -p weftleaf-markdown -p weftleaf-desktop --all-targets --locked -- -D warnings` | 通过（0 warnings） |
| `cargo build -p weftleaf-desktop --locked` | 通过 |
| `rustfmt --edition 2024 --check`（全部本次新增/修改文件） | 通过（0 diffs） |
| `cargo tree -p weftleaf-markdown --locked --depth 1` | 通过（仅依赖 `gpui-kit` 与 `pulldown-cmark`，零领域依赖） |
| `cargo tree -p weftleaf-cli --locked --depth 1` | 通过（零 GPUI / SQLite / daemon 依赖） |

## 尚未真机验证项

- **Windows 真机交互与视觉体验未执行人工复核**：本轮未在可见桌面会话中执行窗口渲染截图与键鼠点击模拟，以下项目需在 Windows 真机人工验收：
  1. 亮/暗主题与 4 套内置配色下右侧大纲栏的缩进引导线对齐、激活项高亮圆角、长中文标题换行与工具栏间距；
  2. 预览、分栏、源码三种模式下点击大纲各层级标题（含文首、文中、文末及退出行内编辑后）的跳转准确度与滚动高亮跟随手感；
  3. 大纲标题筛选框输入中文（含 Windows IME 组合态）、`Enter` 跳转与 `Esc` 收起焦点归还；
  4. 100% / 150% / 200% 多档 DPI 缩放下的字体与图标清晰度。
