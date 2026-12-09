# ADR-011：Local-First 云同步协议与 Rust 单容器服务端（PC 端）

- **状态**：已修订并实施（2026-12-07 初版采纳；**2026-12-09 修订：取消 Android/移动端支持，移除 `weftleaf-mobile-core`，云同步与备份仅保留 PC 端**）
- **问题**：Weftleaf 需要在不破坏「本地 Markdown 原文为编辑事实」「零 WebView」「双库隔离」和「外部编辑器/Git 可自由读写 Vault」等既有架构不变量的前提下，为多台 PC 提供可靠的云同步与备份能力，并支持自托管服务端一键部署。
- **决策**：
  - **协议先行（Sync Protocol v1）**：定义 Vault 级单调变更游标 `(vault_epoch, cursor)`、对象级单调版本 `head_version`、幂等提交 `(vault_id, vault_epoch, op_id)` 与原始字节内容寻址（CAS Blob）的最小 10 端点同步协议；采用乐观并发与客户端基于真实祖本的三方合并，无法无损合并的冲突（或 Canvas/附件双改）保留双方原始字节至 `.weftleaf/recovery/`，暂缓全文档 CRDT。
  - **附件生命周期与空间治理**：附件视为带路径与身份的一级文件，零反链绝不作为自动删除依据；桌面端默认完整落盘所有附件，严格区分「本机可清缓存」与「Vault 原件」；大附件走分片断点续传与 Range 下载；服务端采用基于可达根的两阶段宽限期 GC。
  - **服务端采用 Rust 单容器，协议原生兼容未来 Serverless 扩展**：交付 `crates/weftleaf-server`（Rust / Axum + SQLite WAL + 本地文件 CAS，抽象 `BlobStore` 预留 S3）、`amd64/arm64` 单镜像、单 `/data` 持久化卷、`docker-compose.yml` 一键部署、一次性配对码/配对 JSON 及在线一致备份恢复；协议同时兼容 SQLite 事务与 Cloudflare D1 `batch()` 语义，并通过黑盒 Conformance Test Suite 验证。
  - **PC 端同步与备份闭环（取消移动端）**：通过 `crates/weftleaf-sync` 为桌面端 `weftleafd` 提供自托管 Sync Protocol v1 与标准 WebDAV 双向同步（两者互斥），并提供本地目录 / WebDAV ZIP64 备份与恢复。原规划的 Android/iOS 原生客户端及 `crates/weftleaf-mobile-core`（UniFFI）已于 2026-12-09 明确取消并从主仓移除，不再承担跨端 FFI 封装与移动端构建维护成本。
  - **隐私、E2EE 与双域边界**：一期同步 `VaultKind::Notes`，采用用户显式开启的可信自托管模式（TLS、可撤销设备凭据、Vault 级 ACL 防跨库探测），协议层预留 `enc_mode` 与不透明 `blob_id`/元数据信封以支持二期按 Vault 开启 E2EE；`VaultKind::Memory` 二期复用同一传输通道但采用独立领域契约，本机路径与本地 AI 客户端绑定默认不漫游。
- **替代方案**：
  - 照搬 Cloud-First / DB-Authoritative 架构（以云端 JSON 为权威并反向生成本地 `.md`）：违背 Weftleaf 原文保真与外部编辑器/Git 兼容的根基。
  - 首发同时维护 Rust Docker 与 Cloudflare TS 两套服务端：初期双倍承担迁移、恢复与并发测试负担，拖慢首轮闭环。
  - 维持 Android/移动端 UniFFI 壳与独立仓：在产品范围收敛至 PC 优先后，持续维护移动端 FFI、签名发布与真机适配收益不足，改为聚焦 PC 端自托管同步、WebDAV 同步与本地/WebDAV 备份体验。
- **影响**：
  - 接云端前先完成 Stage 0 的 4 处本地存储前置改造（`source_identity` 活跃/墓碑与同名重建语义、改名清理 SQL 限定、同步扫描覆盖 Canvas 与附件、下行落盘跳过按标题自动改名以及跨平台同目录安全原子替换）。
  - 主仓移除 `crates/weftleaf-mobile-core`、`uniffi`、`qrcode` 及 `[profile.release-mobile]`，所有本地写入权威继续严格收口于 `weftleafd`。
- **回退/重评条件**：
  - 若后续出现“无 VPS/NAS 的普通用户一键零成本开通”成为最高优先级增长诉求，则基于同一 Sync Protocol v1 与黑盒一致性测试集补充薄 Cloudflare Workers (D1 + R2) 服务端实现。
  - 若未来出现明确的实时协同编辑（多光标、字符级同屏协作）需求，再独立评估文档级 CRDT 扩展。
