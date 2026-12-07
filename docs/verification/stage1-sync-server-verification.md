# Stage 1 云同步引擎（`weftleaf-sync`）与单容器服务端（`weftleaf-server`）验证报告

> 日期：2026-12-07  
> 工具链：`rustc 1.100.1-x86_64-pc-windows-msvc` / `Cargo 1.100.1`（全部验证使用 `--locked`）  
> 对应规范：[CLOUD_SYNC_SPEC.md](../CLOUD_SYNC_SPEC.md) 第 02–05、08 节与 [ADR-011](../adr/011-cloud-sync-and-android-native.md)

## 1. 落地模块与交付范围

| 模块 | 主要文件 | 已实现能力 | 状态 |
| --- | --- | --- | --- |
| 同步规范与 ADR 归档 | `docs/CLOUD_SYNC_SPEC.md`、`docs/adr/011-cloud-sync-and-android-native.md` | 将 Sync Protocol v1 规格与 ADR-011 正式纳入主仓并对齐 `state.sqlite` v6 迁移版本 | 已验证 |
| 客户端持久同步表（`state.sqlite` v6） | `crates/weftleaf-storage/src/state_db.rs`、`crates/weftleaf-storage/src/sync_db.rs` | `STATE_SCHEMA_VERSION` 升级至 `6`，新增 `sync_bindings`、`sync_objects`、`sync_outbox`、`sync_transfers` 四表及索引与 CRUD 封装 | 已验证 |
| 跨端同步引擎 `weftleaf-sync` | `crates/weftleaf-sync/src/{protocol,error,merge,store,client,engine,local_adapter}.rs` | Sync Protocol v1 全量 DTO 与确定性请求哈希；保留 UTF-8 BOM / LF / CRLF / 无末尾换行与混合换行拒绝的客户端三方合并与改名+改文自动组合；10 端点 HTTP/SSE 客户端（`reqwest 0.12` + `rustls-tls-webpki-roots`，支持 `Range` 断点下载）；Bootstrap「清单 + 补拉」、Outbox 暂存、分片断点续传、冲突原扩展名留存与可注入崩溃点；窄 `SyncStore` trait 与 `LocalVaultSyncAdapter`（按 `local-storage` feature 隔离） | 已验证 |
| 单容器服务端 `weftleaf-server` | `crates/weftleaf-server/src/{db,blob_store,http,backup,error,main}.rs` | Axum 0.8 HTTP + SSE（10 个同步端点 + `/healthz`）；SQLite `WAL` + `synchronous=FULL` + `BEGIN IMMEDIATE` 条件原子提交（D1 `batch()` 语义兼容）、Vault 级 ACL 防跨库 Blob 探测、签发一次性配对码与终端 Unicode 二维码；`BlobStore` trait + 本地隔离 CAS（预留 S3/R2 扩展）；两阶段宽限期安全 GC；基于 SQLite Online Backup API 的在线一致 `backup` 与校验完整性并强制轮换 `vault_epoch` 的 `restore` | 已验证 |
| 一键部署包 | `packaging/server/{Dockerfile,docker-compose.yml,install.sh,install.ps1,README.md}` | 多阶段非 root Docker 构建、单卷 `/data`、默认 `127.0.0.1:8787` 绑定、`/healthz` 健康检查、Caddy SSE 透传反代与一键配对脚本 | 已实现待容器实测 |
| 黑盒 Conformance 测试套件 | `crates/weftleaf-server/tests/conformance.rs` | 面向真实 TCP 监听的 Axum `weftleaf-server` 执行 8 组端到端一致性、并发与故障注入验证 | 已验证 |

## 2. 自动化验证记录（`--locked`）

### 2.1 格式、特性隔离与静态检查

- `cargo fmt --all -- --check`：通过（0 差异）。
- `cargo check -p weftleaf-sync --no-default-features --locked`：通过（0 警告，纯协议与三方合并编译，零 `reqwest`/`tokio`/`weftleaf-storage`）。
- `cargo clippy -p weftleaf-core -p weftleaf-storage -p weftleaf-protocol -p weftleaf-cli -p weftleaf-daemon -p weftleaf-mobile-core -p weftleaf-sync -p weftleaf-server --all-targets --locked -- -D warnings`：通过（0 警告）。

### 2.2 单元、集成与黑盒 Conformance 测试（总计 189/189 通过，0 失败，0 忽略）

执行命令：
```powershell
cargo build --bin weftleaf-cli --bin weftleaf-server --locked
cargo test -p weftleaf-core -p weftleaf-storage -p weftleaf-protocol -p weftleaf-cli -p weftleaf-daemon -p weftleaf-mobile-core -p weftleaf-sync --features weftleaf-sync/local-storage -p weftleaf-server --locked
```

| 套件 | 通过数 | 覆盖要点 |
| --- | --- | --- |
| `weftleaf-sync` 单元测试 | 4 / 4 | CJK UTF-8 BOM + CRLF + 无末尾换行三方合并、同段冲突拒绝、混合换行拒绝、同 `source_id` 改名+改文自动组合 |
| `weftleaf-server` 黑盒 Conformance (`conformance.rs`) | 8 / 8 | ① `/healthz`、一次性配对码防重用、Vault ACL 跨库探测返回 `403`、撤销设备返回 `401` 且不删本地笔记/Outbox；② 并发条件提交仅一方成功另一方收 `409 head_conflict`、同 `op_id` 同参幂等回放与异参 `409 op_id_conflict`、NFC/NFD 与大小写折叠碰撞 `409 path_conflict`；③ 零丢稿黄金场景（BOM+CRLF+无末尾换行自动三方合并、混合换行与二进制 `.png` 保留原扩展名双版本入 `.weftleaf/recovery/`、`assets.v2/` 含点号目录改名、服务端已提交但回包前强杀 + 下行落盘后未推进游标前强杀故障注入后完整收敛）；④ 改名遇改文自动组合 + 删除遇编辑保底不丢稿；⑤ 缺失 `.weftleaf/vault.json` 挂载标记零误删；⑥ Bootstrap 翻页期间并发增改删「清单 + 补拉」收敛 + `410 resync_required` 保留未发 Outbox 重引导；⑦ 在线 `backup` + `restore` 校验 Blob 完整性并强制轮换 `vault_epoch` + 旧设备收 `409 epoch_changed` 保留离线稿安全重引导；⑧ 5 分片上传中途强杀续传 + SSE `/events` 实时唤醒 + 移动端 `Lazy` 策略 `0 B` 附件下载 + `Range 206` 断点续下 + 两阶段 GC 不误删活跃上传与已提交对象 |
| `weftleaf-storage` 单元测试 | 70 / 70 | 含新增 `schema_v6_sync_tables_roundtrip` 验证 `state.sqlite` v6 同步表读写与级联清理 |
| `weftleaf-core` 单元测试 | 55 / 55 | 全通过 |
| `weftleaf-protocol` 单元测试 | 16 / 16 | 全通过 |
| `weftleaf-cli` 单元测试 | 1 / 1 | 全通过 |
| `weftleaf-daemon` 单元测试 | 6 / 6 | 全通过 |
| `weftleaf-mobile-core` (`mobile_core_v01`) | 4 / 4 | 全通过（兼容 `STATE_SCHEMA_VERSION == 6`） |
| `s0_s1_integration` / `s2_integration` / `s3_integration` / `s4_mcp_integration` | 25 / 25 | 全通过（10 + 11 + 3 + 1） |

### 2.3 CLI 运维演练与依赖边界核查

- **`weftleaf-server.exe` 真实 CLI 演练**：依次执行 `vault create --name Notes`、`pair --vault Notes --ttl 10m --public-url https://sync.example.com --qr`（成功输出 JSON 载荷与终端 Unicode 二维码）、`gc --mark-only`、`backup --out <bak>`、`restore --from <bak>`（输出 `vaults_epoch_rotated=1`），全部退出码 `0`。
- **服务端生产依赖隔离**：`cargo tree -p weftleaf-server --edges normal --locked --depth 2` 确认生产二进制仅链接 `weftleaf-sync`（无默认特性，纯协议类型）与 `weftleaf-core`，**零 `reqwest`、`weftleaf-storage`、`notify`、`gpui-kit`、`weftleaf-desktop`**。
- **Android 交叉目标依赖核查**：`cargo tree -p weftleaf-sync --features local-storage --target aarch64-linux-android --edges normal --locked --depth 2` 确认 `reqwest 0.12.28` 使用纯 Rust `rustls` + `webpki-roots`（零 OpenSSL、零 `rustls-platform-verifier` JNI、零 `notify`、`gpui-kit`、`windows-sys`）。
- **CLI 隔离核查**：`cargo tree -p weftleaf-cli --locked --depth 2` 确认继续保持零 GPUI、零 SQLite、零 `weftleaf-storage`/`weftleaf-sync`/`weftleaf-server`。

## 3. 明确未验证项

- **Linux 多架构 Docker 容器实测**：本轮已在 Windows 宿主完成 `weftleaf-server` 编译、黑盒 Conformance 与 CLI 演练，尚未在 Docker Desktop / Linux VPS 上实际执行 `docker build`（`linux/amd64` + `linux/arm64`）、`docker compose up` 及稳态 RSS `< 50 MiB` 测量。
- **规模压测（10,000 篇 Markdown + 10 GiB 附件）**：当前验证覆盖协议正确性与故障注入，尚未执行 1 万篇 / 10 GiB 性能与延迟基线压测。
- **桌面端与移动端上层接入**：本轮为 Stage 1（协议、同步引擎与服务端）；`weftleafd` / `weftleaf-desktop` 接入（Stage 2）与 `weftleaf-mobile-core` v0.2 / Android M1 接入（Stage 3）将在下一阶段推进。
- **桌面 GUI crate（`weftleaf-desktop`）**：本轮未修改 `weftleaf-desktop`，未重新编译 GPUI 桌面可执行文件。
