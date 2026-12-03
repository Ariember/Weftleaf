# Weftleaf 已落地架构（S0 + S1）

本文档仅描述当前代码库中**已经实际落地**的模块边界、进程模型与数据流；后续阶段（S2–S6）演进合同见 [WEFTLEAF_SPEC.md](WEFTLEAF_SPEC.md)。

## 1. 进程与通信拓扑

```mermaid
flowchart TB
  GUI["weftleaf.exe (GPUI Kit 桌面端)"] --> IPC["weftleaf-protocol (Windows Named Pipe IPC)"]
  CLI["weftleaf-cli.exe (命令行客户端)"] --> IPC
  IPC --> DAEMON["weftleafd.exe (单实例后台服务)"]
  DAEMON --> STORAGE["weftleaf-storage (统一存储与安全写入)"]
  STORAGE --> VAULT["用户 Vault (.md 与 .weftleaf/recovery/)"]
  STORAGE --> STATE["profile/state.sqlite (持久应用状态)"]
  STORAGE --> CFG["profile/config.toml (用户配置)"]
```

- **单实例保障**：`weftleafd` 通过当前用户 SID + 规范化 `profile_dir` 的 BLAKE3 摘要派生出 `Local\weftleaf-daemon-v1-<key>` 命名互斥量（Win32 `CreateMutexW`）；并发客户端启动通过 `Local\weftleaf-startup-v1-<key>` 在独立 OS 线程上保持互斥量线程亲和性，避免重复拉起。
- **句柄隔离**：`ensure_daemon` 在 Windows 上直接调用 `CreateProcessW(..., bInheritHandles = FALSE, ...)`，避免后台进程继承调用方（CLI / 未来 MCP 桥）的 stdout/stderr 管道句柄。
- **访问控制**：Named Pipe 与互斥量均使用受保护的 SDDL DACL（`D:P(A;;GA;;;SY)(A;;GA;;;<USER_SID>)`），并启用 `reject_remote_clients(true)`。
- **空闲退出**：当 `active_clients == 0 && pending_operations == 0` 持续 60 秒（默认）后，`weftleafd` 自动优雅退出并清理诊断 PID 文件。

## 2. Workspace Crate 边界

| Crate | 类型 | 实际职责 | 内部依赖 |
| --- | --- | --- | --- |
| `weftleaf-core` | lib | Newtype 标识、BLAKE3 `SourceRevision`、UTF-8/BOM/换行编解码、`CoreError`、`UserConfig`、`VaultStoragePort` | 无 |
| `weftleaf-storage` | lib | `state.sqlite` 迁移与启动恢复、路径安全（含 NTFS junction 防护）、`ReplaceFileW` 安全写入、TOML 配置读写 | `weftleaf-core` |
| `weftleaf-protocol` | lib | 4 字节小端长度前缀 JSON 帧（上限 16 MiB）、协议握手、Win32 IPC 安全封装、`ensure_daemon` 与客户端 | `weftleaf-core` |
| `weftleaf-daemon` | bin (`weftleafd`) | 单实例 Named Pipe 服务端、有界 Tokio 运行时（2 worker / 4 blocking）、空闲退出、请求分发 | `weftleaf-core`、`weftleaf-protocol`、`weftleaf-storage` |
| `weftleaf-cli` | bin (`weftleaf-cli`) | `status` 与 `diagnostics` 命令；**不链接 GPUI / SQLite / daemon** | `weftleaf-core`、`weftleaf-protocol` |
| `weftleaf-desktop` | bin (`weftleaf`) | GPUI Kit 窗口、集中式主题 token、源码 `EditorAdapter`、后台 IPC 线程、S1 文件编辑/冲突/恢复视图 | `weftleaf-core`、`weftleaf-protocol` |

## 3. 安全写入与恢复数据流（S1）

1. 客户端（GUI）将保存请求（携带 `source_id`、`expected_revision`、`operation_id`、`encoding`）通过 IPC 发送至 `weftleafd`。
2. `weftleafd` 在 `PendingOpGuard` 保护下将写入调度到有界 blocking 线程池，并按 `SourceId` 串行化。
3. `LocalVaultStorage::save_document` 执行：
   - 幂等性检查（`operation_journal` 已完成的 `operation_id` 直接回放原结果）
   - 服务端路径与 symlink/junction 边界复核
   - 磁盘当前字节读取与 `expected_revision` 比对；不一致则不覆盖原文件，写入 `.weftleaf/recovery/conflict-<op>.md` 并返回 `Conflict`
   - 无内容变化时不重写磁盘文件
   - 写入 `operation_journal(in_progress)` 与 `.weftleaf/recovery/pending-<op>.md`
   - 在目标同目录创建临时文件并 `sync_all()`
   - 提交前再次复核目标 revision
   - 调用 Windows `ReplaceFileW(..., flags = 0)`（保留同卷 `.weftleaf-bak-<op>.bak`）
   - 读取被替换备份校验 revision：若与 `expected_revision` 不一致，说明提交窗口发生外部并发写入，保留该备份至 `.weftleaf/recovery/window-conflict-external-<op>.md` 并返回 `CommittedWithConflict`
   - 提交干净后清理临时备份与 pending 文件，更新 `source_identity` 并仅标记普通草稿为已解决（绝不自动清理未解决冲突副本）

## 4. 桌面端线程与状态隔离

- GPUI 主线程仅负责视图状态、渲染和轻量事件处理；全部 Named Pipe I/O 运行在独立的 `weftleaf-desktop-ipc` 后台单线程 Tokio 运行时中。
- 所有异步结果携带请求序号或 `source_id` / `buffer_revision` 校验，文档切换后的过期响应直接丢弃。
- 恢复草稿仅在 `!editor.is_composing(cx)` 且防抖 1500ms 后提交，避免输入法组合态落盘半成品。
