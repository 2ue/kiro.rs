#!/usr/bin/env bash
# Shared lifecycle for project-owned and disposable load-test instances.
REPO=${REPO:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)}
BIN=${BIN:?explicit immutable binary required}
PG_CONTAINER=${PG_CONTAINER:-kiro-rs-postgres-local}
REDIS_CONTAINER=${REDIS_CONTAINER:-kiro-rs-redis-local}
PG_USER=${PG_USER:-kiro_rs}
PG_PORT=${PG_PORT:-25432}
REDIS_PORT=${REDIS_PORT:-26379}
PORT=${PORT:-19381}
MOCK_PORT=${MOCK_PORT:-39181}
REDIS_DB=${REDIS_DB:-13}
KEY_PREFIX=${KEY_PREFIX:-pool-overload-probe}
DB=${DB:-claude_pool_acceptance}
NODE=${NODE:-node}
# Version-manager shims can fork a child; launch the actual Node binary so $! owns the mock.
NODE=$($NODE -p 'process.execPath')
ACCOUNTS=${ACCOUNTS:-10}
PER_CONC=${PER_CONC:-4}
# FD leak caps for the scenario verdict: upstream sockets can never exceed the slots that were
# concurrently in flight; database sockets are bounded by the pools in the generated config.json
# (postgres maxConnections=10, usage pool default 6) plus the Redis client and its three
# connection managers / pub-sub (8 with slack).
UPSTREAM_SOCKET_CAP=${UPSTREAM_SOCKET_CAP:-$((ACCOUNTS * PER_CONC))}
DB_SOCKET_CAP=${DB_SOCKET_CAP:-$((10 + 6 + 8))}
PER_RPM=0
QUEUE=${QUEUE:-200}
WAIT_SECS=${WAIT_SECS:-60}
GLOBAL_MAX=${GLOBAL_MAX:-1000}
IDLE_SECS=${IDLE_SECS:-120}
# 首输出超时要明显短于客户端 120s 超时，否则挂起流的换号与客户端放弃撞在同一刻。
FIRST_OUTPUT_SECS=${FIRST_OUTPUT_SECS:-30}
MAX_DURATION_SECS=${MAX_DURATION_SECS:-3600}
SERVER_PID=${SERVER_PID:-}
MOCK_PID=${MOCK_PID:-}
INSTANCE_CREATED=0
INSTANCE_MODE=${INSTANCE_MODE:-disposable}
PROJECT_ROOT=${PROJECT_ROOT:-$REPO/tmp/thinking-budget-local}
RUN_ID=${RUN_ID:-storage-validation-$(date +%Y%m%d-%H%M%S)}
REQUEST_PATH=${REQUEST_PATH:-/claude/cc/v1/messages}

validate_project_instance() {
  PROJECT_ROOT=$(readlink -m "$PROJECT_ROOT") || return 1
  local expected_root
  expected_root=$(readlink -m "$REPO/tmp/thinking-budget-local") || return 1
  [ "$PORT" = 19023 ] && [ "$DB" = kiro_thinking_budget_20260901 ] \
    && [ "$REDIS_PORT" = 26379 ] && [ "$REDIS_DB" = 0 ] \
    && [ "$PROJECT_ROOT" = "$expected_root" ] \
    || { echo 'project instance resources differ from the designated instance' >&2; return 1; }
  [[ "$RUN_ID" =~ ^[a-z0-9][a-z0-9._-]{0,63}$ ]] \
    || { echo 'invalid validation run id' >&2; return 1; }
}

seed_project_route() {
  admin_api routes > "$D/routes-original.json" || return 1
  admin_api config/runtime > "$D/runtime-original.json" || return 1
  python3 - "$D" "$RUN_ID" "$ACCOUNTS" <<'PY'
import json, sys
from pathlib import Path
d, run_id, count = Path(sys.argv[1]), sys.argv[2], int(sys.argv[3])
routes = json.loads((d/'routes-original.json').read_text())
prefix = f'/claude/{run_id}'
if any(r['prefix'] == prefix for r in routes):
    raise SystemExit('validation route already exists')
ids = [str(json.loads((d/f'account-response-{i}.json').read_text())['id']) for i in range(1, count+1)]
routes.append(dict(prefix=prefix, name=run_id, enabled=True,
    accountRule=dict(mode='allow_list', rules=ids)))
(d/'routes-validation.json').write_text(json.dumps(routes))
PY
  [ "$?" = 0 ] || return 1
  admin_api routes -X PUT --data-binary "@$D/routes-validation.json" > "$D/routes-applied.json" || return 1
  REQUEST_PATH="/claude/$RUN_ID/v1/messages"
  ACCOUNT_NAME_PREFIX="$RUN_ID-"
}

admin_api() {
  curl --fail-with-body -sS --max-time 30 -H "x-api-key: $ADMIN_KEY" \
    -H 'content-type: application/json' "http://127.0.0.1:$PORT/api/admin/$@"
}

wait_url() {
  local url=$1 pid=$2
  for _ in $(seq 1 120); do
    kill -0 "$pid" 2>/dev/null || return 1
    curl -fsS --max-time 1 "$url" >/dev/null 2>&1 && return 0
    sleep 0.5
  done
  echo "did not become ready: $url" >&2
  return 1
}

seed_accounts() {
  local case_name=${1:-normal}
  echo 'PER_RPM=0: the account scheduler has no per-account RPM limit.'
  python3 - "$D" "$ACCOUNTS" "$PER_CONC" "$MOCK_PORT" "$case_name" "$INSTANCE_MODE" "$RUN_ID" <<'PY'
import json, sys
from pathlib import Path
d, count, spec, port, case, mode, run_id = sys.argv[1:]
lo, _, hi = spec.partition('-'); lo, hi = int(lo), int(hi or lo)
limits = {}
for i in range(1, int(count) + 1):
    token = f'mock-access-{7000+i}'
    conc = lo + (i-1) % (hi-lo+1)
    limits[token] = {'conc': conc, 'rpm': 0}
    account = dict(name=(f'{run_id}-{token}' if mode == 'project' else token), baseUrl=f'http://127.0.0.1:{port}', apiKey=token,
                   authType='x_api_key', enabled=True, maxConcurrentRequests=conc,
                   priority=(0 if i <= int(count)//4 else 10) if case.startswith('tiers_') else 0,
                   usageProjectionMode='pass_through')
    Path(d, f'account-{i}.json').write_text(json.dumps(account))
Path(d, 'limits.json').write_text(json.dumps(limits))
PY
  [ "$?" = 0 ] || return 1
  local i
  for i in $(seq 1 "$ACCOUNTS"); do
    admin_api accounts -X POST --data-binary "@$D/account-$i.json" > "$D/account-response-$i.json" || return 1
    rm -f "$D/account-$i.json"
  done
}

# 模型清单是放行名单：压测用的合成模型名（Claude 的 sonnet、Gemini 的 b2-gemini-synthetic）不在内置表里，
# 不加进清单的话请求在入口就被拒绝（404），到不了调度。
seed_models() {
  admin_api model-capabilities/batch-add -X POST \
    --data-binary '{"platform":"claude","models":["sonnet"],"listed":true}' > "$D/models-claude.json" || return 1
  admin_api model-capabilities/batch-add -X POST \
    --data-binary '{"platform":"gemini","models":["b2-gemini-synthetic"],"listed":true}' > "$D/models-gemini.json" || return 1
}

restore_project_models() {
  local platform result=0
  for platform in claude gemini; do
    [ -f "$D/models-$platform.json" ] || continue
    admin_api "model-capabilities?platform=$platform" > "$D/models-current-$platform.json" || { result=1; continue; }
    python3 - "$D" "$platform" <<'PY'
import json, sys
from pathlib import Path
d, platform = Path(sys.argv[1]), sys.argv[2]
added = json.loads((d/f'models-{platform}.json').read_text()).get('added', [])
current = json.loads((d/f'models-current-{platform}.json').read_text())['models']
names = {m['model'] for m in current}
remove = [name for name in added if name in names]
(d/f'models-remove-{platform}.json').write_text(json.dumps(dict(platform=platform, models=remove)))
PY
    [ "$?" = 0 ] || { result=1; continue; }
    if python3 -c 'import json,sys;sys.exit(not json.load(open(sys.argv[1]))["models"])' "$D/models-remove-$platform.json"; then
      admin_api model-capabilities/remove -X POST --data-binary "@$D/models-remove-$platform.json" > "$D/models-restored-$platform.json" || result=1
    fi
  done
  return "$result"
}

apply_dispatch_settings() {
  admin_api config/runtime > "$D/runtime.json" || return 1
  if [ "${USE_CODE_DEFAULTS:-0}" = 1 ]; then
    # 只放开下游准入（压测客户端直打），账号池调度参数保持代码默认，验证开箱配置。
    python3 - "$D" <<'PY'
import json, sys
from pathlib import Path
d = Path(sys.argv[1])
accounts = json.loads((d/'runtime.json').read_text())['accounts']
print('code defaults:', {k: accounts.get(k) for k in ('globalMaxConcurrentRequests','maxQueuedRequests','dispatchMaxWaitSecs','streamFirstOutputTimeoutSecs','streamIdleTimeoutSecs','requestTimeoutSecs')})
(d/'dispatch-settings.json').write_text(json.dumps(dict(
    requestAdmission=dict(rpm=0, maxConcurrentRequests=0, maxQueuedRequests=0, queueTimeoutMs=0))))
PY
    [ "$?" = 0 ] || return 1
    admin_api config/runtime -X PUT --data-binary "@$D/dispatch-settings.json" > "$D/runtime-applied.json"
    return
  fi
  python3 - "$D" "$QUEUE" "$WAIT_SECS" "$GLOBAL_MAX" "$IDLE_SECS" "$MAX_DURATION_SECS" "$FIRST_OUTPUT_SECS" <<'PY'
import json, sys
from pathlib import Path
d = Path(sys.argv[1]); queue, wait, maximum, idle, duration, first_output = map(int, sys.argv[2:])
accounts = json.loads((d/'runtime.json').read_text())['accounts']
accounts.update(enabled=True, maxQueuedRequests=queue, dispatchMaxWaitSecs=wait,
                globalMaxConcurrentRequests=maximum, capacityMode='wait',
                streamIdleTimeoutSecs=idle, requestTimeoutSecs=duration,
                streamRequestTimeoutSecs=duration, streamFirstOutputTimeoutSecs=first_output)
(d/'dispatch-settings.json').write_text(json.dumps(dict(accounts=accounts,
    requestAdmission=dict(rpm=0, maxConcurrentRequests=0, maxQueuedRequests=0, queueTimeoutMs=0))))
PY
  [ "$?" = 0 ] || return 1
  admin_api config/runtime -X PUT --data-binary "@$D/dispatch-settings.json" > "$D/runtime-applied.json"
}

start_instance() {
  local case_name=${1:-normal}
  if [ "$INSTANCE_MODE" = project ]; then
    start_project_instance "$case_name"
    return
  fi
  [ "$INSTANCE_MODE" = disposable ] || { echo 'unknown instance mode' >&2; return 1; }
  [[ "$DB" =~ ^[a-zA-Z_][a-zA-Z0-9_]*$ ]] || { echo 'invalid isolated DB name' >&2; return 1; }
  [[ "$REDIS_DB" =~ ^[0-9]+$ ]] && [ "$REDIS_DB" -gt 0 ] || { echo 'use a dedicated nonzero Redis db' >&2; return 1; }
  mkdir -p "$D"
  chmod 700 "$D"
  if lsof -nP -iTCP:"$PORT" -sTCP:LISTEN -t >/dev/null 2>&1 || lsof -nP -iTCP:"$MOCK_PORT" -sTCP:LISTEN -t >/dev/null 2>&1; then
    echo 'isolated instance ports already in use' >&2; return 1
  fi
  local pgpw
  pgpw=$(docker exec "$PG_CONTAINER" printenv POSTGRES_PASSWORD) || return 1
  API_KEY=${API_KEY:-sk-load-$(openssl rand -hex 12)}
  ADMIN_KEY=${ADMIN_KEY:-sk-load-admin-$(openssl rand -hex 12)}
  docker exec "$PG_CONTAINER" psql -U "$PG_USER" -d postgres -v ON_ERROR_STOP=1 \
    -qc "DROP DATABASE IF EXISTS $DB WITH (FORCE)" -c "CREATE DATABASE $DB" || return 1
  INSTANCE_CREATED=1
  docker exec "$REDIS_CONTAINER" redis-cli -n "$REDIS_DB" FLUSHDB >/dev/null || return 1
  python3 - "$D" "$PG_USER" "$pgpw" "$PG_PORT" "$DB" "$PORT" "$REDIS_PORT" "$REDIS_DB" "$KEY_PREFIX" "$API_KEY" "$ADMIN_KEY" <<'PY'
import json, sys
from pathlib import Path
from urllib.parse import quote
d, user, password, pgport, db, port, rport, rdb, prefix, key, admin = sys.argv[1:]
Path(d, 'config.json').write_text(json.dumps(dict(host='127.0.0.1', port=int(port), apiKey=key, adminApiKey=admin,
    postgres=dict(url=f'postgres://{quote(user, safe="")}:{quote(password, safe="")}@127.0.0.1:{pgport}/{db}', maxConnections=10),
    redis=dict(url=f'redis://127.0.0.1:{rport}/{rdb}', keyPrefix=prefix))))
PY
  chmod 600 "$D/config.json"
  cp "$BIN" "$D/claude-pool" || return 1
  PORT=$MOCK_PORT $NODE "$REPO/scripts/loadtest/anthropic-mock-upstream.mjs" > "$D/mock.log" 2>&1 &
  MOCK_PID=$!
  wait_url "http://127.0.0.1:$MOCK_PORT/__control" "$MOCK_PID" || return 1
  (cd "$D" && exec env RUST_LOG="${RUST_LOG:-info}" ./claude-pool -c config.json) > "$D/server-$case_name.log" 2>&1 &
  SERVER_PID=$!
  wait_url "http://127.0.0.1:$PORT/readyz" "$SERVER_PID" || { tail -25 "$D/server-$case_name.log"; return 1; }
  seed_accounts "$case_name" && seed_models && apply_dispatch_settings || return 1
}

start_project_instance() {
  local case_name=$1
  validate_project_instance || return 1
  mkdir -p "$D" "$PROJECT_ROOT"
  chmod 700 "$D" "$PROJECT_ROOT"
  if lsof -nP -iTCP:"$MOCK_PORT" -sTCP:LISTEN -t >/dev/null 2>&1; then
    echo 'mock port is occupied' >&2
    return 1
  fi
  if [ -f "$PROJECT_ROOT/config.json" ]; then
    python3 - "$PROJECT_ROOT/config.json" "$PORT" "$DB" "$KEY_PREFIX" <<'PY'
import json, sys
from urllib.parse import urlsplit
c = json.load(open(sys.argv[1]))
pg, redis = urlsplit(c['postgres']['url']), urlsplit(c['redis']['url'])
assert c['host'] == '127.0.0.1' and c['port'] == int(sys.argv[2])
assert pg.hostname == '127.0.0.1' and pg.port == 25432 and pg.path == '/'+sys.argv[3]
assert redis.hostname == '127.0.0.1' and redis.port == 26379 and redis.path == '/0'
assert c['redis']['keyPrefix'] == sys.argv[4]
PY
    [ "$?" = 0 ] || return 1
  else
    local pgpw
    pgpw=$(docker exec "$PG_CONTAINER" printenv POSTGRES_PASSWORD) || return 1
    API_KEY=${API_KEY:-sk-load-$(openssl rand -hex 12)}
    ADMIN_KEY=${ADMIN_KEY:-sk-load-admin-$(openssl rand -hex 12)}
    python3 - "$PROJECT_ROOT/config.json" "$PG_USER" "$pgpw" "$DB" "$KEY_PREFIX" "$API_KEY" "$ADMIN_KEY" <<'PY'
import json, sys
from pathlib import Path
from urllib.parse import quote
path, user, password, db, prefix, key, admin = sys.argv[1:]
Path(path).write_text(json.dumps(dict(host='127.0.0.1', port=19023, apiKey=key, adminApiKey=admin,
    postgres=dict(url=f'postgres://{quote(user, safe="")}:{quote(password, safe="")}@127.0.0.1:25432/{db}', maxConnections=10),
    redis=dict(url='redis://127.0.0.1:26379/0', keyPrefix=prefix))))
PY
    [ "$?" = 0 ] || return 1
    chmod 600 "$PROJECT_ROOT/config.json"
  fi
  API_KEY=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["apiKey"])' "$PROJECT_ROOT/config.json") || return 1
  ADMIN_KEY=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["adminApiKey"])' "$PROJECT_ROOT/config.json") || return 1
  local listening_pid
  listening_pid=$(lsof -nP -iTCP:"$PORT" -sTCP:LISTEN -t 2>/dev/null | sort -u) || true
  if [ -n "$listening_pid" ]; then
    [ -f "$PROJECT_ROOT/server.pid" ] && [ "$(cat "$PROJECT_ROOT/server.pid")" = "$listening_pid" ] \
      && [ "$(readlink -f "/proc/$listening_pid/exe")" = "$PROJECT_ROOT/claude-pool" ] \
      && [ "$(readlink -f "/proc/$listening_pid/cwd")" = "$PROJECT_ROOT" ] \
      && cmp -s "$BIN" "/proc/$listening_pid/exe" \
      || { echo 'designated service ownership or binary differs' >&2; return 1; }
    SERVER_PID=$listening_pid
    SERVER_LOG=$(cat "$PROJECT_ROOT/server-log.path") || return 1
  else
    if [ -f "$PROJECT_ROOT/claude-pool" ]; then chmod u+w "$PROJECT_ROOT/claude-pool" || return 1; fi
    cp "$BIN" "$PROJECT_ROOT/claude-pool" || return 1
    chmod 500 "$PROJECT_ROOT/claude-pool"
    start_project_service "$PROJECT_ROOT/server-$RUN_ID.log"
  fi
  PORT=$MOCK_PORT "$NODE" "$REPO/scripts/loadtest/anthropic-mock-upstream.mjs" > "$D/mock.log" 2>&1 &
  MOCK_PID=$!
  wait_url "http://127.0.0.1:$MOCK_PORT/__control" "$MOCK_PID" || return 1
  wait_url "http://127.0.0.1:$PORT/readyz" "$SERVER_PID" || { tail -25 "$SERVER_LOG"; return 1; }
  seed_accounts "$case_name" && seed_models && seed_project_route && apply_dispatch_settings
}

start_project_service() {
  SERVER_LOG=$1
  python3 - "$PROJECT_ROOT" "$SERVER_LOG" <<'PY'
import os, subprocess, sys
from pathlib import Path
root, log_path = Path(sys.argv[1]), Path(sys.argv[2])
with log_path.open("ab", buffering=0) as log:
    process = subprocess.Popen([str(root / "claude-pool"), "-c", "config.json"], cwd=root,
        stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT,
        env={**os.environ, "RUST_LOG": os.environ.get("RUST_LOG", "info")},
        start_new_session=True, close_fds=True)
(root / "server.pid").write_text(f"{process.pid}\n")
(root / "server-log.path").write_text(f"{log_path}\n")
PY
  SERVER_PID=$(cat "$PROJECT_ROOT/server.pid") || return 1
  [ -n "$SERVER_PID" ]
}

stop_instance() {
  local pid result=0
  local service_pid=${SERVER_PID:-}
  [ "$INSTANCE_MODE" != project ] || service_pid=
  for pid in "$service_pid" "${MOCK_PID:-}"; do
    [ -n "$pid" ] || continue
    kill "$pid" 2>/dev/null || true
    for _ in $(seq 1 60); do kill -0 "$pid" 2>/dev/null || break; sleep 0.5; done
    if kill -0 "$pid" 2>/dev/null; then
      echo "process $pid exceeded shutdown budget" >&2
      result=1
      kill -9 "$pid" 2>/dev/null || true
    fi
    wait "$pid" 2>/dev/null || true
  done
  [ "$INSTANCE_MODE" = project ] || SERVER_PID=
  MOCK_PID=
  return "$result"
}

cleanup_instance() {
  if [ "$INSTANCE_MODE" = project ]; then
    local result=0 i id
    if [ -n "${SERVER_PID:-}" ] && kill -0 "$SERVER_PID" 2>/dev/null; then
      if [ -f "$D/runtime-original.json" ]; then
        admin_api config/runtime -X PUT --data-binary "@$D/runtime-original.json" > "$D/runtime-restored.json" || result=1
      fi
      if [ -f "$D/routes-original.json" ]; then
        admin_api routes -X PUT --data-binary "@$D/routes-original.json" > "$D/routes-restored.json" || result=1
      fi
      if [ -f "$D/restart-scenario-id" ]; then
        id=$(cat "$D/restart-scenario-id")
        if [[ "$id" =~ ^[0-9]+$ ]]; then
          admin_api "route-scenarios/$id" -X DELETE > "$D/restart-scenario-deleted.json" && rm -f "$D/restart-scenario-id" || result=1
        else
          result=1
        fi
      fi
      for i in $(seq 1 "$ACCOUNTS"); do
        [ -f "$D/account-response-$i.json" ] || continue
        id=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["id"])' "$D/account-response-$i.json") || { result=1; continue; }
        [[ "$id" =~ ^[0-9]+$ ]] || { result=1; continue; }
        admin_api "accounts/$id" -X DELETE > "$D/account-deleted-$i.json" || result=1
      done
      restore_project_models || result=1
    elif [ -f "$D/routes-original.json" ] || [ -f "$D/account-response-1.json" ]; then
      echo 'designated service exited before restoring validation state' >&2
      result=1
    fi
    stop_instance || result=1
    return "$result"
  fi
  local result=0
  stop_instance || result=1
  if [ "${KEEP:-0}" != 1 ]; then
    if [ "$INSTANCE_CREATED" = 1 ]; then
      docker exec "$PG_CONTAINER" psql -U "$PG_USER" -d postgres -v ON_ERROR_STOP=1 -qc "DROP DATABASE IF EXISTS $DB WITH (FORCE)" || return 1
      docker exec "$REDIS_CONTAINER" redis-cli -n "$REDIS_DB" FLUSHDB >/dev/null || return 1
    fi
    rm -rf "$D"
  fi
  return "$result"
}
