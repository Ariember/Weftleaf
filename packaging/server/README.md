# Weftleaf Sync Server (`weftleaf-server`) 一键部署指南

`weftleaf-server` 是 Weftleaf（笺织）`Sync Protocol v1` 的单容器 Rust/Axum 自托管服务端，使用单个 `/data` 持久化卷保存 SQLite（`WAL` + `synchronous=FULL`）、实例根密钥 `server.key` 与内容寻址 Blob 文件。

> **信任模型说明（`plain_v1` 一期）**：当前一期为显式开启的**可信自托管模式**（TLS 传输 + 一次性配对码 + 可撤销设备 Token + Vault 级 ACL 防跨库探测）。服务端管理员在物理/容器层面可读内容；配对时客户端会明确提示。协议已预留 `enc_mode` 与不透明 `blob_id`，二期将在此基础上扩展客户端 E2EE。

## 1. 一键启动

### 使用 GHCR 预构建多架构镜像（推荐，支持 `linux/amd64` 与 `linux/arm64`，免本机编译）

发布版本标签（如 `v0.2.0` 或 `server-v0.2.0`）由 GitHub Actions 自动构建并推送至 GitHub Container Registry（GHCR）：

```bash
export WEFTLEAF_SERVER_IMAGE="ghcr.io/ariember/weftleaf-server:latest"
export WEFTLEAF_PUBLIC_URL="https://sync.your-domain.com"
mkdir -p packaging/server/data
docker compose -f packaging/server/docker-compose.yml pull
docker compose -f packaging/server/docker-compose.yml up -d --no-build
```

> 生产环境建议将 `latest` 固定为具体语义化版本标签（如 `ghcr.io/ariember/weftleaf-server:0.2.0`）。

### 从源码一键本地构建启动

### Linux / NAS / VPS

```bash
export WEFTLEAF_PUBLIC_URL="https://sync.your-domain.com"
bash packaging/server/install.sh
```

### Windows（Docker Desktop）

```powershell
.\packaging\server\install.ps1 -PublicUrl "https://sync.your-domain.com"
```

默认仅绑定宿主机回环 `127.0.0.1:8787`，请配合 Caddy、Nginx 或 Tailscale Serve 提供 HTTPS：

```caddyfile
sync.your-domain.com {
    reverse_proxy 127.0.0.1:8787 {
        flush_interval -1
    }
}
```

> `flush_interval -1` 确保 `/v1/vaults/{vault_id}/events` SSE 唤醒通道实时透传而不被反代缓冲。

## 2. 常用运维命令

### 签发一次性设备配对码与二维码

```bash
docker exec -it weftleaf-server weftleaf-server pair \
  --vault Notes \
  --create-if-missing \
  --ttl 10m \
  --public-url https://sync.your-domain.com \
  --qr
```

### 查看与撤销已配对设备

```bash
docker exec weftleaf-server weftleaf-server device list
docker exec weftleaf-server weftleaf-server device revoke --device-id <device_id>
```

### 在线一致备份与恢复演练

> 严禁在服务运行时直接 `cp /data/server.sqlite`（会丢 WAL 或破坏一致性）。请始终使用内置 `backup` / `restore` 命令：

```bash
# 在线一致备份（使用 SQLite Online Backup API + server.key + 全部活跃 Blob）
docker exec weftleaf-server weftleaf-server backup --out /data/backups/2026-12-07

# 恢复备份（先停止 serve 容器；恢复会自动校验全部活跃 Blob BLAKE3 并强制轮换 vault_epoch）
docker compose stop weftleaf-server
docker compose run --rm --no-deps weftleaf-server restore --from /data/backups/2026-12-07
docker compose start weftleaf-server
```

### 两阶段安全垃圾回收（GC）

```bash
# 仅标记不可达 Blob（默认宽限期 72 小时）
docker exec weftleaf-server weftleaf-server gc --mark-only

# 标记并清理超过宽限期的不可达 Blob（绝不删除活跃对象、保留窗口历史或活跃分片上传）
docker exec weftleaf-server weftleaf-server gc --grace-secs 259200
```
