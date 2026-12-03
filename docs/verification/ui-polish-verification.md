# 界面统一美化（圆角 / 浮白 / 丝滑交互）与主题切换图标 验证报告

> 日期：2026-12-03 · 分支：`kettu/session-624ef3` · 工具链：仓库固定 `rust-toolchain.toml`，全部命令带 `--locked`

## 本轮范围

1. **统一圆角尺阶**：`weftleaf-markdown::theme::radius`（`XS 6 / SM 8 / MD 10 / LG 12 / XL 16`）由桌面端 `crate::theme::radius` 复用，
   遵循同心规则（`MD` 轨道 + 2px 内衬 = `SM` 滑块）。桌面端与 Markdown 组件库（含 `examples/showcase.rs`）已无硬编码 `rounded(px(..))`；
   `gpui-component` 的 `theme.radius / radius_lg` 同步设为 `SM / LG`，按钮、输入框、开关与库内弹层同尺阶。
2. **浮白层级**：调色板新增 `canvas / surface / border_subtle / segment_thumb / status_*_border`；新增 `ui::elevation`（`raised / thumb / hovering / floating`）
   分层柔和阴影。管理面板改为「浅灰画布 + 白色悬浮卡片」，留白加大（内容区 28px、行距 14px、分组间距 20px）；快速打开、全库搜索、命令面板、
   歧义/未创建链接卡片统一 `XL` 圆角 + 悬浮阴影；横幅与提示条改用柔化描边。
3. **丝滑交互**（`crates/weftleaf-desktop/src/ui.rs`）：
   - `Segmented`：等宽分段 + 弹簧滑块（`gpui-base::spring`，中途反向点击从当前位置平滑折返），替换管理面板全部分段、顶栏视图切换、
     右侧「大纲/反链」、Mermaid 图表/源码与文件预览子模式切换；文字宽度经 `WindowTextSystem::shape_line` 实测。
   - `HoverFill`：列表行悬停底色 140ms 淡入淡出（预乘 RGB 混色，无暗边），按下加深；覆盖文件树、侧栏筛选、标签、管理面板导航、
     大纲/反链/出链、快速打开、命令面板、搜索结果与歧义候选。
   - `SpringHighlight`：管理面板导航选中底色沿列表弹性滑动；切换分类时内容 180ms 淡入上浮。
   - 浮层入场：遮罩透明度渐显 + 卡片 220ms 淡入上浮（`ease_out_quint`）。
   - 全部动画经 GPUI transition/spring/animation，遵循系统「减少动态效果」，静止后不再请求帧。
4. **左下角主题按钮**：新增第 58 枚 Line-Duotone 图标 `sun-moon.svg`（半实心圆），三种偏好各有独立图标（跟随系统 / 浅色 `sun` / 深色 `moon`）；
   切换顺序改为依据系统当前外观的 `ThemePreference::cycle_for`：`跟随系统 → 与系统相反 → 与系统相同 → 跟随系统`，
   首两次点击必定明暗翻转，唯一不变色的一步也会更换图标；提示文字显示当前实际外观与下一步目标。

## 实际执行的命令及结果

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 零警告通过 |
| `cargo build --workspace --locked` | 通过 |
| `cargo test --workspace --locked` | **101 通过 / 0 失败 / 1 忽略**（含跨进程 daemon 集成测试） |

新增单测：`ui::tests`（混色端点、透明起点无暗边、圆角尺阶单调且同心）与 `theme::tests`（主题循环三步回到起点且覆盖全部偏好、
从跟随系统出发前两次点击在浅/深系统外观下均翻转明暗）。

首次 `cargo test --workspace` 中 `s2_cli_index_rebuild_and_deleted_index_db_preserve_state_sqlite` 因测试先于 `weftleaf-cli.exe` 构建而断言失败
（与本轮改动无关）；`cargo build --workspace` 后单独重跑通过。

## 真机核验

| 验证项 | 状态 | 说明 |
| --- | --- | --- |
| Windows 11 真实 GPUI 窗口截图（`PrintWindow`，Per-Monitor DPI，`1543×1022`） | **已验证** | 独立临时 `--profile-dir` + `fixtures/demo-vault`：浅色 `--settings` 确认白色悬浮分组卡、导航选中底、分段滑块与 `XL` 圆角面板；深色 `--settings` 发现分段滑块与轨道对比不足，已新增 `segment_thumb` 修复；深色跟随系统主界面确认左下角显示半实心圆「跟随系统」图标，顶栏「分栏」、右栏「大纲」、Mermaid「图表」滑块清晰可辨、无错位重叠 |
| 滑块弹簧、悬停淡入淡出、浮层入场与分类切换动画的真实手感 | **未验证** | 静态截图无法体现动画；需人工键鼠交互复核 |
| 主题按钮连续点击的明暗反馈 | **未验证（逻辑已单测）** | 循环顺序由单测覆盖；真机点击未执行 |
| 100% / 150% / 200% 多档 DPI、减少动态效果开关 | **未验证** | 本轮未执行 |

## 已知遗留（非本轮引入）

- 预览中 CJK 避头尾：截图可见全角右括号「）」出现在行首，属 `weftleaf-markdown` 内联流换行规则，待后续处理。

## 后续增量：顶栏图标化视图切换与移除保存按钮（2026-12-03）

### 改动内容

1. **新增笔形图标 `pen-line.svg`（第 59 枚 Line-Duotone SVG 图标）**：
   - `crates/weftleaf-desktop/assets/icons/pen-line.svg` 与 `crates/weftleaf-desktop/src/icons.rs`（`WeftleafIcon::PenLine`）：24×24 网格、`1.65px` 描边与 `0.14` 浅墨填充，与 `book-open.svg`、`eye.svg` 视觉重量一致。
2. **图标分段控件支持**：
   - `crates/weftleaf-desktop/src/ui.rs`：`Segmented` 新增 `icon_item(icon, tooltip, on_click)`，图标分段轨道总高 32px（`28px` 滑块 + `2px` 同心内衬、`18px` 图标），与顶栏右侧 `32×32` 图标按钮及居中搜索框等高对齐，悬停显示原生 `Tooltip`。
   - `crates/weftleaf-desktop/src/view_models.rs`：新增 `ViewMode::icon()` 映射（`Source -> PenLine`、`Split -> BookOpen`、`Preview -> Eye`）及对应单元测试。
3. **顶栏视图切换改图标 & 移除保存按钮**：
   - `crates/weftleaf-desktop/src/views.rs`：`render_top_bar` 的 `top-view-mode` 分段控件改用笔 / 书页 / 眼睛三枚图标（悬停提示 `源码 / 分栏 / 预览 (Ctrl+Shift+V)`），并移除顶栏手动「保存」按钮（当前为实时自动保存，保留 `Ctrl+S` 快捷键、命令面板保存与非 `Saved` 状态的异常/保存中徽标）。

### 自动化校验

| 命令 | 结果 |
| --- | --- |
| `cargo fmt -p weftleaf-desktop -- --check` | 通过 |
| `cargo clippy -p weftleaf-desktop --all-targets --locked -- -D warnings` | 零警告通过 |
| `cargo test -p weftleaf-desktop --locked` | **27/27 通过**（含 `all_custom_icons_are_valid_svgs_and_loadable`、`view_mode_icons_map_to_distinct_glyphs`） |

### 真机人工验证项（未验证）

- 顶栏三枚图标分段按钮（浅色/深色主题）的像素清晰度、滑块切换动画、悬停 Tooltip 与多档 DPI 显示待真机打开应用核验。
