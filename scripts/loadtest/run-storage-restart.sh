#!/usr/bin/env bash
set -euo pipefail
REPO=$(cd "$(dirname "$0")/../.." && pwd)
D=${D:?explicit owned temporary directory required}
INSTANCE_MODE=project
source "$REPO/scripts/loadtest/lib/isolated-instance.sh"
finish_restart() {
  local result=$?
  trap - EXIT
  if [ -f "$PROJECT_ROOT/server.pid" ]; then SERVER_PID=$(cat "$PROJECT_ROOT/server.pid"); fi
  cleanup_instance || result=1
  exit "$result"
}
trap finish_restart EXIT
trap 'exit 130' INT TERM
start_instance storage-restart
export REQUEST_PATH RUN_ID PG_CONTAINER PG_USER REDIS_CONTAINER
python3 "$REPO/scripts/loadtest/storage-restart.py" "$D" "$PROJECT_ROOT" "$BIN"
echo 'Storage restart validation passed'
