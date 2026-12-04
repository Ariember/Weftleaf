# Weftleaf 独立 Markdown / LaTeX / 代码高亮组件库验证报告

## 本轮范围

按用户需求自主设计并实现一整套原生 GPUI **Markdown 渲染样式、LaTeX 数学排版样式与多语言代码语法高亮**，并以**完全独立、可直接迁移复用**的 workspace crate（`crates/weftleaf-markdown`）形式交付，同时接入 `weftleaf-desktop` 预览面板与代码文件只读预览，并提供独立可运行的展示应用 `examples/showcase.rs`。

严格遵守项目架构边界：
- **零新增第三方 crate**：`Cargo.lock` 仅新增本地工作区成员 `weftleaf-markdown`（仅依赖已锁定的 `gpui-kit = "=0.12.0"` 与 `pulldown-cmark = "0.13.6"`）；
- **100% 独立可迁移**：`weftleaf-markdown` 不依赖 `weftleaf-core` / `weftleaf-storage` / `weftleaf-daemon` / `weftleaf-protocol`，内置全部 24×24 Line-Duotone SVG 矢量图标（经 `svg().data(...)` 内存直接渲染，宿主应用无需注册任何 `AssetSource`）；
- **原生 GPUI 绘制、零 WebView**：全部排版、LaTeX 数学公式与代码高亮均基于 GPUI 文本整形与 GPU 矢量/四边形绘制；
- **安全与只读边界**：预览不回写 Markdown 原文；HTML 排版白名单及源码回退见下节。远程图片默认不自动联网加载，桌面端本地图片经 `weftleafd` 授权读取并保持 16 MiB 缓存上限；
- **`weftleaf-cli` 依赖隔离**：继续零 GPUI / SQLite / `pulldown-cmark` / `notify` / `weftleaf-markdown` 依赖。

## 扩展与原始 HTML 快捷预览

桌面示例库中打开「S2-本地知识库演示」，按 `Ctrl+Shift+V` 对照源码和渲染结果。独立演示入口为 `cargo run -p weftleaf-markdown --example showcase --locked -- --sample 6`。

- 原生解析测试覆盖键帽、高亮、上下标、换行和源码行号。HTML 文本中的笔记嵌入标记保持纯文本，转义后的尖括号不会被二次解释为标签。
- 不支持的块保留完整源码。脚本、事件属性、图片、文件链接、iframe 和错配标签用例均未产生本地或远程图片目标。
- 本轮运行 Markdown 与桌面端的 `--locked` 测试，另检查格式和两个 crate 的全目标 Clippy。桌面端原有的联网取图用例按默认设置跳过。

## 已实现的核心组件与设计

1. **视觉设计系统（`crates/weftleaf-markdown/src/theme.rs` & `icons.rs`）**：
   - 纸感浅色（`MarkdownTheme::light()`）与深炭暗色（`MarkdownTheme::dark()`）双主题，居中阅读栏宽（默认 `780px`）、自适应分栏紧凑模式与完整字体/颜色令牌自定义接口。
   - **「笔记属性」YAML 面板**：按原文属性顺序展示 `aliases`、柔和紫罗兰 `tags` 胶囊（可点击筛选）及任意自定义属性，保留原元数据不修改。
   - **9 类 Obsidian / GFM Callout 语义卡片**：`abstract`（题目/摘要，青绿薄荷底）、`tip`（核心操作/提示，浅青底）、`note`、`success`、`question`、`warning`、`danger`、`example`、`quote`，均配内置 Line-Duotone 矢量图标。
2. **自定义 CJK + 数学基线对齐内联流引擎（`crates/weftleaf-markdown/src/inline_flow.rs`）**：
   - 实现原生 GPUI `Element`（`InlineFlowElement`），解决 Flexbox 模式下混排文本整块折行的排版缺陷。
   - 支持中文逐字避头尾（Kinsoku）与英文单词自然折行，合并同行连续文本 run，将普通文字、粗斜体、删除线、`==高亮==`、上下标、`行内代码`半透明胶囊、`#tag` 胶囊、可点击链接/`[[双链]]`（无方括号噪音、紫罗兰下划线）与**行内 LaTeX 公式**精确对齐在同一条排版基线上。
3. **纯 Rust 原生 GPUI LaTeX 数学排版引擎（`crates/weftleaf-markdown/src/latex/`）**：
   - 完整递归下降解析器 + 希腊字母/关系/二元算子/箭头/黑板粗体 `\mathbb`/花体 `\mathcal`/常用函数名符号表 + 遵循 TeX 盒子与间距模型（`Display`/`Text`/`Script`/`ScriptScript`）的布局与 GPU 绘制器。
   - 支持行内 `$...$`、块级 `$$...$$` 与 ```` ```math/latex/katex ````：分式（`\frac`/`\dfrac`/`\tfrac`/`\binom`）、根式与 n 次根式（`\sqrt[n]{...}`，矢量钩 + 像素对齐顶横线 quad）、上下标与大算子上下限（`\sum`/`\prod`/`\int`/`\lim`）、`\boxed{...}` 盒装公式、可伸缩矢量定界符（`\left ... \right`）、矩阵/分段函数/多行对齐（`pmatrix`/`bmatrix`/`cases`/`aligned`/`gathered`）、光学 x-height 重音符号（`\bar`/`\hat`/`\vec`/`\tilde`/`\overline`/`\underline`）及公式内中文文本（`\text{接收正确}` 与裸中文均支持）。
   - 同时导出独立组件 `MathView::display(...)` / `MathView::inline(...)`，可在任意 GPUI 应用中脱离 Markdown 单独使用。
4. **纯 Rust 多语言代码语法高亮（`crates/weftleaf-markdown/src/syntax.rs` & `code_block.rs`）**：
   - 状态机词法高亮支持 20+ 语言（Rust / Python / JS / TS / C / C++ / C# / Go / Java / Kotlin / SQL / Shell / PowerShell / JSON / TOML / YAML / HTML / XML / CSS / Diff / LaTeX），支持多行注释（含 Rust 嵌套注释）、多行字符串与原始字符串。
   - 独立 `CodeBlockView` 卡片含语言徽章、行数提示、一键复制按钮、行号栏与横向滚动，并同步复用于 `weftleaf-desktop` 的非 Markdown 代码文件预览（`file_preview_view.rs`）。
5. **桌面端接入与独立展示应用**：
   - `crates/weftleaf-desktop/src/preview.rs` 重构为基于 `weftleaf-markdown` 的薄适配层（净减约 500 行手写渲染代码），完整保留 12 篇解析缓存上限、16 MiB 本地图片缓存与 daemon IPC 权限加载、双链/标签/外部链接/点击定位源码行与复制提示反馈。
   - 新增独立零 daemon 展示应用 `crates/weftleaf-markdown/examples/showcase.rs`（`cargo run -p weftleaf-markdown --example showcase`）与迁移文档 `crates/weftleaf-markdown/README.md`，并在 `fixtures/demo-vault/notes/二元对称信道-重复码后验概率例题.md` 中新增完整示例笔记。

## 实际执行的命令及结果

| 命令 | 结果 | 摘要 |
| --- | --- | --- |
| `cargo fmt -p weftleaf-markdown -- --check` + `rustfmt --edition 2024 crates/weftleaf-desktop/src/preview.rs crates/weftleaf-desktop/src/file_preview_view.rs` | 通过 | 本轮新增与修改文件格式零差异 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过 | 全工作区 7 crate 与示例/测试零 warning / 零 error（并采纳 clippy 建议将 `ShapedLine` 装箱降低枚举内存占用） |
| `cargo test --workspace --locked` | 通过 | **78/78 通过**：`weftleaf-core` 22、`weftleaf-storage` 16、`weftleaf-desktop` 13、`weftleaf-markdown` 8、`weftleaf-daemon` `s0_s1` 6 + `s2` 7、`weftleaf-protocol` 6 |
| `cargo build --workspace --all-targets --locked` | 通过 | 全工作区及 `showcase.exe` 零警告编译通过 |
| `cargo tree -p weftleaf-markdown --locked --depth 1` | 通过 | 仅 `gpui-kit 0.12.0` 与 `pulldown-cmark 0.13.6` |
| `cargo tree -p weftleaf-cli --locked --depth 1` | 通过 | 零 GPUI / SQLite / `pulldown-cmark` / `weftleaf-markdown` 依赖 |

## Windows 真机验证状态

| 验证项 | 状态 | 说明 |
| --- | --- | --- |
| Windows 11 独立展示应用 `showcase.exe` 实机 `PrintWindow` 截图（`1368×1122`，浅色参考例题 / 浅色 LaTeX 总览 / 暗色代码高亮与排版组件） | **已验证** | 经多轮截屏逐像素复核与精修：验证了「笔记属性」、青绿 `题目` Callout、行内公式与代码胶囊统一基线、分式光学居中、公式内中文、`\boxed{...}` 盒装贝叶斯公式、`\bar{x}`/`\vec{v}` 重音高度、积分与求和上下限、矩阵与 `cases`/`aligned`、`\sqrt[3]{...}` 与 `\sqrt{2\pi}` 根式顶横线、`==高亮==`、上下标、暗色标签胶囊对比度与 Python/TypeScript 语法高亮卡片 |
| Windows 11 `weftleaf.exe` 桌面端集成实机 `PrintWindow` 截图（`1543×1022`，浅色预览模式 + 暗色分栏模式，连接独立临时 profile 最新 `weftleafd.exe`） | **已验证** | 验证三栏工作台内居中阅读栏、浅/深色自适应、分栏紧凑缩放与中文无乱码，干净启动并退出 |
| 真实鼠标点击双链/标签/外部链接/代码块一键复制/长公式横向滚动与 100%–200% 多档 DPI 人工体验 | **未验证** | 自动化截屏不替代真实键鼠点击、滚动手感与多档 DPI 人工复核，需在真机窗口交互确认 |
| 复杂长文档（千行级含大量公式与代码块）滚动帧率与多进程 GPU/内存基准 | **未验证** | 本轮未运行长文档专项性能采样，未宣称未测量的性能数字 |
