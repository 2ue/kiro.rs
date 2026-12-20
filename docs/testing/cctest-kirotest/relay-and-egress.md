# 159 出口与反向转发

本机连不上 Kiro 上游（`q.<region>.amazonaws.com` / `runtime.<region>.kiro.dev` 直连超时，
本机 xray / sing-box 端口也不通），所以本地号池的 token 刷新全部停在
`refresh_stage="request_send" refresh_kind="network" upstream_status=None`。
解决办法是把流量从 `152.53.243.159`（下称 159）出去。

两件事分开看：

| 用途 | 需要出口 | 需要反向转发 |
|---|---|---|
| 本地日常调试/请求 | 是 | 否 |
| cctest 公网打分 | 是 | 是 |

## 1. 出口：`scripts/socks_via_relay.py`

在本机 `127.0.0.1:45011` 起一个 SOCKS5，每条 CONNECT 用 SSH 的 `direct-tcpip`
从 159 出去。运行时序与 kiro-rs 的 `proxyUrl`（`socks5://127.0.0.1:45011`）天然对上，
不需要改任何运行配置。

```bash
cd <repo>
set -a; . /d/kiro/kiro-rs-main/.local/relay.env; set +a   # RELAY_HOST / RELAY_USER / RELAY_PASS
python docs/testing/cctest-kirotest/scripts/socks_via_relay.py 45011
```

自检（出口必须是 152.53.243.159）：

```bash
curl -s --socks5-hostname 127.0.0.1:45011 https://api.ipify.org          # 152.53.243.159
curl -s -o /dev/null -w '%{http_code}\n' --socks5-hostname 127.0.0.1:45011 https://q.us-east-1.amazonaws.com/   # 404 = 可达
```

凭据放在仓库外（`kiro-rs-main/.local/relay.env`），脚本只从环境变量读。
进程挂在当前终端，机器重启或 SSH 断开后要重开。

## 2. 反向转发：`scripts/relay_tunnel.py`

把 159 的远程端口转发回本机端口，供 Caddy 做公网入口：

```
cctest → https://kirotest.152.53.243.159.sslip.io
      → 159 Caddy（容器 caddy，/root/docker-compose/caddy/Caddyfile）
      → 172.19.0.1:18994（宿主上的 socat 容器 relay-18994）
      → 127.0.0.1:18993（159 上 sshd 的反向转发监听）
      → 本机 127.0.0.1:8991（kiro-rs.exe）
```

```bash
cd <repo>
set -a; . /d/kiro/kiro-rs-main/.local/relay.env; set +a
python docs/testing/cctest-kirotest/scripts/relay_tunnel.py 18993 8991
```

成功时输出一行 `152.53.243.159:18993 -> 127.0.0.1:8991`。

同一个远程端口只能被一个转发占用。旧转发残留时 159 上会报
`TCP forwarding request denied`，先清掉占用者：

```bash
ssh root@152.53.243.159 "ss -ltnp | grep 18993"          # 找到 sshd-session pid
ssh root@152.53.243.159 "kill <pid>"
```

落地端口（159 上，socat 把 Caddy 的 172.19.0.1 接到 sshd 的 127.0.0.1）：

```bash
docker run -d --name relay-18994 --network host --restart unless-stopped \
  alpine/socat TCP-LISTEN:18994,fork,reuseaddr TCP:127.0.0.1:18993
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:18994/v1/models   # 401
```

Caddy 站点（`/root/docker-compose/caddy/Caddyfile`，只读挂载进容器）：

```
kirotest.152.53.243.159.sslip.io {
	encode zstd gzip

	reverse_proxy 172.19.0.1:18994 {
		header_up Host {upstream_hostport}
		header_up X-Forwarded-Host kirotest.152.53.243.159.sslip.io
		flush_interval -1
	}
}
```

改之前备份，`validate` + `reload`（不要 `restart`）。`reload` 后无关站点不受影响。

## 3. cctest 打分

`cctest.py` 只接受 `kirotest.okmcode.com`；走 sslip 入口时临时把主机名加进白名单，
跑完还原：

```bash
cd <repo> && CCTEST_TARGET_API_KEY=sk-forced-test \
  python docs/testing/cctest-kirotest/scripts/cctest.py check \
  --target-base https://kirotest.152.53.243.159.sslip.io \
  --model claude-sonnet-4-5 --label <label>
git checkout -- docs/testing/cctest-kirotest/scripts/cctest.py
```

导出白名单的那一段在 `cmd_check` 开头（`urlsplit(base).hostname != "kirotest.okmcode.com"`）。

满分组合（2026-12-19 实测连续三次 100/100，11 项全 10）：

- 模型 `claude-sonnet-4-5`（本地号池 allowlist 里的真实型号）
- `externalPoolsEnabled=false`，请求直落本地账号
- 出口走 159（`socks_via_relay.py`），反向转发 18993 → 8991 保持在线

`claude-opus-5-5` 在本地号池没有可用账号（`没有支持当前模型的可用账号（可用: 58/615）`），
它会走外部池，得分 91：`model_attribution` 满分但 `knowledge`（逻辑网格题）失手，
反之 `claude-fable-5-1` 是 `knowledge` 满分、`model_attribution` 0
（`src/anthropic/data/opus55_sequences.txt` 只有 opus-5-5 一份指纹库）。

## 4. 排查清单

| 现象 | 检查 |
|---|---|
| `token refresh failed upstream_status=None` | 45011 没起：`ss -ltnp \| grep 45011`，重跑出口脚本 |
| 出口 IP 不是 159 | `curl --socks5-hostname 127.0.0.1:45011 https://api.ipify.org` |
| 公网 502 / 000 | 反向转发断了：重跑 `relay_tunnel.py`，或按上面 kill 旧 sshd-session |
| cctest 请求 503 超时 | 本地号池额度限流，等冷却；不是配置问题 |
| 请求全部走外部池 | `externalPoolsEnabled=true` + `externalPoolRouteMode=allow_all` 会抢在本地账号前 |
