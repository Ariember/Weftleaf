# Weftleaf 设置面板分层改版与字体 / 滑动条验证报告

## 本轮范围

按用户需求重构设置面板的整体层级结构与字体设置界面，并将全部数值类调节项由分档按钮 / 步进器统一改为带 `↺` 恢复默认与数值读数的滑动条（`Slider`）。所有新增与改版控件均绑定真实运行态行为并通过 `weftleafd` IPC 安全持久化到 `config.toml`，无 mock 数据或空壳开关。

严格遵守项目架构边界：
- 零新增第三方 crate，`Cargo.lock` 保持锁定不变；
- 桌面端不直接读写 `config.toml` 或 SQLite，所有配置读写、索引扫描/重建与诊断查询均经 IPC 调用 `weftleafd`；
- `weftleaf-core` 不依赖 GPUI / SQLite / IPC，`weftleaf-cli` 保持零 GPUI / SQLite / `pulldown-cmark` / `notify` 依赖，`weftleaf-markdown` 仅依赖 `gpui-kit` 与 `pulldown-cmark`；
- `UserConfig` 新增字段均具备 `#[serde(default)]` 与边界收敛，全部登记到 `KNOWN_CONFIG_KEYS`，并向后兼容旧版 `config.toml`；
- 协议层将 `ServiceRequest::SaveUserConfig(Box<UserConfig>)` 与 `ServiceResponse::UserConfigLoaded(Box<ConfigLoadOutcome>)` 装箱以保持枚举体紧凑并满足 `clippy::large_enum_variant` 严格检查。

## 已实现的真实行为

1. **单层六项设置导航与卡片分层（参照参考图结构）**：
   - 左侧导航精简为单层 6 项：**关于** / **外观** / **界面** / **编辑器** / **文件与链接** / **快捷键**，配对新增的 5 枚 Line-Duotone SVG 图标（`circle-user.svg`、`monitor.svg`、`folder-cog.svg`、`command.svg`、`rotate-ccw.svg`，总计 64 枚）与 `SpringHighlight` 滑动选中胶囊。
   - 右侧内容区统一采用**粗体分区标题 + 浮白圆角卡片 + 水平内缩 1px 细分割线**分层；**外观**页的 4 套内置主题配色收敛为紧凑单行 4 列卡片，保证默认打开设置时**主题**与完整 5 行**字体**卡片一屏呈现。
2. **字体设置与安全系统字体选择器（`外观 → 字体`）**：
   - **界面字体**（`ui_font_family`）：点击整行（`>`）下钻至字体选择器；未指定其他字体时作为基础字体级联生效。
   - **正文字体**（`text_font_family`）：点击下钻选择，同步作用于源码编辑视图（`EditorAdapter`）与阅读预览视图（`MarkdownTheme` / 公式文本 / Mermaid 标签）；未指定时自动继承界面字体或默认正文字体。
   - **等宽字体**（`mono_font_family`）：点击下钻选择，同步作用于代码块、行内代码、Frontmatter 源码、`\mathtt{}` 及非 Markdown 代码/文本预览。
   - **安全字体解析与防崩保护（`theme.rs`）**：通过 `cx.text_system().all_font_names()` 枚举并缓存本机已安装字体，支持关键词实时搜索、分类推荐与实时中英/代码效果预览；任何手改或已卸载字体都会安全回退至已安装默认字体并在选择器内显式提示，绝不触发 GPUI 缺失字体 panic。
   - **字体大小**：`↺` 恢复默认 + 实时数值 + 连续滑动条（12–26 px），联动调节编辑与预览字号；拖拽过程即时预览不写盘，松手后经 IPC 持久化。
   - **快速调整字体大小**（`quick_font_size_adjustment`）：默认关闭；开启后在笔记工作区捕获 `Ctrl + 鼠标滚轮` 与触控板双指捏合（`PinchEvent`），阻断误滚动并实时步进调整字号并同步滑块与配置。
3. **整体缩放与全量滑动条替换**：
   - **界面 → 高级 → 缩放比例**（`ui_zoom`，75%–150%，步进 5%，默认 100%）：驱动 `Theme.font_size`（`window.set_rem_size`）、全局界面 `ui_rem(...)` 字号尺阶以及编辑器/预览有效字号与栏宽缩放。
   - **全部数值调节项统一改为滑动条**（消除原有所有分档分段控件与 `+/-` 步进器）：
     - 外观：`字体大小`（12–26 px）
     - 界面：`缩放比例`（75%–150%）
     - 编辑器：`编辑器字号`（12–26 px）、`编辑器行高`（1.20–2.20）、`Tab 缩进宽度`（2–8 空格）、`预览正文字号`（12–26 px）、`预览正文行高`（1.30–2.20）、`最大阅读宽度`（560–1400 px）
     - 文件与链接：`实时保存防抖延迟`（100 ms–5 秒）
     - 关于：`无客户端空闲自动退出`（0/已关闭–10 分钟）

## 关键文件变化

- `crates/weftleaf-core/src/config.rs` / `lib.rs`：新增 `ui_zoom`、`ui_font_family`、`text_font_family`、`mono_font_family`、`quick_font_size_adjustment` 及 `EDITOR_TAB_SIZE_{MIN,MAX}` / `UI_ZOOM_{MIN,MAX}` 边界收敛与单测。
- `crates/weftleaf-storage/src/config_store.rs`：登记全部新增配置键至 `KNOWN_CONFIG_KEYS` 并扩展全字段往返测试。
- `crates/weftleaf-protocol/src/{messages.rs,client.rs}`、`crates/weftleaf-daemon/src/main.rs`、`crates/weftleaf-daemon/tests/s0_s1_integration.rs`：装箱 `SaveUserConfig`/`UserConfigLoaded` 并扩展跨进程 IPC 配置同步集成测试。
- `crates/weftleaf-markdown/src/theme.rs`：新增 `MarkdownTheme::with_body_font_family` / `with_mono_font_family`。
- `crates/weftleaf-desktop/assets/icons/{circle-user,monitor,folder-cog,command,rotate-ccw}.svg` & `src/icons.rs`：新增 5 枚 Line-Duotone SVG 矢量图标。
- `crates/weftleaf-desktop/src/{theme.rs,view_models.rs,settings_panel.rs,editor_adapter.rs,preview.rs,inline_edit.rs,file_preview_view.rs,overlays.rs,views.rs,service_client.rs}`：实现安全字体级联解析、`ui_rem` 缩放尺阶、6 项分层导航、下钻字体选择器、10 组受控滑动条状态同步以及 `Ctrl + 滚轮` / `Pinch` 快捷字号调节。

## 实际执行的命令及结果

| 命令 | 结果 | 摘要 |
| --- | --- | --- |
| `cargo fmt --all -- --check` | 通过 | 全仓格式零差异 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过 | 全工作区含全部测试目标零 warning / 零 error |
| `cargo build --workspace --locked` | 通过 | 全工作区 7 个 crate 零警告构建通过 |
| `cargo test --workspace --locked` | 通过 | **137/137 执行用例通过**（另有 1 项 desktop 忽略用例与 1 项 markdown 文档忽略用例）：`weftleaf-core` 26、`weftleaf-daemon` `s0_s1_integration` 7 + `s2_integration` 7、`weftleaf-desktop` 42（含 64 枚 SVG 校验、安全字体级联回退、6 项导航几何与字体槽读写单测）、`weftleaf-markdown` 29、`weftleaf-protocol` 6、`weftleaf-storage` 20 |
| `cargo tree -p weftleaf-cli --locked --depth 1` | 通过 | 仅依赖 `clap` / `serde_json` / `tokio` / `weftleaf-core` / `weftleaf-protocol`，零 GPUI/SQLite 依赖 |
| `cargo tree -p weftleaf-markdown --locked --depth 1` | 通过 | 仅依赖 `gpui-kit` 与 `pulldown-cmark`，零 Weftleaf 领域依赖 |

## Windows 真机验证状态

| 验证项 | 状态 | 说明 |
| --- | --- | --- |
| Windows 11 真实 GPUI 窗口浅色/深色设置面板渲染（Per-Monitor DPI `PrintWindow`，`1543×1022`） | **已验证** | 独立临时 `--profile-dir` 启动 `weftleafd.exe` + `weftleaf.exe --vault fixtures/demo-vault --settings`（浅色与深色各一轮），逐像素核验 6 项左侧导航、底部后台状态、`Esc` + `×`、单行 4 列主题卡与完整 5 行**字体**卡片（含 `默认 >`、`↺ 16 [滑动条]`、`快速调整字体大小` 开关与底部留白）均无裁切且对齐清晰 |
| 跨进程 Named Pipe IPC 字体/缩放配置持久化与 `weftleafd` 空闲超时热更新 | **已验证** | `save_user_config_roundtrips_settings_and_updates_daemon_idle_timeout_live` 实测通过且未知键为空 |
| 真实键鼠拖拽全部滑动条、点击下钻字体选择器切换中英/等宽字体、`Ctrl + 滚轮` 与触控板双指缩放调字号、中文 IME 组合输入交互 | **未验证** | 逻辑与状态同步均已编译并通过单测/IPC 集成测试，真机人工交互手感与 IME 组合态待人工复核 |
| 100% / 150% / 200% 多档 DPI 缩放与屏幕阅读器导航 | **未验证** | 本轮未执行多档系统 DPI 与屏幕阅读器人工验收，未宣称未测量的性能数据 |

## 已知限制

- 参考图「高级」中出现的「原生菜单」「窗口边框样式」「在新窗口中打开设置」在当前阶段尚未有对应桌面框架能力支持；遵循项目规则未放置空壳假控件，仅展示并实现了真实生效的「缩放比例」滑动条。
- 界面语言目前内置简体中文（`zh-CN`），保留多语言配置扩展结构。

## 管理面板与弹窗滚轮穿透修复（2026-12-05）

### 问题原因

在 `gpui-pre 0.3.15` 中，命中测试（`hit_test`）仅在遇到 `HitboxBehavior::BlockMouse`（由 `.occlude()` 设置）时才会停止继续向后穿透底层元素的 hitbox，且 `overflow_y_scroll()` 容器在 `Bubble` 阶段处理 `ScrollEvent` 时默认不阻断冒泡。此前全局弹窗遮罩 `weftleaf-overlay-backdrop`、管理面板 `settings-modal-card` 及其他弹窗/笔记库切换浮层均未调用 `.occlude()` 与 `.on_scroll` 阻断，导致在管理面板内上下滚动时底层编辑器、Markdown 预览、侧栏等区域一并收到滚轮事件并同步滚动。

### 修复内容

- `crates/weftleaf-desktop/src/overlays.rs`：为 `weftleaf-overlay-backdrop` 以及 `quick-open-card`、`global-search-card`、`command-palette-card`、`ambig-link-card`、`unresolved-link-card` 添加 `.occlude()` 与 `.on_scroll(|_, _, cx| cx.stop_propagation())`。
- `crates/weftleaf-desktop/src/settings_panel.rs`：为 `settings-modal-card` 添加 `.occlude()` 与 `.on_scroll(|_, _, cx| cx.stop_propagation())`（内部 `settings-content-scroll` 与 `settings-nav-scroll` 位于卡片子层，仍正常独立滚动）。
- `crates/weftleaf-desktop/src/vault_manager.rs`：为 `vault-switcher-backdrop`、`vault-switcher-popover-card` 与 `vault-manager-modal-card` 添加 `.occlude()` 与 `.on_scroll(|_, _, cx| cx.stop_propagation())`。
- `crates/weftleaf-desktop/src/views.rs`：为编辑区 `Ctrl + 滚轮` / 双指捏合快捷字号调节补充 `!self.vault_switcher_open` / `!view.vault_switcher_open` 门控。

### 验证记录

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过（0 diffs） |
| `cargo clippy -p weftleaf-desktop --all-targets --locked -- -D warnings` | 通过（0 warnings） |
| `cargo test -p weftleaf-desktop --locked` | 通过（74 passed, 0 failed, 1 ignored） |

- **Windows 真机交互状态（未验证）**：尚未在可见桌面会话中人工实测鼠标滚轮/触控板滚动管理面板、遮罩点击关闭、管理面板内 `Select` 下拉框滚动及笔记库切换浮层滚动，待真机人工复核。

## 「关于」页面精简与左下角单行状态栏优化（2026-12-06）

### 改动内容

- **精简「设置 → 关于」界面**（`crates/weftleaf-desktop/src/settings_panel.rs`、`view_models.rs`、`views.rs`、`updater.rs`、`service_client.rs`）：
  - 移除面向开发的「运行时诊断」整块卡片（PID/运行时长/活跃客户端、Protocol/能力数、SQLite Schema、可恢复告警、Profile 目录与 IPC Named Pipe）及桌面端不再使用的 `diagnostics_report`/`refresh_diagnostics` 请求状态（保留 `weftleaf-cli` 与 `weftleafd` 侧诊断接口不受影响）。
  - 移除不可切换的只读「语言」卡片，以及「后台服务」卡片中与左下角重复且含 `Named Pipe`/`weftleafd`/`刷新诊断` 的状态行。
  - 精简「应用」副标题与「后台服务」其余 3 项设置文案，去掉内部架构与进程名术语，保留应用版本、软件更新、托盘驻留、空闲退出、彻底退出全部进程与恢复默认设置。
- **左下角单行「后台服务」状态与版本号**（`crates/weftleaf-desktop/src/settings_panel.rs`）：
  - 将设置侧栏左下角状态指示与 `笺织 v<version>` 合并为单行左右对齐展示。
  - 文本固定为「后台服务」（去除「运行中」等动态长文案），圆点颜色按三态区分：绿色（`status_ok`）表示正常、黄色（`status_warn`）表示待处理（连接中/重建索引/索引更新中或待更新/后台版本待重启）、红色（`status_err`）表示故障（断连或索引服务不可用），悬停展示详细说明并支持点击刷新。

### 验证记录

| 命令 | 结果 |
| --- | --- |
| `cargo test --locked -p weftleaf-desktop` | 通过（112 passed, 0 failed, 1 ignored；含新增 `daemon_indicator_maps_normal_pending_and_fault_states` 单测） |
| `cargo clippy --locked -p weftleaf-desktop --all-targets --no-deps -- -D warnings` | 本次修改的 5 个文件零警告（未改动的 `inline_edit.rs` 存在既有 4 处 `collapsible_if`） |
| `rustfmt --edition 2024 --check`（改动文件） | 新增与改动片段格式无差异 |

- **Windows 真机视觉与 DPI 状态（未验证）**：本次未在可见桌面会话实机启动截图核验「关于」页精简布局、左下角单行间距与三态圆点颜色表现，待人工真机复核。
