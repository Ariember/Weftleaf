# 预览界面点击就地源码编辑与数学公式实时预览验证报告

- 日期：2026-12-04
- 范围：`weftleaf-markdown`（`parser.rs`、新增 `live_math.rs`、`inline_flow.rs`、`code_block.rs`、`mermaid/view.rs`、`render.rs`、`lib.rs`）、`weftleaf-desktop`（`editor_adapter.rs`、新增 `inline_edit.rs`、`preview.rs`、`views.rs`、`graph_view.rs`、`main.rs`）

## 改动摘要

1. **精确 UTF-8 字节区间追踪（`weftleaf-markdown::parser::SourceSpan`）**
   - 为 `Frontmatter`、全部 11 类顶层 `Block` 及 `FootnoteDef` 记录原始 Markdown 源文本中的半开 UTF-8 字节区间 `SourceSpan { start, end }`（兼容可选 UTF-8 BOM 与 CRLF/LF，仅裁去 `pulldown-cmark` 附加在块边界上的首尾换行符，保留行内缩进与块间空行）。
   - 坚持「Markdown 原文是编辑事实」原则：就地编辑直接切片原文字节区间，修改后经外科手术式字节范围替换回写主缓冲，绝不通过 AST 反向重写全文。
2. **渲染界面单击出现源码、`Esc` 或点击其他块/空白处恢复（`render.rs` + `inline_edit.rs`）**
   - `MarkdownView` 新增 `on_block_activate`、`on_background_mouse_down` 与 `active_edit_span` 接口；全部顶层块（笔记属性、标题、段落、块级公式、Mermaid、代码块、Callout、引用块、列表、表格、分割线、原始 HTML、脚注及空文档占位区）均支持单击就地展开为自适应高度（`TextareaState::auto_grow(1, 28)` + 软换行）的源码编辑区。
   - 仅在顶层块挂载激活回调，嵌套块点击自然冒泡到所属顶层块（如点击 Callout 标题或正文直接展开整段 `> [!abstract] ...` 源码）；链接、`[[双链]]`、`#tag`、代码复制按钮、Mermaid 工具栏按钮及图片操作按钮均继续保持独立交互并阻断冒泡，不误触源码模式。
   - 顶层块与行内编辑卡片在左键 `MouseDown` 冒泡阶段阻断背景关闭事件，避免点击另一块时先折叠旧块导致布局跳动而点偏；点击空白背景立即关闭并恢复渲染，点击另一块直接原子切换至新块源码，按 `Esc`（经 `InputEscape` / `CloseOverlay` 向上传播）恢复渲染并归还焦点。
   - 行内编辑期间即使通过回车将单块拆分为多块或清空为 0 字节，编辑框仍稳定挂载在对应字节位置，不丢失焦点；编辑内容实时同步至 `EditorAdapter::replace_byte_range`，保留主编辑器原生撤销/重做栈并自动接入实时保存与 IME 组合态门控（状态栏同步显示「输入法组合中」）；只读模式下仅允许查看/复制源码，不允许修改；切分栏点击左侧主编辑器、切视图、切文件、外部重载或打开浮层时自动收起行内编辑。
3. **数学公式源码与渲染块同时显示、实时更新（`live_math.rs` + `inline_edit.rs`）**
   - 点击块级数学公式（`$$...$$` 或 ```` ```math ```` / `latex` / `katex`）时，光标默认落在第二行公式正文起始位置，上方展示原始公式源码，下方同卡片内实时渲染居中 `MathView::display`，支持编辑中途未闭合定界符与 Callout/引用块内公式，每次按键即时刷新。
   - 点击行内 `$...$` 公式（支持同段内重复公式按出现序号精确定位）或将光标移入任意文本块中的 `$...$` 内部（严格边界 `open < cursor <= close`）时，源码区下方自动出现轻量级 `MathView::inline` 实时公式预览条，移出公式区间后自动隐藏，普通文本编辑保持干净无干扰。

## 自动化验证

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过（0 warnings） |
| `cargo build --workspace --locked` | 通过 |
| `cargo test --workspace --locked` | 通过（134 项通过、0 失败；含 `weftleaf-markdown` 新增 `SourceSpan` BOM/CRLF/全块单测与 4 项 `live_math` 单测、`weftleaf-desktop` 新增 2 项行内字节区间替换单测；1 项联网单测与 1 项 doc-test 默认忽略） |
| `cargo tree -p weftleaf-markdown --locked --depth 1` | 通过（仅依赖 `gpui-kit` 与 `pulldown-cmark`，零领域依赖） |
| `cargo tree -p weftleaf-cli --locked --depth 1` | 通过（零 GPUI / SQLite / daemon 依赖） |
| `weftleaf.exe --vault .\fixtures\demo-vault --mode preview` 冒烟启动 | 通过（成功创建可见窗口句柄并正常退出） |

## 尚未真机验证项

- **交互与视觉体验未人工真机复核**：本轮未在桌面会话中注入鼠标点击/键盘按键模拟，以下项目需人工在 Windows 真机交互验收：
  1. 预览模式与分栏模式下，单击标题、段落、Callout、列表、表格、代码块、Mermaid、笔记属性及脚注展开源码与 `Esc` / 点击其他块 / 点击空白处恢复渲染的手感与滚动位置稳定性；
  2. 块级数学公式（`$$...$$` / ```` ```math ````）与行内公式（`$...$`）源码与渲染块同屏实时刷新的视觉间距、亮暗双主题配色与长公式横向滚动；
  3. 中文 Windows 输入法（IME）在行内 `Textarea` 中组合输入时的候选窗跟随、按 `Esc` 取消候选词及防抖自动保存门控；
  4. 100% / 150% / 200% 多档 DPI 缩放下的字体、行高与自适应行高（`auto_grow`）表现。
