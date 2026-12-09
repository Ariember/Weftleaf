# WebDAV 双向同步与本地 / WebDAV 备份恢复验证报告

> 日期：2026-12-09
> 对应改动：在主仓全链路（`weftleaf-core` / `weftleaf-storage` / `weftleaf-sync` / `weftleaf-protocol` / `weftleaf-daemon` / `weftleaf-cli` / `weftleaf-desktop`）新增标准 RFC 4918 WebDAV 双向同步与本地 / WebDAV ZIP64 备份、定时轮转及带自动保护的安全恢复能力，零新增外部 Cargo 依赖（保持 `--locked` 离线可构建）。

## 改动摘要

1. **核心领域模型与输入校验（[webdav_backup.rs](../../crates/weftleaf-core/src/webdav_backup.rs)、[lib.rs](../../crates/weftleaf-core/src/lib.rs)）**
   - 定义 WebDAV 连接测试、双向同步配置/状态/报告及本地/WebDAV 备份策略、备份记录、恢复模式等全套领域模型；
   - 提供 `normalize_webdav_url`（强制 `http://`/`https://`、拒绝 URL 内嵌 `user:pass@` 与查询/片段）、`normalize_webdav_remote_path`（拒绝 `..` 路径穿越）及同步间隔 / 定时备份周期 / 保留份数边界钳制函数。
2. **持久状态 Schema v8 与纯 Rust 流式 ZIP64 备份/恢复引擎（[state_db.rs](../../crates/weftleaf-storage/src/state_db.rs)、[webdav_backup_db.rs](../../crates/weftleaf-storage/src/webdav_backup_db.rs)、[backup_archive.rs](../../crates/weftleaf-storage/src/backup_archive.rs)）**
   - `state.sqlite` 升级至 schema v8，新增 `webdav_sync_bindings`、`webdav_sync_entries`、`backup_configs`、`backup_records` 四张持久表（与派生索引 `index.sqlite` 严格物理隔离，重建索引不丢失任何同步基线或备份记录），`remove_vault` 同步清理外键子表；
   - 复用工作区已锁定的 `flate2` + `blake3` 实现流式 UTF-8 ZIP64 导出与安全恢复：保留原始字节（UTF-8 BOM / LF / CRLF / 二进制附件）、写入 `.weftleaf-backup-manifest.json`、禁止备份输出落在库目录内部、防范 Zip Slip / Zip Bomb / 符号链接与系统垃圾文件；
   - 覆盖恢复模式（`OverwriteExisting`）在修改目标库前强制先创建本地 `PreRestore` 保护备份，并将归档中不存在的多余旧文件安全移入 `.weftleaf/trash/restore-<ts>/`，绝不硬删用户文件。
3. **零新增依赖 RFC 4918 WebDAV 客户端与三方合并双向同步引擎（[webdav_client.rs](../../crates/weftleaf-sync/src/webdav_client.rs)、[webdav_engine.rs](../../crates/weftleaf-sync/src/webdav_engine.rs)）**
   - 复用 `reqwest` + `roxmltree` + `base64` 实现 `OPTIONS` / `MKCOL` / 迭代 BFS `PROPFIND Depth: 1`（兼容禁用 `Depth: infinity` 的主流服务）/ `GET` / `PUT` / `DELETE` 与流式大文件上传/下载，完整处理 Unicode / 中文 / 空格与保留字符百分号编解码；
   - 双向同步引擎复用 `scan_vault_files`（含 `.weftleaf/vault.json` 挂载标记门控）、`LocalVaultStorage::apply_remote_bytes`（含回声抑制与安全替换）及 `three_way_merge_markdown` 无损三方合并；不可自动合并的并发冲突将本地版本保留为原扩展名 `RecoveryKind::ConflictCopy` 进入桌面冲突恢复中心。
4. **IPC 能力、后台调度、凭据隔离与 CLI（[endpoint.rs](../../crates/weftleaf-protocol/src/endpoint.rs)、[messages.rs](../../crates/weftleaf-protocol/src/messages.rs)、[webdav_worker.rs](../../crates/weftleaf-daemon/src/webdav_worker.rs)、[backup_worker.rs](../../crates/weftleaf-daemon/src/backup_worker.rs)、[main.rs](../../crates/weftleaf-daemon/src/main.rs)、[webdav_backup_cmd.rs](../../crates/weftleaf-cli/src/webdav_backup_cmd.rs)）**
   - 新增 `CAPABILITY_WEBDAV_SYNC`、`CAPABILITY_BACKUP` 及 12 项 DesktopAdmin 专属 IPC（全部硬拒 `AiClient` / MCP）；
   - WebDAV 密码独立存放在 `<profile>/sync/webdav/`（不落入 `state.sqlite`、`config.toml` 或笔记库目录，且 IPC 永不回传明文密码）；
   - `weftleafd` 强制同一笔记库自托管云同步与 WebDAV 双向同步互斥；接入本地保存防抖、watcher 回声过滤、定时备份轮转（本地与 WebDAV 均按 `max_retention` 自动清理最旧备份，同时单独保留最近 5 份恢复前保护备份）及非托盘空闲退出活动任务保护；
   - `weftleaf-cli` 新增 `webdav <test|status|configure|pause|resume|now|unbind>` 与 `backup <config|configure|now|list|delete|restore>` 子命令，保持零 GPUI / SQLite / 存储直连依赖。
5. **桌面端设置中心与状态栏集成（[service_client.rs](../../crates/weftleaf-desktop/src/service_client.rs)、[view_models.rs](../../crates/weftleaf-desktop/src/view_models.rs)、[settings_panel.rs](../../crates/weftleaf-desktop/src/settings_panel.rs)、[sync_ui.rs](../../crates/weftleaf-desktop/src/sync_ui.rs)、[backup_ui.rs](../../crates/weftleaf-desktop/src/backup_ui.rs)、[commands.rs](../../crates/weftleaf-desktop/src/commands.rs)、[overlays.rs](../../crates/weftleaf-desktop/src/overlays.rs)）**
   - 设置 →「云同步」支持未绑定态切换「自托管服务 / WebDAV 双向同步」，已绑定 WebDAV 后展示状态卡片、立即同步/暂停开关、地址与远端目录、两步确认解绑，状态栏同步胶囊与 `WaitForSyncChange` 实时刷新同步适配 WebDAV；
   - 设置中心新增「备份与恢复」分区：一键立即备份、定时周期与最大保留份数、备份目标（仅本地 / 仅 WebDAV / 本地+WebDAV 双备份）、附件包含开关、原生目录选择、WebDAV 备份测试与凭据配置，以及本地/WebDAV 备份历史列表（恢复为新库 / 带保护确认覆盖恢复 / 删除）；命令面板同步注册「打开备份与恢复设置」与「立即备份当前笔记库」。

## 自动化验证记录（`--locked`）

| 命令 | 结果 |
| --- | --- |
| `cargo test -p weftleaf-core --locked` | 63 passed, 0 failed（含 WebDAV URL 校验与远端路径防穿越单测） |
| `cargo test -p weftleaf-storage --locked backup_archive` | 2 passed, 0 failed（覆盖 BOM/CRLF/中文/二进制原字节导出、恢复为新库、覆盖恢复归档多余旧文件、拒绝库内输出路径） |
| `cargo test -p weftleaf-sync --features local-storage --locked` | 通过（含 Unicode 编解码、多命名空间 XML 解析及双库真实 HTTP WebDAV 双向同步/三方合并/冲突副本/删除传播集成测试） |
| `cargo test -p weftleaf-protocol --locked` | 通过（含新增能力常量与 `AiClient` 白名单拒绝对齐测试） |
| `cargo test -p weftleaf-daemon --bin weftleafd --test webdav_backup_integration --test stage2_sync_integration --test s0_s1_integration --locked` | 通过（7 项 daemon 单测 + 真实 `weftleafd` Named Pipe IPC + Basic Auth HTTP WebDAV 端到端闭环 + S0/S1 与 Stage 2 回归全通过） |
| `cargo test -p weftleaf-desktop --locked` | 153 passed, 0 failed, 1 ignored（含 9 项设置分区元数据/偏移测试与新增桌面必需能力测试） |
| `cargo clippy -p weftleaf-storage -p weftleaf-sync -p weftleaf-protocol -p weftleaf-daemon -p weftleaf-cli -p weftleaf-desktop --all-targets --locked --no-deps -- -D warnings` | 通过（0 warnings） |
| `cargo check -p weftleaf-mobile-core --locked` | 通过（兼容 `STATE_SCHEMA_VERSION == 8`） |
| `cargo tree -p weftleaf-cli --locked -e normal` 隔离检查 | 0 项禁用依赖（无 `gpui`/`rusqlite`/`weftleaf-storage`/`weftleaf-sync`） |

> 附注：本次全量回归中观察到工作区既有基线存在两处与本轮改动无关的遗留项：`weftleaf-storage` 中 `config_store::tests::roundtrips_full_user_config_with_zero_unknown_keys`（因历史提交将 `default_view_mode: "split"` 归一化为 `"source"`）与 `weftleaf-core/src/frontmatter.rs:338` 的既有 `clippy::if-same-then-else` 提示；本轮未擅自修改无关代码。

## 待 Windows 真机前台复核项

- 在 Windows 真机（100% / 150% DPI）前台界面确认：
  - 设置 →「云同步」中「自托管服务 / WebDAV 双向同步」分段切换、密码遮罩输入、测试连接、绑定后状态栏 `WebDAV 已同步` 胶囊与对端同步后打开文档实时刷新；
  - 设置 →「备份与恢复」中原生文件夹选择弹窗、定时策略保存、立即备份、WebDAV 连接测试，以及备份列表展开「恢复为新库」与「覆盖恢复」二次确认交互；
  - 对接真实第三方 WebDAV 服务（如坚果云、Nextcloud、群晖或 Alist）的双向同步与大体积 ZIP64 备份上传/恢复实测。
