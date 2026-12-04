# 本地笔记库切换、管理与 `.weftleaf` 仓库标记验证报告

- 日期：2026-12-04
- 范围：`weftleaf-core`（`vault.rs`、`ports.rs`、`lib.rs`）、`weftleaf-storage`（`path_security.rs`、`state_db.rs`、`storage.rs`、`indexer.rs`）、`weftleaf-protocol`（`messages.rs`、`client.rs`、`lib.rs`）、`weftleaf-daemon`（`main.rs`、`indexer_worker.rs`、`tests/s2_integration.rs`）、`weftleaf-desktop`（新增 `vault_manager.rs` 及 `assets/icons/{chevrons-up-down,vault,ellipsis-vertical,trash-2}.svg`，改动 `views.rs`、`view_models.rs`、`overlays.rs`、`service_client.rs`、`icons.rs`、`main.rs`）

## 改动摘要

1. **`.weftleaf/vault.json` 仓库标记与双库隔离（`weftleaf-core`、`weftleaf-storage`）**
   - 定义 `VAULT_MARKER_DIR = ".weftleaf"`、`VAULT_MANIFEST_FILE = "vault.json"`、`VAULT_MANIFEST_SCHEMA_VERSION = 1` 与 `VaultManifest`、`CreateVaultRequest`，并在 `VaultSummary` 中新增向后兼容字段 `has_marker`。
   - 经 `open_vault` 添加/打开任意本地文件夹或经 `create_vault` 新建本地笔记库时，通过原子临时文件写入并落盘 `<vault>/.weftleaf/vault.json`（保留首次 `created_at_ms`，不重写用户 Markdown，且 `.weftleaf` 继续被路径安全、文件树与派生索引排除）。
   - SQLite 持久状态（`state.sqlite`）与派生全文索引（`index.sqlite`）严格遵循 ADR-004 保留在 OS 本地应用数据 profile 目录，避免同步目录内产生 SQLite 锁文件冲突。
   - 新增 `validate_vault_name` 校验新建仓库目录名（支持中文与空格，拒绝空名、路径分隔符、冒号、`.`/`..`、Windows 非法字符、尾部空格/点、系统保留设备名及 `.weftleaf`/`.git`）。
   - 新增 `remove_vault` 仅从 `state.sqlite` 注销仓库并停止 daemon 监听/清理派生索引，绝不删除磁盘上的用户笔记或 `.weftleaf` 标记。
2. **后台 IPC 协议与能力协商（`weftleaf-protocol`、`weftleaf-daemon`、`weftleaf-desktop/service_client.rs`）**
   - 新增 `CAPABILITY_VAULT_MANAGE = "vault_manage"` 并纳入 `DAEMON_CAPABILITIES` 与 `DESKTOP_REQUIRED_CAPABILITIES`，旧版 `weftleafd` 握手时可明确提示缺少能力。
   - 新增 `ServiceRequest::CreateVault` / `ServiceRequest::RemoveVault` 与对应响应 `VaultCreated` / `VaultRemoved`，由 `weftleafd` 统一调度 watcher、增量索引扫描与注销清理（`unwatch_and_clear_vault`）。
3. **参考 Obsidian 的底部笔记库切换与「管理仓库」弹窗（`vault_manager.rs`、`views.rs`、`overlays.rs`、`icons.rs`）**
   - 左侧边栏底部常驻笔记库切换按钮（`ChevronsUpDown` + 当前仓库名或「选择笔记库」，右侧紧邻刷新按钮），点击向上弹出浮层菜单：列出已注册本地笔记库、标注当前激活仓库的 `✓`（以及缺失目录状态）、底部分割线后提供 `管理仓库…` 入口。
   - 点击 `管理仓库…`、最左功能列文件夹图标、命令面板「管理笔记库 / 切换仓库」或无库欢迎页 CTA 均可打开双栏居中弹窗 `ActiveOverlay::VaultManager`：
     - 左侧列：本地笔记库列表（名称、完整路径、当前/目录缺失徽标），单击切换；每项提供 `⋮` 选项条与右键菜单（打开此仓库、在系统资源管理器中显示、复制路径、从列表中移除且不删本地文件）。
     - 右侧列：品牌标识与「新建仓库」「打开本地仓库」卡片；点击「创建」进入「创建本地仓库」子视图，支持输入仓库名、通过系统目录选择器「浏览」存放位置、实时预览将创建的完整路径并一键建库打开。
   - 新增 4 枚 Line-Duotone SVG 图标 `chevrons-up-down.svg`、`vault.svg`、`ellipsis-vertical.svg`、`trash-2.svg`（图标库共 68 枚）。

## 自动化与实机冒烟验证

| 验证项 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过（0 warnings） |
| `cargo build --workspace --locked` | 通过 |
| `cargo test --workspace --locked` | 通过（**162 项通过**、0 失败；含新增 `validate_vault_name`、`open_create_and_remove_vault_manage_weftleaf_marker_safely`、`daemon_create_list_and_remove_vault_preserves_files_and_writes_marker` 跨进程 IPC 集成测试、`vault_manager` 2 项单测与全量 68 枚 SVG 校验；1 项联网单测与 1 项 doc-test 默认忽略） |
| `cargo tree -p weftleaf-cli --locked --depth 1` | 通过（仅依赖 `clap`/`serde_json`/`tokio`/`weftleaf-core`/`weftleaf-protocol`，零 GPUI/SQLite/daemon 依赖） |
| Windows 真机 `weftleaf.exe --profile-dir <tmp> --vault <tmp>\测试仓库` 启动冒烟 | 通过（进程正常拉起 `weftleafd.exe`、自动生成并校验 `<vault>\.weftleaf\vault.json` 完整 JSON 字段、保持运行并干净关闭退出） |

## 尚未真机验证项

- 本轮未执行模拟键鼠点击截图与多档 DPI 人工交互测试，以下项目需在 Windows 真机人工复核：
  1. 侧栏底部切换按钮与向上弹出浮层在浅/深色主题、不同窗口高度与长仓库名下的定位与圆角阴影效果；
  2. 「管理仓库」双栏弹窗中切换仓库、点击「创建」→「浏览」原生目录选择器→创建新仓库、展开 `⋮` 选项条与右键菜单（资源管理器定位、从列表移除）的实际交互手感；
  3. 切换仓库时存在未保存修改或中文 IME 组合态输入时的实时自动保存与保护流程；
  4. 100% / 150% / 200% 多档 DPI 缩放下的字体与按钮对齐清晰度。
