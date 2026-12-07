# Weftleaf · 笺织：云同步、一键部署服务端与跨端内核开发规范（Sync v1）

> 面向开发工程师与开发 AI 的正式执行规范（对应 [ADR-011](adr/011-cloud-sync-and-android-native.md)）。  
> 本规范约束 **Stage 0（存储前置改造）→ Stage 1（`weftleaf-sync` + `weftleaf-server` 单容器）→ Stage 2（桌面端 `weftleafd` / `weftleaf-desktop` 接入）→ Stage 3（`weftleaf-mobile-core` 供 Android 端消费）**。  
> Android 客户端专属架构与开发规范见独立仓库：`E:\code\WeftLeaf_android\docs\ANDROID_SPEC.md`。

| 项目 | 约定 |
| --- | --- |
| 文档版本 | 1.0 |
| 创建日期 | 2026-12-07 |
| 同步协议版本 | `Sync Protocol v1`（HTTP/JSON + CAS Blob + 可选 SSE 唤醒） |
| 服务端首发形态 | `crates/weftleaf-server`（Rust / Axum + SQLite WAL + 本地 Blob，单容器 Docker） |
| 跨端共享内核 | `crates/weftleaf-sync` + `crates/weftleaf-mobile-core`（UniFFI） |
| 移动端首发平台 | Android 原生（Kotlin + Jetpack Compose，独立仓库 `WeftLeaf_android`） |
| 当前交付性质 | 开发规格与实施合同；尚未进入代码实现或真机压测 |

约束等级沿用 [WEFTLEAF_SPEC.md](WEFTLEAF_SPEC.md) 第 00 节：**必须** / **应当** / **可选** / **后续**。

---

## 01. 核心原则与架构不变量

1. **本地文件仍是唯一编辑事实（Local-First / File-Authoritative）**
   - 桌面端 Vault 中的 `.md`、`.canvas` 与本地附件保持普通文件形态，不向 `.md` 注入任何专有 YAML/frontmatter 或隐藏同步标签。
   - **必须**逐字节保留 UTF-8 BOM、LF/CRLF/无末尾换行、以及附件原始二进制字节。
   - 外部编辑器修改、Git 切换分支/移动目录均为一等场景，不能因为接入云同步而破坏。
2. **持久状态、恢复内容与派生索引继续严格分离（ADR-004）**
   - 同步状态与待发队列写入 `profile/state.sqlite`，绝不放入 Vault 同步目录，也绝不放入 `profile/index.sqlite`。
   - 重建 `index.sqlite` 绝不丢失同步游标、Outbox、冲突记录或设备绑定。
3. **单一本地写者与异步隔离**
   - 桌面端同步引擎运行在 `weftleafd` 的有界 Tokio 运行时内，GUI 与 CLI/MCP 仍只经 IPC 访问，绝不引入第二套直接写磁盘或写 `state.sqlite` 的并发写者。
   - 慢网络 I/O、哈希校验、三方合并与分片上传全部在后台执行，不阻塞 UI 输入。
4. **附件是一级用户文件，零反链不等于可删除**
   - 未被任何 `.md` 引用的 PDF/图片/文件也可能是用户唯一原件，**必须**同步其存在性与路径，绝不允许因“零反链”自动删除原件。
   - 明确区分「可淘汰的本机缓存副本」与「Vault 原件」，两者拥有完全不同的清理权限与 UI 交互。
5. **协议瘦身与后端可替换**
   - 服务端定位为**极简 Vault Sync Relay / Store**：只负责设备鉴权、Vault 元数据与单调变更日志、CAS Blob 存取与可选 SSE 提醒；不做云端 Markdown 解析、不做服务端 FTS、不做富文本格式转换。
   - 协议的原子提交与分页引导语义**必须**同时满足 SQLite 事务与 Cloudflare D1 `batch()` 的约束，为后续零服务器 Serverless 适配器留出无痛接入通道。

---

## 02. Workspace 扩展与进程拓扑

```mermaid
flowchart TB
  subgraph Desktop["桌面端 (Windows)"]
    GUI["weftleaf (GPUI)"] --> IPC["weftleaf-protocol (Named Pipe)"]
    CLI["weftleaf-cli / MCP"] --> IPC
    IPC --> DAEMON["weftleafd"]
    DAEMON --> SYNC_D["weftleaf-sync"]
    DAEMON --> STORE_D["weftleaf-storage"]
  end

  subgraph Mobile["移动端 (Android 首发)"]
    AND["WeftLeaf_android (Kotlin + Compose)"] --> UNIFFI["UniFFI 边界"]
    UNIFFI --> MCORE["weftleaf-mobile-core"]
    MCORE --> SYNC_M["weftleaf-sync"]
    MCORE --> STORE_M["weftleaf-storage"]
  end

  subgraph Server["一键部署服务端"]
    SRV["weftleaf-server (Axum)"]
    SRV --> SRV_DB["/data/server.sqlite (WAL + FULL)"]
    SRV --> SRV_BLOB["/data/blobs/<vault_id>/ (CAS, 预留 S3 Trait)"]
  end

  SYNC_D <-->|"HTTPS + SSE (/v1/*)"| SRV
  SYNC_M <-->|"HTTPS + WorkManager (/v1/*)"| SRV
```

### 新增 Crate 边界

| Crate | 类型 | 职责 | 允许的内部依赖 | 禁止的依赖 |
| --- | --- | --- | --- | --- |
| `weftleaf-sync` | lib | Sync Protocol v1 类型与 HTTP/SSE 客户端、Outbox 调度器、bootstrap 清单+补拉状态机、客户端三方合并、CAS 分片上传/Range 下载、跨平台路径折叠校验 | `weftleaf-core`（及窄存储 trait） | `gpui-kit`、`weftleaf-desktop`、Win32/Android/iOS UI API |
| `weftleaf-server` | bin + lib | Axum HTTP/SSE 服务端、SQLite 迁移与原子提交实现、本地 BlobStore（预留 S3 Trait）、设备配对码签发、两阶段 GC、在线一致备份/恢复 CLI | `weftleaf-core`、`weftleaf-sync`（仅协议类型） | `gpui-kit`、`notify`、`weftleaf-desktop` |
| `weftleaf-mobile-core` | lib (`cdylib`/`staticlib`) | 移动端进程内组合层与薄 UniFFI 门面：组装 `weftleaf-storage`（沙盒目录 + FTS5）与 `weftleaf-sync`，暴露批处理、取消令牌与文件路径句柄 | `weftleaf-core`、`weftleaf-storage`、`weftleaf-sync` | `gpui-kit`、`weftleaf-protocol` (Win32 IPC)、`weftleaf-daemon` |

> `weftleaf-cli` **必须**继续保持零 GPUI、零 SQLite 依赖；同步状态查询/触发命令同样经 `weftleaf-protocol` 调用 `weftleafd`。

---

## 03. Sync Protocol v1 完整规范

### 3.1 标识、版本与单调性模型

为避免路径改名、外部覆盖和服务端恢复备份导致的状态错乱，协议严格分离五个概念：

| 概念 | 类型 | 语义与不变量 |
| --- | --- | --- |
| `vault_id` | UUID | 逻辑 Vault 标识；所有元数据、变更日志与 Blob 严格按 `vault_id` 隔离 |
| `vault_epoch` | 不可变随机令牌（如 UUID / ulid） | 标识当前服务端 Vault 历史线；服务端从历史备份恢复或重置时**必须更换 `vault_epoch`**，强制客户端走安全重引导（且保留本地未发 Outbox） |
| `source_id` | UUID | 单个文档或附件的稳定对象标识；同对象改名保持 `source_id` 不变，删除后再于原路径新建**必须分配新 `source_id`** |
| `head_version` | `u64`（对象级单调递增） | 首次创建为 `1`；每次内容更新、改名或删除均 `+1`；提交时用 `expected_head_version` 做乐观并发检查（新建为 `0`） |
| `cursor` | `u64`（Vault 级单调递增） | 每次成功 `commit` 在同一事务中严格递增分配一个全局 `cursor`，供增量拉取翻页。**硬规则：客户端上行回执中的 `cursor` 绝不能直接推进本地下行 `applied_cursor`**，否则会跳过其他设备更早提交的变更 |
| `blob_id` | 不透明 ASCII 字符串 | 协议层不强制解析其含义；普通模式（`enc_mode = "plain_v1"`）下为原始字节的 `b3:<64-hex>`（即 `SourceRevision`）；未来 E2EE 模式下为密文对象标识 |

### 3.2 端点清单（共 10 个）

除 `POST /v1/devices/pair` 外，所有端点均需携带 `Authorization: Bearer <device_token>` 与 TLS 传输。表中库内端点省略前缀 `/v1/vaults/{vault_id}`。

| # | Method & Path | 职责 | 关键约束与错误码 |
| --- | --- | --- | --- |
| 1 | `POST /v1/devices/pair` | 用管理员签发的限时一次性配对码换取设备凭据 | 返回 `device_id`, `device_token`, `server_id`, `vaults[]`；配对码使用一次或超时即失效 |
| 2 | `DELETE /v1/devices/{device_id}` | 管理员或设备自身撤销凭据 | 撤销后立即拒绝该 token 的所有请求（`401`） |
| 3 | `GET /bootstrap` | 冷启动获取活跃对象清单（支持翻页） | 参数：`page_token?`, `limit`（默认 100，上限 200）；首页返回并锁定高水位 `W` 与 `vault_epoch`，后续页 `page_token` 绑定 `(vault_id, vault_epoch, W, last_source_id)` |
| 4 | `GET /changes` | 增量拉取变更事件 | 参数：`after=<C>`, `until=<F>?`, `limit`（上限 200）, `inline_max_bytes?`；若游标已裁剪返回 `410` (`resync_required`)，若 `vault_epoch` 变更返回 `409` (`epoch_changed`) |
| 5 | `POST /commits` | 原子提交单个对象的 `put` 或 `delete` | 幂等键 `(vault_id, vault_epoch, op_id)`；同号同参重放原回执，同号异参返回 `409` (`op_id_conflict`)；`expected_head_version` 过旧或活跃路径被占返回 `409` 并附带服务端当前对象快照 |
| 6 | `POST /blobs/missing` | 批量查询本 Vault 缺失的 `blob_id` | 单次上限 100 个 ID；严格校验 `vault_id` 归属，禁止跨 Vault 存在性探测 |
| 7 | `PUT /blobs/{blob_id}` | 上传小对象（直传）或上传单个分片 | 小对象直传可附带 `Content-Length`；带 `?upload_id=...&part_no=...` 时写入分片；同分片重复提交幂等成功，同号异内容返回 `409` |
| 8 | `POST /uploads` | 分片上传控制面：`begin` / `status` / `complete` / `abort` | `begin` 返回协商片长（默认 `5 MiB`）、`upload_id` 与过期时间；`complete` 校验总字节数与完整 `blob_id` 后正式入库，**未完成前禁止 `commit` 引用** |
| 9 | `GET /blobs/{blob_id}` | 下载对象（支持 `Range` 断点续传） | 返回 `200`/`206`、不可变 `ETag` 与 `Content-Length`；客户端写完临时文件并完整校验 `blob_id` 后才发布 |
| 10 | `GET /events` | 可选 SSE 实时唤醒通道 | 仅发送轻量提示事件 `{ vault_id, vault_epoch, latest_cursor }`，不含正文与路径；断线、漏发、乱序均安全，客户端始终以持久 `applied_cursor` 调 `GET /changes` 追平 |

### 3.3 核心 JSON 结构定义

```json
// POST /v1/vaults/{vault_id}/commits  (Request)
{
  "vault_epoch": "ep_01J...",
  "op_id": "550e8400-e29b-41d4-a716-446655440000",
  "source_id": "7c9e6679-7425-40de-944b-e07fc1f90ae7",
  "expected_head_version": 3,
  "kind": "put",
  "path": "notes/2026/sync-design.md",
  "path_fold_key": "notes/2026/sync-design.md",
  "mime_hint": "text/markdown",
  "blob_id": "b3:0123456789abcdef...",
  "byte_length": 4120,
  "inline_content_base64": null
}
```

- **`put` 描述完整目标状态**：同一 `source_id` 保持 `blob_id` 不变仅改 `path` 即为改名；同时改 `path` 与 `blob_id` 即为改名并改文。
- **`delete` 语义**：保留带新 `head_version` 的墓碑记录（`kind = "delete"`，`path = null`，`blob_id = null`），释放该路径供未来新对象使用。
- **小文本内联传输（可选优化）**：当 `byte_length <= 65536`（64 KiB，实验起点）且服务端支持时，`POST /commits` 可携带 `inline_content_base64` 省去单独 `PUT /blobs` RTT，`GET /changes` 在总响应字节预算内（如单页 `≤ 2 MiB`）可内联小文本字节，但服务端与客户端仍按相同 `blob_id` 校验完整性。

```json
// POST /v1/vaults/{vault_id}/commits  (200 Receipt)
{
  "vault_epoch": "ep_01J...",
  "op_id": "550e8400-e29b-41d4-a716-446655440000",
  "source_id": "7c9e6679-7425-40de-944b-e07fc1f90ae7",
  "head_version": 4,
  "cursor": 1082
}
```

```json
// 409 Conflict 响应体（供客户端直接核对并做三方合并或冲突留存）
{
  "code": "head_conflict", // 或 "path_conflict" | "epoch_changed" | "op_id_conflict"
  "vault_epoch": "ep_01J...",
  "current": {
    "source_id": "7c9e6679-7425-40de-944b-e07fc1f90ae7",
    "head_version": 5,
    "kind": "put",
    "path": "notes/2026/sync-design.md",
    "blob_id": "b3:fedcba9876543210...",
    "byte_length": 4388
  },
  "path_occupant": null
}
```

### 3.4 原子条件提交规则（SQLite 与 Cloudflare D1 双兼容）

为确保未来 Cloudflare D1 `batch()` 能 100% 复用同一语义，服务端 `POST /commits` **必须**满足以下原子规则：

1. 前置校验：验证设备对 `vault_id` 写权限、验证 `vault_epoch` 匹配；若 `kind = "put"`，验证 `blob_id` 已在当前 Vault 完整落盘（或校验内联字节匹配 `blob_id` 并先写入不可变 Blob 存储）。
2. 幂等快速回放：先查询 `(vault_id, vault_epoch, op_id)` 回执表。若已存在且请求参数哈希一致，直接返回原 `Receipt`；若参数哈希不同，拒绝并返回 `409 op_id_conflict`。
3. 单事务原子推进：
   - **禁止仅依赖 `UPDATE ... WHERE head_version = ?` 返回 0 行而不回滚后续语句**（D1 `batch()` 中 0 行更新不会自动中止批处理）。
   - 必须通过数据库约束或严格条件化写入保证：**要么同时成功更新对象 `head_version` + 校验无活跃 `path_fold_key` 占用 + 分配 `cursor` + 写入 `sync_changes` + 写入 `commit_receipts`，要么整批回滚且不留下孤儿事件/回执**。
   - 在 SQLite/Rust 服务端中采用 `BEGIN IMMEDIATE` 事务 + 显式检查 `changes() == 1` + 活跃路径部分唯一索引 `UNIQUE(vault_id, path_fold_key) WHERE is_deleted = 0`。

### 3.5 Bootstrap“清单 + 补拉”防漏算法

1. 客户端首次同步（或 `410` / `epoch_changed` 重建）时，保留本地所有未提交 Outbox 记录，进入 `bootstrapping` 状态。
2. 首页请求 `GET /bootstrap?limit=100`：服务端在单次读视图中获取当前 `(vault_epoch, W = MAX(cursor))` 与首批满足 `is_deleted = 0 AND last_change_cursor <= W` 的活跃对象（按 `source_id ASC` 排序）。
3. 后续页携带绑定 `(vault_id, vault_epoch, W, last_source_id)` 的 `page_token` 翻页；客户端每页落盘并持久化翻页进度，支持中断续传。
4. 翻页至 `page_token = null` 时，**尚不能认为同步完成**（翻页期间被改名、修改或删除的对象可能从快照中消失）。客户端必须立刻循环调用 `GET /changes?after=W` 直至 `has_more = false` 且 `epoch` 未变，随后在事务中将 `applied_cursor` 推进到最后一批 `next_cursor` 并清除 `bootstrapping` 状态。

---

## 04. 服务端架构与一键部署（`weftleaf-server`）

### 4.1 目录与存储布局（单持久化卷 `/data`）

```text
/data
├── server.sqlite          # SQLite (WAL + synchronous=FULL + foreign_keys=ON)
├── server.sqlite-wal
├── server.sqlite-shm
├── server.key             # 实例身份与配对签发根密钥（权限 0600，绝不写进镜像）
├── blobs/
│   └── <vault_id>/
│       └── <prefix2>/<blob_id>   # 不可变内容寻址文件（只写一次、写临时文件+fsync+rename）
├── uploads/
│   └── <upload_id>/       # 分片上传暂存区（带过期 TTL 清理）
└── backups/               # 可选：在线一致备份输出目录
```

### 4.2 服务端 SQLite 核心表结构

- `server_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL)`：`server_id`、schema 版本。
- `vaults(vault_id TEXT PRIMARY KEY, display_name TEXT, vault_epoch TEXT NOT NULL, enc_mode TEXT NOT NULL DEFAULT 'plain_v1', latest_cursor INTEGER NOT NULL DEFAULT 0, min_retained_cursor INTEGER NOT NULL DEFAULT 0, created_at_ms INTEGER NOT NULL)`。
- `devices(device_id TEXT PRIMARY KEY, device_name TEXT, token_hash TEXT NOT NULL UNIQUE, scopes_json TEXT NOT NULL, created_at_ms INTEGER NOT NULL, revoked_at_ms INTEGER)`。
- `pairing_codes(code_hash TEXT PRIMARY KEY, vault_scopes_json TEXT NOT NULL, expires_at_ms INTEGER NOT NULL, used_at_ms INTEGER)`。
- `vault_objects(vault_id TEXT NOT NULL, source_id TEXT NOT NULL, head_version INTEGER NOT NULL, is_deleted INTEGER NOT NULL, path TEXT, path_fold_key TEXT, mime_hint TEXT, blob_id TEXT, byte_length INTEGER, last_change_cursor INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL, PRIMARY KEY (vault_id, source_id))` + 部分唯一索引 `UNIQUE(vault_id, path_fold_key) WHERE is_deleted = 0`。
- `sync_changes(vault_id TEXT NOT NULL, cursor INTEGER NOT NULL, vault_epoch TEXT NOT NULL, op_id TEXT NOT NULL, source_id TEXT NOT NULL, head_version INTEGER NOT NULL, kind TEXT NOT NULL, path TEXT, path_fold_key TEXT, blob_id TEXT, byte_length INTEGER, created_at_ms INTEGER NOT NULL, PRIMARY KEY (vault_id, cursor))`。
- `commit_receipts(vault_id TEXT NOT NULL, vault_epoch TEXT NOT NULL, op_id TEXT NOT NULL, request_hash TEXT NOT NULL, source_id TEXT NOT NULL, head_version INTEGER NOT NULL, cursor INTEGER NOT NULL, created_at_ms INTEGER NOT NULL, PRIMARY KEY (vault_id, vault_epoch, op_id))`。
- `vault_blobs(vault_id TEXT NOT NULL, blob_id TEXT NOT NULL, byte_length INTEGER NOT NULL, state TEXT NOT NULL, created_at_ms INTEGER NOT NULL, gc_marked_at_ms INTEGER, PRIMARY KEY (vault_id, blob_id))`。
- `upload_sessions(upload_id TEXT PRIMARY KEY, vault_id TEXT NOT NULL, blob_id TEXT NOT NULL, expected_size INTEGER NOT NULL, part_size INTEGER NOT NULL, expires_at_ms INTEGER NOT NULL, status TEXT NOT NULL)` 与 `upload_parts(upload_id TEXT NOT NULL, part_no INTEGER NOT NULL, byte_length INTEGER NOT NULL, part_hash TEXT NOT NULL, PRIMARY KEY (upload_id, part_no))`。

### 4.3 两阶段安全 GC（绝不删掉刚提交或待恢复对象）

1. **标记阶段**：以当前所有 `vault_objects(is_deleted=0)`、保留窗口内的 `sync_changes` 历史引用、活跃 `upload_sessions` 租约作为可达根；对不可达且无新引用的 `vault_blobs` 写入 `gc_marked_at_ms`。
2. **宽限期复核与隔离删除**：宽限期（默认 72 小时）到期后，在事务内再次确认仍不可达，将记录置为 `quarantined` 后再物理删除 Blob 文件；若期间被重新引用则清空 `gc_marked_at_ms`。

### 4.4 一键部署与备份恢复验收标准

- **镜像发布**：固定版本的多架构 Docker 镜像（`linux/amd64` + `linux/arm64`），基于极简 Distroless / Alpine 运行时，仅运行非 root 单二进制 `weftleaf-server`，目标稳态内存 `< 50 MiB`。
- **一键部署资产**（放入 `packaging/server/`）：
  - `docker-compose.yml`：单服务 + 单卷 `./data:/data` + `HEALTHCHECK`（`/healthz` 区分进程、SQLite、Blob 存储就绪）+ 默认仅监听 `127.0.0.1:8787`（文档明示搭配 Caddy/Nginx/Tailscale 提供 HTTPS）。
  - `install.sh` / `install.ps1`：自动生成管理员口令、拉起容器、打印首条配对命令。
  - 配对 CLI：`docker exec weftleaf-server weftleaf-server pair --vault <name> --ttl 10m --qr`，终端输出一次性配对码与二维码（含 `server_url`、`server_id`、一次性 `code`）。
- **在线一致备份与恢复演练**：
  - 提供 `weftleaf-server backup --out <dir>`：使用 SQLite Online Backup API 导出一致库快照，同时拷贝可达 Blob 清单与 `server.key`；**禁止热拷贝主库文件而忽略 WAL**。
  - 提供 `weftleaf-server restore --from <dir>`：恢复后自动校验全部活跃对象 Blob 完整性，并**强制为每个 Vault 轮换生成新 `vault_epoch`**，确保旧设备自动感知回档并安全重引导。

---

## 05. 客户端同步引擎（`weftleaf-sync`）与冲突策略

### 5.1 本地 `state.sqlite` 新增 4 张表（schema v5）

```sql
-- 1. 本地 Vault 到远端同步服务的绑定状态
CREATE TABLE sync_bindings (
    vault_id TEXT PRIMARY KEY REFERENCES vaults(vault_id),
    server_url TEXT NOT NULL,
    server_id TEXT NOT NULL,
    remote_vault_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    vault_epoch TEXT,
    enc_mode TEXT NOT NULL DEFAULT 'plain_v1',
    applied_cursor INTEGER NOT NULL DEFAULT 0,
    bootstrap_watermark INTEGER,
    bootstrap_page_token TEXT,
    sync_enabled INTEGER NOT NULL DEFAULT 1,
    last_synced_at_ms INTEGER,
    last_error TEXT
);

-- 2. 对象级同步基线（支撑乐观锁与三方合并）
CREATE TABLE sync_objects (
    vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
    source_id TEXT NOT NULL,
    base_head_version INTEGER NOT NULL DEFAULT 0,
    base_path TEXT,
    base_path_fold_key TEXT,
    base_blob_id TEXT,
    base_byte_length INTEGER,
    base_deleted INTEGER NOT NULL DEFAULT 0,
    -- 文本类对象三方合并所需的本地祖本快照引用（存于 profile/sync-bases/<vault_id>/）
    ancestor_blob_id TEXT,
    materialized_state TEXT NOT NULL DEFAULT 'materialized', -- materialized | metadata_only | pinned
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (vault_id, source_id)
);

-- 3. 本地持久化 Outbox（文件提交落账与入队同事务）
CREATE TABLE sync_outbox (
    op_id TEXT PRIMARY KEY,
    vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
    source_id TEXT NOT NULL,
    expected_head_version INTEGER NOT NULL,
    kind TEXT NOT NULL,              -- put | delete
    target_path TEXT,
    target_path_fold_key TEXT,
    blob_id TEXT,
    byte_length INTEGER,
    staged_blob_path TEXT,           -- 锁定待发字节快照，防止后续继续编辑篡改待发包
    status TEXT NOT NULL,            -- pending | uploading | committing | conflict | error
    attempt_count INTEGER NOT NULL DEFAULT 0,
    next_attempt_at_ms INTEGER,
    last_error_code TEXT,
    last_error TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

-- 4. 分片上传与 Range 下载断点状态（关联 OS 后台任务 ID）
CREATE TABLE sync_transfers (
    transfer_id TEXT PRIMARY KEY,
    vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
    direction TEXT NOT NULL,         -- upload | download
    op_id TEXT,
    blob_id TEXT NOT NULL,
    upload_id TEXT,
    total_bytes INTEGER NOT NULL,
    completed_bytes INTEGER NOT NULL DEFAULT 0,
    part_size INTEGER,
    completed_parts_json TEXT,
    temp_file_path TEXT NOT NULL,
    os_task_id TEXT,                 -- Android WorkManager UUID / iOS URLSession task id
    status TEXT NOT NULL,            -- queued | running | paused | completed | failed
    expires_at_ms INTEGER,
    updated_at_ms INTEGER NOT NULL
);

CREATE INDEX idx_sync_outbox_vault_status
    ON sync_outbox(vault_id, status, next_attempt_at_ms);
CREATE INDEX idx_sync_objects_vault_fold
    ON sync_objects(vault_id, base_path_fold_key);
```

### 5.2 外部改名、路径碰撞与三方合并矩阵

1. **路径表示与跨平台碰撞**：
   - 远端始终保留原始展示路径（UTF-8 `/` 分隔、原大小写）。
   - 同时计算确定性比较键 `path_fold_key`（逐段 Unicode NFC 规范化 + 固定大小写折叠），复用 [path_security.rs](../crates/weftleaf-storage/src/path_security.rs) 拒绝保留设备名、尾点/尾空格、绝对路径、`..` 与受保护目录。
   - 当两个不同 `source_id` 折叠后落到同一路径（例如 macOS/Linux 与 Windows 大小写碰撞），**必须同时保留双方字节与 `source_id`**，其中一方以明确后缀提示落盘并进入冲突中心等待用户改名；绝不静默覆盖，也绝不重写 Markdown 内链文本。
2. **外部移动识别**：
   - 应用内重命名直接生成同 `source_id` 的 `put`（改路径）。
   - 外部修改优先取同卷成对 rename 事件并以本机文件 ID 复核（注意外部编辑器常见的“写临时文件+rename 替换”会改变 inode/FileID，单凭文件 ID 变化不得新建 `source_id`）。
   - 离线批量扫描无法区分“复制后删原件”与“移动”或存在相同内容模板时，宁可保留旧墓碑 + 新身份，也不做冒险的启发式合并。
3. **并发冲突决策表**：

| 并发情形 | 客户端处理策略 |
| --- | --- |
| 一端改名、另一端改文（同一 `source_id`） | 基于 `base_path` 与 `base_blob_id` 分别比对，目标路径无冲突时自动组合“新路径 + 新内容”，以最新 `head_version` 重提 |
| 双端修改同一 Markdown（不同段落） | 持有真实祖本 `ancestor_blob_id`、改动区无重叠、且能证明保留原 BOM/逐行换行/末尾换行时，执行客户端三方合并并重新入队提交 |
| 同段冲突 / 混合换行 / 祖本缺失 | 不强行猜测合并；将远端版本按路径更新（或保持本地）并把另一版本写入 `.weftleaf/recovery/`，登记 `recovery_records` 进入冲突中心 |
| 删除遇编辑 / 双端异名 / `.canvas` 或附件双改 | 保留双方完整原始字节（按原扩展名保存，**不得全部写成 `.md`**），进入冲突中心由用户显式解决后再提交新操作 |
| 远端变更到达正在编辑的脏缓冲区 | 不打断当前输入法/光标；标记文档存在远端新版本，在下次保存或冲突横幅中交由三方合并/恢复路径处理 |

### 5.3 同步触发与节流策略（桌面端）

- **上行**：本地保存完成后与 `state.sqlite` 落账同事务入队 Outbox；连续编辑按文档防抖（默认 `3–5s` 合并为单次快照上传，避免每敲一次停顿都打满服务端历史），大附件分片上传与小文本提交走独立并发通道（文本优先）。
- **下行**：连接 `GET /events` SSE 通道，收到 `{ latest_cursor > applied_cursor }` 后立即触发一次 `GET /changes` 补拉；网络重连、窗口重聚焦、系统休眠唤醒立即校准；SSE 不可用时退化为前台短轮询（如 `30s`）+ 后台指数退避加抖动。
- **进程空闲退出兼容**：`weftleafd` 在托盘常驻模式保持同步；非托盘空闲退出时仅等待活跃 Outbox 批次落完即退出，不为纯 SSE 监听或离线积压无限常驻。

---

## 06. Stage 0 前置代码改造清单（接云同步前必须完成）

以下 4 处已在当前代码库核实，需作为第一批代码 PR 优先完成并补全单测：

1. **修复 `source_identity` 活跃路径 / 墓碑 / 改名清理语义**
   - 目标文件：[state_db.rs](../crates/weftleaf-storage/src/state_db.rs#L409-L450)、[state_db.rs](../crates/weftleaf-storage/src/state_db.rs#L622-L655)
   - 改动要求：
     - `get_or_create_source_identity` 不得把 `status = 'deleted'` 的旧墓碑无条件重新激活为同名新文件；路径被删后再新建文件**必须分配新的 `SourceId`**（旧墓碑保留以供同步追溯）。
     - `rename_source_path` 中清理目标路径占用行的 SQL 必须限定 `AND status != 'active'`；若目标路径仍存在活跃 `source_id`，应显式返回路径冲突错误而非静默删除另一活跃记录。
     - 增加跨平台 `path_fold_key`（NFC + 大小写折叠）计算与碰撞检测辅助函数（放 `weftleaf-core`）。
2. **建立独立于 FTS 的 Vault 全量文件扫描与完整性门控**
   - 目标文件：[indexer.rs](../crates/weftleaf-storage/src/indexer.rs#L790-L801)、[watcher.rs](../crates/weftleaf-storage/src/watcher.rs#L170-L186)
   - 改动要求：
     - 同步文件发现范围覆盖 `.md`、`.canvas` 与受支持的本地附件（继续忽略 `.weftleaf/`、`.git/` 与临时备份文件），与 FTS Markdown 索引解耦。
     - 修复 `watcher.rs` 对含点号目录重命名（如 `assets.v2/`）的分流限制，并确保**仅当一次扫描无 I/O 错误、无权限拒绝且 Vault 根目录存在有效挂载标记时，才允许推断文件缺失（生成墓碑）**。
3. **新增下行安全落盘入口（跳过标题自动改名 + 回声过滤）**
   - 目标文件：[storage.rs](../crates/weftleaf-storage/src/storage.rs#L941-L1470)
   - 改动要求：
     - 提供 `apply_remote_bytes(vault_id, source_id, target_path, expected_local_rev, bytes, op_id)`：复用 `operation_journal`、同目录临时文件 `sync_all`、`ReplaceFileW`/POSIX 替换与提交窗口冲突检测，但**严格按远端指定路径与原始字节写入，绝不触发“按首标题自动重命名”**。
     - 记录刚落盘的 `(relative_path, revision)` 短期抑制表，防止 `notify` watcher 回声把下行文件误判为本地新修改再次入队。
4. **补齐非 Windows POSIX 同目录安全原子替换**
   - 目标文件：[win_replace.rs](../crates/weftleaf-storage/src/win_replace.rs#L100-L122)
   - 改动要求：
     - 将跨平台替换层重构为 `safe_replace.rs`：Windows 保持 `ReplaceFileW`，非 Windows（Linux/Android/未来 macOS）实现同目录临时文件 `write + sync_all` → 保留备份 → `rename` → 对父目录 `fsync`，并在单测与后续 Android 真机上验证崩溃恢复语义。

---

## 07. 隐私安全、双域记忆与周边痛点规划

### 7.1 隐私与 E2EE 演进边界
- **一期**：显式开启的可信自托管模式（TLS + 可撤销设备 token + Vault 级 ACL + 防跨库 Blob 探测）；配对界面明示服务器管理员可读数据。
- **二期 E2EE 预留**：协议已内置 `Vault.enc_mode` 且将 `blob_id` 与元数据负载视为不透明值；启用加密库时由每库随机数据密钥封装至授权设备公钥/恢复码，路径与标题进入加密信封、服务端按密文寻址，无需修改核心同步端点。

### 7.2 `VaultKind::Memory`（二期）
- 一期仅同步 `VaultKind::Notes`。
- 二期 `VaultKind::Memory` 复用同一同步通道，但采用独立领域载荷（携带 `MemoryId`、逻辑项目 ID、`MemoryScope`、内容版本、保护开关与证据版本绑定——新内容不得继承旧版核准）；本机仓库绝对路径、本地 AI 客户端绑定与 API 凭据默认不漫游。

### 7.3 同步之外的高优先级产品优化（与同步分阶段落地）
1. **P0 · 离线闪念收件箱**：桌面全局快捷键 + Android 系统分享/快捷入口直写本地 `.md` 与原图，断网可写、联网自动同步。
2. **P0 · 附件空间治理与导入期可选压缩**：设置页分列「本机可清缓存」与「库中原件占用」，提供按大小/重复哈希/疑似孤立引用的可撤销清理；仅在新粘贴/拍照导入时可选客户端压缩，绝不静默改写既有原图。
3. **P1 · 可核对的迁移导入**：完善已有 Markdown 目录原地接入与 `.enex` 导入，输出包含重名/未解析链接的差异报告。
4. **P1 · 可追溯的跨端 AI 记忆漫游与受控 Remote MCP**：先提供移动端只读记忆卡，再开放按 Vault/项目白名单授权的 Remote MCP。

---

## 08. 里程碑与黑盒验收矩阵

### 阶段计划
- **Stage 0**：完成 `ADR-011`、本规范、`WeftLeaf_android` 开发文档，以及第 06 节全部 4 处代码前置改造与单测。
- **Stage 1**：实现 `crates/weftleaf-sync` + `crates/weftleaf-server` + 一键 Docker Compose 部署包 + 黑盒 Conformance Test Suite。
- **Stage 2**：`weftleafd` 接入 `sync_worker`（SSE + Outbox），`weftleaf-desktop` 增加同步配对、冲突恢复中心与附件治理 UI，完成双桌面真机联调。
- **Stage 3**：实现 `crates/weftleaf-mobile-core`（UniFFI + `cargo-ndk`）并与 `WeftLeaf_android` 完成 Android MVP 真机闭环。

### 必过黑盒一致性与故障注入用例（Conformance Suite）
所有测试通过 `base_url` 对真实启动的 `weftleaf-server` 运行（未来任何新后端如 Cloudflare Worker 必须跑通同一套件）：
1. **零丢稿黄金场景**：电脑离线用 Git 移动目录，另一端离线改其中一篇；恢复联网并在**服务端已提交但回包前强杀客户端进程**；重开后仅产生一次有效提交、改名与改文自动收敛、有歧义冲突双方完整落 `.weftleaf/recovery/`，逐字节比对 BOM、混合换行、无末尾换行与附件字节 100% 一致。
2. **并发与幂等**：双端同时提交同一 `expected_head_version` 只有一个成功、另一个收 `409` 并带当前状态；同一 `op_id` 同参重试回放原回执，同号异参被拒 `409`。
3. **零误删防线**：Git 切分支造成 watcher 溢出、拔出外接盘/目录失联、包含点号目录（`assets.v2/`）批量改名、跨平台 NFC/大小写碰撞、bootstrap 翻页期间并发改删、服务端备份恢复换 `vault_epoch`、离线超出游标窗口收到 `410`、上传完成与 GC 并发竞争。
4. **丝滑度压测目标（暂定验收口径，需实机测得后更新）**：
   - 压测样本：10,000 篇 Markdown + 10 GiB 附件。
   - 已有库离线启动至可输入：p95 `≤ 1 s`。
   - 双活跃设备局域网/正常公网小文可见延迟：p95 `≤ 2 s`。
   - 移动端打开笔记列表前自动下载的原附件字节数：`0 B`。
