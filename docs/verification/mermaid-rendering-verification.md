# Weftleaf 原生 GPUI Mermaid 图表渲染与图表/源码切换验证报告

## 本轮范围

按用户需求为预览界面新增原生 GPUI **Mermaid 图表渲染支持**，并实现**图表视图与代码源码视图的自由切换**：

- **纯 Rust 原生 GPUI 引擎，零 WebView、零新增第三方 crate**：所有 Mermaid 解析、布局与 GPU 矢量/四边形/文本绘制全部落地于独立组件库 `crates/weftleaf-markdown/src/mermaid/`，仅依赖既有锁定的 `gpui-kit = "=0.12.0"` 与 `pulldown-cmark = "0.13.6"`，`Cargo.lock` 零依赖变动。
- **支持 8 类常用 Mermaid 图表与语法高亮**：
  1. **流程图（`flowchart` / `graph`）**：`LR`/`RL`/`TB`/`TD`/`BT` 方向、14 种节点形状（矩形、圆角、胶囊、子程序、数据库圆柱、圆形/双圆、菱形、六边形、不对称、平行四边形、梯形）、链式连线（如 `Editor --> Daemon --> IndexSQLite`）、`&` 多目标连线、实线/虚线/粗线/双向箭头、边标签胶囊、嵌套 `subgraph`、`classDef`/`class`/`style` 样式覆盖、`%%` 注释与 `%%{init}%%` 指令。
  2. **时序图（`sequenceDiagram`）**：`participant`、`actor`（矢量人像）、`autonumber`、8 种消息箭头、激活条（`activate`/`deactivate` 及 `+/-` 简写，箭头精确衔接激活条外边缘）、自调用回环、`Note left/right/over` 与 `loop`/`alt`/`else`/`opt`/`par`/`critical`/`break`/`rect` 控制块。
  3. **状态图（`stateDiagram` / `stateDiagram-v2`）**：`[*]` 起止状态圆点/双环、状态描述卡、组合状态、`<<choice>>`/`<<fork>>`/`<<join>>`、方向与状态转移回环。
  4. **类图（`classDiagram`）**：三栏 UML 类卡片（头部/字段/方法）、`<<interface>>` 等构造型标注、泛型 `~T~` 自动转为 `<T>` 与继承/实现/组合/聚合/关联/依赖箭头。
  5. **ER 图（`erDiagram`）**：实体属性表卡片与标准鸡爪基数标记（`||`、`o|`、`o{`|`|{`）及虚实关系线。
  6. **饼图（`pie` / `pie showData`）**：平滑扇区填充、无外圈黑边径向分割线、百分比标注与右侧色块图例。
  7. **思维导图（`mindmap`）**：缩进层级解析、≥4 分支自动左右均衡展开与平滑贝塞尔彩色枝线。
  8. **甘特图（`gantt`）**：分组阶段、日期/相对依赖（`after`）排程、状态色条（`done`/`active`/`crit`）与里程碑菱形。
  9. **Mermaid 语法高亮（`Language::Mermaid`）**：切换至「源码」视图或回退源码展示时提供完整词法高亮（关键字、节点类型、字符串、箭头运算符、`%%` 注释、十六进制色值与数字）。
- **多层级自由切换与交互保护**：
  - **单卡片自由切换**：每个 `MermaidBlockView` 卡片头部提供分段开关 **「图表 / 源码」**、自适应/手动缩放控件（默认 `适应` 自动缩放宽图避免左右裁切，支持 `50%`–`200%` 手动缩放与左起横向滚动）及一键 `复制` 按钮；所有头部按钮均阻断点击冒泡，不误触源码定位跳转。
  - **文档级整篇一键切换**：当桌面端处于「预览 / 分栏」模式且当前笔记包含 Mermaid 代码块时，笔记顶栏自动显示 `Mermaid [ 图表 | 源码 ]` 快捷开关（并同步接入 `Ctrl+Shift+P` 命令面板「切换 Mermaid 图表 / 源码显示」与启动参数 `--mermaid-mode diagram|source`）；整篇切换后各卡片仍可单独覆盖。
  - **独立 `.mmd` / `.mermaid` 文件只读预览**：`weftleaf-core` 识别 `.mmd`/`.mermaid` 为 `Mermaid` 代码文件，桌面端 `file_preview_view` 提供「图表 / 源码」分段切换。
  - **诚实回退与安全边界**：不反向修改 Markdown 原文；对空块、超规模输入（节点/连线数量上限保护）、语法错误或未支持图表类型（如 `quadrantChart`、`gitGraph` 等）明确显示中文提示横幅并自动展示高亮源码，绝不伪造渲染结果。

## 实际执行的命令及结果

| 命令 | 结果 | 摘要 |
| --- | --- | --- |
| `cargo fmt -p weftleaf-markdown` + `rustfmt --edition 2024`（全部桌面端与 core 改动文件） | 通过 | 代码格式完全符合仓库规范 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过 | 全工作区 7 个 crate、示例与测试目标零 warning / 零 error |
| `cargo test --workspace --release --locked` | 通过 | **89/89 全量通过**：`weftleaf-core` 22、`weftleaf-daemon` `s0_s1` 6 + `s2` 7、`weftleaf-desktop` 13、`weftleaf-markdown` 19（新增 11 项 Mermaid 解析/UTF-8 CJK/边界限制/高亮/AST 测试）、`weftleaf-protocol` 6、`weftleaf-storage` 16（注：执行期间用户原有 `target\debug\weftleaf.exe` 与 `weftleafd.exe` 保持运行未中断，因此全量跨进程测试在 Release profile 下完成验证） |
| `cargo build --workspace --release --locked` & `cargo build -p weftleaf-markdown --example showcase --locked` | 通过 | 全量 Release 二进制与独立 `showcase.exe` 零警告构建通过 |
| `cargo tree -p weftleaf-markdown --locked --depth 1` | 通过 | 仅 `gpui-kit v0.12.0` 与 `pulldown-cmark v0.13.6`，零 Weftleaf 内部依赖 |
| `cargo tree -p weftleaf-cli --locked --depth 1` | 通过 | 零 GPUI / SQLite / `pulldown-cmark` / `weftleaf-markdown` 依赖 |

## Windows 真机验证状态

| 验证项 | 状态 | 说明 |
| --- | --- | --- |
| Windows 11 独立展示应用 `showcase.exe` Per-Monitor DPI v2 `PrintWindow` 截图（`1368×1122`，共 3 轮迭代复核） | **已验证** | 逐像素复核浅色与深色主题下的：`Editor --> Daemon --> IndexSQLite` 链式流程图、含 `subgraph`/菱形/圆柱/胶囊与分离端口箭头的 TB 架构图、时序图（`actor` 人像/激活条边缘衔接/`alt`/`else` 防穿线标签/注释卡）、状态图（自适应缩放完整显示起止 `[*]`、动态边标签层间距与对称回环边距）、类图（`Option<Frontmatter>` 泛型渲染）、饼图（深色高对比度色板与无外圈黑边）、思维导图，以及切换至「源码」视图的 Mermaid 语法高亮卡片 |
| Windows 11 `target\release\weftleaf.exe` 桌面端集成 `PrintWindow` 截图（`1543×1022`，独立临时 profile 隔离运行） | **已验证** | 验证 `fixtures/demo-vault/S2-本地知识库演示.md` 浅色预览与深色分栏下笔记顶栏 `Mermaid [ 图表 \| 源码 ]` 开关、整体排版，以及 `docs/ARCHITECTURE.md` 顶部 9 节点架构流程图在真实桌面端预览面板内的渲染效果 |
| 滚屏以下图表（ER 图、甘特图、类图方法区、未支持图表回退卡）的逐像素真机截图 | **未验证** | 上述 4 类图表已通过解析单测与编译验证，但因展示页纵向超出一屏高度，本轮未单独滚屏截屏逐像素核验 |
| 真实鼠标点击单块/整篇「图表 / 源码」切换、手动缩放横向滚动、一键复制反馈与 100%–200% 多档 DPI 人工交互体验 | **未验证** | 自动化静态 `PrintWindow` 截图不替代真实键鼠点击交互与多档缩放人工复核，需在真机窗口操作确认 |
| 大型文档含多幅复杂 Mermaid 图表的滚动帧率与多进程 GPU/内存性能基准 | **未验证** | 本轮未执行专项性能采样，未宣称未测量的性能数字 |
