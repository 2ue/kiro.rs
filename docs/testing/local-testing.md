# 本地日常测试

本机（Windows）跑 `kiro.rs` / `claude-pool` 做日常验证时，**必须先把流量从 159 出去**：
本机直连 `q.<region>.amazonaws.com`、`runtime.<region>.kiro.dev` 会超时，本地号池的 token
刷新会全部停在 `refresh_stage="request_send" refresh_kind="network" upstream_status=None`。

日常测试只需要出口，**不需要反向转发**。反向转发和公网打分链路见
[relay-and-egress.md](cctest-kirotest/relay-and-egress.md)。

## 1. 起 159 出口

```bash
cd /d/kiro/kiro.rs
set -a; . /d/kiro/kiro-rs-main/.local/relay.env; set +a   # RELAY_HOST / RELAY_USER / RELAY_PASS
python docs/testing/cctest-kirotest/scripts/socks_via_relay.py 45011
```

输出 `SOCKS5 127.0.0.1:45011 -> 152.53.243.159` 后保持这个终端开着。
每条 CONNECT 都用 SSH `direct-tcpip` 从 159 出网，所以实例里配
`socks5://127.0.0.1:45011` 的 `proxyUrl` 直接可用，不用改配置。

自检：

```bash
curl -s --socks5-hostname 127.0.0.1:45011 https://api.ipify.org     # 152.53.243.159
```

出口 IP 不是 159 或连不上，先看这个脚本的终端有没有报错；SSH 断了要重跑。

## 2. 起实例

| 实例 | 二进制 | 监听 | 配置 | API Key |
|---|---|---|---|---|
| kiro.rs（main） | `D:\kiro\kiro.rs\target\debug\kiro-rs.exe` | `127.0.0.1:8991` | `.local\config-main-test.json` | `sk-forced-test` |
| claude-pool（gateway-main） | `D:\tmp\kiro-rs-rust-analyzer-target\debug\claude-pool.exe` | `127.0.0.1:8990` | `.local\config-gateway.json` | `sk-gateway-test` |

```bash
cd /d/kiro/kiro.rs && ./target/debug/kiro-rs.exe --config .local/config-main-test.json
cd /d/kiro/kiro-rs-gateway && /d/tmp/kiro-rs-rust-analyzer-target/debug/claude-pool.exe --config .local/config-gateway.json
```

8991/8990 被占用时只杀占用者：`netstat -ano | grep ':8991'` 拿 PID，
`powershell -Command "Stop-Process -Id <pid>"`。不要动 `D:\project\kiro.rs` 下
`ui-refresh-main` 的实例。

## 3. 冒烟

```bash
curl -fsS -H 'x-api-key: sk-forced-test' http://127.0.0.1:8991/v1/models
curl -sS -H 'x-api-key: sk-forced-test' -H 'content-type: application/json' \
  -d '{"model":"claude-sonnet-4-5","max_tokens":32,"messages":[{"role":"user","content":"OK"}]}' \
  http://127.0.0.1:8991/v1/messages
```

能出字的标志不只是 200，还要账号池有真正可用的账号：

```bash
psql 'postgres://claude_pool:claude_pool_dev_password@127.0.0.1:25432/kiro_rs' \
  -c "select id,name,enabled,refresh_stage,refresh_kind,upstream_status from credentials order by id" | head -20
```

`refresh_stage` 不再是 `request_send` 才算出口生效。

## 4. 数据库

| 实例 | DSN |
|---|---|
| kiro.rs | `postgres://claude_pool:claude_pool_dev_password@127.0.0.1:25432/kiro_rs` |
| claude-pool | `postgres://claude_pool:claude_pool_dev_password@127.0.0.1:25432/claude_pool_platform` |

## 5. 打成 cctest 满分形态的配置

- `externalPoolsEnabled=false`，请求直落本地号池
- 模型用本地号池 allowlist 里的真实型号（`claude-sonnet-4-5`）
- `proxyUrl = socks5://127.0.0.1:45011`

需要公网入口打分时，再按 [relay-and-egress.md](cctest-kirotest/relay-and-egress.md)
起 `relay_tunnel.py`（18993 → 8991）。
