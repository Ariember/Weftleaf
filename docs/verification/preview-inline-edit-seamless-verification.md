# 预览就地编辑无缝切换验证（2026-12-08）

## 改动

- `weftleaf-markdown`：新增 `MarkdownTheme::heading_metrics(level, compact)`，预览标题与就地编辑器共用同一字号/间距/字重/颜色表。修复前编辑态 H1 为 1.50×、预览为 1.56×，点击 H1 进入编辑会跳版。
- `weftleaf-desktop/inline_edit.rs`：就地编辑器按块类型套用与渲染一致的外壳（`InlineSurface`）：
  - 围栏代码块：`code_bg` + `code_border` + `radius::LG`，等宽字号/行高与 `CodeBlockView` 行一致（`base-2`，1.58）。
  - 引用：`blockquote_bg` + 4px 左边框 + 10/14 内边距（原为 2px 线、无底色）。
  - Callout（`> [!kind]`）：沿用对应 `callout_colors` 卡片底色、边框与内边距。

## 自动化验证

- `cargo test --locked -p weftleaf-desktop --bin weftleaf inline_edit`：10/10 通过（`detects_heading_and_blockquote_typography` 新增 H1 共用度量、Callout、代码块外壳断言）。
- `cargo test --locked -p weftleaf-markdown`：52/52 通过。
- `cargo clippy --locked -p weftleaf-markdown -p weftleaf-desktop --all-targets`：改动文件零告警；`-D warnings` 被既有 `weftleaf-core/src/frontmatter.rs` 的 `if_same_then_else` 拦截，与本次改动无关。

## 未验证

- Windows 真机切换视觉（100%/150%/200% DPI）、IME 输入手感未人工复核。
- 代码块编辑态未显示语言头栏，仍有约一个头栏高度的位移。
