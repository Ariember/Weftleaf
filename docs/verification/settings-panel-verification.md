# Weftleaf 管理面板与软件设置验证报告

## 本轮范围

按用户需求在左侧边栏最下方新增**管理面板（软件设置）**入口，点击后以居中浮层弹窗形式打开设置与运行管理面板，所有设置均绑定真实运行态行为并通过 `weftleafd` IPC 安全持久化到 `config.toml`，无 mock 控件或假开关。

严格遵守项目架构边界：
- 零新增第三方 crate，`Cargo.lock` 保持锁定不变；
- 桌面端不直接读写 `config.toml` 或 SQLite，所有配置保存/加载、索引扫描/重建、诊断查询均经 IPC 调用 `weftleafd`；
- `weftleaf-core` 不依赖 GPUI / SQLite / IPC，`weftleaf-cli` 继续保持零 GPUI / SQLite / `pulldown-cmark` / `notify` 依赖；
- `UserConfig` 扩展字段均具备 `#[serde(default)]` 与数值边界收敛，向后兼容旧版 `config.toml`，且全部登记到 `KNOWN_CONFIG_KEYS`。

## 已实现的真实行为

1. **左侧边栏最下方入口与全局唤起**：
   - 在最左功能侧栏（`render_ribbon`）最下方（打开笔记目录与主题切换下方）新增自绘 6 齿 Line-Duotone 齿轮按钮（`WeftleafIcon::Settings`，`assets/icons/settings.svg`），打开面板时自动高亮选中态，再次点击或按 `Esc` / 点击遮罩 / 右上角 `×` 均可关闭。
   - 同步支持全局快捷键 `Ctrl+,`（已核对 `gpui-base 0.12.0` 与 `EditorState` 无冲突）、命令面板（`Ctrl+Shift+P` ->「打开管理面板 / 软件设置」）及 CLI 启动参数 `--settings`。
   - 新增自定义 Line-Duotone SVG 图标 `settings.svg` 与 `keyboard.svg`（图标库总计 57 枚）。
2. **六大设置与管理分组（`crates/weftleaf-desktop/src/settings_panel.rs`）**：
   - **外观与界面**：主题模式（跟随系统 / 浅色 / 深色，即时应用并落盘）、界面字号（12–16 px 实时调整 `Theme.font_size`）、界面语言状态说明（`zh-CN`，如实标注当前内置简体中文并预留扩展）、默认工作区视图（源码 / 分栏 / 预览）、左侧文件栏与右侧大纲/反链栏开关。
   - **编辑器**：编辑器字号（12–26 px）、行高（1.4 / 1.6 / 1.8 / 2.0）、显示行号、长行自动换行、Tab 缩进宽度（2 / 4 空格），均实时作用于 `EditorAdapter` / `EditorState`。
   - **阅读与预览**：Markdown 预览正文字号（12–24 px，同步缩放 LaTeX 公式）、预览行高（1.5 / 1.72 / 1.9）、最大阅读宽度（680 / 780 / 920 / 1200 px）、代码块显示行号，实时作用于 `weftleaf-markdown::MarkdownTheme`。
   - **文件与保存**：自动保存开关与防抖延迟（1 / 1.5 / 3 / 5 秒，复用安全写入路径，严格门控 IME 组合态、只读保护模式及外部修改冲突，绝不静默覆盖）、崩溃恢复草稿开关、当前笔记目录切换与刷新、未处理恢复草稿计数及 `config.toml` 未知键告警展示。
   - **索引与后台**：后台空闲自动退出时长（30 秒 / 60 秒 / 5 分钟 / 不自动退出），保存时动态热更新运行中的 `weftleafd` 空闲计时器；当前库派生索引状态查看、增量扫描与重建索引；经 `GetDiagnostics` IPC 实时拉取进程 PID、运行时长、活跃客户端、Schema 版本、Profile 目录与 Named Pipe（支持一键复制到剪贴板）。
   - **快捷键与关于**：全局与编辑器快捷键速览、版本信息与二次确认「恢复默认设置」（保留当前笔记目录与窗口尺寸）。
3. **配置 Schema 与后台热同步**：
   - `weftleaf-core` 扩展 `UserConfig` 并新增 `sanitize()` / `sanitized()` 边界收敛与 `reset_preferences()`；
   - `weftleaf-storage` 更新 `KNOWN_CONFIG_KEYS`，加载与保存时统一执行 `sanitize()`；
   - `weftleaf-daemon` 将 `--idle-timeout-secs` 改为可选 CLI 覆盖：未传参时从 `config.toml` 初始化 `idle_shutdown_secs`，收到 `SaveUserConfig` 后热更新 `AtomicU64` 并唤醒空闲监控协程。

## 关键文件与架构变化

- `crates/weftleaf-core/src/config.rs` / `lib.rs`：扩展 `UserConfig` 字段、边界常量、收敛校验与重置方法及单元测试。
- `crates/weftleaf-storage/src/config_store.rs`：补全 `KNOWN_CONFIG_KEYS`、读写收敛及全字段零未知键往返测试。
- `crates/weftleaf-daemon/src/main.rs` & `tests/s0_s1_integration.rs`：支持从 `config.toml` 初始化并热更新空闲退出超时，新增跨进程 IPC 集成测试。
- `crates/weftleaf-desktop/assets/icons/settings.svg` / `keyboard.svg` & `src/icons.rs`：新增 2 枚 Line-Duotone 矢量图标。
- `crates/weftleaf-desktop/src/settings_panel.rs`：新增弹出式管理面板 UI 与格式化单元测试。
- `crates/weftleaf-desktop/src/{views.rs,overlays.rs,view_models.rs,commands.rs,theme.rs,editor_adapter.rs,preview.rs,service_client.rs,main.rs}`：接入左侧栏底部齿轮入口、实时设置同步、IME 安全自动保存、`GetDiagnostics` IPC 与 `Ctrl+,` / `--settings`。

## 实际执行的命令及结果

| 命令 | 结果 | 摘要 |
| --- | --- | --- |
| `cargo fmt --all -- --check` | 通过 | 全仓格式零差异 |
| `cargo build --workspace --locked` | 通过 | 全工作区 7 个 crate 零警告构建通过 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过 | 全工作区含测试目标零 warning / 零 error |
| `cargo test --workspace --locked` | 通过 | **84/84 通过**：`weftleaf-core` 24、`weftleaf-daemon` `s0_s1_integration` 7 + `s2_integration` 7、`weftleaf-desktop` 15（含 57 枚 SVG 校验与管理面板单测）、`weftleaf-markdown` 8、`weftleaf-protocol` 6、`weftleaf-storage` 17 |
| `cargo tree -p weftleaf-cli --locked --depth 1` | 通过 | 仅依赖 `clap` / `serde_json` / `tokio` / `weftleaf-core` / `weftleaf-protocol`，零 GPUI/SQLite 依赖 |

## Windows 真机验证状态

| 验证项 | 状态 | 说明 |
| --- | --- | --- |
| Windows 11 真实 GPUI 窗口浅色/深色管理面板渲染（`PrintWindow`，`1543×1022`） | **已验证** | 独立临时 `--profile-dir` 启动 `weftleafd.exe` + `weftleaf.exe --vault fixtures/demo-vault --settings`，浅色与深色模式均完整渲染左侧边栏底部齿轮入口选中态、居中弹出式管理面板、6 项左侧导航、底部实时后台连接态、主题/字号/布局控件与中文排版，且窗口可正常关闭 |
| 跨进程 Named Pipe IPC 配置持久化与 `weftleafd` 空闲超时热更新 | **已验证** | `save_user_config_roundtrips_settings_and_updates_daemon_idle_timeout_live` 实测通过 |
| 真实键鼠点击各设置分类、滚动、开关/步进器实时生效、自动保存与 `Ctrl+,` 交互 | **未验证** | 逻辑与状态流转已编译并通过单测/IPC 集成测试，真机人工点击与中文 IME 输入配合自动保存体验待人工复核 |
| 100% / 150% / 200% 多档 DPI 缩放与屏幕阅读器导航 | **未验证** | 本轮未执行多档缩放与屏幕阅读器人工验收，未宣称未测量的性能数据 |

## 已知限制

- 界面语言目前仅内置简体中文（`zh-CN`），面板内已明确说明配置结构预留多语言扩展，未提供空壳切换项。
- 本轮未新增后台服务注册、开机自启或未进入当前阶段的高级 AI/MCP 配置项。
