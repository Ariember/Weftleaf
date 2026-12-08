# 桌面端移除双栏对照并改为单按钮视图切换验证报告

> 日期：2026-12-08
> 对应改动：移除单笔记「双栏对照」模式（`ViewMode::Split`），仅保留「源码」与「预览」两种笔记视图，并将笔记页眉中的视图切换控件改为单按钮点击切换（保留多窗格左右/上下分屏与新窗口能力）。

## 改动摘要

1. **视图模型与配置兼容（[view_models.rs](../../crates/weftleaf-desktop/src/view_models.rs)、[config.rs](../../crates/weftleaf-core/src/config.rs)）**
   - `ViewMode` 精简为 `Source` / `Preview`，新增 `ViewMode::toggle()` 与 `ViewMode::toggle_tooltip()`；`ViewMode::ALL` 更新为 `[Source, Preview]`（设置页「默认工作区视图」自动仅展示「源码 / 预览」两项）。
   - `UserConfig::sanitize` 与 `ViewMode::from_config_str` 仅接受 `source` / `preview`，旧 `config.toml` 中残留的 `default_view_mode = "split"` 自动平滑回退为 `source`。
2. **笔记顶栏单按钮切换（[tabs_ui.rs](../../crates/weftleaf-desktop/src/tabs_ui.rs)、[split_panes_ui.rs](../../crates/weftleaf-desktop/src/split_panes_ui.rs)）**
   - 将活跃窗格（`render_note_tab_header`）与非活跃分屏窗格（`render_inactive_note_header`）顶栏右侧原有的三段式 `Segmented` 视图切换器替换为单个 `compact_icon_button`，与 `⋮` 更多菜单紧邻成组：
     - 当前为「源码」时显示预览图标（`Eye`），提示「当前：源码 · 点击切换到预览 (Ctrl+Shift+V)」，点击即切至预览；
     - 当前为「预览」时显示编辑图标（`PenLine`），提示「当前：预览 · 点击切换到源码 (Ctrl+Shift+V)」，点击即切至源码。
3. **命令、快捷键、CLI 与渲染分支清理（[commands.rs](../../crates/weftleaf-desktop/src/commands.rs)、[overlays.rs](../../crates/weftleaf-desktop/src/overlays.rs)、[main.rs](../../crates/weftleaf-desktop/src/main.rs)、[views.rs](../../crates/weftleaf-desktop/src/views.rs)、[preview.rs](../../crates/weftleaf-desktop/src/preview.rs)、[outline.rs](../../crates/weftleaf-desktop/src/outline.rs)、[inline_edit.rs](../../crates/weftleaf-desktop/src/inline_edit.rs)、[ui.rs](../../crates/weftleaf-desktop/src/ui.rs)）**
   - 移除 `ModeSplit` 动作、`mode_split` 快捷键条目、命令面板「视图：分栏」条目及公开 `--mode split` CLI 选项（保留隐藏向后兼容别名，旧脚本或命令传入 `--mode split` 时输出弃用警告并平滑回退至 `preview`）；`TogglePreviewMode`（`Ctrl+Shift+V`）文案更新为「切换源码 / 预览视图」并调用 `ViewMode::toggle()`。同步更新 `README.md` 与 `scripts/bench-compare-obsidian.ps1` 中的 `--mode split` 示例为 `--mode preview`。
   - 清理活跃/非活跃窗格渲染、大纲同步、标题排版与预览渲染中的 `ViewMode::Split` 双栏并排分支；多窗格左右/上下分屏（`SplitRight` / `SplitDown`）保持完整不受影响。

## 自动化验证记录（`--locked`）

| 命令 | 结果 |
| --- | --- |
| `cargo clippy --locked -p weftleaf-desktop -p weftleaf-daemon --all-targets --no-deps -- -D warnings` | 通过（0 warnings；注：`weftleaf-core/src/frontmatter.rs:338` 存在 1 处与本次无关的既有 `clippy::if-same-then-else` 告警） |
| `cargo test --locked -p weftleaf-core -p weftleaf-desktop` | `weftleaf-core` 61 passed, 0 failed；`weftleaf-desktop` 150 passed, 0 failed, 1 ignored |
| `cargo test --locked -p weftleaf-daemon --test s0_s1_integration` | 10 passed, 0 failed |

## 待 Windows 真机前台复核项

- 在 Windows 真机（100% / 150% DPI）下打开笔记确认：
  - 顶栏右侧为单个图标按钮，悬停提示准确说明当前模式与目标模式，点击一次即可在源码与预览间直切；
  - `Ctrl+Shift+V` 与单按钮状态同步，切回源码后编辑器焦点正常恢复；
  - 左右/上下分屏的多窗格中，每个非活跃窗格顶栏同样支持单按钮点击切换并自动激活对应窗格；
  - 「设置 → 界面 → 默认工作区视图」仅显示「源码 / 预览」两项，旧 `default_view_mode = "split"` 配置可平滑启动至源码视图。
