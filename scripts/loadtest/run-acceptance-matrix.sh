#!/usr/bin/env bash
# Usage: scripts/loadtest/run-acceptance-matrix.sh [smoke|quick|full|defaults|scenarios CASE...|overload CASE...]
#   defaults: 不覆盖调度设置，用代码默认值（高并发默认）跑 quick 的闭环场景，验证开箱即用的配置。
set -uo pipefail
MODE=${1:-quick}
REPO=$(cd "$(dirname "$0")/../.." && pwd)
OUT_DIR=${OUT_DIR:?explicit owned worktree output directory required}
D=${D:?explicit owned worktree instance directory required}
DB=${DB:-claude_pool_acceptance}
PORT=${PORT:-19381}
MOCK_PORT=${MOCK_PORT:-39181}
REDIS_DB=${REDIS_DB:-13}
G7_RUNTIME_ROOT=${G7_RUNTIME_ROOT:-"$REPO/target/platform-refactor-validation/g7/runtime"}
case "$OUT_DIR" in "$G7_RUNTIME_ROOT"/*) ;; *) echo "OUT_DIR must be under worktree G7 runtime" >&2; exit 2 ;; esac
case "$D" in "$G7_RUNTIME_ROOT"/*) ;; *) echo "D must be under worktree G7 runtime" >&2; exit 2 ;; esac
source "$REPO/scripts/loadtest/lib/isolated-instance.sh"
case "$MODE" in
  scenarios)
    shift; SCHEDULER_CASES="$*"; OVERLOAD_CASES='' ;;
  overload)
    shift; SCHEDULER_CASES=''; OVERLOAD_CASES="$*" ;;
  smoke)
    SCHEDULER_CASES='normal'
    OVERLOAD_CASES='steady_ok'
    export PROFILE_OVERRIDE=steady:5:20 ;;
  quick|full)
    SCHEDULER_CASES='normal sudden_burst sustained_overload burst_with_errors_recovering burst_with_short_outage burst_with_long_outage single_account_failing connection_resets long_stream_burst mid_stream_resets client_timeouts burst_errors_then_recover burst_errors_never_recover sudden_burst_sustained heterogeneous_accounts accounts_suspended_then_restored thinking_stream tool_stream error_event_200 malformed_upstream_sse'
    OVERLOAD_CASES='steady_ok spike_sub2api storm_5xx storm_429 queue_overflow'
    if [ "$MODE" = full ]; then
      SCHEDULER_CASES="$SCHEDULER_CASES long_streams_hold_slots long_stream_sessions mixed_chaos_soak everything_at_once mixed_platform_isolation"
      OVERLOAD_CASES="$OVERLOAD_CASES sustained_sub2api long_spike square_sub2api storm_reset storm_midstream spike_with_errors slow_wave slow_accounts_spike spike_impatient long_overload pool_hang pool_trickle"
    fi ;;
  defaults)
    export USE_CODE_DEFAULTS=1
    SCHEDULER_CASES='normal sudden_burst sustained_overload burst_with_errors_recovering heterogeneous_accounts long_streams_hold_slots mid_stream_resets sudden_burst_sustained'
    OVERLOAD_CASES='' ;;
  *) echo "Usage: $0 [smoke|quick|full|defaults|scenarios CASE...|overload CASE...]" >&2; exit 2 ;;
esac
mkdir -p "$OUT_DIR"
finish_matrix() {
  local result=$?
  trap - EXIT
  cleanup_instance || result=1
  exit "$result"
}
trap finish_matrix EXIT
trap 'exit 130' INT TERM
FAILED=0
start_instance matrix > "$OUT_DIR/instance.log" 2>&1 || { cat "$OUT_DIR/instance.log"; exit 1; }
SERVER_LOG=${SERVER_LOG:-$D/server-matrix.log}
# Assert the idle observation contract on the real endpoint before applying load.
curl -fsS "http://127.0.0.1:$PORT/readyz" > "$D/idle-ready.json" || exit 1
python3 - "$D/idle-ready.json" "$INSTANCE_MODE" <<'PY'
import json,sys
d = json.load(open(sys.argv[1]))['dispatch']
assert d['queuedRequests'] == 0 and d['progressing'] is True, d
assert d['globalInFlight'] == 0 and d['pendingRedisReleases'] == 0, d
if sys.argv[2] == 'disposable':
    assert d['dispatchedTotal'] == 0 and d['secsSinceLastDispatch'] is None, d
PY
[ "$?" = 0 ] || exit 1
check_drain() {
  python3 "$REPO/scripts/loadtest/check-drain.py" "$PORT" "$MOCK_PORT" "$OUT_DIR/$1.drain" 3<<<"$ADMIN_KEY" || FAILED=1
}

for name in $SCHEDULER_CASES; do
  echo "== scheduler $name"
  $NODE "$REPO/scripts/loadtest/scheduler-scenarios.mjs" --base-url "http://127.0.0.1:$PORT" \
    --api-key "$API_KEY" --admin-key "$ADMIN_KEY" --pool-mock "http://127.0.0.1:$MOCK_PORT" --scenario "$name" \
    --target-pid "$SERVER_PID" --dispatch-max-wait-secs "$WAIT_SECS" --accounts "$ACCOUNTS" \
    --path "$REQUEST_PATH" --instance-mode "$INSTANCE_MODE" \
    --upstream-socket-cap "$UPSTREAM_SOCKET_CAP" --db-socket-cap "$DB_SOCKET_CAP" \
    --out "$OUT_DIR/$name.json" > "$OUT_DIR/$name.log" 2>&1 || FAILED=1
  if [ ! -s "$OUT_DIR/$name.json" ]; then
    printf '{"scenario":"%s","verdict":"FAIL","problems":["场景进程未产出报告"]}\n' "$name" > "$OUT_DIR/$name.json"
  fi
  tail -3 "$OUT_DIR/$name.log"
  check_drain "$name"
done
for name in $OVERLOAD_CASES; do
  echo "== overload $name"
  # Preserve one service and mock for the entire matrix. Only settings and counters change.
  case "$name" in
    queue_overflow) QUEUE=8 ;;
    *) QUEUE=${MATRIX_QUEUE:-200} ;;
  esac
  case "$name" in
    pool_trickle) MAX_DURATION_SECS=60 ;;
    *) MAX_DURATION_SECS=${MATRIX_MAX_DURATION_SECS:-3600} ;;
  esac
  apply_dispatch_settings > "$OUT_DIR/$name.settings.log" 2>&1 || FAILED=1
  BIN=$BIN PG_CONTAINER=$PG_CONTAINER REDIS_CONTAINER=$REDIS_CONTAINER PG_USER=$PG_USER \
    PG_PORT=$PG_PORT REDIS_PORT=$REDIS_PORT DB=$DB PORT=$PORT MOCK_PORT=$MOCK_PORT \
    REDIS_DB=$REDIS_DB KEY_PREFIX=$KEY_PREFIX NODE="$NODE" ACCOUNTS=$ACCOUNTS PER_CONC=$PER_CONC \
    WAIT_SECS=$WAIT_SECS GLOBAL_MAX=$GLOBAL_MAX IDLE_SECS=$IDLE_SECS \
    REUSE_INSTANCE=1 CASES=$name D=$D OUT_DIR=$OUT_DIR SERVER_PID=$SERVER_PID MOCK_PID=$MOCK_PID \
    API_KEY=$API_KEY ADMIN_KEY=$ADMIN_KEY SERVER_LOG=$SERVER_LOG \
    REQUEST_PATH=$REQUEST_PATH INSTANCE_MODE=$INSTANCE_MODE RUN_ID=$RUN_ID \
    ACCOUNT_NAME_PREFIX="${ACCOUNT_NAME_PREFIX:-}" \
    QUEUE=$QUEUE MAX_DURATION_SECS=$MAX_DURATION_SECS \
    bash "$REPO/scripts/loadtest/overload-run.sh" >> "$OUT_DIR/matrix.log" 2>&1 || FAILED=1
  check_drain "$name"
done
if [ -n "$OVERLOAD_CASES" ]; then
  python3 "$REPO/scripts/loadtest/overload-verdict.py" "$OUT_DIR" > "$OUT_DIR/overload-verdict.log" 2>&1 || FAILED=1
  cat "$OUT_DIR/overload-verdict.log"
fi
python3 "$REPO/scripts/loadtest/acceptance-summary.py" "$OUT_DIR" $SCHEDULER_CASES $OVERLOAD_CASES || FAILED=1
# Keep the service and mock logs as reviewable artifacts before removing the instance directory.
cp "$SERVER_LOG" "$OUT_DIR/server.log"
cp "$D/mock.log" "$OUT_DIR/mock.log"
shutdown_started=$(python3 -c 'import time;print(time.monotonic())')
stop_instance || FAILED=1
python3 - "$shutdown_started" <<'PYTIME' | tee -a "$OUT_DIR/matrix.log"
import sys,time
print(f"shutdown_secs: {time.monotonic()-float(sys.argv[1]):.1f}")
PYTIME
echo "SUMMARY: $OUT_DIR/SUMMARY.md"
exit "$FAILED"
