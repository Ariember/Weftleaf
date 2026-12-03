# ADR-003：单实例按需后台服务 + 本地 Named Pipe IPC

- **状态**：已采纳并完成 S0/S1 跨进程集成验证
- **问题**：GUI、CLI 及后续 MCP 桥若各自维护数据库与文件写入，会产生多写冲突与重复内存/索引开销。
- **决策**：拆分为 `weftleaf`、`weftleafd`、`weftleaf-cli` 三个可执行文件；所有文件与 SQLite 写入经由单实例 `weftleafd`；Windows 采用当前用户 SDDL 保护的 Named Pipe 与 OS Mutex；拉起后台时使用 `CreateProcessW(bInheritHandles = FALSE)` 隔离句柄；无客户端连接默认 60 秒后退出。
- **替代方案**：GUI 内嵌数据库、MCP 各自开实例（会造成写入竞争和双倍索引成本）；常驻 Windows 服务（违背按需低占用原则）。
- **影响**：必须先构建完整 workspace 确保相邻 `weftleafd.exe` 存在；跨进程通信引入轻量版本化帧协议开销。
- **回退/重评条件**：仅当出现真实多用户或远程部署需求时重新评估传输层。
