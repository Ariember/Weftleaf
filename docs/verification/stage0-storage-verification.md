# Stage 0 云同步存储前置改造验证报告

> 日期：2026-12-07  
> 分支：`kettu/stage-0-4`  
> 工具链：`rustc 1.100.1-x86_64-pc-windows-msvc` / `Cargo 1.100.1`（全部使用 `--locked`）  
> 对应规范：`CLOUD_SYNC_SPEC.md` 第 06 节（4 处主仓存储前置改造）

## 1. 改造清单与核验摘要

| # | 改造项 | 主要变更文件 | 状态 |
| --- | --- | --- | --- |
| 1 | `source_identity` 活跃路径/墓碑/改名冲突修复 + 跨平台 `path_fold_key` | `crates/weftleaf-core/src/path_fold.rs`、`crates/weftleaf-storage/src/state_db.rs`、`crates/weftleaf-storage/src/indexer.rs` | 已验证 |
| 2 | 独立于 FTS 的全量 Vault 文件扫描 + 挂载标记完整性门控 + `watcher` 含点号目录修复 | `crates/weftleaf-storage/src/vault_scanner.rs`、`crates/weftleaf-storage/src/indexer.rs`、`crates/weftleaf-storage/src/watcher.rs`、`crates/weftleaf-daemon/src/indexer_worker.rs` | 已验证 |
| 3 | 下行安全落盘入口 `apply_remote_bytes`（跳过标题自动改名）+ 有界回声抑制表 | `crates/weftleaf-core/src/document.rs`、`crates/weftleaf-storage/src/storage.rs` | 已验证 |
| 4 | 重构跨平台原子安全替换 `safe_replace.rs`（替代 `win_replace.rs`） | `crates/weftleaf-storage/src/safe_replace.rs`、`crates/weftleaf-storage/src/{lib,config_store,memory_store,storage}.rs` | Windows 与便携 POSIX 逻辑已验证；Linux/Android 真机待验证 |

## 2. 自动化验证记录（`--locked`）

### 2.1 格式与静态检查

- `cargo fmt --all -- --check`：通过（0 差异）。
- `cargo clippy -p weftleaf-core -p weftleaf-storage -p weftleaf-protocol -p weftleaf-cli -p weftleaf-daemon --all-targets --locked -- -D warnings`：通过（0 警告）。

### 2.2 单元与集成测试（总计 172/172 通过，0 失败，0 忽略）

执行命令：
```powershell
cargo build --bin weftleaf-cli --locked
cargo test -p weftleaf-core -p weftleaf-storage -p weftleaf-protocol -p weftleaf-cli -p weftleaf-daemon --locked
```

| 套件 | 通过数 | 覆盖要点 |
| --- | --- | --- |
| `weftleaf-core` 单元测试 | 55 / 55 | 新增 5 条 `path_fold` 单测（ASCII 大小写、Unicode NFC/NFD 含韩文组合字符、希腊文 `Σ`/`ς`、中文路径、冲突集合检测） |
| `weftleaf-storage` 单元测试 | 69 / 69 | 新增与更新：v4→v5 真实 SQLite 迁移与 `path_fold_key` 回填、删除后同名重建分配新 `SourceId` 并保留墓碑、`rename_source_path` 活跃路径冲突拦截、全量扫描 `.md`/`.canvas`/附件、缺失/失配 `.weftleaf/vault.json` 挂载标记阻断裁剪与墓碑生成、`watcher` 含点号目录 `assets.v2/` 创建/改名/删除触发 `NeedsReconcile` 与多类型路径提示、`apply_remote_bytes` 逐字节保真/禁用首标题改名/幂等重试/保留原扩展名（`.png`/`.canvas`）冲突与提交窗口竞争/`RemoteEchoSuppressor` TTL 过期与本地改写即时驱逐、`safe_replace` Windows `ReplaceFileW` 与 POSIX hard-link/staged-copy 双策略及无覆盖重命名 |
| `weftleaf-protocol` 单元测试 | 16 / 16 | Named Pipe、SDDL、 framing 与握手协议全通过 |
| `weftleaf-cli` 单元测试 | 1 / 1 | Windows `file://` URI 解码通过 |
| `weftleaf-daemon` 单元测试 | 6 / 6 | 有界索引队列、优先级调度、托盘退出全通过 |
| `s0_s1_integration` | 10 / 10 | 含 `state_db_schema_version == 5` 诊断校验、IPC 读写冲突、NTFS junction 防护 |
| `s2_integration` | 11 / 11 | 含外部 watcher 创建/编辑/改名/删除收敛、索引重建不丢 `state.sqlite` |
| `s3_integration` | 3 / 3 | 双域记忆库与鉴权端到端通过 |
| `s4_mcp_integration` | 1 / 1 | `rmcp` 跨进程 MCP 桥全通过 |

### 2.3 依赖边界核查

- `Cargo.lock` 仅新增 1 行（将已有锁定依赖 `unicode-normalization = "=0.1.26"` 连入 `weftleaf-core`，零新增外部 crate、离线验证通过）。
- `cargo tree -p weftleaf-core --locked --depth 2`：仅包含纯 Rust 领域库（`blake3`、`serde`、`serde_json`、`thiserror`、`unicode-normalization`、`uuid`），不含 UI/SQLite/IPC/FFI 依赖。
- `cargo tree -p weftleaf-cli --locked --depth 2`：继续保持零 `gpui-kit`/`rusqlite`/`pulldown-cmark`/`notify`/`weftleaf-storage`/`weftleaf-daemon` 依赖。

## 3. 明确未验证项

- **非 Windows 真机 POSIX `fsync` / 掉电与杀进程恢复**：本轮在 Windows 11 宿主验证了 Windows `ReplaceFileW` 路径以及 `safe_replace.rs` 的便携 POSIX 状态机（`hard_link` 快路径与 `copy + sync_all + rename` 回退路径），但真正的 `cfg(unix)` 目录句柄 `File::open(parent)?.sync_all()`、Android 内部沙盒与 FUSE 文件系统行为尚未在 Linux / Android 真机上实测（留待 Stage 3 `weftleaf-mobile-core` 与 `WeftLeaf_android` 联调验证）。
- **桌面 GUI crate（`weftleaf-desktop`）**：本轮变更仅涉及 `weftleaf-core`（纯增量类型/辅助函数）、`weftleaf-storage` 与 `weftleaf-daemon`，未修改 `weftleaf-desktop`，未在本轮重新编译 GPUI 桌面可执行文件。
