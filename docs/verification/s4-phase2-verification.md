# S4（Phase 2）官方 `rmcp` MCP stdio 桥、桌面端绑定管理与真实 Codex 跨会话闭环验证报告

- **日期**：2026-12-05
- **范围**：[WEFTLEAF_SPEC.md](../WEFTLEAF_SPEC.md) 第 16、17、25 章 **S4（Phase 2）**
- **依赖变更**：新增锁定依赖 `rmcp = "=3.12.1"`（关闭默认 `chrono` feature；`weftleaf-cli` 运行时启用 `base64`、`macros`、`server`、`transport-io`；`weftleaf-daemon` 仅 `dev-dependencies` 启用 `client`、`transport-child-process`），已提交更新后的 [Cargo.lock](../../Cargo.lock) 并更新 [DEPENDENCY_BASELINE.md](../DEPENDENCY_BASELINE.md)

## 本轮范围

1. 基于 S3（Phase 1）已落地的 `weftleafd` 连接级 `AuthContext` 鉴权与四个核心记忆 IPC 接口，引入官方 Rust MCP SDK `rmcp = "=3.12.1"` 实现 `weftleaf-cli mcp serve --binding <id>` stdio 桥。
2. 暴露首版四个核心记忆工具（`get_project_context`、`search_memory`、`read_source`、`memory_write`），并在 MCP `ServerConfig.instructions`（旧别名 `ServerInfo.instructions`）注入行为契约。
3. 补齐桌面端 **设置 → AI 与记忆**（项目与记忆库关联管理、可撤销客户端绑定创建/实时权限切换/立即撤权、一键复制 Codex TOML / `codex mcp add` / 通用 `mcpServers` JSON / 薄 `AGENTS.md` 片段、结构化读写审计流水）以及 `weftleaf-cli binding config` 检查输出命令。
4. 通过官方 `rmcp` SDK 客户端跨进程集成测试与本机真实 `codex-cli 0.173.0` 三段跨会话自主读写闭环验收。

## 已实现的真实行为

1. **官方 `rmcp` stdio MCP 桥（`weftleaf-cli mcp serve --binding <id>`）**：
   - 启动时从当前用户本地 profile 目录 `<profile_dir>/bindings/<binding_id>.token` 读取绑定凭据（或显式 `--token`），以 `ClientKind::McpBridge` 与 `weftleafd` 完成连接级握手鉴权；非法或已撤销绑定立即失败退出。
   - 保持 `stdout` 仅输出 MCP JSON-RPC 帧，诊断与握手日志严格写 `stderr` 与 `<profile_dir>/logs/mcp-bridge.log`，绝不输出正文、凭据或欢迎横幅。
   - 四个工具完整声明 MCP `ToolAnnotations`（三只读工具 `read_only_hint = true`，`memory_write` `read_only_hint = false, idempotent_hint = true`，全部 `open_world_hint = false`），并在同一响应对象上同时生成模型易读的简洁文本 `content` 与精确结构化 `structured_content`，强制执行 UTF-8 字节输出预算上限（默认 32 KiB，服务端硬上限 64 KiB）。
   - 管道意外断开时仅以原绑定凭据尝试单次重连，绝不提权或绕过撤权。
2. **`ServerConfig.instructions` 行为契约与外部片段生成器**：
   - 在 `weftleaf-core::memory::WEFTLEAF_MCP_INSTRUCTIONS` 中统一定义三类读取时机（规划/修改前、切路径/模块后、同类报错重试前）、三类写入时机（用户明确纠偏、验证过的踩坑、跨会话架构决策）、禁写清单（临时日志/聊天流水/未验证猜测/凭据）以及 `ai_unreviewed` / 全局只读 / `idempotency_key` + `expected_revision` 自纠错规则。
   - 统一提供 `format_codex_mcp_toml_snippet`、`format_codex_mcp_add_command`、`format_generic_mcp_json_snippet` 与 `format_thin_agents_md_snippet`，供桌面端一键复制与 `weftleaf-cli binding config` 检查输出；生成片段绝不含明文凭据，绝不自动改写外部文件。
3. **桌面端项目/客户端绑定配置与审计流水（`SettingsSection::AiAndMemory`）**：
   - 在设置面板新增「AI 与记忆」分区（并接入命令面板「配置 AI 记忆绑定与 MCP 客户端」与记忆治理条「AI 接入」快捷按钮）。
   - 支持选择本地代码目录并关联已注册的「项目记忆库」与可选只读「全局记忆库」。
   - 支持创建绑定（默认关闭项目自主写入，符合 ADR-007 一次性显式授权）并自动将令牌安全保存至本地 profile 目录；支持在线切换「项目自主写入 / 全局只读挂载」、立即撤销绑定（同步清理本地 token）、一键复制 Codex/JSON/薄 `AGENTS.md` 片段，以及查看结构化读写审计流水。

## 关键文件与架构变化

- 依赖与锁定：[Cargo.toml](../../Cargo.toml)、[Cargo.lock](../../Cargo.lock)、[crates/weftleaf-cli/Cargo.toml](../../crates/weftleaf-cli/Cargo.toml)、[crates/weftleaf-daemon/Cargo.toml](../../crates/weftleaf-daemon/Cargo.toml)
- 核心契约与片段：[crates/weftleaf-core/src/memory.rs](../../crates/weftleaf-core/src/memory.rs)、[crates/weftleaf-core/src/lib.rs](../../crates/weftleaf-core/src/lib.rs)
- CLI 与 MCP 桥：[crates/weftleaf-cli/src/mcp_bridge.rs](../../crates/weftleaf-cli/src/mcp_bridge.rs)、[crates/weftleaf-cli/src/main.rs](../../crates/weftleaf-cli/src/main.rs)、[crates/weftleaf-cli/src/memory_cmd.rs](../../crates/weftleaf-cli/src/memory_cmd.rs)
- 桌面端绑定与审计界面：[crates/weftleaf-desktop/src/ai_bindings_ui.rs](../../crates/weftleaf-desktop/src/ai_bindings_ui.rs)、[crates/weftleaf-desktop/src/settings_panel.rs](../../crates/weftleaf-desktop/src/settings_panel.rs)、[crates/weftleaf-desktop/src/service_client.rs](../../crates/weftleaf-desktop/src/service_client.rs)、[crates/weftleaf-desktop/src/view_models.rs](../../crates/weftleaf-desktop/src/view_models.rs)、[crates/weftleaf-desktop/src/overlays.rs](../../crates/weftleaf-desktop/src/overlays.rs)、[crates/weftleaf-desktop/src/memory_ui.rs](../../crates/weftleaf-desktop/src/memory_ui.rs)、[crates/weftleaf-desktop/src/vault_manager.rs](../../crates/weftleaf-desktop/src/vault_manager.rs)、[crates/weftleaf-desktop/src/views.rs](../../crates/weftleaf-desktop/src/views.rs)
- 跨进程 SDK 集成测试：[crates/weftleaf-daemon/tests/s4_mcp_integration.rs](../../crates/weftleaf-daemon/tests/s4_mcp_integration.rs)
- 依赖边界保持不变：`weftleaf-core` 零 UI/SQLite/IPC/MCP 依赖，`weftleaf-cli` 零 GPUI/SQLite/`pulldown-cmark`/`notify`/`chrono`/`weftleaf-daemon` 依赖，`weftleaf-desktop` 与 `weftleafd` 运行时不链接 `rmcp`。

## 实际执行的命令及结果

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过（exit 0） |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过，全工作区 7 个 crate 零警告 |
| `cargo build --workspace --locked` | 通过 |
| `cargo test --workspace --locked` | **211/211 通过**（0 失败，2 ignored：1 项联网远程图片测试 + 1 项 markdown doc-test） |
| `cargo tree -p weftleaf-cli --locked --depth 2` 及禁用依赖过滤检查 | 通过，确认零 `gpui`/`rusqlite`/`pulldown-cmark`/`notify`/`chrono`/`weftleaf-daemon`/`weftleaf-storage`/`weftleaf-markdown` 依赖 |
| 隔离 profile 真实 `codex-cli 0.173.0` 三段跨会话 E2E 脚本 | 通过（3/3 会话 exit 0，完整闭环与审计核验见下节） |
| 隔离 profile `weftleaf.exe --profile-dir <tmp> --settings` 冒烟启动 | 进程稳定存活 3s 零 panic，自动拉起隔离 `weftleafd.exe` |

### 测试分布明细（211 passed）

- `weftleaf-cli`：4 passed（工具路由与注解、L0/L1 结构化与文本双输出一致性、UTF-8 字节预算截断）
- `weftleaf-core`：36 passed（新增 `WEFTLEAF_MCP_INSTRUCTIONS`、Codex TOML / `codex mcp add` / 通用 JSON / 薄 `AGENTS.md` 片段零凭据泄漏单测）
- `weftleaf-protocol`：6 passed
- `weftleaf-storage`：29 passed
- `weftleaf-markdown`：32 passed（1 doc-test ignored）
- `weftleaf-desktop`：82 passed（1 项联网测试 ignored；新增 `ai_bindings_ui` 4 项单测及 7 分区设置面板一致性测试）
- `weftleaf-daemon` 跨进程集成测试：
  - `s0_s1_integration`：7 passed
  - `s2_integration`：10 passed
  - `s3_integration`：3 passed
  - `s4_mcp_integration`：**2 passed**（真实 `rmcp` SDK `TokioChildProcess` 客户端对接 `weftleaf-cli.exe mcp serve` + `weftleafd.exe`：协议握手、`ServerConfig.instructions`、四工具发现、L0/L1/L2、幂等重放/冲突/自纠错/全局拒写、跨项目与笔记隔离、双桥共用单实例、在线即时撤权及全部断开后空闲自动退出）

## Windows 真机验证状态

### 已验证（本机 Windows 11 真实进程与真实 Codex 客户端）

- **真实编码客户端**：`codex-cli 0.173.0`（OpenAI Codex CLI，通过每次调用临时 `-c mcp_servers.weftleaf=...` 与 `--ephemeral` 注入，零修改本机 `~/.codex/config.toml`）。
- **实际协商协议模式**：经 `weftleaf-cli mcp serve` 桥日志实测，本机 `codex-cli 0.173.0` 与 `rmcp 3.12.1` 使用 **MCP `2026-07-28` 内联生命周期（`mode=inline`）**直接完成工具发现与调用（同时跨进程 `rmcp` SDK 测试已覆盖传统 `initialize` 握手路径）。
- **三段真实跨会话闭环实测记录**（全程关闭 GUI，共用单实例 `weftleafd.exe`，`instance_id = e3f459ee-1f6a-4a8a-a17c-35ded8bf2e3f`）：
  1. **Session 1（exit 0）**：针对 `src/pipe_framing.rs` 调用 `get_project_context`，正确按序命中项目规则 `PROJECT_RULE_MAX_FRAME_64K`、宿主 `AGENTS.md` 规则 `HOST_RULE_LOCKED_BUILD` 与全局规则 `GLOBAL_RULE_NO_PANIC`；验证源码踩坑后自主调用 `memory_write` 创建 `c159e2f6-d981-4a40-8b26-715305ddcc59` 并落盘为 `pitfall-windows-named-pipe-error-pipe-busy-backoff.md`；重复提交相同 `idempotency_key` 命中幂等重放；以 `memory_id + expected_revision` 完成自纠错更新（新版本 `b3:b4edafad...` 包含 `VERIFIED_BACKOFF_25MS_CODEX_S4`）。
  2. **Session 2（exit 0，全新 `--ephemeral` 会话，GUI 关闭状态）**：在无共享聊天上下文下通过 `get_project_context` → `search_memory(tags=["windows/named-pipe"])` → `read_source` 跨会话召回 Session 1 写入的条目，返回明确标注 `trust_badge=ai_unreviewed` 与 `VERIFIED_BACKOFF_25MS_CODEX_S4`；显式尝试调用 `memory_write(target_scope="global")` 被 `weftleafd` 硬拒绝并返回 `PermissionDenied`。
  3. **Session 3（exit 0，Project B / Binding B 跨项目隔离验证）**：`get_project_context` 返回 `0` 条规则与 `0` 个标签；检索 `VERIFIED_BACKOFF_25MS_CODEX_S4` 与普通笔记库金丝雀词 `PRIVATE_DIARY_SECRET_777` 均返回 `total_hits = 0`，零越权泄漏。
  4. **结构化审计实测**：`weftleaf-cli memory audit` 完整记录每次 `[agent]` 调用（`get_project_context` 3–4ms、`memory_write_create` 28ms、`memory_write_update` 38ms、`search_memory` 1ms、`read_source` 1ms），无全文与凭据落日志。
- **未测试的其他 AI 客户端**：Claude Code、Cursor、Windsurf 等本轮未执行实机接入测试，按规格第 16.7 节保持标记为「未验证」。

## 性能数据及测量条件

- 在上述 Windows 11 真机（Intel i9-14900HX / 31.6 GiB RAM）隔离小库闭环实测中，单次 `weftleafd` 记忆 IPC 服务端耗时：`get_project_context` 3–4 ms、`search_memory` 1–2 ms、`read_source` 1 ms、`memory_write_create/update` 22–38 ms。
- 完整 V1–V4 多进程内存/GPU 基准留待 S5 统一口径测量，本轮不宣称未测量的总内存数字。

## 未验证项、失败项与原因

- **失败项**：无。
- **未验证项（需人工在真机交互复核）**：
  - 桌面端 **设置 → AI 与记忆** 页面的视觉布局、目录选择器弹窗、开关实时切换、一键复制剪贴板交互、中文 IME 组合态输入及 100%–200% 多档 DPI 缩放体验（自动化脚本无法替代人工目视与真实键鼠/IME 交互）。
  - Claude Code、Cursor 等其他外部 MCP 客户端尚未实机验证（暂列为「未验证」）。

## 已知限制

- 桌面端「AI 与记忆」当前支持新建代码项目关联与新建/开关/撤销客户端绑定，暂未在 UI 中内联提供“编辑既有项目全局库关联”的二级弹窗（可通过 `weftleaf-cli project set-global` 完成）。
- 受限 `allow_project_write = false` 写入的 `.weftleaf/proposals/` 候选队列在桌面端尚未提供独立聚合列表视图。
- 本地版本文档包（第 15 章 `docpack` / `search_docs`）按既定产品决策拆至 S4 闭环后的独立阶段（S4.5）实施。

## 下一阶段入口

- **S4.5**：本地版本文档包（`docpack` / `search_docs`）独立设计与实施；或
- **S5**：日常使用质量打磨、多宿主实测（Claude Code / Cursor）、完整 V1–V4 多进程与 GPU 性能基准及 Windows 干净机器便携运行验证。
