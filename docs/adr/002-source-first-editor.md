# ADR-002：Markdown 源码编辑优先，派生视图不反向改写原文

- **状态**：已采纳并落地于 `weftleaf-desktop::editor_adapter` 与 `weftleaf-core::text`
- **问题**：块级所见即所得或 AST 回写极易破坏 frontmatter、未知扩展语法、BOM 与换行符。
- **决策**：以本地 UTF-8 Markdown 原文为唯一编辑事实；桌面端封装 GPUI Kit 源码 `Editor` / `EditorState` 于 `editor_adapter` 隔离层内；混合换行默认只读保护，不静默重写整文件。
- **替代方案**：首轮直接开发块级 Live Preview 编辑器（复杂度高、来源映射与 IME 风险大）。
- **影响**：S1 先交付可信源码编辑，S2 在此基础上构建只读原生预览与来源映射。
- **回退/重评条件**：仅当替代方案证明原文无损、中文 IME、位置映射与大文档性能全部达标后才考虑试验。
