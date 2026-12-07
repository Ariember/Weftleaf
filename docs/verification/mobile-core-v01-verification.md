# `weftleaf-mobile-core` v0.1 验证报告

> 日期：2026-12-07  
> 工具链：`rustc 1.100.1-x86_64-pc-windows-msvc` / `Cargo 1.100.1`（全部验证使用 `--locked`）  
> 对应规范：`WeftLeaf_android/docs/ANDROID_SPEC.md` 第 02、03、05.4 节

## 1. 落地模块与接口范围

| 模块 | 主要文件 | 已实现能力 | 状态 |
| --- | --- | --- | --- |
| `weftleaf-storage` 依赖剥离 | `crates/weftleaf-storage/Cargo.toml`、`crates/weftleaf-storage/src/lib.rs` | 将 `notify` 拆入默认 `watcher` feature；移动端以 `default-features = false` 编译，彻底剥离 `notify` | 已验证 |
| UniFFI 骨架与绑定工具 | `crates/weftleaf-mobile-core/Cargo.toml`、`uniffi.toml`、`src/bin/uniffi_bindgen.rs`、`src/lib.rs`、`src/error.rs`、`src/types.rs` | `uniffi 0.33.0` proc-macro 导出（移动端仅启 `macro-scaffolding`，宿主启用 `cli`）、固定位宽 FFI 类型（零 `usize`/`isize`）、`MobileError` 精确映射 `CoreError` | 已验证 |
| 双区沙盒布局与存储治理 | `crates/weftleaf-mobile-core/src/layout.rs` | 强校验 `persistent_files_dir` 与 `evictable_cache_dir` 互不重叠；`state.sqlite` 落持久区、`index.sqlite` 落缓存区；`get_storage_breakdown` 与仅限 `cacheDir/blobs|thumbnails` 的 LRU `evict_cache` | 已验证 |
| 本地 Vault 与安全读写闭环 | `crates/weftleaf-mobile-core/src/engine.rs` | `open` / `shutdown` / `engine_info`（诚实上报 `sync_available = false`）、`list_vaults` / `create_local_vault` / `open_vault` / `remove_vault`、4 档排序分页 `list_entries`、`open_document` / `read_document` / `create_document` / `save_document` / `rename_document` / `delete_document`、`save_recovery_draft` / `list_recoveries` / `resolve_recoveries` / `check_document_state` | 已验证 |
| FTS5 搜索、索引与定位 | `crates/weftleaf-mobile-core/src/engine.rs` | `index_status`、`scan_vault_incremental`、`rebuild_vault_index`（支持 `MobileCancelToken` 取消）、无词典 CJK/代码分页 `search_vault`、`quick_open`、`list_tags`、`locate_source`、`get_note_metadata` | 已验证 |
| 离线闪念捕获 | `crates/weftleaf-mobile-core/src/quick_note.rs` | `capture_quick_note`：支持自定义收件箱目录（路径越界校验）、标题/正文/来源 URL/标签、按本地文件路径句柄 64 KiB 流式复制并计算 BLAKE3（零大图 `ByteArray` 跨 FFI、失败自动回滚）、`operation_id` 幂等重试不重复建笔记或副本、落盘后即时更新 FTS5 | 已验证 |

## 2. 自动化验证记录（`--locked`）

### 2.1 格式、特性隔离与静态检查

- `cargo fmt --all -- --check`：通过（0 差异）。
- `cargo check -p weftleaf-storage --no-default-features --locked`：通过（零 `notify` 编译）。
- `cargo clippy -p weftleaf-core -p weftleaf-storage -p weftleaf-protocol -p weftleaf-cli -p weftleaf-daemon -p weftleaf-mobile-core --all-targets --locked -- -D warnings`：通过（0 警告）。

### 2.2 单元与集成测试（总计 176/176 通过，0 失败，0 忽略）

执行命令：
```powershell
cargo test -p weftleaf-core -p weftleaf-storage -p weftleaf-protocol -p weftleaf-cli -p weftleaf-daemon -p weftleaf-mobile-core --locked
```

| 套件 | 通过数 | 覆盖要点 |
| --- | --- | --- |
| `weftleaf-mobile-core` (`mobile_core_v01`) | 4 / 4 | ① 双区沙盒重叠拦截、Schema 版本与 `shutdown` 门控；② UTF-8 BOM + CRLF 无损读写、按 `source_id` 读取、幂等 `save_document`、外部改写冲突恢复与 IME 草稿、重命名/删除同步刷新 FTS5、路径越界拦截；③ 无词典中文单/多字与代码符号 FTS5 搜索、UTF-8 高亮边界、cursor 分页、快开/标签/反链、`locate_source` 过期校验、`MobileCancelToken` 取消、删除 `cacheDir/index` 重建不丢 `state.sqlite`；④ 离线闪念 `capture_quick_note`（图文/PDF 流式无损复制、立即搜到、`operation_id` 幂等重放不重复、并发自动编号、非法路径拒绝）及双区空间统计与 `evict_cache` 绝不删原件 |
| `weftleaf-core` 单元测试 | 55 / 55 | 全通过 |
| `weftleaf-storage` 单元测试 | 69 / 69 | 全通过 |
| `weftleaf-protocol` 单元测试 | 16 / 16 | 全通过 |
| `weftleaf-cli` 单元测试 | 1 / 1 | 全通过 |
| `weftleaf-daemon` 单元测试 | 6 / 6 | 全通过 |
| `s0_s1_integration` / `s2_integration` / `s3_integration` / `s4_mcp_integration` | 25 / 25 | 全通过（10 + 11 + 3 + 1） |

### 2.3 UniFFI Kotlin 绑定与依赖边界核查

- **Kotlin 绑定生成实测**：
  ```powershell
  cargo build --locked -p weftleaf-mobile-core --lib
  cargo run --locked -p weftleaf-mobile-core --bin uniffi-bindgen -- generate --library target\debug\weftleaf_mobile_core.dll --language kotlin --out-dir <out_dir>
  ```
  成功生成 `dev/weftleaf/android/core/generated/weftleaf_mobile_core.kt`（232,567 字节，`package dev.weftleaf.android.core.generated`），包含完整 `MobileEngineInterface`、`MobileCancelToken`、全部 DTO 与 KDoc。
- **Android 目标依赖树核查**：`cargo tree -p weftleaf-mobile-core --locked --target aarch64-linux-android --depth 2` 确认仅包含 `blake3`、`serde`/`serde_json`、`thiserror`、`tracing`、`uniffi`（仅 `macro-scaffolding`，不含 `cli`/`clap`/`uniffi_bindgen`/`cargo_metadata`）、`uuid`、`weftleaf-core`（含 `pulldown-cmark`、`unicode-normalization`）与 `weftleaf-storage`（`rusqlite`、`toml`），**零 `notify`、`gpui-kit`、`weftleaf-pdf`、`windows-sys`、`rmcp`、`tokio`**。
- **CLI 隔离核查**：`cargo tree -p weftleaf-cli --locked --depth 2` 确认继续保持零 `gpui-kit`/`rusqlite`/`uniffi`/`weftleaf-storage`/`weftleaf-mobile-core` 依赖。

## 3. 明确未验证项与联调提示

- **Android `.so` 交叉编译与真机运行**：`WeftLeaf_android/scripts/build-rust-core.ps1 -CheckOnly` 已识别主仓 `crates/weftleaf-mobile-core/Cargo.toml` 与本机 NDK `27.1.12297006`，当前宿主尚缺两项交叉编译工具未安装，因此尚未在 Android 真机执行 `.so` 实测：
  1. `rustup target add --toolchain 1.100.1 aarch64-linux-android armv7-linux-androideabi x86_64-linux-android`
  2. `cargo install cargo-ndk`
- **Kotlin 输出目录说明**：`uniffi.toml` 配置了 `package_name = "dev.weftleaf.android.core.generated"`，`uniffi-bindgen` 会在 `--out-dir` 下自动拼接 `dev/weftleaf/android/core/generated/weftleaf_mobile_core.kt`。后续在 `WeftLeaf_android/scripts/build-rust-core.ps1` 联调时可将 `--out-dir` 指向 `app/src/main/java`（或保留现有目录结构），避免包路径二次嵌套。
- **桌面 GUI crate（`weftleaf-desktop`）**：本轮未修改 `weftleaf-desktop`，未重新编译 GPUI 桌面可执行文件。
