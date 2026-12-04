# Weftleaf 已落地架构（S0 + S1 + S2）

本文档仅描述当前代码库中**已经实际落地**的模块边界、进程模型与数据流；后续阶段（S3–S6）演进合同见 [WEFTLEAF_SPEC.md](WEFTLEAF_SPEC.md)。

## 1. 进程与通信拓扑

```mermaid
flowchart TB
  GUI["weftleaf.exe (GPUI Kit 桌面端 + 原生只读预览)"] --> IPC["weftleaf-protocol (Windows Named Pipe IPC)"]
  CLI["weftleaf-cli.exe (命令行客户端，零 GPUI/SQLite 依赖)"] --> IPC
  IPC --> DAEMON["weftleafd.exe (单实例后台服务 + 有界索引调度)"]
  DAEMON --> STORAGE["weftleaf-storage (统一存储、安全写入与派生索引)"]
  STORAGE --> VAULT["用户 Vault (.md、本地附件与 .weftleaf/recovery/)"]
  STORAGE --> STATE["profile/state.sqlite (持久应用状态，WAL + FULL)"]
  STORAGE --> INDEX["profile/index.sqlite (可重建派生索引，FTS5 + 2 读连接)"]
  STORAGE --> WATCHER["notify 9.0.0 文件监视器（仅提示，防抖协调）"]
  STORAGE --> CFG["profile/config.toml (用户配置)"]
```

- **单实例保障**：`weftleafd` 通过当前用户 SID + 规范化 `profile_dir` 的 BLAKE3 摘要派生出 `Local\weftleaf-daemon-v1-<key>` 命名互斥量（Win32 `CreateMutexW`）；并发客户端启动通过 `Local\weftleaf-startup-v1-<key>` 在独立 OS 线程上保持互斥量线程亲和性，避免重复拉起。
- **句柄隔离**：`ensure_daemon` 在 Windows 上直接调用 `CreateProcessW(..., bInheritHandles = FALSE, ...)`，避免后台进程继承调用方（CLI / 未来 MCP 桥）的 stdout/stderr 管道句柄。
- **访问控制**：Named Pipe 与互斥量均使用受保护的 SDDL DACL（`D:P(A;;GA;;;SY)(A;;GA;;;<USER_SID>)`），并启用 `reject_remote_clients(true)`；检索分页 cursor 使用 BLAKE3 绑定 `vault_id`、查询条件与 `index_generation`，服务端拒绝跨库复用或过期 cursor。
- **空闲退出**：当 `active_clients == 0 && pending_operations == 0` 持续 60 秒（默认）后，`weftleafd` 自动优雅退出并释放 watcher 与诊断 PID 文件。

## 2. Workspace Crate 边界

| Crate | 类型 | 实际职责 | 内部依赖 |
| --- | --- | --- | --- |
| `weftleaf-core` | lib | Newtype 标识、BLAKE3 `SourceRevision`、`IndexGeneration`、UTF-8/BOM/换行编解码、`CoreError`、`UserConfig`、`VaultStoragePort`、`VaultIndexPort`、无词典 CJK/代码符号分词器（`tokenizer`）；可选 `markdown-parser` feature 提供基于 `pulldown-cmark` 的只读结构与预览解析器 | 无 |
| `weftleaf-storage` | lib | `state.sqlite` 持久状态迁移与启动恢复、路径安全（含 NTFS junction 防护）、`ReplaceFileW` 安全写入、本地图片安全读取、独立 `index.sqlite`（FTS5 / 链接 / 反链 / 标签 / 快速打开 / 过期定位校验）、增量扫描器与 `notify 9.0.0` watcher 适配 | `weftleaf-core`（启用 `markdown-parser`） |
| `weftleaf-protocol` | lib | 4 字节小端长度前缀 JSON 帧（上限 16 MiB）、协议握手、Win32 IPC 安全封装、`ensure_daemon` 与强类型异步客户端 | `weftleaf-core`（默认无解析器） |
| `weftleaf-daemon` | bin (`weftleafd`) | 单实例 Named Pipe 服务端、有界 Tokio 运行时（2 worker / 6 blocking，其中后台索引并发上限为 2）、优先级后台索引与 watcher 协调器、空闲退出、请求分发 | `weftleaf-core`、`weftleaf-protocol`、`weftleaf-storage` |
| `weftleaf-cli` | bin (`weftleaf-cli`) | `status`、`diagnostics`、`vaults`、`index rebuild/status/scan`、`search` 命令；**不链接 GPUI / SQLite / pulldown-cmark / notify / daemon** | `weftleaf-core`（默认）、`weftleaf-protocol` |
| `weftleaf-desktop` | bin (`weftleaf`) | GPUI Kit 窗口、集中式主题 token、源码 `EditorAdapter`、后台 IPC 线程、原生只读 Markdown 预览（16 MiB 本地图片缓存与 12 篇解析缓存上限）、右侧大纲/反链面板、标签侧栏、快速打开（`Ctrl+P`）、全库搜索（`Ctrl+Shift+F`）、命令面板（`Ctrl+Shift+P`）与历史导航 | `weftleaf-core`（启用 `markdown-parser`）、`weftleaf-protocol` |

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
4. 提交成功后，`weftleafd` 异步将高优先级单路径增量索引任务推入 `IndexerCoordinator`（返回 `IndexState::Indexing`）；索引失败绝不影响已成功落盘的源文件。

## 4. 派生索引、检索与只读预览数据流（S2）

- **双库隔离（ADR-004）**：`profile/state.sqlite`（`synchronous = FULL`）保存 vault 映射、`source_identity`、`operation_journal` 与 `recovery_records`；`profile/index.sqlite`（`WAL` + `synchronous = NORMAL` + 1 写入连接 + 2 只读连接，每连接 4 MiB cache 上限）仅存可重建派生数据（`sources`、`chunks`、`headings`、`tags`、`links`、`fts_chunks`、`index_jobs`、`index_meta`）。删除或重建 `index.sqlite` 绝不改动 `state.sqlite`。
- **优先级与有界调度**：
  1. 用户保存/新建后的单路径高优先级索引（经 `biased` 通道优先出队）
  2. 交互式搜索、快速打开、反链与元数据查询（走只读连接池，与 WAL 写并发不阻塞）
  3. `notify 9.0.0` watcher 提示（220ms 去重防抖；遇到溢出、错误或目录级重命名时降级触发增量协调扫描）
  4. 全库增量扫描与显式重建（每批 64 篇解析后在单事务中批量同步 `state.sqlite` `source_identity` 并原子写入 `index.sqlite`，全量重建结束执行 FTS5 `optimize`，受 2 并发信号量与每库取消令牌约束，旧任务提交前经单路径 generation 复核防止覆盖新保存版本）
- **无词典中文与代码符号检索（ADR-005）**：连续汉字生成单字与相邻双字 token，英文/代码保留完整标识符并切分 `snake_case`/`camelCase`/`PascalCase` 及常见运算符；所有查询逐词加引号转义，绝不拼装原始 FTS5 表达式；高亮范围直接在原始未预处理片段上计算 UTF-8 字节边界。
- **原生只读预览与过期定位核对**：桌面端使用 `weftleaf_markdown::MarkdownDocument` 在 GPUI 中原生绘制只读预览，零 WebView；远程图片默认不联网加载（仅在用户开启「自动加载远程图片」或右键单独加载时，由桌面端经系统 WinHTTP 在受限工作线程中拉取，不经过 daemon，CLI/MCP 也没有该能力），无属性的简单 HTML 排版映射为原生文字节点，其他 HTML 标签显示源码，HTML 属性无法触发脚本、导航或资源加载；点击搜索结果或反链时先调用 `locate_source(expected_revision)` 核对磁盘真实 BLAKE3 revision，若已变化则返回 `StaleRevision` 与可选标题重定位行号，绝不把旧片段套在新文件上。
