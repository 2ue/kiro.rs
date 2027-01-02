# vm 二期：真 kiro-cli 进程槽位实现说明

本文记录 vm 二期"每账号容器槽位 + 进程总线 + 槽位状态机 + ksk_ key 自动铸造/注入/轮换 +
独立镜像发布"的落地实现、认证路径调研结论与验证边界。总开关 `slots.enabled` 默认 `false`，
关闭时不启动编排器、不写槽位表、请求管线不经过槽位分支，现有直连域行为不变。

## 1. 架构与模块

| 模块 | 路径 | 职责 |
|---|---|---|
| 状态机（纯函数） | `src/kiro/slots/state.rs` | `SlotDesiredState` + `SlotObservations` → `SlotStateDecision`；20 项 `SlotUnschedulableReason`、`SlotRestrictedReason`，可单测 |
| 账号画像 | `src/kiro/slots/profile.rs` | HMAC-SHA256(pepper, credential_id + 账号材料) 确定性派生 machine-id/hostname/tz/locale/egress 画像 |
| 槽位存储 | `src/kiro/slots/storage.rs` | `slots` / `slot_events` / `slot_key_bindings` 三表（主键 credential_id），启动迁移追加进 `migrate_with_options` |
| ksk_ key 管道 | `src/kiro/slots/keys.rs` | 自动铸造（官方 CreateApiKey）、绑定账本、轮换（新 key 生效后撤销旧 key）、撤销前置检查 |
| Docker 客户端 | `src/kiro/slots/docker.rs` | Docker Engine API over Unix socket：inspect/create/start/stop/remove/logs/ensure_network |
| 进程总线客户端 | `src/kiro/slots/bus.rs` | HTTP/1.1 over UDS + chunked NDJSON 帧（`SlotHello`/`SlotHealth`/`SlotChatRequest`/`SlotStreamFrame`） |
| 协议转译 | `src/kiro/slots/bridge.rs` | 纯文本无工具请求分流（`can_route_to_slot`）、会话粘性、CLI/ACP 帧 → Anthropic JSON/SSE |
| 槽内守护进程 | `src/kiro/slots/daemon.rs` | `kiro-rs slot-daemon`：UDS 服务 `/internal/v1/{hello,health,chat,cancel}`；引擎 `acp`（常驻）或 `chat`（one-shot） |
| 编排器 | `src/kiro/slots/orchestrator.rs` | `SlotPool`：reconcile、开槽/销毁/重建、健康探测、选槽、会话粘性、认证材料推送、导入后自动管道 |
| 管理接口 | `src/admin/slots.rs` + `src/admin/router.rs` | `/api/admin/slots*` 14 个端点（见 `deploy/phase2/README.md`） |
| 配置 | `src/model/config.rs` | `SlotsConfig`（`slots` 字段，默认关闭） |
| 容器资产 | `slots/` | `Dockerfile.slot` / `entrypoint-slot.sh` / `materialize-env.sh` / `docker-compose.slot.yml` |
| 部署模板 | `deploy/phase2/` | 网关 compose（挂 docker.sock + 共享宿主路径）+ 配置示例 |

### 请求链路

网关先检查入口和池策略。指定外部直连或禁止本地的请求按各自的策略处理。其余请求在解析本地目标模型后，使用共享调度器同时选择账号和传输方式。

```text
Messages 请求
  → 路由策略、模型映射、内容检查
  → 本地预检和账号调度
      ├─ 纯文本、已启用 VM 且有槽位 → 预留账号和槽位，刷新认证文件，经 UDS 发给槽位
      ├─ 非 VM 账号、工具或非文本请求、VM 关闭或未开槽 → 现有本地 HTTP 通道
      └─ 无可用候选 → 按配置进入本地队列、交给外部池或返回错误
  → 本地两种通道共用 Kiro EventStream 解码、用量记录和 Anthropic JSON / SSE 输出
```

| 条件 | 行为 |
|---|---|
| 账号有模型白名单或黑名单 | 账号白名单为空时继承订阅等级清单，两者均为空时不限制模型。黑名单模式只排除列出的模型。两种模式均受有效的已验证模型目录约束 |
| 账号限制入口 | 同时检查本地池和账号的路由规则。会话绑定不能放宽规则。CLI 会话按入口和实际模型隔离 |
| 槽位处于 restricted | 仅允许已有且未过期的同账号绑定。off、unschedulable、已销毁及缺少必需代理的槽位不发送推理 |
| 本地已有可用候选 | 使用配置的负载均衡、fast、优先级、冷却、RPM 和并发限制。排队唤醒后重新检查，发送前再次验证账号 |
| 所有启用的本地账号均不支持模型 | 开启 `fallbackOnUnsupportedModel` 时，匹配的外部池直接接收请求。本地不等待容量，也不发送推理。所有本地账号均禁用时使用 `fallbackOnNoAvailableCredentials` |
| 本地占满且允许立即溢出 | 开启 `localPoolPreflightEnabled` 和 `fallbackOnLocalCapacityExhausted` 时，符合原请求模型、入口和请求体模式的外部池可直接接收，外部池执行自己的排队策略 |
| 外部池不匹配或不允许立即溢出 | 本地存在能恢复的容量时按本地等待上限和队列容量排队。队满、超时、禁用、冷却和无匹配模型分别受对应策略控制。无匹配模型不会等并发释放 |
| 槽位明确拒绝模型、返回繁忙或连接前失败 | 在请求内排除此账号，尝试其余本地账号，再按失败原因及发送预算决定是否交给外部池。外部池收到原请求的模型 |
| 已发送且结果不确定，或已产生输出后断流 | 结束本次请求，防止隐式重发。断开连接会释放网关的槽位和调度租约 |
| 守护进程无响应 | 网关在准备认证、等待总线响应头和读取帧时共用一次 `slots.requestTimeoutSecs` 限时。超时后释放网关容量，两端各自执行超时控制 |

### 调度回归测试

在 Unix 上配置专用的 `KIRO_RS_TEST_POSTGRES_URL` 和 `KIRO_RS_TEST_REDIS_URL`。测试使用隔离的数据库 schema、Redis 前缀、临时 Unix socket 和本机 HTTP 服务，模拟 CLI 及外部池。测试不需要启动 Docker 编排器。

```sh
KIRO_RS_REQUIRE_STORAGE_TESTS=1 cargo test --locked --bin kiro-rs -- '::vm_dispatch::' 'kiro::slots::' --test-threads=4
```

`src/anthropic/handlers/tests/vm_dispatch.rs` 从真实 Messages 路由发起请求。断言依据实际总线请求、HTTP 上游计数和请求用量记录。关键场景的预期结果如下。

| 场景 | 验证点 |
|---|---|
| 两个账号各四种模型配置，四种入口授权组合，流式和非流式各一遍 | 共 128 次请求。56 次命中有权限的本地账号，72 次仅外部池有发送记录 |
| 8 个 fast 为 10 的 FREE 账号允许 Haiku 和 auto，5 个 PRO 账号允许 Sonnet 5 和 Opus 5.5 | 禁用 PRO 后，后两个模型的每次请求本地发送 0 次，外部发送 1 次 |
| 两个槽位各允许并发 2，同时提交 12 次请求并保持本地占用 | 每个槽位各收到 2 次请求，另外 8 次进入外部池。取消和释放后本地可再次接单 |
| 关闭立即溢出，在 Redis 全局并发上限为 1 时提交两次请求 | Redis 先记录 1 个在途、1 个排队。释放后两个请求均由本地完成，在途和排队计数均归零 |
| 真实 slot-daemon 配合模拟 ACP 子进程 | 检查多段文本、SSE 起止事件、会话创建或模型设置拒绝时的实际 prompt 数量 |

这里的本地发送指网关发往槽位或本地 HTTP 上游的推理请求。守护进程收到请求后仍可能在执行 prompt 前拒绝模型。测试不验证第三方账号实时权限、真实代理连通性或线上吞吐量。

### 槽位状态机

观测维度：期望态（on/off/destroyed）、容器观测（Absent/Creating/Running{daemon_ok}/
DaemonUnreachable/ContainerExited/RestartBackoff/StartFailed/ImageMismatch）、凭据观测
（Ok/Disabled/Cooldown/RateLimited）、用量窗、出口（Bound/Unbound/EgressFailed）、key 状态、
舰队熔断、维护、CLI 崩溃循环、槽位画像不一致等。派生结果写入 `slots.schedule_state /
schedule_reason`，并产生 `slot_events` 流水。`reconcile_once` 周期执行（默认 15s）：
观测 → 派生 → 落库/事件 → 生命周期动作（按需拉起/重建/停止）。

### 认证材料与安全边界

- 网关把认证材料写入宿主 `<slots.stateDir>/<credential_id>/auth.json`（原子写，0600），
  容器内挂载为 `/var/lib/kiro-slot/auth.json`；**ksk_ key 不进入容器 env/compose 变量**，
  只有 daemon 在启动 kiro-cli 子进程时通过子进程 env `KIRO_API_KEY` 注入，缩小 `docker inspect` 泄漏面。
- `internal.token`（0600）为总线 Bearer token，daemon 只监听容器内 UDS 并校验 Authorization。
- `slots.requireEgressProxy=true`（默认，fail-closed）：凭据必须绑定启用中的出口代理资源
  （`proxy_resource_id`），否则槽位 `unschedulable(egress_unbound)`，不静默直连。
- 每槽独立网络 `<networkPrefix>-<credential_id>` 与独立状态卷、隔离 HOME/XDG 目录。

## 2. kiro-cli 认证路径调研结论（关键）

问题：**kiro-cli 是否必须生成 ksk_ key 才能用？** 结论：分引擎。

1. **headless one-shot（`kiro-cli chat --no-interactive --output-format stream-json`）**
   - 需要 `KIRO_API_KEY=ksk_...`（或 stored login）；实测 10/10 成功需干净环境（无 stored login）。
   - stored login 优先级高于 `KIRO_API_KEY`；槽位容器内无 stored login，因此 env 注入生效。
2. **官方 ACP v3（`kiro-cli acp --agent-engine v3`）**
   - `--auth-method client` 时 agent 向客户端发 JSON-RPC 请求 `_kiro/auth/getAccessToken`（空参数），
     客户端应答 `{accessToken, expiresAt(ISO8601 > now+3min), profileArn?, authMethod?("external_idp" 才发
     TokenType 头), provider?}`。因此 **OAuth 账号不需要生成 ksk_ key**，由 daemon 直接注入 access token。
   - `--auth-method cli` 时走 stored login 或 `KIRO_API_KEY`（API key 凭据走此路径）。
   - `session/new` 的 `_meta.kiro.{modelId, effortLevel}`、`session/set_config_option` 改 model/effort、
     `session/prompt` 返回 `{stopReason}`，通知 `session/update`（`agent_message_chunk` /
     `agent_thought_chunk` / `session_info_update`，后者 `_meta.kiro.kind=turn_completion` 带
     `promptTurnSummaries[].usage.value` credits）。
3. **参考实现**
   - 官方迁移文档 `kiro.dev/docs/cli/v3/acp-migration/`；
   - 第三方网关笔记 `github.com/robert-mcdermott/kiro-acp-gateway` `docs/KIRO_ACP_NOTES.md`；
   - `kirodotdev/KiroCrew` `docs/system-specs/modules/kas-auth.md`；
   - 本地 `kiro-manager-lite`（写 `kiro-cli` data.sqlite3 `auth_kv`：`kirocli:social:token` /
     `kirocli:odic:token` / `kirocli:odic:device-registration` + state `api.codewhisperer.profile`；
     management API `management.{region}.kiro.dev`，`x-amz-target: KiroControlPlaneBearerService.CreateApiKey/DeleteApiKey`，
     OAuth Bearer）。

### 本仓库的落地方案（三路径协同）

- **API Key 凭据**：直接取 `kiro_api_key` 写入 `auth.json`（mode=api_key）→ 子进程 env `KIRO_API_KEY`。
- **OAuth/JSON 凭据（优先）**：`slots.autoMintApiKey=true` 时导入后自动调用官方 CreateApiKey
  铸造 ksk_ key，写入 `credential_kiro_api_keys` 表并绑定 `slot_key_bindings`（active），
  然后写入 `auth.json`（mode=api_key）。`rotate_slot_key` 支持轮换：先铸新 key 并绑定 active，
  再撤销旧 key（撤销前做 active 绑定前置检查）；旧 key 撤销失败不阻断新 key 生效，错误返回给 admin。
- **OAuth/JSON 凭据（回退）**：铸造失败或未开启自动铸造时，取 `acquire_context_for_credential`
  的 OAuth access token 写入 `auth.json`（mode=oauth），daemon 以 ACP `--auth-method client`
  应答 `_kiro/auth/getAccessToken`，**无需 ksk_ key**。

## 3. 配置（`slots`）

| 字段 | 默认 | 说明 |
|---|---|---|
| `enabled` | `false` | 总开关 |
| `dockerSocket` | `/var/run/docker.sock` | Docker daemon Unix socket |
| `socketDir` | `/run/kiro/slots` | 网关-槽位共享 UDS 宿主目录（容器内 `/run/kiro-slot`） |
| `stateDir` | `/var/lib/kiro-rs/slots` | 每槽状态卷根（容器内 `/var/lib/kiro-slot`） |
| `imageRepo` / `imageTag` | `ghcr.io/2ue/kiro-slot-base` / `3.14.0` | 槽位镜像 |
| `kiroCliVersion` | `3.14.0` | 镜像内 kiro-cli 版本 pin |
| `daemonEngine` | `acp` | `acp`（常驻）或 `chat`（one-shot 兜底） |
| `profilePepper` | 空 → env `KIRO_SLOT_PROFILE_PEPPER` → 内置默认 | 画像 HMAC pepper（生产建议显式配置） |
| `autoMintApiKey` | `true` | 导入 OAuth/JSON 凭据自动铸造 ksk_ key |
| `autoProvisionOnImport` | `true` | 导入成功后自动开槽 |
| `autoProvisionExisting` | `false` | reconcile 时为所有无槽凭据自动开槽 |
| `keyLabel` | `kiro-slot` | 铸造 key 名称前缀（`<prefix>-<credential_id>`） |
| `maxSlots` | `64` | 最大槽位数（0 不限） |
| `healthIntervalSecs` / `healthFailureThreshold` | `30` / `3` | 健康探测周期与连续失败阈值 |
| `reconcileIntervalSecs` | `15` | reconcile 周期 |
| `startBurstLimit` | `1` | 启动/铸造扇出限速 |
| `requestTimeoutSecs` | `300` | 单次槽位请求超时 |
| `maxConcurrentPerSlot` | `1` | 单槽并发上限 |
| `requireEgressProxy` | `true` | fail-closed：未绑代理不可调度 |
| `slotMemoryMb` | 空 | 每槽内存上限 |
| `networkPrefix` | `kiro-slot-net` | 每槽网络名前缀 |
| `sessionTtlSecs` | `21600` | 会话粘性 TTL |
| `keyRotationDays` | `30` | key 计划轮换周期（0 不自动轮换，保留手动入口） |

## 4. 独立发布（forced-main 形态）

- 分支：`vm-main`（从 main 拉出并合入一期 `vm-phase1-profile-p1`），不合并 main。
- 版本：`Cargo.toml` / `Cargo.lock` 的 `kiro-rs` 版本 bump（当前 `0.0.356`），tag 必须为
  `vm-vMAJOR.MINOR.PATCH` 且与 Cargo 版本一致。
- 工作流：`.github/workflows/docker-build-vm.yaml`
  - `validate-version` 校验 `vm-vX.Y.Z` 与 Cargo 版本一致；
  - `quality` 复用 `build.yaml`（profile: full）；
  - `build` 多架构构建推送 `kiro-rs-vm`（ghcr + dockerhub，按 digest 汇总）；
  - `manifest` 生成多架构 manifest，最新稳定 tag 同时推 `latest`；
  - `slot-image` 基于已推送的 `kiro-rs-vm` 构建 `kiro-slot-base`（linux/amd64,linux/arm64）。

## 5. 验证记录与边界（如实说明）

已执行（2026-12-31，Windows + Git Bash，rustc 1.92.0）：

- `cargo fmt`、`cargo check --bin kiro-rs` 通过；
- `cargo test --bin kiro-rs -- slots`：56 项通过、0 失败（新增 state / profile / storage /
  keys / docker / http1 / bus / bridge / daemon / orchestrator / config 解析单测）；
- `node scripts/ci/check-clippy-baseline.mjs` 通过（722 warnings，基线 849，无新增 bucket）；
- `slots.enabled=false` 默认值：配置反序列化缺省为关闭，现有行为不变；
- `slots/` 脚本 `bash -n` 通过；compose / workflow YAML 解析通过。

**未验证（本机无 Docker，且无真实 kiro-cli 容器环境）**：

- 槽位镜像 `docker build`、容器实跑、`docker compose config`；
- `slot-daemon` 与真实 `kiro-cli 3.14.0` 的 ACP / one-shot 交互（仅用 stub 单测验证协议解析与命令构造）；
- 真实上游 CreateApiKey/DeleteApiKey 铸造与轮换（依赖真实 OAuth 账号与网络，未在本地实跑）；
- 首次上线建议：先 `slots.daemonEngine=chat` 单槽验证，再切 `acp`；确认 `requireEgressProxy`
  与出口绑定验收项（出口 IP 一致、直连阻断、DNS 不旁路、槽间隔离）后再放量。
