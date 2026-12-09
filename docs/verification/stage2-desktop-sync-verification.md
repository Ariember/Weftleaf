# Stage 2 桌面端云同步接入（`weftleafd` / `weftleaf-desktop` / `weftleaf-cli`）验证报告

> 日期：2026-12-07  
> 工具链：`rustc 1.100.1-x86_64-pc-windows-msvc` / `Cargo 1.100.1`（全部验证使用 `--locked`）  
> 对应规范：[CLOUD_SYNC_SPEC.md](../CLOUD_SYNC_SPEC.md) 第 02、05、07、08 节与 [ADR-011](../adr/011-cloud-sync-and-android-native.md)

## 1. 落地模块与交付范围

| 模块 | 主要文件 | 已实现能力 | 状态 |
| --- | --- | --- | --- |
| 同步与治理核心契约 | `crates/weftleaf-core/src/sync.rs` | 纯 serde DTO：`SyncStateKind`、`SyncPairingRequest`、`SyncBindingStatus`、`SyncTriggerReport`、`SyncSetEnabledRequest`、`SyncUnbindRequest`、`AttachmentGovernanceReport`、`AttachmentGovernanceEntry`、`ClearSyncCacheResponse`（零 GPUI/SQLite/HTTP 依赖） | 已验证 |
| 桌面 IPC 协议与凭据隔离 | `crates/weftleaf-protocol/src/{endpoint,messages,client}.rs` | 新增 `CAPABILITY_SYNC` 能力协商与 9 个 DesktopAdmin 专属 IPC 操作（`GetSyncStatus`/`ListSyncStatuses`/`PairSyncVault`/`TriggerSyncNow`/`SetSyncEnabled`/`UnbindSyncVault`/`InspectAttachmentGovernance`/`ClearSyncCache`/`OpenRecoveryPreview`），对外部 `AiClient` 连接全部硬拒绝；设备令牌单独落 `<profile>/sync/tokens/<vault_id>.token`，不入 `state.sqlite` 与 Vault 目录 | 已验证 |
| 存储恢复预览与空间治理 | `crates/weftleaf-storage/src/{sync_db,storage}.rs` | 新增 `list_sync_bindings`；实现路径 Containment 校验的 `open_recovery_preview`（安全预览 `.weftleaf/recovery/` 内 `.md`/`.png`/`.pdf` 冲突副本）；实现流式 BLAKE3 哈希 + Markdown 引用统计的 `inspect_attachment_governance` 与仅清理本机可淘汰缓存的 `clear_evictable_cache_dirs` | 已验证 |
| 后台同步协调器（`weftleafd`） | `crates/weftleaf-daemon/src/{sync_worker,indexer_worker,main}.rs` | 在有界 Tokio 运行时内接入 `SyncEngine<LocalVaultSyncAdapter>`：单 Vault 串行锁、从首个本地保存/watcher 事件起默认合并 120 ms（支持 `RemoteEchoSuppressor` 下行回声过滤）、SSE `/events` 实时唤醒 + 抖动指数退避重连 + 30 秒轮询兜底、下行后自动触发 FTS5 增量扫描、拒绝 `VaultKind::Memory` 绑定、支持配对 JSON 与 URL+配对码双模式、兼容非托盘空闲退出（仅活跃同步批次阻塞退出，空闲 SSE 不阻止退出） | 已验证 |
| 命令行同步子命令（`weftleaf-cli`） | `crates/weftleaf-cli/src/{sync_cmd,main}.rs` | 全部经 IPC 调用 `weftleafd`：`sync status`/`pair`/`now`/`pause`/`resume`/`unbind`/`storage`/`clear-cache`；保持零 GPUI、零 SQLite、零 `weftleaf-sync`/`weftleaf-storage` 依赖 | 已验证 |
| 桌面端云同步与治理 UI（`weftleaf-desktop`） | `crates/weftleaf-desktop/src/{sync_ui,settings_panel,service_client,views,view_models,commands,overlays}.rs` | 设置中心新增「云同步」专区（8 分区）：① 自托管配对与明示隐私边界说明、实时状态/SSE/游标/Outbox 展示、暂停恢复开关、立即同步与解绑确认；② 冲突恢复中心（打开原文件、内置预览原扩展名冲突副本、单项/全部标记已解决）；③ 附件与空间治理（严格区分「本机可清缓存」与「库中原件占用」，支持全部/重复/未引用筛选、预览与可撤销「移入回收站」）；底部状态栏新增可点击云同步/冲突胶囊提示；命令面板新增「打开云同步」与「立即云同步」 | 已实现待人工前台交互复核 |
| Linux 容器构建修复 | `packaging/server/Dockerfile`、`.dockerignore` | 移除 Linux 构建阶段对 Windows 目标 `rust-toolchain.toml` 的拷贝并补充 `.dockerignore`，使 `docker build -f packaging/server/Dockerfile` 在标准 Linux 宿主机以 `--locked` 一次通过 | 已验证 |

## 2. 自动化与实机验证记录（`--locked`）

### 2.1 格式、静态检查与二进制构建

- `cargo fmt --all -- --check`：通过（0 差异）。
- `cargo clippy -p weftleaf-core -p weftleaf-storage -p weftleaf-protocol -p weftleaf-cli -p weftleaf-daemon -p weftleaf-mobile-core -p weftleaf-sync -p weftleaf-server --all-targets --locked -- -D warnings`：通过（0 警告）。
- `cargo clippy -p weftleaf-desktop --all-targets --locked -- -D warnings -A clippy::collapsible-if`：通过（0 警告；注：`inline_edit.rs` 原有 4 处 `collapsible-if` 未改动）。
- `cargo build --bin weftleafd --bin weftleaf-cli --bin weftleaf --locked`：三个可执行文件全部编译链接通过。
- `cargo tree -p weftleaf-cli --locked --depth 2`：确认 `weftleaf-cli` 继续保持零 GPUI、零 SQLite、零 `weftleaf-storage`/`weftleaf-sync`/`weftleaf-server`。

### 2.2 全仓单元、集成与双守护进程回归测试（总计 330 通过，0 失败，1 忽略）

执行命令：
```powershell
cargo test -p weftleaf-core -p weftleaf-storage -p weftleaf-protocol -p weftleaf-cli -p weftleaf-daemon -p weftleaf-mobile-core -p weftleaf-sync --features weftleaf-sync/local-storage -p weftleaf-server -p weftleaf-desktop --locked
```

| 套件 | 通过数 | 覆盖要点 |
| --- | --- | --- |
| `stage2_sync_integration`（新增双 `weftleafd.exe` 实进程套件） | 3 / 3 | ① 双实进程 `weftleafd` + 真实 TCP `weftleaf-server`：配对 QR JSON / URL+码双路径、拒绝 `VaultKind::Memory` 绑定、拒绝外部 `AiClient` 调用同步 IPC、无手动触发下防抖上行 + SSE 唤醒下行逐字节同步 BOM+CRLF 中文笔记与 PNG 附件、B 端自动更新 FTS5 检索、解绑撤销远端凭据且完整保留本地文件；② 双端并发冲突保留 `.md`/`.png` 原扩展名入 `.weftleaf/recovery/`、`OpenRecoveryPreview` 预览与 `ResolveRecoveries` 清理、`InspectAttachmentGovernance` 精确区分本机缓存与库内原件/重复/未引用、`ClearSyncCache` 不误删原件；③ 非托盘模式在活跃 SSE 通道存在时仍按 `--idle-timeout-secs 2` 干净退出 |
| `weftleaf-desktop` 单元测试 | 138 / 138（1 忽略网络用例） | 含 `settings_sections_have_consistent_metadata_and_monotonic_nav_offsets`（8 分区）、`missing_desktop_capabilities`（含 `CAPABILITY_SYNC`）与新增 `governance_filter_separates_duplicates_and_unreferenced_cleanly` |
| `weftleaf-server` 黑盒 Conformance | 8 / 8 | 全通过 |
| `weftleaf-storage` / `weftleaf-core` / `weftleaf-protocol` / `weftleaf-sync` / `weftleaf-daemon` / `weftleaf-cli` / `weftleaf-mobile-core` | 156 / 156 | 全通过（70 + 55 + 16 + 4 + 6 + 1 + 4） |
| `s0_s1_integration` / `s2_integration` / `s3_integration` / `s4_mcp_integration` | 25 / 25 | 全通过（10 + 11 + 3 + 1） |

### 2.3 真实 Linux Docker 容器与跨网双桌面实测（`157.254.235.18`）

在远程 Ubuntu x86_64 服务器（Docker 29.1.3 / Compose 2.40.3）隔离端口 `127.0.0.1:8797`（避开既有业务端口 `8787`）实际执行：

1. **Docker 容器镜像构建与运行**：
   - `docker build -f packaging/server/Dockerfile -t weftleaf-server:stage2-verify .`：`--locked` Release 构建耗时 `56.6s`，镜像体积 **`35.0 MiB`**（`36,748,499 B`）。
   - 非 root（`uid=10001(weftleaf)`）+ `--read-only` + `--security-opt no-new-privileges:true` 启动，`/healthz` 返回 `{"status":"ok","sqlite_ok":true,"blob_store_ok":true,"protocol_version":1}`。
   - **稳态内存占用**：空闲 **`1.78 MiB`**，完成双端同步后 **`3.23 MiB`**（远低于 `< 50 MiB` 目标）。
2. **跨网双桌面端（Windows A/B `weftleafd` + `weftleaf-cli`）实测**：
   - 通过 SSH 本地转发隧道连接远程 Docker 容器，使用 `weftleaf-cli sync pair`（A 端粘贴容器签发 QR JSON，B 端 URL + 配对码）完成配对，B 端 SSE 实时通道成功建立（`sse_connected=true`）。
   - A 端写入含 UTF-8 BOM + CRLF 中文笔记与 PNG 附件并推送后，B 端经远程容器 SSE 自动唤醒并完成下载，端到端跨网延迟 **`768 ms`**，两文件逐字节 100% 一致，且 B 端 `weftleaf-cli search` 自动命中同步笔记。
   - 依次验证 `weftleaf-cli sync storage` / `pause` / `resume` / `unbind --revoke` 全部成功；测试完成后已清理远程临时容器、镜像与 `/tmp/weftleaf-stage2-*` 目录，未影响服务器既有服务。

## 3. 明确未验证项

- **Windows 桌面 GUI 前台人工交互与视觉复核**：`weftleaf.exe` 已编译通过且 138 项单测全绿，但「设置 → 云同步」面板的视觉排版、输入框中文 IME 粘贴、底部状态栏同步胶囊点击跳转、冲突副本内置预览切换、附件移入回收站及多档 DPI（100%/150%/200%）表现尚未在真机前台窗口人工逐项点检。
- **大规模规模压测**：10,000 篇 Markdown + 10 GiB 附件的离线启动与双端同步 p95 延迟基线尚未实测。
- **HTTPS 反代与 `linux/arm64` 多架构构建**：本次远程 Linux 实测覆盖 `linux/amd64` Docker 容器与 SSH 隧道链路，公网 TLS/Caddy 反代（含 SSE 长连接保活）与 ARM64 镜像构建待后续发布阶段实测。

## 2026-12-07 设置 → 云同步界面样式优化

- 改动：`pill_badge` 加细描边并垂直居中，新增带状态圆点的 `status_pill`；云同步状态卡改为「状态头 + 4 项指标卡 + 可复制的等宽键值行」，自动同步开关有文字标签；未绑定时改为三步配对引导（服务端命令可一键复制，配对码移到第一位，每个字段带提示）；冲突中心与附件治理加了空状态、带图标的按钮，筛选改用 `Segmented`。
- 已验证：`cargo build/clippy -D warnings/test -p weftleaf-desktop --locked` 均通过（139 passed）。
- 未验证：Windows 真机 GUI 视觉/DPI 与窄窗口下 4 张指标卡的布局。

## 2026-12-08 在线小笔记同步延迟

Windows 回环 TCP、真实 Axum 服务和两个隔离配置的 `weftleafd` 进程，使用产品默认设置。初次同步完成、两端 SSE 已连接后，通过 A 端保存 IPC 对同一篇小笔记写入 20 个不同版本。每个版本确认后间隔 450 ms。以发出保存请求为起点，按相同过程比较，文件内容均逐字节核对。

| 终点 | 样本 | 中位数 | P95 |
| --- | ---: | ---: | ---: |
| 优化前，B 端文件可读 | 20 | 3582 ms | 3601 ms |
| 优化后，B 端文件可读 | 20 | 184 ms | 187 ms |
| 优化后，B 端收到本地通知并通过编辑器使用的 IPC 读到新版本 | 20 | 186 ms | 189 ms |

文件测量每 10 ms 检查一次。通知测量在库变更信号到达后打开笔记，并核对版本。可用 `cargo test --locked -p weftleaf-daemon --test stage2_sync_integration measure_online_note_latency -- --ignored --nocapture` 复测。以上耗时从保存开始，未计入自动保存前的输入等待或窗口绘制。

两台本机客户端通过 SSH 隧道连接远端 Linux 上的隔离服务端容器（已有 v0.2.0 镜像、回环随机端口、内存卷）。两轮使用同一服务器，各用新的测试库，每轮 20 次真实保存。下面两行均已启用 120 ms 合并窗口和桌面 IPC 通知。

| 跨网保存至对端收到通知、读回正确版本 | 中位数 | P95 |
| --- | ---: | ---: |
| 每轮同步新建 HTTP 连接池 | 871 ms | 983 ms |
| 同一引擎复用 HTTP 连接池 | 567 ms | 729 ms |

服务端版本和云同步协议保持兼容。连接复用仅共享 HTTP 传输，每个请求使用当前笔记库的凭据。本次测试未覆盖公网 HTTPS 反代、大库或大附件吞吐。
