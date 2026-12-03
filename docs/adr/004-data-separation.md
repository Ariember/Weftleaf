# ADR-004：用户内容、持久应用状态、恢复内容与派生索引严格分离

- **状态**：已采纳并落地于 `weftleaf-storage`
- **问题**：将审批、配置、恢复副本与派生搜索索引混在同一数据库或缓存中，会导致“重建索引”误删不可替代数据。
- **决策**：
  - 用户 `.md` 与附件保留在原 vault 目录，不注入专有元数据
  - 恢复草稿与冲突副本写入 `vault/.weftleaf/recovery/`，不纳入普通文件列表与索引，普通清草稿绝不删冲突副本
  - 持久应用状态独立存于 `profile/state.sqlite`（`WAL` + `synchronous = FULL` + `foreign_keys = ON`）
  - 可重建派生索引预留独立 `profile/index.sqlite`（S2 创建）
- **替代方案**：单库混合存储（重建索引风险过高）。
- **影响**：跨文件与 `state.sqlite` 不构成单系统原子事务，需通过 `operation_journal`、`ReplaceFileW` 备份与启动协调保证可恢复性。
- **回退/重评条件**：仅在不削弱数据可恢复性的明确迁移需求下调整。
