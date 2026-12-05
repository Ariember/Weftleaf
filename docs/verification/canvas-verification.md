# Weftleaf 无限白板（JSON Canvas 1.0）验证报告

## 本轮范围

按用户需求在笔记域接入原生 GPUI **无限白板（`.canvas`）**功能，复刻 Obsidian Canvas 成熟交互并完全兼容开放的 **JSON Canvas v1.0** 规范（`https://jsoncanvas.org/spec/1.0/`）；在最左侧边栏（Ribbon）新增「新建白板」入口按钮，点击后在当前笔记库根目录自动创建空白白板（`未命名.canvas`，同名冲突自动顺延编号）并直接打开。

严格遵守项目架构边界：
- 零新增第三方 crate（仅在 `weftleaf-core` 复用 workspace 已锁定的 `serde_json 1.0`，已同步更新真实 `Cargo.lock` 并通过 `--locked` 验证）；
- 原生 Rust + GPUI Kit 渲染与交互（`canvas` 批量 `PathBuilder` / GPU `quad` / `text_system().shape_line` + 原生 `Textarea`/`Input` 组合态安全内联编辑），零 WebView；
- 桌面端所有 `.canvas` 创建、读取、自动保存与外部变更检测全部经 `weftleafd` IPC 安全写入路径（带 `expected_revision`、操作日志与恢复保护），绝不直接写盘或触碰 SQLite；
- `weftleaf-cli` 继续保持零 GPUI / SQLite / `pulldown-cmark` / `notify` 依赖。

## 已实现的真实行为

1. **JSON Canvas v1.0 核心模型（`crates/weftleaf-core/src/canvas.rs`）**：
   - 完整实现 `CanvasDocument`、`CanvasNode`（`Text` / `File` / `Link` / `Group`）、`CanvasEdge`（`fromSide` / `toSide` / `fromEnd` / `toEnd` / `color` / `label`）、`CanvasColorPreset`（Obsidian 标准 6 色 `"1"`–`"6"` 与自定义 `#RRGGBB`）、`GroupBackgroundStyle` 与 `is_canvas_path` / `strip_canvas_ext`。
   - 整数坐标序列化符合 JSON Canvas 1.0 规范，自定义 `Serialize`/`Deserialize` 保留外部 `.canvas` 文件的未知扩展字段实现无损往返；当外部边省略 `fromSide`/`toSide` 时自动选择最近朝向边。
   - 节点上限 `4,000`、连线上限 `8,000`，空文件或纯空白文件自动解析为空白白板，损坏 JSON 返回 `ErrorCode::SourceUnreadable`。
2. **纯状态无限画布交互引擎（`crates/weftleaf-desktop/src/canvas_state.rs`）**：
   - `CanvasCamera` 支持世界/屏幕坐标互转、光标锚定缩放（`0.15x–3.0x`）、平移与一键自适应全部内容（`fit_to_content`）。
   - 支持单选/Shift 多选/Shift+拖拽框选（Marquee）、8 向拉伸缩放手柄（含最小尺寸收敛）、4 向连接端口拖线与目标端口吸附、拖拽分组自动联动移动内部包含的节点、20px 网格吸附开关、置顶/置底 z-order、复制节点及内部连线、删除节点自动清理关联边，以及上限 100 步的快照撤销/重做栈。
3. **原生 GPUI 无限画布渲染与操作界面（`crates/weftleaf-desktop/src/canvas_view.rs`）**：
   - 动态缩放点阵背景、分组容器与悬浮分组标题胶囊、平滑三次贝塞尔连线（支持单向/双向/无箭头切换与居中标签胶囊）、文本/笔记文件（经 daemon 异步加载正文片段预览与一键跳转打开）/网页链接卡片（安全 `http://`/`https://` 校验打开）。
   - 顶部左上状态徽标（名称、节点/连线数、脏状态/保存中/外部变更提示）、右上控制条（撤销/重做、网格吸附、缩小/重置 100%/放大/自适应视图）、底部居中 Obsidian 风格创建坞（卡片 / 笔记选择器 / 链接弹窗 / 分组）与选中节点/连线时的悬浮操作条（默认 + 6 色色板、编辑、打开笔记/链接、切换箭头、置顶/置底、复制、删除）。
   - 双击空白画布直接新建文本卡片并进入内联编辑；双击卡片/分组/连线就地弹出原生 `Textarea` / `Input`（支持 `is_composing()` IME 组合态门控）；变更经 `auto_save_delay_ms` 防抖自动保存，`Ctrl+S` 立即落盘，切页/关闭窗口/退出前自动刷新脏状态。
4. **最左侧边栏按钮、图标与工作区集成（`views.rs`、`tabs.rs`、`tabs_ui.rs`、`icons.rs`、`overlays.rs`）**：
   - 新增自主设计 Line-Duotone SVG 图标 `assets/icons/layout-dashboard.svg`（`WeftleafIcon::LayoutDashboard`）。
   - 最左侧边栏（Ribbon）在笔记域新增「新建白板」按钮（位于关系图谱下方），点击在当前笔记库根目录（`relative_path = "未命名.canvas"`, `auto_rename_on_conflict = true`）创建空白 `.canvas` 文件并在工作区打开、同步在侧栏定位。
   - 多标签页新增 `TabTarget::Canvas`，侧栏文件树、标签栏、空标签页快捷入口、状态栏与命令面板（「新建空白白板 (.canvas)」）全链路接入。

## 实际执行的命令及结果

| 命令 | 结果 | 摘要 |
| --- | --- | --- |
| `cargo fmt --all -- --check` | 通过 | 全仓格式零差异 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过 | 全工作区 7 crate 及所有测试目标零 warning / 零 error |
| `cargo test -p weftleaf-core --locked` | 通过 | **37/37 通过**（含新增 JSON Canvas 解析/往返/未知字段保留/自动选边/扩展名校验 5 项单测） |
| `cargo test -p weftleaf-desktop --locked` | 通过 | **89/89 通过**（1 项联网单测忽略；含新增 `canvas_state` 5 项单测、`.canvas` 标签路由与重命名单测、以及含 `layout-dashboard.svg` 在内的全量 SVG 校验） |
| `cargo tree -p weftleaf-cli --locked --depth 2` | 通过 | 确认 `weftleaf-cli` 继续保持零 GPUI / SQLite / `pulldown-cmark` / `notify` 依赖 |

## Windows 真机验证状态

| 验证项 | 状态 | 说明 |
| --- | --- | --- |
| 静态构建、严格 Lint 与单元自动化测试 | **已验证** | `fmt`、`clippy -D warnings`、`--locked` 单测（core 37 + desktop 89）全部通过 |
| Windows 真机窗口渲染、鼠标平移/缩放/拖拽/连线手感、中文 IME 内联编辑与 100%–200% DPI 缩放 | **未验证** | 本轮未启动交互式桌面窗口执行人工键鼠与 IME 实机验证，待真机人工交互复核 |
