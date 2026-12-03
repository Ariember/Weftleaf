# 顶部搜索栏移除与快捷键呼出搜索框验证报告

- 日期：2026-12-03
- 范围：`weftleaf-desktop`（`commands.rs`、`views.rs`、`overlays.rs`、`graph_view.rs`、`settings_panel.rs`、`view_models.rs`）

## 改动摘要

1. **移除顶部栏居中搜索栏**：删除 `WeftleafApp::render_top_bar` 中居中的 `#quick-open-field`（`跳转到笔记… Ctrl P`），主顶栏改为左右对齐（左侧前进/后退，右侧保存状态/视图分段/大纲开关/保存）。
2. **快捷键呼出与收起搜索框**：
   - 在 `commands::register_keybindings` 中新增 `ctrl-k` 绑定至 `QuickOpen`（已核验 `gpui-base 0.12.0` 与 `gpui-component 0.12.0` 均无 `ctrl-k` 冲突），保留 `ctrl-p`（快速打开）、`ctrl-shift-f`（全库全文搜索）与 `ctrl-shift-p`（命令面板）。
   - 重复按下同一呼出快捷键可收起当前搜索浮层（`QuickOpen` / `GlobalSearch` / `CommandPalette`）。
3. **全局焦点保障**：
   - `WeftleafApp` 新增根级 `focus_handle: FocusHandle`，挂载到 `#weftleaf-root` 的 `.track_focus(&self.focus_handle)`，启动时自动聚焦，并在关闭浮层、切换预览模式、开关关系图谱、打开非 Markdown 预览及窗口激活无焦点时通过 `restore_focus` 保持焦点在应用根节点内，避免空状态或非编辑视图下全局快捷键失效。
4. **搜索浮层键盘导航**：
   - 为快速打开、全库搜索与命令面板增加 `↑`/`↓` 选中项切换（IME 组合态 `is_composing()` 下不拦截方向键）、`Enter` 打开当前选中项（全库搜索若当前输入与最近结果一致则直接打开选中命中，否则立即执行搜索）、`Esc` 与关闭按钮统一走 `close_active_overlay` 恢复焦点。

## 自动化验证

| 命令 | 结果 |
| --- | --- |
| `cargo fmt -p weftleaf-desktop -- --check` | 通过（0 diff） |
| `cargo clippy -p weftleaf-desktop --all-targets --locked -- -D warnings` | 通过（0 warnings） |
| `cargo test -p weftleaf-desktop --locked` | 通过（29/29，含 3 项新增搜索浮层选中步进、回车打开判定与 `Ctrl+K` 命令筛选单测） |

## 尚未真机验证项

- Windows 真机窗口视觉复核（移除顶栏搜索框后在亮/暗主题、侧栏展开/收起及 100%/150%/200% DPI 下的顶部对齐）。
- Windows 真机键盘实测：空状态/源码/预览/图谱/非 Markdown 预览下按 `Ctrl+P`、`Ctrl+K`、`Ctrl+Shift+F` 呼出与收起、`↑`/`↓`/`Enter`/`Esc` 操作，以及中文 IME 组合态下方向键不抢占候选窗。
