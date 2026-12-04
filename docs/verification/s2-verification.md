# Weftleaf S2 验证报告

## 本轮范围

仅实施并验证 [WEFTLEAF_SPEC.md](../WEFTLEAF_SPEC.md) 定义的 **S2（可用的本地笔记库）**，停在 S2 边界。S3–S6（项目绑定、确定性规则选择、AI 项目记忆提案、本地版本化文档包、官方 `rmcp` MCP stdio 桥、多标签页、Live Preview / Mermaid / 数学 / 语义检索）未提前实现，也未伪造占位返回。

## 已实现的真实行为

1. **独立派生索引库与双库隔离（ADR-004 / ADR-005）**：
   - `profile/index.sqlite`（`rusqlite 0.43.0` 内置 SQLite `3.54.1` + FTS5，`schema_version = 2`、`parser_version = 1`、`WAL`、`synchronous = NORMAL`、1 写入连接 + 2 只读连接，每连接 `PRAGMA cache_size = -4096` 即 4 MiB 上限）。
   - `fts_chunks` 虚拟表采用 `content='', contentless_delete=1, detail=column` 并绑定 `rowid = chunk_id` 与 BM25 字段权重 `bm25(0.0, 0.0, 8.0, 6.0, 4.0, 5.0, 1.0)`，实现单源 `O(chunks)` 精确删除与紧凑倒排存储；单库/多库自动切换 `vault_tok` 下推，标签过滤通过 `tag_tokens` 下推并保留关系表二次复核；查询使用 `WITH top_hits AS MATERIALIZED (...) CROSS JOIN` 防止 SQLite 3.54.1 优化器反转连接顺序，全量重建后执行 FTS5 `optimize`。
   - 与持久状态库 `profile/state.sqlite`（`synchronous = FULL`）严格隔离：物理删除、升级或重建 `index.sqlite` 绝不影响 `vaults`、`source_identity`、`operation_journal` 或 `recovery_records`。
2. **后台有界增量扫描与 `notify 9.0.0` watcher 协调器**：
   - `weftleafd` 有界 Tokio 运行时（2 worker / 6 blocking，其中后台索引并发信号量上限 2，为交互式打开/保存预留 4 个阻塞线程）。
   - 四级优先级调度：保存/新建后的单路径高优先级索引（`biased` 通道）> 交互式只读检索/快速打开/反链查询 > `notify 9.0.0` watcher 提示（220ms 去重防抖，遇到目录重命名或缓冲区溢出降级触发目录/库级协调扫描）> 后台全库扫描与重建（每批 64 篇解析、单事务批量同步 `state.sqlite` `source_identity`、合作式让出线程、每库取消令牌与单路径 generation 防旧任务覆盖新保存）。
   - 外部文件新建、修改、重命名、删除后，检索结果、大纲、标签与反链均自动收敛。
3. **无词典中文（单字 + 双字）与代码符号词法检索**：
   - 连续汉字同时索引单字（unigram）与相邻双字（bigram）；英文与代码保留完整标识符并切分 `snake_case`、`camelCase`、`PascalCase` 及常见运算符（`::`、`->`、`++`、`[[`、`![[` 等）。
   - 用户输入经同一分词规范化并逐词加双引号转义，彻底阻断 FTS5 运算符注入（`AND`/`OR`/`NOT`/`NEAR`/`*`/`-`/`^` 均按字面处理）；精确短语与 UTF-8 字节高亮位置在原始未预处理片段上二次复核。
   - 搜索分页 cursor 经 BLAKE3 绑定 `vault_id`、查询条件、标签过滤与 `index_generation`，跨库复用返回 `PermissionDenied`，索引推进后返回 `StaleRevision`。
4. **Markdown 源位置映射解析器、`[[wikilink]]` 与反链**：
   - `weftleaf-core` 在可选 `markdown-parser` feature 下集成 `pulldown-cmark 0.13.6`（`into_offset_iter()`），合并连续文本事件后解析 frontmatter、标题、标签、`[[note]]`/`[[note#heading|alias]]`/`![[embed]]` 与标准相对 Markdown 链接，所有分块、标题和链接保留精确 UTF-8 字节与 1-based 行号范围；超大代码块按行边界切分并标记 `truncated`。
   - 链接解析严格执行显式路径优先 -> 唯一文件名解析 -> 同名多候选返回 `Ambiguous`（显式候选列表，绝不随机猜测）-> 缺失目标返回 `Unresolved`（支持确认后创建）-> 越界相对路径返回 `Blocked`；支持标题锚点命中核对与全库反向链接计算。
   - `locate_source(expected_revision)` 在跳转前核对磁盘真实 BLAKE3 revision：磁盘修改后返回 `StaleRevision` + 最新 revision + 标题重定位行号；磁盘删除返回 `deleted = true`。
5. **GPUI 原生只读 Markdown 预览与桌面工作台交互**：
   - 桌面端复用 `weftleaf_core::markdown` 在 GPUI 中原生渲染只读预览（标题、段落、行内样式、引用、列表、任务项、表格、代码块、分隔线、内链点击、`PreviewCache` 上限 12 篇），零 WebView；远程图片默认不自动联网加载，原始 HTML 按原文等宽盒展示绝不执行；本地图片经 `weftleafd` `read_local_image` 校验路径后以 16 MiB `LocalImageCache` 渲染。
   - 编辑 / 分栏 / 预览模式切换；左侧栏文件树与标签列表切换（`Ctrl+B` 折叠，与 `EditorState` 无冲突）；右侧大纲 / 反链 / 出链检查面板（`Ctrl+Shift+O`）；快速打开（`Ctrl+P`）、全库搜索含原文高亮与分页（`Ctrl+Shift+F`）、命令面板（`Ctrl+Shift+P`）、历史后退/前进（`Alt+Left` / `Alt+Right`）、歧义链接选择弹窗、缺失链接创建确认弹窗与过期定位横幅。
6. **轻量命令行索引与检索接口**：
   - `weftleaf-cli` 新增 `vaults`、`index rebuild --vault <id|path>`、`index status`、`index scan` 与 `search`（支持 `--tag`、`--limit`、`--cursor`、`--json`），持续保持零 GPUI / SQLite / `pulldown-cmark` / `notify` / storage / daemon 依赖。

## 关键文件与架构变化

- **核心领域与解析器**：[crates/weftleaf-core/src/index.rs](../../crates/weftleaf-core/src/index.rs)、[crates/weftleaf-core/src/tokenizer.rs](../../crates/weftleaf-core/src/tokenizer.rs)、[crates/weftleaf-core/src/markdown.rs](../../crates/weftleaf-core/src/markdown.rs)、[crates/weftleaf-core/src/ports.rs](../../crates/weftleaf-core/src/ports.rs)
- **派生索引、增量扫描与 watcher**：[crates/weftleaf-storage/src/index_db.rs](../../crates/weftleaf-storage/src/index_db.rs)、[crates/weftleaf-storage/src/indexer.rs](../../crates/weftleaf-storage/src/indexer.rs)、[crates/weftleaf-storage/src/watcher.rs](../../crates/weftleaf-storage/src/watcher.rs)、[crates/weftleaf-storage/src/state_db.rs](../../crates/weftleaf-storage/src/state_db.rs)
- **IPC 协议与 CLI**：[crates/weftleaf-protocol/src/messages.rs](../../crates/weftleaf-protocol/src/messages.rs)、[crates/weftleaf-protocol/src/client.rs](../../crates/weftleaf-protocol/src/client.rs)、[crates/weftleaf-cli/src/main.rs](../../crates/weftleaf-cli/src/main.rs)
- **后台协调器与跨进程集成测试**：[crates/weftleaf-daemon/src/indexer_worker.rs](../../crates/weftleaf-daemon/src/indexer_worker.rs)、[crates/weftleaf-daemon/src/main.rs](../../crates/weftleaf-daemon/src/main.rs)、[crates/weftleaf-daemon/tests/s2_integration.rs](../../crates/weftleaf-daemon/tests/s2_integration.rs)
- **桌面原生预览与浮层 UI**：[crates/weftleaf-desktop/src/preview.rs](../../crates/weftleaf-desktop/src/preview.rs)、[crates/weftleaf-desktop/src/overlays.rs](../../crates/weftleaf-desktop/src/overlays.rs)、[crates/weftleaf-desktop/src/views.rs](../../crates/weftleaf-desktop/src/views.rs)、[crates/weftleaf-desktop/src/commands.rs](../../crates/weftleaf-desktop/src/commands.rs)、[crates/weftleaf-desktop/src/service_client.rs](../../crates/weftleaf-desktop/src/service_client.rs)
- **基准脚本、示例库与架构文档**：[scripts/bench-s2.ps1](../../scripts/bench-s2.ps1)、[s2-benchmark.json](s2-benchmark.json)、[docs/adr/005-sqlite-fts5-lexical-search.md](../adr/005-sqlite-fts5-lexical-search.md)、[docs/ARCHITECTURE.md](../ARCHITECTURE.md)、[docs/DEPENDENCY_BASELINE.md](../DEPENDENCY_BASELINE.md)、[docs/IMPLEMENTATION_STATUS.md](../IMPLEMENTATION_STATUS.md)、[fixtures/demo-vault/S2-本地知识库演示.md](../../fixtures/demo-vault/S2-本地知识库演示.md)

## 实际执行的命令及结果

| 命令 | 结果 | 摘要 |
| --- | --- | --- |
| `cargo fmt --all -- --check` | 通过 | 零格式差异 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过 | 全工作区 6 crate 与所有测试目标零 warning / 零 error |
| `cargo test --workspace --locked` | 通过 | **43/43 通过**：`weftleaf-core` 14 项、`weftleaf-protocol` 4 项、`weftleaf-storage` 14 项、`weftleaf-daemon` `s0_s1_integration` 6 项 + `s2_integration` 5 项 |
| `cargo build --workspace --release --locked` | 通过 | 3 个 Release 可执行文件全部链接完成 |
| `cargo tree -p weftleaf-cli --locked --depth 2` | 通过 | 确认不含 `gpui` / `gpui-kit` / `rusqlite` / `pulldown-cmark` / `notify` / `weftleaf-storage` / `weftleaf-daemon` |
| `cargo tree -p weftleaf-core --locked --depth 1` | 通过 | 默认特性仅依赖 `blake3`、`serde`、`thiserror`、`uuid`；`pulldown-cmark` 严格隔离在可选 `markdown-parser` 特性下 |
| `pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\bench-s2.ps1 -OutJson docs\verification\s2-benchmark.json` | 通过 | 固定 seed `20261203` 生成 V1（2,000 篇 / 15.75 MiB）与 V2（10,000 篇 / 78.69 MiB），完成冷建索引、每库 160 次热 IPC 检索压测及 V1 真机 Release GUI+Daemon+GPU 采样 |

### 新增的 16 项 S2 自动化测试摘要（总计 43/43）

- **weftleaf-core 新增 8 项**：中文 unigram+bigram 索引分词；中文单字/多字查询分词规则；`snake_case`/`camelCase`/`PascalCase` 切分与完整保留；FTS5 运算符注入中和与特殊符号；原文 UTF-8 字节高亮映射校验；带 UTF-8 BOM 的 frontmatter/标题/标签/链接精确字节偏移；原始 HTML 与远程图片标记安全保留；超大代码块按行边界切分与 `truncated` 标记。
- **weftleaf-storage 新增 3 项**：真实 FTS5 中文单/双字与代码符号检索、分页、跨库 cursor 越权拒绝与 generation 过期校验；`[[wikilink]]` 歧义列表、反向链接、外部删除/重命名收敛与 `locate_source` 过期/删除校验；物理删除并重建 `index.sqlite` 后 `state.sqlite` 与恢复记录 100% 完整保留。
- **weftleaf-daemon 新增 5 项跨进程 Windows 集成测试（`s2_integration.rs`）**：
  1. `s2_fts5_search_pagination_cross_vault_cursor_tags_quick_open_and_local_image`：中文单/双字、代码符号、标签过滤、分页、跨 vault 越权 cursor 拒绝、Quick Open 与本地 PNG 安全读取（含越界拒绝）。
  2. `s2_wikilink_ambiguity_backlinks_and_stale_locate_over_ipc`：同名多目录 `[[架构]]` 显式歧义候选、明确路径与标题锚点解析、缺失目标、越界阻断、反链及磁盘修改/删除后的 `StaleRevision` 与 `deleted` 定位校验。
  3. `s2_watcher_converges_on_external_create_edit_rename_and_delete`：真实 Windows 文件系统外部新建、编辑、重命名、删除后，经 `notify 9.0.0` watcher 自动收敛至检索与反链结果。
  4. `s2_cli_index_rebuild_and_deleted_index_db_preserve_state_sqlite`：经 `weftleaf-cli index rebuild` 与物理删除 `index.sqlite` 重启重建后，`state.sqlite` 中的 vault、source_identity 与 recovery 记录零丢失。
  5. `s2_background_rebuild_does_not_block_interactive_open_and_save`：在 160 篇库并发后台全量重建期间，交互式打开与保存持续即时返回，且不出现旧扫描覆盖新保存或数据库锁死。

## Windows 真机验证状态

| 验证项 | 状态 | 说明 |
| --- | --- | --- |
| Windows 11 Direct3D 11.1 真实 GPUI 窗口打开已索引 V1（2,000 篇）并 `WM_CLOSE` 干净关闭 | **已验证** | 首次可见窗口 `471 ms`，`gui_clean_exit = true`，V1 2,000 篇索引状态 `ready` |
| 真实 Windows 文件系统 `notify 9.0.0` watcher 增/改/重命名/删除收敛 | **已验证** | `s2_integration.rs` 跨进程真机 NTFS 实测通过 |
| 物理删除 `index.sqlite` + `weftleaf-cli index rebuild` 双库隔离 | **已验证** | 跨进程真机实测 `state.sqlite` 与恢复记录零丢失 |
| V1（15.75 MiB）/ V2（78.69 MiB）全量索引、热 IPC FTS5 检索与多进程+GPU 资源采样 | **已验证** | 见下方实测表与 [s2-benchmark.json](s2-benchmark.json) |
| 中文拼音输入法在编辑器、快速打开（`Ctrl+P`）、全库搜索（`Ctrl+Shift+F`）中的候选窗与组合态交互 | **未验证** | 需人工在真机前台窗口交互操作验收（自动化脚本不可替代） |
| 100% / 150% / 200% 多档 DPI 缩放下原生只读预览、本地图片渲染、大纲/反链面板与浮层弹窗对齐 | **未验证** | 当前机器为 2560×1440 / 120 DPI（125%），多档缩放与预览排版需人工真机目视验收 |
| 外部编辑器并发保存/删除时前端过期定位横幅、歧义弹窗、缺失链接创建弹窗完整键鼠操作 | **未验证** | 后端与 IPC 语义已自动化覆盖，前端视觉交互待人工真机复核 |
| 屏幕阅读器（Narrator / NVDA）在编辑/预览/搜索/命令面板中的基本可达性 | **未验证** | 需人工在真机开启屏幕阅读器验证 |

## 性能数据及测量条件

> 原始数据见 [s2-benchmark.json](s2-benchmark.json)，由可复现脚本 [scripts/bench-s2.ps1](../../scripts/bench-s2.ps1) 生成（固定随机种子 `20261203` / `20261204`）。

- **硬件与系统**：Windows 11 专业版 `10.0.26200`、Intel Core i9-14900HX（32 逻辑处理器）、31.6 GiB RAM、NVIDIA GeForce RTX 4080 Laptop GPU。
- **工具链与构建条件**：`rustc 1.100.1` / `cargo 1.100.1`（`x86_64-pc-windows-msvc`），`cargo build --workspace --release --locked`，无调试器。
- **Release 二进制体积**：`weftleaf.exe` **`29.18 MiB`**、`weftleafd.exe` **`7.57 MiB`**、`weftleaf-cli.exe` **`3.01 MiB`**。
- **数据集清单（符合规格第 19.2 节）**：
  - **V1**：`2,000` 篇 Markdown，总计 **`15.75 MiB`**（`16,511,892` 字节），活动长文档 `65,173` 字节（~64 KiB），`manifest_sha256 = ee51c73e6ecaf82d842417013aa2eac2e38504d50e037c7b8440cb3dbfe122ee`。
  - **V2**：`10,000` 篇 Markdown，总计 **`78.69 MiB`**（`82,513,984` 字节），`manifest_sha256 = 085bcb829841a0eb6b5e304026a0b92bd4dd889e0c18fbbe5541a88220ce0868`。

### 1. 索引构建与热 IPC 词法检索延迟（8 类查询 × 20 轮 = 160 次/库，单条持久 Named Pipe 连接）

| 数据集 | 冷建索引耗时 | 分块 / 链接数 | `index.sqlite`（含 WAL） | 建索引后 `weftleafd` 内存 | 综合 P50 | 综合 P95 | 综合 Max | 规格目标（19.3） |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| **V1**（2,000 篇 / 15.75 MiB） | `9.02 s`（`9,016 ms`） | `26,056` / `4,000` | `67.44 MiB` | Private `21.36 MiB` / WS `29.04 MiB` | `16.81 ms` | `22.60 ms` | `24.24 ms` | — |
| **V2**（10,000 篇 / 78.69 MiB） | `53.23 s`（`53,234 ms`） | `130,000` / `20,000` | `325.19 MiB` | Private `26.43 MiB` / WS `34.59 MiB` | **`27.46 ms`** | **`86.87 ms`** | **`92.61 ms`** | **V2 P95 ≤ 100 ms（达标）** |

#### V2（10,000 篇 / 78.69 MiB）分类查询耗时明细

| 查询类型 | 查询词 / 标签过滤 | P50 | P95 | Max |
| --- | --- | --- | --- | --- |
| 中文单字 | `笺` | `32.97 ms` | `36.25 ms` | `37.29 ms` |
| 中文双字 | `索引` | `86.47 ms` | `91.48 ms` | `92.61 ms` |
| 中文长词 | `本地笔记架构` | `52.39 ms` | `57.71 ms` | `59.15 ms` |
| 英文词 | `Weftleaf` | `33.84 ms` | `37.61 ms` | `37.77 ms` |
| `snake_case` 代码标识符 | `get_project_context` | `6.66 ms` | `10.12 ms` | `10.33 ms` |
| `PascalCase` 代码标识符 | `SourceRevision` | `6.87 ms` | `8.88 ms` | `9.78 ms` |
| 特殊代码符号 | `C++` | `6.70 ms` | `7.95 ms` | `9.47 ms` |
| 标签 + 中文联合检索 | `反链` + `#架构` | `23.25 ms` | `26.71 ms` | `27.46 ms` |

### 2. 已索引 V1（2,000 篇）桌面端 + 后台 + GPU 稳态资源（多进程与显存分列）

| 进程 / 指标 | 实测数值 | 规格目标（19.3） | 口径说明 |
| --- | --- | --- | --- |
| 首次启动至可见主窗口耗时 | **`471 ms`** | ≤ 1.2 s（达标） | 单次样本，已索引 V1 库，启动 `weftleaf.exe` 并自动拉起 `weftleafd.exe` |
| `weftleaf.exe`（桌面端） | Private **`77.59 MiB`** / Working Set `75.96 MiB` | — | 打开已索引 V1 + 活动编辑页，稳态 4s 后采样；5s 空闲 CPU `171.9 ms`（含初始渲染稳定与周期状态刷新） |
| `weftleafd.exe`（后台服务） | Private **`9.23 MiB`** / Working Set `18.16 MiB` | — | 含 `state.sqlite` + `index.sqlite`（2,000 篇）+ watcher；5s 空闲 CPU `0.0 ms` |
| **双进程合计 Private Bytes** | **`86.82 MiB`** | **≤ 150 MiB（达标）** | `weftleaf.exe` + `weftleafd.exe`（本阶段尚未引入 S4 MCP 桥） |
| 桌面端 GPU 显存（单独报告） | Dedicated **`37.67 MiB`** / Shared **`2.56 MiB`** | 单独报告 | Windows `\GPU Process Memory(*)` 性能计数器，不并入 CPU 内存 |
| 关闭 GUI 后仅后台常驻内存 | Private **`9.25 MiB`** / Working Set `18.16 MiB` | **≤ 40 MiB（达标）** | GUI `WM_CLOSE` 干净退出（`gui_clean_exit = true`）后采样 |

## 未验证项、失败项与原因

- **失败项**：无（43/43 自动化测试、`cargo clippy -D warnings`、`cargo fmt --check`、Release 构建与 V1/V2 实测基准均通过）。
- **未验证项**：
  1. Windows 人工交互验收（中文拼音 IME 选词与候选窗跟随、100%/150%/200% 多档 DPI 缩放目视检查、原生预览排版/本地图片/弹窗操作体验、Narrator/NVDA 屏幕阅读器）—— 当前处于无人工键鼠交互会话，按规范明确标注未验证。
  2. 多轮冷启动 P50/P95 统计与 V3（2 MiB 单文件编辑帧率）/ V4（1,000 篇文档包）基准 —— 属于 S5 完整性能与发布验收范围（V4 依赖 S3 文档包）。
  3. Windows 10 实机兼容性 —— 当前测试环境为 Windows 11 26200。

## 已知限制

1. **大库索引磁盘放大**：由于无词典中文同时索引单字与相邻双字以保障单字/双字高召回，且 `chunks.raw_text` 保留原始片段用于原文高亮校验，V2（78.69 MiB 原文）对应的 `index.sqlite`（含未 checkpoint WAL）约为 `325.19 MiB`（原文约 4.1×，已较早期全内容 `detail=full` 版本缩小约 2.3×）；后续可在 S5 视需要评估对 `chunks.raw_text` 启用可选压缩或按需回读源文件以进一步压减磁盘体积。
2. **后台全库建索引速度与持久化平衡**：`state.sqlite` 严格维持 `PRAGMA synchronous = FULL` 保障持久身份不丢数，V2（10,000 篇）冷建索引需约 `53.23 s`（增量扫描跳过未变文件为毫秒至百毫秒级），运行中不阻塞交互读写与保存。
3. **预览交互边界**：遵循 S2 边界，预览为严格只读原生 GPUI 视图（不支持所见即所得双向编辑、Mermaid、LaTeX 数学公式或外部 URL 图片自动加载）；源码仍是唯一编辑事实。
4. **单窗口 / 单活动笔记**：仍保持 S1/S2 单活动编辑页设计；多标签页/多窗口留待 S5。
5. **非 Windows 平台**：`weftleaf-core` 与 `weftleaf-storage` 保持平台中立，IPC 命名管道与文件原子替换目前仅支持 Windows。

## 增量验证补充：原生图片查看器与常见文件预览（2026-12-03）

### 变更范围与真实能力

1. **统一后端预览服务（`weftleaf-core` + `weftleaf-storage` + `weftleaf-protocol` + `weftleaf-daemon`）**：
   - 新增 [crates/weftleaf-core/src/file_preview.rs](../../crates/weftleaf-core/src/file_preview.rs) 与 `VaultStoragePort::open_file_preview` / `ServiceRequest::OpenFilePreview`（daemon 握手能力新增 `file_preview`），所有路径安全、越界防护、文件大小与像素炸弹限制均在服务端执行；保留 `open_document` 对非 UTF-8 文件返回 `UnsupportedEncoding` 的既有严格契约，不破坏有损改写保护。
   - 新增零依赖 base64 序列化适配（`serde_base64`），图片 IPC 传输上限提升至 **10 MiB**（base64 约 13.33 MiB，低于 16 MiB 单帧上限），支持 `PNG`、`JPEG`、`GIF`、`WebP`、`BMP`、`SVG`、`ICO`、`TIFF` 魔数探测与头部尺寸解析，并设置最大边 `16,384 px` / 总像素 `64 MP` 解码保护。
   - 支持常见文件只读预览：SVG（图像 / 源码切换）、CSV/TSV（RFC-4180 原生表格 / 原文切换，上限 200 行 × 64 列）、JSON（`serde_json` 格式化与顶层结构摘要 / 原文切换）、TOML（语法校验摘要）、YAML/HTML/CSS/XML/常见代码与纯文本（含 Windows UTF-16 LE/BE BOM 只读预览、超 1 MiB 头部切片与 800 行有界展示）、标准 ZIP 归档中央目录列表（无需解压、有界 seek），以及 PDF/办公文档/音视频/数据库/程序与未知二进制的元信息概览卡；可执行脚本与二进制自动禁用「用系统默认应用打开」，仅保留「在资源管理器中显示」。
2. **原生 GPUI 桌面端视图（`weftleaf-desktop`）**：
   - 新增 [crates/weftleaf-desktop/src/file_preview_view.rs](../../crates/weftleaf-desktop/src/file_preview_view.rs)，集成图片缩放（适应 / 100% / 25%–400%）、浅/深/默认底色切换、SVG/CSV/JSON 分段切换、复制内容、合法 UTF-8 文本可选转入源码编辑、资源管理器定位与安全系统打开；点击侧栏非 Markdown 文件、Markdown 预览内嵌本地图片或非 Markdown 本地链接均直接进入预览视图，未保存笔记切换前仍触发保护确认横幅，支持 `Alt+←` / `Alt+→` 历史往返。
   - 通过 `gpui_kit::assets::icon_assets!` 按需组合 13 枚 Lucide 文件与缩放图标，零新增第三方依赖（`Cargo.lock` 保持不变）。

### 执行的验证命令与实测结果

| 命令 / 检查项 | 结果 | 摘要 |
| --- | --- | --- |
| `cargo fmt --all -- --check` | 通过 | 零格式差异 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过 | 全工作区 6 crate 与全部测试目标零 warning / 零 error |
| `cargo build --workspace --locked` | 通过 | `weftleaf` / `weftleafd` / `weftleaf-cli` Debug 目标全部构建通过 |
| `cargo test --workspace --locked` | 通过 | **58/58 通过**（本改动新增 10 项：`weftleaf-core` 22 项、`weftleaf-storage` 15 项、`weftleaf-daemon` `s0_s1` 6 项 + `s2` 6 项、`weftleaf-desktop` 5 项、`weftleaf-protocol` 4 项） |
| `cargo tree -p weftleaf-cli --locked --depth 2` & `cargo tree -p weftleaf-core --locked --depth 1` | 通过 | 持续零依赖回流，`weftleaf-core` 默认特性仅 4 个纯领域依赖，`Cargo.lock` 未变动 |
| Windows 11 真机窗口渲染实测（`weftleaf.exe --vault ... --file ...` + Per-Monitor DPI 感知 `PrintWindow` 截图 `1543×1022`） | 已验证（静态渲染） | 实测打开 PNG（浅色）、SVG（深色）、CSV（深色）、JSON（浅色）、PDF（浅色）均正常渲染、零缺失图标、状态栏/缩放工具栏/元信息栏完整对齐且 `WM_CLOSE` 均干净退出（`exit_code = 0`）；同时通过截图复核发现并修复了 CSV 末尾空行多计 1 行的问题 |
| 键鼠缩放按钮点击、底色切换、SVG/CSV/JSON 视图切换、`Alt+←/→`、系统默认应用打开及 100%/150%/200% 多档 DPI 交互 | **未验证** | 需人工在 Windows 真机前台窗口交互操作复核 |

## 全文检索候选排序验证（2026-12-04）

SQLite 3.54.1 的 `EXPLAIN QUERY PLAN` 对照显示，`ORDER BY rank` 由 FTS5 对匹配分块排序，`ORDER BY rank, rowid` 交由 SQLite 在候选 `LIMIT` 内排序。同分候选按分块 ID 递增，后续仍使用原文计算结果分数和高亮。

在 Windows 11 26200、Intel Core i9-14900HX、Rust 1.100.1 上，以 `ee2fa0d` 为基线。两轮均运行 `cargo build --workspace --release --locked` 与 [S2 基准脚本](../../scripts/bench-s2.ps1)，复用同一桌面端和 CLI 二进制，分别采用优化前后的 `weftleafd.exe`。两轮的语料清单、分块数和每类查询命中数相同。每库用同一条热 Named Pipe 连接执行 8 类查询各 20 次。

| 数据集 | P50 | P95 | P95 降幅 | 最慢样本 |
| --- | --- | --- | --- | --- |
| V1（2,000 篇） | 16.97 → 13.65 ms | 22.38 → 17.92 ms | 19.9% | 24.92 → 20.24 ms |
| V2（10,000 篇） | 27.54 → 14.43 ms | 84.49 → 46.94 ms | 44.4% | 96.36 → 53.48 ms |

V2 双字查询 `索引` 的 P95 从 95.78 ms 降至 53.07 ms。V1 和 V2 冷建索引分别为 8.60 → 8.67 s 和 50.52 → 52.94 s。V2 检索后 daemon 的 Private Bytes 为 25.70 → 25.33 MiB，Working Set 为 34.57 → 33.97 MiB。

| 已索引 V1 单次采样 | 基线 | 优化后 |
| --- | --- | --- |
| 首次可见窗口 | 1,557 ms | 329 ms |
| 桌面端 Private Bytes / Working Set | 100.84 / 96.62 MiB | 117.50 / 118.82 MiB |
| daemon Private Bytes / Working Set | 9.42 / 18.43 MiB | 10.25 / 19.14 MiB |
| 双进程合计 Private Bytes | 110.26 MiB | 127.75 MiB |
| 桌面端 GPU Dedicated / Shared | 78.77 / 2.45 MiB | 53.66 / 4.25 MiB |
| 关闭桌面端后 daemon Private Bytes / Working Set | 9.45 / 18.43 MiB | 10.45 / 19.13 MiB |

启动、冷建索引和进程资源为单次采样，检索收益以合成库的热 IPC 数据为准。本轮未测试真实笔记库、编辑帧率、IME 或多档 DPI。

格式检查、storage/daemon Clippy（`-D warnings`）与 core/storage/daemon 的 64 项测试通过。新增测试覆盖普通和标签检索的同分候选截取。以基线 daemon 生成索引和分页游标，分别重启基线与优化版 daemon 后，全文结果、高亮、标签过滤和分页响应逐字段一致。

## 下一阶段入口（S3）

1. 先由人工在 Windows 真机打开 `fixtures/demo-vault` 复核 S0–S2 交互清单（中文 IME、100%/150%/200% 缩放、编辑/分栏/预览切换、本地图片 `weftleaf-mark.png` 展示、歧义链接 `[[架构]]` 弹窗、`Ctrl+P` / `Ctrl+Shift+F` / `Ctrl+Shift+P`）。
2. S3 在当前 `state.sqlite` + `index.sqlite` + daemon 统一服务之上推进：项目绑定（`project_id` / `root_path` / 显式授权范围）、确定性项目规则选择（全局/项目/路径 glob 分层与预算裁剪）、AI 项目记忆提案工作流（只写提案不直改正文、展示差异、用户审核合并与完整审计日志），以及本地只读版本化文档包（`docpack` 导入、快照版本切换与跨库作用域隔离检索）。
