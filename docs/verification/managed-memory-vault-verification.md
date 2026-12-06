# 统一托管 AI 记忆库与自动创建验证报告

- **日期**：2026-12-06
- **范围**：AI 记忆库统一托管根目录（`<profile_dir>/memories/` 与可自定义 `memory_root_dir`）、点击记忆库域自动初始化、项目绑定自动创建专属项目记忆库与提升至全局自动兜底
- **依赖变更**：无新增外部依赖（`Cargo.lock` 保持不变）

## 本轮改动要点

1. **配置与协议扩展（`weftleaf-core`、`weftleaf-protocol`）**：
   - `UserConfig` 新增可选 `memory_root_dir: Option<String>`（并在 `config_store.rs` `KNOWN_CONFIG_KEYS` 注册）；`sanitize()` 自动清洗空白，`reset_preferences()` 保留该路径避免重置外观时意外变更记忆库目录。
   - `ProfilePaths` 新增 `memories_dir`（`<profile_dir>/memories`），天然随 `--profile-dir` 隔离，重建派生索引 `index.sqlite` 不触碰托管记忆库文件。
   - 新增 `EnsureManagedMemoryVaultRequest`、`ServiceRequest::EnsureManagedMemoryVault`、`ServiceResponse::ManagedMemoryVaultEnsured` 与能力声明 `CAPABILITY_MANAGED_MEMORY = "managed_memory"`（严格归属 `DesktopAdmin`，`is_allowed_for_scoped_binding()` 返回 `false`）。
2. **统一托管存储与防重叠安全校验（`weftleaf-storage`、`weftleaf-daemon`）**：
   - `LocalVaultStorage::ensure_managed_memory_vault`：
     - `MemoryScope::Global`：若已存在可用活跃全局记忆库则幂等复用；否则在 `<managed_root>/global` 自动创建并注册为 `display_name = "全局记忆库"` 的记忆库（含 `.weftleaf/vault.json` 标记）。
     - `MemoryScope::Project`：将项目名经 `sanitize_managed_folder_name` 清洗为保留 Unicode 且兼容 Windows 命名规范的目录名，在 `<managed_root>/projects/<slug>`（重名自动顺延 `-2`、`-3`…）自动创建专属项目记忆库。
   - `StateDb::validate_managed_memory_root` 在建目录前与 `save_user_config` 变更 `memory_root_dir` 时强制校验：拒绝相对路径、拒绝与任意活跃普通笔记库存在相同/父子/符号链接/NTFS 联接点重叠、拒绝嵌套进已有记忆库内部（同时允许托管根目录包含自身的 `global/` 与 `projects/*/`），确保拦截失败时不在笔记库中留下残留空目录。
   - `weftleaf-daemon` 处理 `EnsureManagedMemoryVault` 后立即将该记忆库接入 watcher 与增量索引。
3. **桌面端无感体验（`weftleaf-desktop`）**：
   - **左侧栏「记忆库域」**：若尚未注册任何记忆库，不再弹窗提示未创建，改为自动调用 `ensure_managed_memory_vault(Global)` 初始化并打开统一托管全局记忆库（若中途切回笔记域则不强行切走）。
   - **设置 → AI 与记忆**：
     - 顶部新增「统一记忆库存储位置」卡片，展示当前生效路径与「默认托管 / 自定义路径」徽标，提供「初始化全局记忆库」（尚无全局库时）、「打开目录」、「更改目录」与「恢复默认」。
     - 「新建代码项目绑定」移除前置建库阻塞，默认选中「自动创建（统一托管）」项目记忆库及自动创建/挂载只读全局记忆库（同时保留选择既有项目记忆库或「不挂载」全局库的选项）。
   - **记忆治理条「提升至全局」**：不再因尚未建全局库而隐藏按钮；点击时若尚无全局库会自动初始化统一托管全局记忆库再完成提升。
   - **仓库管理器**：手动新建记忆库时自动预填统一托管目录（若已存在）并提示默认托管行为。

## 实际执行的命令及结果

| 命令 | 结果 |
| --- | --- |
| `rustfmt --edition 2024 <18 个改动文件>` | 通过（exit 0） |
| `cargo clippy --locked -p weftleaf-core -p weftleaf-protocol -p weftleaf-storage -p weftleaf-daemon --no-deps --all-targets -- -D warnings` | 通过，零警告 |
| `cargo test --locked -p weftleaf-core --lib` | 通过（42 passed, 0 failed；含 `memory_root_dir` 清洗与 `reset_preferences` 保留单测） |
| `cargo test --locked -p weftleaf-protocol --lib` | 通过（6 passed, 0 failed；含 `CAPABILITY_MANAGED_MEMORY` 与受限连接拒访断言） |
| `cargo test --locked -p weftleaf-storage --lib` | 通过（31 passed, 0 failed；含 `sanitize_managed_folder_name` 与 `ensure_managed_memory_vault` 自动创建、幂等复用、Unicode 顺延命名、自定义根目录及防笔记库/记忆库重叠不留残留目录单测） |
| `cargo test --locked -p weftleaf-daemon --test s3_integration` | 通过（4 passed, 0 failed；新增实机命名管道测试验证自动创建全局/项目托管库、`ScopedBinding` 调用 `EnsureManagedMemoryVault` 硬拒 `PermissionDenied` 及受限写入落盘） |
| `cargo test --locked -p weftleaf-daemon --test s4_mcp_integration` | 通过（2 passed, 0 failed） |
| `cargo test --locked -p weftleaf-cli` | 通过（4 passed, 0 failed） |
| `cargo test --locked -p weftleaf-desktop` | 通过（97 passed, 0 failed, 1 ignored 联网单测；更新 `DESKTOP_REQUIRED_CAPABILITIES` 含 `managed_memory` 校验） |

## 未验证项与说明

- **工作区既有非本轮文件**：全仓 `clippy` 与 `cargo fmt --check` 存在本轮未触及文件（`weftleaf-markdown/src/render.rs`、`weftleaf-desktop/src/inline_edit.rs`）的既有提示，本轮未越界修改无关文件；本轮全部 18 个改动文件均已格式化且零 clippy 警告。
- **Windows 真机 GUI 交互（未验证）**：点击桌面端「记忆库域」自动初始化全局记忆库、在「设置 → AI 与记忆」通过系统目录选择器修改统一记忆库根目录、新建项目自动创建项目记忆库、中文 IME 输入与 100%–200% 多档 DPI 视觉体验待关闭旧版进程后由用户真机交互复核。
