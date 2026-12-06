# 原生纯 Rust PDF 导出模块验证报告

> 验证日期：2026-12-06  
> 工具链：`rustc 1.100.1 (x86_64-pc-windows-msvc)`  
> 分支：`kettu/pdfcodex`  
> 协作方式：与本机 Codex 会话（`gpt-6.2-astra`）三层分工实现与交叉代码审查

---

## 1. 架构与分工总览

本次交付在**零 WebView、零外部无头浏览器、零新增外部 crate**（全部复用 `Cargo.lock` 既有依赖）约束下，自研三层纯 Rust PDF 导出管线，使导出 PDF 在字体排版、公式、Mermaid 图表、代码块高亮、Callout 与主题色板上与软件原生 GPUI 预览高度一致：

1. **Layer 1：`crates/weftleaf-pdf`**（本机 Codex 主导实现，commit `14b8c35`，后补充 `fontdb::Source::SharedFile` 特性统一兼容）
   - 独立 PDF 1.7 二进制写入器（单遍写出 + 精确字节偏移 `/XRef` + 确定性输出），零 `gpui` / 业务领域依赖。
   - `FontBook`：基于 `fontdb` + `harfrust` + `skrifa` + `ttf-parser` + `unicode-bidi` + `unicode-segmentation` 的字体索引、Bidirectional 文本重排、CJK/拉丁/数学字体回退与可变字重支持。
   - 字体子集嵌入：支持 TrueType / TTC / CFF / CFF2 轮廓子集化、CID 别名映射、`/ToUnicode` UTF-16BE 映射表与 `ActualText` 标注，保证中英文与数学符号在主流阅读器中可精确检索与复制。
   - `Canvas`：96-DPI 顶向下逻辑像素坐标系（`1 px = 0.75 pt`），支持逐角圆角矩形、三次/二次贝塞尔路径、虚线、透明 `/ExtGState`、全部 23 枚 `MdIcon` SVG 矢量直绘、JPEG EXIF 方向直通、Straight-Alpha RGBA + `/SMask`、目录书签（`/Outlines`）与外部/内部链接注释（`/Annots`）。

2. **Layer 2：`crates/weftleaf-markdown`**（Antigravity 实现）
   - 新增 `src/text_shaper.rs`（`TextShaper` trait + `GpuiTextShaper`），并将 `latex/layout.rs`、`inline_flow.rs`、`table.rs`、`mermaid/{canvas,layout,layered,mod}.rs` 泛化为 `L = Box<ShapedLine>`（保留原有 GPUI API 100% 兼容），让 PDF 导出与软件内预览**共享同一套排版引擎**，避免双份实现漂移。
   - 新增 `src/pdf.rs`：实现延迟显示列表分页器（`PdfPageSize::{A4, Letter, B5, A5, Continuous}`、`PdfOrientation`、`PdfMargins`），完整覆盖文档大标题、Frontmatter「笔记属性」面板（超长键名省略截断防重叠与跨页拆分）、9 类 Callout（含 Line-Duotone SVG 图标）、多级引用块、带行号语法高亮代码块、Raw HTML 隔离卡片、8 类 Mermaid 矢量图表（含无边框居中图态与源码回退态）、行内/块级 TeX 公式（按宽高双边界自适应缩放）、表格表头跨页重复与**超高单行按行切片**、CJK 避头尾标点悬挂（`1.08 × font_size` 容差）、图片 XObject 去重与 JPEG EXIF 5–8 宽高交换、UTF-8 百分比解码内部锚点链接、PDF 书签与页脚页码。
   - 新增独立示例 `examples/export_pdf.rs`，便于命令行离线回归导出。

3. **Layer 3：`crates/weftleaf-desktop`**（Antigravity 实现，并根据 Codex 交叉审查意见完成全部 P1/P2 加固）
   - 新增 `src/pdf_export.rs` 并接入页眉 `⋮` 更多菜单、标签页右键菜单、侧栏文件右键菜单、命令面板与可自定义快捷键（`export_pdf`）。
   - 导出配置弹窗支持纸张尺寸、页面方向、页边距、视觉主题（跟随当前 4 套预设色板 / 浅色纸感 / 深炭暗色）、缩放比例及大标题/笔记属性/目录书签/代码行号/页脚页码开关。
   - **安全与并发加固**：
     - 自动补全 `.pdf` 扩展名若命中磁盘已有文件，弹出显式二次覆盖确认横幅；未确认覆盖时通过 `MoveFileExW`（不带 `MOVEFILE_REPLACE_EXISTING`）防止 TOCTOU 静默覆盖。
     - 非激活标签快照严格校验 `(vault_id, relative_path)` 一致性，不匹配时回退经 `weftleafd` 读取目标原文。
     - 引入单调递增 `pdf_export_seq` 与 `Arc<AtomicBool>` 协作取消标记，关闭浮层或重开弹窗会取消在途任务并在最终原子提交前拦截落盘，避免过期回调污染新状态。
     - UI 线程仅 O(1) 克隆 `ImageCache` 中的 `Arc<Image>` 句柄，将 Markdown 解析、图片解码（PNG/JPEG/BMP/GIF/WebP/TIFF/ICO 与 `resvg` 禁用外部 href 的 SVG 2x 栅格化 + 反预乘、>16MP 自动等比降采样）、字体加载与 PDF 写入全部移至后台线程。

---

## 2. 自动化编译、检查与测试结果

| 检查项 | 命令 | 结果 |
| --- | --- | --- |
| 改动文件格式校验 | `rustfmt --edition 2024 --check <23 touched files>` | **通过** |
| 非桌面 7 个 crate 严格 Clippy | `cargo clippy -p weftleaf-pdf -p weftleaf-markdown -p weftleaf-core -p weftleaf-storage -p weftleaf-protocol -p weftleaf-daemon -p weftleaf-cli --all-targets --locked -- -D warnings` | **0 警告通过** |
| 桌面端 Clippy | `cargo clippy -p weftleaf-desktop --all-targets --locked` | **本次改动文件 0 警告**（仅保留未改动文件 `inline_edit.rs` 既有 4 处 `collapsible_if`） |
| 全工作区锁定构建 | `cargo build --workspace --locked` | **通过** |
| 全工作区锁定测试 | `cargo test --workspace --locked` | **387 passed, 0 failed, 3 ignored** |
| `weftleaf-pdf` 独立测试（无 `fontdb/memmap` 统一） | `cargo test -p weftleaf-pdf --locked` | **45 passed, 0 failed, 1 ignored**（40 unit + 4 integration + 1 doctest） |
| `Cargo.lock` 依赖增量审计 | `git diff Cargo.lock` | **0 新增外部 crate**（仅新增工作区内部依赖边） |
| `weftleaf-cli` 边界审计 | `cargo tree -p weftleaf-cli --locked` | **零** `gpui`/`rusqlite`/`pulldown-cmark`/`notify`/`weftleaf-markdown`/`weftleaf-pdf` 依赖 |
| `weftleaf-markdown` 边界审计 | `cargo tree -p weftleaf-markdown --locked --depth 1` | 仅 `gpui-kit`、`pulldown-cmark`、`weftleaf-pdf`（零领域 crate） |
| `weftleaf-pdf` 边界审计 | `cargo tree -p weftleaf-pdf --locked --depth 1` | 零 `gpui` / 零业务领域 crate |

### 分 crate 测试明细（`cargo test --workspace --locked`）

- `weftleaf-pdf`：40 unit + 4 integration + 1 doctest = **45 passed**（1 ignored：`WEFTLEAF_SUBSET_TEST_FONT` 环境变量门控）
- `weftleaf-markdown`：**49 passed**（1 doc-test ignored；含综合 PDF 导出、超高表格行跨页切片、百分比解码锚点、图片 XObject 去重、长 Frontmatter/嵌套容器/多页 Raw HTML 分页等 5 项 PDF 专项单测）
- `weftleaf-desktop`：**130 passed**（1 ignored：真实联网拉取远程图；含文件名清洗、`.pdf` 补全、覆盖确认碰撞检测、无覆盖/取消原子写保护、>16MP 降采样、SVG 反预乘与 GIF 解码 6 项单测）
- `weftleaf-core`：52 passed；`weftleaf-storage`：59 passed；`weftleaf-protocol`：16 passed；`weftleaf-daemon`：6 unit + 10 S0/S1 + 11 S2 + 3 S3 + 2 S4 = 32 passed；`weftleaf-cli`：4 passed。

---

## 3. 真实 PDF 输出解析与视觉验证（PyMuPDF + Poppler）

使用 `cargo run --example export_pdf -p weftleaf-markdown --locked` 导出 5 份 PDF，并用本机 `PyMuPDF 1.27.2.3` 与 `Poppler pdftoppm 25.07.0` 逐份解析和 144 DPI 渲染核验：

| 样本 | 输出文件（`target/pdf-verify/`） | 大小 / 页数 / 书签 | 验证结论 |
| --- | --- | --- | --- |
| 数学例题（浅色 A4） | `math-light-a4.pdf` | 93,077 B / 2 页 / 3 书签 | PyMuPDF + Poppler 通过；TeX 块级/行内公式、`\boxed`、Callout 与分页均清晰无裁切 |
| 数学例题（暗炭连续页） | `math-dark-cont.pdf` | 91,921 B / 1 页 / 3 书签 | PyMuPDF + Poppler 通过；连续单页深炭背景正确，已确认零孤立中文标点（如 `。`）独占一行 |
| S2 综合演示（浅色 A4） | `s2-light-a4.pdf` | 98,660 B / 2 页 / 4 书签 | PyMuPDF + Poppler 通过；`custom_prese...` 键名省略无重叠，标签胶囊、`<kbd>`、`==高亮==`、上下标、Callout 图标、外链与页脚与预览一致 |
| 欢迎文档（浅色 A4） | `welcome-light-a4.pdf` | 69,548 B / 1 页 / 3 书签 | PyMuPDF + Poppler 通过 |
| 超高表格行回归（A4） | `tall-table.pdf` | 37,850 B / 2 页 / 1 书签 | 90 段长单元格文本全部完整无丢失，`END_OF_TALL_ROW_SENTINEL_999` 精准落在第 2 页可见裁切框内且表头 `列A`/`列B` 自动重复 |

---

## 4. 未验证项（需 Windows 真机人工交互复核）

以下依赖真实桌面窗口/系统对话框交互与人工视觉判断的项目**尚未在真机 GUI 交互中执行**：

1. Windows 原生「另存为」系统文件对话框弹出、取消、路径记忆，以及去掉 `.pdf` 后缀命中同名文件时的二次覆盖确认横幅交互。
2. 导出完成横幅中的「打开 PDF」（系统默认阅读器拉起）与「在文件夹中显示」（资源管理器定位）按钮交互，以及目标 PDF 正被外部阅读器占用时的友好错误提示。
3. 导出进行中点击「取消导出」/ `Esc` 关闭浮层后后台任务安全中止的实际体验。
4. 100% / 125% / 150% / 200% 多档 Windows DPI 缩放下导出弹窗排版、4 套主题色板切换导出效果对比与外部阅读器（Edge / Adobe Acrobat / SumatraPDF）实测复制中英文与公式文本。
