# CI 与发布验证

工作流见 [ci.yml](../../.github/workflows/ci.yml)。分支与标签推送共用 Windows 格式检查、Clippy 与工作区测试。只有标签通过全部检查后，发布作业才会构建并上传 ZIP。

2026-12-04 在 Windows x64 上验证通过：`actionlint`、格式检查、全目标 Clippy 和工作区测试（118 项通过，1 项文档测试按原标记忽略）。干净构建需先执行 `cargo build -p weftleaf-cli --locked`，供 daemon 跨进程测试启动。使用本机已有 Release 二进制执行工作流的打包命令，已核对 ZIP 根目录的三个文件名。

推送记录见 [GitHub Actions](https://github.com/Ariember/Weftleaf/actions/workflows/ci.yml)。首次标签发布时，核对 [GitHub Releases](https://github.com/Ariember/Weftleaf/releases) 上的标签与推送一致，并确认 ZIP 根目录包含 `weftleaf.exe`、`weftleafd.exe` 和 `weftleaf-cli.exe`。
