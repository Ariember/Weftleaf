# ADR-005：本地 SQLite FTS5 词法检索先行，无词典中文单/双字与符号预处理

- **状态**：已采纳并落地于 `weftleaf-core::tokenizer`、`weftleaf-storage::index_db` 与 `weftleaf-daemon`（S2）
- **问题**：需要在低内存、零外部模型与零独立搜索服务的前提下，支持 Windows 本地 Markdown 笔记库的中英文、单/双字中文短词与代码标识符检索，同时保证来源定位精确且可验证。
- **决策**：
  - 采用独立派生索引库 `profile/index.sqlite`（`rusqlite` bundled SQLite 3.54.1 + FTS5，`schema_version = 2`，`unicode61 remove_diacritics 2 tokenchars '_'`，采用 `content='', contentless_delete=1, detail=column` 与 `rowid = chunk_id` 精确删除），与持久状态库 `profile/state.sqlite` 严格分离
  - 实现无词典轻量预处理（单次预分配缓冲流式产出）：连续汉字同时产出单字与相邻双字 token；英文保留完整标识符并切分 `snake_case`、`camelCase`、`PascalCase` 及常见多字符运算符（如 `::`、`->`、`++`、`[[`、`![[`）
  - 标签过滤通过 BLAKE3 规范化 `tag_tokens` 列下推至 FTS5 倒排交集（并保留关系表二次复核），多库场景下推 `vault_tok` 列；查询采用 `WITH top_hits AS MATERIALIZED (...) CROSS JOIN` 防止 SQLite 3.54.1 优化器反转连接顺序，并在全量重建结束时执行 FTS5 `optimize` 段归并
  - 所有用户查询经过同一规范化链路并逐词加双引号转义，绝不将用户输入直接拼接进 FTS5 运算语法
  - 精确短语与高亮位置在原始未预处理片段上复核并计算 UTF-8 字节范围；结果分页 cursor 使用 BLAKE3 绑定 `vault_id`、查询条件与 `index_generation`，禁止跨授权范围复用
  - SQLite 读连接上限为 2 个，单连接缓存上限 4 MiB（`PRAGMA cache_size = -4096`），与单写入连接通过 WAL 并发运行
- **替代方案**：
  - 内置大体积中文分词词典或本地 embedding 语义模型（显著增加启动耗时、常驻内存与二进制体积，违背 S2 低占用基线原则）
  - 仅使用 FTS5 `trigram` tokenizer（无法匹配 1–2 字中文短词与短代码符号）
  - 独立外置搜索引擎进程（违背单后台进程架构）
- **影响**：检索行为完全可解释、离线可用且占用可控；对长语义同义改写召回有限，将在真实查询集证明必要且资源预算可控时于 S6 独立评估可选语义扩展。
- **回退/重评条件**：当真实 V1/V2 查询集实测中文分词召回或索引体积出现显著瓶颈时，再基于对比基准评估引入轻量词典或可选语义模块（默认关闭）。
