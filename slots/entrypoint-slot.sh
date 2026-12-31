#!/usr/bin/env bash
# =============================================================================
# 槽位容器入口（vm 二期）
#
# 职责：
#   1. 以 root 完成环境物化（/etc/machine-id、/etc/localtime、profile.json 等）。
#   2. 修正共享卷属主：状态卷（auth.json / internal.token，由网关写入，0600）与
#      UDS 目录需要被 kiro(10001) 读取/写入，root 阶段统一 chown 回 kiro。
#   3. 降权到非 root 用户 kiro（uid 10001）后 exec 主进程（kiro-rs slot-daemon）。
# =============================================================================
set -euo pipefail

/opt/kiro-slot/materialize-env.sh

STATE_DIR="${SLOT_DAEMON_STATE_DIR:-/var/lib/kiro-slot}"
SOCKET_DIR="${SLOT_SOCKET_DIR:-/run/kiro-slot}"

if [ "$(id -u)" -eq 0 ]; then
    # 状态卷里 gateway 写入的 auth.json/internal.token 属主可能是宿主 root/其他 uid；
    # 容器内 daemon 以 kiro(10001) 运行，这里统一移交属主并收紧目录权限。
    mkdir -p "$STATE_DIR" "$SOCKET_DIR"
    chown -R kiro:kiro "$STATE_DIR"
    chmod 0700 "$STATE_DIR"
    chown kiro:kiro "$SOCKET_DIR"
    chmod 0755 "$SOCKET_DIR"
    exec gosu kiro:kiro "$@"
fi
exec "$@"
