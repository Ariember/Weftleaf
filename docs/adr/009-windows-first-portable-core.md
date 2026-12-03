# ADR-009：Windows 首发验证，核心领域保持可移植

- **状态**：已采纳并落地于 `weftleaf-core`、`weftleaf-protocol` 与 `weftleaf-storage`
- **问题**：首发目标平台为 Windows 11 x64（MSVC、DirectX 11、Named Pipe、`ReplaceFileW`），但核心领域逻辑与文本编解码不应与 Windows FFI 强耦合。
- **决策**：
  - `weftleaf-core` 不依赖任何平台 FFI 或系统库，可在任意目标平台运行核心单测
  - Windows 专属安全机制（SDDL DACL、`CreateMutexW`、`CreateProcessW(bInheritHandles=FALSE)`、`ReplaceFileW`、NTFS reparse point 校验）封装在局部平台模块（`win_ipc.rs`、`win_replace.rs`、`path_security.rs`）并附显式 `SAFETY` 注释
  - 非 Windows 平台尚未实现的 IPC 传输显式返回 `ErrorCode::UnsupportedPlatform`，不提供虚假成功实现
- **替代方案**：首轮同时强推全平台 IPC/安装器支持（分散主路径质量）。
- **回退/重评条件**：Windows 主路径（S0–S5）稳定且出现明确 macOS / Linux 需求时，在 `weftleaf-protocol` 中补充 Unix domain socket 传输。
