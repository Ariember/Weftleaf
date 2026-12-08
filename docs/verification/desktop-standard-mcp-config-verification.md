# 外部 AI 客户端标准 MCP 结构化展示改造验证报告

- 日期：2026-12-08
- 分支：`kettu/aimcpharnessmcp`
- 范围：`weftleaf-core`、`weftleaf-cli`、`weftleaf-desktop`

## 变更摘要

1. **统一标准 MCP 配置结构（`weftleaf-core`）**
   - 在 `crates/weftleaf-core/src/memory.rs` 新增 `StandardMcpServerConfig`、`build_standard_mcp_config` 与 `format_standard_mcp_json`，结构化表达 `server_name`（`weftleaf`）、`transport`（`stdio`）、`command`（`weftleaf-cli` 路径）与 `args`（`mcp serve --client <slug>`，非默认配置目录自动带 `--profile-dir`），且始终不输出明文令牌。
   - 保留 `AiClientPreset` 枚举与数据库/IPC 序列化向后兼容；`format_client_mcp_snippet` 统一委派为标准 `mcpServers` JSON，不再按 Codex TOML / Claude Code CLI / Cursor 拆分成不同 harness 模板。
2. **CLI 接入输出收口（`weftleaf-cli`）**
   - `crates/weftleaf-cli/src/memory_cmd.rs` 的 `client add` 默认使用标准 `generic` 预设，在 `--json` 模式下同时返回 `mcp_config`（结构化对象）与 `snippet`（标准 MCP JSON），在文本模式下直接打印标准 `mcpServers` JSON，并保留自定义 `--profile-dir` 透传。
3. **桌面端设置面板直接展示结构化 MCP 配置（`weftleaf-desktop`）**
   - 移除 `crates/weftleaf-desktop/src/ai_bindings_ui.rs` 中「添加 AI 客户端」的 4 个 harness 预设按钮（Codex / Claude Code / Cursor / 通用 MCP 客户端）以及底部冗余的「可选 · 客户端全局提示词」条目（MCP `initialize` 握手已自带服务端 `instructions`），新增客户端默认创建标准 MCP 客户端（填写名称时自动推导安全 ASCII slug，留空默认 `MCP 客户端` / `mcp-client`）。
   - 在「外部 AI 客户端（标准 MCP）」卡片中，活跃客户端默认自动展开（支持多客户端切换展开/收起），直接在卡片内展示：
     - 结构化字段行：`transport: stdio`、`server: weftleaf`、`command`、`args`（每项配独立一键复制按钮）；
     - 语法高亮且支持横向滚动的「标准 MCP 配置（JSON）」代码块（`mcpServers` 格式）与一键复制按钮。

## 自动化验证

- `cargo test --locked -p weftleaf-core -p weftleaf-cli -p weftleaf-desktop`：全部通过
  - `weftleaf-core`：61 passed, 0 failed（含 `standard_mcp_config_and_snippets_contain_no_raw_token` 校验 Windows 路径转义、自定义 `--profile-dir`、合法 JSON 与无 `--token`）
  - `weftleaf-cli`：1 passed, 0 failed
  - `weftleaf-desktop`：152 passed, 0 failed, 1 ignored
- `cargo clippy --locked -p weftleaf-core -p weftleaf-cli -p weftleaf-desktop --all-targets`：本次改动文件零警告（`weftleaf-cli`、`weftleaf-desktop` 零警告；`weftleaf-core/src/frontmatter.rs:338` 存在 1 条既有未触及的 `clippy::if_same_then_else` 警告）
- `cargo build --locked -p weftleaf-cli && cargo test --locked -p weftleaf-daemon --test s4_mcp_integration`：通过（1 passed, 0 failed，`s4_mcp_five_tools_cross_client_sharing_move_protection_and_revocation` 跨进程 MCP 5 工具与撤销闭环通过）

## 未验证项

- **Windows 真机 GUI 交互与多档 DPI 视觉复核**：尚未在本机前台启动桌面 GUI 实测浅/深色主题下结构化 MCP 卡片排版、长路径横向滚动、逐项复制与剪贴板粘贴体验。
