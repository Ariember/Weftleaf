# Weftleaf 依赖与工具链基线（S0–S4）

> 核对与实测日期：2026-12-05  
> 锁定文件：[Cargo.lock](../Cargo.lock)（全部常规验证使用 `--locked`）

## 1. 工具链与平台环境

| 项目 | 实测记录 |
| --- | --- |
| 操作系统 | Microsoft Windows 11 专业版 10.0.26200 (Build 26200) |
| CPU | Intel(R) Core(TM) i9-14900HX（24 核 / 32 逻辑处理器） |
| 内存 | ~31.6 GiB RAM（`TotalVisibleMemorySize = 33,158,612 KiB`） |
| GPU 与驱动 | NVIDIA GeForce RTX 4080 Laptop GPU，驱动 `32.0.16.2140`（Direct3D 11.1） |
| 显示分辨率与缩放 | 2560 × 1440，120 DPI（125% 系统缩放） |
| Visual Studio | Visual Studio 2022 Community（MSVC 工具链） |
| CMake | `4.4.2` |
| Rust 工具链（已固定） | `1.100.1-x86_64-pc-windows-msvc`（`rustc 1.100.1 (20ddd0171 2026-11-25)`，LLVM 23.1.5） |
| Cargo | `1.100.1` |

### 工具链版本调整依据（真实构建发现）

本机初始默认稳定版为 `1.95.0`（且已安装 `1.99.0`），但实测编译 `gpui-kit = "=0.12.0"` 配套的 `gpui-pre-macros = "=0.3.15"` 时，二者均报错：

```text
error[E0658]: use of unstable library feature `trim_prefix_suffix`
  --> gpui-pre-macros-0.3.15\src\derive_inspector_reflection.rs:169:29
```

`str::trim_prefix` 在稳定版 Rust `1.100.0` 稳定。因此按规格第 3.3 节版本纪律，将 [rust-toolchain.toml](../rust-toolchain.toml) 固定为稳定版 **`1.100.1`**，在不更改 `gpui-kit = "=0.12.0"` 默认后端路线的前提下通过完整编译与真机运行。

## 2. 核心锁定依赖清单

| Crate | 锁定版本 | 启用 Feature | 用途与边界 | 许可 |
| --- | --- | --- | --- | --- |
| `gpui-kit` | `=0.12.0` | `default` (`gpui-pre`, `component`, `assets`, `x11`, `web-threads`) | 仅限 `weftleaf-desktop` 与独立 UI 组件库 `weftleaf-markdown`；配套 `gpui-pre 0.3.15`；未启用 `gpui-fast` | Apache-2.0 |
| `rusqlite` | `0.43.0` | `default` + `bundled` (`libsqlite3-sys 0.40.0`，编译期开启 `-DSQLITE_ENABLE_FTS5`) | 仅限 `weftleaf-storage`；持久状态 `state.sqlite` 与派生索引 `index.sqlite`（FTS5） | MIT |
| `pulldown-cmark` | `0.13.6` | `default-features = false`（关闭 `getopts` 与 `html` 渲染器） | `weftleaf-core` 可选 feature `markdown-parser`（`weftleaf-storage` 启用）与独立渲染组件 `weftleaf-markdown`；只读事件与 `into_offset_iter()` 源位置映射 | MIT |
| `notify` | `9.0.0` | `default` | 仅限 `weftleaf-storage`；Windows 文件变化提示监听（配合启动扫描与协调修复） | CC0-1.0 |
| `rmcp` | `=3.12.1` | `default-features = false` + `base64`, `macros`, `server`, `transport-io`（`weftleaf-cli`）；`client`, `transport-child-process`（仅 `weftleaf-daemon` `dev-dependencies`） | 仅限 `weftleaf-cli` 运行时 stdio MCP 桥与跨进程集成测试；禁用默认 `chrono` feature 避免冗余时间库引入，支持 MCP `2026-07-28` 内联生命周期及旧版 `initialize` 协商 | Apache-2.0 |
| `tokio` | `1.54.1` | `io-util`, `macros`, `net`, `rt`, `rt-multi-thread`, `signal`, `sync`, `time` | IPC、有界异步运行时、后台索引调度与定时取消 | MIT |
| `blake3` | `1.8.9` | `default` (`std`) | 原始内容 `SourceRevision` 摘要、IPC 端点摘要、搜索 cursor 作用域绑定摘要 | CC0-1.0 / Apache-2.0 |
| `windows-sys` | `0.101.0` | `Win32_Foundation`, `Win32_Security`, `Win32_Security_Authorization`, `Win32_Storage_FileSystem`, `Win32_System_Memory`, `Win32_System_Threading` | SID/SDDL 安全描述符、互斥量、`CreateProcessW`、`ReplaceFileW` | MIT OR Apache-2.0 |
| `directories` | `6.0.0` | `default` | 平台标准本地应用数据目录 | MIT OR Apache-2.0 |
| `serde` / `serde_json` | `1.0.229` / `1.0.154` | `derive` | 内部 IPC 帧与结构化状态序列化 | MIT OR Apache-2.0 |
| `toml` | `1.2.3+spec-1.1.0` | `default` | `config.toml` 解析与序列化 | MIT OR Apache-2.0 |
| `clap` | `4.6.10` | `derive` | 三个可执行文件统一命令行参数解析 | MIT OR Apache-2.0 |
| `tracing` / `tracing-subscriber` | `0.1.44` / `0.3.23` | `env-filter`, `fmt` | 结构化日志（`weftleafd` 仅写文件，绝不污染 stdout） | MIT |
| `uuid` | `1.29.3` | `serde`, `v4` | `VaultId` / `SourceId` / `OperationId` / `RequestId` / `DaemonInstanceId` | Apache-2.0 OR MIT |
| `tempfile` | `3.27.0` | `default`（仅 `dev-dependencies`） | 隔离测试目录 | MIT OR Apache-2.0 |

## 3. 依赖隔离核查结果

- `cargo tree -p weftleaf-cli --locked`：已验证引入 `rmcp 3.12.1` 后仍 **不含** `gpui` / `gpui-kit` / `rusqlite` / `pulldown-cmark` / `notify` / `chrono` / `weftleaf-daemon` / `weftleaf-storage` / `weftleaf-markdown`。
- `cargo tree -p weftleaf-markdown --locked --depth 1`：已验证仅依赖 `gpui-kit 0.12.0` 与 `pulldown-cmark 0.13.6`，零 Weftleaf 内部业务依赖、零新增第三方 crate，可整体复制到任意 GPUI 项目独立复用。
- `cargo tree -p weftleaf-core --locked`（默认 feature）：仅依赖纯领域 crate（`blake3`、`serde`、`thiserror`、`uuid`）；启用 `markdown-parser` 时仅额外增加纯 Rust 解析库 `pulldown-cmark 0.13.6`（`default-features = false`），依然不含任何 UI、SQLite、IPC 或平台 FFI 依赖。
- `gpui-kit` 当前保持默认 feature（遵循规格第 3.3 节），未引入任何 WebView / Chromium / 词典分词库 / embedding 模型依赖。
