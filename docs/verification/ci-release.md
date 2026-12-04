# CI 与发布验证

工作流见 [ci.yml](../../.github/workflows/ci.yml)。分支与标签推送共用 Windows 格式检查、Clippy 与工作区测试。只有标签通过全部检查后，发布作业才会构建并上传 ZIP。

推送记录见 [GitHub Actions](https://github.com/Ariember/Weftleaf/actions/workflows/ci.yml)。首次标签发布时，核对 [GitHub Releases](https://github.com/Ariember/Weftleaf/releases) 上的标签与推送一致，并确认 ZIP 根目录包含 `weftleaf.exe`、`weftleafd.exe` 和 `weftleaf-cli.exe`。
