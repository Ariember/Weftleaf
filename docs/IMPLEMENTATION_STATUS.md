# Weftleaf 实施状态追踪

> 状态口径严格遵循 [WEFTLEAF_SPEC.md](WEFTLEAF_SPEC.md) 第 24.3 节：`未开始` / `进行中` / `已实现待验证` / `已验证` / `阻塞` / `暂缓`。  
> 最后更新：2026-12-04

推送检查与 Windows x64 标签发布已配置，见 [CI 与发布验证](verification/ci-release.md)。

## S0：技术基线与最小运行架构

| 交付项 | 状态 | 说明与证据 |
| --- | --- | --- |
| Workspace、固定工具链、真实 `Cargo.lock` 与最小 README | 已验证 | Rust `1.100.1-x86_64-pc-windows-msvc`，全量 `--locked` 构建/检查/Release 通过 |
| GPUI 窗口、亮暗/跟随系统主题基础、侧栏/编辑区/状态栏结构 | 已验证 | `gpui-kit = "=0.12.0"` 默认 `gpui-pre 0.3.15` 后端，Windows 11 Direct3D 11.1 实测可见窗口并干净关闭 |
| Kit 源码编辑器适配层（`editor_adapter`）与重绘状态保持 | 已实现待验证 | 代码实体由视图持久持有，支持 `Ctrl+F`、撤销/重做与 IME 组合态检测；真实中文拼音候选窗跟随与高 DPI 人工体验待真机交互验收 |
| 独立单实例 daemon、Windows Named Pipe、协议握手与 `health/status/diagnostics` | 已验证 | OS Mutex 单实例、SDDL 当前用户保护、`CreateProcessW(bInheritHandles=FALSE)`、多客户端共享与 60s 空闲退出已通过跨进程集成测试 |
| GUI 与 CLI 均经 IPC 获取真实后台状态，CLI 不依赖 GPUI | 已验证 | `cargo tree -p weftleaf-cli --locked` 确认零 GPUI/SQLite/pulldown-cmark/notify/daemon 依赖 |
| 依赖与 feature 基线报告 | 已验证 | 见 [DEPENDENCY_BASELINE.md](DEPENDENCY_BASELINE.md) |
| Windows 启动与资源基线记录 | 已验证 | 见 [s0-s1-verification.md](verification/s0-s1-verification.md) 与 [s2-verification.md](verification/s2-verification.md) |
| Windows 中文输入法 / 100%-200% 缩放 / 屏幕阅读器人工验收 | 已实现待验证 | 无法由自动化脚本替代，需人工在真机交互执行清单（见验证报告） |

## S1：初始工程与真实文件编辑闭环

| 交付项 | 状态 | 说明与证据 |
| --- | --- | --- |
| 打开目录（CLI `--vault` 与原生目录选择器）、目录浏览与新建 Markdown | 已验证 | 经 `weftleafd` 统一服务提供，排除 `.weftleaf`/`.git`，单元测试与跨进程 IPC 测试通过 |
| 加载原文、源码编辑、经 daemon 安全保存、磁盘重读一致 | 已验证 | `weftleaf-core` + `weftleaf-storage` + `weftleaf-daemon` + `weftleaf-desktop` 完整纵向打通 |
| BLAKE3 `SourceRevision`、UTF-8 BOM / LF / CRLF 保留、混合换行只读保护 | 已验证 | 无修改字节零变更；BOM+CRLF 局部编辑保留原格式；非法 UTF-8 拒绝有损覆盖；混合换行需显式转换 |
| 唯一安全写入路径、`state.sqlite` `operation_journal`、`ReplaceFileW` 与冲突处理 | 已验证 | 覆盖并发旧 revision 拒绝、外部修改/删除冲突、提交窗口竞争（`CommittedWithConflict`）、只读失败与崩溃重启协调 |
| 检测当前打开文件的外部修改与删除，保留未保存缓冲区 | 已验证 | 后端 `check_document_state` 经跨进程测试验证；桌面端窗口激活与轻量检查已接入 |
| 输入法组合态安全的防抖恢复草稿策略 | 已实现待验证 | 已基于 `EditorState::is_composing()` 门控 1500ms 防抖恢复草稿（组合态绝不落盘）；真实中文 IME 组合交互待真机人工验证 |
| 实时自动保存、关闭/切页/失焦自动落盘与会话内跨文件撤销/重做保留 | 已实现待验证 | 默认并强制开启实时保存（默认 200ms 防抖，范围 100ms–30s），在编辑停顿、编辑器/窗口失焦、切换笔记/目录/历史导航及关闭窗口（`on_window_should_close`）时自动串行落盘，杜绝并发保存导致的 `RevisionConflict` 与外部检测误报；`EditorAdapter` 维护有上限（32 篇）的每 `SourceId` `EditorState` 会话缓存，保存与切页不清空撤销栈，退出前随时 `Ctrl+Z` / `Ctrl+Y` / `Ctrl+Shift+Z` 回退并同步实时落盘（见 [realtime-save-verification.md](verification/realtime-save-verification.md)） |
| 用户配置（`config.toml`）与窗口基本状态持久化 | 已验证 | 主题、侧栏、最近 vault 与窗口尺寸持久化通过真机验证；未知配置键显式告警 |
| 路径安全与 Windows NTFS junction 越界防护 | 已验证 | 拒绝 `..`/盘符/UNC/ADS/保留设备名/末尾空格点及越界 NTFS junction（真机 `mklink /J` 集成测试通过） |
| 文件安全自动化测试与首轮交付报告 | 已验证 | 见 [s0-s1-verification.md](verification/s0-s1-verification.md) |

## S2：可用的本地笔记库

扩展与原始 HTML 的快捷演示已接入桌面分栏及独立 showcase。支持的标签只生成原生文字样式，安全回退范围与验证记录见 [Markdown 预览验证](verification/markdown-latex-highlight-verification.md#扩展与原始-html-快捷预览)。

| 交付项 | 状态 | 说明与证据 |
| --- | --- | --- |
| 独立派生索引库 `profile/index.sqlite`（FTS5 建表/写入/查询/删除/重建）与双库隔离 | 已验证 | `schema_version = 2`（`content='', contentless_delete=1, detail=column`，`rowid = chunk_id` 精确删除），独立 1 writer + 2 read-only 连接池（每连接 4 MiB cache 上限）；实测物理删除 `index.sqlite` 并重建后 `state.sqlite` 与恢复记录 100% 保留 |
| 增量扫描器与 `notify 9.0.0` watcher（防抖去重、溢出协调、删除与重命名收敛） | 已验证 | 跨进程 Windows 集成测试实测外部新建、修改、重命名、删除后搜索结果与反链自动收敛；后台 2 并发上限 + 64 篇小批提交与 `state.sqlite` 批量事务不阻塞并发读写 |
| 无词典中文（单字+双字）与代码符号词法检索、安全查询转义、原文高亮与绑定分页 cursor | 已验证 | 覆盖单/双字中文、`snake_case`/`PascalCase`/`C++`、FTS5 运算符安全转义、跨 vault 越权 cursor 返回 `PermissionDenied`、generation 推进返回 `StaleRevision` |
| `[[wikilink]]`、普通 Markdown 内链、标题锚点、歧义列表与反向链接 | 已验证 | 明确路径优先、唯一文件名解析、多候选同名显式返回 `Ambiguous`（绝不随机选择）、缺失目标返回 `Unresolved` 支持一键创建、越界相对路径返回 `Blocked` |
| 旧来源定位过期校验（`locate_source`） | 已验证 | 磁盘修改后返回 `StaleRevision` + 新版本摘要 + 标题重定位行号，删除文件返回 `deleted = true`，UI 显式横幅提示 |
| 命令行索引重建与检索（`weftleaf-cli index rebuild --vault <id>` / `status` / `scan` / `search` / `vaults`） | 已验证 | 跨进程实测 CLI 重建与检索通过，且 `weftleaf-cli` 保持零 GPUI/SQLite/pulldown-cmark/notify 依赖 |
| 原生只读 Markdown 预览（零 WebView）、右侧大纲/反链面板、标签侧栏、快速打开（`Ctrl+P` / `Ctrl+K`）、全库搜索（`Ctrl+Shift+F`）、命令面板（`Ctrl+Shift+P`）、历史导航与快捷键 | 已实现待验证 | 代码编译、clippy 与单测通过；预览排版、本地图片展示、快捷键焦点切换、搜索浮层键盘导航与多档缩放视觉体验需人工真机交互复核（见 [search-shortcut-verification.md](verification/search-shortcut-verification.md)） |
| 独立可迁移 Markdown / LaTeX / 代码高亮组件库（`crates/weftleaf-markdown`，零新增第三方 crate，仅依赖 `gpui-kit` + `pulldown-cmark`，内置全部 SVG 矢量图标；包含纸感/暗炭双主题、「笔记属性」面板、9 类 Obsidian/GFM Callout、CJK 避头尾基线对齐内联流、纯 Rust 原生 GPUI TeX 盒子数学排版引擎与 20+ 语言代码语法高亮卡片；同步接入 `weftleaf-desktop` 预览与非 Markdown 代码文件预览，并提供独立展示应用 `examples/showcase.rs`） | 已实现待验证 | 全仓 78/78 项 `--locked` 测试与 `clippy -D warnings` 零警告通过；`cargo tree -p weftleaf-markdown --locked --depth 1` 确认零 Weftleaf 领域依赖、`weftleaf-cli` 仍零 GPUI/SQLite 依赖；Windows 11 浅/深色 `PrintWindow` 实机截图（`1368×1122` / `1543×1022`）已核验参考例题、`笔记属性`、Teal Callout、行内/块级 LaTeX（含分式、`\boxed`、积分、求和上下限、矩阵、`cases`、`aligned`、根式与公式内中文）与多语言代码高亮；点击双链/标签/一键复制/滚动手感及 100%–200% 多档 DPI 体验待人工真机交互复核（见 [markdown-latex-highlight-verification.md](verification/markdown-latex-highlight-verification.md)） |
| 原生 GPUI Mermaid 图表渲染与图表/源码自由切换（纯 Rust 零 WebView 零新增依赖，集成在 `weftleaf-markdown::mermaid`：支持 Flowchart/Graph、Sequence、State、Class、ER、Pie、Mindmap、Gantt 8 类图表与 `Language::Mermaid` 语法高亮；每个 Mermaid 卡片支持单块「图表 / 源码」分段切换、自适应/手动缩放与一键复制，桌面端笔记顶栏（仅含 Mermaid 笔记显示）与命令面板提供整篇一键切换，并支持独立 `.mmd` / `.mermaid` 文件只读预览切换；语法错误或未支持图表类型自动回退至诚实提示横幅 + 高亮源码） | 已实现待验证 | 全工作区 Release 89/89 项 `--locked` 测试（含新增 11 项 Mermaid 解析/CJK/边界/高亮/Markdown 块单测及跨进程 `weftleaf-daemon` 集成测试）与 `clippy --workspace --all-targets --locked -- -D warnings` 零警告通过；`cargo tree -p weftleaf-markdown` 与 `weftleaf-cli` 边界保持零污染；Windows 11 浅/深色 `PrintWindow` 实机截图（`1368×1122` / `1543×1022`）经多轮逐像素复核确认流程图、子图、菱形/圆柱/胶囊、时序图（角色/激活条/`alt`/`else`/注释）、状态图自适应缩放与回环、类图泛型、饼图、思维导图、高亮源码切换与桌面端集成均正常；单块/整篇点击切换交互、手动缩放横向滚动手感及 100%–200% 多档 DPI 体验待人工真机交互复核（见 [mermaid-rendering-verification.md](verification/mermaid-rendering-verification.md)） |
| 界面精简与应用图标（图标化工具栏、居中快速打开入口、分段视图切换、去除 PID/Profile/Pipe/修订号等诊断文字、自主设计全套 57 枚「笺织 Line-Duotone」SVG 图标系统 `assets/icons/` + `src/icons.rs` 覆盖业务 UI、三栏 Ribbon、管理面板与 `gpui-component` 内部检索/清除控件；全量显式 `px` 图标尺阶 `icon_size` + 统一按钮构建器消除 `rem_size=14px` 缩放压缩并同步放大 `weftleaf-markdown` 预览/Mermaid 图标与管理面板图标；`assets/weftleaf.svg` 母版 + 多尺寸 `weftleaf.ico` 经 `build.rs` 写入 exe 资源 ID 1） | 已实现待验证 | 合并 Mermaid、显式像素图标尺阶与管理面板后，全工作区 `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings` 零警告、`cargo build --workspace --locked` 与 `cargo test --workspace --locked` **96/96 通过**（含全量 57 枚 SVG、路径覆盖与图标尺阶不变量测试及 `weftleaf-markdown` 19/19 单测）；此前分分支已完成 Windows 11 `PrintWindow` 截图核验，合入后统一窗口视觉与 100%/150%/200% 多档 DPI 交互待人工真机复核（见 [icon-sizing-verification.md](verification/icon-sizing-verification.md)） |
| 左侧栏文件树改版（图标工具栏：新建笔记/新建文件夹（daemon 无建目录接口，按钮禁用并标注暂未支持）/排序四档/定位当前笔记/全部折叠/标签视图；侧栏搜索框经 daemon `quick_open` 全库按名筛选；可折叠懒加载树 + 缩进引导线；vault 名与刷新移至底部） | 已实现待验证 | `cargo check/clippy -D warnings/test --locked` 通过，新增排序/祖先路径/树状态单测；额外 Lucide 图标经 `icon_assets!` 按需嵌入；浅色主题 PrintWindow 截图确认工具栏、搜索框、折叠树与缩进引导线、选中态及 `--file` 启动自动展开定位；DPI 多档缩放、深色主题与点击交互未真机复核 |
| 原生图片查看器与常见非 Markdown 文件只读预览（PNG/JPEG/GIF/WebP/BMP/SVG/ICO/TIFF、CSV/TSV 表格、JSON 格式化/TOML 校验、代码/纯文本/UTF-16 只读预览、ZIP 归档目录列表、PDF/办公文档/音视频/二进制元信息卡与安全系统打开/资源管理器定位） | 已实现待验证 | 全工作区 58/58 测试、clippy `-D warnings`、`--locked` 检查与依赖隔离验证通过；Windows 11 真机 Per-Monitor DPI 窗口截图（1543×1022）已核验 PNG/SVG/CSV/JSON/PDF 渲染并干净关闭；键鼠缩放交互与多档 DPI 体验待人工真机复核 |
| 关系图谱（基于派生索引的原生 GPUI 力导向图谱、全幅无顶栏画布与右侧悬浮设置按钮/可折叠编辑面板：筛选搜索/标签/附件/仅显示已创建笔记/孤立文件、颜色组查询与 10 色选色器、外观箭头/文本透明度/节点大小/连线粗细/适配画布/播放动画、向心力/排斥力/吸引力/连线长度实时力度调节并持久化至 `config.toml`；节点拖拽物理联动、悬停紫亮邻接与无关节点淡化、滚轮缩放/画布平移、单击打开对应笔记/标签搜索/附件预览/未创建链接一键新建、`Ctrl+G` / 命令面板 / 前进后退导航历史 / `--mode graph`） | 已实现待验证 | 全仓 `--locked` 自动化测试（含配置边界/往返、存储图谱解析与标签/附件/方向元数据、力导向与筛选/查询状态机单测）及 `clippy --workspace --all-targets --locked -- -D warnings` 零警告通过；本轮改版后的 Windows 真机交互（悬浮面板控件手感、滑块实时力度调节与多档 DPI 视觉复核）及 `weftleaf-daemon` 跨进程集成测试重跑待关闭现有运行中的 `weftleaf.exe`/`weftleafd.exe` 后实机验证（见 [graph-verification.md](verification/graph-verification.md)） |
| 三栏布局改版（最左功能列：新建笔记/快速打开/关系图谱/命令面板，底部打开笔记目录与主题；侧栏上方页签：侧栏开关/文件/全库搜索/标签；侧栏工具栏与搜索框；主编辑区顶部移除居中搜索栏，仅保留前进后退与右侧视图切换/大纲/保存，改由快捷键 `Ctrl+P` / `Ctrl+K` 呼出快速打开搜索框、`Ctrl+Shift+F` 呼出全库搜索框；根节点挂载 `FocusHandle` 并提供 `↑`/`↓`/`Enter`/`Esc` 及重复按键收起） | 已实现待验证 | `cargo fmt -p weftleaf-desktop -- --check`、`cargo clippy -p weftleaf-desktop --all-targets --locked -- -D warnings` 零警告与 `cargo test -p weftleaf-desktop --locked`（29/29）通过；真机窗口视觉布局、快捷键在不同视图下的实际交互手感、IME 组合态与多档 DPI 尚未在实机执行（见 [search-shortcut-verification.md](verification/search-shortcut-verification.md)） |
| 弹出式管理面板与软件设置（左侧边栏最下方齿轮入口、`Ctrl+,`、命令面板与 `--settings`；6 组设置：外观与界面、编辑器、阅读与预览、文件与保存、索引与后台、快捷键与关于；新增 2 枚 Line-Duotone SVG 图标 `settings.svg` / `keyboard.svg`；配置经 `weftleafd` IPC 校验持久化至 `config.toml`，后台空闲退出时长实时同步生效，编辑防抖自动保存严格门控 IME 组合态/只读/外部冲突，支持实时诊断展示与一键恢复默认偏好） | 已实现待验证 | 全仓 84/84 项 `--locked` 测试（含新增配置边界收敛/重置单测、TOML 全键零未知键往返测试、桌面设置单测与跨进程 IPC 配置同步与空闲超时热更新测试）、`cargo fmt --all -- --check`、`clippy -D warnings` 及 `weftleaf-cli` 依赖边界校验全部通过；Windows 11 浅/深色 `PrintWindow` 实机截图（`1543×1022`）已核验左侧栏底部齿轮入口选中态与弹出式管理面板布局、控件对齐与中文字体；真实键鼠切换分类/控件交互与 100%–200% 多档 DPI 缩放待人工真机复核（见 [settings-panel-verification.md](verification/settings-panel-verification.md)） |
| 界面统一美化与主题切换图标（共享圆角尺阶 `radius::{XS,SM,MD,LG,XL}` 覆盖桌面端与 `weftleaf-markdown`；`canvas/surface` 浮白卡片层级与分层柔和阴影 `ui::elevation`；`ui::Segmented` 弹簧滑块分段控件（支持文字与带提示的图标分段）、`ui::HoverFill` 悬停淡入淡出、`ui::SpringHighlight` 导航滑动选中、浮层与分类切换入场动画；左下角主题按钮新增 `sun-moon.svg`，顶栏视图切换改为图标分段（新增 `pen-line.svg`，图标库共 59 枚：笔=源码 / 书页=分栏 / 眼睛=预览）并移除顶栏手动保存按钮，保留异常状态徽标与 `Ctrl+S`） | 已实现待验证 | `cargo fmt -p weftleaf-desktop -- --check`、`cargo clippy -p weftleaf-desktop --all-targets --locked -- -D warnings` 零警告、`cargo test -p weftleaf-desktop --locked` 27/27 通过（含 59 枚 SVG 校验与 `ViewMode::icon` 单测）；Windows 11 实机视觉复核、滑块动画手感与多档 DPI 交互待人工真机复核（见 [ui-polish-verification.md](verification/ui-polish-verification.md)） |
| 后台 IPC 能力协商与旧版 `weftleafd` 兼容保护（统一 `DAEMON_CAPABILITIES` 常量、`ServiceRequest::required_capability` 握手前校验、一次自动重连恢复、桌面端旧后台横幅与状态栏提示、长错误横幅自动换行不挤压按钮） | 已验证 | 全仓 68/68 测试（新增协议能力与桌面校验单测及跨进程握手能力断言）、`clippy -D warnings`、`--locked` 检查通过；重编译最新 `weftleafd.exe` 后实机验证 `--mode graph` 与 `--file assets/weftleaf-mark.png` 均零协议错误正常启动与退出（见 [graph-verification.md](verification/graph-verification.md)） |
| 可复现 V1（2,000 篇）/ V2（10,000 篇）数据集基准与多进程资源实测 | 已验证 | 固定 seed `20261203`，见 [scripts/bench-s2.ps1](../scripts/bench-s2.ps1)、[s2-benchmark.json](verification/s2-benchmark.json) 与 [s2-verification.md](verification/s2-verification.md) |
| 预览图片显示改版与远程图片按需加载（无卡片内联图片：等比缩放、560 px 高度上限、圆角描边与悬停强调色、弱化说明文字；统一的紧凑状态卡片；设置项「自动加载远程图片」默认关闭；右键可单独加载远程图片、切换自动加载、在浏览器打开、复制地址，本地图片可查看大图、重新加载、复制路径；系统 WinHTTP、仅 http/https、不发送 Cookie 与 Referer、2 个工作线程加 24 个队列位、单图 10 MiB、魔数识别与像素尺寸上限；本地和远程共用 16 MiB LRU 缓存，淘汰后不自动重新加载，异步结果带 token 防止过期写入） | 已实现待验证 | `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings` 零警告与 `cargo test --workspace` 全部通过（含新增 URL 校验、格式识别、缓存 token/淘汰/LRU、远程目标收集等单测）；手动联网测试已经 WinHTTP 拉取真实 SVG；执行环境枚举不到可见窗口，窗口视觉、右键菜单交互、多档 DPI 与代理环境**未真机验证**（见 [preview-image-verification.md](verification/preview-image-verification.md)） |
| 预览界面点击就地源码编辑与数学公式实时预览（`weftleaf-markdown` 为 Frontmatter、全部 11 类顶层块与脚注记录精确 UTF-8 字节区间 `SourceSpan`，支持全块单击激活与行内 `$...$` 公式点击定位；`weftleaf-desktop` 通过自适应高度 `Textarea` 就地展开原文并按字节区间外科手术式同步回主 `EditorAdapter`，保留原生撤销栈、实时保存与 IME 组合态门控，按 `Esc` 或点击其他块/空白处恢复渲染；块级 `$$...$$`/```` ```math ```` 与光标所在的 `$...$` 行内公式同时展示源码与实时 `MathView` 渲染块） | 已实现待验证 | `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings` 零警告、`cargo build --workspace --locked` 与 `cargo test --workspace --locked` **134/134 通过**（新增 BOM/CRLF 全块 `SourceSpan`、行内/块级公式实时提取与字节区间同步单测），`weftleaf-markdown`/`weftleaf-cli` 依赖边界保持洁净，`weftleaf.exe --mode preview` 实机冒烟启动与退出正常；真实键鼠点击切换、公式实时排版手感、中文 IME 组合交互及 100%–200% DPI 缩放待人工真机复核（见 [preview-inline-edit-verification.md](verification/preview-inline-edit-verification.md)） |
| 软件应用图标重设计（全新「素纸靛青 · 折笺织叶」雕塑感图标：连续曲率超椭圆深靛蓝底座配 subtle 内高光描边，居中折纸宣纸叶片与香槟金/天青交织丝纬；生成 `assets/weftleaf-512.png` 母版、`assets/weftleaf-256.png` 高 DPI 应用内 Logo 与 README 徽标、9 帧 `16–256 px` PNG-in-ICO `assets/weftleaf.ico`（16–32 px 小尺寸收紧留白并轻度锐化），同步更新 `fixtures/demo-vault/assets/weftleaf-mark.png` 并清理旧版单色汉字 SVG） | 已实现待验证 | 浅/深色背景 `16–128 px` 实渲染拼图逐尺寸核验零白边与小尺寸轮廓清晰度；`cargo build -p weftleaf-desktop --locked` 零 `cargo:warning` 成功将新 `weftleaf.ico` 经 `build.rs` 写入 `weftleaf.exe` 资源 ID 1，`cargo test -p weftleaf-desktop --locked` **42/42 通过**（1 项需联网测试 ignored）；Windows 11 任务栏、资源管理器及 100%/150%/200% 多档 DPI 标题栏实机视觉复核待人工确认（见 [app-icon-redesign-verification.md](verification/app-icon-redesign-verification.md)） |
| 右侧大纲预览栏与点击跳转（右侧边栏改版为专注文档标题的大纲预览树，顶部提供筛选标题/定位当前标题/全部折叠展开工具栏，支持任意层级嵌套折叠、纵向缩进引导线与当前章节高亮，反链计数移至状态栏；`weftleaf-markdown` 新增 `MarkdownScrollController` 在 prepaint 阶段追踪标题与顶层块坐标，预览模式点击大纲不再强制切分栏，预览/分栏/源码三模式均精确跳转至对应位置） | 已实现待验证 | `cargo test -p weftleaf-markdown --locked`（32/32，含 3 项滚动定位与激活标题单测）、`cargo test -p weftleaf-desktop --locked`（47/47，含 5 项大纲建树/跳级/筛选/折叠/行号定位单测）、`cargo clippy -p weftleaf-markdown -p weftleaf-desktop --all-targets --locked -- -D warnings` 零警告与 `cargo build -p weftleaf-desktop --locked` 通过，依赖边界与修改文件 `rustfmt --check` 洁净；Windows 真机视觉、点击跳转手感、IME 筛选与多档 DPI 缩放待人工真机复核（见 [outline-sidebar-verification.md](verification/outline-sidebar-verification.md)） |

## 后续阶段（本轮边界之外）

| 阶段 | 状态 | 说明 |
| --- | --- | --- |
| S3：项目绑定、确定性规则选择、AI 项目记忆工作流、本地版本文档包 | 未开始 | S2 验收后启动 |
| S4：官方 `rmcp` MCP stdio 桥与五个公开工具 | 未开始 | S3 验收后启动 |
| S5：日常质量打磨、多标签页、完整性能基准（V1–V4）与便携发布验证 | 未开始 | S4 验收后启动 |
| S6：按需扩展（Live Preview / 数学 / Mermaid / 语义检索 / 图谱 / 同步） | 暂缓 | 需独立需求与 ADR 评估 |
