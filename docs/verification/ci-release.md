# CI 与发布验证

工作流见 [ci.yml](../../.github/workflows/ci.yml)。分支与标签推送共用 Windows 格式检查、Clippy 与工作区测试。只有标签通过全部检查后，发布作业才会构建并上传 ZIP。

2026-12-04 在 Windows x64 上验证通过：`actionlint`、格式检查、全目标 Clippy 和工作区测试（118 项通过，1 项文档测试按原标记忽略）。干净构建需先执行 `cargo build -p weftleaf-cli --locked`，供 daemon 跨进程测试启动。测试使用 runner 临时目录的完整路径；本机以目录联接作为临时目录时，首次创建 profile 前后得到不同的 IPC 名称，可复现连接超时。

使用 `cargo build --workspace --bins --release --locked` 构建并打包，已核对 ZIP 的三个二进制文件。解压后运行 CLI 查询独立 profile 的状态，确认可启动相邻 daemon 并返回 `index_state: ready`。

推送记录见 [GitHub Actions](https://github.com/Ariember/Weftleaf/actions/workflows/ci.yml)。首次标签发布时，核对 [GitHub Releases](https://github.com/Ariember/Weftleaf/releases) 上的标签与推送一致，并确认 ZIP 根目录包含 `weftleaf.exe`、`weftleafd.exe` 和 `weftleaf-cli.exe`。
