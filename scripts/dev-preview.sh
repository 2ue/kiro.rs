#!/usr/bin/env bash
# 本地预览环境一键起停。
#
# 后端: http://127.0.0.1:9022  （独立库 kiro_rs_preview，管理密码 admin1234）
# UI  : http://127.0.0.1:9023/ui/runtime （Vite 热更新，代理到 9022）
#
# 注意：本机系统环境里若存在 KIRO_RS_HOST/KIRO_RS_PORT（如 0.0.0.0:8991），
# 会覆盖 --config 里的 host/port，因此这里始终显式指定。
set -euo pipefail
cd "$(dirname "$0")/.."

CONFIG=.local/config-9022-preview.json

case "${1:-up}" in
  up)
    KIRO_RS_HOST=127.0.0.1 KIRO_RS_PORT=9022 ./target/debug/kiro-rs.exe --config "$CONFIG" &
    echo "backend pid $! -> http://127.0.0.1:9022"
    VITE_API_PROXY_TARGET=http://127.0.0.1:9022 bash scripts/dev-ui.sh ui
    ;;
  down)
    powershell -Command "Stop-Process -Name kiro-rs -Force -ErrorAction SilentlyContinue" || true
    pkill -f "vite" 2>/dev/null || true
    echo "preview stopped"
    ;;
  reset-db)
    python - <<'EOF'
import psycopg2
conn = psycopg2.connect(host='127.0.0.1', port=25432, user='claude_pool',
                        password='claude_pool_dev_password', dbname='kiro_rs_preview')
conn.autocommit = True
cur = conn.cursor()
cur.execute("DROP SCHEMA public CASCADE; CREATE SCHEMA public;")
print("kiro_rs_preview cleared")
EOF
    ;;
  *)
    echo "usage: $0 {up|down|reset-db}"
    exit 1
    ;;
esac
