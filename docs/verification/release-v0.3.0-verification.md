# Weftleaf `v0.3.0` 发布验证报告

- 日期：2026-12-09
- 版本：`v0.3.0`（前序版本：`v0.2.0`）
- 工具链：`rust-toolchain.toml` 锁定工具链（`1.100.1-x86_64-pc-windows-msvc`）

## 本次发布前修复项

1. 格式化修正：`cargo fmt --all` 修复 31 个工作区源文件（含 WebDAV/备份与桌面端改动）的格式差异。
2. Clippy 修正：合并 `crates/weftleaf-core/src/frontmatter.rs` 中重复分支（`clippy::if_same_then_else`），解除 Windows 与 Linux 服务端 CI 编译阻塞。
3. 单元测试修正：将 `crates/weftleaf-storage/src/config_store.rs` 中 `roundtrips_full_user_config_with_zero_unknown_keys` 的已废弃 `default_view_mode: "split"` 更新为有效非默认值 `"reading"`。
4. 版本号同步：将 `Cargo.toml`、`Cargo.lock`（10 个工作区 crate）、`packaging/windows/weftleaf.iss`、`packaging/server/Dockerfile`、`packaging/server/docker-compose.yml` 与 `packaging/server/README.md` 同步更新至 `0.3.0`。

## 本地自动化验证结果

| 验证项 | 命令 | 结果 |
| --- | --- | --- |
| 格式检查 | `cargo fmt --all -- --check` | 通过 |
| `weftleaf-sync` 协议隔离 | `cargo check -p weftleaf-sync --no-default-features --locked` | 通过 |
| 全工作区 Clippy | `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过 |
| CLI 构建 | `cargo build -p weftleaf-cli --locked` | 通过 |
| 全工作区单元测试、集成测试与文档测试 | `cargo test --workspace --locked` | 通过（全部测试套件 0 失败） |
| 本地 Inno Setup 打包脚本校验 | `scripts/build-installer.ps1` | 本机未安装 `ISCC.exe`，未在本地执行；交由 GitHub Actions `windows-2022` runner 执行与打包 |

## 远端 CI 与发布流水线

推送 `main` 与附注标签 `v0.3.0` 将触发以下两条 GitHub Actions 流水线：

1. `.github/workflows/ci.yml`（`Check and release`）：在 `windows-2022` 上执行格式检查、Clippy、全量测试、Inno Setup 校验、release 编译、`Weftleaf-windows-x64-setup.exe` 安装包构建与 GitHub Release 发布。
2. `.github/workflows/server-docker.yml`（`Server Docker CI and Release`）：在 `ubuntu-latest` 上执行 Linux 服务端测试、`linux/amd64` + `linux/arm64` 多架构容器构建冒烟测试，并发布多架构镜像至 `ghcr.io/ariember/weftleaf-server`。

## 未验证 / 仍需真机复核项

- 本机未执行 Inno Setup 实机安装、升级与卸载流程，以及 Windows 前台 IME/高 DPI 交互复核（详见 `docs/IMPLEMENTATION_STATUS.md` 待人工真机复核项）。
