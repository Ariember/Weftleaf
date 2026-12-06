# Weftleaf 关系图谱验证报告

## 本轮范围

按用户明确需求实现原生 GPUI **关系图谱（Graph View）**：支持展示当前笔记库的双向链接 / 相对链接关系、鼠标拖拽节点时的力导向物理联动、悬停聚焦高亮邻接关系、滚轮缩放与画布平移、以及单击节点打开对应笔记（或对未创建链接节点触发新建确认弹窗）。

严格遵守项目架构边界：
- 零新增第三方 crate，`Cargo.lock` 保持锁定不变；
- 原生 GPUI 绘制（`canvas` + 批量 `PathBuilder` + GPU 圆角 `quad` + `text_system().shape_line`），零 WebView；
- 桌面端仅通过 IPC 调用 `weftleafd` 的 `get_vault_graph` 读取派生索引，不直接访问 SQLite 或改写任何 Markdown 原文；
- `weftleaf-cli` 继续保持零 GPUI / SQLite / `pulldown-cmark` / `notify` 依赖。

## 已实现的真实行为

1. **核心领域模型与 IPC 协议**：
   - `weftleaf-core` 新增 `GraphNodeKind`（`Note` / `Unresolved`）、`GraphNode`、`GraphEdge`、`VaultGraphRequest`、`VaultGraph` 及 `VaultIndexPort::get_vault_graph`。
   - `weftleaf-protocol` 新增 `ServiceRequest::GetVaultGraph` / `ServiceResponse::VaultGraphLoaded` 与 `IpcClient::get_vault_graph`。
   - `weftleaf-daemon` 在握手能力列表中声明 `"graph"` 并将请求分发至受 `state_db` 权限校验的 `LocalVaultIndex`。
2. **派生索引图谱查询（`weftleaf-storage`）**：
   - `IndexDb::get_vault_graph` 使用两次只读 SQL 扫描在内存中 `O(V + E)` 解析 `[[wikilink]]`、相对 Markdown 链接与笔记嵌入，严格隔离其他 vault，忽略外部 URL、图片附件与越界路径；同名歧义链接不随机猜测；重复/双向链接按无向边去重并累计权重；同名不同目录笔记使用去后缀相对路径消除标签歧义；支持 `include_unresolved` 开关与 `max_nodes`（默认 2,000、上限 5,000）截断保护。
3. **纯 Rust 力导向模拟与交互状态机（`crates/weftleaf-desktop/src/graph_sim.rs`）**：
   - 确定性黄金角螺旋初始排布 + 刷新时保留已有节点坐标；250 节点内精确斥力、超 250 节点自动切换 2D Barnes-Hut 四叉树（`O(N log N)`）；胡克弹簧引力、碰撞间距排斥与轻中心重力。
   - 温度（`alpha`）自动冷却至阈值后休眠，静止时零 CPU / 零帧重绘；拖拽节点时固定节点至光标位置并实时重新加热物理模拟，释放后平滑收敛。
   - 点击与拖拽分离（5px 阈值）：未超阈值释放触发 `PointerAction::OpenNode`，拖拽超过阈值则仅移动节点而不误打开笔记；空白处拖拽平移画布；滚轮以光标所在世界坐标为中心平滑缩放。
4. **原生 GPUI 图谱画布与工作台集成（`crates/weftleaf-desktop/src/graph_view.rs`、`views.rs`、`commands.rs`、`overlays.rs`、`view_models.rs`、`main.rs`）**：
   - 入口：顶部工具栏图谱图标、快捷键 `Ctrl+G`（已核对 `gpui-base 0.12.0` 与 `EditorState` 无冲突）、命令面板（`Ctrl+Shift+P` ->「打开 / 切换关系图谱」）、空态快捷提示及 CLI `--mode graph`。
   - 导航历史升级为 `NavTarget::{Note, Graph}`，支持 `Alt+Left` / `Alt+Right` 与顶部 `← →` 在笔记与关系图谱间往返。
   - 视觉与交互：亮/暗主题自适应；节点大小按连接度缩放；未创建链接节点以浅灰区分并支持顶部按钮显隐切换；悬停/拖拽节点时当前节点与邻接连线高亮为紫靛色、邻接节点保持清晰、非邻接节点与连线淡化；单击现有笔记节点立即关闭图谱并打开该笔记（遵守未保存改动保护），单击未创建节点弹出新建确认弹窗；冷启动首次索引期间自动短暂重试避免空白闪烁。

## 实际执行的命令及结果

| 命令 | 结果 | 摘要 |
| --- | --- | --- |
| `cargo fmt --all -- --check` | 通过 | 全仓格式零差异 |
| `cargo build --workspace --locked` | 通过 | 全工作区 6 crate 零警告编译通过 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过 | 全工作区所有目标与测试零 warning / 零 error |
| `cargo test --workspace --locked` | 通过 | **49/49 通过**：`weftleaf-core` 14 项、`weftleaf-storage` 15 项（含新增 `vault_graph_resolves_links_ghosts_ambiguity_and_enforces_vault_isolation`）、`weftleaf-protocol` 4 项、`weftleaf-daemon` `s0_s1_integration` 6 项 + `s2_integration` 6 项（含新增 `s2_vault_graph_ipc_live_update_and_vault_boundary`）、`weftleaf-desktop` 4 项（新增 `graph_sim` 物理收敛/休眠、单击与拖拽区分、光标中心缩放、300 节点 Barnes-Hut 单测） |
| `cargo tree -p weftleaf-cli --locked` | 通过 | 确认 `weftleaf-cli` 仍零 GPUI / SQLite / `pulldown-cmark` / `notify` 依赖 |

## Windows 真机验证状态

| 验证项 | 状态 | 说明 |
| --- | --- | --- |
| Windows 11 真实 GPUI 窗口 `--mode graph` 浅色/深色渲染（`PrintWindow`，`1543×1022`） | **已验证** | 26 篇中文笔记 + 6 个未创建节点 + 67 条关联在冷启动与热启动下均正常渲染，多簇分布清晰、中文字体无乱码、浅/深主题对比度协调、窗口可正常关闭 |
| 跨进程 Named Pipe IPC 图谱实时更新与跨库隔离 | **已验证** | `s2_vault_graph_ipc_live_update_and_vault_boundary` 实测通过（新建先前未创建的笔记后自动由 `Unresolved` 转为 `Note`，非法 `vault_id` 返回 `NotFound`） |
| 真机鼠标拖拽节点手感、悬停紫亮切换、滚轮缩放、画布平移与单击跳转笔记人工交互 | **未验证** | 点击/拖拽阈值与缩放投影逻辑已由单元测试覆盖，真实键鼠交互体验需人工在真机窗口操作复核 |
| 100% / 150% / 200% 多档 DPI 缩放与千篇级图谱交互帧率/多进程 GPU 资源实测 | **未验证** | 本轮未运行千篇级图谱真机 GPU/内存采样，未宣称未测量的性能数据 |

## 补充修复验证（旧版 `weftleafd` 导致图谱与文件预览报 `ProtocolMismatch`）

- **根因**：使用 `cargo watch -w crates/weftleaf-desktop/src -x "run -p weftleaf-desktop ..."` 仅会增量重编译桌面端 `weftleaf.exe`，不会重新构建同目录的 `weftleafd.exe`；旧版 `weftleafd.exe`（尚未包含 `open_file_preview` 与 `get_vault_graph`）继续驻留后台，而客户端握手后未校验 `HandshakeResponse.capabilities`，导致点击关系图谱或图片文件时触发服务端反序列化错误（`unknown variant`），且桌面端错误横幅未设置 `min_w_0` / `flex_1`，长错误文本溢出边框并挤出「关闭」按钮。
- **修复内容**：
  1. `weftleaf-protocol` 定义统一能力常量 `DAEMON_CAPABILITIES`、`HandshakeResponse::has_capability` / `missing_capabilities` 与穷举式 `ServiceRequest::required_capability()`；`weftleaf-daemon` 握手直接复用 `DAEMON_CAPABILITIES`。
  2. `weftleaf-desktop` 在发送 IPC 请求前先核对握手能力，若缺失则尝试重新握手一次，仍不满足时返回明确中文修复指引而非原始 serde 报文；若服务端返回 `ProtocolMismatch` 则主动重置失效连接；工作区顶部与状态栏对缺少必要能力的旧后台给出可点击「重新连接」的告警横幅。
  3. 修复 `views.rs` 中错误/提示/混合换行横幅的 `min_w_0` / `flex_1` 换行布局（防止长文本溢出右边界与挤掉按钮），并为 `graph_view.rs` 错误文本增加宽度与内边距约束；在 `README.md` 的 `cargo watch` 指引中补充重编译 `weftleaf-daemon` 说明。
  4. 停止旧版 `weftleafd.exe` 并重新构建最新 `target/debug/weftleafd.exe` 与 `weftleaf-cli.exe`，`cargo watch` 已自动重编译并拉起新版 `weftleaf.exe` 与 `weftleafd.exe`。
- **实测结果**：
  - `cargo fmt --all -- --check`：通过
  - `cargo clippy --workspace --all-targets --locked -- -D warnings`：通过（零警告）
  - `cargo test --workspace --locked`：**68/68 通过**（`weftleaf-core` 22、`weftleaf-storage` 16、`weftleaf-protocol` 6、`weftleaf-daemon` `s0_s1_integration` 6 + `s2_integration` 7、`weftleaf-desktop` 11）
  - `cargo tree -p weftleaf-cli --locked --depth 1`：通过（仍仅依赖 `clap` / `serde_json` / `tokio` / `weftleaf-core` / `weftleaf-protocol`，零 GPUI/SQLite）
  - 独立临时 profile 实机冒烟启动 `weftleaf.exe --mode graph` 与 `weftleaf.exe --file assets/weftleaf-mark.png`（连接最新 `weftleafd.exe`）：均正常展示并干净退出，后台日志零 IPC 错误；实时检查运行中的 `weftleaf-ui-dev` 后台（`weftleaf-cli status/diagnostics --json`）确认 `index_state = ready`、`indexed_sources = 7`、`recoverable_warnings = []`。
  - 人工在当前窗口内点击关系图谱与图片文件的视觉交互与多档 DPI 缩放表现仍需用户真机确认。

## 补充优化：关系图谱缩小时自动隐藏节点名称与防重叠裁剪（2026-12-06）

- **问题根因**：`graph_view.rs` 原有 LOD 仅在节点数超过 80 且节点连接度 `< 4` 时才于 `cam.zoom < 0.55` 淡出文字，且 `has_focus` 下的 `label_dimmed` 未乘以缩放淡出系数；同时字号下限锁定在 `9.5px`，导致中小型图谱和高连接度节点在缩小后仍密集展示全量名称，造成严重文字挤压。
- **改动内容**：
  1. `crates/weftleaf-desktop/src/graph_sim.rs` 新增面向全图谱的平滑缩放淡出函数 `graph_label_zoom_fade`（`LABEL_FADE_HIDE_ZOOM = 0.60` 以下完全隐藏，`0.60..=0.90` 三次 smoothstep 平滑过渡，`0.90` 以上保持完整配置透明度）、`graph_label_alpha`（悬停/拖拽焦点节点在任意缩放比例下始终以完整透明度显示，普通/邻接/淡化节点统一遵循缩放淡出）及 `LabelRect` 屏幕空间碰撞包围盒。
  2. `crates/weftleaf-desktop/src/graph_view.rs` 调整 `paint_graph_canvas` 为先按 3 层 z-order 绘制所有节点圆与光晕，再按「焦点节点 → 邻接节点 → 当前文档 → 高连接度节点 → 稳定索引」顺序对可见标签执行屏幕空间防重叠裁剪与逆序绘制（焦点节点永不裁剪且字号下限提升至 `11.0px`）；缩小到隐藏阈值以下且无悬停时直接跳过全部文本排版。
  3. 新增 3 项单元测试覆盖缩放淡出边界/单调性/NaN 保护、悬停与缩小状态透明度及 `LabelRect` 带边距碰撞判定。
- **实测结果**：
  - `rustfmt --edition 2024 --check crates/weftleaf-desktop/src/graph_sim.rs crates/weftleaf-desktop/src/graph_view.rs`：通过
  - `cargo build -p weftleaf-desktop --locked`：通过（零 warning）
  - `cargo test -p weftleaf-desktop --locked`：**97/97 通过**（1 项需联网单测 ignored，含新增 3 项图谱标签淡出与碰撞单测）
  - `cargo clippy --no-deps -p weftleaf-desktop --all-targets --locked -- -D warnings`：`graph_sim.rs` 与 `graph_view.rs` 零 warning（既有未改动文件 `inline_edit.rs` 存在 4 处 `collapsible_if`）
  - Windows 真机滚轮缩放淡入淡出视觉、悬停显示焦点标签交互手感与多档 DPI 缩放表现：**未验证**（需在真机窗口实操复核）。
