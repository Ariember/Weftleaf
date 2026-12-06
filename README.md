<div align="center">

<img src="crates/weftleaf-desktop/assets/weftleaf-256.png" alt="Weftleaf · 笺织" width="96" height="96" />

# Weftleaf · 笺织

**Windows 优先的本地 Markdown 笔记与 AI 上下文工作台**

纯 Rust + GPUI Kit 原生绘制 · 零 WebView · 本地 `.md` 原文优先 · 单实例后台服务

[![Platform](https://img.shields.io/badge/Platform-Windows%2011%20x64-5e6ef0?style=flat-square)](docs/verification/s2-verification.md)
[![Rust](https://img.shields.io/badge/Rust-1.100.1%20%7C%20Edition%202024-e4633c?style=flat-square)](rust-toolchain.toml)
[![UI](https://img.shields.io/badge/UI-GPUI%20Kit%200.12.0%20%C2%B7%20Zero%20WebView-3038a8?style=flat-square)](docs/DEPENDENCY_BASELINE.md)
[![Progress](https://img.shields.io/badge/Stage-S0%E2%80%93S4-2e8b57?style=flat-square)](docs/IMPLEMENTATION_STATUS.md)
[![License](https://img.shields.io/badge/License-MIT%20OR%20Apache--2.0-6b7280?style=flat-square)](Cargo.toml)

<p>
  <a href="#界面预览">界面预览</a> ·
  <a href="#核心特性">核心特性</a> ·
  <a href="#实测性能基线">实测性能</a> ·
  <a href="#架构一览">架构一览</a> ·
  <a href="#快速开始">快速开始</a> ·
  <a href="#常用快捷键">快捷键</a> ·
  <a href="#开发进度与路线图">路线图</a> ·
  <a href="#工程文档索引">工程文档</a>
</p>

<br />

<img src="docs/images/workspace-split-light.png" alt="Weftleaf · 笺织 主工作台分栏预览（Windows 11 实机截图）" width="100%" />
<sub>Windows 11 实机截图 · 三栏工作台（文件树 · Markdown 源码编辑 · 原生 GPUI 实时只读预览 · 右侧大纲与反链面板）</sub>

</div>

---

**Weftleaf（笺织）** 以本地 `.md` 文件为唯一编辑事实，旨在提供**输入可靠、界面精致、资源克制**的原生知识库与 AI 上下文基础工作台。桌面端采用 **Rust + GPUI Kit（默认 `gpui-pre` / DirectX 11）** 原生渲染，无需内嵌浏览器；所有文件写入、持久状态、派生索引与文件监视均由**单实例后台服务（`weftleafd`）经 Windows Named Pipe IPC** 统一协调。

> [!NOTE]
> 当前版本已完成 **S0–S4 的核心功能**，包括本地 Markdown 编辑与检索、项目记忆治理和 MCP stdio 桥接，详细状态与人工真机复核项见 [实施状态追踪](docs/IMPLEMENTATION_STATUS.md)，完整产品与架构规格见 [docs/WEFTLEAF_SPEC.md](docs/WEFTLEAF_SPEC.md)。

---

## 界面预览

> 以下均为 Windows 11 真机运行 Release 版 `weftleaf.exe` 截取的原始窗口画面（DirectX 11 原生渲染，零 WebView）。

<table>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/images/preview-mermaid-light.png" alt="原生 Mermaid 图表渲染" width="100%" />
      <br />
      <strong>原生 Mermaid 图表渲染</strong><br />
      <sub>纯 Rust 原生绘制流程图与 8 类图表，支持单块 / 整篇「图表 · 源码」切换与自适应缩放</sub>
    </td>
    <td width="50%" valign="top">
      <img src="docs/images/preview-math-dark.png" alt="暗色模式与原生 LaTeX 数学排版" width="100%" />
      <br />
      <strong>暗色主题与原生 LaTeX 数学排版</strong><br />
      <sub>暗炭阅读主题、YAML 笔记属性、Callout 卡片与纯 Rust GPUI TeX 盒子数学排版引擎</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/images/graph-light.png" alt="原生力导向关系图谱" width="100%" />
      <br />
      <strong>原生力导向关系图谱</strong><br />
      <sub>基于派生索引的真实文档关联网络，支持筛选、颜色组与实时物理力度调节</sub>
    </td>
    <td width="50%" valign="top">
      <img src="docs/images/settings-light.png" alt="弹出式管理面板与视觉主题卡" width="100%" />
      <br />
      <strong>弹出式管理面板与主题设置</strong><br />
      <sub>6 组分类设置中心、视觉主题预览卡片、实时后台状态与 <code>config.toml</code> 热同步</sub>
    </td>
  </tr>
</table>

---

## 核心特性

### 1. 原文优先与可靠写入闭环（S1）

- **原文无损保留**：无修改零字节写入；完整保留 UTF-8 BOM、LF / CRLF、YAML frontmatter 与未知扩展语法；混合换行默认只读保护并提供显式转换按钮，绝不静默改写。
- **实时自动保存与会话撤销栈**：编辑停顿、切页、失焦与关闭窗口时自动串行落盘，**严格门控中文 IME 组合态**（拼音/输入法组合期间绝不落盘半成品）；跨文件保留有上限的会话内撤销/重做栈，保存与切页不清空回退历史。
- **统一安全写入路径**：BLAKE3 `SourceRevision` 乐观并发校验 + `state.sqlite` `operation_journal` + 同目录临时文件 `sync_all` + Windows `ReplaceFileW` 安全替换 + 提交窗口并发冲突检测（`CommittedWithConflict`）与恢复副本留存。
- **路径与边界安全**：服务端强制校验路径边界，拒绝 `..`、盘符、UNC、ADS、保留设备名与越界 Windows NTFS junction。

### 2. 纯 Rust 原生渲染：Markdown、LaTeX、Mermaid 与多格式预览

- **独立可迁移渲染组件库（`weftleaf-markdown`）**：零 WebView、零 Weftleaf 领域耦合，内置纸感浅色 / 暗炭深色双主题、YAML「笔记属性」面板、9 类 Obsidian / GFM Callout、CJK 避头尾基线对齐内联流与 20+ 语言语法高亮代码卡片。
- **原生 LaTeX 数学排版**：纯 Rust GPUI TeX 盒子引擎，支持行内/块级公式、分式、矩阵、`aligned` / `cases`、根式、上下限、`\boxed` 及公式内中文。
- **原生 Mermaid 图表渲染**：纯 Rust 支持 **Flowchart、Sequence、State、Class、ER、Pie、Mindmap、Gantt** 8 类图表与语法高亮；支持单块 / 整篇「图表 · 源码」切换、自适应 / 手动缩放、一键复制，以及独立 `.mmd` / `.mermaid` 文件预览。
- **常见非 Markdown 文件只读预览**：原生图片查看器（PNG / JPEG / GIF / WebP / BMP / SVG / ICO / TIFF）、CSV / TSV 表格、JSON / TOML 校验预览、代码与纯文本、ZIP 归档目录列表及 PDF / 办公文档 / 音视频元信息卡。
- **安全预览**：无属性的常用 HTML 排版标签由 GPUI 绘制，其余标签显示源码。HTML 不执行脚本或加载资源。Markdown 远程图片默认按需加载，本地图片经 `weftleafd` 授权读取并受 16 MiB 缓存上限约束。

### 3. 双库隔离检索、双链与关系图谱（S2）

- **持久状态与派生索引严格分离**：持久状态库 `profile/state.sqlite`（`synchronous = FULL`）与派生索引库 `profile/index.sqlite`（SQLite FTS5，1 写 / 2 只读连接池）物理隔离；删除或重建派生索引绝不丢失持久状态与恢复记录。
- **无词典中文与代码符号检索**：支持中文单字/双字短词、`snake_case` / `camelCase` / `PascalCase`、`C++` 等代码符号；查询自动转义阻断 FTS5 注入，提供原文 UTF-8 位置高亮与 BLAKE3 绑定分页 cursor（防跨库越权与过期复用）。
- **增量扫描与实时收敛**：基于 `notify 9.0.0` 防抖去重与目录级协调修复，外部新建、修改、重命名、删除后检索与反链自动收敛；后台 2 并发有界调度不阻塞交互读写。
- **双链消歧、反链与过期定位**：支持 `[[wikilink]]`、`[[note#heading|alias]]`、`![[attachment]]` 与相对内链；同名多候选显式弹窗选择（绝不随机猜测），缺失目标支持一键新建；点击旧检索/反链结果先核对磁盘 BLAKE3 revision，过期时给出重定位提示。
- **原生力导向关系图谱**：全幅无顶栏交互画布 + 右侧悬浮调节面板，支持搜索 / 标签 / 附件 / 孤立节点筛选、10 色颜色组、向心力/排斥力/吸引力/连线长度实时调节（持久化至 `config.toml`）与悬停邻接高亮。

### 4. 精简三栏工作台与设置体系

- **原创矢量图标系统**：自主设计全套 59 枚「笺织 Line-Duotone」SVG 图标 + 多尺寸应用图标，配合共享圆角、浮白卡片层级与弹簧分段视图切换控件。
- **高效导航与设置中心**：三栏布局、可折叠懒加载文件树与缩进引导线、右侧大纲 / 反链 / 出链面板、居中浮层快速打开 / 全库搜索 / 命令面板，以及 6 组弹出式设置中心（`Ctrl+,`），支持浅色 / 深色 / 跟随系统主题与后台空闲退出时长热更新。

---

## 实测性能基线

> 以下均为固定随机种子与脚本复现的 Release 实测数据，遵循多进程合计 + GPU 显存分列口径；完整原始数据与复现细节见 [S2 验证报告](docs/verification/s2-verification.md) 与 [s2-benchmark.json](docs/verification/s2-benchmark.json)。

| 指标 | 实测结果 | 规格目标 | 测量口径 |
| :--- | :--- | :--- | :--- |
| **首次启动至可见窗口** | **`471 ms`** | ≤ 1.2 s | 已索引 V1（2,000 篇），启动 `weftleaf.exe` 并自动拉起 `weftleafd.exe` |
| **双进程稳态 CPU 内存** | **`86.82 MiB`** | ≤ 150 MiB | Private Bytes：`weftleaf.exe` `77.59 MiB` + `weftleafd.exe` `9.23 MiB` |
| **桌面端 GPU 显存** | **`37.67 MiB`** | 单独报告 | Dedicated `37.67 MiB` / Shared `2.56 MiB`（不并入 CPU 内存） |
| **仅后台常驻内存** | **`9.25 MiB`** | ≤ 40 MiB | 关闭 GUI 后仅保留 `weftleafd.exe`（Private Bytes，含 2,000 篇库与 watcher） |
| **V2 万篇库热 IPC 检索** | **P50 `27.46 ms` / P95 `86.87 ms`** | P95 ≤ 100 ms | V2（10,000 篇 / `78.69 MiB`），8 类中英文/代码/标签查询 × 20 轮 |
| **Release 二进制体积** | **`29.18` / `7.57` / `3.01 MiB`** | — | `weftleaf.exe` / `weftleafd.exe` / `weftleaf-cli.exe` |

<sub>测试环境：Windows 11 Pro `10.0.26200` · Intel Core i9-14900HX · 31.6 GiB RAM · RTX 4080 Laptop GPU · Rust `1.100.1` (`x86_64-pc-windows-msvc`) · 固定 seed `20261203`。</sub>

---

## 架构一览

```mermaid
flowchart TB
  GUI["weftleaf.exe (GPUI Kit 桌面工作台)"] --> MD["weftleaf-markdown (独立 Markdown / LaTeX / Mermaid / 代码高亮套件)"]
  GUI --> IPC["weftleaf-protocol (Windows Named Pipe IPC · SDDL 访问控制)"]
  CLI["weftleaf-cli.exe (轻量 CLI · 零 GPUI / SQLite 依赖)"] --> IPC
  IPC --> DAEMON["weftleafd.exe (单实例 OS Mutex · 有界调度 · 60s 空闲退出)"]
  DAEMON --> STORAGE["weftleaf-storage (统一安全写入 · 路径校验 · 增量索引)"]
  STORAGE --> VAULT["用户 Vault (.md 原文 / 本地附件 / .weftleaf/recovery)"]
  STORAGE --> STATE["profile/state.sqlite (持久应用状态 · WAL + FULL)"]
  STORAGE --> INDEX["profile/index.sqlite (可重建派生索引 · FTS5 + 1写2读)"]
  STORAGE --> WATCHER["notify 9.0.0 文件监视器 (防抖协调)"]
  STORAGE --> CFG["profile/config.toml (用户配置)"]
```

### Workspace Crate 边界

| Crate | 产物 | 核心职责 | 架构边界约束 |
| :--- | :--- | :--- | :--- |
| [`weftleaf-core`](crates/weftleaf-core) | `lib` | 领域模型、BLAKE3 `SourceRevision`、编码/换行、无词典 CJK/符号分词、存储/索引 Port | 零 GPUI / SQLite / IPC / MCP 依赖 |
| [`weftleaf-storage`](crates/weftleaf-storage) | `lib` | `state.sqlite`、`index.sqlite`（FTS5/双链/反链/图谱）、`ReplaceFileW` 安全写入、路径防护、`notify` watcher | 实现 `core` Port，严格隔离双库 |
| [`weftleaf-protocol`](crates/weftleaf-protocol) | `lib` | 长度前缀 JSON 帧、能力协商、Win32 Named Pipe / SDDL、`ensure_daemon` 与异步客户端 | 跨进程契约，无 UI / 解析器依赖 |
| [`weftleaf-daemon`](crates/weftleaf-daemon) | `weftleafd.exe` | 单实例后台服务、有界 Tokio 运行时（2 并发索引上限）、优先级调度与空闲自动退出 | 唯一持有业务数据库与写入权限 |
| [`weftleaf-cli`](crates/weftleaf-cli) | `weftleaf-cli.exe` | `status` / `diagnostics` / `vaults` / `index` / `search` 命令行入口 | 零 GPUI / SQLite / `pulldown-cmark` / `notify` |
| [`weftleaf-markdown`](crates/weftleaf-markdown) | `lib` | 独立可迁移原生 GPUI Markdown、LaTeX、Mermaid 与 20+ 语言语法高亮组件库 | 仅依赖 `gpui-kit` + `pulldown-cmark` |
| [`weftleaf-desktop`](crates/weftleaf-desktop) | `weftleaf.exe` | GPUI Kit 三栏桌面端、编辑器适配、多格式预览、关系图谱、浮层搜索与设置中心 | 所有数据读写均经 IPC 委托 `weftleafd` |

---

## 快速开始

### 环境要求（Windows x64 MSVC）

- **操作系统**：Windows 11 x64（已验证环境；Windows 10 待另行验证）
- **Rust 工具链**：已通过 [rust-toolchain.toml](rust-toolchain.toml) 固定为 `1.100.1-x86_64-pc-windows-msvc`
- **构建依赖**：Visual Studio 2022 C++ 桌面开发组件、Windows SDK 与 CMake

### 构建与体验公开示例库

请先构建完整 workspace，确保 `weftleaf.exe`、`weftleafd.exe` 与 `weftleaf-cli.exe` 在相邻目录一同生成：

```powershell
cargo build --workspace --locked

$WeftleafDevProfile = Join-Path $env:LOCALAPPDATA "weftleaf-dev\profile"
$WeftleafDemoVault  = Join-Path (Get-Location) "fixtures\demo-vault"

# 1. 查询后台状态与诊断信息（若后台未启动将自动拉起）
.\target\debug\weftleaf-cli.exe --profile-dir "$WeftleafDevProfile" status --json
.\target\debug\weftleaf-cli.exe --profile-dir "$WeftleafDevProfile" diagnostics --json

# 2. 仅重建指定笔记库的派生索引（支持 Vault UUID 或目录路径）并执行检索
.\target\debug\weftleaf-cli.exe --profile-dir "$WeftleafDevProfile" index rebuild --vault "$WeftleafDemoVault" --json
.\target\debug\weftleaf-cli.exe --profile-dir "$WeftleafDevProfile" search --vault "$WeftleafDemoVault" "索引" --json

# 3. 启动桌面端并打开示例库（支持 --file / --mode / --theme / --inspector / --mermaid-mode / --settings）
.\target\debug\weftleaf.exe --profile-dir "$WeftleafDevProfile" --vault "$WeftleafDemoVault" --file "S2-本地知识库演示.md" --mode split
```

> [!TIP]
> 也可以直接体验独立渲染组件库示例（含 LaTeX、Mermaid、Callout 与多语言代码高亮）：
> ```powershell
> cargo run -p weftleaf-markdown --example showcase --locked
> ```
> 在示例命令末尾加上 `-- --sample 6` 可直接打开「扩展 / HTML」，查看上下标、键帽、高亮和脚本源码。桌面端的「S2-本地知识库演示」也可按 `Ctrl+Shift+V` 分栏对照。
> 或以关系图谱视图直接启动示例库：`--mode graph`。

<details>
<summary><strong>UI 开发自动编译重载（<code>cargo watch</code>）</strong></summary>

使用 `cargo-watch` 监听桌面端源码改动并自动重编译重启前端（`weftleafd` 独立常驻后台，重连耗时 < 0.5 秒；配合 `--file` / `--mode` / `--theme` / `--inspector` 可直接恢复到指定笔记和视图模式）：

```powershell
# 首次安装 cargo-watch，并预编译一次 debug 后台服务
cargo install cargo-watch --locked
cargo build -p weftleaf-daemon --locked

# 若修改或拉取了 core/storage/protocol/daemon 代码，请先结束旧的 weftleafd.exe 并重新构建 daemon：
# Stop-Process -Name weftleafd -ErrorAction SilentlyContinue; cargo build -p weftleaf-daemon --locked

# 监听桌面端源码，保存 .rs 后自动增量重编译并重启窗口（默认打开 S2 演示文档分栏模式）
cargo watch -w crates/weftleaf-desktop/src -x "run -p weftleaf-desktop --locked -- --profile-dir $env:LOCALAPPDATA\weftleaf-dev\ui-dev --vault fixtures\demo-vault --file S2-本地知识库演示.md --mode split --inspector"
```

</details>

<details>
<summary><strong>全量校验、测试与可复现基准脚本</strong></summary>

每次推送分支或标签，GitHub Actions 都会在 Windows x64 上运行格式检查、Clippy、工作区测试与 Inno Setup 安装脚本编译校验。推送任意标签后，检查通过才会构建 Release 并将 Windows 安装包 `Weftleaf-windows-x64-setup.exe` 附到同名 GitHub Release（默认安装至当前用户目录免 UAC，可选全机安装、创建桌面快捷方式与将 `weftleaf-cli` 加入 `PATH`，卸载时不删除用户笔记库与配置）。本地已安装 Inno Setup 6 时也可运行 `.\scripts\build-installer.ps1` 构建安装包。

```powershell
# 代码格式、静态检查、全量测试与 Release 构建
cargo fmt --all -- --check
cargo check --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --workspace --release --locked

# S0+S1 轻量基线（fixtures/demo-vault）
.\scripts\measure-baseline.ps1

# S2 固定 seed V1 (2,000 篇) / V2 (10,000 篇) 索引、检索 P50/P95 与多进程资源实测
.\scripts\bench-s2.ps1 -OutJson docs\verification\s2-benchmark.json
```

</details>

---

## 常用快捷键

| 快捷键 | 功能 | 快捷键 | 功能 |
| :--- | :--- | :--- | :--- |
| <kbd>Ctrl</kbd>+<kbd>P</kbd> / <kbd>Ctrl</kbd>+<kbd>K</kbd> | 快速打开笔记 | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>V</kbd> | 切换源码 / 分栏 / 预览视图 |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>F</kbd> | 全库检索 | <kbd>Ctrl</kbd>+<kbd>B</kbd> | 展开 / 折叠左侧栏 |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>P</kbd> | 打开命令面板 | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd> | 展开 / 折叠右侧大纲与反链面板 |
| <kbd>Ctrl</kbd>+<kbd>N</kbd> | 新建笔记 | <kbd>Ctrl</kbd>+<kbd>G</kbd> | 打开 / 关闭关系图谱 |
| <kbd>Ctrl</kbd>+<kbd>O</kbd> | 打开本地笔记目录 | <kbd>Ctrl</kbd>+<kbd>,</kbd> | 打开管理面板与设置 |
| <kbd>Ctrl</kbd>+<kbd>S</kbd> / <kbd>Ctrl</kbd>+<kbd>F</kbd> | 立即保存 / 页内查找 | <kbd>Alt</kbd>+<kbd>←</kbd> / <kbd>Alt</kbd>+<kbd>→</kbd> | 导航历史后退 / 前进 |

---

## 开发进度与路线图

> 严格遵守功能边界诚实原则：未实现阶段不提供假数据或伪装入口。

| 阶段 | 目标内容 | 当前状态 |
| :--- | :--- | :--- |
| **S0** | 技术基线、GPUI 最小窗口、单实例 `weftleafd` + Named Pipe IPC、CLI 依赖隔离 | 🟢 已完成（中文 IME / 多档 DPI / 读屏待人工真机复核） |
| **S1** | 原文无损编辑闭环、实时自动保存、BLAKE3 + `ReplaceFileW` 安全写入、路径与 junction 防护 | 🟢 已完成（IME 防抖与实时保存手感待人工真机复核） |
| **S2** | 独立 FTS5 派生索引、无词典中文/代码检索、原生 Markdown/LaTeX/Mermaid 预览、双链/反链、关系图谱、设置中心 | 🟢 已完成（部分前端交互与多档 DPI 视觉待人工真机复核） |
| **S3** | 项目绑定、确定性开发规则选择和 AI 项目记忆工作流 | 🟢 已实现并通过跨进程验证 |
| **S4** | 官方 `rmcp` MCP stdio 桥与四个记忆工具 | 🟢 已验证 Codex 跨会话读写；其他客户端待实测 |
| **S4.5** | 本地版本化文档包（`docpack` / `search_docs`） | ⏸️ 暂缓，独立实施 |
| **S5** | 日常质量打磨、多宿主实测、V1–V4 完整基准与便携发布验证 | ⚪ 未开始 |
| **S6** | 按需扩展（Live Preview / 语义检索 / 同步等独立 ADR 评估） | ⏸️ 暂缓 |

---

## 工程文档索引

| 文档 | 说明 |
| :--- | :--- |
| [docs/WEFTLEAF_SPEC.md](docs/WEFTLEAF_SPEC.md) | 完整产品定位、安全模型、性能指标与分阶段规格 |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | 当前已落地的进程拓扑、Crate 边界与安全写入/索引数据流 |
| [docs/DEPENDENCY_BASELINE.md](docs/DEPENDENCY_BASELINE.md) | 锁定依赖、Feature 边界与 CLI/Core 隔离校验 |
| [docs/IMPLEMENTATION_STATUS.md](docs/IMPLEMENTATION_STATUS.md) | 逐项交付状态与真机验收清单 |
| [docs/verification/](docs/verification/) | 验证报告集（[S0+S1](docs/verification/s0-s1-verification.md)、[S2](docs/verification/s2-verification.md)、[LaTeX/高亮](docs/verification/markdown-latex-highlight-verification.md)、[Mermaid](docs/verification/mermaid-rendering-verification.md)、[关系图谱](docs/verification/graph-verification.md)、[设置面板](docs/verification/settings-panel-verification.md)、[实时保存](docs/verification/realtime-save-verification.md)） |
| [docs/adr/](docs/adr/) | 架构决策记录（ADR-001 至 ADR-009） |

---

## 开源协议

本项目采用 [MIT](Cargo.toml) 或 [Apache-2.0](Cargo.toml) 双重许可（详见 [Cargo.toml](Cargo.toml) 中的 `workspace.package.license` 字段）。
