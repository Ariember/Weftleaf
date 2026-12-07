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

## 宽内容块横向滚动改造验证（2026-12-06）

### 改动摘要

- 新增通用横向滚动容器 `crates/weftleaf-markdown/src/hscroll.rs`（`HorizontalScrollBox`）：基于已锁定的 `gpui_kit::component::scroll::{Scrollbar, ScrollableMask}`，窄内容保持居中/撑满且不显示滚动条，超宽内容贴左完整保留在同一横轴（不再出现 `justify_center()` 左侧裁切或纵向折断），超宽时在块底部常显圆角胶囊横向滚动条，支持拖动/点击滚动条轨道、触控板横滑、横向滚轮与 `Shift + 鼠标滚轮`，同时放行普通竖向滚轮以免劫持文档上下滚动；拖动滚动条阻止事件冒泡，不误触发行内编辑。
- **块级公式与实时预览**：`Block::DisplayMath`（`render.rs`）及行内编辑时的 `LiveMathPreview::{Display, Inline}`（`crates/weftleaf-desktop/src/inline_edit.rs`）统一接入 `HorizontalScrollBox`，单行长公式始终保持同行并支持块内左右滑动。
- **Mermaid 图表与源码**：`MermaidBlockView`（图表态与源码态）及 `MermaidDiagramView` / `.mmd` 文件预览关闭强行压扁的 `auto_fit`（保持 `1.0x` 原生清晰度）并接入 `HorizontalScrollBox`。
- **Markdown 表格**：新增 `crates/weftleaf-markdown/src/table.rs`（`MarkdownTableView`）与 `inline_flow::measure_inline_widths`，按真实整形文本与内联公式宽度缓存计算每列合理宽度（普通说明文字在合理列宽自然换行，内联公式/代码胶囊等不可折断元素与多列表格不再被挤成窄列纵向截断），窄表按比例铺满、宽表块内左右滑动，完整保留单元格就地编辑与右键「编辑表格源码」。
- **代码块**：`CodeBlockView` 与缩进代码块同步接入 `HorizontalScrollBox`，并补充 `examples/showcase.rs` 中的超长单行公式、宽 Mermaid 流程图与含公式 8 列宽表示例。

### 实际执行的命令及结果

| 命令 | 结果 | 摘要 |
| --- | --- | --- |
| `rustfmt --edition 2024 --check <全部改动文件>` | 通过 | 11 个新增/改动 Rust 文件格式零差异 |
| `cargo clippy -p weftleaf-markdown --all-targets --locked -- -D warnings` | 通过 | `weftleaf-markdown`（lib/test/showcase）零 warning / 零 error（`weftleaf-desktop` 仅存 4 处既有 `inline_edit.rs` `collapsible_if`，改动行零告警） |
| `cargo test --locked -p weftleaf-markdown -p weftleaf-desktop --all-targets` | 通过 | `weftleaf-markdown` **38/38 通过**（含新增单行超长 RC 滤波器公式解析与 AST 单行测试、表格列宽下限/长文上限/不可折断公式防压缩 3 项单测）；`weftleaf-desktop` **111/111 通过**（1 项联网单测 ignored） |
| `cargo tree -p weftleaf-markdown --locked --depth 1` | 通过 | 仍仅依赖 `gpui-kit 0.12.0` 与 `pulldown-cmark 0.13.6`，`Cargo.lock` 零变更 |

### 真机与交互验证状态

| 验证项 | 状态 | 说明 |
| --- | --- | --- |
| Windows 真机 GPU 渲染视觉、超长公式 / 宽 Mermaid / 宽表格横向滚动条拖动与 `Shift+滚轮` / 触控板横滑手感、拖动滚动条不误触行内编辑、中文 IME 与 100%–200% 多档 DPI | **未验证** | 本轮未启动真实桌面窗口交互验证，需在 Windows 真机窗口中实测确认 |

## 触控板左右滑动完善验证（2026-12-06）

### 根因分析与改动摘要

1. **外层竖向滚动容器未锁轴（`crates/weftleaf-markdown/src/render.rs`、`crates/weftleaf-desktop/src/file_preview_view.rs`）**：
   - `MarkdownView` 根容器及 `.mmd` 文件预览的 `fp-mermaid-scroll` 仅调用 `.overflow_y_scroll()`，未调用 `.restrict_scroll_to_axis()`。GPUI 默认会在单轴竖向滚动容器上将水平增量 `delta.x` 映射为 `delta_y`，导致触控板横向滑动一旦冒泡即变成页面上下滚动。现已补齐 `.restrict_scroll_to_axis()`。
2. **统一 `HorizontalScrollBox` 触控板手势识别与边界裁剪（`crates/weftleaf-markdown/src/hscroll.rs`）**：
   - 原实现叠加 `gpui-base` 的 `ScrollableMask` 与自定义 `ShiftWheelHorizontalMask`，其中 `ScrollableMask` 依赖 GPUI 默认 `OngoingScroll::filter`：首次触控落指若有微小纵向抖动即立刻锁死为 `Vertical`，且要求单帧位移 `>= 6px` 才能解锁，Windows Precision Touchpad（60–144 Hz DirectManipulation 常见 `1–5 px/帧`）细粒度横滑会持续被吞掉并冒泡给外层文档；同时 `ScrollableMask` 写入 `offset.x` 未按 `[-max_x, 0]` 裁剪，滑到边缘后惯性会累积不可见越界量导致反向回滑发滞。
   - 改为单一全覆盖（`inset: 0`）的捕获阶段 `HorizontalScrollOverlay` + `HorizontalGestureLock` 状态机：对亚阈值初始抖动累计判定而非单帧草率锁轴、支持 DirectManipulation 横向轨道（`dy == 0`）与累计 `>= 3.5px` 细粒度横滑从竖向无缝切换至横向、滑到左右边缘时严格裁剪 `[-max_x, 0]` 且消费水平惯性不外泄、兼容 `WM_MOUSEHWHEEL` 与 `Shift + 滚轮` 并显式避让 `Ctrl + 滚轮` 字号缩放。

### 实际执行的命令及结果

| 命令 | 结果 | 摘要 |
| --- | --- | --- |
| `rustfmt --edition 2024 --check crates/weftleaf-markdown/src/hscroll.rs crates/weftleaf-markdown/src/render.rs crates/weftleaf-desktop/src/file_preview_view.rs` | 通过 | 3 个改动文件格式零差异 |
| `cargo clippy -p weftleaf-markdown --all-targets --locked -- -D warnings` | 通过 | `weftleaf-markdown`（lib / test / showcase）零 warning / 零 error |
| `cargo test --locked -p weftleaf-markdown -p weftleaf-desktop --all-targets` | 通过 | `weftleaf-markdown` **44/44 通过**（新增 6 项 `hscroll` 触控板初始抖动恢复、竖向切横向、细粒度累计解锁、手势间隔重置、边界防过滚与 `WM_MOUSEHWHEEL`/`Shift+滚轮` 单测）；`weftleaf-desktop` **122/122 通过**（1 项联网单测 ignored） |

### 真机与交互验证状态

| 验证项 | 状态 | 说明 |
| --- | --- | --- |
| Windows 真机 Precision Touchpad 双指左右滑动长公式 / Mermaid / 宽表格 / 代码块手感、边缘惯性回弹、竖滑与横滑切换、中文 IME 与多档 DPI | **未验证** | 本轮未在真实物理触控板硬件窗口中实测，需在真机桌面窗口中双指横滑复核 |

## CJK 友好强调解析修复验证（2026-12-06）

### 根因与改动摘要

- **根因**：`pulldown-cmark 0.13.6` 严格遵循 CommonMark 0.31.2 定界符左右贴靠规则，当 `**`/`*`/`***`/`~~` 内侧紧邻 Unicode 标点（如全角括号 `）`、`（`、引号、半角括号、`$`、`` ` `` 等）且外侧紧邻中文等非空白非标点字符时（例如 `用**预畸变双线性变换（Tustin 梯形离散）**构`），闭合或开启定界符判定为无效，导致原文 `**` 直接裸露且可能连带破坏同段后续加粗配对。
- **修复实现**：
  - 在 `crates/weftleaf-markdown/src/cjk_emphasis.rs` 与 `crates/weftleaf-core/src/cjk_emphasis.rs` 实现语法感知预处理 `CjkEmphasisPrepared`（无新增依赖，纯 ASCII 或不含 `*`/`~` 文档零分配快路径）：跳过围栏代码块、块级/行内数学公式、行内代码、HTML 注释/标签、链接目标与反斜杠转义，仅在符合 CJK 友好强调条件的定界符标点侧临时插入文档未使用的 Unicode 非字符哨兵（`U+FDD0..=U+FDEF`），在事件消费前剥离哨兵并丢弃纯哨兵空文本事件，同时通过有序偏移表将 `pulldown-cmark` 全部事件字节区间精确映射回原始 UTF-8 字节偏移。
  - 同步接入 `weftleaf-markdown::MarkdownDocument::parse`（预览与就地编辑 `SourceSpan`）及 `weftleaf-core::markdown::{parse_markdown_with_base, extract_primary_heading}`（索引、标题提取、链接字节范围与预览模型）。

### 实际执行的命令及结果

| 命令 | 结果 | 摘要 |
| --- | --- | --- |
| `rustfmt --edition 2024 --check <6 个新增/改动 Rust 文件>` | 通过 | 格式零差异 |
| `cargo test --locked -p weftleaf-markdown` | 通过 | **41/41 通过**（1 项 doc-test ignored；含新增 3 组 CJK 粗体/斜体/粗斜体/删除线、内联代码/公式/高亮/HTML/链接、转义/代码块/纯 ASCII 非回归/哨兵冲突与 BOM+CRLF 表格 `SourceSpan` 单测） |
| `cargo test --locked -p weftleaf-core --features markdown-parser` | 通过 | **51/51 通过**（含新增 CJK 标题提取、段落加粗与 `[[双链]]` 精确原始字节范围单测） |
| `cargo check --locked -p weftleaf-core` | 通过 | 未启用 `markdown-parser` 特性时零告警通过 |
| `cargo clippy --locked -p weftleaf-markdown --all-targets -- -D warnings` | 通过 | 零 warning / 零 error |
| `cargo clippy --locked -p weftleaf-core --all-features --all-targets -- -D warnings` | 通过 | 零 warning / 零 error |

### 真机与交互验证状态

| 验证项 | 状态 | 说明 |
| --- | --- | --- |
| Windows 真机预览渲染视觉（含 `用**预畸变双线性变换（Tustin 梯形离散）**构` 粗体字重显示）、点击就地编辑与 100%–200% 多档 DPI | **未验证** | 本轮通过单元测试验证 AST 与 `SourceSpan` 精确性，未启动真实桌面窗口截屏复核 |
