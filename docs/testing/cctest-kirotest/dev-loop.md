# kirotest 开发模式热更新

可以使用开发模式迭代，不需要每次做 release 冻结编译。Rust 服务本身不能在进程内替换代码，因此这里的“热更新”是：监听源码、debug 增量编译、编译成功后原子替换二进制、只重启 59139。编译失败时旧的 59139 进程继续运行。

## 启动循环

```bash
docs/testing/cctest-kirotest/scripts/dev-loop.sh \
  --adopt-existing \
  --jobs 2 \
  --poll-seconds 1
```

`--adopt-existing` 只用于第一次接管当前已经运行的 59139 开发进程。脚本会校验命令行中的独立开发配置路径；端口被未知进程占用时会拒绝停止。接管后 PID 写入 `/tmp/kirotest-dev/dev-loop.pid`，后续重启只管理该 PID。

后台运行并保存日志（用独立 session，避免调用终端结束时连带杀掉监听循环）：

```bash
setsid -f sh -c 'exec python3 docs/testing/cctest-kirotest/scripts/dev_loop.py \
  --adopt-existing --jobs 2 --poll-seconds 1 \
  >>/tmp/kirotest-dev/logs/dev-loop.stdout.log 2>&1'
pgrep -af 'python3 .*dev_loop.py'
```

记录监听器 PID 到 `/tmp/kirotest-dev/dev-loop-wrapper.pid`。当前运行实例由独立 session 中的 Python 监听器管理；59139 服务 PID 单独记录在 `/tmp/kirotest-dev/dev-loop.pid`。确认自动更新是否生效时，同时检查监听器和服务 PID，不能只看服务仍健康。

停止监听循环不会自动停止 59139：

```bash
kill "$(cat /tmp/kirotest-dev/dev-loop-wrapper.pid)"
```

## 单次构建检查

只构建并原子复制二进制，不停止或启动 59139：

```bash
docs/testing/cctest-kirotest/scripts/dev-loop.sh --check --jobs 2
```

二进制放在 `~/.cache/kirotest-dev/kiro-rs-dev`，增量 Cargo 目录放在 `~/.cache/kirotest-dev/cargo-target-debug`，位于系统盘而非 `/tmp` tmpfs，避免构建产物挤占 tmpfs 内存。开发 profile 关闭调试符号并保留 debug 断言与增量编译。

## 资源门禁

脚本沿用摸底阶段的暂停/恢复规则：

| 指标 | 暂停编译 | 恢复编译 |
|---|---:|---:|
| 可用内存 | `< 4 GiB` | `>= 6 GiB` |
| 可用 swap | `< 8 GiB` | `>= 10 GiB` |
| 1 分钟 load | `>= 8` | `< 6` |
| 59138 `/healthz` | 非 200 | 恢复 200 |

编译和重启前会访问 `127.0.0.1:59138/healthz` 作为只读探针。脚本不调用 59138 Admin API，不写生产 PostgreSQL/Redis，不停止生产进程。开发实例固定使用 `0.0.0.0:59139`、`/tmp/kirotest-dev/config/config.json` 和独立的开发存储。

## 验证

每次成功重启后脚本会等待 59139 重新监听。手工检查两个实例：

```bash
curl -fsS http://127.0.0.1:59139/healthz
curl -fsS http://127.0.0.1:59138/healthz
```

公网 Caddy 链路仍使用 `https://kirotest.okmcode.com`，Caddy 配置不需要随源码热更新而 reload。

出口与反向转发的完整用法（含脚本、落地端口、排查清单）见
[relay-and-egress.md](relay-and-egress.md)；只在本机跑测试、不需要公网入口时见
[local-testing.md](../local-testing.md)。
## Windows 本机实例 + 159 Caddy 反代（2026-12-15）

没有 Linux 开发机时，可以在 Windows 本机用 debug 二进制起实例，由 `159`（`152.53.243.159`）的 Caddy 做公网入口，再用 cctest 打分。完整链路：

```
cctest → https://<入口域名>
  → 159 Caddy 容器 caddy（Caddyfile /root/docker-compose/caddy/Caddyfile）
  → 172.19.0.1:18994（宿主上的 socat 容器 relay-18994）
  → 127.0.0.1:18993（159 上 sshd 的反向转发监听）
  → 本机 127.0.0.1:8991（kiro-rs.exe）
```

### 本机实例

| 项 | 值 |
|---|---|
| 二进制 | `D:\kiro\kiro-rs-forced\target\debug\kiro-rs.exe` |
| 配置 | `D:\kiro\kiro-rs-forced\.local\config-8991-forced.json` |
| 监听 | `0.0.0.0:8991`，`port` 字段必须是整数 |
| API Key | `sk-forced-test`（`apiKey`） |

```bash
cd /d/kiro/kiro-rs-forced && ./target/debug/kiro-rs.exe --config .local/config-8991-forced.json
```

冒烟（模型列表 + 一次非流式请求）：

```bash
curl -fsS -H 'x-api-key: sk-forced-test' http://127.0.0.1:8991/v1/models
curl -sS -H 'x-api-key: sk-forced-test' -H 'content-type: application/json' \
  -d '{"model":"claude-fable-5-1","max_tokens":32,"messages":[{"role":"user","content":"OK"}]}' \
  http://127.0.0.1:8991/v1/messages
```

8991 被占用时只杀占用者：`netstat -ano | grep ':8991'` 找到 PID，再 `powershell -Command "Stop-Process -Id <pid>"`。不要动 `D:\project\kiro.rs` 下 `ui-refresh-main` 的实例。

### 159 反向转发（本机 → 159）

凭据放在仓库外的 `D:\kiro\kiro-rs-main\.local\relay.env`（`RELAY_HOST` / `RELAY_USER` / `RELAY_PASS`），`D:\kiro\kiro-rs-forced\.local\relay_tunnel.py` 用 paramiko 建立 `request_port_forward`，把 159 的远程端口转发回本机端口：

```bash
cd /d/kiro/kiro-rs-forced
set -a; . /d/kiro/kiro-rs-main/.local/relay.env; set +a
python .local/relay_tunnel.py 18993 8991
```

成功时日志只有一行 `152.53.243.159:18993 -> 127.0.0.1:8991`，159 上 `ss -ltnp | grep 18993` 能看到对应的 `sshd-session`。同一个远程端口只能被一个转发占用：18991 已被 f5-test 链路的转发占用（→ 本机 8992），本流程固定用 18993。

### 159 落地端口

Caddy 在 `caddy_caddy` 网络里，用 `172.19.0.1` 访问宿主机；而 sshd 的反向转发只监听 159 的 `127.0.0.1`。用 host 网络的 socat 容器把两者接起来：

```bash
docker run -d --name relay-18994 --network host --restart unless-stopped \
  alpine/socat TCP-LISTEN:18994,fork,reuseaddr TCP:127.0.0.1:18993
```

验证：

```bash
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:18994/v1/models   # 401
docker exec caddy sh -c 'wget -q -S -O /dev/null http://172.19.0.1:18994/v1/models'   # HTTP/1.1 401
```

### Caddyfile

`/root/docker-compose/caddy/Caddyfile` 以只读方式挂载进容器 `/etc/caddy/Caddyfile`。新增站点（sslip.io 域名直接解析到 `152.53.243.159`，不经 Cloudflare，Caddy 可正常签发 Let's Encrypt 证书）：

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

改之前备份，改之后 `validate` + `reload`（不要 `restart`）：

```bash
cd /root/docker-compose/caddy && cp -p Caddyfile Caddyfile.bak-$(date +%Y%m%d%H%M%S)
docker exec caddy caddy validate --config /etc/caddy/Caddyfile --adapter caddyfile
docker exec caddy caddy reload --config /etc/caddy/Caddyfile --adapter caddyfile
```

`reload` 后无关站点不受影响（`curl -s -o /dev/null -w '%{http_code}' https://okmcode.com/` 仍是 200）。

### cctest 打分

`cctest.py` 只接受 `kirotest.okmcode.com`；走 sslip 入口时临时把主机名加进白名单，跑完 `git checkout -- docs/testing/cctest-kirotest/scripts/cctest.py` 还原：

```bash
cd /d/kiro/kiro.rs && CCTEST_TARGET_API_KEY=sk-forced-test \
  python docs/testing/cctest-kirotest/scripts/cctest.py check \
  --target-base https://kirotest.152.53.243.159.sslip.io \
  --model claude-fable-5-1 --label <label>
```

结果 JSON 落在 `docs/testing/cctest-kirotest/results/`，属于 scratch，不提交。

### 已有验证（2026-12-15）

- 入口 `https://kirotest.152.53.243.159.sslip.io`，模型 `claude-fable-5-1`，label `local-8991-159-caddy-fable`。
- 结果 `results/20261215T114208-local-8991-159-caddy-fable.json`：`total=100`（`verdict=official`），`signature_proto=10/10`。
- 对照修复前的 k1 `results/20261215T061902-k1-fable.json`：`total=95`，`signature_proto=5/10`。

### kirotest.okmcode.com 现状（2026-12-15）

`kirotest.okmcode.com` 的 Cloudflare 源站不是 159：在 159 上新增同名站点后，ACME HTTP-01 返回 `522`（Cloudflare edge 连不到源站），159 直连该域名也没有对应证书。恢复顺序是先在 Cloudflare 把 `kirotest.okmcode.com` 的 A 记录指到 `152.53.243.159`（保持代理模式），再 `caddy reload` 触发签发；在此之前打分只能走 sslip 入口。
