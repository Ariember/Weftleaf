# 全局图标放大与显式像素尺阶验证报告

- 日期：2026-12-03
- 范围：`crates/weftleaf-desktop`（`icons.rs`、`views.rs`、`file_preview_view.rs`、`graph_view.rs`、`overlays.rs`）与 `crates/weftleaf-markdown`（`code_block.rs`、`render.rs`）

## 根因分析

`theme.rs` 将全局 `theme.font_size` 设为 `14px`，导致 `gpui-component` 的 `rem` 基准同步为 `14px`（相对默认 `16px` 缩小 12.5%）。此前全应用图标与图标按钮普遍使用 `.small()` / `.xsmall()`：

- `Size::Small`：按钮仅 `21×21px`、SVG 仅 `12.25px`（24×24 网格内实际视觉字形约 `9.2px`）
- `Size::XSmall`：按钮仅 `17.5×17.5px`、SVG 仅 `10.5px`（实际视觉字形约 `7.9px`）
- `Size::Large`：空态主图标也仅 `21px`

## 改动后的显式像素尺阶（免疫 `rem` 缩放）

| 区域 / 层级 | 调整前 SVG / 按钮盒 | 调整后 SVG / 按钮盒 |
| --- | --- | --- |
| 左侧 Ribbon & 顶栏侧栏开关 | `12.25px` / `21×21px`（栏宽 `44px`） | `22px` / `36×36px`（栏宽 `48px`） |
| 顶栏 / 侧栏 / 图谱 / 文件预览工具栏按钮 | `12.25px` / `21×21px` | `20px` / `32×32px` |
| 次级标题/底栏图标按钮（大纲关闭、刷新文件树） | `10.5px` / `17.5×17.5px` | `18px` / `28×28px` |
| 底部状态栏图标按钮（重建索引） | `10.5px` / `17.5×17.5px`（栏高 `26px`） | `16px` / `24×24px`（栏高 `28px`） |
| 行内标题 / 面包屑 / 搜索框前缀 / Vault 底栏图标 | `12.25px` | `18px` |
| 文件树折叠箭头、非 MD 文件类型、归档条目图标 | `12.25px` / `10.5px` | `17px`（行高 `30px`、槽宽 `20px`） |
| 带文字标签的图标按钮（保存、打开目录、图谱操作等） | `10.5px`–`14px` | `16px` / `17px` / `19px` |
| 文件概览卡 / 图谱空态与错误主图标 | `26px` / `21px` | `36px` / `40px` |
| Markdown 预览图标（属性、Callout、代码块、复选框、图片/外链） | `11px`–`16.5px` | `13px`–`20px` |

## 验证结果

| 验证项 | 状态 | 说明 |
| --- | --- | --- |
| `cargo clippy -p weftleaf-desktop -p weftleaf-markdown --all-targets --locked -- -D warnings` | 已验证 | 零警告通过 |
| `cargo test -p weftleaf-desktop -p weftleaf-markdown --locked` | 已验证 | `weftleaf-desktop` 14/14（含新增 `icon_size_scale_is_monotonic_and_fits_button_boxes` 编译期常量断言）、`weftleaf-markdown` 8/8 通过 |
| `cargo build -p weftleaf-desktop -p weftleaf-daemon --locked` | 已验证 | Debug 双进程构建成功 |
| Windows 11 Per-Monitor DPI（125%）实机 `PrintWindow` 截屏（`1543×1022`） | 已验证 | 启动临时独立 profile 连接最新 `weftleafd.exe` 打开 `fixtures/demo-vault` 预览与大纲面板，核验 Ribbon、顶栏、侧栏、文件树、Markdown 预览、右侧大纲关闭按钮、Vault 底栏与底部状态栏所有图标放大清晰、无裁切溢出，窗口干净退出 |
| 深色主题与 100% / 150% / 200% 多档 DPI、图谱/非 Markdown 预览交互复核 | 未验证 | 需真机切换缩放与交互确认 |
