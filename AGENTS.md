# Weftleaf development rules

## Product

- Weftleaf（笺织）是 Windows 优先的本地 Markdown 笔记与 AI 上下文工具。
- 目标是输入可靠、界面精致、低资源占用。完整规格见 docs/WEFTLEAF_SPEC.md。
- 当前任务只实现用户指定阶段；首次默认 S0 + S1。

## Architecture

- 使用 Rust + GPUI Kit，默认 GPUI 后端；不能擅自改为 WebView 或另一 UI 栈。
- Markdown 原文是编辑事实，预览/AST/索引不得反向重写全文。
- GUI 和 CLI 通过 IPC 调用 daemon，不直接操作业务 SQLite 或写入笔记。
- core 不依赖 GPUI、SQLite、MCP 或 IPC；storage 实现 core 的接口。
- CLI/MCP 桥不能链接 GPUI，也不建立第二套 watcher、索引和模型。
- 持久状态、恢复内容和派生索引严格区分，重建索引不能删除前两者。

## Implementation

- 从当前锁定依赖的官方示例获取 API，实际编译验证，不编造接口。
- 慢 I/O、解析、数据库工作离开 UI 线程；队列和缓存有上限。
- 异步结果携带 source/revision/request ID，过期结果不应用到新文档。
- 写文件检查 expected revision，经统一安全写入路径并保留恢复能力。
- 用户输入和 I/O 错误使用 Result，不能用 unwrap/expect 掩盖。
- 服务端执行项目/路径权限检查，模型参数不构成授权。
- 未实现功能明确不可用，不能用 mock 数据或固定成功冒充。

## Verification

- 提交真实 Cargo.lock；使用固定工具链及 --locked 验证。
- 运行与改动相关的有效测试，重点覆盖文件安全、Unicode、范围和并发。
- Windows IME/GPU/DPI 必须真机验证；无法执行时明确写未验证。
- 性能报告包含全部相关进程与 GPU 口径，不宣称未测量的数字。
- 每轮更新 IMPLEMENTATION_STATUS 和 verification 报告。

## Working style

- 先检查已有修改，不覆盖用户代码。
- 常规实现和可逆修改自主完成；真正阻塞时指出具体原因。
- 不自动发布、上传用户内容或覆盖外部客户端配置。
- 未完成就是未完成；不为了通过验收删测试、屏蔽错误或放宽权限。
