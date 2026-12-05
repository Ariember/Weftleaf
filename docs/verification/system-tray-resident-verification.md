# 系统托盘轻量驻留与完整退出验证报告

- **日期**：2026-12-05
- **分支 / 基线**：`kettu/session-611491`
- **工具链**：Rust `1.100.1-x86_64-pc-windows-msvc`（全量 `--locked` 验证，零新增第三方 crate）

## 1. 架构与实现摘要

为避免使用 AI 记忆服务（MCP / CLI）时必须长期保持重型 GPUI 主窗口打开，由轻量单实例后台 `weftleafd.exe` 直接托管 Windows 原生系统托盘图标：

1. **零 GPUI / 零新增依赖的原生 Win32 托盘（`crates/weftleaf-daemon/src/tray.rs` + `build.rs`）**：
   - 通过 `build.rs` 将现有 9 帧 `assets/weftleaf.ico` 写入 `weftleafd.exe` 资源 ID 1，托盘按系统 `SM_CXSMICON`/`SM_CYSMICON` 加载清晰图标；
   - 独立低开销 Win32 消息线程 `weftleafd-tray` 使用 `Shell_NotifyIconW`、`TrackPopupMenuEx` 与 `TaskbarCreated`（Explorer 重启自动恢复）；
   - 左键/双击托盘（500ms 防抖）或右键「打开 / 显示 Weftleaf 主界面」：若该 profile 已有可见主窗口则恢复并置前（过滤 Windows 11 注入的空标题 `UAC_InputIndicatorOverlayWnd` / `WS_EX_TOOLWINDOW` 辅助窗口），否则以 `bInheritHandles = FALSE` 重新拉起相邻 `weftleaf.exe`；
   - 右键「退出 Weftleaf」或系统注销/安装器关闭（`WM_CLOSE` / `WM_ENDSESSION`）：先向该 profile 全部活跃桌面主窗口异步投递 `WM_CLOSE`（触发主界面 `on_window_should_close` 自动落盘），等待最多 5 秒完成未保存写盘与退出，再停止 `weftleafd` 并移除托盘图标，真正结束全部进程。
2. **协议与权限边界（`weftleaf-core` / `weftleaf-storage` / `weftleaf-protocol`）**：
   - `UserConfig` 新增 `close_to_tray: bool`（默认 `true`），`config.toml` 全键往返零未知键；
   - `DaemonStatus` 新增 `tray_active: bool`；
   - 新增仅限 `DesktopAdmin` 的 `ServiceRequest::SetTrayMode` 与 `ServiceRequest::ShutdownDaemon`（能力标识 `tray_lifecycle`），**受限 `ScopedBinding` / MCP 连接由服务端连接级鉴权硬拒绝（`PermissionDenied`）**；
   - 启用 `tray_active` 时暂停 `weftleafd` 空闲自动退出；关闭托盘驻留后立即恢复 `idle_shutdown_secs` 计时；CLI/MCP 自动化或 `--no-tray` 默认无托盘，完全兼容既有按需空闲退出行为。
3. **桌面端与 CLI 接入（`weftleaf-desktop` / `weftleaf-cli`）**：
   - `weftleaf.exe` 启动加载配置后同步 `SetTrayMode(close_to_tray)`，关闭主窗口时照常落盘并彻底退出释放 GPUI/D3D11 内存与显存；
   - 设置 → 关于 → 后台服务新增「关闭界面后驻留系统托盘」开关、「彻底退出应用与后台服务」按钮及运行时诊断 `托盘常驻` 状态；命令面板新增「完全退出 Weftleaf（停止后台服务）」；退出更新安装前主动通知 `weftleafd` 优雅退出以清理托盘图标；
   - `weftleaf-cli status` 展示 `tray_active`，新增 `weftleaf-cli stop` 优雅停止后台。

## 2. 自动化检查与测试结果

| 检查项 | 命令 | 结果 |
| --- | --- | --- |
| 格式检查 | `cargo fmt --all -- --check` | 通过 |
| 静态检查 | `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过（0 警告） |
| 全工作区构建 | `cargo build --workspace --locked` | 通过 |
| 全工作区测试 | `cargo test --workspace --locked` | **217/217 通过**（0 失败，2 ignored） |
| `weftleaf-daemon` 专项测试 | `cargo test -p weftleaf-daemon --locked` | **27/27 通过**（含新增 `tray` 单测 2 项、`s0_s1_integration` 托盘驻留/显式退出/`--no-tray` 3 项、`s3_integration` 受限连接硬拒 `SetTrayMode`/`ShutdownDaemon`） |
| 依赖隔离校验 | `cargo tree -p weftleaf-cli --locked --depth 2` & `cargo tree -p weftleaf-daemon --locked --depth 2` | 通过：CLI 与 daemon 均保持零 GPUI 依赖；`Cargo.lock` 仅在 `weftleaf-daemon` 复用已锁定 `windows-sys 0.101.0` |

## 3. Windows 11 真机端到端生命周期实测

在独立临时 profile（`close_to_tray = true`、`idle_shutdown_secs = 1`）下使用真实编译产物 `target\debug\weftleaf.exe`、`weftleafd.exe`、`weftleaf-cli.exe` 执行 5 步闭环实测：

| 步骤 | 动作 | 实测结果 |
| --- | --- | --- |
| 1. 打开主界面 | 启动 `weftleaf.exe --profile-dir <tmp>` | `weftleaf.exe`（Working Set **84.86 MB**）与 `weftleafd.exe`（Working Set **15.95 MB**）正常启动并自动进入 `tray_active = True` |
| 2. 关闭主窗口 | 向 `Zed::Window`（`Weftleaf · 笺织`）发送 `WM_CLOSE` | `weftleaf.exe` 干净退出（`exit_code = 0`），彻底释放界面进程与 GPU 显存 |
| 3. 后台托盘驻留 | 等待 2.2s（超过 `idle_shutdown_secs = 1`） | `weftleafd.exe` 保持同实例存活（Working Set **15.86 MB**，0 GPU 占用，`tray_active = True`），IPC 立即响应 |
| 4. 托盘重新打开 | 向托盘消息窗发送 `WM_LBUTTONUP` 回调 | `weftleafd.exe` 成功重新拉起 `weftleaf.exe` 并呈现可见主窗口 |
| 5. 托盘彻底退出 | 触发托盘 `QuitAll`（`WM_CLOSE`） | `weftleafd.exe` 先温和关闭已打开的 `weftleaf.exe`（`gui2_exited = True`），随后退出 `weftleafd.exe`（`daemon_exited = True`）并移除 `daemon.pid`，无残留进程 |

> 口径说明：上述 Working Set 为 debug 构建下的单次双进程实测值（仅对比关闭主界面前后的进程释放效果，未计入独立 GPU 显存计数，不作为 Release 性能基准宣称）。

## 4. 人工真机待复核项（未验证）

- Windows 11 托盘区与溢出面板中 100% / 150% / 200% 多档 DPI 下的托盘图标视觉清晰度；
- 鼠标左键单击/双击托盘图标置前已有窗口、右键弹出原生菜单的视觉排版与点击交互手感；
- 设置面板「关于 → 后台服务」新增开关与「退出全部进程」按钮的视觉布局与点击交互。
