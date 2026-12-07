# `weftleaf-mobile-core` M2–M4 状态补齐、`weftleaf-server` 多架构 Docker CI 与模拟器回归验证报告

> 日期：2026-12-07  
> 工具链：`rustc 1.100.1-x86_64-pc-windows-msvc` / `Cargo 1.100.1`（`--locked`）+ Docker Client `29.9.2`（Buildx `v0.33.1`）+ JDK `21.0.11` + Android 16 模拟器 `Pixel_9_Pro(AVD)`（`emulator-5556`）  
> 对应规范：[CLOUD_SYNC_SPEC.md](../CLOUD_SYNC_SPEC.md) 第 04、07、08 节与 `E:\code\WeftLeaf_android\docs\M4_ANDROID_VERIFICATION_REPORT.md`

## 1. 本轮范围与交付内容

| 交付项 | 涉及文件 | 变更摘要 | 状态 |
| --- | --- | --- | --- |
| 主仓状态文档补齐 | `docs/IMPLEMENTATION_STATUS.md` | 补录 `weftleaf-sync` / `weftleaf-mobile-core` 在 Android M2–M4 的全部收口能力（冲突覆盖修复、M3 Range 续传与安全固定/取消固定、M4 流式 ZIP 导入导出与 `VaultKind::Memory` 只读视图、`[profile.release-mobile]` 包体积与模拟器基线），并同步更新多架构 Docker CI 链路状态 | 已验证 |
| 服务端多架构 Dockerfile 升级 | `packaging/server/Dockerfile`、`packaging/server/README.md` | 升级为 `FROM --platform=$BUILDPLATFORM` 原生交叉构建（`linux/amd64` + `linux/arm64`，仅对异构目标安装 `gcc-*-linux-gnu` 与 `rustup target`，避免 CI 中慢速 QEMU 模拟 `rustc`/`sqlite3.c` 编译），新增二进制 `strip` 与 OCI 元数据标签；README 补充 GHCR 预构建多架构镜像一键拉取说明 | 已实现待远端 CI 实测 |
| `weftleaf-server` 多架构 Docker CI/发布工作流 | `.github/workflows/server-docker.yml` | 新增独立 GitHub Actions 工作流：① 路径/标签变更门控（`main` 服务端路径、`pull_request`、`v*`/`server-v*` 标签与手动 `workflow_dispatch`）；② Linux 宿主 `weftleaf-sync --no-default-features` 隔离检查、Clippy `-D warnings` 与 `weftleaf-server` 全量测试（含 8/8 HTTP Conformance）；③ `amd64` / `arm64` 双架构容器构建与实时冒烟（非 root UID `10001`、`--read-only`、`/healthz`、`vault create`/`pair`/`gc`/`backup`/`restore`）；④ 标签推送自动构建并推送 `linux/amd64,linux/arm64` 镜像至 GHCR（含 `provenance` + `sbom` 及 `imagetools inspect` 双架构清单校验） | 已实现待远端 CI 实测 |
| `weftleaf-mobile-core` 格式修复 | `crates/weftleaf-mobile-core/{src,tests}/*.rs` | 运行 `cargo fmt --all` 消除既有 M3/M4 提交遗留的 `rustfmt` 差异，避免触发 `ci.yml` 格式检查失败 | 已验证 |
| 本机 Android 模拟器启动与 M4 回归 | `E:\code\WeftLeaf_android` + `Pixel_9_Pro(AVD)` (`emulator-5556`) | 启动本机 `Pixel_9_Pro` 模拟器，执行 M4 真实 JNI 验收测试并重新安装拉起 `dev.weftleaf.android.debug` 至前台供交互验证 | 已验证（模拟器） |

## 2. 实际执行的命令与结果

| 检查项 | 执行命令 | 结果 |
| --- | --- | --- |
| Compose 配置校验 | `docker compose -f packaging/server/docker-compose.yml config -q` | **通过** |
| 工作流 YAML 语法检查 | `python -c "import yaml; d=yaml.safe_load(open('.github/workflows/server-docker.yml', encoding='utf-8')); print('jobs:', list(d['jobs'].keys()))"` | **通过**（`['detect-changes', 'linux-test', 'docker-verify', 'docker-publish']`） |
| Dockerfile BuildKit 静态检查 | `docker buildx build --check -f packaging/server/Dockerfile .` | **通过**（`Check complete, no warnings found.`） |
| Workspace 格式检查 | `cargo fmt --all && cargo fmt --all -- --check` | **通过** |
| 静态检查 | `cargo clippy -p weftleaf-server -p weftleaf-sync -p weftleaf-mobile-core --all-targets --locked -- -D warnings` | **通过**（0 警告） |
| 主仓核心回归测试 | `cargo test -p weftleaf-server -p weftleaf-mobile-core --locked` | **通过**（`weftleaf-server` 8/8 Conformance、`weftleaf-mobile-core` `m4_archive_and_memory` 3/3 + `mobile_core_v01` 4/4 + `stage3_mobile_sync` 6/6 全绿） |
| Android 模拟器 M4 真实 JNI 验收 | `$env:JAVA_HOME="C:\Program Files\Java\jdk-21.0.11"; $env:ANDROID_SERIAL="emulator-5556"; .\gradlew.bat connectedDebugAndroidTest "-Pandroid.testInstrumentationRunnerArguments.class=dev.weftleaf.android.m4.M4VaultArchiveMemoryAndBenchmarkInstrumentedTest"` | **通过**（`Pixel_9_Pro(AVD) - 16` **3/3 通过**，0 失败，0 跳过，耗时 `1m 23s`） |
| 模拟器冷启动与崩溃日志检查 | `adb -s emulator-5556 install -r app-debug.apk` + `am start -W -n dev.weftleaf.android.debug/dev.weftleaf.android.MainActivity` + `logcat -d -s AndroidRuntime:E` | **通过**（安装成功、冷启动 `Status: ok`、`AndroidRuntime` 致命异常 = 0） |

## 3. 明确未验证项

1. **GitHub Actions 远端多架构实跑与 GHCR 推送**：本机 Docker 未缓存 `rust:1-bookworm` 基础镜像且尚未推送提交/标签到远端，`.github/workflows/server-docker.yml` 在 GitHub Actions `ubuntu-latest` 上实际编译 `linux/arm64` 交叉镜像、QEMU 冒烟及推送至 `ghcr.io/ariember/weftleaf-server` 需在推送分支/标签后确认首跑绿灯。
2. **物理 Android 真机实测**：本轮模拟器为 `Pixel_9_Pro(AVD) - 16`（`x86_64`）；物理中低端 `arm64-v8a` 真机上的 10 万字中文 IME 定型、硬渲染冷启动 p95、第三方应用真实多图分享与系统强杀后台续传仍待真机复测。
