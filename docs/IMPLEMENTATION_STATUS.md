# Weftleaf 实施状态追踪

> 状态口径严格遵循 [WEFTLEAF_SPEC.md](WEFTLEAF_SPEC.md) 第 24.3 节：`未开始` / `进行中` / `已实现待验证` / `已验证` / `阻塞` / `暂缓`。  
> 最后更新：2026-12-03

## S0：技术基线与最小运行架构

| 交付项 | 状态 | 说明与证据 |
| --- | --- | --- |
| Workspace、固定工具链、真实 `Cargo.lock` 与最小 README | 已验证 | Rust `1.100.1-x86_64-pc-windows-msvc`，全量 `--locked` 构建/检查/Release 通过 |
| GPUI 窗口、亮暗/跟随系统主题基础、侧栏/编辑区/状态栏结构 | 已验证 | `gpui-kit = "=0.12.0"` 默认 `gpui-pre 0.3.15` 后端，Windows 11 Direct3D 11.1 实测可见窗口并干净关闭 |
| Kit 源码编辑器适配层（`editor_adapter`）与重绘状态保持 | 已实现待验证 | 代码实体由视图持久持有，支持 `Ctrl+F`、撤销/重做与 IME 组合态检测；真实中文拼音候选窗跟随与高 DPI 人工体验待真机交互验收 |
| 独立单实例 daemon、Windows Named Pipe、协议握手与 `health/status/diagnostics` | 已验证 | OS Mutex 单实例、SDDL 当前用户保护、`CreateProcessW(bInheritHandles=FALSE)`、多客户端共享与 60s 空闲退出已通过跨进程集成测试 |
| GUI 与 CLI 均经 IPC 获取真实后台状态，CLI 不依赖 GPUI | 已验证 | `cargo tree -p weftleaf-cli --locked` 确认零 GPUI/SQLite/daemon 依赖；真机 GUI+CLI 并发 `active_clients=2` 实测通过 |
| 依赖与 feature 基线报告 | 已验证 | 见 [DEPENDENCY_BASELINE.md](DEPENDENCY_BASELINE.md) |
| Windows 启动与资源基线记录 | 已验证 | 已记录 Release 双进程 + GPU 口径基线，见 [s0-s1-verification.md](verification/s0-s1-verification.md) |
| Windows 中文输入法 / 100%-200% 缩放 / 屏幕阅读器人工验收 | 已实现待验证 | 无法由自动化脚本替代，需人工在真机交互执行清单（见验证报告） |

## S1：初始工程与真实文件编辑闭环

| 交付项 | 状态 | 说明与证据 |
| --- | --- | --- |
| 打开目录（CLI `--vault` 与原生目录选择器）、目录浏览与新建 Markdown | 已验证 | 经 `weftleafd` 统一服务提供，排除 `.weftleaf`/`.git`，单元测试与跨进程 IPC 测试通过 |
| 加载原文、源码编辑、经 daemon 安全保存、磁盘重读一致 | 已验证 | `weftleaf-core` + `weftleaf-storage` + `weftleaf-daemon` + `weftleaf-desktop` 完整纵向打通 |
| BLAKE3 `SourceRevision`、UTF-8 BOM / LF / CRLF 保留、混合换行只读保护 | 已验证 | 无修改字节零变更；BOM+CRLF 局部编辑保留原格式；非法 UTF-8 拒绝有损覆盖；混合换行需显式转换 |
| 唯一安全写入路径、`state.sqlite` `operation_journal`、`ReplaceFileW` 与冲突处理 | 已验证 | 覆盖并发旧 revision 拒绝、外部修改/删除冲突、提交窗口竞争（`CommittedWithConflict`）、只读失败与崩溃重启协调 |
| 检测当前打开文件的外部修改与删除，保留未保存缓冲区 | 已验证 | 后端 `check_document_state` 经跨进程测试验证；桌面端窗口激活与 3 秒轻量检查已接入 |
| 输入法组合态安全的防抖恢复草稿策略 | 已实现待验证 | 已基于 `EditorState::is_composing()` 门控 1500ms 防抖恢复草稿（组合态绝不落盘）；真实中文 IME 组合交互待真机人工验证 |
| 用户配置（`config.toml`）与窗口基本状态持久化 | 已验证 | 主题、侧栏、最近 vault 与窗口尺寸持久化通过真机验证；未知配置键显式告警 |
| 路径安全与 Windows NTFS junction 越界防护 | 已验证 | 拒绝 `..`/盘符/UNC/ADS/保留设备名/末尾空格点及越界 NTFS junction（真机 `mklink /J` 集成测试通过） |
| 文件安全自动化测试与首轮交付报告 | 已验证 | 27/27 单元与跨进程集成测试通过，见 [s0-s1-verification.md](verification/s0-s1-verification.md) |

## 后续阶段（本轮边界之外）

| 阶段 | 状态 | 说明 |
| --- | --- | --- |
| S2：派生索引（`index.sqlite` / FTS5 / 中文检索）、原生只读预览、wikilink 与反链 | 未开始 | 本轮仅保留 `IndexState::Unavailable` 诚实回报，未提前实现或 mock |
| S3：项目绑定、确定性规则选择、AI 项目记忆工作流、本地版本文档包 | 未开始 | S2 验收后启动 |
| S4：官方 `rmcp` MCP stdio 桥与五个公开工具 | 未开始 | S3 验收后启动 |
| S5：日常质量打磨、多标签页、完整性能基准（V1–V4）与便携发布验证 | 未开始 | S4 验收后启动 |
| S6：按需扩展（Live Preview / 数学 / Mermaid / 语义检索 / 图谱 / 同步） | 暂缓 | 需独立需求与 ADR 评估 |
