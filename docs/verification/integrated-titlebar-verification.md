# 集成式无边框顶栏与窗口控制验证报告

> 日期：2026-12-06  
> 分支：`kettu/obsidian`  
> 状态：`已实现待验证`

## 改动摘要

1. **移除原生操作系统顶部标题栏**（`crates/weftleaf-desktop/src/main.rs`）：
   - 在 `WindowOptions.titlebar` 中启用 `appears_transparent: true`，保留 `title: Some("Weftleaf · 笺织".into())` 供任务栏与 Alt-Tab 展示，同时保留原生缩放边框与系统菜单能力。
2. **窗口控制按钮与右侧边栏开关并列**（`crates/weftleaf-desktop/src/tabs_ui.rs`）：
   - 在 `render_workspace_tab_bar` 右端紧邻「大纲预览」右侧边栏开关（`toggle-inspector-btn`）绘制贴齐右上角、占满顶栏高度的最小化（`—`）、最大化/还原（`❐`/`□`，随 `window.is_maximized()` 实时切换）、关闭（`✕`，悬停红底白字）三个控制按钮。
   - Windows 平台通过 `WindowControlArea::{Min, Max, Close}` 交由原生 `WM_NCHITTEST` 处理，支持原生最大化/还原、Windows 11 Snap Layout 悬浮与 `WM_CLOSE`（完整兼容托盘驻留与关闭前自动落盘）；Linux 平台保留 `on_click` 回退。
3. **顶栏空白区原生拖拽**（`crates/weftleaf-desktop/src/views.rs`、`crates/weftleaf-desktop/src/tabs_ui.rs`）：
   - 在标签栏 `+` 按钮右侧的弹性空白区、空标签栏空白区、右侧边栏开关与窗口按钮之间，以及左侧栏展开后顶栏右侧空白区挂载 `WindowControlArea::Drag`，支持原生拖动窗口、双击最大化/还原与边缘贴靠（Aero Snap），且不干扰标签页或工具按钮点击。

## 自动化验证记录

| 检查项 | 命令 | 结果 |
| --- | --- | --- |
| 格式化检查 | `cargo fmt -p weftleaf-desktop -- --check` | 通过 |
| 静态检查 | `cargo clippy -p weftleaf-desktop --locked -- -D warnings` | 通过（零警告） |
| 桌面端单元测试 | `cargo test -p weftleaf-desktop --locked` | 通过（89 passed, 0 failed, 1 ignored） |

## 未验证项（需 Windows 真机人工复核）

- [ ] 窗口启动后顶部不再出现原生系统标题栏，顶栏与标签页/右侧边栏开关/最小化·最大化·关闭按钮对齐视觉效果（浅色与深色主题）
- [ ] 在标签栏空白处与左侧栏顶栏空白处拖动窗口、双击最大化/还原及拖至屏幕边缘 Aero Snap
- [ ] 鼠标悬停最大化按钮触发 Windows 11 Snap Layout 浮层，以及最大化状态下右上角贴边点击关闭按钮（含关闭到托盘 / 自动落盘）
- [ ] 100% / 125% / 150% / 200% 多档 DPI 缩放与窗口四边缩放手柄手感
