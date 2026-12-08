# Stage 3：`weftleaf-mobile-core` 云同步接入验证报告

> 日期：2026-12-07  
> 工具链：`rustc 1.100.1-x86_64-pc-windows-msvc` / `Cargo 1.100.1` + Android NDK `27.1.12297006` + `cargo-ndk`（全部校验使用 `--locked`）  
> 对应规范：[CLOUD_SYNC_SPEC.md](../CLOUD_SYNC_SPEC.md) 第 02、03、05、08 节、`WeftLeaf_android/docs/ANDROID_SPEC.md` 第 02、03、05、06 节

## 1. 本阶段落地内容

| 模块 | 主要文件 | 实现要点 | 状态 |
| --- | --- | --- | --- |
| `weftleaf-sync` 懒加载缓存状态修复 | `crates/weftleaf-sync/src/engine.rs`、`crates/weftleaf-sync/src/lib.rs` | 修复 `download_attachment(..., pin_offline = false)` 将仅存于可淘汰 `cacheDir/blobs` 的附件错误改写为 `MaterializedState::Materialized` 的隐患：缓存下载保持 `MetadataOnly`（已 `Pinned` 则保留 `Pinned`），确保后续全量扫描与 `evict_cache` 绝不误判为远端删除；导出 `is_eager_mobile_path` / `is_text_sync_path` | 已验证 |
| 移动端受限异步运行时与同步协调器 | `crates/weftleaf-mobile-core/src/sync.rs`、`crates/weftleaf-mobile-core/src/sync_types.rs` | 接入 `weftleaf-sync`（`local-storage` feature）与受限 Tokio 多线程运行时（`worker_threads` 1..=8、`max_blocking_threads` 1..=16 + 异步上下文安全 `Drop`）；`sync_bases` 与 `staging/outbox` 落持久区 `filesDir`，`blobs` 落可淘汰 `cacheDir` | 已验证 |
| 内存凭据边界与安全配对 | `crates/weftleaf-mobile-core/src/sync.rs`、`crates/weftleaf-mobile-core/src/error.rs` | 设备 Bearer Token 严格仅驻留内存（由 Android Keystore 通过 `configure_vault_auth` 注入），绝不写入 `state.sqlite` 或 Vault 目录；默认强制 HTTPS（仅显式 `allow_insecure_http = true` 允许开发/局域网 HTTP）；校验二维码 `server_id`；`MobileError` 新增 `Unauthorized` / `Network` / `RateLimited` 精确映射 | 已验证 |
| UniFFI 同步/冲突/附件完整接口 | `crates/weftleaf-mobile-core/src/engine.rs`、`crates/weftleaf-mobile-core/src/lib.rs` | `engine_info().sync_available` 升级为 `true`；本地创建/保存/重命名/删除/离线闪念在绑定库下即时 O(1) 暂存 `sync_outbox` 并计算真实四态 `SyncBadgeDto`；暴露 17 个新 UniFFI 方法：`parse_pairing_qr`、`pair_device`、`bind_vault_sync`、`configure_vault_auth`、`clear_vault_auth`、`set_vault_sync_enabled`、`unbind_vault_sync`、`get_sync_status`、`list_sync_outbox`、`scan_sync_outbox`、`run_sync_pass`（支持 `MobileCancelToken` 与 `deadline_ms`，拉取后自动触发增量 FTS5 索引）、`read_recovery_preview`、`resolve_conflict`、`inspect_attachment`、`list_vault_attachments`、`download_attachment`（HTTP Range 断点续下 + BLAKE3 校验）、`import_local_file`（64 KiB 流式导入） | 已验证 |

## 2. 自动化验证记录（`--locked`）

### 2.1 格式、静态检查与依赖边界

- `cargo fmt --all -- --check`：通过（0 差异）。
- `cargo clippy --quiet -p weftleaf-sync -p weftleaf-mobile-core -p weftleaf-server --all-targets --locked -- -D warnings`：通过（0 警告）。
- **Android 目标交叉编译检查**：
  `cargo ndk -P 26 -t arm64-v8a check -p weftleaf-mobile-core --lib --locked`（使用 Android NDK `27.1.12297006`，API 26）：通过（`ring v0.17.14`、`rustls`、`reqwest`、`libsqlite3-sys`、`weftleaf-sync`、`weftleaf-mobile-core` 零错误通过）。
- **Android 依赖树隔离核查**（`cargo tree -p weftleaf-mobile-core --locked --target aarch64-linux-android --depth 2 --edges normal`）：确认不包含 `gpui-kit`、`notify`、`weftleaf-pdf`、`windows-sys`、`rmcp`、`axum`、`weftleaf-server`、`uniffi_bindgen`。
- **CLI 依赖树隔离核查**（`cargo tree -p weftleaf-cli --locked --depth 2 --edges normal`）：继续保持零 `gpui-kit`、`rusqlite`、`weftleaf-storage`、`weftleaf-mobile-core`、`weftleaf-sync` 依赖。
- **UniFFI Kotlin 绑定生成实测**：
  `cargo build --locked -p weftleaf-mobile-core --lib` + `cargo run --locked -p weftleaf-mobile-core --bin uniffi-bindgen -- generate --library target\debug\weftleaf_mobile_core.dll --language kotlin --out-dir <out>` 成功生成 `weftleaf_mobile_core.kt`（306,004 字节），全部 17 个 Stage 3 接口与 `MobileException.Unauthorized`/`Network`/`RateLimited` 完整导出。

### 2.2 端到端与黑盒测试（全部通过，0 失败，0 忽略）

| 测试套件 | 命令 | 结果 | 覆盖重点 |
| --- | --- | --- | --- |
| `weftleaf-mobile-core` v0.1 回归 | `cargo test -p weftleaf-mobile-core --test mobile_core_v01 --locked` | 4 / 4 通过（0.34s） | 双区沙盒、BOM/CRLF 本地读写、FTS5 CJK 搜索、离线闪念与缓存淘汰 |
| `weftleaf-mobile-core` Stage 3 真实 HTTP 同步 | `cargo test -p weftleaf-mobile-core --test stage3_mobile_sync --locked` | 4 / 4 通过（0.84s） | ① 配对二维码解析、默认拒绝明文 HTTP、拒绝错误 `server_id`、校验 `device_token` 绝不落入 `state.sqlite`、双向同步逐字节保真 UTF-8 BOM + CRLF 中文笔记并即时 FTS5 命中；② **M1 黄金场景**：断网编辑中文笔记 → 模拟强杀重启 → Keystore 注入前报 `AuthRequired` 且保留 Outbox → 注入后仅提交 1 次有效 commit 且幂等重试不重复 → 对端逐字节一致；③ 移动端 `Lazy` 同步下载 `0 B` 附件 → Range 分段续下至 `cacheDir/blobs` → 再次同步与 `evict_cache` 后 `0` 误删 → `pin_offline` 落持久库不被淘汰；④ 服务端 401 吊销令牌后保留本地闪念与 Outbox、双端同段冲突生成恢复副本并通过 `read_recovery_preview` / `resolve_conflict(SaveAsCopy)` 解决、安全解绑不删本地文件 |
| `weftleaf-server` 黑盒 Conformance | `cargo test -p weftleaf-server --locked` | 8 / 8 通过（0.82s） | 零丢稿故障注入、幂等/并发冲突、零误删防线、epoch 轮换、410 重引导、SSE 唤醒、懒加载 Range 下载与两阶段 GC |

## 3. Android 端 M1 云同步联调实测（独立会话完成）

已在独立仓库 `E:\code\WeftLeaf_android`（Kettu 会话 `acea8b6c-35bd-453f-87f9-4ef0ff9c2abd`）完成 M1 云同步接入与联调，并核实主仓 `E:\code\WeftLeaf` 未被反向修改：

- **三架构 Release `.so` 与 Kotlin 绑定重建**（`scripts/build-rust-core.ps1 -Targets arm64-v8a,armeabi-v7a,x86_64`）：
  - `arm64-v8a/libweftleaf_mobile_core.so`：12,830,864 字节（约 12.2 MiB）
  - `armeabi-v7a/libweftleaf_mobile_core.so`：9,547,168 字节（约 9.1 MiB）
  - `x86_64/libweftleaf_mobile_core.so`：12,720,520 字节（约 12.1 MiB）
  - `app/src/main/java/dev/weftleaf/android/core/generated/weftleaf_mobile_core.kt`：306,004 字节
- **Android 应用层落地**：
  - `MobileCoreBridge.kt` 完整接入 17 个 Stage 3 UniFFI 同步/冲突/附件方法（零 Kotlin 侧 SQLite/Room 同步队列）。
  - `DeviceCredentialStore.kt`（真实 Android Keystore AES-256-GCM + `vaultId` AAD 加密封存 token）与 `SyncSecurityPolicy.kt`（默认强制 HTTPS）。
  - `CloudSyncCoordinator.kt`、`DeltaSyncWorker.kt`、`SyncWorkScheduler.kt` 与 `ProcessLifecycleOwner` 前台恢复自动同步（含 401 暂停重试且保留本地笔记/Outbox）。
  - M1 最小可用 UI 闭环：`CloudSyncScreen.kt`、`NotesScreen.kt`、`NotesController.kt`、`MainActivity.kt`（四态 `SyncBadge`、配对二维码 JSON 解析/手动配对、FTS5 中文检索与冲突副本裁决）。
- **Android 自动化与模拟器实测（JDK 21 / `Pixel_9_Pro(AVD) - 16`）**：
  - `.\gradlew.bat testDebugUnitTest`：**28 / 28 通过**。
  - `.\gradlew.bat assembleDebug`：通过。
  - `.\gradlew.bat connectedDebugAndroidTest`（连接真实 `weftleaf-server` + `adb reverse tcp:8787`）：**5 / 5 通过**，含真实 Android Keystore 加解密测试及 **M1 黄金场景**（二维码解析配对 → 离线编辑中文 UTF-8 BOM + CRLF 笔记 → 模拟强杀冷重启 → Keystore 自动注水 → 恢复联网仅提交 1 次有效 commit → 对端拉取逐字节一致 + FTS5 离线命中）。

## 4. 明确待真机复核 / 未验证项

1. **物理 `arm64-v8a` 真机实测**：当前联调运行于 `Pixel_9_Pro(AVD) - 16`（`x86_64` 模拟器）；物理真机 Doze 模式下的 WorkManager 15 分钟周期唤醒、真实系统中文输入法在已同步 10 万字长文中的编辑手感尚未实机复核。
2. **相机实时扫码配对**：M1 当前支持粘贴/解析 `weftleaf-server pair --qr` JSON 负载与手动输入；CameraX 实时摄像头扫码页留待后续 M2/M3 补充。
3. **大规模压测**：10,000 篇 Markdown + 10 GiB 附件的冷启动、峰值 RSS 与 Release APK 体积基线仍待真机实测采集。

## 2026-12-08 Android 前台实时同步

`MobileEngine::open_sync_events` 为启用同步的本地库建立 SSE 订阅，沿用 Rust 的 URL 策略与内存凭据。`MobileSyncEvents::next_change` 可挂起等待，释放订阅会关闭连接。Kotlin 在进程前台订阅当前库，收到更新后运行现有串行同步批次。进入后台时取消订阅，由 WorkManager 负责后台同步。切库、暂停和凭据失效时按当前绑定状态调整订阅。

已通过 6 项移动端 Rust 同步集成测试、8 项服务端协议测试和 Android 的 55 项 JVM 单测。三种 Android ABI 已用锁定工具链生成并打包。Pixel 9 Pro 模拟器通过真实 JNI 运行 M1 双端联调，在本机回环服务和 SSH 隧道连接的远端 Linux 服务上分别验证。连续三个远端版本中，前两次更新已打开笔记并保留选区，第三次在本机存在组合输入时保留草稿和选区、显示远端更新提示，同时核对落盘字节。组合输入状态由测试注入，物理手机输入法交互和后台耗电仍待实测。
