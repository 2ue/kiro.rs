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

```
Anthropic /v1/messages（纯文本无工具）
  → handlers::post_messages_inner_impl 拿到 runtime_config 后
  → bridge::maybe_handle_slot_request(&SlotPool, &payload, &endpoint)
      ├─ slots 关闭 / 无任何槽位 / 请求带 tools 或非文本块 → None（继续现有直连管线）
      ├─ 有槽位但全部不可调度 → 503 overloaded_error（不静默回落直连）
      └─ 选中槽位 credential_id
          → SlotPool::open_chat（会话粘性、并发闸、请求前刷新 auth.json）
          → UDS HTTP POST /internal/v1/chat（Bearer slot token）
          → 容器内 slot-daemon → 官方 kiro-cli（ACP 常驻或 chat one-shot）
          → chunked NDJSON SlotStreamFrame 回传
          → 网关侧 CliTranslator 归一化 → Anthropic JSON / SSE 响应（带 x-kiro-slot: 1）
```

带工具/图片/tool_use/tool_result 的请求保持走现有 HTTP 直连管线（A3 无工具分流），
避免工具回传语义未闭环前破坏客户端工具循环。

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
