# ADR-006：AI 记忆两层目录索引与按需全文披露（修订）

- **状态**：已修订并采纳（2026-12-06，AI 记忆 v2 架构，取代原“硬规范 `RuleBinding` 确定性下发 + 标签地图”模型）
- **问题**：早期的 `RuleBinding` 硬规范激活链与 `get_project_context` / `search_memory` / `read_source` / `memory_write` 体系要求用户在设置页维护项目绑定、规则作用域、四档写入策略与逐条审阅，配置负担远高于日常收益；而硬性编码约束本应直接存放在仓库 `AGENTS.md` / `CLAUDE.md` 中由宿主加载。
- **决策**：
  - 退出 `RuleBinding` 硬规范自动下发路径；仓库硬规范留给各代码仓库自带的 `AGENTS.md`，Weftleaf 专注提供「AI 自主维护、人类随时干预」的两层长期参考记忆（`project` / `global`）。
  - 面向 AI 收口为 **5 个轻量 MCP 工具**：
    1. `list_memories(layer?, query?, offset?)`：返回当前会话授权范围内活跃条目的精简目录（`id`、`rev`、`layer`、`title`、`description`、`protected`、`updated_at`），内置 UTF-8 字节预算（约 12 KiB）与分页，支持关键词 FTS5/回退筛选。
    2. `read_memory(id)`：按固定短 ID（`m_...`）按需读取单条 Markdown 正文，并返回与该条目绑定的短修订令牌 `rev`（`r_<12-hex>`）；读取侧同样拦截含高置信敏感凭据的条目（返回 `SecretBlocked` 提示人工清理）。
    3. `remember(layer, title, description, body)`：AI 自主决定落盘到 `project` 或 `global`（每层 300 条硬上限、8 KiB 单条上限、高置信凭据不回显拒写）。
    4. `update_memory(id, rev, layer?, title?, description?, body?)`：凭 `rev` 乐观并发更新，支持原地修改及 `project ↔ global` 跨层移动（保留原 `id`）；若条目已设 `protected=true` 则拒绝 AI 修改。
    5. `forget_memory(id, rev, reason?)`：凭 `rev` 将条目软删除并物理移入 `<memory_root>/.weftleaf/trash/<id>.md`（保留 `protected` 保护检查）。
  - 所有记忆列表、搜索、读取与写入均严格限定在 `VaultKind::Memory` 下当前会话解析出的授权范围内，普通笔记库（`VaultKind::Notes`）零可见、零泄漏。
- **替代方案**：
  - 保留 `RuleBinding` + 四档策略 + 审批队列（配置复杂度高，导致设置页和治理条过重）
  - 一次性将全部记忆全文注入模型上下文（容易超出预算并放大无关噪音）
- **影响**：AI 可以用极低工具理解成本完成「先列目录 → 按需读全文 → 自主新增/更新/跨层移动/遗忘」，人类则在记忆工作台直接编辑、按需加保护锁或通过「最近变更 / 回收站」一键撤销与恢复。
- **回退/重评条件**：若未来用户需要跨项目统一管理的强制规范，再作为独立于普通记忆的可选功能评估，不重新耦合回日常 AI 记忆流。
