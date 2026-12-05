# CI 与发布验证

工作流见 [ci.yml](../../.github/workflows/ci.yml)，安装包脚本见 [weftleaf.iss](../../packaging/windows/weftleaf.iss) 与 [build-installer.ps1](../../scripts/build-installer.ps1)。分支与标签推送共用 Windows 格式检查、Clippy、工作区测试以及 Inno Setup 6 安装脚本编译校验（使用占位二进制文件在临时目录运行 `ISCC.exe` 验证脚本语法与资源路径）。只有标签通过全部检查后，发布作业才会构建 Release 二进制、打包 Windows x64 安装程序 `Weftleaf-windows-x64-setup.exe` 并上传至同名 GitHub Release（不再上传 `.zip`）。

## 安装包配置摘要（2026-12-05）

- **打包引擎**：Inno Setup 6（GitHub Actions `windows-2022` runner 预装 `ISCC.exe`，`lzma2/max` 固实压缩）。
- **安装范围与路径**：默认按当前用户安装至 `%LocalAppData%\Programs\Weftleaf`（免 UAC），交互向导支持切换为所有用户安装至 `C:\Program Files\Weftleaf`；固定 `AppId` 确保覆盖升级复用原安装目录、权限与任务选项并同步更新系统「应用与功能」版本号。
- **包含文件与选项**：打包 `weftleaf.exe`、`weftleafd.exe` 与 `weftleaf-cli.exe`；创建开始菜单快捷方式与卸载入口，可选桌面快捷方式（默认不勾选）及将安装目录加入用户/系统 `PATH`（默认勾选，采用 `REG_EXPAND_SZ` 安全读写并在卸载时精准移除）；安装/卸载前自动结束当前安装目录下的 `weftleafd.exe`，卸载绝不删除用户笔记库或 `%AppData%\Weftleaf` 配置数据。
- **内置更新器衔接**：桌面端 [updater.rs](../../crates/weftleaf-desktop/src/updater.rs) 已同步切换为匹配 `Weftleaf-windows-x64-setup.exe`、校验 Windows PE 头部与官方 SHA-256 摘要，并经分离脚本以 `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /CLOSEAPPLICATIONS /DIR=...` 静默升级（只读目录自动追加 `/ALLUSERS` 触发 UAC）。已安装的 `v0.1.0` 旧版仍寻找 `.zip`，需手动下载运行一次新安装包完成过渡。

## 本轮本地验证（2026-12-05）

| 检查项 | 结果 | 说明 |
| --- | --- | --- |
| `cargo fmt --all -- --check` | 通过 | 全仓格式零差异 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过 | 全工作区零警告 |
| `cargo test -p weftleaf-desktop --locked` | 通过 | 83/83 通过（1 项需联网测试 ignored），含更新器资产匹配、PE 头部校验与旧版 `.zip` 暂存清理单测 |
| `scripts/build-installer.ps1` 与 `apply-update.ps1` PowerShell AST 语法解析 | 通过 | 零语法错误 |
| `.github/workflows/ci.yml` YAML 解析 | 通过 | 含 `check` 与 `release` 两个作业 |
| 本机 `ISCC.exe` 编译与真实安装包交互/静默安装、升级与卸载实测 | **未验证** | 当前本机未安装 Inno Setup 6（`ISCC.exe` 缺失），且未安装 `actionlint`；待推送至 GitHub Actions `windows-2022` 完成 `Validate Windows installer script` 校验与标签发布后在 Windows 真机完成安装/升级/卸载端到端复核 |

## 历史记录

- 2026-12-04（旧版 ZIP 发布验证）：在 Windows x64 上通过 `actionlint`、格式检查、全目标 Clippy 和工作区测试（118 项通过，1 项文档测试按原标记忽略）；推送记录见 [GitHub Actions](https://github.com/Ariember/Weftleaf/actions/workflows/ci.yml) 与 [GitHub Releases](https://github.com/Ariember/Weftleaf/releases)。
