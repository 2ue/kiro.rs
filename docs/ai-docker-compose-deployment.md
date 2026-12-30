# Kiro.rs Docker Compose 部署文档（给 AI 执行）

> **权威警告（2026-07-12）：** 本文档仅是旧系统/当前已发布版本的运维参考。目标系统改造以 `docs/plantree/plans/system-architecture-modernization/` 及已接受的 ADR 001、003-014 为准；本文档不是目标部署运行手册。下文中的 `latest` 和 `0.0.19` 仅为历史示例，不得作为最终候选版本的发布身份、部署依据或验收证据。

本文档用于让 AI 或自动化脚本按 Docker Compose 方式部署 Kiro.rs。所有解释使用中文；JSON 字段名、环境变量名、命令参数保持真实名称，便于直接复制执行。

## 1. 部署目标

部署后提供这些入口：

| 入口 | 说明 |
| --- | --- |
| `http://服务器地址:8990/v1` | 默认 high-cache Anthropic 兼容接口 |
| `http://服务器地址:8990/cc/v1` | Claude Code 兼容接口，保持 `/cc` 独立 usage 上报策略 |
| `http://服务器地址:8990/ha/v1` | high-cache 接口，默认只改写 input 上报 |
| `http://服务器地址:8990/na/v1` | no-cache usage 上报接口，默认只保留真实上游 cache usage |
| `http://服务器地址:8990/ui` | 管理后台 |

当前版本以 PgSQL + Redis 为必需依赖：

| 组件 | 用途 |
| --- | --- |
| PgSQL | 运行配置、凭据、凭据运行态、凭据统计、usage 记录、模型价格 |
| Redis | 会话绑定、临时冷却、本地限流、并发 lease、跨实例 Token 刷新锁、余额查询缓存 |

## 2. 前置条件

目标机器需要具备：

- Docker
- Docker Compose v2（命令是 `docker compose`）
- 能访问镜像仓库 `ghcr.io/2ue/kiro-rs`
- 能访问 Kiro 上游服务

检查命令：

```bash
docker --version
docker compose version
```

## 3. 目录结构

建议部署目录：

```text
/opt/kiro-rs/
├── docker-compose.yml
└── config/
    └── config.json
```

创建目录：

```bash
mkdir -p /opt/kiro-rs/config
cd /opt/kiro-rs
```

## 4. docker-compose.yml

在 `/opt/kiro-rs/docker-compose.yml` 写入：

```yaml
services:
  kiro-rs-postgres:
    image: postgres:18-alpine
    container_name: kiro-rs-postgres
    environment:
      POSTGRES_DB: ${KIRO_RS_POSTGRES_DB:-kiro_rs}
      POSTGRES_USER: ${KIRO_RS_POSTGRES_USER:-kiro_rs}
      POSTGRES_PASSWORD: ${KIRO_RS_POSTGRES_PASSWORD:-change-me}
    volumes:
      - kiro-rs-postgres-data:/var/lib/postgresql
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U ${KIRO_RS_POSTGRES_USER:-kiro_rs} -d ${KIRO_RS_POSTGRES_DB:-kiro_rs}"]
      interval: 10s
      timeout: 5s
      retries: 10
    restart: unless-stopped

  kiro-rs-redis:
    image: redis:7-alpine
    container_name: kiro-rs-redis
    command: ["redis-server", "--appendonly", "yes"]
    volumes:
      - kiro-rs-redis-data:/data
    healthcheck:
      test: ["CMD", "redis-cli", "ping"]
      interval: 10s
      timeout: 5s
      retries: 10
    restart: unless-stopped

  kiro-rs:
    image: ${KIRO_RS_IMAGE:-ghcr.io/2ue/kiro-rs}:${KIRO_RS_VERSION:-latest}
    container_name: kiro-rs
    depends_on:
      kiro-rs-postgres:
        condition: service_healthy
      kiro-rs-redis:
        condition: service_healthy
    environment:
      KIRO_RS_POSTGRES_URL: postgres://${KIRO_RS_POSTGRES_USER:-kiro_rs}:${KIRO_RS_POSTGRES_PASSWORD:-change-me}@kiro-rs-postgres:5432/${KIRO_RS_POSTGRES_DB:-kiro_rs}
      KIRO_RS_POSTGRES_MIGRATE_ON_START: ${KIRO_RS_POSTGRES_MIGRATE_ON_START:-true}
      KIRO_RS_REDIS_URL: redis://kiro-rs-redis:6379/0
    ports:
      - "${KIRO_RS_PORT:-8990}:8990"
    volumes:
      - ./config:/app/config
    extra_hosts:
      - "host.docker.internal:host-gateway"
    healthcheck:
      test: ["CMD-SHELL", "wget -q -O /dev/null http://127.0.0.1:8990/readyz || exit 1"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 20s
    stop_grace_period: 60s
    logging:
      driver: json-file
      options:
        max-size: "100m"
        max-file: "5"
    restart: unless-stopped

volumes:
  kiro-rs-postgres-data:
  kiro-rs-redis-data:
```

应用服务的三项设置：

- `healthcheck` 用 `/readyz`：除了 PgSQL、Redis 连通性，还检查调度是否在推进。有请求在排队、但 60 秒内没有任何请求拿到账号时返回 503，容器显示为 unhealthy。只检查端口（`nc -z`）发现不了这种情况。
- `stop_grace_period: 60s`：docker 默认 10 秒后强杀，短于应用 30 秒的优雅退出。应用收到 SIGTERM 时会先释放自己在 Redis 中的并发占用；即使被强杀，其他实例或重启后的新实例也会在约 30 秒内回收。
- `logging` 限制单个日志文件大小并保留多个文件。不要在升级时删除旧容器日志，事故排查需要它们。

PostgreSQL 18 官方镜像默认使用版本化的数据目录，compose 中挂载父目录
`/var/lib/postgresql`，不要继续把数据卷直接挂到旧路径
`/var/lib/postgresql/data`。如果你已经用 PostgreSQL 16 跑过生产数据，
不要直接把同一个旧数据卷换成 18 镜像启动；需要先备份并通过 dump/restore
或官方 pg_upgrade 流程完成大版本升级。

可配置环境变量：

| 变量名 | 默认值 | 控制什么 |
| --- | --- | --- |
| `KIRO_RS_IMAGE` | `ghcr.io/2ue/kiro-rs` | 控制使用哪个镜像仓库。一般不需要改。 |
| `KIRO_RS_VERSION` | `latest` | 控制镜像版本。生产建议固定为具体版本，例如 `0.0.19`。 |
| `KIRO_RS_PORT` | `8990` | 控制宿主机暴露端口。容器内端口固定是 `8990`。 |
| `KIRO_RS_POSTGRES_DB` | `kiro_rs` | 控制 PgSQL 数据库名。 |
| `KIRO_RS_POSTGRES_USER` | `kiro_rs` | 控制 PgSQL 用户名。 |
| `KIRO_RS_POSTGRES_PASSWORD` | `change-me` | 控制 PgSQL 密码，生产必须改成强密码。 |
| `KIRO_RS_POSTGRES_MIGRATE_ON_START` | `true` | 覆盖 `postgres.migrateOnStart`；生产升级必须保持 `true`，除非已经通过其它维护流程完成当前镜像要求的 schema 迁移。启动迁移只做轻量 schema 补齐和小表修复，不会自动扫描历史 `usage_records`。 |
| `KIRO_RS_POSTGRES_COMPRESS_USAGE_ROLLUPS_ON_START` | 配置文件默认值 | 覆盖已废弃的兼容字段 `postgres.compressUsageRollupsOnStart`。必须保持 `false`，设置为 `true` 会在连接数据库前拒绝启动。历史 rollup 压缩通过 `maintenance usage-rollup-compression` 执行，操作步骤见下文。 |

固定版本启动示例：

```bash
KIRO_RS_VERSION=0.0.19 KIRO_RS_POSTGRES_PASSWORD='替换成强密码' docker compose up -d
```

如果宿主机想用 `9022` 端口：

```bash
KIRO_RS_PORT=9022 KIRO_RS_VERSION=0.0.19 KIRO_RS_POSTGRES_PASSWORD='替换成强密码' docker compose up -d
```

## 5. config.json

在 `/opt/kiro-rs/config/config.json` 写入下面内容，并按实际情况修改密钥：

```json
{
  "postgres": {
    "url": "postgres://kiro_rs:change-me@kiro-rs-postgres:5432/kiro_rs"
  },
  "redis": {
    "url": "redis://kiro-rs-redis:6379/0"
  },
  "host": "0.0.0.0",
  "port": 8990,
  "apiKey": "sk-kiro-rs-change-me",
  "apiKeys": [],
  "adminApiKey": "sk-admin-change-me",
  "payloadGuardEnabled": true,
  "payloadGuardMaxBytes": 460800,
  "payloadGuardKiroMaxWeight": 1300000,
  "payloadGuardTrimHistory": true,
  "payloadShaping": {
    "enabled": true,
    "truncateHistoricalToolResults": true,
    "historicalToolResultMaxChars": 8000,
    "discardHistoricalThinking": true,
    "compressToolDefinitions": true,
    "toolDefinitionsBudgetBytes": 20000,
    "webFetchTrimEnabled": true,
    "webFetchBodyMaxChars": 12000,
    "fitCurrentPayloadToBudget": false,
    "truncateCurrentToolResults": false,
    "currentToolResultMaxChars": 80000,
    "truncateCurrentUserContent": false,
    "currentUserContentMaxChars": 120000,
    "truncateCurrentDocuments": false,
    "currentDocumentMaxChars": 80000,
    "truncateCurrentImages": false,
    "currentImagesMaxBytes": 180000
  }
}
```

关键说明：

- Docker 部署时 `host` 必须是 `0.0.0.0`，否则宿主机端口映射后可能访问不到服务。
- Compose 会通过 `KIRO_RS_POSTGRES_URL` 和 `KIRO_RS_REDIS_URL` 注入数据库连接地址；文件里的 `postgres.url` 和 `redis.url` 也可以保留，主要用于本地或非 Compose 场景。
- 未写出的配置会使用内置默认值。首次启动导入 PgSQL 后，可以在后台配置页热更新调度、payload 防护、高缓存模拟和路径级 usage 上报策略。
- 首次启动时，如果 PgSQL 没有运行配置，服务会从 `config.json` 导入。服务启动不读取任何凭据文件，凭据在启动后通过管理后台导入。
- 导入后运行配置、凭据状态、Token 刷新结果、失败计数、预热状态、调度统计、usage 记录、模型价格都以 PgSQL 为准。
- 会话粘性绑定、同会话软失败计数、上游瞬态错误冷却、本地 RPM 限流、单凭据并发 lease 和跨实例 Token 刷新锁都以 Redis 为准。

## 6. 导入凭据

服务启动后打开管理后台 `/ui`，用 `adminApiKey` 登录，在账号页导入凭据（支持 JSON、JSONL、`ksk_xxx|region` 文本和 KAM 导出文件）。导入时会先刷新一次 Token 验证凭据，再写入 PgSQL。

也可以直接调用管理接口：

```bash
# 单个 OAuth 凭据
curl http://127.0.0.1:8990/api/admin/credentials \
  -H "Content-Type: application/json" \
  -H "x-api-key: <adminApiKey>" \
  -d '{"refreshToken": "替换成你的 refresh token", "authMethod": "social", "priority": 0}'

# 批量导入；duplicateMode=skip 会跳过已存在的凭据
curl http://127.0.0.1:8990/api/admin/credentials/import \
  -H "Content-Type: application/json" \
  -H "x-api-key: <adminApiKey>" \
  -d '{
    "duplicateMode": "skip",
    "continueOnError": true,
    "credentials": [
      {"refreshToken": "替换成第一个 refresh token", "authMethod": "social", "priority": 0},
      {"kiroApiKey": "ksk_xxxxxxxx", "authMethod": "api_key", "priority": 10}
    ]
  }'
```

只使用一个 Kiro API Key 时，可以在 Compose 的环境变量里设置 `KIRO_API_KEY`，服务启动时自动导入（已存在时跳过）。

## 7. 配置项中文说明

### 数据库和缓存

| 字段名 | 建议值 | 控制什么 |
| --- | --- | --- |
| `postgres.url` | Compose 自动注入 | 控制 PgSQL 连接地址。服务必须能连接 PgSQL 才能启动。 |
| `postgres.maxConnections` | `10` | 控制 PgSQL 连接池最大连接数。 |
| `postgres.migrateOnStart` | `true` | 控制启动时是否自动创建或升级数据库表。生产升级必须保持开启，或使用 `KIRO_RS_POSTGRES_MIGRATE_ON_START=true` 覆盖挂载配置；当前二进制会在启动时校验所需 schema，旧/半迁移 schema 会拒绝启动。启动迁移只做轻量 schema 补齐和小表修复，不会自动扫描历史 `usage_records`。 |
| `postgres.compressUsageRollupsOnStart` | `false` | 已废弃的兼容字段，必须保持 `false`。设置为 `true` 会在连接数据库前拒绝启动。需要压缩历史 rollup 时，先停止并排空所有网关实例，再执行 `maintenance usage-rollup-compression`，操作步骤见下文。 |
| `redis.url` | Compose 自动注入 | 控制 Redis 连接地址。服务必须能连接 Redis 才能启动；会话绑定、临时冷却、限流、并发占用、刷新锁和余额缓存都写入 Redis。 |
| `redis.keyPrefix` | `kiro_rs:prod` | 控制 Redis key 前缀，用于和同一个 Redis 中的其他业务隔离。 |

升级沿用原 PostgreSQL 数据库、数据卷和 Redis `keyPrefix`。数据库已有运行配置会在启动时加载，挂载配置主要提供数据库连接和首次初始化所需的参数。新版请求筛查相对 `0.0.321` 增加会话历史查询索引，启动迁移会自动创建，旧账号、审查记录和会话标记继续保留。该索引使用普通 `CREATE INDEX`，已有大表可能产生锁等待并延长启动时间。

回滚前保留升级前的 PostgreSQL 备份及 `runtime_config` 内容。`0.0.321` 无法解析新版非空 `moderationStages`、已开启的 `observeOnly`、`requireDownstreamUser`、`matchHistoryPrefix` 或新增收费原因。保存这些配置后回滚应用，需要同时恢复旧版可解析的运行配置。历史裸 UUID 封控在新版带有下游用户身份的请求中按新命名空间查询，原记录保留。

#### Usage 历史数据维护

普通升级只需要：

```bash
docker compose pull
docker compose up -d
```

默认启动迁移不会回填历史 `usage_records`，也不会在大表上无条件创建缺失索引。如果历史 usage 表很大且缺少 usage/rollup 索引，服务会跳过启动创建并写出 warning。需要补齐时，应在低峰期手动运行：

```bash
docker compose run --rm kiro-rs ./kiro-rs -c /app/config/config.json maintenance usage-indexes
```

如果需要显式回填旧版本成本字段，可在低峰期手动运行：

```bash
docker compose run --rm kiro-rs ./kiro-rs -c /app/config/config.json maintenance usage-legacy-cost-backfill
```

如果需要压缩历史 usage rollup 小桶，可在低峰期手动运行：

```bash
docker compose run --rm kiro-rs ./kiro-rs -c /app/config/config.json maintenance usage-rollup-compression
```

这些维护命令都不应作为普通版本升级的必需步骤。运行前建议先做 PostgreSQL 备份，并监控 PgSQL CPU、IO、WAL 和锁等待。

### 基础监听和认证

| 字段名 | 建议值 | 控制什么 |
| --- | --- | --- |
| `host` | Docker 中用 `0.0.0.0` | 控制服务监听地址。 |
| `port` | `8990` | 控制容器内服务端口。 |
| `apiKey` | 强随机字符串 | 主客户端密钥，控制调用 `/v1`、`/cc/v1`、`/ha/v1`、`/na/v1` API。历史兼容字段。 |
| `apiKeys` | `[]` 或额外强随机字符串数组 | 额外客户端密钥列表；实际生效集合为 `apiKey + apiKeys`，管理后台设置页可新增、替换、删除。 |
| `adminApiKey` | 强随机字符串 | 控制管理后台和 `/api/admin/*` 的认证密钥。 |
| `tlsBackend` | `rustls` | 控制 HTTP 客户端 TLS 实现。Docker 镜像推荐 `rustls`。 |

### Kiro 上游环境模拟

| 字段名 | 建议值 | 控制什么 |
| --- | --- | --- |
| `region` | `us-east-1` | 控制默认 Kiro 区域。未单独配置 `authRegion` / `apiRegion` 时会用它。 |
| `authRegion` | 可不填 | 控制刷新 OAuth / IdC Token 的区域。 |
| `apiRegion` | 可不填 | 控制请求 Kiro API 的区域。 |
| `kiroVersion` | `0.11.107` | 控制请求上游时模拟的 Kiro IDE 版本。 |
| `nodeVersion` | `22.22.0` | 控制请求上游时模拟的 Node 版本。 |
| `machineId` | 可不填 | 控制全局机器 ID。通常建议让系统根据每个凭据自动派生。 |
| `systemVersion` | 可不填 | 控制请求上游时模拟的系统版本。 |

### 凭据调度

| 字段名 | 建议值 | 控制什么 |
| --- | --- | --- |
| `loadBalancingMode` | `priority` | 控制多凭据调度方式。`priority` 先用满优先级最高的一档，满了立刻降到下一档；`balanced` 也按优先级排序，但不限定只用首选档。 |
| `credentialRpm` | `null` | 控制每个凭据的本地请求速率限制。`null` 或 `0` 表示关闭。 |
| `credentialMaxConcurrentRequests` | `0` | 控制每个凭据最多同时处理多少个请求。`0` 表示不限制。 |
| `credentialTransientCooldownSecs` | `10` | 控制上游临时错误但没有 `Retry-After` 时，单个凭据临时冷却多少秒。 |
| `credentialMaxCooldownSecs` | `300` | 控制临时冷却最长秒数。 |
| `credentialDispatchMaxWaitSecs` | `60` | 控制单个请求最多排队等待凭据可调度多久。`0` 表示不限制。过长会让过载时请求一直挂起。 |
| `credentialSessionMaxConcurrentRequests` | `0` | 控制同一会话在单个凭据上最多同时跑几个请求，`0` 表示等于凭据上限。 |
| `credentialInFlightLeaseMaxSecs` | `900` | 控制单个并发占用超过多久未活跃时自动释放。 |
| `credentialWarmupRequests` | `3` | 控制新凭据预热剩余请求数，每次真实请求成功减 1；号池较大时建议 20–30，让爬坡更平滑。预热不会伪造成功次数。 |
| `credentialWarmupSelectionPercent` | `5` | 预热起始比例：新凭据起步流量 = 同档位就绪凭据平均流量 × 该百分比，随预热进度线性升到 100%。只在就绪凭据有余量时限流，就绪凭据全满时预热凭据照常接溢出流量。所有负载均衡模式都生效。 |
| `credentialWarmupMaxSelectionPercent` | `50` | 所有预热凭据合计最多承接的近期流量比例；就绪凭据很少时自动放宽，避免就绪凭据被压到公平份额 2 倍以上。 |
| `defaultEndpoint` | `ide` | 控制凭据未单独指定 `endpoint` 时走哪个协议端点；内置 `ide`、`cli`、`codewhisperer`、`amazonq`、`runtime`。 |
| `kiroEndpointFallbackEnabled` | `false` | 启用推理请求的同账号协议端点故障转移；仅传输错误和 502/503/504 生效，候选端点须支持当前账号认证类型。 |
| `kiroEndpointFallbackOrder` | `codewhisperer, amazonq, runtime` | 同账号端点候选顺序；primary 仍由凭据 `endpoint` 或 `defaultEndpoint` 决定。 |
| `kiroUpstreamRegionRotationEnabled` | `false` | 启用推理请求的 `us-east-1` / `eu-central-1` Region 重试，独立于协议端点 fallback。 |
| `kiroRegionProfileArnMismatchAllowed` | `false` | 允许带 Profile ARN 的请求进入 ARN Region 不匹配的备用 Region；无 Profile ARN 的账号仍可按 Region 开关轮换。 |
| `kiroVersionAutoSyncEnabled` | `false` | 每 12 小时发现官方版本 candidate，不自动改变 active。管理后台支持立即检查、显式 apply、pin 和 rollback；active 单独持久化并广播到其他实例。 |

### 上游请求体防护

| 字段名 | 建议值 | 控制什么 |
| --- | --- | --- |
| `payloadGuardEnabled` | `true` | 是否在发送上游前启用 payload 协议修复和体积守卫。 |
| `payloadGuardMaxBytes` | `460800` | 兼容的本地 byte soft target 和按大小处理总开关；`0` 表示不按大小整形或裁剪，但仍执行 payload 协议修复。Kiro local path 的真实体积判断使用下面的 weighted 字段。 |
| `payloadGuardKiroMaxWeight` | `1300000` | Kiro local path 的字符集加权目标：ASCII 字符计 `1`，非 ASCII 字符计 `8`。该值来自上游黑盒实测，仍应按当前 endpoint/model/account 做低风险 fixture 验证。 |
| `payloadGuardTrimHistory` | `true` | Kiro weighted 或其它兼容 payload 预算超出时是否裁剪最旧历史；关闭后仍超预算会标记后透传给上游。 |
| `payloadShaping.enabled` | `true` | 超出本地预算时先执行历史内容和 tools 低风险整形。 |
| `payloadShaping.truncateHistoricalToolResults` | `true` | 对普通历史 `tool_result` 做头尾保留截断；默认上限 `8000` 字符。 |
| `payloadShaping.discardHistoricalThinking` | `true` | 移除旧 assistant 历史中的 `<thinking>` 块。 |
| `payloadShaping.compressToolDefinitions` | `true` | tools 超过 `20000` JSON 字节后压缩描述和 schema 注释，不删除结构语义字段；`toolDefinitionsBudgetBytes=0` 表示关闭工具定义预算压缩。 |
| `payloadShaping.webFetchTrimEnabled` | `true` | 对历史 WebFetch 内容去噪；默认正文预算 `12000` 字符。 |
| `payloadShaping.fitCurrentPayloadToBudget` | `false` | 是否在历史裁剪后仍超预算时自动启用当前 tool_result、当前文本、当前 document 和当前图片兜底裁剪。 |
| `payloadShaping.truncateCurrentToolResults` | `false` | 是否允许在仍超预算时截断当前合法 `tool_result`；默认关闭。 |
| `payloadShaping.currentToolResultMaxChars` | `80000` | 单个当前 `tool_result` 的头尾保留字符预算。 |
| `payloadShaping.truncateCurrentUserContent` | `false` | 是否允许在仍超预算时截断当前 user content；包含 document 标签时会保留文档块并只裁文档外侧文本。 |
| `payloadShaping.currentUserContentMaxChars` | `120000` | 当前纯文本 user content 的头尾保留字符预算。 |
| `payloadShaping.truncateCurrentDocuments` | `false` | 是否允许在仍超预算时截断当前 `<document>` 块正文，并保留 document 标签。 |
| `payloadShaping.currentDocumentMaxChars` | `80000` | 单个当前 document 正文的头尾保留字符预算。 |
| `payloadShaping.truncateCurrentImages` | `false` | 是否允许在仍超预算时丢弃当前图片；图片不会本地重编码压缩。 |
| `payloadShaping.currentImagesMaxBytes` | `180000` | 当前 images 数组允许保留的 JSON 字节预算。 |

默认不会截断当前 user message、当前合法 `tool_result`、当前 PDF/document 或当前图片。如果显式打开 `fitCurrentPayloadToBudget` 或具体当前内容截断项，服务会在历史整形和旧历史裁剪后仍超出 `payloadGuardMaxBytes` 时，按最终序列化后的 Kiro JSON body 字节数循环收缩当前内容，直到低于配置预算或没有可继续处理的内容。若仍超出预算，服务记录 `still_oversized=true` 并透传请求，由 Kiro 返回真实错误。

### 路径缓存行为

路径缓存模式是固定的，不再通过配置切换：

| 路径 | 行为 |
| --- | --- |
| `/v1/messages` | 高缓存模式。 |
| `/cc/v1/messages` | 高缓存模式，默认只由 `/cc` 路径覆盖项改写下游 input 和 cache write 上报。 |
| `/ha/v1/messages` | 高缓存模式，默认只由 `/ha` 路径覆盖项改写下游 input 上报。 |
| `/na/v1/messages` | 高缓存路由，默认由 `/na` 路径覆盖项关闭本地模拟 cache usage 补足，只保留真实上游 cache usage。 |

### 高缓存模拟和 usage 上报

| 字段名 | 建议值 | 控制什么 |
| --- | --- | --- |
| `promptCacheTargetReadRatio` | `0.98` | 控制高缓存模拟中 cache read 的目标比例中心。实际会自然浮动。 |
| `promptCacheTokenScale` | `1.6` | 控制高缓存模拟时 total input 的放大倍数。 |
| `promptCacheMaxSimulatedInputTokens` | `300000` | 控制模拟 total input 的上限。 |
| `promptCacheCapJitterMinTokens` | `12000` | 控制触顶时 soft-cap 最小扣减值。 |
| `promptCacheCapJitterMaxTokens` | `24000` | 控制触顶时 soft-cap 最大扣减值。 |
| `promptCacheScaleMinInputTokens` | `20000` | 控制基础输入达到多少 token 后才启用放大。 |
| `reportedUsage.default` | input/output 原始值，cache read/write 保留计算值 | 控制所有路径的默认 input、output、cache read、cache write 上报方式。 |
| `reportedUsage.pathOverrides` | `/na`、`/cc`、`/ha` | 控制路径前缀覆盖策略。每个前缀独立配置，最长前缀优先。 |
| `finalCacheReadMaxTokens` | `700000` | 单个路径最终上报的 `cache_read_input_tokens` 上限，在 input 差值转入 cache read 后兜底裁剪。 |
| `finalCacheReadJitterMinTokens` / `finalCacheReadJitterMaxTokens` | `0` | 最终读取缓存上限的确定性扣减范围，默认不波动。 |
| `finalCacheCreationMaxTokens` | `400000` | 单个路径最终上报的 `cache_creation_input_tokens` 上限，在 input 差值转入 cache write 后兜底裁剪。 |
| `finalCacheCreationJitterMinTokens` / `finalCacheCreationJitterMaxTokens` | `20000` / `45000` | 最终写入缓存上限的确定性扣减范围；有效上限不会高于 `finalCacheCreationMaxTokens`。 |
| `mode: "preserve"` | 默认用于 cache read/write | 保留本地 high-cache 计算后的字段值。 |
| `mode: "raw"` | 默认用于 input/output | 使用请求和上游响应的原始字段值，不使用本地 high-cache 放大后的值。 |
| `mode: "sample-max"` | input 可用 | 把字段采样到 `maxTokens` 以内，数值自然浮动，不固定到上限。 |
| `mode: "sample-target"` | cache write 可用 | 按 `targetTokens` 和 `normalMaxMultiplier` 生成自然分布。 |
| `moveDeltaToCacheRead` | input 建议 `true` | input 被压低的差值转入 cache read，只改变下游上报外观。 |

本地高缓存模拟按实际解析后的上游模型判断 prompt cache 能力和最小缓存长度。Anthropic prompt caching 支持 active Claude 模型；Haiku 不是无缓存模型，但 Haiku 4.5 的最小可缓存长度是 4096 tokens，Haiku 3.5 是 2048 tokens。低于模型最小长度时本地不会模拟 cache creation/read。

### Usage 记录和模型价格

| 字段名 | 建议值 | 控制什么 |
| --- | --- | --- |
| `usageRecordLimit` | `5000` | 控制内存中最多保留多少条最近请求记录；完整 usage 记录写入 PgSQL。 |
| `highCacheThreshold` | `10000` | 控制后台统计中“高缓存请求”的判定阈值。 |

模型价格目录会在服务启动时自动初始化，也可以在后台手动同步。价格只用于统计和展示，价格同步失败不会影响凭据调度和模型调用。

## 8. 启动和检查

启动：

```bash
cd /opt/kiro-rs
KIRO_RS_VERSION=0.0.19 KIRO_RS_POSTGRES_PASSWORD='替换成强密码' docker compose up -d
```

查看状态：

```bash
docker compose ps
docker compose logs -f kiro-rs
```

验证模型列表：

```bash
curl http://127.0.0.1:8990/v1/models \
  -H 'x-api-key: sk-kiro-rs-change-me'
```

验证消息接口：

```bash
curl http://127.0.0.1:8990/v1/messages \
  -H 'content-type: application/json' \
  -H 'x-api-key: sk-kiro-rs-change-me' \
  -d '{
    "model": "claude-sonnet-4-5",
    "max_tokens": 128,
    "messages": [{"role": "user", "content": "hello"}]
  }'
```

## 9. 管理后台

浏览器打开：

```text
http://服务器地址:8990/ui
```

输入 `adminApiKey` 登录。后台入口是 `/ui`，通过 `/api/admin/*` 接口管理凭据、测试凭据模型调用、查看余额、查看 usage 记录、修改运行配置、同步模型价格和导出凭据。

## 10. 数据持久化和备份

当前版本以 PgSQL + Redis 为持久化核心：

| 位置 | 控制什么 |
| --- | --- |
| PgSQL `runtime_config` | 运行配置。首次可从 `config.json` 导入，之后后台修改写入这里。 |
| PgSQL `credentials` | 凭据列表、禁用状态、刷新后的 Token、优先级等。通过管理后台导入。 |
| PgSQL `credential_runtime_state` | 凭据失败计数、刷新失败计数、禁用原因、预热剩余次数。 |
| PgSQL `credential_stats` | 凭据成功次数、最后使用时间等调度统计。 |
| PgSQL `usage_records` | 请求级 usage 记录、错误详情、模型计价结果。 |
| PgSQL `model_pricing` | 模型价格同步结果。 |
| Redis | 会话粘性绑定、同会话软失败计数、临时冷却、本地限流、并发 lease、Token 刷新锁、余额查询缓存。 |
| `config/config.json` | 首次导入和数据库连接配置。 |

备份时至少备份 PgSQL 数据卷，以及首次导入用的：

```text
config/config.json
```

凭据可以在管理后台导出备份。

## 11. 停止、重启、升级

停止：

```bash
cd /opt/kiro-rs
docker compose down
```

重启：

```bash
cd /opt/kiro-rs
docker compose restart kiro-rs
```

升级版本：

```bash
cd /opt/kiro-rs
KIRO_RS_VERSION=0.0.19 KIRO_RS_POSTGRES_PASSWORD='替换成强密码' docker compose pull
KIRO_RS_VERSION=0.0.19 KIRO_RS_POSTGRES_PASSWORD='替换成强密码' docker compose up -d
```

## 12. 常见问题

### 服务启动失败并提示连接 PgSQL 或 Redis 失败

先看容器状态：

```bash
docker compose ps
docker compose logs kiro-rs-postgres
docker compose logs kiro-rs-redis
docker compose logs kiro-rs
```

确认 `KIRO_RS_POSTGRES_PASSWORD` 在启动命令、数据库容器和应用容器中一致。

### 修改 config.json 后为什么不生效

首次导入后，运行配置以 PgSQL `runtime_config` 为准。后续请在管理后台修改配置；如果要重新从文件导入，需要清空数据库中的运行配置，谨慎操作。

### 下游 API Key 的 RPM / 并发限额在多实例下为什么变大了

管理后台“下游 API Key 准入”里的 RPM、并发、队列和等待时间都是**每个实例**单独计数的，不经过 Redis，也不跨实例汇总。同一个 Key 同时打到 N 个实例时，实际总上限最多约为配置值的 N 倍。

单实例部署不受影响。如果多个实例共享同一批下游 Key，又需要按 Key 做精确的全局限额，请在实例前面的网关或负载均衡上限流，或者把每个实例的配置值设为“目标总量 ÷ 实例数”。
