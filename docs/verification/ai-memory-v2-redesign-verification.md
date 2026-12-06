# AI 记忆 v2 架构重设计与桌面端精简验证报告

- **日期**：2026-12-06
- **分支 / 工作树**：`kettu/aiecodekettukettu-ai`（Windows x64 MSVC）
- **工具链**：Rust `1.100.1-x86_64-pc-windows-msvc`，全量 `--locked` 验证，`Cargo.lock` 零变更

## 本轮范围

按用户确认的三项核心产品决策（退出 `RuleBinding` 硬规范自动下发、人类编辑不自动锁死而改为显式保护 + `rev` 乐观并发、直接切至 `--client <slug>` 最小架构并自动从 `state.sqlite` v3 原地迁移至 v4），完成阶段 1 至阶段 4 的端到端重设计：

1. **阶段 1（`weftleaf-core` / `weftleaf-protocol` / `weftleaf-storage`）**：两层自主记忆模型（`global` / `project`）、固定短 ID（`m_...`）与条目绑定短修订令牌 `rev`（`r_<12-hex>`）、`MemoryStatus::{Active, Trashed}`、显式 `protected`、`state.sqlite` schema v3→v4 原地迁移、`LocalMemoryService` 授权开发目录与真实 Git worktree 共享、实体回收站 `.weftleaf/trash/<id>.md`、双侧高置信凭据拦截、传输层 `op_id` 幂等与 `memory_activities` 撤销。
2. **阶段 2（`weftleaf-daemon` / `weftleaf-cli`）**：`weftleafd` 连接级 `AuthContext::AiClient { client, session_project }`、`policy_epoch` 在线即时失效、`weftleaf-cli mcp serve --client <slug> [--project-root <dir>]` 官方 `rmcp 3.12.1` 5 工具 stdio 桥（`list_memories` / `read_memory` / `remember` / `update_memory` / `forget_memory`）与 `roots` / `cwd` / Git worktree 项目解析、新版 `client` / `memory` / `agent` CLI。
3. **阶段 3（`weftleaf-desktop`）**：精简 **设置 → AI 与记忆**（总开关、外部 AI 客户端单预设配置片段与诊断、授权开发目录、默认折叠的高级存放位置）与重构 **记忆工作台**（极简顶栏显式保护/双向移动/回滚/移入回收站 + 侧栏「记忆 / 最近变更一键撤销 / 回收站恢复与清除」三页签）。
4. **阶段 4（集成测试与文档）**：重写跨进程 `s3_integration` 与官方 `rmcp` SDK `s4_mcp_integration`，更新 [ADR-006](../adr/006-deterministic-rule-selection-and-progressive-disclosure.md)、[ADR-007](../adr/007-scoped-autonomous-memory-write.md)、[ADR-010](../adr/010-dual-domain-vault-and-global-project-memory.md)、[WEFTLEAF_SPEC.md](../WEFTLEAF_SPEC.md) 与 [IMPLEMENTATION_STATUS.md](../IMPLEMENTATION_STATUS.md)。

## 已实现的真实行为

- **AI 自主决定全局与项目层**：活跃 AI 客户端通过 `remember` / `update_memory` 自主决定写入 `project` 或 `global` 并支持跨层移动（保留原短 ID `m_...`）；每层 300 条硬上限、单条 8 KiB 上限、约 12 KiB 列表字节预算。
- **跨客户端共享 + 跨项目与个人笔记严格隔离**：同一项目内 Codex 与 Claude Code 等客户端共享两层记忆；切换仓库自动隔离旧项目记忆；未命中授权开发目录时自动降级为仅 `global`（拒绝写入 `project`）；个人笔记库（`VaultKind::Notes`）对 AI 客户端完全不可见。
- **人类干预不自动锁死，显式保护硬拦截**：人类在桌面端正常编辑并实时保存不会自动锁死条目，AI 凭最新 `rev` 仍可继续维护（旧 `rev` 返回 `RevisionConflict`）；显式开启「保护」后服务端硬拒 AI 更新/移动/遗忘；所有变更进入 `memory_activities` 支持一键撤销，遗忘文件物理移至 `.weftleaf/trash/<id>.md` 并可恢复或永久清除。
- **连接级鉴权与实时停权**：`weftleafd` 握手必须校验 `client_slug + client_token`（明文凭据仅存于 `<profile>/clients/<slug>.token`，复制给宿主的片段零明文凭据）；伪造 `ClientKind::Desktop` 携带客户端凭据仍严格受限并拒绝一切非记忆管理 IPC；关闭总开关或撤销客户端通过 `policy_epoch` 在已连接会话立即生效。
- **安全与故障边界**：写入与读取双侧拦截高置信敏感凭据（不回显原文）；MCP 桥自动注入 `op_id` 防超时重试重复落盘；物理删除并重建 `index.sqlite` 保留全部 `state.sqlite` 客户端、记忆元数据与活动日志。
- **备份与恢复口径**：完整备份需同时保留记忆根目录（`.md` 与 `.weftleaf/trash/`）及 `<profile>/state.sqlite`；仅保留 Markdown 文件目录时，可迁移内容文本但不会继承 `state.sqlite` 中的 `protected` 锁定态、客户端凭据与活动历史。

## 关键文件与架构变化

- `crates/weftleaf-core/src/{model.rs, config.rs, memory.rs, ports.rs, lib.rs}`：AI 记忆 v2 领域模型、短 ID/短 `rev`、Markdown frontmatter 补丁（无损保留未知键与换行、忽略正文权限键）、凭据检测、5 工具契约与预设片段生成器。
- `crates/weftleaf-protocol/src/{endpoint.rs, messages.rs, client.rs, framing.rs, lib.rs}`：`client_slug + client_token` 握手、`clients/<slug>.token` 本地存储、`CAPABILITY_MEMORY_V2 = "memory_v2"` 与受限请求白名单。
- `crates/weftleaf-storage/src/{state_db.rs, memory_db.rs, memory_store.rs, config_store.rs, storage.rs}`：schema v3→v4 原地迁移（旧 `active_rule`/`human_locked` 自动映射 `protected=1`，旧 `archived`/`rejected`/`superseded` 映射为 `trashed`）、`LocalMemoryService` 完整实现与编辑钩子对齐。
- `crates/weftleaf-daemon/src/{main.rs, indexer_worker.rs}`：`AuthContext::AiClient`、`policy_epoch` 校验、v2 分发与旧测试签名更新。
- `crates/weftleaf-cli/src/{mcp_bridge.rs, memory_cmd.rs, main.rs}`：`rmcp 3.12.1` 5 工具 stdio 桥（含 `on_initialized` / `on_roots_list_changed`、`#[allow(deprecated)] peer.list_roots()`、Windows `file://` 解码与断线重连项目恢复）及新版管理/Agent CLI。
- `crates/weftleaf-desktop/src/{service_client.rs, view_models.rs, ai_bindings_ui.rs, memory_ui.rs, views.rs}`：精简后的「设置 → AI 与记忆」与新版记忆工作台（`ai_bindings_ui.rs` 由 1,953 行精简至约 655 行）。
- `crates/weftleaf-daemon/tests/{s0_s1_integration.rs, s3_integration.rs, s4_mcp_integration.rs}`：v2 跨进程与官方 `rmcp` SDK 集成测试。

## 实际执行的命令及结果

| 命令 | 结果 | 说明 |
| --- | --- | --- |
| `cargo fmt --all -- --check` | **通过** | 零格式差异 |
| `cargo clippy -p weftleaf-core -p weftleaf-protocol -p weftleaf-storage -p weftleaf-daemon -p weftleaf-cli --all-targets --locked -- -D warnings` | **通过** | 后端与 CLI 全部 target 零警告 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | **4 处既有文件提示** | 本次修改的全部文件零警告；仅未改动的 `crates/weftleaf-desktop/src/inline_edit.rs` 存在 4 处既有 `clippy::collapsible_if`（按规则不擅自覆盖无关代码） |
| `cargo build --workspace --locked` | **通过** | `weftleafd.exe`、`weftleaf-cli.exe`、`weftleaf.exe` 全量构建成功 |
| `cargo test --workspace --locked` | **315 通过 / 0 失败 / 2 ignored** | `weftleaf-cli` 1、`weftleaf-core` 49、`weftleaf-daemon` 单测 6 + `s0_s1` 10 + `s2` 11 + `s3` 2 + `s4_mcp` 1、`weftleaf-desktop` 122（1 联网 ignored）、`weftleaf-markdown` 44（1 doc-test ignored）、`weftleaf-protocol` 16、`weftleaf-storage` 53 |
| `cargo tree -p weftleaf-cli --locked --depth 2` | **通过** | 确认零 `gpui*` / `rusqlite` / `pulldown-cmark` / `notify` / `weftleaf-daemon` 依赖 |
| `git diff --stat Cargo.lock` | **空输出** | 零新增/改动外部依赖 |

## Windows 真机验证状态

- **已验证（自动化实机进程）**：在 Windows 11 宿主机实际运行真实 `weftleafd.exe`（Windows Named Pipe）、真实 `weftleaf-cli.exe`（`memory roots add` / `client add` / `agent --client codex remember` / `mcp serve --client ...`）与官方 `rmcp` SDK 客户端，覆盖认证、跨客户端共享、项目与笔记隔离、`GlobalOnly` 降级、凭据拦截、跨层移动保 ID、保护锁、回收站、活动撤销与在线撤权。
- **未验证（需人工真机交互复核）**：
  - `weftleaf.exe` 桌面端真机窗口打开后的视觉排版、按钮点击交互、折叠态高级卡片、记忆工作台「记忆 / 最近变更 / 回收站」三页签切换与保护/移动/撤销反馈。
  - Windows 中文输入法（IME）在设置页目录输入、记忆编辑器及重命名场景下的组合态交互。
  - 100% / 150% / 200% 多档 Per-Monitor DPI 缩放与亮暗主题视觉一致性。
  - 真实外部 AI 宿主（Codex CLI、Claude Code、Cursor）接入新 `--client <slug>` 5 工具 MCP 桥时的实时 `roots` 协议回调与多会话实测。

## 性能数据及测量条件

本轮为记忆架构与管理界面重设计，未执行新一轮 V1/V2/V4 多进程内存与 GPU 基准采集；历史基线继续以 [s2-verification.md](s2-verification.md) 与 [system-tray-resident-verification.md](system-tray-resident-verification.md) 为准，不宣称未实测的新数字。

## 未验证项、失败项与原因

- **无失败测试**：全部 315 项自动化测试通过（2 项既有 `ignored`：1 项需外网图片的桌面单测 + 1 项 `weftleaf-markdown` doc-test）。
- **未验证项**：上述 Windows GUI 实机视觉/IME/DPI 人工复核与真实外部 Codex/Claude Code/Cursor 宿主实测（自动化测试环境无法替代可见窗口人工交互与外部账号宿主执行）。
- **全仓 Clippy 说明**：`crates/weftleaf-desktop/src/inline_edit.rs` 中存在 4 处既有 `clippy::collapsible_if`（非本轮改动文件），未擅自修改无关代码。

## 已知限制

- 外部宿主若不支持 MCP `roots` 且未在启动参数传入 `--project-root` 或未从已授权目录启动，会话将安全退化为仅访问 `global` 层（会在 `list_memories` 的 `project_unresolved_reason` 中给出清晰提示）。
- `rmcp 3.12.1` 中 `Peer::list_roots` 带有上游 `#[deprecated]` 标记（SEP-2577 过渡期），当前桥接层局部使用 `#[allow(deprecated)]` 保持兼容，待后续升级锁定依赖时再迁移。

## 下一阶段入口

1. 启动新版 `weftleaf.exe` 对「设置 → AI 与记忆」与「记忆工作台（记忆 / 最近变更 / 回收站）」完成真机视觉、IME 与多档 DPI 复核。
2. 在本机 Codex CLI / Claude Code / Cursor 中粘贴新版 `--client <slug>` 配置片段，执行真实跨会话自主读写与跨项目切换实测。
