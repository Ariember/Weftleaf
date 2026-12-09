# 桌面端窗口化与窄宽防遮挡布局验证报告

> 日期：2026-12-08
> 对应改动：修复软件在窗口化（含左右侧栏同时展开、较窄窗口或多分屏窗格）场景下的页眉重叠、文件名被挤没、悬浮栏叠压及状态栏/横幅溢出问题。

## 问题根因与修复范围

1. **文件预览顶栏重叠与文件名消失（[file_preview_view.rs](../../crates/weftleaf-desktop/src/file_preview_view.rs)）**
   - 原实现中，顶栏左侧路径容器缺少 `flex_1()` 与 `overflow_hidden()`，目录前缀未设置 `min_w_0()` 与截断，导致窄宽下文件名先被压缩至 `0px` 消失，随后「格式徽章 / 只读预览」胶囊溢出覆盖右侧「复制」等操作按钮。
   - 修复：为顶栏启用 `flex_wrap` 响应式换行；左侧容器采用 `flex_1().flex_basis(px(220.0)).min_w_0().overflow_hidden()`，为分隔线与图标补充 `flex_none()`；路径组内目录前缀使用 `flex_shrink(10.0).min_w_0().truncate()` 优先省略、文件名使用 `flex_shrink(1.0).min_w_0().truncate()` 保持可读，并添加悬浮完整路径 Tooltip；右侧操作按钮统一为 `compact_icon_button` / `.compact()` 并支持窄宽折行；同步修复表格/代码/归档摘要栏与归档条目行截断。
2. **笔记顶栏与分屏非活动顶栏（[tabs_ui.rs](../../crates/weftleaf-desktop/src/tabs_ui.rs)、[split_panes_ui.rs](../../crates/weftleaf-desktop/src/split_panes_ui.rs)）**
   - 原实现中目录前缀硬编码为 `flex_none()` 且左侧容器缺少 `flex_1().overflow_hidden()`，深层目录在窗口化或分屏下同样会将标题挤没并覆盖右侧模式切换与菜单按钮。
   - 修复：统一改为与文件预览顶栏一致的 `flex_wrap` + `flex_basis(px(180.0))` + 目录优先截断（`flex_shrink(10.0)`）+ 完整路径悬浮提示方案。
3. **无限白板悬浮栏与关系图谱底栏（[canvas_view.rs](../../crates/weftleaf-desktop/src/canvas_view.rs)、[graph_view.rs](../../crates/weftleaf-desktop/src/graph_view.rs)）**
   - 白板顶部左右两个独立 `absolute` 浮条在窄窗口下会直接叠压；合并为单一 `left(14) + right(14)` 响应式 `flex_wrap` 顶行，左胶囊标题截断、底部工具坞支持 `flex_wrap` 与 `max_w_full`。
   - 关系图谱左下状态浮条补充 `right(12)`、`max_w_full` 与文本截断，避免长路径溢出窗口右边界。
4. **底部状态栏、顶部提示横幅与最小窗口尺寸（[views.rs](../../crates/weftleaf-desktop/src/views.rs)、[main.rs](../../crates/weftleaf-desktop/src/main.rs)、[split_panes_ui.rs](../../crates/weftleaf-desktop/src/split_panes_ui.rs)）**
   - 状态栏左右两侧补充 `min_w_0`、`overflow_hidden`、`whitespace_nowrap` 与摘要截断；顶部外部变更/过期定位/未保存导航提示横幅补充 `w_full().min_w_0().flex_wrap()` 防止文字与按钮重叠。
   - 为主窗口设置 `window_min_size: 680 × 460`、独立弹窗新窗口设置 `window_min_size: 480 × 360`。

## 自动化验证记录（`--locked`）

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --all` | 通过 |
| `cargo test -p weftleaf-desktop --locked` | 144 passed, 0 failed, 1 ignored |
| `cargo clippy -p weftleaf-desktop --locked --no-deps --all-targets -- -D warnings` | 通过（0 warnings） |

## 待 Windows 真机前台复核项

- 在 Windows 真机窗口化（如 1220×780 展开双侧栏、960×700、680×460 最小窗口及左右分屏）与 100% / 150% / 200% DPI 下目视核对：
  - 深层目录文件（如 `.pid` / `.json` / `.csv` / 图片）预览顶栏不重叠、文件名保持可见、悬浮显示完整路径、极窄宽时操作区整齐折行；
  - 深层目录 Markdown 笔记在主窗格与分屏非活动窗格顶栏不重叠；
  - 无限白板顶部左右浮条、底部工具坞、关系图谱底栏与底部状态栏在窄窗下无叠压或越界裁切。
