# vm 二期部署说明（单机 Docker 槽位形态）

## 1. 准备

```bash
cp deploy/phase2/config/config.example.json deploy/phase2/config/config.json
# 编辑 config.json：postgres / redis / adminApiKey / requestApiKeys / slots
mkdir -p /run/kiro/slots /var/lib/kiro-rs/slots deploy/phase2/logs
```

`slots.enabled=false`（默认）时行为与现有直连域完全一致：不启动编排器、不写槽位表、
Anthropic 请求不经过槽位分支。开启后：

- 导入 OAuth/JSON 凭据成功后自动铸造 ksk_ key（`autoMintApiKey`）并自动开槽
  （`autoProvisionOnImport`）；失败只作为导入响应里的 `warning`，不阻断导入。
- 槽位默认 `requireEgressProxy=true`（fail-closed）：凭据必须绑定启用中的代理资源
  （`proxy_resource_id`），否则槽位保持 `unschedulable(egress_unbound)`，不会静默直连。
- 网关在单机 Docker 上通过 `/var/run/docker.sock` 创建槽位容器，镜像取自
  `slots.imageRepo:slots.imageTag`（默认 `ghcr.io/2ue/kiro-slot-base:3.14.0`，随 `vm-v*` 发布）。

## 2. 启动

```bash
cd deploy/phase2
KIRO_RS_VERSION=0.0.356 docker compose -f docker-compose.phase2.yml up -d
```

注意 compose 中 `/run/kiro/slots` 与 `/var/lib/kiro-rs/slots` 按宿主同路径挂载：编排器写入
槽位容器 bind 的是这两个宿主路径，网关容器内必须看到同一路径。

## 3. 管理 API（需 Admin Key）

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/admin/slots` | 槽位列表（派生调度态/原因/容器态/在途数） |
| GET | `/api/admin/slots/summary` | 汇总（按调度态/原因计数） |
| GET | `/api/admin/slots/{id}` | 槽位详情（记录 + 视图 + 事件 + key 绑定） |
| GET | `/api/admin/slots/{id}/events?limit=&offset=` | 槽位事件流水 |
| GET | `/api/admin/slots/{id}/logs?tail=` | 容器日志尾部 |
| POST | `/api/admin/slots/{id}/start` | 期望态置 on 并立即 reconcile |
| POST | `/api/admin/slots/{id}/stop` | 期望态置 off 并停容器 |
| POST | `/api/admin/slots/{id}/recreate` | 重建容器（保留状态卷） |
| DELETE | `/api/admin/slots/{id}` | 销毁槽位（删容器 + 标记 destroyed，凭据保留） |
| POST | `/api/admin/slots/{id}/health-check` | 立即健康探测（总线 `/internal/v1/health`） |
| POST | `/api/admin/slots/{id}/mint-key` | 为该凭据铸造并绑定槽位 ksk_ key（body 可选 `{label}`） |
| POST | `/api/admin/slots/{id}/rotate-key` | 轮换 key：新 key 生效后撤销旧 key |
| POST | `/api/admin/slots/{id}/push-auth` | 把最新认证材料推到状态卷 `auth.json` |
| POST | `/api/admin/slots/reconcile` | 手动触发一次 reconcile |
| POST | `/api/admin/slots/provision-missing` | 为所有尚无槽位的启用凭据批量开槽 |

`slots.enabled=false` 时这些接口返回 409，不触碰槽位表与 Docker。

## 4. 请求路由

开启且存在槽位时，Anthropic Messages 入口对**纯文本无工具**请求走槽位域
（`can_route_to_slot`）：按会话粘性选槽（`session_key_from_request`），经 UDS 总线
`/internal/v1/chat` 驱动容器内 kiro-cli，网关侧 `bridge` 把总线帧转译成 Anthropic JSON/SSE。
带工具/图片/tool_use 的请求继续走现有 HTTP 直连管线（A3 无工具分流）。槽位池已启用但
全部不可调度时返回 503（不静默回落直连域）；尚无任何槽位时回落直连域。
