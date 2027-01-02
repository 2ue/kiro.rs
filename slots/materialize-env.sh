#!/usr/bin/env bash
# =============================================================================
# 槽位容器环境物化脚本（vm 二期）
# 依据：kiro.rs docs/vm-isolation-approach.md
#   §3.4 P2-5（容器内 machine-id/hostname/时区/locale 注入）
#   §1.4②（vm2api 物化层：machine-id 落 /etc、时区真实覆写、画像与出口联动）
#   §1.5（出口绑定 fail-closed —— 本脚本只做画像记录与出口探测，强绑定阻断属
#         编排/网关侧机制，不在容器内实现）
#
# 职责（容器内以 root 运行，由 entrypoint-slot.sh 在启动主进程前调用）：
#   1. /etc/machine-id：SLOT_MACHINE_ID 注入；缺省沿用已有值（重启身份稳定）；
#      均无则生成并打印登记标记行；与既有值冲突时 fail-closed（不自动改写身份，
#      对齐 vm2api KVM 授权"三方一致、不一致拒绝授权、不自动改写"的纪律）。
#   2. TZ：SLOT_TZ 校验后写 /etc/localtime + /etc/timezone；非法即失败，不静默回退。
#   3. hostname：内核 hostname 由容器运行时决定（compose hostname: 字段），容器内
#      无法可靠修改；本脚本记录生效值，SLOT_HOSTNAME 仅软物化写 /etc/hostname。
#   4. locale：SLOT_LOCALE 必须命中镜像内已生成的 locale，否则回退 C.UTF-8 并告警
#      （镜像构建期只预生成 C.UTF-8 与 en_US.UTF-8）。
#   5. $SLOT_STATE_DIR/profile.json：容器内可见画像快照，供网关采集核对。
#
# stdout 标记行约定（网关从 docker logs 采集）：
#   SLOT_MACHINE_ID_GENERATED=<id>   本次新生成 machine-id 时打印（网关登记信号）
#   SLOT_PROFILE=<path>              profile.json 落盘位置
#
# 测试缝（默认关闭，生产路径零影响；用于宿主机沙箱自测）：
#   SLOT_ETC_ROOT=/path        重定向 /etc 写入目标（默认 /etc）
#   SLOT_ZONEINFO_DIR=/path    重定向 zoneinfo 目录（默认 /usr/share/zoneinfo）
#   SLOT_ALLOW_NON_ROOT=1      允许非 root 运行（仅沙箱自测用）
# =============================================================================
set -euo pipefail

ETC_ROOT="${SLOT_ETC_ROOT:-/etc}"
ZONEINFO_DIR="${SLOT_ZONEINFO_DIR:-/usr/share/zoneinfo}"
STATE_DIR="${SLOT_STATE_DIR:-/var/lib/kiro-slot}"
KIRO_CLI_BIN="${KIRO_CLI_BIN:-/usr/local/bin/kiro-cli}"

log()  { printf 'materialize-env: %s\n' "$*" >&2; }
die()  { printf 'materialize-env: FATAL: %s\n' "$*" >&2; exit 1; }
mark() { printf 'SLOT_%s=%s\n' "$1" "$2"; }

redact_proxy() {
    local value="$1"
    if [ -z "$value" ]; then
        return 0
    fi
    printf '%s' "$value" | sed -E 's#(://)[^/]*@#\1***@#'
}

if [ "$(id -u)" -ne 0 ] && [ "${SLOT_ALLOW_NON_ROOT:-0}" != "1" ]; then
    die "必须以 root 运行（物化 /etc/machine-id、/etc/localtime）；业务进程由 entrypoint 降权"
fi

mkdir -p "$STATE_DIR"

# -----------------------------------------------------------------------------
# 1. machine-id
# 规范：32 位小写 hex、非全零（/etc/machine-id 惯例；对齐 vm2api guest machine-id 约束）
# -----------------------------------------------------------------------------
normalize_machine_id() {
    local raw
    raw="$(printf '%s' "$1" | tr -d ': -' | tr 'A-F' 'a-f')"
    if [[ ! "$raw" =~ ^[0-9a-f]{32}$ ]]; then
        return 1
    fi
    if [[ "$raw" == "00000000000000000000000000000000" ]]; then
        return 1
    fi
    printf '%s' "$raw"
}

MID_FILE="$ETC_ROOT/machine-id"
MID=""
MID_SOURCE=""

# 既有文件内容（原始值 + 规范值）：env 注入、沿用、生成三分支都要对照它
EXISTING_RAW="$(cat "$MID_FILE" 2>/dev/null || true)"
EXISTING="$(normalize_machine_id "$EXISTING_RAW" || true)"

if [ -n "${SLOT_MACHINE_ID:-}" ]; then
    MID="$(normalize_machine_id "$SLOT_MACHINE_ID")" \
        || die "SLOT_MACHINE_ID 非法（需 32 位 hex、非全零，连字符可省略）：'${SLOT_MACHINE_ID}'"
    MID_SOURCE="env"
elif [ -n "$EXISTING" ]; then
    # 无注入且已有身份：沿用，保证跨重启/重物化身份不变（vm2api：设备身份跨重启保持）
    MID="$EXISTING"
    MID_SOURCE="kept"
else
    MID="$(normalize_machine_id "$(cat /proc/sys/kernel/random/uuid 2>/dev/null)")" \
        || die "无法生成 machine-id（/proc/sys/kernel/random/uuid 不可读）"
    MID_SOURCE="generated"
fi

if [ -n "$EXISTING" ] && [ "$EXISTING" != "$MID" ]; then
    die "machine-id 冲突：文件=$EXISTING 目标=$MID（fail-closed：不自动改写既有身份；确要更换请重建容器或修正 SLOT_MACHINE_ID）"
fi

# 幂等写入：内容已一致则不动文件（/etc/machine-id 惯例权限 0444，避免无谓重写）
if [ ! -f "$MID_FILE" ] || [ "$(cat "$MID_FILE" 2>/dev/null)" != "$MID" ]; then
    printf '%s\n' "$MID" > "$MID_FILE"
    chmod 0444 "$MID_FILE"
fi
if [ "$MID_SOURCE" = "generated" ]; then
    mark "MACHINE_ID_GENERATED" "$MID"
fi

# -----------------------------------------------------------------------------
# 2. TZ（画像一致性优先：非法时区直接失败，不静默回退）
# -----------------------------------------------------------------------------
TZ_NAME="${SLOT_TZ:-UTC}"
if [ ! -e "$ZONEINFO_DIR/$TZ_NAME" ]; then
    die "SLOT_TZ 非法：'$TZ_NAME'（$ZONEINFO_DIR 下无对应 zoneinfo）"
fi
ln -sfn "$ZONEINFO_DIR/$TZ_NAME" "$ETC_ROOT/localtime"
printf '%s\n' "$TZ_NAME" > "$ETC_ROOT/timezone"
export TZ="$TZ_NAME"

# -----------------------------------------------------------------------------
# 3. hostname（记录生效值 + SLOT_HOSTNAME 软物化）
# -----------------------------------------------------------------------------
HOSTNAME_EFF="$(cat /proc/sys/kernel/hostname 2>/dev/null || hostname 2>/dev/null || printf 'unknown')"
REQ_HOSTNAME="${SLOT_HOSTNAME:-}"
if [ -n "$REQ_HOSTNAME" ]; then
    if [[ ! "$REQ_HOSTNAME" =~ ^[a-zA-Z0-9]([a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?$ ]]; then
        die "SLOT_HOSTNAME 非法（RFC1123 单标签，≤63 字符）：'$REQ_HOSTNAME'"
    fi
    printf '%s\n' "$REQ_HOSTNAME" > "$ETC_ROOT/hostname"
    if [ "$REQ_HOSTNAME" != "$HOSTNAME_EFF" ]; then
        log "注意：生效 hostname=$HOSTNAME_EFF 与 SLOT_HOSTNAME=$REQ_HOSTNAME 不一致——请在编排层用 hostname: 字段对齐（容器内改不了内核 hostname）"
    fi
fi

# -----------------------------------------------------------------------------
# 4. locale（只接受镜像内已生成的 locale；回退必须显式可见）
# -----------------------------------------------------------------------------
LOC_REQ="${SLOT_LOCALE:-C.UTF-8}"
LOC_EFF="$LOC_REQ"
if ! locale -a 2>/dev/null | grep -qxiF -- "$LOC_REQ"; then
    if locale -a 2>/dev/null | grep -qxiF -- "${LOC_REQ%.UTF-8}.utf8"; then
        LOC_EFF="${LOC_REQ%.UTF-8}.utf8"   # 部分系统以 .utf8 后缀登记同一 locale
    else
        LOC_EFF="C.UTF-8"
        log "警告：SLOT_LOCALE='$LOC_REQ' 未在镜像内生成（locale -a 无命中），回退 '$LOC_EFF'；如需该 locale 请在镜像构建期 locale-gen"
    fi
fi
mkdir -p "$ETC_ROOT/default"
printf 'LANG=%s\nLC_ALL=%s\n' "$LOC_EFF" "$LOC_EFF" > "$ETC_ROOT/default/locale"
export LANG="$LOC_EFF" LC_ALL="$LOC_EFF"

# -----------------------------------------------------------------------------
# 5. 出口画像与 profile.json
#    出口契约：SLOT_EGRESS_SOCKS5 = 槽位专属 SOCKS5 代理（推荐 socks5h://，DNS 走代理）。
#    SLOT_EGRESS_PROBE=1 时经代理探测出口 IP（best-effort，失败不阻塞启动），
#    结果写入 profile.json 供网关比对——出口强绑定校验点之一，见 README。
# -----------------------------------------------------------------------------
EGRESS_PROXY="${SLOT_EGRESS_SOCKS5:-}"
EXIT_IP=""
PROBE_ERROR=""
if [ "${SLOT_EGRESS_PROBE:-0}" = "1" ]; then
    if [ -z "$EGRESS_PROXY" ]; then
        PROBE_ERROR="SLOT_EGRESS_SOCKS5 未设置"
    elif command -v curl >/dev/null 2>&1; then
        if EXIT_IP="$(curl -fsS --max-time 8 --proxy "$EGRESS_PROXY" https://checkip.amazonaws.com 2>/dev/null | tr -d '[:space:]')"; then
            :
        else
            EXIT_IP=""
            PROBE_ERROR="出口探测失败（代理不可达或被阻断）"
        fi
    else
        PROBE_ERROR="curl 不可用"
    fi
fi

# 纯 bash JSON 字符串转义（镜像不装 jq）。字段均为运维注入的短字符串
#（id/hostname/tz/locale/版本/代理地址），只处理 \\、"、\t、\r、\n 足够；
# 若未来引入含其他控制字符的动态字段，需扩展此函数。
json_str() {
    local s="$1"
    s=${s//\\/\\\\}
    s=${s//\"/\\\"}
    s=${s//$'\t'/\\t}
    s=${s//$'\r'/\\r}
    s=${s//$'\n'/\\n}
    printf '%s' "$s"
}

KVER=""
if [ -x "$KIRO_CLI_BIN" ]; then
    KVER="$("$KIRO_CLI_BIN" --version 2>/dev/null | head -n 1 || true)"
fi

REQH_JSON="null"
if [ -n "$REQ_HOSTNAME" ]; then REQH_JSON="\"$(json_str "$REQ_HOSTNAME")\""; fi
REDACTED_EGRESS_PROXY="$(redact_proxy "$EGRESS_PROXY")"
EGRESS_JSON="null"
if [ -n "$REDACTED_EGRESS_PROXY" ]; then EGRESS_JSON="\"$(json_str "$REDACTED_EGRESS_PROXY")\""; fi
EXIT_IP_JSON="null"
if [ -n "$EXIT_IP" ]; then EXIT_IP_JSON="\"$(json_str "$EXIT_IP")\""; fi
PROBE_JSON="null"
if [ -n "$PROBE_ERROR" ]; then PROBE_JSON="\"$(json_str "$PROBE_ERROR")\""; fi
KVER_JSON="null"
if [ -n "$KVER" ]; then KVER_JSON="\"$(json_str "$KVER")\""; fi

PROFILE="$STATE_DIR/profile.json"
PROFILE_TMP="$PROFILE.tmp.$$"
cat > "$PROFILE_TMP" <<EOF
{
  "schema": "kiro-slot-profile/v0",
  "slot": "$(json_str "${SLOT_NAME:-$HOSTNAME_EFF}")",
  "machine_id": "$(json_str "$MID")",
  "machine_id_source": "$MID_SOURCE",
  "hostname": "$(json_str "$HOSTNAME_EFF")",
  "requested_hostname": $REQH_JSON,
  "tz": "$(json_str "$TZ_NAME")",
  "locale": "$(json_str "$LOC_EFF")",
  "requested_locale": "$(json_str "$LOC_REQ")",
  "kiro_cli_version": $KVER_JSON,
  "egress": {
    "proxy": $EGRESS_JSON,
    "exit_ip": $EXIT_IP_JSON,
    "probe_error": $PROBE_JSON
  },
  "generated_at": "$(date -u '+%Y-%m-%dT%H:%M:%SZ')",
  "image": "$(json_str "${SLOT_IMAGE:-kiro-slot-base}")"
}
EOF
mv -f "$PROFILE_TMP" "$PROFILE"
chmod 0644 "$PROFILE"
chown kiro:kiro "$PROFILE" 2>/dev/null || true
mark "PROFILE" "$PROFILE"

log "machine-id=$MID source=$MID_SOURCE hostname=$HOSTNAME_EFF tz=$TZ_NAME locale=$LOC_EFF kiro_cli=${KVER:-unavailable} egress=${REDACTED_EGRESS_PROXY:-none} profile=$PROFILE"
