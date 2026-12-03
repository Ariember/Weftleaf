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
