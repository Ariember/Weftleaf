# `weftleaf-markdown`

独立、零 WebView、零额外第三方依赖的原生 GPUI **Markdown + LaTeX 数学排版 + Mermaid 图表渲染 + 多语言代码语法高亮** 组件库。

## 特性

- **完全独立可迁移**：仅依赖 `gpui-kit` 与 `pulldown-cmark`，不依赖 Weftleaf 的 `core` / `storage` / `daemon` / `protocol`；内置全部 SVG 矢量图标（经 `svg().data(...)` 直接渲染），宿主机应用无需注册任何 `AssetSource`。
- **完整 Markdown 视觉排版系统**：
  - 居中阅读栏宽、纸感浅色 / 深炭暗色双主题（`MarkdownTheme::light()` / `MarkdownTheme::dark()`）
  - YAML Frontmatter「笔记属性」面板（`aliases`、柔和紫罗兰 `tags` 胶囊、自定义属性原样保留）
  - 9 类 Obsidian / GFM Callout 语义卡片（`abstract/题目`、`tip/核心操作`、`note`、`success`、`question`、`warning`、`danger`、`example`、`quote`）
  - 自定义 `InlineFlowElement`：中文避头尾（Kinsoku）+ 英文单词自然换行，实现中文、英文、行内代码胶囊、标签胶囊与**行内 LaTeX 公式统一基线对齐**
  - 对齐表格、任务清单、多级列表、脚注、高亮 `==mark==`、`[[wikilink]]`、`#tag`，原始 HTML 与远程图片默认安全隔离
- **纯 Rust 原生 GPUI Mermaid 图表引擎（`MermaidBlockView` / `MermaidDiagramView`）**：
  - 支持 8 类常用图表：流程图（`flowchart` / `graph`，含 14 种节点形状、`subgraph`、样式指令与双向/虚线/粗线边）、时序图（`sequenceDiagram`，含 `actor`、激活条、`alt`/`loop`/`opt`/`par` 与 `Note`）、状态图（`stateDiagram-v2`）、类图（`classDiagram`）、ER 图（`erDiagram`）、饼图（`pie`）、思维导图（`mindmap`）与甘特图（`gantt`）
  - 每个 Mermaid 卡片顶部内置 **「图表 / 源码」分段切换**、自适应/手动缩放（`适应` / `50%`–`200%`）与一键复制源码；支持宿主级批量同步切换与文档作用域隔离
  - 未支持图表类型或语法错误时自动展示清晰提示横幅与 Mermaid 语法高亮源码，绝不伪造图形
- **纯 Rust 原生 GPUI LaTeX 引擎（`MathView`）**：
  - 支持行内 `$...$`、块级 `$$...$$` 与 ```` ```math/latex/katex ````
  - 遵循 TeX 盒子与间距模型：分式（`\frac` / `\dfrac` / `\tfrac` / `\binom`）、根式（`\sqrt[n]{...}`）、上下标与大算子上下限（`\sum` / `\prod` / `\int` / `\lim`）、`\boxed{...}` 盒装公式、可伸缩矢量定界符（`\left ... \right`）、矩阵与分段函数（`pmatrix` / `bmatrix` / `cases` / `aligned`）、重音符号、黑板粗体/花体与公式内中文文本
- **纯 Rust 多语言代码高亮（`CodeBlockView` / `highlight_code`）**：
  - 覆盖 Rust / Python / JS / TS / C / C++ / C# / Go / Java / Kotlin / SQL / Shell / PowerShell / JSON / TOML / YAML / HTML / CSS / Diff / LaTeX 等 20+ 语言，支持多行注释与多行字符串状态机、行号栏、横向滚动与一键复制

## 快速迁移到其他 GPUI 应用

1. 将整个 `crates/weftleaf-markdown` 目录复制到目标项目，在 `Cargo.toml` 中引入：

```toml
[dependencies]
weftleaf-markdown = { path = "crates/weftleaf-markdown" }
```

2. 直接嵌入三个独立组件之一或全部：

```rust
use weftleaf_markdown::{CodeBlockView, MarkdownDocument, MarkdownTheme, MarkdownView, MathView};

// 1) 完整 Markdown 渲染器
let doc = MarkdownDocument::parse(markdown_text);
let theme = MarkdownTheme::light();
let view = MarkdownView::new("doc-preview", &doc, &theme)
    .document_title("二元对称信道-重复码后验概率例题")
    .on_wikilink(|target, _window, _cx| { /* 处理双链跳转 */ })
    .on_tag(|tag, _window, _cx| { /* 处理标签筛选 */ });

// 2) 独立 LaTeX 公式组件
let formula = MathView::display(r"\boxed{E = mc^2}", theme.math.clone());

// 3) 独立语法高亮代码块组件
let code = CodeBlockView::new("snippet", Some("rust".into()), "fn main() {}", &theme);
```

## 独立运行示例应用

```bash
cargo run -p weftleaf-markdown --example showcase -- --theme light --sample 0
cargo run -p weftleaf-markdown --example showcase -- --theme dark --sample 2
cargo run -p weftleaf-markdown --example showcase --locked -- --sample 6
```

「扩展 / HTML」演示高亮、标签、Callout 与 HTML 排版。行内支持包住纯文本的 `b/strong`、`i/em`、`mark`、`kbd/code`、`sup/sub` 和换行 `br`。单个无属性的 `<p>` 块可以混排文字和这些标签；块中出现属性、其他元素或不匹配的闭合标签时，整块显示源码。HTML 属性不会生成链接、文件读取或网络请求。
