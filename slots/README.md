# vm 二期槽位容器资产（`slots/`）

真 kiro-cli 进程槽位方案（P2-1 容器编排 / P2-2 进程总线 / P2-3 状态机 / P2-4 ksk_ key 管道 /
P2-5 环境画像物化）的容器侧资产。与网关代码同仓发布，镜像随 `vm-v*` tag 独立构建推送
（`.github/workflows/docker-build-vm.yaml` 的 `slot-image` job），**不触碰 main 发布节奏**。

## 文件

| 文件 | 作用 |
|---|---|
| `Dockerfile.slot` | 槽位镜像：debian:bookworm-slim + 官方脚本安装 kiro-cli（pin 3.14.0）+ 从网关镜像复制 `kiro-rs` 二进制（提供 `slot-daemon`）+ 非 root 用户 kiro(10001) |
| `materialize-env.sh` | 容器内环境物化：machine-id（冲突 fail-closed）/ TZ / hostname / locale / 出口画像 → `profile.json` |
| `entrypoint-slot.sh` | 入口：root 物化 → chown 状态卷与 UDS 目录 → 降权 kiro → exec `kiro-rs slot-daemon ...` |
| `docker-compose.slot.yml` | 单槽位手工调试模板（生产槽位由网关 `SlotPool` 经 Docker Engine API 动态创建，不依赖 compose） |

## 槽位容器如何被网关编排

`SlotPool::build_container_spec`（`src/kiro/slots/orchestrator.rs`）为每个凭据创建容器：

- 名称：`kiro-slot-<credential_id>`；网络：`<network_prefix>-<credential_id>`（每槽独立 bridge）
- 挂载：
  - `<slots.socketDir>:/run/kiro-slot`（网关-槽位共享 UDS 目录）
  - `<slots.stateDir>/<credential_id>:/var/lib/kiro-slot`（状态卷：`auth.json`、`internal.token`、`profile.json`、隔离 HOME、workspace）
- 环境变量：画像 env（`SLOT_ID` / `SLOT_MACHINE_ID` / `SLOT_TZ` / `SLOT_LOCALE` / `SLOT_EGRESS_SOCKS5` 等）+ `SLOT_DAEMON_*`
- 命令：`/opt/kiro-slot/entrypoint-slot.sh kiro-rs slot-daemon --slot-id N --socket /run/kiro-slot/slot-N.sock --auth-file /var/lib/kiro-slot/auth.json --state-dir /var/lib/kiro-slot --engine acp|chat ...`

认证材料由网关写入宿主 `<slots.stateDir>/<credential_id>/auth.json`（0600），**不进入容器 env**
（避免 `docker inspect` 泄漏 ksk_ key）；`internal.token` 为总线 Bearer token（0600）。
入口脚本在 root 阶段会把状态卷属主 chown 回 kiro(10001)，保证容器内 daemon 可读。

## 槽位内两种引擎（`slots.daemonEngine`）

- `acp`（默认）：常驻 `kiro-cli acp --agent-engine v3`，JSON-RPC over stdio；daemon 应答
  `_kiro/auth/getAccessToken` 注入 OAuth access token（`--auth-method client`），或对 API key
  凭据以 `--auth-method cli` + 子进程 env `KIRO_API_KEY` 启动。
- `chat`（兜底/诊断）：每请求一个 `kiro-cli chat --no-interactive --output-format stream-json`
  子进程，认证同样来自 `auth.json`（子进程 env `KIRO_API_KEY` 或 ACP 回退）。

## 构建

```bash
# 需要先有网关镜像（提供 /app/kiro-rs）或指定本地构建的网关镜像
docker build -f slots/Dockerfile.slot \
  --build-arg KIRO_RS_IMAGE=ghcr.io/2ue/kiro-rs-vm:0.0.356 \
  -t kiro-slot-base:3.14.0 .
```

CI 中 `slot-image` job 会在 `vm-v*` tag 发布时自动构建 `linux/amd64,linux/arm64` 并推送
`ghcr.io/<owner>/kiro-slot-base:<version>` 与 `docker.io/<user>/kiro-slot-base:<version>`（最新
tag 同时推 `latest`）。

## 手工调试单槽

```bash
docker compose -f slots/docker-compose.slot.yml config   # 静态校验
docker compose -f slots/docker-compose.slot.yml up -d --build
docker compose -f slots/docker-compose.slot.yml logs -f slot-1
```

注意：手工 compose 只用于调试镜像与 daemon 启动；网关动态编排的槽位以 `slots.stateDir` /
`slots.socketDir` 宿主路径为准。`auth.json` / `internal.token` 需提前放入状态卷目录。

## 验证边界（如实说明）

- 本仓库开发机（Windows + Git Bash）**没有 Docker**，镜像构建、容器实跑、compose 启动均未在本地执行；
  仅做了 `bash -n` 语法检查、纯函数/协议单测与静态校验。
- `kiro-cli` 3.14.0 的 ACP `session/set_config_option` 响应细节、`getAccessToken` 实际调用顺序
  来自官方文档与第三方笔记（见 `docs/vm-phase2-implementation.md`），未在真实容器中实调；
  首次上线建议先用 `slots.daemonEngine=chat` 验证 one-shot 通路，再切 `acp`。
