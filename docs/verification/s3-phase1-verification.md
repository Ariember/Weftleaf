# S3（Phase 1）双域记忆库核心、连接级鉴权与桌面端治理验证报告

- **日期**：2026-12-05
- **范围**：[WEFTLEAF_SPEC.md](../WEFTLEAF_SPEC.md) 第 25 章 **S3（Phase 1）** 及 ADR-006 / ADR-007 / ADR-010
- **依赖变更**：零新增外部 crate，`Cargo.lock` 保持锁定不变；`weftleaf-cli` 保持零 GPUI / SQLite / `pulldown-cmark` / `notify` / `weftleaf-daemon` 依赖

## 本轮范围

1. **双域仓库模型与重叠根防护（ADR-010）**：`VaultKind`（`Notes` / `Memory`）、`MemoryScope`（`Global` / `Project`）、`VaultStatus`（`Active` / `Inactive`），`<vault>/.weftleaf/vault.json` schema v2，服务端拒绝笔记库与记忆库（或记忆库之间）同目录、父子嵌套及 Windows 符号链接 / NTFS 联接点重叠，记忆库关闭标题自动改名（不可变 slug + 目录树优先展示 `# H1`），移除记忆库改为逻辑停用并保留审计与恢复记录。
2. **`state.sqlite` v2 持久化迁移**：平滑保留 v1 数据并新增 `projects`、`client_bindings`、`binding_vault_grants`、`rule_bindings`、`memory_entries`、`memory_evidence`、`memory_snapshots`、`memory_idempotency_receipts`、`memory_audit_log`。
3. **连接级 `AuthContext` 鉴权（ADR-007 / 第 17.1 节）**：`weftleafd` 在握手期验证可撤销绑定凭据（SQLite 仅存 BLAKE3 哈希），无凭据 `McpBridge` 直接拒握手，伪造 `ClientKind` 仍受绑定约束；受限连接在分发器入口硬拒一切管理与普通笔记 IPC 请求；撤销绑定对已建立长连接即时生效。
4. **受控自主写入与四核心记忆操作（ADR-006 / ADR-007）**：
   - **L0 `get_project_context`**：项目规则优先于宿主 `AGENTS.md` 祖先链与全局规则（冲突显式并列保留出处），每次复核磁盘真实 BLAKE3 revision（外部篡改自动降级 `changed_pending_review`），预算不足显式返回 `mandatory_rules_complete = false` 与 `omitted_rule_ids`，余下预算返回授权范围内规范化标签地图。
   - **L1 `search_memory`**：标签筛选（允许空关键词浏览）与 FTS5 中文/代码符号检索融合，按记忆去重输出轻量摘要卡与信任徽标（`rule` / `approved` / `ai_unreviewed`），分页游标绑定授权作用域与 `index_generation`。
   - **L2 `read_source`**：按 `source_id` + `expected_revision` 有界读取正文与授权内双链，版本偏移返回 `StaleRevision`。
   - **写 `memory_write`**：全局记忆库对 AI 严格只读硬拒；单条 8 KiB 上限、滑动窗口频控、高置信凭据扫描拒写（不回显原文）、`binding_id + idempotency_key` 幂等回执与冲突检测、同绑定未审阅自纠错前保存有上限快照、三阶段落盘/状态/索引故障恢复（未提交写入不进入召回）。
5. **桌面端双域切换、治理条与 CLI**：最左功能列「笔记 / 记忆库」双域入口、仓库管理弹窗支持新建「普通笔记库 / 项目记忆库 / 全局记忆库」并显示域徽标、记忆库文件树优先显示 `# H1` 标题、编辑区顶部记忆治理条（批准确认 / 升格硬规范含作用域确认 / 停用规则 / 提升至全局 / 回滚上版 / 归档），以及 `weftleaf-cli` 人工管理与受限 `agent --binding` 验证命令。

## 实际执行的命令及结果

> 说明：由于当前宿主机正运行 `target\debug\weftleaf.exe` 与 `weftleafd.exe`，为避免干扰用户正在使用的进程，全仓编译与跨进程集成测试在独立临时 `CARGO_TARGET_DIR` 下以 `--locked` 执行。

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过（exit 0） |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过，全工作区 7 个 crate 零警告 |
| `cargo build --workspace --locked` | 通过（独立 `CARGO_TARGET_DIR`） |
| `cargo test --workspace --locked` | **200/200 通过**（0 失败，2 ignored：1 项联网远程图片测试 + 1 项 markdown doc-test） |
| `cargo tree -p weftleaf-cli --locked --depth 2` | 通过，确认零 `gpui` / `rusqlite` / `pulldown-cmark` / `notify` / `weftleaf-daemon` 依赖 |

### 测试分布明细

- `weftleaf-core`：35 passed（含新增 6 项标签规范化、不可变 slug、Frontmatter 零越权提取、高置信凭据检测、规则路径通配单测）
- `weftleaf-storage`：29 passed（含新增 3 项完整记忆库场景测试：双域重叠防护与逻辑停用保留审计、禁标题改名与快照回滚、L0/L1/L2/隔离/外部篡改自动降级/三阶段崩溃故障注入/删 `index.sqlite` 重建保留全部状态）
- `weftleaf-protocol`：6 passed
- `weftleaf-daemon` 跨进程集成测试：
  - `s0_s1_integration`：7 passed
  - `s2_integration`：10 passed
  - `s3_integration`：**3 passed**（真实 Windows Named Pipe 连接级鉴权与伪造 `ClientKind` 硬拒 + 实时撤权、真实 Windows `cmd /C mklink /J` NTFS 联接点跨域重叠防护、含真实 `weftleaf-cli.exe agent --binding` 在内的全生命周期规则/漂移/审批/升格/提升全局/回滚/索引重建验证）
- `weftleaf-markdown`：32 passed（1 doc-test ignored）
- `weftleaf-desktop`：78 passed（1 项联网测试 ignored；含新增 `memory_ui` 域与徽标单测）

## Windows 真机验证状态

- **已验证（本机 Windows 11 真实进程与文件系统）**：
  - 真实 Windows Named Pipe 多进程 IPC 握手鉴权、受限连接硬拒管理请求、实时撤权；
  - 真实 NTFS 联接点（`mklink /J`）跨笔记/记忆库重叠根拦截；
  - 真实 `weftleaf-cli.exe` 跨进程调用 `agent --binding <id> write/context` 并由 `weftleafd.exe` 落盘与索引；
  - 崩溃故障注入（`AfterDiskBeforeStateCommit`）及 `state.sqlite` 启动对账、`index.sqlite` 物理删除重建后状态 100% 保留。
- **未验证（待人工桌面真机交互复核）**：
  - 桌面端 GUI 新建/切换「笔记 / 记忆库」双域视觉、记忆治理条点击交互（升格规则输入框、提升至全局、一键回滚）、中文 IME 组合态输入及 100%–200% 多档 DPI 视觉复核（当前未关闭用户运行中的旧版 `weftleaf.exe` 窗口）。

## 性能数据及测量条件

- 本轮聚焦 S3 功能合同、安全边界与正确性验证，未新增后台进程或重型模型依赖；未单独重测 S5 V1–V4 多进程内存/GPU 基准（留待 S4/S5 统一口径测量）。

## 已知限制与下一阶段入口

- **已知限制**：
  - 桌面端当前已支持双域切换、三类仓库创建/切换及单条记忆治理条；项目/客户端绑定的图形化管理弹窗与一键复制 MCP/薄 `AGENTS.md` 片段留待 S4（Phase 2）与官方 `rmcp` MCP stdio 桥一并交付（当前可通过 `weftleaf-cli project` / `weftleaf-cli binding` 完整管理）。
  - 受限 `allow_project_write = false` 写入的 `.weftleaf/proposals/` 候选文件在桌面端尚未提供独立候选队列视图，后续可在 S4/S5 补齐。
- **下一阶段入口（S4 / Phase 2）**：基于本轮已落地的 `weftleafd` 连接级 `AuthContext` 与四个核心记忆 IPC 接口，引入官方 `rmcp` 在 `weftleaf-cli mcp serve --binding <id>` 中封装 stdio MCP 桥、注入 `ServerInfo.instructions` 行为契约、补齐桌面端客户端绑定配置管理，并完成本机真实 Codex 跨会话自主读写闭环验收。
