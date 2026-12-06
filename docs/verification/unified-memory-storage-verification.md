# 统一记忆库存放位置、分区治理与 AI 写入策略验证报告

> 日期：2026-12-05  
> 状态：`已实现待验证`（自动化构建/测试/依赖边界全绿；Windows 桌面端视觉、目录选择器、中文 IME 与多档 DPI 交互待真机人工复核）

## 1. 改动范围

- **统一记忆库存放位置（`UserConfig.memory_root_dir`）**：
  - 默认位置为持久化用户目录 `<Documents>/Weftleaf/Memory`（若系统未提供文档目录则回退至 `<LocalAppData>/weftleaf/Weftleaf/data/memory`，与内部 `profile` 分离且绝不落入 `Temp`；显式传入隔离 `--profile-dir` 时仍保持 `<profile_dir>/memory` 以避免污染用户正式数据）；支持在桌面端 **设置 → AI 与记忆** 或 `weftleaf-cli memory storage --set-root <dir>` / `--reset` 中设置与恢复。
  - 目录内统一按兄弟分区布局：`global/`（全局分区）与 `projects/<slug>/`（项目分区），与所有活跃普通笔记库（`VaultKind::Notes`）严格防重叠。
  - 切换统一目录时不搬移、不删除旧目录本地文件，仅在 `state.sqlite` 逻辑停用旧目录外的记忆库并保留审计日志，同时在新目录初始化 `global/` 与 `projects/`。
- **笔记库创建纯化**：
  - 桌面端「管理仓库 / 新建笔记库」移除“项目记忆库 / 全局记忆库”类型选项，左侧列表仅展示普通笔记库。
  - 侧栏底部切换器按域隔离：笔记域仅切换普通笔记库并跳转「管理笔记库…」；记忆库域仅切换全局/项目分区并跳转「记忆库设置与分区管理…」。
  - 首次切换到记忆库域时自动初始化并打开统一全局分区，无需先手动创建记忆库目录。
- **全局与项目分区手动设置 + AI 自主决策（`MemoryWritePolicy`）**：
  - `state.sqlite` 升级至 schema v3（为 `client_bindings` 增加 `write_policy` 列并无损回填既有绑定），支持 4 档服务端强制策略：
    - `read_only`（只读）
    - `project_only`（手动限定：仅项目分区）
    - `global_only`（手动限定：仅全局分区）
    - `ai_auto`（AI 自主决策：由 AI 按内容范围自主选择写入 `project` 或 `global` 分区）
  - 所有 AI 自主写入（包括全局分区写入）一律落为 `ai_unreviewed`，仅对写入绑定自身与人工可见，绝不自动激活为硬规范。
  - 新建代码项目关联时默认自动在统一记忆库下创建项目分区并挂载统一全局分区，也可手动挑选已创建的项目分区。

## 2. 自动化验证结果

| 验证项 | 命令 | 结果 |
| --- | --- | --- |
| 格式校验 | `cargo fmt --all -- --check` | 通过（0 差异） |
| 静态检查 | `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过（0 警告） |
| 全仓构建 | `cargo build --workspace --locked` | 通过 |
| 全仓测试 | `cargo test --workspace --locked` | **219 通过，0 失败，2 ignored** |
| CLI 依赖隔离 | `cargo tree -p weftleaf-cli --locked --depth 2` | 零 GPUI / SQLite / `pulldown-cmark` / `notify` / `weftleaf-daemon` 依赖 |

### 新增核心覆盖测试

- `weftleaf-core`: `memory::tests::memory_write_policy_and_partition_slug_behave_consistently`
- `weftleaf-protocol`: `messages::tests::required_capabilities_are_advertised_by_current_daemon`（覆盖新增 3 个统一存储管理 IPC 能力与 `ScopedBinding` 硬拒）
- `weftleaf-storage`:
  - `config_store::tests::roundtrips_full_user_config_with_zero_unknown_keys`（含 `memory_root_dir`）
  - `memory_store::tests::unified_memory_storage_partitions_and_write_policies_end_to_end`（笔记库重叠拒写、统一根目录初始化、免预建记忆库创建项目、`ProjectOnly`/`GlobalOnly`/`AiAuto` 策略边界、AI 全局写入 `ai_unreviewed` 跨绑定隔离与自纠错、切换统一目录逻辑停用不删盘）
- `weftleaf-desktop`:
  - `vault_manager::tests::effective_vault_list_includes_active_vault_without_duplicates`（覆盖按域过滤笔记库与记忆分区）
  - `ai_bindings_ui::tests::toggle_allowed_tools_strictly_matches_write_policy`

## 3. 未验证项（需真机人工复核）

- Windows 11 真机下「设置 → AI 与记忆」统一存放位置浏览选择器、切换目录后的实时刷新与分区卡片视觉排版。
- 笔记库新建弹窗精简后的视觉对齐、记忆库域底部切换浮层交互、中文 IME 输入与 100%–200% 多档 DPI 缩放体验。

## 4. 主分支合并复核（2026-12-06）

- 已将 `kettu/session-8b80bc`（统一记忆库存放位置、全局/项目分区与四档 AI 写入策略）与 `kettu/session-959dc5`（20 项审计与实时保存修复）合入 `main`，替代早先的 `001c325`，并补回 `memory_ui.rs` 中「提升至全局」自动初始化全局分区与域切换防串域细节，以及将白板 `canvas_view.rs` 统一接入窗口关闭/退出未保存保护流程。
- 合并后自动化复核：`cargo build -p weftleaf-cli --locked`、`cargo clippy -p weftleaf-core -p weftleaf-protocol -p weftleaf-storage -p weftleaf-daemon -p weftleaf-cli --all-targets --locked -- -D warnings` 零警告通过，本轮改动文件零 clippy 警告；`cargo test --workspace --locked` **282 通过，0 失败，2 ignored**。Windows 真机 GUI/IME/DPI 交互仍待真机人工复核。

## 5. 默认存放位置迁移至持久化用户目录（2026-12-06）

- **问题原因**：此前 `default_memory_root_dir()` 直接拼接 `<profile_dir>/memory`，而 `README.md` 中的 UI 开发命令传入了 `--profile-dir $env:TEMP\weftleaf-ui-dev`，导致开发态全局记忆落入 `%TEMP%\weftleaf-ui-dev\memory\global`（存在被系统清理风险）；即使正常启动也会藏在隐藏目录 `%LOCALAPPDATA%\weftleaf\Weftleaf\data\profile\memory` 中并与 SQLite/日志/缓存混放。
- **改动内容**：
  - `weftleaf-protocol::ProfilePaths` 新增 `default_memory_root_dir`：正常默认启动（未传 `--profile-dir` 或显式指向默认 profile）解析为 `<Documents>/Weftleaf/Memory`（无文档目录时回退 `<LocalAppData>/weftleaf/Weftleaf/data/memory`），显式隔离 `--profile-dir` 保持 `<profile_dir>/memory` 不触碰用户正式数据。
  - `LocalVaultStorage::open_with_default_memory_root`、`weftleafd` 与桌面端 `ServiceClientHandle` 统一接入 `profile.default_memory_root_dir`。
  - `README.md` 与 `docs/WEFTLEAF_SPEC.md` 中的开发启动 profile 目录从 `$env:TEMP\...` 调整为 `$env:LOCALAPPDATA\weftleaf-dev\...`。
- **自动化验证**：
  - 修改文件 `rustfmt --edition 2024 --check` 零差异；
  - `cargo clippy -p weftleaf-core -p weftleaf-protocol -p weftleaf-storage -p weftleaf-daemon -p weftleaf-cli --all-targets --locked -- -D warnings` 零警告通过；
  - `cargo build --workspace --locked` 与 `cargo test --workspace --locked` **296 通过，0 失败，2 ignored**（新增 `endpoint::tests::default_profile_memory_root_uses_persistent_user_directory`、`endpoint::tests::isolated_profile_keeps_memory_root_inside_profile_dir`、`endpoint::tests::explicit_default_profile_dir_matches_default_memory_root`、`memory_store::tests::custom_default_memory_root_is_honored_on_init_and_reset`）；
  - `weftleaf-cli` 保持零 GPUI/SQLite 依赖；桌面端真机 UI/IME/DPI 交互仍待人工复核。
